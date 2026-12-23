//! Raw mode and size of the user's terminal.

use std::io::{self, IsTerminal};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};

use rustix::termios::{OptionalActions, QueueSelector, Termios};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use signal_hook::{SigId, flag, low_level};

use crate::error::{Code, Error};

/// Signals that ask the client to restore the terminal and leave.
const SIGNALS: [i32; 4] = [SIGHUP, SIGINT, SIGQUIT, SIGTERM];

/// What is needed to give the terminal back.
struct Saved {
    input: OwnedFd,
    output: OwnedFd,
    modes: Termios,
    reset: fn(bool) -> Vec<u8>,
    alt_screen: bool,
}

impl Saved {
    /// Keep copies of the terminal handles and of the modes to restore.
    fn new(
        input: BorrowedFd<'_>,
        output: BorrowedFd<'_>,
        modes: Termios,
        reset: fn(bool) -> Vec<u8>,
    ) -> io::Result<Saved> {
        Ok(Saved {
            input: input.try_clone_to_owned()?,
            output: output.try_clone_to_owned()?,
            modes,
            reset,
            alt_screen: false,
        })
    }
}

/// Shared with the panic hook; empty once the terminal is restored.
static SAVED: Mutex<Option<Saved>> = Mutex::new(None);

/// Puts the terminal in raw mode until dropped. Only one may exist at a time.
///
/// While it exists, `SIGHUP`, `SIGINT`, `SIGQUIT` and `SIGTERM` no longer kill
/// the process: they make [`RawMode::signal_fd`] readable, and the caller then
/// drops the guard and leaves.
pub struct RawMode {
    signals: UnixStream,
    ids: Vec<SigId>,
}

impl RawMode {
    /// Make stdin raw; `reset` gives the bytes that clean up the screen,
    /// according to whether the alternate screen is selected.
    pub fn enter(reset: fn(bool) -> Vec<u8>) -> Result<RawMode, Error> {
        Self::enter_on(io::stdin().as_fd(), io::stdout().as_fd(), reset).map_err(failed)
    }

    /// Same as [`RawMode::enter`] on the given terminal.
    fn enter_on(
        input: BorrowedFd<'_>,
        output: BorrowedFd<'_>,
        reset: fn(bool) -> Vec<u8>,
    ) -> io::Result<RawMode> {
        let modes = rustix::termios::tcgetattr(input)?;
        let saved = Saved::new(input, output, modes.clone(), reset)?;
        let mut raw = modes;
        raw.make_raw();
        let (signals, writer) = UnixStream::pair()?;
        let mut guard = RawMode {
            signals,
            ids: Vec::new(),
        };
        guard.watch_signals(&writer)?;
        install_panic_hook();
        *lock() = Some(saved);
        rustix::termios::tcsetattr(input, OptionalActions::Now, &raw)?;
        Ok(guard)
    }

    /// Route the leaving signals to the pipe.
    fn watch_signals(&mut self, writer: &UnixStream) -> io::Result<()> {
        let idle = idle()?;
        for signal in SIGNALS {
            let id = low_level::pipe::register(signal, writer.try_clone()?)?;
            self.ids.push(id);
        }
        idle.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Readable once a signal asked the client to leave.
    pub fn signal_fd(&self) -> BorrowedFd<'_> {
        self.signals.as_fd()
    }

    /// Record which screen the program uses, for the final clean up.
    pub fn set_alt_screen(&self, alt_screen: bool) {
        if let Some(saved) = lock().as_mut() {
            saved.alt_screen = alt_screen;
        }
    }
}

impl Drop for RawMode {
    /// Restore the terminal and the default effect of the signals.
    fn drop(&mut self) {
        restore();
        if let Ok(idle) = idle() {
            idle.store(true, Ordering::SeqCst);
        }
        for id in self.ids.drain(..) {
            low_level::unregister(id);
        }
    }
}

/// The size of the user's terminal as `(rows, columns)`, 24 by 80 if it has none.
pub fn size() -> Result<(u16, u16), Error> {
    let size = rustix::termios::tcgetwinsize(io::stdout()).map_err(|e| failed(e.into()))?;
    // Some tools open a terminal without ever giving it a size.
    Ok(match (size.ws_row, size.ws_col) {
        (0, _) | (_, 0) => (24, 80),
        known => known,
    })
}

/// Refuse to go on unless both stdin and stdout are a terminal.
pub fn require_tty() -> Result<(), Error> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return Ok(());
    }
    Err(
        Error::new(Code::NotPossible, "this command needs a terminal")
            .with_hint("run it from an interactive shell; over SSH, use `ssh -t`"),
    )
}

/// Turn a terminal failure into a user-visible error.
fn failed(e: io::Error) -> Error {
    Error::new(Code::Other, format!("cannot set up the terminal: {e}"))
}

/// Lock the saved state, even after a panic.
fn lock() -> MutexGuard<'static, Option<Saved>> {
    SAVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// True while no guard exists; the signals then act as they do by default.
fn idle() -> io::Result<&'static Arc<AtomicBool>> {
    static IDLE: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    if let Some(idle) = IDLE.get() {
        return Ok(idle);
    }
    let idle = Arc::new(AtomicBool::new(true));
    // Removing a handler does not bring the default back, so this one stays.
    for signal in SIGNALS {
        flag::register_conditional_default(signal, Arc::clone(&idle))?;
    }
    Ok(IDLE.get_or_init(|| idle))
}

/// Restore the terminal before a panic message is printed.
fn install_panic_hook() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));
    });
}

/// Give the terminal back, once. Failures are ignored: it may be gone.
fn restore() {
    let Some(saved) = lock().take() else {
        return;
    };
    write_all(&saved.output, &(saved.reset)(saved.alt_screen));
    let _ = rustix::termios::tcsetattr(&saved.input, OptionalActions::Now, &saved.modes);
    // Late terminal answers must not be typed into the user's shell.
    let _ = rustix::termios::tcflush(&saved.input, QueueSelector::IFlush);
}

/// Write everything, without the lock of `std::io::stdout`.
fn write_all(fd: &OwnedFd, mut b: &[u8]) {
    while !b.is_empty() {
        match rustix::io::write(fd, b) {
            Ok(n) if n > 0 => b = &b[n..],
            Err(rustix::io::Errno::INTR) => {}
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::OpenptFlags;
    use rustix::termios::LocalModes;

    /// The saved state is global, so these tests run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// A reset string that tells which screen it was built for.
    fn reset(alt_screen: bool) -> Vec<u8> {
        let text: &[u8] = if alt_screen { b"<alt>" } else { b"<main>" };
        text.to_vec()
    }

    /// Open a pseudo-terminal as `(master, slave)`.
    fn terminal() -> (OwnedFd, OwnedFd) {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY;
        let master = rustix::pty::openpt(flags).unwrap();
        rustix::pty::grantpt(&master).unwrap();
        rustix::pty::unlockpt(&master).unwrap();
        let name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
        let flags = OFlags::RDWR | OFlags::NOCTTY;
        let slave = rustix::fs::open(name, flags, Mode::empty()).unwrap();
        (master, slave)
    }

    /// Enter raw mode on the slave.
    fn enter(slave: &OwnedFd) -> RawMode {
        RawMode::enter_on(slave.as_fd(), slave.as_fd(), reset).unwrap()
    }

    /// The flags that raw mode turns off.
    fn cooked(fd: &OwnedFd) -> bool {
        let modes = rustix::termios::tcgetattr(fd).unwrap().local_modes;
        modes.contains(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG)
    }

    /// Read what was written to the terminal.
    fn written(master: &OwnedFd) -> Vec<u8> {
        let mut buf = [0; 64];
        let n = rustix::io::read(master, &mut buf).unwrap();
        buf[..n].to_vec()
    }

    #[test]
    fn drop_restores_the_terminal() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (master, slave) = terminal();
        assert!(cooked(&slave));
        let guard = enter(&slave);
        assert!(!cooked(&slave));
        drop(guard);
        assert!(cooked(&slave));
        assert_eq!(written(&master), b"<main>");
    }

    #[test]
    fn panic_restores_the_terminal() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (master, slave) = terminal();
        let result = std::panic::catch_unwind(|| {
            let guard = enter(&slave);
            guard.set_alt_screen(true);
            panic!("boom");
        });
        assert!(result.is_err() && cooked(&slave));
        assert_eq!(written(&master), b"<alt>");
    }

    #[test]
    fn signals_wake_the_client_instead_of_killing_it() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (_master, slave) = terminal();
        for signal in SIGNALS {
            let guard = enter(&slave);
            low_level::raise(signal).unwrap();
            let fd = guard.signal_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: 5,
                tv_nsec: 0,
            };
            assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
            drop(guard);
            assert!(cooked(&slave));
        }
    }
}
