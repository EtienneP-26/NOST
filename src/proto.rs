//! Wire protocol between clients and session processes.
//!
//! A frame is `type: u8`, `len: u32` little-endian, then `len` bytes of payload.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{Code, Error};

/// Version of the protocol, carried by [`Attach`].
pub const VERSION: u32 = 1;
/// Largest payload of any frame.
pub const MAX_FRAME: usize = 16 << 20;
/// Largest payload of an [`INPUT`] frame.
pub const MAX_INPUT: usize = 64 << 10;
/// Bytes before the payload of a frame.
const HEADER: usize = 5;

/// JSON [`Request`], client to session.
pub const REQUEST: u8 = 0x01;
/// JSON [`Attach`], client to session.
pub const ATTACH: u8 = 0x02;
/// Raw input bytes, client to session.
pub const INPUT: u8 = 0x03;
/// New terminal size, client to session.
pub const RESIZE: u8 = 0x04;
/// Empty: the client leaves.
pub const DETACH: u8 = 0x05;
/// Empty: the client asks for the visible screen.
pub const GET_REPAINT: u8 = 0x06;
/// JSON [`Response`], session to client.
pub const RESPONSE: u8 = 0x81;
/// Raw output bytes, session to client.
pub const OUTPUT: u8 = 0x82;
/// Replay at attach or resync after lag, session to client.
pub const SNAPSHOT: u8 = 0x83;
/// Visible screen at this point of the stream, session to client.
pub const REPAINT: u8 = 0x84;
/// JSON [`Event`], session to client.
pub const EVENT: u8 = 0x85;

/// What the program of a session is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Waiting,
    Idle,
    Done,
    Failed,
}

impl State {
    /// The word shown to users, the same as in JSON.
    pub fn name(self) -> &'static str {
        match self {
            State::Working => "working",
            State::Waiting => "waiting",
            State::Idle => "idle",
            State::Done => "done",
            State::Failed => "failed",
        }
    }
}

/// First message of a streaming connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attach {
    pub proto: u32,
    pub rows: u16,
    pub cols: u16,
    pub read_only: bool,
    pub seen_line: Option<u64>,
}

/// A question or order answered by exactly one [`Response`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Frozen for ever.
    Info,
    /// Frozen for ever.
    Stop,
    Rename {
        new: String,
    },
    /// `nost open` run inside the session.
    SwitchLeader {
        target: String,
    },
    DetachLeader,
    DetachAll,
    Read {
        lines: Option<u32>,
        screen: bool,
        since_last: bool,
    },
    Send {
        items: Vec<SendItem>,
        full: bool,
    },
    Wait {
        cond: WaitCond,
        timeout_ms: Option<u64>,
    },
}

/// One thing to type into a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendItem {
    Text(String),
    Key(String),
    Enter,
}

/// What a `wait` waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitCond {
    State(Vec<State>),
    Match(String),
    /// Milliseconds without output.
    Idle(u64),
}

/// How a `wait` finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOutcome {
    Matched,
    Timeout,
    Ended,
}

/// The answer to a [`Request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // one short-lived value per connection
pub enum Response {
    Ok(Reply),
    Err {
        code: u8,
        msg: String,
        hint: Option<String>,
    },
}

impl From<Error> for Response {
    /// Carry a failure to the client.
    fn from(e: Error) -> Self {
        Self::Err {
            code: e.code as u8,
            msg: e.msg,
            hint: e.hint,
        }
    }
}

impl Response {
    /// Turn the answer back into the reply or the error it carries.
    pub fn into_result(self) -> Result<Reply, Error> {
        match self {
            Self::Ok(reply) => Ok(reply),
            Self::Err { code, msg, hint } => Err(Error {
                code: code_from(code),
                msg,
                hint,
            }),
        }
    }
}

/// The exit code numbered `n`; unknown numbers are [`Code::Other`].
fn code_from(n: u8) -> Code {
    match n {
        2 => Code::Usage,
        3 => Code::NotFound,
        4 => Code::Exists,
        5 => Code::Refused,
        6 => Code::Timeout,
        7 => Code::Ended,
        8 => Code::Version,
        9 => Code::NotPossible,
        _ => Code::Other,
    }
}

/// The content of a successful [`Response`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // one short-lived value per connection
pub enum Reply {
    Done,
    Info(SessionInfo),
    Text {
        lines: Vec<String>,
        truncated: bool,
        alternate_screen: bool,
        state: State,
        reason: Option<String>,
    },
    Waited {
        outcome: WaitOutcome,
        state: State,
        reason: Option<String>,
    },
    Stopped {
        survivors: Vec<(i32, String)>,
    },
}

/// Something the session tells an attached client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Detached {
        line: u64,
        last_row: u16,
    },
    Switch {
        target: String,
    },
    Ended {
        code: Option<i32>,
        signal: Option<i32>,
        last_row: u16,
    },
}

/// Description of a running or ended session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub proto: u32,
    pub version: String,
    pub id: String,
    pub name: String,
    pub group: Option<String>,
    pub pid: i32,
    pub child_pid: i32,
    pub tty: String,
    pub state: State,
    pub reason: Option<String>,
    /// Unix seconds.
    pub state_since: u64,
    pub created: u64,
    pub last_activity: u64,
    /// Current directory of the shell, else the creation directory.
    pub dir: String,
    pub command: String,
    pub foreground: Option<String>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub clients: u32,
    pub rows: u16,
    pub cols: u16,
}

/// Cuts a byte stream back into frames.
#[derive(Debug, Default)]
pub struct FrameReader {
    buf: Vec<u8>,
    /// Bytes of `buf` already returned.
    used: usize,
}

impl FrameReader {
    /// Add bytes received from the peer. Call [`Self::next`] until `None` after each push.
    pub fn push(&mut self, b: &[u8]) {
        self.buf.drain(..self.used);
        self.used = 0;
        self.buf.extend_from_slice(b);
    }

    /// The next complete frame, if any. After an error the connection must be closed.
    #[allow(clippy::should_implement_trait)] // fallible, not an iterator
    pub fn next(&mut self) -> Result<Option<(u8, Vec<u8>)>, Error> {
        let rest = &self.buf[self.used..];
        let Some((&[ty, a, b, c, d], body)) = rest.split_first_chunk::<HEADER>() else {
            return Ok(None);
        };
        let len = u32::from_le_bytes([a, b, c, d]) as usize;
        check_header(ty, len)?;
        let Some(payload) = body.get(..len) else {
            return Ok(None);
        };
        let frame = (ty, payload.to_vec());
        self.used += HEADER + len;
        Ok(Some(frame))
    }
}

/// Refuse an unknown type or a length that the type does not allow, before reading it.
fn check_header(ty: u8, len: usize) -> Result<(), Error> {
    let fits = match ty {
        INPUT => len <= MAX_INPUT,
        RESIZE => len == 4,
        DETACH | GET_REPAINT => len == 0,
        REQUEST | ATTACH | RESPONSE | OUTPUT | SNAPSHOT | REPAINT | EVENT => len <= MAX_FRAME,
        _ => false,
    };
    if fits {
        return Ok(());
    }
    let msg = format!("malformed frame (type {ty:#04x}, {len} bytes)");
    Err(Error::new(Code::Other, msg))
}

/// Build a frame. The payload must respect the limit of its type.
pub fn encode(ty: u8, payload: &[u8]) -> Vec<u8> {
    debug_assert!(check_header(ty, payload.len()).is_ok());
    let mut frame = Vec::with_capacity(HEADER + payload.len());
    frame.push(ty);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// Build a frame with a JSON payload, refusing one above [`MAX_FRAME`].
pub fn encode_json<T: Serialize>(ty: u8, value: &T) -> Result<Vec<u8>, Error> {
    let payload = serde_json::to_vec(value)
        .map_err(|e| Error::new(Code::Other, format!("cannot encode a message: {e}")))?;
    if payload.len() > MAX_FRAME {
        return Err(Error::new(Code::Usage, "message larger than 16 MiB"));
    }
    Ok(encode(ty, &payload))
}

/// Read a JSON payload.
pub fn decode_json<T: DeserializeOwned>(payload: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(payload)
        .map_err(|e| Error::new(Code::Other, format!("malformed message: {e}")))
}

/// The payload of a [`RESIZE`] frame.
pub fn resize_payload(rows: u16, cols: u16) -> [u8; 4] {
    let ([a, b], [c, d]) = (rows.to_le_bytes(), cols.to_le_bytes());
    [a, b, c, d]
}

/// Read the payload of a [`RESIZE`] frame as `(rows, cols)`.
pub fn parse_resize(payload: &[u8]) -> Result<(u16, u16), Error> {
    match *payload {
        [a, b, c, d] => Ok((u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]))),
        _ => Err(Error::new(Code::Other, "malformed resize")),
    }
}

/// Read a [`Request`]; a well-formed one we do not know is [`Code::Version`].
pub fn decode_request(payload: &[u8]) -> Result<Request, Error> {
    let value: serde_json::Value = decode_json(payload)?;
    let has_op = value.get("op").is_some_and(|op| op.is_string());
    serde_json::from_value(value).map_err(|e| {
        let code = if has_op { Code::Version } else { Code::Other };
        Error::new(code, format!("unknown request: {e}"))
    })
}

/// Read an [`Attach`]; another protocol version is [`Code::Version`].
pub fn decode_attach(payload: &[u8]) -> Result<Attach, Error> {
    /// The only field that every version is sure to have.
    #[derive(Deserialize)]
    struct Versioned {
        proto: u32,
    }
    let Versioned { proto } = decode_json(payload)?;
    if proto != VERSION {
        let msg = format!("protocol version {proto} is not {VERSION}");
        return Err(Error::new(Code::Version, msg));
    }
    decode_json(payload)
}

/// What a session answers to a client of another version.
pub fn version_error(pid: i32, name: &str) -> Error {
    Error::new(Code::Version, "session runs another version of nost")
        .with_hint(format!("/proc/{pid}/exe open {name}"))
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::*;

    /// A session description with every optional field set.
    fn info() -> SessionInfo {
        SessionInfo {
            proto: VERSION,
            version: "0.1.0".into(),
            id: "0123456789abcdef".into(),
            name: "web".into(),
            group: Some("g".into()),
            pid: 10,
            child_pid: 11,
            tty: "/dev/pts/3".into(),
            state: State::Waiting,
            reason: Some("handoff".into()),
            state_since: 1,
            created: 2,
            last_activity: 3,
            dir: "/h".into(),
            command: "bash".into(),
            foreground: Some("sudo".into()),
            exit_code: Some(1),
            exit_signal: Some(9),
            clients: 2,
            rows: 24,
            cols: 80,
        }
    }

    /// Encode each value, decode it again and compare.
    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(ty: u8, all: &[T]) {
        for value in all {
            let mut reader = FrameReader::default();
            reader.push(&encode_json(ty, value).unwrap());
            let (got, payload) = reader.next().unwrap().unwrap();
            assert_eq!(got, ty);
            assert_eq!(&decode_json::<T>(&payload).unwrap(), value);
        }
    }

    /// Every request survives the wire.
    #[test]
    fn requests_round_trip() {
        let items = vec![
            SendItem::Text("é\n".into()),
            SendItem::Key("C-c".into()),
            SendItem::Enter,
        ];
        let waits = [
            WaitCond::State(vec![State::Idle, State::Done]),
            WaitCond::Match("ok".into()),
            WaitCond::Idle(5),
        ];
        let mut all = vec![
            Request::Info,
            Request::Stop,
            Request::Rename { new: "b".into() },
            Request::SwitchLeader { target: "c".into() },
            Request::DetachLeader,
            Request::DetachAll,
            Request::Read {
                lines: Some(3),
                screen: true,
                since_last: false,
            },
            Request::Send { items, full: true },
        ];
        all.extend(waits.map(|cond| Request::Wait {
            cond,
            timeout_ms: None,
        }));
        round_trip(REQUEST, &all);
    }

    /// Every response, event and attach survives the wire.
    #[test]
    fn replies_events_and_attach_round_trip() {
        let replies = [
            Reply::Done,
            Reply::Info(info()),
            Reply::Text {
                lines: vec!["a".into()],
                truncated: true,
                alternate_screen: true,
                state: State::Working,
                reason: None,
            },
            Reply::Waited {
                outcome: WaitOutcome::Ended,
                state: State::Failed,
                reason: Some("exit 1".into()),
            },
            Reply::Stopped {
                survivors: vec![(1, "init".into())],
            },
        ];
        let mut all: Vec<Response> = replies.into_iter().map(Response::Ok).collect();
        all.push(Error::new(Code::Refused, "no").with_hint("h").into());
        round_trip(RESPONSE, &all);
        round_trip(
            EVENT,
            &[
                Event::Detached {
                    line: 9,
                    last_row: 2,
                },
                Event::Switch { target: "x".into() },
                Event::Ended {
                    code: None,
                    signal: Some(15),
                    last_row: 0,
                },
            ],
        );
        round_trip(
            ATTACH,
            &[Attach {
                proto: VERSION,
                rows: 1,
                cols: 2,
                read_only: true,
                seen_line: Some(4),
            }],
        );
    }

    /// Frames come out whole wherever the stream is cut.
    #[test]
    fn frames_split_at_every_byte() {
        let frames = [
            (INPUT, b"abc".to_vec()),
            (DETACH, Vec::new()),
            (RESIZE, resize_payload(300, 80).to_vec()),
        ];
        let stream: Vec<u8> = frames.iter().flat_map(|(t, p)| encode(*t, p)).collect();
        for cut in 0..=stream.len() {
            let mut reader = FrameReader::default();
            let mut got = Vec::new();
            for part in [&stream[..cut], &stream[cut..]] {
                reader.push(part);
                while let Some(frame) = reader.next().unwrap() {
                    got.push(frame);
                }
            }
            assert_eq!(got, frames, "cut at {cut}");
        }
        let mut reader = FrameReader::default();
        let mut got = Vec::new();
        for byte in &stream {
            reader.push(&[*byte]);
            got.extend(reader.next().unwrap());
        }
        assert_eq!(got, frames);
        assert_eq!(parse_resize(&got[2].1).unwrap(), (300, 80));
    }

    /// A bad header is refused at once, without reserving its length.
    #[test]
    fn bad_frames_are_refused_without_allocation() {
        let max = MAX_FRAME as u32;
        for (ty, len) in [
            (OUTPUT, max + 1),
            (REQUEST, u32::MAX),
            (INPUT, MAX_INPUT as u32 + 1),
            (RESIZE, 3),
            (DETACH, 1),
            (0x7f, 0),
        ] {
            let mut reader = FrameReader::default();
            reader.push(&[&[ty][..], &len.to_le_bytes()].concat());
            assert!(reader.next().is_err(), "{ty} {len}");
            assert!(reader.buf.capacity() < 64);
        }
        let mut reader = FrameReader::default();
        reader.push(&[&[OUTPUT][..], &max.to_le_bytes()].concat());
        assert_eq!(reader.next().unwrap(), None);
        assert!(reader.buf.capacity() < 64);
    }

    /// Info and Stop are frozen; other versions and unknown requests give code 8.
    #[test]
    fn versions_are_handled() {
        assert_eq!(
            serde_json::to_string(&Request::Info).unwrap(),
            r#"{"op":"info"}"#
        );
        let stop = decode_request(br#"{"op":"stop","later":1}"#).unwrap();
        assert_eq!(stop, Request::Stop);
        let code = |p: &[u8]| decode_request(p).unwrap_err().code;
        assert_eq!(code(br#"{"op":"teleport"}"#), Code::Version);
        assert_eq!(code(br#"[1]"#), Code::Other);
        assert_eq!(code(b"{"), Code::Other);
        let other = decode_attach(br#"{"proto":2}"#).unwrap_err();
        assert_eq!(other.code, Code::Version);
        let hint = version_error(7, "web").hint.unwrap();
        assert_eq!(hint, "/proc/7/exe open web");
    }

    /// An error keeps its code and hint across the wire.
    #[test]
    fn errors_keep_code_and_hint() {
        for n in 1..=9 {
            assert_eq!(code_from(n) as u8, n);
        }
        let sent = Response::from(Error::new(Code::Exists, "taken").with_hint("h"));
        let err = sent.into_result().unwrap_err();
        assert_eq!((err.code, err.hint.as_deref()), (Code::Exists, Some("h")));
    }
}
