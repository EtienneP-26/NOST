//! Pseudo-terminal creation and control.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rustix::fs::{Mode, OFlags};
use rustix::process::Pid;
use rustix::pty::OpenptFlags;
use rustix::termios::{LocalModes, Winsize};

/// Largest number of rows a terminal is given.
const MAX_ROWS: u16 = 500;
/// Largest number of columns a terminal is given.
const MAX_COLS: u16 = 1000;

/// A running program and the master side of its terminal.
pub struct Pty {
    pub master: OwnedFd,
    pub slave_path: PathBuf,
    pub child: Pid,
}

/// The line discipline flags that tell what the program is reading.
pub struct TtyFlags {
    pub echo: bool,
    pub canonical: bool,
}

impl Pty {
    /// Start `argv` as the leader of a new session on a new terminal.
    ///
    /// `env` is added to the inherited environment. The caller reaps `child`.
    pub fn spawn(
        argv: &[OsString],
        dir: &Path,
        env: &[(OsString, OsString)],
        rows: u16,
        cols: u16,
    ) -> io::Result<Pty> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty command"))?;
        let (master, slave_path) = open_master()?;
        let slave = open_slave(&slave_path, rows, cols)?;
        let mut command = command(program, slave)?;
        command.args(args).current_dir(dir);
        command.envs(env.iter().map(|(key, value)| (key, value)));
        let child = Pid::from_child(&command.spawn()?);
        Ok(Pty {
            master,
            slave_path,
            child,
        })
    }

    /// Set the terminal size; the foreground program receives `SIGWINCH`.
    pub fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        Ok(rustix::termios::tcsetwinsize(
            &self.master,
            winsize(rows, cols),
        )?)
    }

    /// Read the echo and canonical flags of the terminal.
    pub fn flags(&self) -> io::Result<TtyFlags> {
        let modes = rustix::termios::tcgetattr(&self.master)?.local_modes;
        Ok(TtyFlags {
            echo: modes.contains(LocalModes::ECHO),
            canonical: modes.contains(LocalModes::ICANON),
        })
    }

    /// The process group in the foreground of the terminal, if any.
    pub fn foreground(&self) -> Option<Pid> {
        rustix::termios::tcgetpgrp(&self.master).ok()
    }
}

/// Open a non-blocking master and return it with the path of its slave.
fn open_master() -> io::Result<(OwnedFd, PathBuf)> {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let master = rustix::pty::openpt(flags)?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    let name = rustix::pty::ptsname(&master, Vec::new())?;
    let status = rustix::fs::fcntl_getfl(&master)?;
    rustix::fs::fcntl_setfl(&master, status | OFlags::NONBLOCK)?;
    Ok((master, OsString::from_vec(name.into_bytes()).into()))
}

/// Open the slave without making it our terminal, and set its size.
fn open_slave(path: &Path, rows: u16, cols: u16) -> io::Result<OwnedFd> {
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let slave = rustix::fs::open(path, flags, Mode::empty())?;
    rustix::termios::tcsetwinsize(&slave, winsize(rows, cols))?;
    Ok(slave)
}

/// Prepare a command whose standard streams and controlling terminal are `slave`.
fn command(program: &OsStr, slave: OwnedFd) -> io::Result<Command> {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: the closure runs between fork and exec. It only makes the
    // `setsid` and `ioctl` system calls, which are async-signal-safe, and
    // neither allocates nor takes a lock.
    unsafe {
        command.pre_exec(take_terminal);
    }
    Ok(command)
}

/// In the child: start a session and make standard input its terminal.
fn take_terminal() -> io::Result<()> {
    rustix::process::setsid()?;
    rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
    Ok(())
}

/// Build a window size within the supported limits.
fn winsize(rows: u16, cols: u16) -> Winsize {
    Winsize {
        ws_row: rows.clamp(1, MAX_ROWS),
        ws_col: cols.clamp(1, MAX_COLS),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rustix::process::{Signal, WaitOptions, WaitStatus};

    use super::*;

    /// How long a test waits for the program before failing.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// A spawned program that is killed and reaped when the test ends.
    struct Guard {
        pty: Pty,
        seen: Vec<u8>,
        status: Option<WaitStatus>,
    }

    impl Guard {
        /// Run a shell script on a 24 by 80 terminal.
        fn start(shell: &str, script: &str) -> Self {
            let argv = [shell, "-c", script].map(OsString::from);
            let env = [("NOST_TEST".into(), "from-env".into())];
            let pty = Pty::spawn(&argv, Path::new("/"), &env, 24, 80).unwrap();
            Guard {
                pty,
                seen: Vec::new(),
                status: None,
            }
        }

        /// Keep what the program has written so far.
        fn drain(&mut self) {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = rustix::io::read(&self.pty.master, &mut buf) {
                self.seen.extend_from_slice(&buf[..n]);
            }
        }

        /// Wait until the output contains `text`.
        fn expect(&mut self, text: &str) {
            until(|| {
                self.drain();
                String::from_utf8_lossy(&self.seen).contains(text)
            });
        }

        /// Wait for the program to end and return how it did.
        fn wait(&mut self) -> WaitStatus {
            until(|| {
                self.drain();
                let found = rustix::process::waitpid(Some(self.pty.child), WaitOptions::NOHANG);
                self.status = found.unwrap().map(|(_, status)| status);
                self.status.is_some()
            });
            self.status.unwrap()
        }
    }

    impl Drop for Guard {
        /// Kill the program's process group unless it was already reaped.
        fn drop(&mut self) {
            if self.status.is_none() {
                let _ = rustix::process::kill_process_group(self.pty.child, Signal::KILL);
                let _ = rustix::process::waitpid(Some(self.pty.child), WaitOptions::empty());
            }
        }
    }

    /// Poll `done` until it is true, failing after a while.
    fn until(mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < PATIENCE, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The program gets a terminal, the directory, the size and the environment.
    #[test]
    fn spawn_runs_the_program_on_a_terminal() {
        let script = "test -t 0 && test -t 2 && : </dev/tty && echo $PWD $NOST_TEST; stty size";
        let mut run = Guard::start("sh", script);
        run.expect("/ from-env");
        run.expect("24 80");
        assert_eq!(run.wait().exit_status(), Some(0));
        assert!(run.pty.slave_path.starts_with("/dev/pts"));
    }

    /// Exit codes and fatal signals are left for the caller to collect.
    #[test]
    fn exit_status_is_collected_by_the_caller() {
        assert_eq!(Guard::start("sh", "exit 7").wait().exit_status(), Some(7));
        let status = Guard::start("sh", "kill -TERM $$").wait();
        assert_eq!(status.terminating_signal(), Some(Signal::TERM.as_raw()));
    }

    /// An empty command is refused without starting anything.
    #[test]
    fn empty_command_is_refused() {
        let err = Pty::spawn(&[], Path::new("/"), &[], 24, 80).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// The child is told about the new size and reads it.
    #[test]
    fn resize_is_seen_by_the_child() {
        let script = "trap 'stty size; exit' WINCH; echo ready; while :; do sleep 0.05; done";
        let mut run = Guard::start("sh", script);
        run.expect("ready");
        run.pty.resize(30, 100).unwrap();
        run.expect("30 100");
    }

    /// Sizes outside the limits are brought back inside.
    #[test]
    fn size_is_clamped() {
        let size = winsize(0, 5000);
        assert_eq!((size.ws_row, size.ws_col), (1, MAX_COLS));
    }

    /// A password read turns echo off and keeps canonical mode.
    #[test]
    fn flags_show_a_hidden_read() {
        let mut run = Guard::start("bash", "read -s x; echo done");
        until(|| {
            let flags = run.pty.flags().unwrap();
            !flags.echo && flags.canonical
        });
        assert_eq!(run.pty.foreground(), Some(run.pty.child));
        rustix::io::write(&run.pty.master, b"secret\n").unwrap();
        run.expect("done");
    }
}
