//! Harness shared by the integration tests: the built `nost`, run as a user runs it.
//!
//! [`Env`] is a private world (HOME, runtime directory, environment). Commands
//! run with [`Env::run`] or [`Env::ok`]; [`Env::attach`] runs `nost` on a real
//! terminal, a [`Term`]. Dropping the `Env` stops its sessions and kills what
//! is left, also when a test panics. Declare the `Env` before its `Term`s.
//! Nothing sleeps for a fixed time: waits poll, and fail after [`PATIENCE`].

// Each test file uses its own part of the harness.
#![allow(dead_code)]

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nost::emu::Emulator;
use nost::pty::Pty;
use rustix::process::{Pid, Signal, WaitOptions};

/// How long anything may take before the test fails.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Poll `done` until it returns something, failing with `what` after [`PATIENCE`].
pub fn until<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = done() {
            return value;
        }
        assert!(start.elapsed() < PATIENCE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What a command printed and how it ended.
#[derive(Debug)]
pub struct Run {
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// A private HOME and runtime directory.
pub struct Env {
    root: tempfile::TempDir,
}

impl Env {
    /// A world where `SHELL` is bash with the prompt `$ `.
    pub fn new() -> Self {
        // Under /tmp so that socket paths stay short.
        let root = tempfile::Builder::new()
            .prefix("nt")
            .tempdir_in("/tmp")
            .unwrap();
        let env = Env { root };
        std::fs::create_dir(env.home()).unwrap();
        std::fs::write(env.home().join(".bashrc"), "PS1='$ '\nunset HISTFILE\n").unwrap();
        env
    }

    /// HOME, and the directory commands start in.
    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// `NOST_RUNTIME_DIR`; `nost` creates it.
    pub fn runtime(&self) -> PathBuf {
        self.root.path().join("run")
    }

    /// The whole environment given to `nost`; `PATH` finds the built binary.
    fn vars(&self) -> Vec<(&'static str, OsString)> {
        let binary = Path::new(env!("CARGO_BIN_EXE_nost"));
        let mut path = binary.parent().unwrap().as_os_str().to_owned();
        path.push(":/usr/bin:/bin");
        let home = self.home();
        vec![
            ("PATH", path),
            ("HOME", home.clone().into()),
            ("SHELL", "/bin/bash".into()),
            ("TERM", "xterm-256color".into()),
            ("LANG", "C.UTF-8".into()),
            ("NOST_RUNTIME_DIR", self.runtime().into()),
            ("XDG_CONFIG_HOME", home.join(".config").into()),
            ("XDG_STATE_HOME", home.join(".local/state").into()),
            ("XDG_DATA_HOME", home.join(".local/share").into()),
        ]
    }

    /// `nost args`, with a cleared environment and no terminal.
    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nost"));
        command
            .args(args)
            .env_clear()
            .envs(self.vars())
            .current_dir(self.home())
            .stdin(Stdio::null());
        command
    }

    /// Run a command to its end and collect what it printed.
    pub fn run(&self, args: &[&str]) -> Run {
        run(self.cmd(args)).unwrap_or_else(|| panic!("nost {args:?} did not finish"))
    }

    /// Run a command that must succeed, and return its standard output.
    pub fn ok(&self, args: &[&str]) -> String {
        let run = self.run(args);
        assert_eq!(run.code, 0, "nost {args:?}: {}", run.err);
        run.out
    }

    /// The sessions of `nost list --json`.
    pub fn sessions(&self) -> Vec<serde_json::Value> {
        let text = self.ok(&["list", "--json"]);
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        serde_json::from_value(value["sessions"].take()).unwrap()
    }

    /// The names of the sessions, sorted.
    pub fn names(&self) -> Vec<String> {
        let name = |s: &serde_json::Value| s["name"].as_str().unwrap().to_owned();
        let mut names: Vec<_> = self.sessions().iter().map(name).collect();
        names.sort();
        names
    }

    /// Run `nost args` on a new terminal of the given size.
    pub fn attach(&self, args: &[&str], rows: u16, cols: u16) -> Term {
        let mut argv: Vec<OsString> = vec!["/usr/bin/env".into(), "-i".into()];
        for (key, value) in self.vars() {
            let mut pair = OsString::from(format!("{key}="));
            pair.push(value);
            argv.push(pair);
        }
        argv.push(env!("CARGO_BIN_EXE_nost").into());
        argv.extend(args.iter().map(OsString::from));
        Term {
            pty: Pty::spawn(&argv, &self.home(), &[], rows, cols).unwrap(),
            emu: Emulator::new(rows, cols, 10_000),
            raw: Vec::new(),
            status: None,
        }
    }

    /// Live processes started in this world, as `(pid, command line)`.
    ///
    /// They are recognised by the runtime directory in their environment, so
    /// sessions, their programs and `setsid` children are all found, and
    /// nothing else is.
    pub fn processes(&self) -> Vec<(i32, String)> {
        let mark = format!("NOST_RUNTIME_DIR={}", self.runtime().display());
        let mut found = Vec::new();
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
                continue;
            };
            if environ.split(|&b| b == 0).any(|v| v == mark.as_bytes()) {
                let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
                let line = String::from_utf8_lossy(&line).replace('\0', " ");
                // A zombie has no command line and is not running.
                if !line.is_empty() {
                    found.push((pid, line.trim_end().to_owned()));
                }
            }
        }
        found
    }

    /// Wait until a process with exactly this command line runs; return its pid.
    pub fn process(&self, line: &str) -> i32 {
        until(line, || {
            let found = self.processes().into_iter().find(|(_, l)| l == line);
            found.map(|(pid, _)| pid)
        })
    }
}

impl Default for Env {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Env {
    /// Stop every session, then kill whatever of ours is still running.
    fn drop(&mut self) {
        let listed = run(self.cmd(&["list", "--json"])).map(|r| r.out);
        let value: serde_json::Value =
            serde_json::from_str(&listed.unwrap_or_default()).unwrap_or_default();
        for session in value["sessions"].as_array().into_iter().flatten() {
            if let Some(name) = session["name"].as_str() {
                run(self.cmd(&["stop", name]));
            }
        }
        for (pid, _) in self.processes() {
            if let Some(pid) = Pid::from_raw(pid) {
                let _ = rustix::process::kill_process(pid, Signal::KILL);
            }
        }
    }
}

/// Run a command; `None` if it, or a holder of its output, outlives [`PATIENCE`].
fn run(mut command: Command) -> Option<Run> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let read = |mut from: Box<dyn Read + Send>| {
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = from.read_to_end(&mut bytes);
            let _ = send.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        receive
    };
    let out = read(Box::new(child.stdout.take().unwrap()));
    let err = read(Box::new(child.stderr.take().unwrap()));
    let (Ok(out), Ok(err)) = (out.recv_timeout(PATIENCE), err.recv_timeout(PATIENCE)) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let code = child.wait().unwrap().code().unwrap_or(-1);
    Some(Run { code, out, err })
}

/// The user's terminal with `nost` running on it.
pub struct Term {
    pty: Pty,
    emu: Emulator,
    raw: Vec<u8>,
    status: Option<i32>,
}

impl Term {
    /// Show what was written so far and answer the terminal queries.
    fn pump(&mut self) {
        let mut buf = [0; 4096];
        // Bounded, so that endless output cannot keep us here.
        for _ in 0..256 {
            let Ok(n @ 1..) = rustix::io::read(&self.pty.master, &mut buf) else {
                break;
            };
            self.raw.extend_from_slice(&buf[..n]);
            self.emu.feed(&buf[..n]);
        }
        let replies = self.emu.take_replies();
        if !replies.is_empty() {
            let _ = rustix::io::write(&self.pty.master, &replies);
        }
    }

    /// Type these bytes; `\r` is Enter.
    pub fn send(&mut self, mut bytes: &[u8]) {
        until("the terminal to take input", || {
            self.pump();
            if let Ok(n) = rustix::io::write(&self.pty.master, bytes) {
                bytes = &bytes[n..];
            }
            bytes.is_empty().then_some(())
        });
    }

    /// Wait until `text` is on the screen or in the scrollback.
    ///
    /// Trailing blanks of a row are dropped, and the echo of typed input counts:
    /// wait for `$` as a prompt, and type `echo DO''NE` to wait for `DONE`.
    pub fn wait_for(&mut self, text: &str) {
        let start = Instant::now();
        while !self.history().iter().any(|line| line.contains(text)) {
            assert!(
                start.elapsed() < PATIENCE,
                "no '{text}' on the terminal:\n{}",
                self.history().join("\n")
            );
            std::thread::sleep(Duration::from_millis(10));
            self.pump();
        }
    }

    /// The visible rows.
    pub fn screen(&self) -> Vec<String> {
        self.emu.screen_text()
    }

    /// Scrollback and screen, as logical lines.
    pub fn history(&self) -> Vec<String> {
        self.emu.text(0, usize::MAX)
    }

    /// Every byte `nost` wrote to the terminal.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// Change the size of the terminal, as a window resize does.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.emu.resize(rows, cols);
        self.pty.resize(rows, cols).unwrap();
    }

    /// Wait for `nost` to leave the terminal; return its exit code, or 128 plus the signal.
    pub fn wait_exit(&mut self) -> i32 {
        let start = Instant::now();
        loop {
            self.pump();
            if let Some(code) = self.reap(WaitOptions::NOHANG) {
                self.pump();
                return code;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "nost did not exit:\n{}",
                self.history().join("\n")
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kill the client, as `kill -9` or a lost connection does.
    pub fn kill9(&mut self) {
        if self.status.is_none() {
            let _ = rustix::process::kill_process(self.pty.child, Signal::KILL);
            self.reap(WaitOptions::empty());
        }
    }

    /// Collect the exit of the client if it has ended.
    fn reap(&mut self, options: WaitOptions) -> Option<i32> {
        if self.status.is_none() {
            let found = rustix::process::waitpid(Some(self.pty.child), options).unwrap();
            self.status = found.and_then(|(_, status)| {
                let signal = status.terminating_signal().map(|s| 128 + s);
                status.exit_status().or(signal)
            });
        }
        self.status
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.kill9();
    }
}
