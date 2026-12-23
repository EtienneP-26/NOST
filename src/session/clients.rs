//! Connections of a session process: framing, bounded output queues and the size leader.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::proto::{self, FrameReader};

/// Most connections held at once; a new one then replaces the oldest silent one.
pub const MAX_CLIENTS: usize = 32;
/// Unsent output above which a client is resynchronised instead of queued for.
const LAG_LIMIT: usize = 1 << 20;
/// Unsent bytes of any kind above which a connection is dropped.
const HARD_LIMIT: usize = 2 * proto::MAX_FRAME;
/// Time a closing connection has to take what is queued for it.
const LINGER: Duration = Duration::from_secs(5);
/// Time a connection has to say what it is for.
const SILENCE: Duration = Duration::from_secs(5);

/// One queued frame.
struct Item {
    frame: Vec<u8>,
    /// For live output, the line the screen started at; such frames may be dropped.
    from: Option<u64>,
}

/// Frames waiting for a socket that may be slow.
#[derive(Default)]
pub struct Queue {
    items: VecDeque<Item>,
    /// Bytes of the first item already written.
    sent: usize,
    /// Bytes of live output queued.
    output: usize,
    /// Bytes of all frames queued.
    total: usize,
    /// Line from which output was dropped, until resynchronised.
    lagged: Option<u64>,
}

impl Queue {
    /// Queue a frame that must arrive.
    pub fn push(&mut self, frame: Vec<u8>) {
        self.total += frame.len();
        self.items.push_back(Item { frame, from: None });
    }

    /// Queue live output, or drop all of it if the peer is too far behind.
    pub fn push_output(&mut self, frame: Vec<u8>, line: u64) {
        if self.lagged.is_some() {
            return;
        }
        self.output += frame.len();
        self.total += frame.len();
        self.items.push_back(Item {
            frame,
            from: Some(line),
        });
        if self.output > LAG_LIMIT {
            self.drop_output();
        }
    }

    /// Forget the unsent output, keeping a half written frame whole.
    fn drop_output(&mut self) {
        let started = usize::from(self.sent > 0);
        let rest = self.items.split_off(started.min(self.items.len()));
        for item in rest {
            match item.from {
                Some(line) => {
                    self.lagged.get_or_insert(line);
                    self.output -= item.frame.len();
                    self.total -= item.frame.len();
                }
                None => self.items.push_back(item),
            }
        }
    }

    /// Write until the queue is empty or the socket is full.
    pub fn flush(&mut self, to: &mut impl Write) -> io::Result<()> {
        while let Some(item) = self.items.front() {
            match to.write(&item.frame[self.sent..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => self.advance(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Account for `n` bytes written from the first item.
    fn advance(&mut self, n: usize) {
        self.sent += n;
        if self
            .items
            .front()
            .is_some_and(|i| i.frame.len() == self.sent)
            && let Some(item) = self.items.pop_front()
        {
            self.sent = 0;
            self.total -= item.frame.len();
            if item.from.is_some() {
                self.output -= item.frame.len();
            }
        }
    }

    /// Whether nothing waits to be written.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The line to resynchronise from, if output was dropped; output resumes.
    pub fn take_lag(&mut self) -> Option<u64> {
        self.lagged.take()
    }

    /// Whether output was dropped and not yet replaced.
    pub fn is_lagging(&self) -> bool {
        self.lagged.is_some()
    }
}

/// What an attached terminal asked for.
pub struct Attached {
    pub read_only: bool,
    pub rows: u16,
    pub cols: u16,
    /// Order of the last attach or typing; the highest interactive one leads.
    pub rank: u64,
}

/// What a connection is for.
pub enum Role {
    /// Nothing was received yet.
    New,
    /// One request; nothing more is expected.
    Request,
    /// A terminal following the session.
    Attached(Attached),
}

/// One accepted connection.
pub struct Client {
    pub id: u64,
    pub stream: UnixStream,
    pub reader: FrameReader,
    pub out: Queue,
    pub role: Role,
    /// When the connection was accepted.
    opened: Instant,
    /// Since when the connection is only being flushed before it is closed.
    closing: Option<Instant>,
}

impl Client {
    /// Read once; `false` when the peer is gone.
    pub fn receive(&mut self) -> bool {
        let mut chunk = [0; 64 << 10];
        match self.stream.read(&mut chunk) {
            Ok(0) => false,
            Ok(n) => {
                self.reader.push(&chunk[..n]);
                true
            }
            Err(e) => matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
        }
    }

    /// Write what the socket takes; `false` when the connection is beyond saving.
    pub fn flush(&mut self) -> bool {
        self.out.flush(&mut self.stream).is_ok() && self.out.total <= HARD_LIMIT
    }

    /// Write everything that is queued, waiting at most `timeout` for each write.
    pub fn flush_blocking(&mut self, timeout: Duration) {
        let ready = self.stream.set_nonblocking(false).is_ok()
            && self.stream.set_write_timeout(Some(timeout)).is_ok();
        if ready {
            // The session is ending: a peer that does not read loses the rest.
            let _ = self.out.flush(&mut self.stream);
        }
    }

    /// Stop listening to this connection and close it once flushed.
    pub fn close(&mut self) {
        self.closing.get_or_insert_with(Instant::now);
    }

    /// Whether [`Self::close`] was called.
    pub fn is_closing(&self) -> bool {
        self.closing.is_some()
    }

    /// Whether nothing was received that says what the connection is for.
    fn is_silent(&self) -> bool {
        matches!(self.role, Role::New) && !self.is_closing()
    }

    /// Whether the connection can be dropped.
    fn finished(&self) -> bool {
        self.closing
            .is_some_and(|since| self.out.is_empty() || since.elapsed() >= LINGER)
            || self.is_silent() && self.opened.elapsed() >= SILENCE
    }

    /// The terminal behind this connection, if it follows the session.
    pub fn terminal(&self) -> Option<&Attached> {
        match &self.role {
            Role::Attached(a) if !self.is_closing() => Some(a),
            _ => None,
        }
    }
}

/// Every connection of the session.
#[derive(Default)]
pub struct Clients {
    pub list: Vec<Client>,
    next_id: u64,
    rank: u64,
}

impl Clients {
    /// Keep a new connection, unless all the places are taken by busy ones.
    pub fn add(&mut self, stream: UnixStream) {
        if stream.set_nonblocking(true).is_err() || !self.make_room() {
            return;
        }
        self.next_id += 1;
        self.list.push(Client {
            id: self.next_id,
            stream,
            reader: FrameReader::default(),
            out: Queue::default(),
            role: Role::New,
            opened: Instant::now(),
            closing: None,
        });
    }

    /// Free a place if none is left, at the cost of the oldest silent connection.
    fn make_room(&mut self) -> bool {
        if self.list.len() < MAX_CLIENTS {
            return true;
        }
        let oldest = self.list.iter().position(Client::is_silent);
        oldest.map(|at| self.list.remove(at)).is_some()
    }

    /// The connection numbered `id`, if it is still there.
    pub fn get(&mut self, id: u64) -> Option<&mut Client> {
        self.list.iter_mut().find(|c| c.id == id)
    }

    /// Drop the connection numbered `id` at once.
    pub fn remove(&mut self, id: u64) {
        self.list.retain(|c| c.id != id);
    }

    /// Drop the connections that are closed and flushed, or silent for too long.
    pub fn sweep(&mut self) {
        self.list.retain(|c| !c.finished());
    }

    /// The rank of whoever attached or typed last.
    pub fn next_rank(&mut self) -> u64 {
        self.rank += 1;
        self.rank
    }

    /// The interactive terminal that sets the size.
    pub fn leader(&self) -> Option<u64> {
        self.list
            .iter()
            .filter_map(|c| Some((c.terminal().filter(|a| !a.read_only)?.rank, c.id)))
            .max()
            .map(|(_, id)| id)
    }

    /// The size the leader asks for.
    pub fn leader_size(&self) -> Option<(u16, u16)> {
        let id = self.leader()?;
        let client = self.list.iter().find(|c| c.id == id)?;
        client.terminal().map(|a| (a.rows, a.cols))
    }

    /// The ids of the connections that follow the session.
    pub fn attached(&self) -> Vec<u64> {
        self.list
            .iter()
            .filter(|c| c.terminal().is_some())
            .map(|c| c.id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer that takes `room` bytes and then blocks.
    struct Narrow {
        got: Vec<u8>,
        room: usize,
    }

    impl Write for Narrow {
        /// Take what still fits.
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let n = b.len().min(self.room);
            if n == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.room -= n;
            self.got.extend_from_slice(&b[..n]);
            Ok(n)
        }

        /// Nothing is buffered.
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Past the limit the output goes, a half written frame and the events stay.
    #[test]
    fn lag_keeps_the_stream_well_formed() {
        let mut queue = Queue::default();
        queue.push_output(vec![1; 10], 5);
        let mut socket = Narrow {
            got: Vec::new(),
            room: 4,
        };
        queue.flush(&mut socket).unwrap();
        queue.push_output(vec![2; 10], 7);
        queue.push(vec![3; 2]);
        queue.push_output(vec![4; LAG_LIMIT], 9);
        queue.push_output(vec![5; 10], 11);
        assert!(queue.is_lagging());
        socket.room = usize::MAX;
        queue.flush(&mut socket).unwrap();
        assert_eq!(socket.got, [vec![1; 10], vec![3; 2]].concat());
        assert_eq!((queue.total, queue.output), (0, 0));
        assert_eq!(queue.take_lag(), Some(7));
    }

    /// The last interactive terminal to act leads; watchers never do.
    #[test]
    fn the_latest_interactive_terminal_leads() {
        let mut clients = Clients::default();
        let mut peers = Vec::new();
        for read_only in [false, false, true] {
            let (ours, theirs) = UnixStream::pair().unwrap();
            clients.add(ours);
            peers.push(theirs);
            let rank = clients.next_rank();
            let client = clients.list.last_mut().unwrap();
            let cols = client.id as u16;
            client.role = Role::Attached(Attached {
                read_only,
                rows: 1,
                cols,
                rank,
            });
        }
        assert_eq!(clients.leader_size(), Some((1, 2)));
        clients.get(2).unwrap().close();
        assert_eq!(clients.leader(), Some(1));
        clients.remove(1);
        assert_eq!(clients.leader(), None);
    }

    /// `count` new connections and their peers.
    fn connections(clients: &mut Clients, count: usize) -> Vec<UnixStream> {
        (0..count)
            .map(|_| {
                let (ours, theirs) = UnixStream::pair().unwrap();
                clients.add(ours);
                theirs
            })
            .collect()
    }

    /// A full table gives up its oldest silent connection, never a busy one.
    #[test]
    fn connections_are_limited() {
        let mut clients = Clients::default();
        let peers = connections(&mut clients, MAX_CLIENTS);
        clients.list[0].role = Role::Request;
        let _new = connections(&mut clients, 1);
        assert_eq!(clients.list.len(), MAX_CLIENTS);
        assert_eq!((&peers[1]).read(&mut [0]).unwrap(), 0);
        assert!(clients.get(1).is_some());
        for client in &mut clients.list {
            client.role = Role::Request;
        }
        let refused = connections(&mut clients, 1);
        assert_eq!((&refused[0]).read(&mut [0]).unwrap(), 0);
    }

    /// Only a connection that said nothing expires.
    #[test]
    fn silent_connections_expire() {
        let mut clients = Clients::default();
        let _peers = connections(&mut clients, 3);
        clients.list[1].role = Role::Request;
        for client in &mut clients.list[..2] {
            client.opened -= SILENCE;
        }
        clients.sweep();
        let left: Vec<_> = clients.list.iter().map(|c| c.id).collect();
        assert_eq!(left, [2, 3]);
    }
}
