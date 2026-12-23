//! Parent side of starting a session process.
//!
//! `nost __session` is started with stdin and stdout piped and stderr appended to the session log.
//! It reads one [`SessionSpec`] from stdin, up to end of file, and writes one [`Answer`] line.
//! It inherits no other descriptor from here and takes the directory lock itself.

use std::ffi::OsString;
use std::fs::{DirBuilder, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Code, Error};
use crate::proto::{self, Response, SessionInfo};

/// What the session process must start.
#[derive(Serialize, Deserialize)]
pub struct SessionSpec {
    pub name: String,
    pub group: Option<String>,
    pub dir: PathBuf,
    /// `None` starts an interactive `$SHELL`.
    pub command: Option<Vec<String>>,
    pub rows: u16,
    pub cols: u16,
    pub handoff: Option<Handoff>,
}

/// A command a human is asked to run in the new session.
#[derive(Serialize, Deserialize)]
pub struct Handoff {
    pub command: String,
    pub prefill: bool,
    pub note: Option<String>,
}

/// The line the session process answers: `{"ok":{...}}` or `{"err":{...}}`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // one short-lived value per session
pub enum Answer {
    Ok(SessionInfo),
    Err {
        code: u8,
        msg: String,
        hint: Option<String>,
    },
}

impl From<Result<SessionInfo, Error>> for Answer {
    /// Describe how the start went.
    fn from(result: Result<SessionInfo, Error>) -> Self {
        match result {
            Ok(info) => Self::Ok(info),
            Err(e) => Self::Err {
                code: e.code as u8,
                msg: e.msg,
                hint: e.hint,
            },
        }
    }
}

impl Answer {
    /// Turn the answer back into the session or the error it carries.
    fn into_result(self) -> Result<SessionInfo, Error> {
        match self {
            Self::Ok(info) => Ok(info),
            Self::Err { code, msg, hint } => Response::Err { code, msg, hint }
                .into_result()
                .and_then(|_| Err(failed("the session process failed"))),
        }
    }
}

/// Start a detached session process and wait until it is ready or has failed.
pub fn spawn_session(spec: &SessionSpec, cfg: &Config) -> Result<SessionInfo, Error> {
    let exe =
        std::env::current_exe().map_err(|e| failed(format!("cannot find the nost binary: {e}")))?;
    let mut command = session_command(&exe, cfg.session.systemd_scope);
    command.stderr(log_stderr());
    // The session changes directory, so a relative runtime directory must be fixed now.
    if let Some(dir) = absolute_runtime_dir(std::env::var_os("NOST_RUNTIME_DIR")) {
        command.env("NOST_RUNTIME_DIR", dir);
    }
    exchange(command, spec)
}

/// The command line of the session process, without anything about the session.
///
/// It must not get its own process group: the child could then not call `setsid`.
fn session_command(exe: &Path, scope: bool) -> Command {
    let mut command = if scope {
        let mut run = Command::new("systemd-run");
        run.args(["--user", "--scope", "--quiet", "--collect"])
            .arg(exe);
        run
    } else {
        Command::new(exe)
    };
    command.arg("__session");
    command
}

/// The runtime directory override made absolute, if there is one.
fn absolute_runtime_dir(value: Option<OsString>) -> Option<PathBuf> {
    let value = value.filter(|v| !v.is_empty())?;
    std::path::absolute(value).ok()
}

/// Where the session stderr goes: the log, or nowhere if it cannot be opened.
fn log_stderr() -> Stdio {
    let path = log_path(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"));
    path.and_then(|p| open_log(&p).ok())
        .map_or_else(Stdio::null, Stdio::from)
}

/// Path of the session log; relative directories are ignored.
fn log_path(xdg_state: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let absolute = |v: Option<OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    let base = absolute(xdg_state).or_else(|| absolute(home).map(|h| h.join(".local/state")))?;
    Some(base.join("nost/session.log"))
}

/// Open the log for appending, creating it private.
fn open_log(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
}

/// Start `command`, hand it `spec` and read its answer.
fn exchange(mut command: Command, spec: &SessionSpec) -> Result<SessionInfo, Error> {
    let input = serde_json::to_vec(spec).map_err(|e| {
        Error::new(Code::Usage, format!("cannot describe the session: {e}"))
            .with_hint("use a directory whose name is valid UTF-8")
    })?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| failed(format!("cannot start the session process: {e}")))?;
    let answer = talk(&mut child, &input);
    // Reap the child when it ends, for as long as this process lives.
    std::thread::spawn(move || child.wait());
    answer
}

/// Send the parameters, close stdin and wait for the answer line.
fn talk(child: &mut Child, input: &[u8]) -> Result<SessionInfo, Error> {
    if let Some(mut stdin) = child.stdin.take() {
        // A child that failed early may not read; its answer says why.
        let _ = stdin.write_all(input);
    }
    match child.stdout.take() {
        Some(stdout) => read_answer(stdout),
        None => Err(failed("the session process has no output")),
    }
}

/// Read one bounded JSON line and decode it.
fn read_answer(from: impl Read) -> Result<SessionInfo, Error> {
    let mut line = Vec::new();
    BufReader::new(from.take(proto::MAX_FRAME as u64))
        .read_until(b'\n', &mut line)
        .map_err(|e| failed(format!("cannot read from the session process: {e}")))?;
    let answer: Answer = serde_json::from_slice(&line)
        .map_err(|_| failed("the session process ended without a valid answer"))?;
    answer.into_result()
}

/// A start failure, pointing at the log.
fn failed(msg: impl Into<String>) -> Error {
    Error::new(Code::Other, msg).with_hint("see nost/session.log in your XDG state directory")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::State;

    /// A minimal parameter set.
    fn spec() -> SessionSpec {
        SessionSpec {
            name: "work".into(),
            group: None,
            dir: "/tmp".into(),
            command: None,
            rows: 24,
            cols: 80,
            handoff: None,
        }
    }

    /// A description of a session, as the child would send it.
    fn info() -> SessionInfo {
        SessionInfo {
            proto: proto::VERSION,
            version: "0.1.0".into(),
            id: "0123456789abcdef".into(),
            name: "work".into(),
            group: None,
            pid: 10,
            child_pid: 11,
            tty: "/dev/pts/1".into(),
            state: State::Working,
            reason: None,
            state_since: 1,
            created: 1,
            last_activity: 1,
            dir: "/tmp".into(),
            command: "sh".into(),
            foreground: None,
            exit_code: None,
            exit_signal: None,
            clients: 0,
            rows: 24,
            cols: 80,
        }
    }

    /// Run a shell script in place of the session process.
    fn fake(script: &str, arg: &str) -> Result<SessionInfo, Error> {
        let mut command = Command::new("sh");
        command.args(["-c", script, "sh", arg]);
        exchange(command, &spec())
    }

    /// The answer line as the child writes it.
    fn line(result: Result<SessionInfo, Error>) -> String {
        serde_json::to_string(&Answer::from(result)).unwrap()
    }

    /// The child receives the parameters on stdin and its `ok` line is returned.
    #[test]
    fn hands_over_the_spec_and_returns_the_session() {
        let script = r#"grep -q '"name":"work"' || exit 1; printf '%s\n' "$1""#;
        let text = line(Ok(info()));
        assert!(text.starts_with(r#"{"ok":{"proto":"#));
        assert_eq!(fake(script, &text).unwrap(), info());
    }

    /// An `err` line keeps its code, message and hint.
    #[test]
    fn returns_the_error_of_the_child() {
        let sent = Error::new(Code::Exists, "taken").with_hint("open it");
        let got = fake(r#"printf '%s\n' "$1""#, &line(Err(sent))).unwrap_err();
        assert_eq!(got.code, Code::Exists);
        assert_eq!(got.msg, "taken");
        assert_eq!(got.hint.as_deref(), Some("open it"));
    }

    /// A silent or garbled child is a failure, not a hang.
    #[test]
    fn rejects_a_missing_or_invalid_answer() {
        for script in ["exit 0", "echo nonsense"] {
            let got = fake(script, "").unwrap_err();
            assert_eq!(got.code, Code::Other);
            assert!(got.hint.is_some());
        }
    }

    /// A binary that cannot be run is reported.
    #[test]
    fn reports_a_child_that_cannot_start() {
        let command = Command::new("/nonexistent/nost");
        assert!(exchange(command, &spec()).is_err());
    }

    /// Only the hidden subcommand is on the command line, with or without a scope.
    #[test]
    fn builds_the_command_line() {
        let parts = |c: &Command| {
            std::iter::once(c.get_program())
                .chain(c.get_args())
                .map(|s| s.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let exe = Path::new("/bin/nost");
        assert_eq!(parts(&session_command(exe, false)), "/bin/nost __session");
        assert_eq!(
            parts(&session_command(exe, true)),
            "systemd-run --user --scope --quiet --collect /bin/nost __session"
        );
    }

    /// The log lives in the state directory and is private.
    #[test]
    fn places_and_protects_the_log() {
        let home = Some(OsString::from("/home/u"));
        let relative = Some(OsString::from("state"));
        assert_eq!(
            log_path(relative, home).unwrap(),
            Path::new("/home/u/.local/state/nost/session.log")
        );
        assert_eq!(log_path(None, None), None);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nost/session.log");
        let file = open_log(&path).unwrap();
        let mode = std::os::unix::fs::MetadataExt::mode(&file.metadata().unwrap());
        assert_eq!(mode & 0o077, 0);
    }

    /// A relative override is made absolute; an empty one is ignored.
    #[test]
    fn fixes_a_relative_runtime_dir() {
        let dir = absolute_runtime_dir(Some("run".into())).unwrap();
        assert!(dir.is_absolute() && dir.ends_with("run"));
        assert_eq!(absolute_runtime_dir(Some("".into())), None);
    }
}
