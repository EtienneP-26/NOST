//! Interactive client attached to a session.
//!
//! One thread and `poll(2)`: keys go to the session, its output goes to the
//! user's terminal, and a [`Menu`] may cover the screen for a while.

pub mod input;
pub mod menu;
pub mod term;

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use signal_hook::consts::SIGWINCH;
use signal_hook::{SigId, low_level};

use self::input::{Action, InputFilter};
use self::menu::{Menu, MenuResult};
use self::term::RawMode;
use crate::config::{Config, Keys};
use crate::error::{Code, Error};
use crate::proto::{self, Attach, Event, FrameReader, Reply, Request};
use crate::seq::{self, Tracker};
use crate::{ipc, paths, replay};

/// Save and restore the title of the user's terminal.
const TITLE_PUSH: &[u8] = b"\x1b[22;0t";
const TITLE_POP: &[u8] = b"\x1b[23;0t";
/// Ends a sequence that the output left unfinished.
const CAN: u8 = 0x18;
/// Unwritten bytes above which the source is no longer read.
const BACKLOG: usize = 256 << 10;
/// Most bytes written to the terminal at once, so that it never blocks for long.
const CHUNK: usize = 4096;
/// Output kept behind a menu before the menu closes by itself.
const MENU_BUFFER: usize = 8 << 20;
/// Time a session has to answer when we connect to it.
const ANSWER: Duration = Duration::from_secs(10);

/// How to attach.
pub struct Opts {
    pub read_only: bool,
}

/// Lines already shown of each session, by session id.
type Seen = HashMap<String, u64>;

/// Attach to session `name` until the user leaves, following switches.
pub fn attach(name: &str, opts: Opts, cfg: &Config) -> Result<(), Error> {
    term::require_tty()?;
    let winch = Winch::new().map_err(terminal_error)?;
    let mut seen = Seen::new();
    let first = Link::open(name, &opts, &seen)?;
    let mut screen = Screen::enter(winch)?;
    let outcome = follow(first, &mut screen, &mut seen, &opts, cfg);
    drop(screen);
    let (failure, farewell) = outcome?;
    if let Some(e) = failure {
        eprintln!("warning: could not switch: {}", seq::printable(&e.msg));
    }
    eprintln!("[nost] {farewell}");
    Ok(())
}

/// What to tell the user who is back in the shell that started us.
fn farewell(name: &str, ended: bool) -> String {
    // The session may have been renamed since we entered it.
    let known = paths::find(name).is_some();
    match (ended, known) {
        (true, true) => format!("session '{name}' has ended; remove it with: nost stop {name}"),
        (false, true) => format!("detached from '{name}'; come back with: nost open {name}"),
        (true, false) => "the session has ended; see the others with: nost list".into(),
        (false, false) => "detached; see your sessions with: nost list".into(),
    }
}

/// Stay attached from session to session; return why a switch failed, if one did,
/// and the message to leave with.
fn follow(
    mut link: Link,
    screen: &mut Screen,
    seen: &mut Seen,
    opts: &Opts,
    cfg: &Config,
) -> Result<(Option<Error>, String), Error> {
    let mut failure = None;
    loop {
        let (id, name) = (link.id.clone(), link.name.clone());
        let left = View::new(link, opts, &cfg.keys).run(screen);
        screen.park(left.as_ref().ok().and_then(|l| l.last_row));
        let left = left?;
        let Some((target, line)) = left.next else {
            return Ok((failure, farewell(&name, left.ended)));
        };
        seen.insert(id, line);
        link = go_to(&target, &name, opts, seen, &mut failure)?;
    }
}

/// Attach to `target`, or back to `old` if that fails, keeping the reason.
fn go_to(
    target: &str,
    old: &str,
    opts: &Opts,
    seen: &Seen,
    failure: &mut Option<Error>,
) -> Result<Link, Error> {
    Link::open(target, opts, seen).or_else(|e| {
        *failure = Some(e);
        Link::open(old, opts, seen)
    })
}

/// An attached connection.
struct Link {
    name: String,
    id: String,
    stream: UnixStream,
    reader: FrameReader,
    /// The frame that showed that the session accepted us.
    first: Option<(u8, Vec<u8>)>,
}

impl Link {
    /// Attach to session `name` and wait for its first frame.
    fn open(name: &str, opts: &Opts, seen: &Seen) -> Result<Link, Error> {
        let id = identity(name)?;
        let mut stream = ipc::connect(name)?;
        let hello = hello(opts, seen.get(&id).copied())?;
        stream.write_all(&hello).map_err(|_| lost(name))?;
        let (reader, first) = first_frame(&mut stream, name)?;
        stream.set_nonblocking(true).map_err(|_| lost(name))?;
        Ok(Link {
            name: name.into(),
            id,
            stream,
            reader,
            first: Some(first),
        })
    }
}

/// The id of session `name`, which survives a rename.
fn identity(name: &str) -> Result<String, Error> {
    match ipc::request(name, &Request::Info, Some(ANSWER))? {
        Reply::Info(info) => Ok(info.id),
        _ => Err(lost(name)),
    }
}

/// The frame that asks to be attached.
fn hello(opts: &Opts, seen_line: Option<u64>) -> Result<Vec<u8>, Error> {
    let (rows, cols) = term::size()?;
    let attach = Attach {
        proto: proto::VERSION,
        rows,
        cols,
        read_only: opts.read_only,
        seen_line,
    };
    proto::encode_json(proto::ATTACH, &attach)
}

/// Read up to the first frame; a refusal becomes its error.
fn first_frame(stream: &mut UnixStream, name: &str) -> Result<(FrameReader, (u8, Vec<u8>)), Error> {
    let mut reader = FrameReader::default();
    let mut chunk = [0; CHUNK];
    stream
        .set_read_timeout(Some(ANSWER))
        .map_err(|_| lost(name))?;
    loop {
        if let Some(frame) = reader.next()? {
            accepted(&frame, name)?;
            return Ok((reader, frame));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(lost(name)),
            Ok(n) => reader.push(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(lost(name)),
        }
    }
}

/// A response as first frame is a refusal: report its error.
fn accepted((ty, payload): &(u8, Vec<u8>), name: &str) -> Result<(), Error> {
    if *ty != proto::RESPONSE {
        return Ok(());
    }
    proto::decode_json::<proto::Response>(payload)?.into_result()?;
    Err(lost(name))
}

/// The session stopped talking to us.
fn lost(name: &str) -> Error {
    let msg = format!("session '{name}' closed the connection");
    Error::new(Code::Other, msg).with_hint("nost list")
}

/// A failure to watch or set up the user's terminal.
fn terminal_error(e: io::Error) -> Error {
    Error::new(Code::Other, format!("cannot set up the terminal: {e}"))
}

/// Readable after the terminal changed size.
struct Winch {
    pipe: UnixStream,
    id: SigId,
}

impl Winch {
    /// Start watching `SIGWINCH`.
    fn new() -> io::Result<Winch> {
        let (pipe, writer) = UnixStream::pair()?;
        pipe.set_nonblocking(true)?;
        let id = low_level::pipe::register(SIGWINCH, writer)?;
        Ok(Winch { pipe, id })
    }

    /// Forget the signals received so far.
    fn drain(&mut self) {
        while matches!(self.pipe.read(&mut [0; 64]), Ok(n) if n > 0) {}
    }
}

impl Drop for Winch {
    /// Stop watching.
    fn drop(&mut self) {
        low_level::unregister(self.id);
    }
}

/// The user's terminal, raw while this exists.
struct Screen {
    raw: RawMode,
    winch: Winch,
    /// Follows everything written, to know the state of the terminal.
    tracker: Tracker,
    /// Bytes not written yet.
    out: Vec<u8>,
}

impl Screen {
    /// Take the terminal and save its title.
    fn enter(winch: Winch) -> Result<Screen, Error> {
        let mut screen = Screen {
            raw: RawMode::enter(replay::reset)?,
            winch,
            tracker: Tracker::default(),
            out: Vec::new(),
        };
        screen.out.extend_from_slice(TITLE_PUSH);
        Ok(screen)
    }

    /// Queue bytes for the terminal.
    fn write(&mut self, b: &[u8]) {
        self.tracker.feed(b);
        self.raw.set_alt_screen(self.tracker.alt_screen());
        self.out.extend_from_slice(b);
    }

    /// Write one chunk of the queue; false when the terminal is gone.
    fn flush_some(&mut self) -> bool {
        let chunk = &self.out[..self.out.len().min(CHUNK)];
        match rustix::io::write(io::stdout(), chunk) {
            Ok(n) => {
                self.out.drain(..n);
                true
            }
            Err(e) => e == rustix::io::Errno::INTR || e == rustix::io::Errno::AGAIN,
        }
    }

    /// Write the whole queue, unless the terminal is gone.
    fn flush_all(&mut self) {
        while !self.out.is_empty() && self.flush_some() {}
    }

    /// Drop what was not written, to leave without waiting.
    fn discard(&mut self) {
        self.out.clear();
        self.out.push(CAN);
    }

    /// Draw a menu over whatever is shown.
    fn cover(&mut self, menu: &Menu) {
        if !self.tracker.is_ground() {
            self.write(&[CAN]);
        }
        self.write(&menu.draw());
    }

    /// Reset the modes and put the cursor under the text of the session.
    fn park(&mut self, last_row: Option<u16>) {
        let row = last_row.unwrap_or_else(|| term::size().map_or(1, |(rows, _)| rows));
        let mut bytes = replay::reset(self.tracker.alt_screen());
        bytes.extend_from_slice(format!("\x1b[{row};1H\r\n").as_bytes());
        self.write(&bytes);
        self.flush_all();
    }
}

impl Drop for Screen {
    /// Give the title back; [`RawMode`] then restores the rest.
    fn drop(&mut self) {
        self.out.extend_from_slice(TITLE_POP);
        self.flush_all();
    }
}

/// How the client left one session.
#[derive(Default)]
struct Left {
    /// Last row with text, when the session told it.
    last_row: Option<u16>,
    /// Session to switch to, and the line this one was at.
    next: Option<(String, u64)>,
    /// The program of the session has ended.
    ended: bool,
}

/// A menu asked for or shown.
struct Overlay {
    help: bool,
    /// `None` until the repaint arrives.
    menu: Option<Menu>,
    /// What restores the screen.
    repaint: Vec<u8>,
    /// Output received while the menu was shown.
    later: Vec<u8>,
    /// Keys typed before the menu was shown.
    keys: Vec<u8>,
}

/// Which descriptors have something to do.
struct Ready {
    signal: bool,
    winch: bool,
    socket_in: bool,
    socket_out: bool,
    stdin: bool,
    stdout: bool,
}

/// The client while attached to one session.
struct View {
    link: Link,
    keys: Keys,
    filter: InputFilter,
    read_only: bool,
    /// Frames not sent yet.
    send: Vec<u8>,
    overlay: Option<Overlay>,
    /// Session to go to once detached.
    target: Option<String>,
    /// We asked to detach: input is left for whoever comes next.
    leaving: bool,
    closed: bool,
    /// A snapshot was already written.
    painted: bool,
}

impl View {
    /// Start on a fresh connection.
    fn new(link: Link, opts: &Opts, keys: &Keys) -> View {
        View {
            link,
            keys: keys.clone(),
            filter: InputFilter::new(keys),
            read_only: opts.read_only,
            send: Vec::new(),
            overlay: None,
            target: None,
            leaving: false,
            closed: false,
            painted: false,
        }
    }

    /// Move bytes both ways until the session or the user ends it.
    fn run(mut self, screen: &mut Screen) -> Result<Left, Error> {
        let mut next = self.link.first.take();
        loop {
            while let Some((ty, payload)) = next {
                if let Some(left) = self.frame(ty, payload, screen)? {
                    return Ok(left);
                }
                next = self.link.reader.next()?;
            }
            if self.closed {
                return Err(lost(&self.link.name));
            }
            let ready = self.wait(screen)?;
            if !self.serve(&ready, screen)? {
                return Ok(Left::default());
            }
            next = self.link.reader.next()?;
        }
    }

    /// Sleep until a descriptor is ready or held input is due.
    fn wait(&self, screen: &Screen) -> Result<Ready, Error> {
        let typing = !self.leaving && self.send.len() < BACKLOG;
        let (stdin, stdout) = (io::stdin(), io::stdout());
        let mut fds = [
            PollFd::from_borrowed_fd(screen.raw.signal_fd(), PollFlags::IN),
            PollFd::from_borrowed_fd(screen.winch.pipe.as_fd(), PollFlags::IN),
            PollFd::from_borrowed_fd(self.link.stream.as_fd(), self.socket_events(screen)),
            PollFd::new(&stdout, when(!screen.out.is_empty(), PollFlags::OUT)),
            PollFd::new(&stdin, PollFlags::IN),
        ];
        // Stdin goes last: unwanted, it must not wake us with a hang up.
        let used = fds.len() - usize::from(!typing);
        let due = self.filter.deadline();
        let timeout = due.map(|d| d.saturating_duration_since(Instant::now()));
        let timeout = timeout.and_then(|t| Timespec::try_from(t).ok());
        poll(&mut fds[..used], timeout.as_ref())?;
        Ok(readiness(&fds))
    }

    /// What we want from the socket now.
    fn socket_events(&self, screen: &Screen) -> PollFlags {
        when(screen.out.len() < BACKLOG, PollFlags::IN)
            | when(!self.send.is_empty(), PollFlags::OUT)
    }

    /// Do what is ready; false when the client must leave.
    fn serve(&mut self, ready: &Ready, screen: &mut Screen) -> Result<bool, Error> {
        if ready.signal {
            screen.discard();
            return Ok(false);
        }
        if ready.winch {
            self.resized(screen)?;
        }
        self.exchange(ready);
        if ready.stdout && !screen.flush_some() {
            return Ok(false);
        }
        if ready.stdin && !self.read_input(screen) {
            return Ok(false);
        }
        let held = self.filter.flush(Instant::now());
        self.act(held, screen);
        Ok(true)
    }

    /// Move bytes on the socket, as far as it is ready.
    fn exchange(&mut self, ready: &Ready) {
        if ready.socket_in {
            self.receive();
        }
        if ready.socket_out {
            self.transmit();
        }
    }

    /// Take what the session sent.
    fn receive(&mut self) {
        let mut chunk = [0; 64 << 10];
        match self.link.stream.read(&mut chunk) {
            Ok(0) => self.closed = true,
            Ok(n) => self.link.reader.push(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) => self.closed = true,
        }
    }

    /// Send what the socket takes.
    fn transmit(&mut self) {
        match self.link.stream.write(&self.send) {
            Ok(n) => {
                self.send.drain(..n);
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            // The read side reports the loss.
            Err(_) => self.send.clear(),
        }
    }

    /// Take what the user typed; false when the terminal is gone.
    fn read_input(&mut self, screen: &mut Screen) -> bool {
        let mut chunk = [0; CHUNK];
        match rustix::io::read(io::stdin(), &mut chunk) {
            Ok(0) => false,
            Ok(n) => {
                let actions = self.filter.push(&chunk[..n], Instant::now());
                self.act(actions, screen);
                true
            }
            Err(e) => e == rustix::io::Errno::INTR || e == rustix::io::Errno::AGAIN,
        }
    }

    /// Carry out what the input asks for.
    fn act(&mut self, actions: Vec<Action>, screen: &mut Screen) {
        for action in actions {
            if self.leaving {
                return;
            }
            match action {
                Action::Forward(b) => self.forward(b, screen),
                Action::Detach => self.leave(screen),
                Action::Switch => self.ask_menu(false),
                Action::Help => self.ask_menu(true),
            }
        }
    }

    /// Bytes go to the menu if there is one, else to the program.
    fn forward(&mut self, b: Vec<u8>, screen: &mut Screen) {
        match &mut self.overlay {
            Some(overlay) if !seq::is_terminal_reply(&b) => match overlay.menu {
                Some(_) => self.menu_keys(&b, screen),
                None => overlay.keys.extend_from_slice(&b),
            },
            _ if self.read_only => {}
            _ => {
                for part in b.chunks(proto::MAX_INPUT) {
                    self.send.extend(proto::encode(proto::INPUT, part));
                }
            }
        }
    }

    /// Ask for the repaint that must come before a menu.
    fn ask_menu(&mut self, help: bool) {
        if self.overlay.is_some() {
            return;
        }
        self.send.extend(proto::encode(proto::GET_REPAINT, &[]));
        self.overlay = Some(Overlay {
            help,
            menu: None,
            repaint: Vec::new(),
            later: Vec::new(),
            keys: Vec::new(),
        });
    }

    /// The repaint arrived: show the menu over the screen.
    fn open_menu(&mut self, repaint: Vec<u8>, screen: &mut Screen) -> Result<(), Error> {
        let (rows, cols) = term::size()?;
        let Some(overlay) = self.overlay.as_mut().filter(|o| o.menu.is_none()) else {
            return Ok(());
        };
        let menu = if overlay.help {
            Menu::help(&self.keys, rows, cols)
        } else {
            session_menu(&self.link, rows, cols)
        };
        screen.cover(&menu);
        overlay.menu = Some(menu);
        overlay.repaint = repaint;
        let keys = std::mem::take(&mut overlay.keys);
        self.menu_keys(&keys, screen);
        Ok(())
    }

    /// Give keys to the shown menu.
    fn menu_keys(&mut self, b: &[u8], screen: &mut Screen) {
        let Some(menu) = self.overlay.as_mut().and_then(|o| o.menu.as_mut()) else {
            return;
        };
        match menu.input(b) {
            MenuResult::Pending => screen.write(&menu.draw()),
            MenuResult::Close => {
                let typed = menu.leftover();
                self.close_menu(screen);
                self.forward(typed, screen);
            }
            MenuResult::Pick(name) => {
                self.target = Some(name);
                self.leave(screen);
            }
        }
    }

    /// Put the screen of the session back.
    fn close_menu(&mut self, screen: &mut Screen) {
        if let Some(overlay) = self.overlay.take()
            && overlay.menu.is_some()
        {
            screen.write(&overlay.repaint);
            screen.write(&overlay.later);
        }
    }

    /// Ask the session to let us go; it answers with `Detached`.
    fn leave(&mut self, screen: &mut Screen) {
        self.close_menu(screen);
        self.send.extend(proto::encode(proto::DETACH, &[]));
        self.leaving = true;
    }

    /// Tell the session the new size.
    fn resized(&mut self, screen: &mut Screen) -> Result<(), Error> {
        screen.winch.drain();
        self.close_menu(screen);
        screen.tracker.resized();
        let (rows, cols) = term::size()?;
        let size = proto::resize_payload(rows, cols);
        self.send.extend(proto::encode(proto::RESIZE, &size));
        Ok(())
    }

    /// Handle one frame of the session.
    fn frame(
        &mut self,
        ty: u8,
        payload: Vec<u8>,
        screen: &mut Screen,
    ) -> Result<Option<Left>, Error> {
        match ty {
            proto::OUTPUT => self.output(&payload, screen),
            proto::SNAPSHOT => self.snapshot(payload, screen),
            proto::REPAINT => self.open_menu(payload, screen)?,
            proto::EVENT => return Ok(self.event(proto::decode_json(&payload)?, screen)),
            _ => return Err(lost(&self.link.name)),
        }
        Ok(None)
    }

    /// Show live output, or keep it while a menu covers the screen.
    fn output(&mut self, b: &[u8], screen: &mut Screen) {
        match self.overlay.as_mut().filter(|o| o.menu.is_some()) {
            Some(overlay) => {
                overlay.later.extend_from_slice(b);
                if overlay.later.len() > MENU_BUFFER {
                    self.close_menu(screen);
                }
            }
            None => screen.write(b),
        }
    }

    /// Show a replay; one that follows lag starts from a reset terminal.
    fn snapshot(&mut self, payload: Vec<u8>, screen: &mut Screen) {
        let mut bytes = Vec::new();
        if std::mem::replace(&mut self.painted, true) {
            bytes = replay::reset(screen.tracker.alt_screen());
        }
        bytes.extend(payload);
        match self.overlay.as_mut().filter(|o| o.menu.is_some()) {
            Some(overlay) => {
                overlay.repaint = bytes;
                overlay.later.clear();
            }
            None => screen.write(&bytes),
        }
    }

    /// Obey an event; some end the stay in this session.
    fn event(&mut self, event: Event, screen: &mut Screen) -> Option<Left> {
        match event {
            Event::Switch { target } => {
                self.target = Some(target);
                if !self.leaving {
                    self.leave(screen);
                }
                None
            }
            Event::Detached { line, last_row } => {
                let next = self.target.take().map(|t| (t, line));
                Some(self.left(last_row, next, screen))
            }
            Event::Ended { last_row, .. } => Some(Left {
                ended: true,
                ..self.left(last_row, None, screen)
            }),
        }
    }

    /// Uncover the screen and report how we leave.
    fn left(&mut self, last_row: u16, next: Option<(String, u64)>, screen: &mut Screen) -> Left {
        self.close_menu(screen);
        Left {
            last_row: Some(last_row),
            next,
            ended: false,
        }
    }
}

/// The list of sessions, the attached one marked even if it was renamed.
fn session_menu(link: &Link, rows: u16, cols: u16) -> Menu {
    let sessions = ipc::list();
    let current = sessions.iter().find(|s| s.id == link.id);
    let current = current.map_or_else(|| link.name.clone(), |s| s.name.clone());
    Menu::switch(sessions, &current, rows, cols)
}

/// `flags` if `on`, else nothing.
fn when(on: bool, flags: PollFlags) -> PollFlags {
    if on { flags } else { PollFlags::empty() }
}

/// `poll(2)`, where a signal is not a failure.
fn poll(fds: &mut [PollFd<'_>], timeout: Option<&Timespec>) -> Result<(), Error> {
    match rustix::event::poll(fds, timeout) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(terminal_error(e.into())),
    }
}

/// Read the answer of `poll`: signal, resize, socket, stdout and stdin.
fn readiness(fds: &[PollFd<'_>; 5]) -> Ready {
    let gone = PollFlags::HUP | PollFlags::ERR;
    let has = |i: usize, flags: PollFlags| fds[i].revents().intersects(flags);
    Ready {
        signal: has(0, PollFlags::IN),
        winch: has(1, PollFlags::IN),
        socket_in: has(2, PollFlags::IN | gone),
        socket_out: has(2, PollFlags::OUT),
        stdout: has(3, PollFlags::OUT | gone),
        stdin: has(4, PollFlags::IN | gone),
    }
}
