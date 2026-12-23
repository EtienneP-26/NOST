//! What clients ask of a session: requests, attach and the frames of attached terminals.

use std::fs;
use std::time::Instant;

use super::Session;
use super::clients::{Attached, Role};
use crate::error::{Code, Error};
use crate::proto::{self, Event, Reply, Request, Response};
use crate::{ipc, paths, replay, seq};

impl Session {
    /// Act on one frame of a connection, according to what the connection is for.
    pub(super) fn frame(&mut self, id: u64, ty: u8, payload: Vec<u8>) {
        let Some(client) = self.clients.get(id).filter(|c| !c.is_closing()) else {
            return;
        };
        match (&client.role, ty) {
            (Role::New, proto::REQUEST) => self.request(id, &payload),
            (Role::New, proto::ATTACH) => self.attach(id, &payload),
            (Role::Attached(_), proto::INPUT) => self.typed(id, payload),
            (Role::Attached(_), proto::RESIZE) => self.resized(id, &payload),
            (Role::Attached(_), proto::DETACH) => self.detach(id),
            (Role::Attached(_), proto::GET_REPAINT) => self.repaint(id),
            _ => self.clients.remove(id),
        }
    }

    /// Answer the single request of a connection.
    fn request(&mut self, id: u64, payload: &[u8]) {
        if let Some(client) = self.clients.get(id) {
            client.role = Role::Request;
        }
        match proto::decode_request(payload) {
            // Answered by the shutdown, once the socket is gone.
            Ok(Request::Stop) => self.stop = Some(Some(id)),
            // Answered once the condition holds.
            Ok(Request::Wait { cond, timeout_ms }) => self.start_wait(id, cond, timeout_ms),
            Ok(request) => {
                let answer = self.answer(request);
                self.respond(id, answer);
            }
            Err(e) => {
                let e = self.refusal(e);
                self.respond(id, Err(e));
            }
        }
    }

    /// Carry out a request other than `Stop` and `Wait`, answered later.
    fn answer(&mut self, request: Request) -> Result<Reply, Error> {
        match request {
            Request::Info => Ok(Reply::Info(self.info())),
            Request::Rename { new } => self.rename(new),
            Request::SwitchLeader { target } => self.switch_leader(target),
            Request::DetachLeader => Ok(self.detach_each(self.clients.leader())),
            Request::DetachAll => Ok(self.detach_each(self.clients.attached())),
            Request::Send { items, full } => self.send(items, full),
            Request::Read {
                lines,
                screen,
                since_last,
            } => Ok(self.read(lines, screen, since_last)),
            Request::Stop | Request::Wait { .. } => Ok(Reply::Done),
        }
    }

    /// Queue the response of a connection and close it.
    pub(super) fn respond(&mut self, id: u64, answer: Result<Reply, Error>) {
        let response = answer.map_or_else(Response::from, Response::Ok);
        if let Some(client) = self.clients.get(id) {
            match proto::encode_json(proto::RESPONSE, &response) {
                Ok(frame) => client.out.push(frame),
                Err(e) => eprintln!("nost session: {e}"),
            }
            client.close();
        }
    }

    /// The error to send: a version mismatch says how to reach this session.
    fn refusal(&self, e: Error) -> Error {
        if e.code != Code::Version {
            return e;
        }
        let pid = rustix::process::getpid().as_raw_nonzero().get();
        proto::version_error(pid, &self.name)
    }

    /// Turn a connection into an attached terminal: size, snapshot, then live output.
    fn attach(&mut self, id: u64, payload: &[u8]) {
        let attach = match proto::decode_attach(payload) {
            Ok(attach) => attach,
            Err(e) => {
                let e = self.refusal(e);
                return self.respond(id, Err(e));
            }
        };
        let rank = self.clients.next_rank();
        if let Some(client) = self.clients.get(id) {
            client.role = Role::Attached(Attached {
                read_only: attach.read_only,
                rows: attach.rows,
                cols: attach.cols,
                rank,
            });
        }
        self.apply_size();
        let oldest = self.replay_start();
        self.snapshot(id, attach.seen_line.unwrap_or(oldest));
        if self.exit.is_some() {
            self.event(id, &self.ended_event());
        }
    }

    /// The first line a full replay starts from.
    fn replay_start(&self) -> u64 {
        self.emu.scrolled().saturating_sub(self.replay as u64)
    }

    /// Queue the history from `from` and the screen, shortened until it fits a frame.
    fn snapshot(&mut self, id: u64, mut from: u64) {
        let mut bytes = replay::snapshot(&mut self.emu, from, &self.tracker);
        while bytes.len() > proto::MAX_FRAME && from < self.emu.scrolled() {
            from += (self.emu.scrolled() - from).div_ceil(2);
            bytes = replay::snapshot(&mut self.emu, from, &self.tracker);
        }
        if let Some(client) = self.clients.get(id)
            && bytes.len() <= proto::MAX_FRAME
        {
            client.out.push(proto::encode(proto::SNAPSHOT, &bytes));
        }
    }

    /// Replace the output a slow client lost by one snapshot.
    pub(super) fn catch_up(&mut self, id: u64) {
        let lag = self.clients.get(id).and_then(|c| c.out.take_lag());
        if let Some(from) = lag {
            let from = from.max(self.replay_start());
            self.snapshot(id, from);
        }
    }

    /// Tell a terminal something, after the output it is still owed.
    pub(super) fn event(&mut self, id: u64, event: &Event) {
        self.catch_up(id);
        if let Some(client) = self.clients.get(id) {
            match proto::encode_json(proto::EVENT, event) {
                Ok(frame) => client.out.push(frame),
                Err(e) => eprintln!("nost session: {e}"),
            }
        }
    }

    /// Input of a terminal: watchers and stray terminal replies are dropped.
    fn typed(&mut self, id: u64, data: Vec<u8>) {
        let leads = self.clients.leader() == Some(id);
        let reply = seq::is_terminal_reply(&data);
        let rank = self.clients.next_rank();
        let Some(client) = self.clients.get(id) else {
            return;
        };
        let Role::Attached(terminal) = &mut client.role else {
            return;
        };
        if terminal.read_only || (reply && !leads) {
            return;
        }
        if !reply {
            terminal.rank = rank;
            self.apply_size();
        }
        self.human_input(data);
    }

    /// What a person typed.
    fn human_input(&mut self, data: Vec<u8>) {
        if data.iter().any(|&b| b == b'\r' || b == b'\n') {
            self.handoff = None;
        }
        self.agent.human(&data);
        self.push_input(data, Instant::now());
    }

    /// A terminal changed size; it only matters if it leads.
    fn resized(&mut self, id: u64, payload: &[u8]) {
        let Ok((rows, cols)) = proto::parse_resize(payload) else {
            return self.clients.remove(id);
        };
        if let Some(client) = self.clients.get(id)
            && let Role::Attached(terminal) = &mut client.role
        {
            (terminal.rows, terminal.cols) = (rows, cols);
        }
        self.apply_size();
    }

    /// Say goodbye to a terminal and close its connection.
    fn detach(&mut self, id: u64) {
        let event = Event::Detached {
            line: self.emu.scrolled(),
            last_row: self.emu.last_row(),
        };
        self.event(id, &event);
        if let Some(client) = self.clients.get(id) {
            client.close();
        }
        self.apply_size();
    }

    /// Detach the given terminals.
    fn detach_each(&mut self, ids: impl IntoIterator<Item = u64>) -> Reply {
        for id in ids {
            self.detach(id);
        }
        Reply::Done
    }

    /// Send the visible screen as it is now.
    fn repaint(&mut self, id: u64) {
        self.catch_up(id);
        let bytes = replay::repaint(&mut self.emu, &self.tracker);
        if let Some(client) = self.clients.get(id)
            && bytes.len() <= proto::MAX_FRAME
        {
            client.out.push(proto::encode(proto::REPAINT, &bytes));
        }
    }

    /// Ask the leading terminal to go to another session; it then detaches itself.
    fn switch_leader(&mut self, target: String) -> Result<Reply, Error> {
        paths::valid_name(&target)?;
        let Some(id) = self.clients.leader() else {
            return Err(Error::new(Code::NotPossible, "no terminal is attached"));
        };
        self.event(id, &Event::Switch { target });
        Ok(Reply::Done)
    }

    /// Move the socket to a new name that no session holds.
    fn rename(&mut self, new: String) -> Result<Reply, Error> {
        paths::valid_name(&new)?;
        let lock = paths::lock(&self.dir)?;
        let to = ipc::claim(&self.dir, &new, &lock)?;
        fs::rename(self.socket(), to)
            .map_err(|e| Error::new(Code::Other, format!("cannot rename the session: {e}")))?;
        self.name = new;
        Ok(Reply::Done)
    }
}
