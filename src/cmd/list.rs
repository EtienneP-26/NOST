//! List the sessions.

use std::io::{ErrorKind, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::cli::ListArgs;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::proto::{SessionInfo, State};
use crate::{ipc, paths, seq};

/// Version of the `--json` schema.
const SCHEMA: u32 = 1;
/// Column titles of the table.
const TITLES: [&str; 7] = [
    "NAME",
    "STATE",
    "REASON",
    "GROUP",
    "LAST ACTIVITY",
    "DIR",
    "COMMAND",
];
/// Spaces between two columns.
const GAP: usize = 2;

/// The `--json` document.
#[derive(Serialize)]
struct Document<'a> {
    schema: u32,
    sessions: Vec<Entry<'a>>,
}

/// One session of the `--json` document; absent values are `null`.
#[derive(Serialize)]
struct Entry<'a> {
    name: &'a str,
    state: State,
    reason: Option<&'a str>,
    state_since: u64,
    group: Option<&'a str>,
    last_activity: u64,
    created: u64,
    dir: &'a str,
    command: &'a str,
    foreground: Option<&'a str>,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    clients: u32,
    pid: i32,
}

impl<'a> From<&'a SessionInfo> for Entry<'a> {
    /// Keep the fields of the schema.
    fn from(s: &'a SessionInfo) -> Self {
        Self {
            name: &s.name,
            state: s.state,
            reason: s.reason.as_deref(),
            state_since: s.state_since,
            group: s.group.as_deref(),
            last_activity: s.last_activity,
            created: s.created,
            dir: &s.dir,
            command: &s.command,
            foreground: s.foreground.as_deref(),
            exit_code: s.exit_code,
            exit_signal: s.exit_signal,
            clients: s.clients,
            pid: s.pid,
        }
    }
}

/// List the sessions.
pub fn run(args: ListArgs, _cfg: &Config) -> Result<(), Error> {
    let width = rustix::termios::tcgetwinsize(std::io::stdout())
        .ok()
        .map(|size| usize::from(size.ws_col))
        .filter(|&cols| cols > 0);
    print(&output(&args, width)?)
}

/// The whole text to print, for a terminal of `width` columns if there is one.
fn output(args: &ListArgs, width: Option<usize>) -> Result<String, Error> {
    let group = args.group.as_deref();
    if let Some(group) = group {
        paths::valid_name(group)?;
    }
    let mut sessions = ipc::list();
    sessions.retain(|s| group.is_none() || s.group.as_deref() == group);
    if args.json {
        return json(&sessions);
    }
    Ok(match (sessions.is_empty(), group) {
        (false, _) => render(&sessions, now(), home().as_deref(), width),
        (true, Some(group)) => format!("no session in group '{group}'\n"),
        (true, None) => "no sessions; create one with 'nost new <name>'\n".into(),
    })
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

/// The versioned JSON document, on one line.
fn json(sessions: &[SessionInfo]) -> Result<String, Error> {
    let document = Document {
        schema: SCHEMA,
        sessions: sessions.iter().map(Entry::from).collect(),
    };
    serde_json::to_string(&document)
        .map(|text| text + "\n")
        .map_err(|e| Error::new(Code::Other, format!("cannot encode the list: {e}")))
}

/// Current time in unix seconds.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The home directory, to shorten paths.
fn home() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| h.len() > 1)
}

/// The table if it fits in `width`, else one block per session.
fn render(sessions: &[SessionInfo], now: u64, home: Option<&str>, width: Option<usize>) -> String {
    let rows: Vec<_> = sessions.iter().map(|s| cells(s, now, home)).collect();
    let widths = column_widths(&rows);
    let total = widths.iter().sum::<usize>() + GAP * (widths.len() - 1);
    match width {
        Some(width) if total > width => blocks(&rows, width),
        _ => table(&rows, &widths),
    }
}

/// The printable cells of one session, in the order of [`TITLES`].
fn cells(s: &SessionInfo, now: u64, home: Option<&str>) -> [String; 7] {
    let or_dash = |v: &Option<String>| v.as_deref().map_or("-".into(), seq::printable);
    [
        seq::printable(&s.name),
        state_name(s.state).into(),
        or_dash(&s.reason),
        or_dash(&s.group),
        age(now.saturating_sub(s.last_activity)),
        seq::printable(&shorten(&s.dir, home)),
        seq::printable(&s.command),
    ]
}

/// The word for a state.
fn state_name(state: State) -> &'static str {
    match state {
        State::Working => "working",
        State::Waiting => "waiting",
        State::Idle => "idle",
        State::Done => "done",
        State::Failed => "failed",
    }
}

/// A duration in seconds as `5s ago`, `3m ago`, `2h ago` or `4d ago`.
fn age(secs: u64) -> String {
    let (value, unit) = match secs {
        0..60 => (secs, 's'),
        60..3600 => (secs / 60, 'm'),
        3600..86400 => (secs / 3600, 'h'),
        _ => (secs / 86400, 'd'),
    };
    format!("{value}{unit} ago")
}

/// Write the home directory as `~`.
fn shorten(dir: &str, home: Option<&str>) -> String {
    match home.and_then(|h| dir.strip_prefix(h)) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => dir.into(),
    }
}

/// The widest cell of each column, titles included.
fn column_widths(rows: &[[String; 7]]) -> [usize; 7] {
    let mut widths = TITLES.map(columns);
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(columns(cell));
        }
    }
    widths
}

/// Aligned columns under their titles.
fn table(rows: &[[String; 7]], widths: &[usize; 7]) -> String {
    let titles = TITLES.map(String::from);
    let mut out = String::new();
    for row in std::iter::once(&titles).chain(rows) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(widths) {
            line.push_str(cell);
            line.push_str(&" ".repeat(width - columns(cell) + GAP));
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Short lines for a narrow screen, such as a phone.
fn blocks(rows: &[[String; 7]], width: usize) -> String {
    let mut out = String::new();
    for [name, state, reason, group, last, dir, command] in rows {
        let mut head = format!("{name}  {state}");
        if reason != "-" {
            head += &format!(" ({reason})");
        }
        let mut meta = format!("  {last}");
        if group != "-" {
            meta += &format!("  group {group}");
        }
        for line in [head, meta, format!("  {dir}"), format!("  {command}")] {
            out.push_str(&clip(&line, width));
            out.push('\n');
        }
    }
    out
}

/// Cut `line` to `width` columns, marking the cut with `~`.
fn clip(line: &str, width: usize) -> String {
    if columns(line) <= width {
        return line.into();
    }
    let mut used = 1;
    let mut out: String = line
        .chars()
        .take_while(|&c| {
            used += char_columns(c);
            used <= width
        })
        .collect();
    out.push('~');
    out
}

/// Columns that `s` takes on a terminal.
fn columns(s: &str) -> usize {
    s.chars().map(char_columns).sum()
}

/// Columns of one character: an approximation of East Asian width, without a dependency.
fn char_columns(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

/// A fake session server for the tests of the commands.
#[cfg(test)]
pub(crate) mod fake {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::mpsc::{self, Receiver};

    use crate::proto::{self, FrameReader, Reply, Request, Response, SessionInfo};

    /// Run the calling test again in a child with a private runtime directory.
    ///
    /// Returns that directory in the child, and `None` in the parent once the child passed.
    pub fn sandbox() -> Option<PathBuf> {
        let test = std::thread::current().name().unwrap().to_owned();
        if std::env::var("NOST_FAKE_TEST").is_ok_and(|t| t == test) {
            return std::env::var_os("NOST_RUNTIME_DIR").map(PathBuf::from);
        }
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([test.as_str(), "--exact", "--nocapture"])
            .env("NOST_FAKE_TEST", &test)
            .env("NOST_RUNTIME_DIR", dir.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "{text}{errors}"
        );
        None
    }

    /// Answer every request on the socket of `name`; the requests are sent back.
    pub fn serve(
        dir: &std::path::Path,
        name: &str,
        answer: impl Fn(&Request) -> Response + Send + 'static,
    ) -> Receiver<Request> {
        let listener = UnixListener::bind(dir.join(format!("{name}.sock"))).unwrap();
        let (seen, requests) = mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map(Result::unwrap) {
                let mut reader = FrameReader::default();
                let mut chunk = [0; 1024];
                let payload = loop {
                    if let Some((_, payload)) = reader.next().unwrap() {
                        break Some(payload);
                    }
                    match stream.read(&mut chunk).unwrap() {
                        0 => break None,
                        n => reader.push(&chunk[..n]),
                    }
                };
                let Some(payload) = payload else { continue };
                let request = proto::decode_request(&payload).unwrap();
                let frame = proto::encode_json(proto::RESPONSE, &answer(&request)).unwrap();
                let _ = seen.send(request);
                stream.write_all(&frame).unwrap();
            }
        });
        requests
    }

    /// A description of a session called `name`.
    pub fn info(name: &str, group: Option<&str>) -> SessionInfo {
        SessionInfo {
            proto: proto::VERSION,
            version: "0.1.0".into(),
            id: "0123456789abcdef".into(),
            name: name.into(),
            group: group.map(Into::into),
            pid: 10,
            child_pid: 11,
            tty: "/dev/pts/3".into(),
            state: proto::State::Idle,
            reason: None,
            state_since: 1,
            created: 2,
            last_activity: 3,
            dir: "/srv".into(),
            command: "bash".into(),
            foreground: None,
            exit_code: None,
            exit_signal: None,
            clients: 0,
            rows: 24,
            cols: 80,
        }
    }

    /// Serve a session that describes itself and accepts every order.
    pub fn session(dir: &std::path::Path, name: &str, group: Option<&str>) -> Receiver<Request> {
        let info = info(name, group);
        serve(dir, name, move |request| {
            Response::Ok(match request {
                Request::Info => Reply::Info(info.clone()),
                Request::Stop => Reply::Stopped { survivors: vec![] },
                _ => Reply::Done,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Arguments of `list`.
    fn args(group: Option<&str>, json: bool) -> ListArgs {
        ListArgs {
            group: group.map(Into::into),
            json,
        }
    }

    /// A session with wide and hostile text.
    fn odd() -> SessionInfo {
        SessionInfo {
            reason: Some("a\x1b[2Jb".into()),
            dir: "/home/u/日本語".into(),
            command: "echo \u{202e}x\ny".into(),
            last_activity: 100,
            ..fake::info("web", Some("ci"))
        }
    }

    /// Wide characters count for two columns, so the next column stays aligned.
    #[test]
    fn table_aligns_wide_characters() {
        let plain = SessionInfo {
            dir: "/x".into(),
            ..fake::info("a", None)
        };
        let out = render(&[odd(), plain], 160, Some("/home/u"), None);
        let lines: Vec<_> = out.lines().collect();
        assert!(lines[0].starts_with("NAME  STATE"));
        assert!(lines[1].contains("1m ago") && lines[1].contains("~/日本語"));
        let at = |line: &str, word: &str| columns(&line[..line.find(word).unwrap()]);
        assert_eq!(at(lines[1], "echo"), at(lines[0], "COMMAND"));
        assert_eq!(at(lines[2], "bash"), at(lines[0], "COMMAND"));
    }

    /// No control or direction character reaches the terminal.
    #[test]
    fn control_characters_are_neutralised() {
        for width in [None, Some(40)] {
            let out = render(&[odd()], 160, None, width);
            assert!(out.contains("a^[[2Jb"));
            assert!(!out.contains(['\x1b', '\u{202e}']));
            assert!(out.contains("x^Jy"));
        }
    }

    /// A phone gets short lines.
    #[test]
    fn narrow_terminal_gets_blocks() {
        let long = SessionInfo {
            command: "漢".repeat(60),
            ..odd()
        };
        let out = render(&[long], 160, None, Some(30));
        assert!(!out.contains("NAME"));
        assert!(out.starts_with("web  idle"));
        assert!(out.lines().all(|l| columns(l) <= 30), "{out}");
        assert!(out.lines().last().unwrap().ends_with('~'));
    }

    /// Ages use the largest whole unit.
    #[test]
    fn ages() {
        let got = [5, 60, 7200, 200_000].map(age);
        assert_eq!(got, ["5s ago", "1m ago", "2h ago", "2d ago"]);
    }

    /// Every field of the schema is present, absent values as `null`.
    #[test]
    fn json_has_the_contract_shape() {
        let text = json(&[fake::info("web", None)]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let expected = serde_json::json!({"schema": 1, "sessions": [{
            "name": "web", "state": "idle", "reason": null, "state_since": 1,
            "group": null, "last_activity": 3, "created": 2, "dir": "/srv",
            "command": "bash", "foreground": null, "exit_code": null,
            "exit_signal": null, "clients": 0, "pid": 10
        }]});
        assert_eq!(value, expected);
    }

    /// The command asks the sessions and filters by group.
    #[test]
    fn lists_sessions_of_a_fake_server() {
        let Some(dir) = fake::sandbox() else { return };
        let empty = output(&args(None, false), None).unwrap();
        assert!(empty.starts_with("no sessions"));
        let none = output(&args(None, true), None).unwrap();
        assert_eq!(none, "{\"schema\":1,\"sessions\":[]}\n");
        fake::session(&dir, "web", Some("ci"));
        fake::session(&dir, "db", None);
        let all = output(&args(None, false), None).unwrap();
        assert!(all.contains("web") && all.contains("db"));
        let ci = output(&args(Some("ci"), false), None).unwrap();
        assert!(ci.contains("web") && !ci.contains("db"));
        let other = output(&args(Some("x"), false), None).unwrap();
        assert_eq!(other, "no session in group 'x'\n");
    }
}
