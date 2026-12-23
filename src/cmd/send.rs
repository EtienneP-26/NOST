//! Type into a session.

use std::io::{self, Read};
use std::time::Duration;

use crate::cli::SendArgs;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::ipc;
use crate::proto::{Reply, Request, SendItem};

/// Time the session has to answer.
const ANSWER: Duration = Duration::from_secs(30);
/// Most bytes of text in one `send`.
const MAX_TEXT: usize = 1 << 20;

/// Type into a session.
pub fn run(args: SendArgs, _cfg: &Config) -> Result<(), Error> {
    send(args, io::stdin().lock())
}

/// Send what `args` ask for, reading `stdin` only with `--stdin`.
fn send(args: SendArgs, stdin: impl Read) -> Result<(), Error> {
    let (name, full) = (args.name.clone(), args.mode.full);
    let request = Request::Send {
        items: items(args, stdin)?,
        full,
    };
    match ipc::request(&name, &request, Some(ANSWER)).map_err(with_refusal_hint)? {
        Reply::Done => Ok(()),
        _ => Err(unexpected(&name)),
    }
}

/// The text, its Enter, then the keys.
fn items(args: SendArgs, stdin: impl Read) -> Result<Vec<SendItem>, Error> {
    let text = match args.text {
        _ if args.stdin => Some(read_text(stdin)?),
        text => text,
    };
    let mut items = Vec::new();
    if let Some(text) = text {
        check_size(text.len())?;
        items.push(SendItem::Text(text));
        if !args.no_enter {
            items.push(SendItem::Enter);
        }
    }
    items.extend(args.keys.into_iter().map(SendItem::Key));
    Ok(items)
}

/// Standard input as text, without its last newline.
fn read_text(stdin: impl Read) -> Result<String, Error> {
    let mut bytes = Vec::new();
    // Two more than the limit: a newline to remove, and one byte that proves the excess.
    stdin
        .take(MAX_TEXT as u64 + 3)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new(Code::Other, format!("cannot read standard input: {e}")))?;
    let mut text = String::from_utf8(bytes)
        .map_err(|_| Error::new(Code::Usage, "standard input is not UTF-8 text"))?;
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    if text.is_empty() {
        let e = Error::new(Code::Usage, "standard input is empty");
        return Err(e.with_hint("to press Enter alone, use '--key enter'"));
    }
    Ok(text)
}

/// Refuse a text above [`MAX_TEXT`].
fn check_size(len: usize) -> Result<(), Error> {
    if len <= MAX_TEXT {
        return Ok(());
    }
    Err(Error::new(Code::Usage, "text larger than 1 MiB"))
}

/// Give a refusal something to do, if the session named nothing.
fn with_refusal_hint(mut e: Error) -> Error {
    if e.code == Code::Refused && e.hint.is_none() {
        e.hint = Some("do not work around it; use 'nost handoff' so the human decides".into());
    }
    e
}

/// The error for a reply that does not fit the request.
pub(crate) fn unexpected(name: &str) -> Error {
    let msg = format!("session '{name}' sent an unexpected answer");
    Error::new(Code::Version, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Mode;
    use crate::cmd::list::fake;
    use crate::proto::Response;

    /// Arguments of `send` to `web`.
    fn args(text: Option<&str>, keys: &[&str], stdin: bool, no_enter: bool) -> SendArgs {
        SendArgs {
            name: "web".into(),
            text: text.map(Into::into),
            keys: keys.iter().map(|k| (*k).into()).collect(),
            stdin,
            no_enter,
            mode: Mode {
                limited: false,
                full: false,
            },
        }
    }

    /// Items typed for a text.
    fn typed(text: &str) -> SendItem {
        SendItem::Text(text.into())
    }

    /// Text gets Enter unless asked otherwise; keys come after.
    #[test]
    fn builds_the_items() {
        let of = |a, input: &str| items(a, input.as_bytes()).unwrap();
        let enter = SendItem::Enter;
        let key = SendItem::Key("up".into());
        let got = of(args(Some("ls"), &[], false, false), "");
        assert_eq!(got, [typed("ls"), enter.clone()]);
        assert_eq!(of(args(Some("ls"), &[], false, true), ""), [typed("ls")]);
        assert_eq!(
            of(args(None, &["up"], false, false), ""),
            std::slice::from_ref(&key)
        );
        let got = of(args(Some("a"), &["up"], false, false), "");
        assert_eq!(got, [typed("a"), enter.clone(), key]);
        let got = of(args(None, &[], true, false), "a\nb\n\n");
        assert_eq!(got, [typed("a\nb\n"), enter]);
        assert_eq!(of(args(None, &[], true, true), "a\r\n"), [typed("a")]);
    }

    /// Standard input is bounded, must be text and must hold something.
    #[test]
    fn refuses_bad_input() {
        let code = |input: &[u8]| items(args(None, &[], true, false), input).map_err(|e| e.code);
        let most = vec![b'a'; MAX_TEXT];
        assert!(code(&[most.as_slice(), b"\r\n"].concat()).is_ok());
        assert_eq!(code(&[most.as_slice(), b"a"].concat()), Err(Code::Usage));
        assert_eq!(code(&[b'a'; MAX_TEXT + 100]), Err(Code::Usage));
        assert_eq!(code(b"\xff"), Err(Code::Usage));
        assert_eq!(code(b"\n"), Err(Code::Usage));
    }

    /// The session receives the items and the mode.
    #[test]
    fn sends_the_request() {
        let Some(dir) = fake::sandbox() else { return };
        assert_eq!(
            send(args(Some("ls"), &[], false, false), io::empty())
                .unwrap_err()
                .code,
            Code::NotFound
        );
        let requests = fake::session(&dir, "web", None);
        send(args(Some("ls"), &[], false, false), io::empty()).unwrap();
        let expected = Request::Send {
            items: vec![typed("ls"), SendItem::Enter],
            full: false,
        };
        assert_eq!(requests.try_recv().unwrap(), expected);
        let mut full = args(None, &[], true, true);
        full.mode.full = true;
        send(full, "make".as_bytes()).unwrap();
        let expected = Request::Send {
            items: vec![typed("make")],
            full: true,
        };
        assert_eq!(requests.try_recv().unwrap(), expected);
    }

    /// A refusal keeps its rule and reason, exits 5 and always has a hint.
    #[test]
    fn reports_a_refusal() {
        let Some(dir) = fake::sandbox() else { return };
        let msg = "refused by rule 'rm -rf': destructive command";
        fake::serve(&dir, "web", move |_| {
            Response::from(Error::new(Code::Refused, msg))
        });
        let e = send(args(Some("rm -rf /"), &[], false, false), io::empty()).unwrap_err();
        assert_eq!((e.code, e.msg.as_str()), (Code::Refused, msg));
        assert!(e.hint.unwrap().contains("nost handoff"));
        let kept = with_refusal_hint(Error::new(Code::Refused, "x").with_hint("own"));
        assert_eq!(kept.hint.as_deref(), Some("own"));
    }

    /// Success is only reported for the reply that confirms it.
    #[test]
    fn refuses_another_reply() {
        let Some(dir) = fake::sandbox() else { return };
        fake::serve(&dir, "web", |_| {
            Response::Ok(Reply::Stopped { survivors: vec![] })
        });
        let e = send(args(Some("ls"), &[], false, false), io::empty()).unwrap_err();
        assert_eq!(e.code, Code::Version);
    }
}
