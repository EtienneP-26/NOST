//! Enter a session.

use std::io::{self, BufRead, Write};

use crate::cli::OpenArgs;
use crate::client::{self, Opts, term};
use crate::cmd::detach;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::proto::{Request, SessionInfo, State};
use crate::{ipc, seq};

/// Where the command runs from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Outside,
    /// On the terminal of the session of this name.
    Inside(String),
}

/// What `open` without a name does.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Open(String),
    Ask(Vec<SessionInfo>),
}

/// What the user answered to the list.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Pick(usize),
    Cancel,
    Again,
}

/// Enter a session.
pub fn run(args: OpenArgs, cfg: &Config) -> Result<(), Error> {
    let command = match &args.name {
        Some(name) => format!("open {}", name.escape_debug()),
        None => "open".into(),
    };
    let place = place(&command)?;
    term::require_tty()?;
    let Some(name) = args.name.map_or_else(|| select(&place), |n| Ok(Some(n)))? else {
        return Ok(());
    };
    enter(place, &name, args.read_only, cfg)
}

/// Attach from outside, switch from inside.
fn enter(place: Place, name: &str, read_only: bool, cfg: &Config) -> Result<(), Error> {
    match place {
        Place::Outside => client::attach(name, Opts { read_only }, cfg),
        Place::Inside(_) if read_only => {
            let msg = "cannot switch to read-only from inside a session";
            Err(Error::new(Code::NotPossible, msg).with_hint("detach first, then run it again"))
        }
        Place::Inside(current) => switch(&current, name),
    }
}

/// Find where we are; `command` is what the hint tells to run again.
pub(crate) fn place(command: &str) -> Result<Place, Error> {
    decide(ipc::current(), detach::terminal().as_deref(), command)
}

/// Nesting rule: a session may only be driven from its own terminal.
fn decide(session: Option<SessionInfo>, tty: Option<&str>, command: &str) -> Result<Place, Error> {
    if session.is_none() {
        return Ok(Place::Outside);
    }
    let hint = format!("env -u NOST_ID nost {command}");
    let name = detach::target(session, tty).map_err(|e| e.with_hint(hint))?;
    Ok(Place::Inside(name))
}

/// Make the terminal attached to `current` go to `target`.
pub(crate) fn switch(current: &str, target: &str) -> Result<(), Error> {
    if current == target {
        return Ok(());
    }
    // Fail here, with the right exit code, if there is no such session.
    ipc::request(target, &Request::Info, None)?;
    let target = target.into();
    ipc::request(current, &Request::SwitchLeader { target }, None)?;
    Ok(())
}

/// The session to open when none is named; `None` if the user gave up.
fn select(place: &Place) -> Result<Option<String>, Error> {
    let mut sessions = ipc::list();
    if let Place::Inside(current) = place {
        sessions.retain(|s| s.name != *current);
    }
    match choose(sessions)? {
        Choice::Open(name) => Ok(Some(name)),
        Choice::Ask(sessions) => ask(&sessions),
    }
}

/// The oldest waiting session, else the only one, else ask.
fn choose(mut sessions: Vec<SessionInfo>) -> Result<Choice, Error> {
    let waiting = sessions.iter().filter(|s| s.state == State::Waiting);
    if let Some(session) = waiting.min_by_key(|s| s.state_since) {
        return Ok(Choice::Open(session.name.clone()));
    }
    if sessions.len() > 1 {
        return Ok(Choice::Ask(sessions));
    }
    match sessions.pop() {
        Some(session) => Ok(Choice::Open(session.name)),
        None => Err(Error::new(Code::NotFound, "no session to open").with_hint("nost new <name>")),
    }
}

/// Show the numbered list and read the choice.
fn ask(sessions: &[SessionInfo]) -> Result<Option<String>, Error> {
    let failed = |e: io::Error| Error::new(Code::Other, format!("cannot ask: {e}"));
    let mut out = io::stdout();
    out.write_all(listing(sessions).as_bytes())
        .map_err(failed)?;
    loop {
        write!(out, "number (q to quit): ")
            .and_then(|()| out.flush())
            .map_err(failed)?;
        let mut line = String::new();
        // The end of input gives up, like an empty line.
        io::stdin().lock().read_line(&mut line).map_err(failed)?;
        match answer(&line, sessions.len()) {
            Answer::Pick(i) => return Ok(Some(sessions[i].name.clone())),
            Answer::Cancel => return Ok(None),
            Answer::Again => {}
        }
    }
}

/// One short line for each session, readable on a phone.
fn listing(sessions: &[SessionInfo]) -> String {
    let line = |(i, s): (usize, &SessionInfo)| {
        let reason = seq::printable(s.reason.as_deref().unwrap_or_default());
        let text = format!(
            "{}) {}  {} {reason}",
            i + 1,
            seq::printable(&s.name),
            s.state.name()
        );
        format!("{}\n", text.trim_end())
    };
    sessions.iter().enumerate().map(line).collect()
}

/// Read a line typed at the list of `count` sessions.
fn answer(line: &str, count: usize) -> Answer {
    match line.trim() {
        "" | "q" => Answer::Cancel,
        text => match text.parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => Answer::Pick(n - 1),
            _ => Answer::Again,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::VERSION;

    /// A session on `/dev/pts/7` in the given state since `since`.
    fn session(name: &str, state: State, since: u64) -> SessionInfo {
        SessionInfo {
            proto: VERSION,
            version: String::new(),
            id: name.into(),
            name: name.into(),
            group: None,
            pid: 1,
            child_pid: 2,
            tty: "/dev/pts/7".into(),
            state,
            reason: None,
            state_since: since,
            created: 0,
            last_activity: 0,
            dir: "/".into(),
            command: "sh".into(),
            foreground: None,
            exit_code: None,
            exit_signal: None,
            clients: 0,
            rows: 24,
            cols: 80,
        }
    }

    /// The session that has waited longest wins over everything.
    #[test]
    fn opens_the_oldest_waiting_session() {
        let sessions = vec![
            session("a", State::Idle, 1),
            session("b", State::Waiting, 9),
            session("c", State::Waiting, 5),
        ];
        assert_eq!(choose(sessions).unwrap(), Choice::Open("c".into()));
    }

    /// One session opens, several are listed, none is an error.
    #[test]
    fn opens_asks_or_fails_without_a_waiting_session() {
        let one = vec![session("a", State::Idle, 1)];
        assert_eq!(choose(one).unwrap(), Choice::Open("a".into()));
        let two = vec![session("a", State::Idle, 1), session("b", State::Done, 2)];
        assert!(matches!(choose(two).unwrap(), Choice::Ask(s) if s.len() == 2));
        assert_eq!(choose(Vec::new()).unwrap_err().code, Code::NotFound);
    }

    /// Numbers in range pick, `q` or nothing quits, the rest asks again.
    #[test]
    fn reads_the_answer_to_the_list() {
        assert_eq!(answer("2\n", 3), Answer::Pick(1));
        for quit in ["", "\n", " q\n"] {
            assert_eq!(answer(quit, 3), Answer::Cancel);
        }
        for bad in ["0", "4", "-1", "b", "99999999999999999999"] {
            assert_eq!(answer(bad, 3), Answer::Again);
        }
    }

    /// Inside only on the terminal of the session; another terminal is refused.
    #[test]
    fn decides_the_nesting() {
        let tty = Some("/dev/pts/7");
        assert_eq!(decide(None, tty, "open").unwrap(), Place::Outside);
        let work = || Some(session("work", State::Idle, 0));
        let inside = decide(work(), tty, "open").unwrap();
        assert_eq!(inside, Place::Inside("work".into()));
        let err = decide(work(), Some("/dev/pts/8"), "open b").unwrap_err();
        assert_eq!(err.code, Code::NotPossible);
        assert_eq!(err.hint.as_deref(), Some("env -u NOST_ID nost open b"));
    }
}
