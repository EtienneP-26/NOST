//! Print the text of a session.

use std::io::{ErrorKind, Write};
use std::time::Duration;

use serde::Serialize;

use crate::cli::ReadArgs;
use crate::cmd::send::unexpected;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::proto::{Reply, Request, State};
use crate::{ipc, seq};

/// Time the session has to answer.
const ANSWER: Duration = Duration::from_secs(10);
/// Version of the `--json` document.
const SCHEMA: u32 = 1;

/// The `--json` document.
#[derive(Serialize)]
struct Document<'a> {
    schema: u32,
    name: &'a str,
    state: State,
    reason: Option<String>,
    alternate_screen: bool,
    truncated: bool,
    lines: Vec<String>,
}

/// Print the text of a session.
pub fn run(args: ReadArgs, _cfg: &Config) -> Result<(), Error> {
    print(&output(&args)?)
}

/// Ask the session for its text and format it.
fn output(args: &ReadArgs) -> Result<String, Error> {
    let request = Request::Read {
        lines: args.lines,
        screen: args.screen,
        since_last: args.since_last,
    };
    let reply = ipc::request(&args.name, &request, Some(ANSWER))?;
    let Reply::Text {
        lines,
        truncated,
        alternate_screen,
        state,
        reason,
    } = reply
    else {
        return Err(unexpected(&args.name));
    };
    if !args.json {
        return Ok(plain(&lines));
    }
    json(&Document {
        schema: SCHEMA,
        name: &args.name,
        state,
        reason,
        alternate_screen,
        truncated,
        lines,
    })
}

/// One line each; no control character but the tab reaches the terminal.
fn plain(lines: &[String]) -> String {
    let safe = |line: &String| {
        let parts: Vec<_> = line.split('\t').map(seq::printable).collect();
        parts.join("\t") + "\n"
    };
    lines.iter().map(safe).collect()
}

/// The document on one line.
fn json(document: &Document) -> Result<String, Error> {
    serde_json::to_string(document)
        .map(|text| text + "\n")
        .map_err(|e| Error::new(Code::Other, format!("cannot encode the text: {e}")))
}

/// Write to stdout; a closed pipe is not a failure.
fn print(text: &str) -> Result<(), Error> {
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => {
            Err(Error::new(Code::Other, format!("cannot write: {e}")))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::list::fake;
    use crate::proto::Response;

    /// Arguments of `read web`.
    fn args(json: bool) -> ReadArgs {
        ReadArgs {
            name: "web".into(),
            lines: Some(7),
            screen: false,
            since_last: false,
            json,
        }
    }

    /// The options reach the session and its lines are printed, plain or as JSON.
    #[test]
    fn asks_and_formats() {
        let Some(dir) = fake::sandbox() else { return };
        assert_eq!(output(&args(false)).unwrap_err().code, Code::NotFound);
        let requests = fake::serve(&dir, "web", |_| {
            Response::Ok(Reply::Text {
                lines: vec!["a\tb".into(), "\x1b[2J".into()],
                truncated: true,
                alternate_screen: false,
                state: State::Idle,
                reason: None,
            })
        });
        assert_eq!(output(&args(false)).unwrap(), "a\tb\n^[[2J\n");
        let expected = Request::Read {
            lines: Some(7),
            screen: false,
            since_last: false,
        };
        assert_eq!(requests.try_recv().unwrap(), expected);
        let got: serde_json::Value = serde_json::from_str(&output(&args(true)).unwrap()).unwrap();
        let expected = serde_json::json!({"schema": 1, "name": "web", "state": "idle",
            "reason": null, "alternate_screen": false, "truncated": true,
            "lines": ["a\tb", "\u{1b}[2J"]});
        assert_eq!(got, expected);
    }

    /// An error or a wrong reply prints no text.
    #[test]
    fn reports_failures() {
        let Some(dir) = fake::sandbox() else { return };
        fake::session(&dir, "web", None);
        assert_eq!(output(&args(false)).unwrap_err().code, Code::Version);
    }
}
