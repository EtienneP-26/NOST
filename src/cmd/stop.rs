//! Stop sessions and their processes.

use std::time::{Duration, Instant};

use rustix::process::{Pid, PidfdFlags, Signal};

use crate::cli::StopArgs;
use crate::config::Config;
use crate::error::{Code, Error, shown};
use crate::proto::{Reply, Request};
use crate::{ipc, paths, proc, seq};

/// Time a session has to answer before it is killed from outside.
const ANSWER: Duration = Duration::from_secs(10);
/// Time the processes of an unresponsive session get to end by themselves.
const GRACE: Duration = Duration::from_secs(2);

/// Processes that could not be stopped, as `(pid, command line)`.
type Survivors = Vec<(i32, String)>;

/// Stop sessions and their processes.
pub fn run(args: StopArgs, _cfg: &Config) -> Result<(), Error> {
    stop(&args, ANSWER)
}

/// Stop every target, even after a failure, and report all that went wrong.
fn stop(args: &StopArgs, answer: Duration) -> Result<(), Error> {
    let mut survivors = Vec::new();
    let mut failure = None;
    for name in targets(args)? {
        match stop_one(&name, answer) {
            Ok(left) => survivors.extend(left),
            Err(e) => {
                if let Some(earlier) = failure.replace(e) {
                    eprintln!("error: {}", shown(&earlier.msg));
                }
            }
        }
    }
    match failure {
        Some(e) => {
            report(&survivors).unwrap_or_else(|left| eprintln!("error: {}", shown(&left.msg)));
            Err(e)
        }
        None => report(&survivors),
    }
}

/// The names to stop: the given one, or those of the group.
fn targets(args: &StopArgs) -> Result<Vec<String>, Error> {
    if let Some(name) = &args.name {
        return Ok(vec![name.clone()]);
    }
    let group = args.group.as_deref().unwrap_or_default();
    paths::valid_name(group)?;
    let names: Vec<_> = ipc::list()
        .into_iter()
        .filter(|s| s.group.as_deref() == Some(group))
        .map(|s| s.name)
        .collect();
    if names.is_empty() {
        let msg = format!("no session in group '{group}'");
        return Err(Error::new(Code::NotFound, msg).with_hint("nost list"));
    }
    Ok(names)
}

/// Ask one session to stop, or kill it if it does not answer.
fn stop_one(name: &str, answer: Duration) -> Result<Survivors, Error> {
    match ipc::request(name, &Request::Stop, Some(answer)) {
        Ok(Reply::Stopped { survivors }) => Ok(survivors),
        Ok(_) => {
            let msg = format!("session '{name}' sent an unexpected answer");
            Err(Error::new(Code::Version, msg))
        }
        Err(e) if e.code == Code::Timeout || e.is_reset() => force_stop(name),
        Err(e) => Err(e),
    }
}

/// Kill the tree of an unresponsive session, then the session, and remove its socket.
fn force_stop(name: &str) -> Result<Survivors, Error> {
    let stream = ipc::connect(name)?;
    let pid = Pid::from_raw(ipc::check_peer(&stream)?)
        .filter(|pid| !pid.is_init() && *pid != rustix::process::getpid())
        .ok_or_else(|| Error::new(Code::Other, format!("cannot kill session '{name}'")))?;
    // Opened before the tree is killed, so the pid cannot be reused meanwhile.
    let pinned = rustix::process::pidfd_open(pid, PidfdFlags::empty());
    let survivors = proc::kill_tree(pid, GRACE, &mut || {});
    // A failure shows below: the socket keeps answering.
    let _ = match pinned {
        Ok(fd) => rustix::process::pidfd_send_signal(fd, Signal::KILL),
        Err(rustix::io::Errno::NOSYS) => rustix::process::kill_process(pid, Signal::KILL),
        Err(e) => Err(e),
    };
    drop(stream);
    wait_gone(name)?;
    Ok(survivors)
}

/// Wait until nothing listens; [`ipc::connect`] then removes the socket.
fn wait_gone(name: &str) -> Result<(), Error> {
    let start = Instant::now();
    loop {
        match ipc::connect(name) {
            Err(e) if e.code == Code::NotFound => return Ok(()),
            _ if start.elapsed() >= GRACE => {
                let msg = format!("session '{name}' could not be killed");
                return Err(Error::new(Code::Other, msg));
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Fail with the list of the processes that survived, if any.
fn report(survivors: &[(i32, String)]) -> Result<(), Error> {
    if survivors.is_empty() {
        return Ok(());
    }
    let list: Vec<_> = survivors
        .iter()
        .map(|(pid, cmd)| format!("{pid} ({})", seq::printable(cmd)))
        .collect();
    let msg = format!("processes still running: {}", list.join(", "));
    Err(Error::new(Code::Other, msg).with_hint("stop them with 'sudo kill'"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::cmd::list::fake;
    use crate::proto::Response;

    /// Arguments of `stop`.
    fn args(name: Option<&str>, group: Option<&str>) -> StopArgs {
        StopArgs {
            name: name.map(Into::into),
            group: group.map(Into::into),
        }
    }

    /// The named session receives the order; an unknown one is not found.
    #[test]
    fn stops_a_session_by_name() {
        let Some(dir) = fake::sandbox() else { return };
        let requests = fake::session(&dir, "web", None);
        stop(&args(Some("web"), None), ANSWER).unwrap();
        assert_eq!(requests.try_recv().unwrap(), Request::Stop);
        let err = stop(&args(Some("nope"), None), ANSWER).unwrap_err();
        assert_eq!(err.code, Code::NotFound);
    }

    /// Only the members of the group are stopped.
    #[test]
    fn stops_a_group() {
        let Some(dir) = fake::sandbox() else { return };
        let inside = fake::session(&dir, "a", Some("ci"));
        let outside = fake::session(&dir, "b", None);
        stop(&args(None, Some("ci")), ANSWER).unwrap();
        assert!(inside.try_iter().any(|r| r == Request::Stop));
        assert!(!outside.try_iter().any(|r| r == Request::Stop));
        let err = stop(&args(None, Some("none")), ANSWER).unwrap_err();
        assert_eq!(err.code, Code::NotFound);
    }

    /// Survivors make the command fail, with their text made printable.
    #[test]
    fn survivors_are_listed() {
        let Some(dir) = fake::sandbox() else { return };
        fake::serve(&dir, "web", |_| {
            Response::Ok(Reply::Stopped {
                survivors: vec![(42, "su\x1bdo".into())],
            })
        });
        let err = stop(&args(Some("web"), None), ANSWER).unwrap_err();
        assert_eq!(err.code, Code::Other);
        assert_eq!(err.msg, "processes still running: 42 (su^[do)");
    }

    /// Not a test by itself: the process of a session that never answers.
    #[test]
    fn hung_session() {
        let Some(dir) = std::env::var_os("NOST_FAKE_HANG").map(PathBuf::from) else {
            return;
        };
        let _listener = UnixListener::bind(dir.join("hung.sock")).unwrap();
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        fs::write(dir.join("pid.tmp"), child.id().to_string()).unwrap();
        fs::rename(dir.join("pid.tmp"), dir.join("pid")).unwrap();
        child.wait().unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    /// A silent session is killed with its processes and its socket removed.
    #[test]
    fn kills_an_unresponsive_session() {
        let Some(dir) = fake::sandbox() else { return };
        let mut hung = Command::new(std::env::current_exe().unwrap())
            .args(["cmd::stop::tests::hung_session", "--exact"])
            .env("NOST_FAKE_HANG", &dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !dir.join("pid").exists() {
            assert!(start.elapsed() < ANSWER, "the fake did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let sleeper = fs::read_to_string(dir.join("pid")).unwrap();
        stop(&args(Some("hung"), None), Duration::from_millis(200)).unwrap();
        assert!(!hung.wait().unwrap().success());
        assert!(!dir.join("hung.sock").exists());
        let stat = fs::read_to_string(format!("/proc/{sleeper}/stat"));
        assert!(stat.map_or(true, |s| s.contains(") Z ")));
    }
}
