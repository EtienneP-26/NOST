//! Session process: owns the PTY and serves clients.
//!
//! One thread and one `poll` loop: signals, the listener, the PTY master and the connections.

pub mod agent;
pub mod clients;
pub mod requests;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::process::{Pid, WaitOptions};
use signal_hook::consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM};

use self::clients::Clients;
use crate::config::Config;
use crate::emu::Emulator;
use crate::error::{Code, Error};
use crate::proto::{self, Event, Reply, SessionInfo};
use crate::pty::Pty;
use crate::seq::{Osc52Filter, Tracker};
use crate::spawn::{Answer, Handoff, SessionSpec};
use crate::state::{self, ECHO_CONFIRM, Exit, Kind, Probe, State, Waiting};
use crate::{ipc, paths, proc};

/// Bytes read from the PTY at once.
const CHUNK: usize = 64 << 10;
/// Bytes read from the PTY in one turn of the loop.
const TURN: usize = 256 << 10;
/// Bytes read at most once the program has ended, in case others keep writing.
const LAST_DRAIN: usize = 4 << 20;
/// Queued input above which terminals are no longer read.
const MAX_PENDING: usize = 1 << 20;
/// Time between two looks at the state.
const TICK: Duration = Duration::from_secs(1);
/// Pause before reading again a terminal that nothing holds open.
const HANGUP_PAUSE: Duration = Duration::from_millis(100);
/// Time the programs have to end after being asked to.
const GRACE: Duration = Duration::from_secs(2);
/// Time a last message has to be taken.
const GOODBYE: Duration = Duration::from_millis(500);
/// Shells whose prompt is recognised.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "fish", "dash", "ksh"];

/// Input waiting for the program.
struct Chunk {
    not_before: Instant,
    data: Vec<u8>,
}

/// Input waiting to be written to the terminal.
#[derive(Default)]
struct Input {
    chunks: VecDeque<Chunk>,
    /// Bytes waiting.
    pending: usize,
}

impl Input {
    /// Queue bytes, not to be written before `not_before`.
    fn push(&mut self, data: Vec<u8>, not_before: Instant) {
        if !data.is_empty() {
            self.pending += data.len();
            self.chunks.push_back(Chunk { not_before, data });
        }
    }

    /// When the next chunk may be written.
    fn due(&self) -> Option<Instant> {
        self.chunks.front().map(|c| c.not_before)
    }

    /// Time of the chunk queued last.
    fn last(&self) -> Option<Instant> {
        self.chunks.back().map(|c| c.not_before)
    }

    /// Write what is due, as far as the terminal takes it.
    fn write(&mut self, to: BorrowedFd) {
        let now = Instant::now();
        while let Some(chunk) = self.chunks.front_mut().filter(|c| c.not_before <= now) {
            match rustix::io::write(to, &chunk.data) {
                Ok(n) => {
                    chunk.data.drain(..n);
                    self.pending -= n;
                    if chunk.data.is_empty() {
                        self.chunks.pop_front();
                    }
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::AGAIN) => return,
                // Nobody will read it.
                Err(_) => return self.clear(),
            }
        }
    }

    /// Forget what was not written.
    fn clear(&mut self) {
        self.chunks.clear();
        self.pending = 0;
    }
}

/// The state of the session and what dates it.
struct Status {
    state: State,
    reason: Option<String>,
    /// Unix seconds, as are the two following.
    since: u64,
    created: u64,
    last_activity: u64,
    active_at: Instant,
    /// Since when the terminal hides what is typed.
    hidden_since: Option<Instant>,
    /// When to look again to confirm that it still does.
    confirm_at: Option<Instant>,
    next_tick: Instant,
}

impl Status {
    /// The status of a session that starts now.
    fn new() -> Self {
        let now = unix_now();
        Self {
            state: State::Working,
            reason: None,
            since: now,
            created: now,
            last_activity: now,
            active_at: Instant::now(),
            hidden_since: None,
            confirm_at: None,
            next_tick: Instant::now() + TICK,
        }
    }

    /// Note that the program or a person did something.
    fn touch(&mut self) {
        self.active_at = Instant::now();
        self.last_activity = unix_now();
    }

    /// Remember since when typing is hidden, from one look at the flags.
    fn sample(&mut self, echo: bool, canonical: bool) {
        if echo || !canonical {
            (self.hidden_since, self.confirm_at) = (None, None);
        } else if self.hidden_since.is_none() {
            let now = Instant::now();
            (self.hidden_since, self.confirm_at) = (Some(now), Some(now + ECHO_CONFIRM));
        }
    }

    /// Whether two looks far enough apart found typing hidden.
    fn hidden(&self) -> bool {
        self.hidden_since
            .is_some_and(|since| since.elapsed() >= ECHO_CONFIRM)
    }

    /// Keep a classification and date a change.
    fn set(&mut self, (state, reason): (State, Option<String>)) {
        if state != self.state {
            self.since = unix_now();
        }
        (self.state, self.reason) = (state, reason);
    }

    /// Whether it is time to classify again; if so, schedule the next time.
    fn due(&mut self) -> bool {
        let now = Instant::now();
        let confirm = self.confirm_at.is_some_and(|at| at <= now);
        let due = confirm || now >= self.next_tick;
        if due {
            self.confirm_at = None;
            self.next_tick = now + TICK;
        }
        due
    }

    /// When the loop must wake up for the state.
    fn wake_at(&self) -> Instant {
        self.confirm_at
            .map_or(self.next_tick, |at| at.min(self.next_tick))
    }
}

/// The read ends of the signal pipes.
struct Signals {
    child: UnixStream,
    quit: UnixStream,
}

/// What `poll` reported.
struct Ready {
    child: bool,
    quit: bool,
    listener: bool,
    master: PollFlags,
    clients: Vec<(u64, PollFlags)>,
}

/// One running session.
struct Session {
    name: String,
    group: Option<String>,
    id: String,
    /// Runtime directory holding the socket.
    dir: PathBuf,
    start_dir: PathBuf,
    command: String,
    kind: Kind,
    /// Present while a person has not yet answered the handoff.
    handoff: Option<Handoff>,
    listener: UnixListener,
    signals: Signals,
    pty: Pty,
    emu: Emulator,
    tracker: Tracker,
    osc52: Option<Osc52Filter>,
    rows: u16,
    cols: u16,
    clients: Clients,
    input: Input,
    agent: agent::Agent,
    /// Set while the terminal is hung up, to not spin on it.
    read_after: Option<Instant>,
    exit: Option<Exit>,
    waiting: Waiting,
    replay: usize,
    status: Status,
    /// Set to stop; holds the connection that asked, if one did.
    stop: Option<Option<u64>>,
}

/// Run a session process, as started by the hidden `__session` command.
pub fn run(cfg: &Config) -> Result<(), Error> {
    let started = read_spec(io::stdin().lock()).and_then(|spec| Session::start(spec, cfg));
    match started {
        Ok(mut session) => {
            answer(Answer::Ok(session.info()));
            session.serve()
        }
        Err(e) => {
            answer(Answer::from(Err(e)));
            Ok(())
        }
    }
}

/// Read the description of the session, up to end of file.
fn read_spec(from: impl Read) -> Result<SessionSpec, Error> {
    let mut input = Vec::new();
    from.take(proto::MAX_FRAME as u64)
        .read_to_end(&mut input)
        .map_err(|e| failed("cannot read the session description", e))?;
    let mut spec: SessionSpec =
        serde_json::from_slice(&input).map_err(|e| failed("malformed session description", e))?;
    paths::valid_name(&spec.name)?;
    spec.group.as_deref().map_or(Ok(()), paths::valid_name)?;
    agent::prepare(&mut spec)?;
    Ok(spec)
}

/// Tell the parent how the start went, then let go of the pipes to it.
fn answer(answer: Answer) {
    let mut out = io::stdout().lock();
    // A parent that left does not need the answer; the session stays usable.
    let _ = serde_json::to_writer(&mut out, &answer)
        .map_err(io::Error::from)
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush());
    if let Ok(null) = File::options().read(true).write(true).open("/dev/null") {
        let _ = rustix::stdio::dup2_stdin(&null);
        let _ = rustix::stdio::dup2_stdout(&null);
    }
}

/// A failure of the session process itself.
fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::new(Code::Other, format!("{what}: {e}"))
}

/// Leave the parent's terminal and adopt the orphans of the programs.
fn detach_process() -> Result<(), Error> {
    rustix::process::setsid().map_err(|e| failed("cannot start a session", e))?;
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
        .map_err(|e| failed("cannot adopt child processes", e))?;
    std::env::set_current_dir("/").map_err(|e| failed("cannot change directory", e))
}

/// Turn signals into readable pipes. Hang-ups are caught and ignored, not set to
/// be ignored, so that programs do not inherit that.
fn watch_signals() -> io::Result<Signals> {
    let pipe = |signals: &[i32]| -> io::Result<UnixStream> {
        let (read, write) = UnixStream::pair()?;
        read.set_nonblocking(true)?;
        for &signal in signals {
            signal_hook::low_level::pipe::register(signal, write.try_clone()?)?;
        }
        Ok(read)
    };
    signal_hook::flag::register(SIGHUP, Arc::new(AtomicBool::new(false)))?;
    Ok(Signals {
        child: pipe(&[SIGCHLD])?,
        quit: pipe(&[SIGTERM, SIGINT])?,
    })
}

/// The program to run: the one asked for, else the user's shell.
fn argv(command: Option<&[String]>) -> Result<Vec<OsString>, Error> {
    match command {
        Some([]) => Err(Error::new(Code::Usage, "empty command")),
        Some(words) => Ok(words.iter().map(OsString::from).collect()),
        None => {
            let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty());
            Ok(vec![shell.unwrap_or_else(|| "/bin/sh".into())])
        }
    }
}

/// Whether the options of a shell leave it reading the terminal: no script, no `-c`.
fn interactive(options: &[String]) -> bool {
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--" | "-" => return options.next().is_none(),
            "--rcfile" | "--init-file" => {
                options.next();
            }
            long if long.starts_with("--") => {
                if long.starts_with("--command") {
                    return false;
                }
            }
            short if short.starts_with(['-', '+']) => {
                if short.contains('c') {
                    return false;
                }
                // `-o name` and `-O name` take the next word.
                if short.ends_with(['o', 'O']) {
                    options.next();
                }
            }
            _ => return false,
        }
    }
    true
}

/// A session is a shell when it runs no command or an interactive known shell.
fn kind(command: Option<&[String]>) -> Kind {
    let shell = |program: &String| {
        let name = Path::new(program).file_name().and_then(|n| n.to_str());
        name.is_some_and(|n| SHELLS.contains(&n))
    };
    match command {
        None => Kind::Shell,
        Some([program, options @ ..]) if shell(program) && interactive(options) => Kind::Shell,
        Some(_) => Kind::Command,
    }
}

/// Sixteen random hexadecimal digits.
fn new_id() -> io::Result<String> {
    let mut bytes = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

/// Start the program on a new terminal.
fn open_pty(spec: &SessionSpec, id: &str, cfg: &Config) -> Result<Pty, Error> {
    let argv = argv(spec.command.as_deref())?;
    let env = [
        ("NOST_SESSION", spec.name.as_str()),
        ("NOST_ID", id),
        ("TERM", cfg.session.term.as_str()),
    ]
    .map(|(key, value)| (OsString::from(key), OsString::from(value)));
    let (rows, cols) = clamp(spec.rows, spec.cols);
    Pty::spawn(&argv, &spec.dir, &env, rows, cols).map_err(|e| {
        let program = argv[0].to_string_lossy().escape_debug().to_string();
        failed(&format!("cannot start '{program}'"), e)
    })
}

/// Keep a size within what the emulator handles; one column cannot hold a wide character.
fn clamp(rows: u16, cols: u16) -> (u16, u16) {
    (rows.clamp(1, 500), cols.clamp(2, 1000))
}

/// Seconds since 1970.
fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

impl Session {
    /// Create the socket and start the program, holding the directory lock.
    fn start(spec: SessionSpec, cfg: &Config) -> Result<Session, Error> {
        detach_process()?;
        let signals = watch_signals().map_err(|e| failed("cannot watch signals", e))?;
        let dir = paths::create_dir()?;
        let lock = paths::lock(&dir)?;
        let listener = ipc::bind(&dir, &spec.name, &lock)?;
        listener
            .set_nonblocking(true)
            .map_err(|e| failed("cannot prepare the socket", e))?;
        let socket = dir.join(format!("{}.sock", spec.name));
        let started = new_id()
            .map_err(|e| failed("cannot make a session id", e))
            .and_then(|id| Ok((open_pty(&spec, &id, cfg)?, id)));
        let (pty, id) = started.inspect_err(|_| {
            // Still under the lock, so nobody has seen this socket.
            let _ = fs::remove_file(socket);
        })?;
        let mut session = Session::new(spec, cfg, id, dir, listener, signals, pty);
        session.begin_handoff();
        Ok(session)
    }

    /// Put together the state of a session that has just started.
    fn new(
        spec: SessionSpec,
        cfg: &Config,
        id: String,
        dir: PathBuf,
        listener: UnixListener,
        signals: Signals,
        pty: Pty,
    ) -> Session {
        let (rows, cols) = clamp(spec.rows, spec.cols);
        let kind = kind(spec.command.as_deref());
        let command = argv(spec.command.as_deref()).unwrap_or_default();
        let command: Vec<_> = command.iter().map(|w| w.to_string_lossy()).collect();
        Session {
            command: command.join(" "),
            kind,
            name: spec.name,
            group: spec.group,
            start_dir: spec.dir,
            handoff: spec.handoff,
            id,
            dir,
            listener,
            signals,
            pty,
            emu: Emulator::new(rows, cols, cfg.history.scrollback),
            tracker: Tracker::default(),
            osc52: (!cfg.clipboard.osc52).then(Osc52Filter::default),
            rows,
            cols,
            clients: Clients::default(),
            input: Input::default(),
            agent: agent::Agent::default(),
            read_after: None,
            exit: None,
            waiting: cfg.waiting.clone(),
            replay: cfg.history.replay,
            status: Status::new(),
            stop: None,
        }
    }

    /// Serve until asked to stop, then end the programs.
    fn serve(&mut self) -> Result<(), Error> {
        let result = loop {
            if self.stop.is_some() {
                break Ok(());
            }
            match self.wait() {
                Ok(ready) => self.turn(ready),
                Err(e) => break Err(failed("cannot wait for events", e)),
            }
        };
        self.shutdown();
        result
    }

    /// Sleep until something happens or is due.
    fn wait(&mut self) -> io::Result<Ready> {
        let timeout = Timespec::try_from(self.timeout()).ok();
        let now = Instant::now();
        let mut master = PollFlags::empty();
        // A hung up terminal is left alone for a while.
        if self.read_after.is_none_or(|at| at <= now) {
            let due = self.input.due().is_some_and(|at| at <= now);
            master.set(PollFlags::IN, true);
            master.set(PollFlags::OUT, due);
        }
        let fds = self.descriptors(master);
        let mut polled: Vec<_> = fds
            .iter()
            .map(|(fd, flags)| PollFd::from_borrowed_fd(*fd, *flags))
            .collect();
        match rustix::event::poll(&mut polled, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        let seen: Vec<_> = polled.iter().map(PollFd::revents).collect();
        Ok(self.ready(&seen, !master.is_empty()))
    }

    /// The descriptors to watch: two signal pipes, listener, connections, then the master.
    fn descriptors(&self, master: PollFlags) -> Vec<(BorrowedFd<'_>, PollFlags)> {
        let mut fds = vec![
            (self.signals.child.as_fd(), PollFlags::IN),
            (self.signals.quit.as_fd(), PollFlags::IN),
            (self.listener.as_fd(), PollFlags::IN),
        ];
        let full = self.input.pending > MAX_PENDING;
        for client in &self.clients.list {
            let mut flags = PollFlags::empty();
            let throttled = full && client.terminal().is_some();
            flags.set(PollFlags::IN, !throttled && !client.is_closing());
            flags.set(PollFlags::OUT, !client.out.is_empty());
            fds.push((client.stream.as_fd(), flags));
        }
        // A hung up master is reported whatever is asked, so it is left out.
        if !master.is_empty() {
            fds.push((self.pty.master.as_fd(), master));
        }
        fds
    }

    /// Name what `poll` reported.
    fn ready(&self, seen: &[PollFlags], with_master: bool) -> Ready {
        let ids = self.clients.list.iter().map(|c| c.id);
        let master = seen.last().copied().filter(|_| with_master);
        Ready {
            child: !seen[0].is_empty(),
            quit: !seen[1].is_empty(),
            listener: !seen[2].is_empty(),
            master: master.unwrap_or(PollFlags::empty()),
            clients: ids.zip(seen[3..].iter().copied()).collect(),
        }
    }

    /// Time until the next thing that is due.
    fn timeout(&self) -> Duration {
        let now = Instant::now();
        [self.input.due(), self.read_after, self.agent.wake_at()]
            .into_iter()
            .flatten()
            .filter(|&at| at > now)
            .fold(self.status.wake_at(), Instant::min)
            .saturating_duration_since(now)
    }

    /// Handle everything that `poll` reported.
    fn turn(&mut self, ready: Ready) {
        if ready.quit {
            drain_pipe(&self.signals.quit);
            self.stop.get_or_insert(None);
        }
        if ready
            .master
            .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
        {
            self.read_output(TURN);
        }
        if ready.child {
            drain_pipe(&self.signals.child);
            self.reap_and_report();
        }
        if ready.listener {
            self.accept();
        }
        for (id, flags) in ready.clients {
            if flags.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
                self.receive(id);
            }
        }
        self.agent_tick();
        self.input.write(self.pty.master.as_fd());
        self.flush();
        self.tick();
    }

    /// Accept the waiting connections of our own user.
    fn accept(&mut self) {
        for _ in 0..clients::MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                return;
            };
            if ipc::check_peer(&stream).is_ok() {
                self.clients.add(stream);
            }
        }
    }

    /// Read a connection and act on the complete frames.
    fn receive(&mut self, id: u64) {
        let Some(client) = self.clients.get(id) else {
            return;
        };
        if client.is_closing() {
            // Nothing more is read; a hang-up ends the wait for the flush.
            if !client.flush() {
                self.clients.remove(id);
            }
            return;
        }
        let alive = client.receive();
        while let Some(client) = self.clients.get(id) {
            match client.reader.next() {
                Ok(Some((ty, payload))) => self.frame(id, ty, payload),
                Ok(None) => break,
                Err(_) => self.clients.remove(id),
            }
        }
        if !alive && let Some(client) = self.clients.get(id) {
            // A peer that only stopped writing still gets its answer.
            client.flush();
            self.clients.remove(id);
        }
        self.apply_size();
    }

    /// Send what is queued, resynchronising the clients that have caught up.
    fn flush(&mut self) {
        let ids: Vec<_> = self.clients.list.iter().map(|c| c.id).collect();
        for id in ids {
            let Some(client) = self.clients.get(id) else {
                continue;
            };
            if !client.flush() {
                self.clients.remove(id);
                self.apply_size();
            } else if client.out.is_empty() && client.out.is_lagging() {
                self.catch_up(id);
            }
        }
        self.clients.sweep();
    }

    /// Read up to `budget` bytes of output, until there is no more for now.
    fn read_output(&mut self, budget: usize) {
        let mut chunk = vec![0; CHUNK];
        let mut done = 0;
        self.read_after = None;
        while done < budget {
            match rustix::io::read(&self.pty.master, &mut chunk[..]) {
                Ok(n) if n > 0 => {
                    done += n;
                    self.output(&chunk[..n]);
                }
                Err(rustix::io::Errno::INTR) => {}
                Err(rustix::io::Errno::AGAIN) => break,
                // Nothing holds the terminal open, though something may again.
                _ => {
                    self.read_after = Some(Instant::now() + HANGUP_PAUSE);
                    break;
                }
            }
        }
        if done > 0 {
            self.sample_echo();
        }
    }

    /// Record output in the emulator and pass it to the attached terminals.
    fn output(&mut self, raw: &[u8]) {
        let mut filtered = Vec::new();
        let bytes = match &mut self.osc52 {
            Some(filter) => {
                filter.filter(raw, &mut filtered);
                &filtered[..]
            }
            None => raw,
        };
        let line = self.emu.scrolled();
        self.feed_screen(bytes);
        self.tracker.feed(bytes);
        self.status.touch();
        self.forward(bytes, line);
        let replies = self.emu.take_replies();
        // An attached terminal answers for itself.
        if self.clients.leader().is_none() && !replies.is_empty() {
            self.push_input(replies, Instant::now());
        }
    }

    /// Queue output for every attached terminal.
    fn forward(&mut self, bytes: &[u8], line: u64) {
        if bytes.is_empty() {
            return;
        }
        let frame = proto::encode(proto::OUTPUT, bytes);
        for client in &mut self.clients.list {
            if client.terminal().is_some() {
                client.out.push_output(frame.clone(), line);
            }
        }
    }

    /// Queue input for a program that still runs.
    fn push_input(&mut self, data: Vec<u8>, not_before: Instant) {
        if self.exit.is_none() {
            self.input.push(data, not_before);
        }
    }

    /// Give the terminal the size of the leader; without one, keep it.
    fn apply_size(&mut self) {
        let Some((rows, cols)) = self.clients.leader_size() else {
            return;
        };
        let (rows, cols) = clamp(rows, cols);
        if (rows, cols) == (self.rows, self.cols) {
            return;
        }
        (self.rows, self.cols) = (rows, cols);
        self.resize_screen(rows, cols);
        self.tracker.resized();
        if let Err(e) = self.pty.resize(rows, cols) {
            eprintln!("nost session: cannot resize the terminal: {e}");
        }
    }

    /// Collect ended children; return the exit of the program if it is among them.
    fn reap(&mut self) -> Option<Exit> {
        let mut ended = None;
        // `waitpid(None)` would only see our process group, which the program left.
        while let Ok(Some((pid, status))) = rustix::process::wait(WaitOptions::NOHANG) {
            if pid != self.pty.child {
                continue;
            }
            ended = status
                .exit_status()
                .map(Exit::Code)
                .or_else(|| status.terminating_signal().map(Exit::Signal));
        }
        ended
    }

    /// Reap, and if the program ended, take its last output and say so.
    fn reap_and_report(&mut self) {
        if let Some(exit) = self.reap() {
            self.ended(exit);
        }
    }

    /// Record the end of the program and tell the attached terminals.
    fn ended(&mut self, exit: Exit) {
        self.read_output(LAST_DRAIN);
        self.exit = Some(exit);
        self.handoff = None;
        self.input.clear();
        self.refresh();
        let event = self.ended_event();
        for id in self.clients.attached() {
            self.event(id, &event);
        }
    }

    /// What terminals are told about an ended program.
    fn ended_event(&self) -> Event {
        let (code, signal) = self.exit_parts();
        Event::Ended {
            code,
            signal,
            last_row: self.emu.last_row(),
        }
    }

    /// The exit code and the terminating signal.
    fn exit_parts(&self) -> (Option<i32>, Option<i32>) {
        match self.exit {
            Some(Exit::Code(code)) => (Some(code), None),
            Some(Exit::Signal(signal)) => (None, Some(signal)),
            None => (None, None),
        }
    }

    /// Look at the state when it is due.
    fn tick(&mut self) {
        if self.status.due() {
            self.refresh();
        }
    }

    /// Look at the flags of the terminal.
    fn sample_echo(&mut self) -> (bool, bool) {
        let flags = self.pty.flags().ok();
        let (echo, canonical) = flags.map_or((true, true), |f| (f.echo, f.canonical));
        self.status.sample(echo, canonical);
        (echo, canonical)
    }

    /// Classify the session again.
    fn refresh(&mut self) {
        let found = self.classify(self.status.active_at.elapsed());
        self.status.set(found);
    }

    /// What the session would be after `quiet` without output.
    fn classify(&mut self, quiet: Duration) -> (State, Option<String>) {
        let (echo, canonical) = self.sample_echo();
        let rows = self.emu.screen_text();
        let mut bottom = self.unanswered_screen();
        let cursor = self.emu.grid().cursor.point.line.0.max(0) as usize;
        // A question may end with a newline: then it is just above the cursor.
        let above = rows.iter().take(cursor + 1);
        let at = above.enumerate().rfind(|(_, row)| !row.is_empty());
        let last_line = at.map_or_else(String::new, |(at, _)| bottom[at].clone());
        bottom.retain(|row| !row.is_empty());
        let probe = Probe {
            exit: self.exit,
            handoff_pending: self.handoff.is_some(),
            kind: self.kind,
            fg_is_shell: self.pty.foreground() == Some(self.pty.child),
            echo: echo || (canonical && !self.status.hidden()),
            canonical,
            quiet,
            last_line: &last_line,
            bottom: &bottom[bottom.len().saturating_sub(15)..],
        };
        state::classify(&probe, &self.waiting)
    }

    /// Path of our socket.
    fn socket(&self) -> PathBuf {
        self.dir.join(format!("{}.sock", self.name))
    }

    /// The shell's current directory, else where the session was created.
    fn current_dir(&self) -> String {
        let live = (self.kind == Kind::Shell && self.exit.is_none())
            .then(|| proc::cwd(self.pty.child))
            .flatten();
        let dir = live.unwrap_or_else(|| self.start_dir.clone());
        dir.to_string_lossy().into_owned()
    }

    /// The program in the foreground, when it is not the one first started.
    fn foreground(&self) -> Option<String> {
        let group = self.pty.foreground().filter(|_| self.exit.is_none());
        let other: Option<Pid> = group.filter(|&pid| pid != self.pty.child);
        other.map(proc::cmdline).filter(|line| !line.is_empty())
    }

    /// Describe the session as it is now.
    fn info(&mut self) -> SessionInfo {
        self.refresh();
        let (exit_code, exit_signal) = self.exit_parts();
        SessionInfo {
            proto: proto::VERSION,
            version: env!("CARGO_PKG_VERSION").into(),
            id: self.id.clone(),
            name: self.name.clone(),
            group: self.group.clone(),
            pid: rustix::process::getpid().as_raw_nonzero().get(),
            child_pid: self.pty.child.as_raw_nonzero().get(),
            tty: self.pty.slave_path.to_string_lossy().into_owned(),
            state: self.status.state,
            reason: self.status.reason.clone(),
            state_since: self.status.since,
            created: self.status.created,
            last_activity: self.status.last_activity,
            dir: self.current_dir(),
            command: self.command.clone(),
            foreground: self.foreground(),
            exit_code,
            exit_signal,
            clients: self.clients.attached().len() as u32,
            rows: self.rows,
            cols: self.cols,
        }
    }

    /// End the programs, remove the socket, then say goodbye.
    fn shutdown(&mut self) {
        let survivors = self.kill_programs();
        self.check_waits();
        // Removed before the answer, so that the caller finds no session left.
        if let Err(e) = fs::remove_file(self.socket())
            && e.kind() != ErrorKind::NotFound
        {
            eprintln!("nost session: cannot remove the socket: {e}");
        }
        if let Some(Some(id)) = self.stop {
            self.respond(id, Ok(Reply::Stopped { survivors }));
        }
        for client in &mut self.clients.list {
            client.flush_blocking(GOODBYE);
        }
    }

    /// Stop every descendant, draining the terminal so that none blocks on it.
    fn kill_programs(&mut self) -> Vec<(i32, String)> {
        let mut exit = None;
        let root = rustix::process::getpid();
        let survivors = proc::kill_tree(root, GRACE, &mut || {
            self.read_output(TURN);
            self.flush();
            exit = self.reap().or(exit);
        });
        exit = self.reap().or(exit);
        if let Some(exit) = exit.filter(|_| self.exit.is_none()) {
            self.ended(exit);
        }
        survivors
    }
}

/// Empty a signal pipe.
fn drain_pipe(mut pipe: &UnixStream) {
    let mut bytes = [0; 64];
    while matches!(pipe.read(&mut bytes), Ok(n) if n > 0) {}
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    use super::*;
    use crate::proto::{Attach, FrameReader, Request, Response};

    /// Not a test: a session process, started again from this test binary.
    #[test]
    #[ignore = "helper process of the session tests"]
    fn session_helper() {
        if std::env::var_os("NOST_TEST_SESSION").is_none() {
            return;
        }
        // The test harness wrote on this line already.
        io::stdout().write_all(b"\n").unwrap();
        run(&Config::default()).unwrap();
        std::process::exit(0);
    }

    /// A session in its own runtime directory, stopped when the test ends.
    pub(super) struct Running {
        pub(super) dir: tempfile::TempDir,
        process: Child,
        info: SessionInfo,
    }

    impl Running {
        /// Start `script` with `sh`, 24 rows and 80 columns.
        pub(super) fn start(script: &str) -> Self {
            Self::spawn(Some(vec!["sh".into(), "-c".into(), script.into()]))
        }

        /// Start a session named `t`.
        pub(super) fn spawn(command: Option<Vec<String>>) -> Self {
            Self::launch(command, None, &[])
        }

        /// Start a session named `t`, with a handoff and more environment.
        pub(super) fn launch(
            command: Option<Vec<String>>,
            handoff: Option<Handoff>,
            env: &[(&str, &str)],
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "session::tests::session_helper"])
                .args(["--ignored", "--nocapture", "-q"])
                .env("NOST_TEST_SESSION", "1")
                .env("NOST_RUNTIME_DIR", dir.path())
                .env("SHELL", "/bin/sh")
                .envs(env.iter().copied())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let spec = SessionSpec {
                name: "t".into(),
                group: None,
                dir: dir.path().to_path_buf(),
                command,
                rows: 24,
                cols: 80,
                handoff,
            };
            let input = serde_json::to_vec(&spec).unwrap();
            process.stdin.take().unwrap().write_all(&input).unwrap();
            let info = read_answer(&mut process);
            Running { dir, process, info }
        }

        /// A new connection to the session `name`.
        pub(super) fn connect(&self, name: &str) -> Peer {
            let stream = UnixStream::connect(self.dir.path().join(format!("{name}.sock"))).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            Peer {
                stream,
                reader: FrameReader::default(),
                seen: Vec::new(),
            }
        }

        /// Send one request and read the response.
        pub(super) fn request(&self, name: &str, request: &Request) -> Result<Reply, Error> {
            let mut peer = self.connect(name);
            peer.send(proto::REQUEST, &serde_json::to_vec(request).unwrap());
            let (ty, payload) = peer.next().expect("no response");
            assert_eq!(ty, proto::RESPONSE);
            proto::decode_json::<Response>(&payload)
                .unwrap()
                .into_result()
        }

        /// Ask the session to describe itself.
        fn info(&self) -> SessionInfo {
            match self.request("t", &Request::Info).unwrap() {
                Reply::Info(info) => info,
                other => panic!("unexpected reply {other:?}"),
            }
        }

        /// Attach a terminal of the given size.
        pub(super) fn attach(&self, rows: u16, cols: u16, read_only: bool) -> Peer {
            let mut peer = self.connect("t");
            let attach = Attach {
                proto: proto::VERSION,
                rows,
                cols,
                read_only,
                seen_line: None,
            };
            peer.send(proto::ATTACH, &serde_json::to_vec(&attach).unwrap());
            let (ty, payload) = peer.next().unwrap();
            assert_eq!(ty, proto::SNAPSHOT);
            peer.seen = payload;
            peer
        }

        /// Wait until the description satisfies `wanted`.
        pub(super) fn until(&self, wanted: impl Fn(&SessionInfo) -> bool) -> SessionInfo {
            let start = Instant::now();
            loop {
                let info = self.info();
                if wanted(&info) {
                    return info;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "{info:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// Wait for the session process to exit.
        fn exited(&mut self) -> bool {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                if self.process.try_wait().unwrap().is_some() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }
    }

    impl Drop for Running {
        /// SIGTERM makes the session end its programs and exit.
        fn drop(&mut self) {
            if self.process.try_wait().unwrap().is_none() {
                let pid = Pid::from_child(&self.process);
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
                if !self.exited() {
                    let _ = self.process.kill();
                    let _ = self.process.wait();
                }
            }
        }
    }

    /// Read lines until the answer of the session.
    fn read_answer(process: &mut Child) -> SessionInfo {
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let line = lines
            .find_map(|l| Some(l.unwrap()).filter(|l| l.starts_with('{')))
            .expect("no answer");
        match serde_json::from_str(&line).unwrap() {
            Answer::Ok(info) => info,
            Answer::Err { msg, .. } => panic!("{msg}"),
        }
    }

    /// A client connection.
    pub(super) struct Peer {
        stream: UnixStream,
        reader: FrameReader,
        /// Payloads of the output and snapshots read by [`Peer::expect`].
        seen: Vec<u8>,
    }

    impl Peer {
        /// Send one frame.
        pub(super) fn send(&mut self, ty: u8, payload: &[u8]) {
            self.stream.write_all(&proto::encode(ty, payload)).unwrap();
        }

        /// The next frame; `None` once the session closed the connection.
        pub(super) fn next(&mut self) -> Option<(u8, Vec<u8>)> {
            let mut chunk = [0; 8192];
            loop {
                if let Some(frame) = self.reader.next().unwrap() {
                    return Some(frame);
                }
                match self.stream.read(&mut chunk).expect("session is silent") {
                    0 => return None,
                    n => self.reader.push(&chunk[..n]),
                }
            }
        }

        /// Read until the output holds `text`.
        pub(super) fn expect(&mut self, text: &str) {
            while !contains(&self.seen, text) {
                let (ty, payload) = self.next().expect("closed");
                if ty == proto::OUTPUT || ty == proto::SNAPSHOT {
                    self.seen.extend(payload);
                }
            }
        }

        /// Read until an event arrives.
        fn event(&mut self) -> Event {
            loop {
                let (ty, payload) = self.next().expect("closed");
                if ty == proto::EVENT {
                    return proto::decode_json(&payload).unwrap();
                }
            }
        }
    }

    /// Whether `bytes` holds `text`.
    fn contains(bytes: &[u8], text: &str) -> bool {
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    }

    /// The description names the program and its terminal.
    #[test]
    fn info_describes_the_session() {
        let session = Running::spawn(None);
        let info = session.until(|i| i.state == State::Idle);
        assert_eq!(
            (info.name.as_str(), info.command.as_str()),
            ("t", "/bin/sh")
        );
        assert_eq!((info.rows, info.cols, info.clients), (24, 80, 0));
        assert_eq!(info.id.len(), 16);
        assert_eq!(info.id, session.info.id);
        assert!(info.tty.starts_with("/dev/"));
        assert_eq!(
            Path::new(&info.dir),
            session.dir.path().canonicalize().unwrap()
        );
    }

    /// Typed text reaches the program, whose output reaches the terminal.
    #[test]
    fn attach_input_and_output() {
        let session = Running::start("echo ready; read x; echo \"got $x for $NOST_SESSION\"; cat");
        session.until(|_| true);
        let mut peer = session.attach(24, 80, false);
        peer.expect("ready");
        peer.send(proto::INPUT, b"abc\r");
        peer.expect("got abc for t");
        peer.send(proto::GET_REPAINT, b"");
        while peer.next().unwrap().0 != proto::REPAINT {}
    }

    /// The last to type sets the size; a watcher never does.
    #[test]
    fn two_clients_share_the_size() {
        let session = Running::start("trap 'stty size' WINCH; while :; do read x; stty size; done");
        let mut first = session.attach(30, 90, false);
        let mut second = session.attach(20, 70, false);
        session.until(|i| (i.rows, i.cols, i.clients) == (20, 70, 2));
        first.send(proto::INPUT, b"\r");
        first.expect("30 90");
        second.expect("30 90");
        first.send(proto::RESIZE, &proto::resize_payload(31, 91));
        first.expect("31 91");
        let _watcher = session.attach(5, 5, true);
        assert_eq!(session.info().cols, 91);
        drop(first);
        session.until(|i| (i.rows, i.cols, i.clients) == (20, 70, 2));
    }

    /// A terminal that stops reading gets a snapshot instead of everything.
    #[test]
    fn a_slow_client_is_resynchronised() {
        let session = Running::start(
            "read x; head -c 4000000 /dev/zero | tr '\\0' y; echo; echo THE-END; : > over; cat",
        );
        let mut peer = session.attach(24, 80, false);
        peer.send(proto::INPUT, b"\r");
        // The program finishes although nothing is read here.
        let over = session.dir.path().join("over");
        session.until(|_| over.exists());
        let (mut total, mut snapshot) = (0, Vec::new());
        while !contains(&snapshot, "THE-END") {
            let (ty, payload) = peer.next().expect("closed");
            total += payload.len();
            if ty == proto::SNAPSHOT {
                snapshot = payload;
            }
        }
        assert!(total < 3_000_000, "{total} bytes");
    }

    /// Detaching is acknowledged, and switching is asked of the leader.
    #[test]
    fn detach_and_switch() {
        let session = Running::start("cat");
        let switch = Request::SwitchLeader {
            target: "other".into(),
        };
        let none = session.request("t", &switch).unwrap_err();
        assert_eq!(none.code, Code::NotPossible);
        let mut first = session.attach(24, 80, false);
        let mut second = session.attach(24, 80, false);
        session.request("t", &switch).unwrap();
        assert_eq!(
            second.event(),
            Event::Switch {
                target: "other".into()
            }
        );
        second.send(proto::DETACH, b"");
        assert!(matches!(second.event(), Event::Detached { .. }));
        assert!(second.next().is_none());
        session.request("t", &Request::DetachAll).unwrap();
        assert!(matches!(first.event(), Event::Detached { .. }));
        assert!(first.next().is_none());
        assert_eq!(session.info().clients, 0);
    }

    /// The socket follows the name, and bad requests are refused.
    #[test]
    fn rename_and_refusals() {
        let session = Running::start("cat");
        let rename = |new: &str| Request::Rename { new: new.into() };
        let taken = session.request("t", &rename("t")).unwrap_err();
        assert_eq!(taken.code, Code::Exists);
        let bad = session.request("t", &rename("../x")).unwrap_err();
        assert_eq!(bad.code, Code::Usage);
        session.request("t", &rename("u")).unwrap();
        assert!(!session.dir.path().join("t.sock").exists());
        let Reply::Info(info) = session.request("u", &Request::Info).unwrap() else {
            panic!("no description");
        };
        assert_eq!(info.name, "u");
        let mut peer = session.connect("u");
        peer.send(proto::REQUEST, br#"{"op":"dance"}"#);
        let (_, payload) = peer.next().unwrap();
        assert!(contains(&payload, "/proc/"));
    }

    /// Stopping ends every program, even a stubborn one, and removes the socket.
    #[test]
    fn stop_leaves_nothing() {
        let mut session = Running::start("trap '' HUP TERM; setsid sleep 60 & sleep 60");
        let child = Pid::from_raw(session.info.child_pid).unwrap();
        session.until(|_| proc::descendants(child).len() == 2);
        let mut programs = proc::descendants(child);
        programs.push(child);
        let mut peer = session.attach(24, 80, false);
        let reply = session.request("t", &Request::Stop).unwrap();
        assert_eq!(
            reply,
            Reply::Stopped {
                survivors: Vec::new()
            }
        );
        assert!(!session.dir.path().join("t.sock").exists());
        assert!(matches!(peer.event(), Event::Ended { .. }));
        assert!(session.exited());
        for pid in programs {
            assert!(rustix::process::test_kill_process(pid).is_err(), "{pid:?}");
        }
    }

    /// An ended program leaves a session whose screen can still be read.
    #[test]
    fn an_ended_session_is_still_readable() {
        let session = Running::start("echo last words; exit 3");
        let info = session.until(|i| i.exit_code.is_some());
        assert_eq!((info.state, info.exit_code), (State::Failed, Some(3)));
        assert_eq!(info.reason.as_deref(), Some("exit 3"));
        let mut peer = session.connect("t");
        let attach = Attach {
            proto: proto::VERSION,
            rows: 24,
            cols: 80,
            read_only: false,
            seen_line: None,
        };
        peer.send(proto::ATTACH, &serde_json::to_vec(&attach).unwrap());
        peer.expect("last words");
        assert!(matches!(peer.event(), Event::Ended { code: Some(3), .. }));
        peer.send(proto::INPUT, b"ignored\r");
        assert_eq!(session.info().exit_code, Some(3));
    }

    /// A hidden input is reported as a password prompt.
    #[test]
    fn a_password_prompt_is_waiting() {
        let session = Running::start("stty -echo; printf 'secret? '; read x; echo");
        let info = session.until(|i| i.state == State::Waiting);
        assert_eq!(info.reason.as_deref(), Some("password prompt"));
    }
}
