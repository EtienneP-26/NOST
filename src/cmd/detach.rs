//! Leave the current session without stopping it.

use std::io;
use std::os::fd::AsFd;

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::ipc;
use crate::proto::{Request, SessionInfo};

/// Leave the current session without stopping it.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    let name = target(ipc::current(), terminal().as_deref())?;
    ipc::request(&name, &Request::DetachLeader, None)?;
    Ok(())
}

/// Name of the session to detach from: the one that owns our terminal.
pub(crate) fn target(session: Option<SessionInfo>, tty: Option<&str>) -> Result<String, Error> {
    let Some(session) = session else {
        let msg = "not inside a nost session";
        return Err(Error::new(Code::NotPossible, msg));
    };
    if tty == Some(session.tty.as_str()) {
        return Ok(session.name);
    }
    let msg = format!("not on the terminal of session '{}'", session.name);
    let hint = "run it in the session itself, or use the detach key";
    Err(Error::new(Code::NotPossible, msg).with_hint(hint))
}

/// Path of the terminal on the first standard stream that has one.
pub(crate) fn terminal() -> Option<String> {
    let (stdin, stderr, stdout) = (io::stdin(), io::stderr(), io::stdout());
    tty_name(&stdin)
        .or_else(|| tty_name(&stderr))
        .or_else(|| tty_name(&stdout))
}

/// Path of the terminal behind `stream`, if it is one.
fn tty_name(stream: &impl AsFd) -> Option<String> {
    let name = rustix::termios::ttyname(stream, Vec::new()).ok()?;
    name.into_string().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{State, VERSION};

    /// A session named `work` on `/dev/pts/7`.
    fn work() -> SessionInfo {
        SessionInfo {
            proto: VERSION,
            version: String::new(),
            id: "id".into(),
            name: "work".into(),
            group: None,
            pid: 1,
            child_pid: 2,
            tty: "/dev/pts/7".into(),
            state: State::Idle,
            reason: None,
            state_since: 0,
            created: 0,
            last_activity: 0,
            dir: "/".into(),
            command: "sh".into(),
            foreground: None,
            exit_code: None,
            exit_signal: None,
            clients: 1,
            rows: 24,
            cols: 80,
        }
    }

    /// Only the session that owns our terminal is detached.
    #[test]
    fn detaches_only_from_its_own_terminal() {
        let name = target(Some(work()), Some("/dev/pts/7")).unwrap();
        assert_eq!(name, "work");
        for tty in [Some("/dev/pts/8"), None] {
            let err = target(Some(work()), tty).unwrap_err();
            assert_eq!(err.code, Code::NotPossible);
            assert!(err.hint.is_some());
        }
    }

    /// Outside a session, or with a stale id, there is nothing to leave.
    #[test]
    fn refuses_outside_a_session() {
        let err = target(None, Some("/dev/pts/7")).unwrap_err();
        assert_eq!(err.code, Code::NotPossible);
    }
}
