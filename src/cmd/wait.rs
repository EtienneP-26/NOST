//! Block until a session meets a condition.

use std::time::Duration;

use crate::cli::{StateArg, WaitArgs};
use crate::cmd::send::unexpected;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::ipc;
use crate::proto::{Reply, Request, State, WaitCond, WaitOutcome};

/// Time the session has to answer after the timeout it was given.
const MARGIN: Duration = Duration::from_secs(10);

/// Block until the session meets the condition.
pub fn run(args: WaitArgs, _cfg: &Config) -> Result<(), Error> {
    let timeout = args.timeout;
    let name = args.name.clone();
    let request = Request::Wait {
        cond: condition(args),
        timeout_ms: timeout.map(millis),
    };
    let deadline = timeout.map(|t| t.saturating_add(MARGIN));
    match ipc::request(&name, &request, deadline)? {
        Reply::Waited {
            outcome,
            state,
            reason,
        } => {
            println!("{}", verdict(&name, outcome, state, reason)?);
            Ok(())
        }
        _ => Err(unexpected(&name)),
    }
}

/// The one condition the command line allows.
fn condition(args: WaitArgs) -> WaitCond {
    match (args.pattern, args.idle) {
        (Some(pattern), _) => WaitCond::Match(pattern),
        (None, Some(idle)) => WaitCond::Idle(millis(idle)),
        (None, None) => WaitCond::State(args.state.into_iter().map(state_of).collect()),
    }
}

/// Whole milliseconds, capped at what the protocol carries.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The protocol state named on the command line.
fn state_of(arg: StateArg) -> State {
    match arg {
        StateArg::Working => State::Working,
        StateArg::Waiting => State::Waiting,
        StateArg::Idle => State::Idle,
        StateArg::Done => State::Done,
        StateArg::Failed => State::Failed,
    }
}

/// The state to print if the condition was met, else the exit code that says why.
fn verdict(
    name: &str,
    outcome: WaitOutcome,
    state: State,
    reason: Option<String>,
) -> Result<String, Error> {
    let reason = reason.map_or(String::new(), |r| {
        format!(", {}", crate::seq::printable(&r))
    });
    let state = format!("{}{reason}", state.name());
    let (code, what) = match outcome {
        WaitOutcome::Matched => return Ok(state),
        WaitOutcome::Timeout => (Code::Timeout, "timed out waiting for"),
        WaitOutcome::Ended => (Code::Ended, "the condition was not met before the end of"),
    };
    let msg = format!("{what} session '{name}' ({state})");
    Err(Error::new(code, msg).with_hint(format!("nost read {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::list::fake;
    use crate::proto::Response;

    /// Arguments of `wait web` with these conditions.
    fn args(state: &[StateArg], pattern: Option<&str>, idle: Option<u64>) -> WaitArgs {
        WaitArgs {
            name: "web".into(),
            state: state.to_vec(),
            pattern: pattern.map(Into::into),
            idle: idle.map(Duration::from_millis),
            timeout: None,
        }
    }

    /// Serve a session that ends every wait with `outcome`.
    fn serve(dir: &std::path::Path, outcome: WaitOutcome) -> std::sync::mpsc::Receiver<Request> {
        fake::serve(dir, "web", move |_| {
            Response::Ok(Reply::Waited {
                outcome,
                state: State::Working,
                reason: None,
            })
        })
    }

    /// Each condition and the timeout reach the session; a match succeeds.
    #[test]
    fn sends_the_condition() {
        let Some(dir) = fake::sandbox() else { return };
        let cfg = Config::default();
        let gone = run(args(&[StateArg::Done], None, None), &cfg).unwrap_err();
        assert_eq!(gone.code, Code::NotFound);
        let requests = serve(&dir, WaitOutcome::Matched);
        let states = [StateArg::Working, StateArg::Waiting, StateArg::Idle];
        let all = [&states[..], &[StateArg::Done, StateArg::Failed]].concat();
        let mut timed = args(&all, None, None);
        timed.timeout = Some(Duration::from_secs(2));
        run(timed, &cfg).unwrap();
        run(args(&[], Some("ok$"), None), &cfg).unwrap();
        run(args(&[], None, Some(500)), &cfg).unwrap();
        let wait = |cond, timeout_ms| Request::Wait { cond, timeout_ms };
        let states = WaitCond::State(vec![
            State::Working,
            State::Waiting,
            State::Idle,
            State::Done,
            State::Failed,
        ]);
        assert_eq!(requests.try_recv().unwrap(), wait(states, Some(2000)));
        let matching = WaitCond::Match("ok$".into());
        assert_eq!(requests.try_recv().unwrap(), wait(matching, None));
        let idle = wait(WaitCond::Idle(500), None);
        assert_eq!(requests.try_recv().unwrap(), idle);
    }

    /// Timeout exits 6, the end of the session 7.
    #[test]
    fn exit_codes_follow_the_outcome() {
        let code = |o| verdict("web", o, State::Done, Some("exit 0".into())).map_err(|e| e.code);
        assert_eq!(code(WaitOutcome::Matched), Ok("done, exit 0".into()));
        assert_eq!(code(WaitOutcome::Timeout), Err(Code::Timeout));
        assert_eq!(code(WaitOutcome::Ended), Err(Code::Ended));
    }

    /// The outcome sent by the session reaches the exit code, and a wrong reply is an error.
    #[test]
    fn reports_the_session_answer() {
        let Some(dir) = fake::sandbox() else { return };
        serve(&dir, WaitOutcome::Timeout);
        let cfg = Config::default();
        let e = run(args(&[StateArg::Done], None, None), &cfg).unwrap_err();
        assert_eq!(e.code, Code::Timeout);
        assert!(e.msg.contains("working"));
        fake::session(&dir, "db", None);
        let mut other = args(&[StateArg::Done], None, None);
        other.name = "db".into();
        assert_eq!(run(other, &cfg).unwrap_err().code, Code::Version);
    }
}
