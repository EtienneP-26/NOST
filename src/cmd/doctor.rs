//! Check the environment and explain how to fix problems.

use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::termios::SpecialCodeIndex;

use crate::cli::NoArgs;
use crate::client::term::RawMode;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::paths;
use crate::seq::printable;

/// How long a terminal may take to identify itself.
const REPLY_WAIT: Duration = Duration::from_secs(1);
/// How long the user has to paste the test word.
const PASTE_WAIT: Duration = Duration::from_secs(30);
/// How long logind may take to answer.
const LOGIND_WAIT: Duration = Duration::from_secs(2);
/// Most bytes kept from one terminal answer.
const ANSWER_LIMIT: usize = 4096;

/// Verdict of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Pass,
    Fail,
    Unknown,
}

/// One line of the report.
#[derive(Debug)]
struct Check {
    mark: Mark,
    name: &'static str,
    text: String,
}

/// What `lstat` tells about an existing runtime directory.
struct Dir {
    path: PathBuf,
    is_dir: bool,
    owned: bool,
    mode: u32,
}

/// Facts about systemd and how sessions are started.
#[derive(Clone, Copy)]
struct Logout {
    linger: Option<bool>,
    kill: Option<bool>,
    scope: bool,
}

/// What happened during the clipboard paste test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paste {
    Matched,
    Different,
    Nothing,
}

/// The result of the active clipboard test.
#[derive(Clone, Copy)]
struct Probe {
    claims_osc52: bool,
    paste: Paste,
}

/// Check the environment and explain how to fix problems.
pub fn run(_args: NoArgs, cfg: &Config) -> Result<(), Error> {
    let mut checks = environment_checks(cfg);
    checks.iter().for_each(|c| println!("{}", line(c)));
    let clipboard = clipboard_check(cfg.clipboard.osc52, || probe_terminal().ok().flatten());
    println!("{}", line(&clipboard));
    checks.push(clipboard);
    verdict(&checks)
}

/// Collect the facts and run every check that needs no answer from the user.
fn environment_checks(cfg: &Config) -> Vec<Check> {
    let ssh = env("SSH_CONNECTION").is_some() || env("SSH_TTY").is_some();
    let (tmux, screen) = (env("TMUX").is_some(), env("STY").is_some());
    let logout = Logout {
        linger: paths::linger_enabled(),
        kill: kill_user_processes(),
        scope: cfg.session.systemd_scope,
    };
    vec![
        locale_check([env("LC_ALL"), env("LC_CTYPE"), env("LANG")]),
        term_check(env("TERM").as_deref()),
        runtime_check(&runtime_dirs()),
        prefix_check(cfg.keys.prefix, tmux, screen, quit_key()),
        ssh_check(ssh),
        logout_check(logout),
    ]
}

/// An environment variable that is set and not empty.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Format one report line.
fn line(check: &Check) -> String {
    let mark = match check.mark {
        Mark::Pass => "✓",
        Mark::Fail => "✗",
        Mark::Unknown => "?",
    };
    format!("{mark} {}: {}", check.name, check.text)
}

/// Fail the command if any check failed.
fn verdict(checks: &[Check]) -> Result<(), Error> {
    let failed = checks.iter().filter(|c| c.mark == Mark::Fail).count();
    if failed == 0 {
        return Ok(());
    }
    let msg = format!("doctor found {failed} problem(s)");
    Err(Error::new(Code::Other, msg))
}

/// Build a check.
fn check(mark: Mark, name: &'static str, text: impl Into<String>) -> Check {
    Check {
        mark,
        name,
        text: text.into(),
    }
}

/// The locale in force (`LC_ALL`, `LC_CTYPE`, `LANG`) must use UTF-8.
fn locale_check(vars: [Option<String>; 3]) -> Check {
    let fix = "fix: export LANG=C.UTF-8 (and unset LC_ALL and LC_CTYPE if set)";
    let Some(value) = vars.into_iter().flatten().next() else {
        return check(Mark::Fail, "locale", format!("no locale is set; {fix}"));
    };
    let lower = value.to_ascii_lowercase();
    if lower.contains("utf-8") || lower.contains("utf8") {
        return check(Mark::Pass, "locale", printable(&value));
    }
    let text = format!("'{}' is not UTF-8; {fix}", printable(&value));
    check(Mark::Fail, "locale", text)
}

/// `TERM` must name a capable terminal.
fn term_check(term: Option<&str>) -> Check {
    let fix = "fix: export TERM=xterm-256color, or use 'ssh -t'";
    match term {
        None => check(Mark::Fail, "TERM", format!("not set; {fix}")),
        Some("dumb") => check(Mark::Fail, "TERM", format!("'dumb'; {fix}")),
        Some(term) => check(Mark::Pass, "TERM", printable(term)),
    }
}

/// Look at the runtime directories that exist, without changing them.
fn runtime_dirs() -> Vec<Dir> {
    let uid = rustix::process::geteuid().as_raw();
    let inspect = |path: PathBuf| {
        let meta = fs::symlink_metadata(&path).ok()?;
        Some(Dir {
            is_dir: meta.is_dir(),
            owned: meta.uid() == uid,
            mode: meta.mode() & 0o777,
            path,
        })
    };
    paths::candidates()
        .into_iter()
        .filter_map(inspect)
        .collect()
}

/// Every existing runtime directory must be ours and private.
fn runtime_check(dirs: &[Dir]) -> Check {
    let name = "runtime directory";
    for dir in dirs {
        let path = printable(&dir.path.to_string_lossy());
        let text = if !dir.is_dir || !dir.owned {
            format!("'{path}' is not a directory of yours; fix: remove it or set NOST_RUNTIME_DIR")
        } else if dir.mode & 0o077 != 0 {
            format!("'{path}' has mode {:o}; fix: chmod 700 '{path}'", dir.mode)
        } else {
            continue;
        };
        return check(Mark::Fail, name, text);
    }
    let text = if dirs.is_empty() {
        "none yet, it is created private on first use"
    } else {
        "private"
    };
    check(Mark::Pass, name, text)
}

/// The quit character of the terminal on stdin, if there is one.
fn quit_key() -> Option<u8> {
    let modes = rustix::termios::tcgetattr(io::stdin()).ok()?;
    Some(modes.special_codes[SpecialCodeIndex::VQUIT])
}

/// The prefix key as the configuration writes it.
fn key_name(byte: u8) -> String {
    format!("ctrl-{}", char::from(byte | 0x40).to_ascii_lowercase())
}

/// The prefix must not collide with tmux, screen or the terminal's quit key.
fn prefix_check(prefix: u8, tmux: bool, screen: bool, quit: Option<u8>) -> Check {
    let key = key_name(prefix);
    let fix = "fix: set prefix = \"ctrl-g\" under [keys] in config.toml";
    let (mark, text) = if tmux && prefix == 0x02 || screen && prefix == 0x01 {
        let other = if tmux { "tmux" } else { "screen" };
        let text = format!("{key} is also the default prefix of {other}; {fix}");
        (Mark::Fail, text)
    } else if quit == Some(prefix) {
        let text = format!(
            "{key} is also the terminal's quit key, which nost takes while attached; \
             if that or typing it is awkward (AZERTY, phone), {fix}"
        );
        (Mark::Unknown, text)
    } else if tmux || screen {
        let text = format!("{key}; inside tmux or screen, check their own prefix differs");
        (Mark::Unknown, text)
    } else {
        (Mark::Pass, format!("{key}, no known conflict"))
    };
    check(mark, "prefix key", text)
}

/// Say whether this shell came through SSH.
fn ssh_check(ssh: bool) -> Check {
    if ssh {
        return check(Mark::Pass, "SSH", "connected over SSH");
    }
    let text = "not detected (local shell, or the SSH variables were dropped)";
    check(Mark::Unknown, "SSH", text)
}

/// Whether sessions survive the last logout.
fn logout_check(facts: Logout) -> Check {
    let name = "logout survival";
    let Some(lingering) = facts.linger else {
        return check(Mark::Pass, name, "no systemd, nothing to set up");
    };
    let state = if lingering { "on" } else { "off" };
    match facts.kill {
        Some(false) => {
            let text = format!("KillUserProcesses=no, linger {state}; sessions survive logout");
            check(Mark::Pass, name, text)
        }
        Some(true) => killing_check(lingering && facts.scope),
        None => {
            let text = format!(
                "linger {state}, KillUserProcesses unreadable; \
                 if sessions vanish at logout, run 'loginctl enable-linger'"
            );
            check(Mark::Unknown, name, text)
        }
    }
}

/// The verdict when logind kills processes at logout.
fn killing_check(protected: bool) -> Check {
    let name = "logout survival";
    if protected {
        return check(Mark::Pass, name, "linger on and systemd_scope set");
    }
    let text = "KillUserProcesses=yes ends sessions at logout; fix: run 'loginctl enable-linger' \
                and set systemd_scope = true under [session] in config.toml";
    check(Mark::Fail, name, text)
}

/// Ask logind for `KillUserProcesses`, giving up after [`LOGIND_WAIT`].
fn kill_user_processes() -> Option<bool> {
    let mut child = Command::new("busctl")
        .args(["get-property", "org.freedesktop.login1"])
        .args(["/org/freedesktop/login1", "org.freedesktop.login1.Manager"])
        .arg("KillUserProcesses")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + LOGIND_WAIT;
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut answer = String::new();
    child.stdout.take()?.read_to_string(&mut answer).ok()?;
    parse_bool_property(&answer)
}

/// Read `busctl`'s form of a boolean property.
fn parse_bool_property(answer: &str) -> Option<bool> {
    match answer.trim() {
        "b true" => Some(true),
        "b false" => Some(false),
        _ => None,
    }
}

/// Judge the clipboard path; `probe` gives `None` when there is no terminal.
fn clipboard_check(enabled: bool, probe: impl FnOnce() -> Option<Probe>) -> Check {
    let name = "clipboard";
    if !enabled {
        let text = "OSC 52 is turned off; fix: set osc52 = true under [clipboard] in config.toml";
        return check(Mark::Fail, name, text);
    }
    match probe() {
        Some(probe) => probe_check(probe),
        None => {
            let text = "not tested, no interactive terminal; run 'nost doctor' in one";
            check(Mark::Unknown, name, text)
        }
    }
}

/// Turn the outcome of the active test into a verdict.
fn probe_check(probe: Probe) -> Check {
    let name = "clipboard";
    let claim = if probe.claims_osc52 {
        "the terminal announces OSC 52"
    } else {
        "the terminal does not announce OSC 52"
    };
    let fix = "enable OSC 52 clipboard writes in your terminal \
               (in tmux: 'set -g set-clipboard on')";
    match probe.paste {
        Paste::Matched => check(Mark::Pass, name, "the pasted word matches, OSC 52 works"),
        Paste::Different => {
            let text = format!("the paste did not match, {claim}; fix: {fix}");
            check(Mark::Fail, name, text)
        }
        Paste::Nothing => {
            let text = format!("not confirmed, nothing pasted, {claim}; if pasting fails, {fix}");
            check(Mark::Unknown, name, text)
        }
    }
}

/// Whether stdin and stdout are a terminal that we are in the foreground of.
fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && rustix::termios::tcgetpgrp(io::stdin()).ok() == Some(rustix::process::getpgrp())
}

/// Run the active test in raw mode; the terminal is restored on return.
fn probe_terminal() -> Result<Option<Probe>, Error> {
    if !interactive() {
        return Ok(None);
    }
    let raw = RawMode::enter(|_| Vec::new())?;
    let probe = exchange(
        io::stdin().as_fd(),
        raw.signal_fd(),
        &mut io::stdout(),
        &word(),
    );
    drop(raw);
    probe
        .map(Some)
        .map_err(|e| Error::new(Code::Other, format!("cannot test the terminal: {e}")))
}

/// A word that the clipboard is unlikely to hold already.
fn word() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("nost-test-{:08x}", nanos ^ std::process::id())
}

/// Identify the terminal, announce and copy `word`, then wait for the paste.
fn exchange(
    input: BorrowedFd<'_>,
    stop: BorrowedFd<'_>,
    output: &mut impl Write,
    word: &str,
) -> io::Result<Probe> {
    send(output, "\x1b[c")?;
    let reply = read_until(input, stop, REPLY_WAIT, |b| claims_osc52(b).is_some())?;
    send(output, &announcement(word))?;
    let pasted = read_until(input, stop, PASTE_WAIT, |b| answered(b, word))?;
    Ok(Probe {
        claims_osc52: claims_osc52(&reply) == Some(true),
        paste: judge(&pasted, word),
    })
}

/// The warning, the OSC 52 copy of `word` and the request to paste it.
fn announcement(word: &str) -> String {
    format!(
        "Clipboard test: your clipboard is now REPLACED by a test word.\r\n\
         \x1b]52;c;{}\x07Paste it here, or press Enter to skip (30 s).\r\n",
        STANDARD.encode(word)
    )
}

/// Write to the terminal at once.
fn send(output: &mut impl Write, text: &str) -> io::Result<()> {
    output.write_all(text.as_bytes())?;
    output.flush()
}

/// Collect input until `done`, the deadline, the end of input or a signal.
fn read_until(
    input: BorrowedFd<'_>,
    stop: BorrowedFd<'_>,
    wait: Duration,
    done: impl Fn(&[u8]) -> bool,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + wait;
    let mut data = Vec::new();
    while !done(&data) && data.len() < ANSWER_LIMIT {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !input_ready(input, stop, left)? || !read_more(input, &mut data)? {
            break;
        }
    }
    Ok(data)
}

/// Append what is available; false at the end of input.
fn read_more(input: BorrowedFd<'_>, data: &mut Vec<u8>) -> io::Result<bool> {
    let mut chunk = [0; 256];
    match rustix::io::read(input, &mut chunk) {
        Ok(0) => return Ok(false),
        Ok(n) => data.extend_from_slice(&chunk[..n]),
        Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => return Ok(true),
        Err(e) => return Err(e.into()),
    }
    Ok(true)
}

/// Wait for input; false on timeout or when `stop` asks to leave.
fn input_ready(input: BorrowedFd<'_>, stop: BorrowedFd<'_>, wait: Duration) -> io::Result<bool> {
    let mut fds = [
        PollFd::new(&input, PollFlags::IN),
        PollFd::new(&stop, PollFlags::IN),
    ];
    let timeout = Timespec {
        tv_sec: wait.as_secs() as _,
        tv_nsec: wait.subsec_nanos() as _,
    };
    match poll(&mut fds, Some(&timeout)) {
        Ok(n) => Ok(n > 0 && fds[1].revents().is_empty()),
        // A signal interrupted the wait: the next turn sees `stop`.
        Err(rustix::io::Errno::INTR) => input_ready(input, stop, wait),
        Err(e) => Err(e.into()),
    }
}

/// Read a primary device attributes reply; `None` until one is complete.
fn claims_osc52(data: &[u8]) -> Option<bool> {
    let text = String::from_utf8_lossy(data);
    let (_, rest) = text.split_once("\x1b[?")?;
    let (attributes, _) = rest.split_once('c')?;
    Some(attributes.split(';').any(|a| a == "52"))
}

/// Tell whether the user has finished answering: word seen, Enter or Ctrl-C/D.
fn answered(data: &[u8], word: &str) -> bool {
    judge(data, word) == Paste::Matched || data.iter().any(|b| b"\r\n\x03\x04".contains(b))
}

/// Compare what was typed with the copied word.
fn judge(data: &[u8], word: &str) -> Paste {
    let text = String::from_utf8_lossy(data);
    if text.contains(word) {
        return Paste::Matched;
    }
    // A late terminal reply or a lone key such as Enter is not a paste.
    let printed = data.iter().filter(|b| b.is_ascii_graphic()).count();
    if printed == 0 || data.starts_with(b"\x1b[?") {
        Paste::Nothing
    } else {
        Paste::Different
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// A locale variable.
    fn var(v: &str) -> Option<String> {
        Some(v.to_owned())
    }

    /// The first set variable decides.
    #[test]
    fn checks_the_locale() {
        let ok = locale_check([None, var("fr_FR.UTF-8"), var("C")]);
        assert_eq!(ok.mark, Mark::Pass);
        let c = locale_check([var("C"), None, var("en_US.utf8")]);
        assert_eq!(c.mark, Mark::Fail);
        assert_eq!(locale_check([None, None, None]).mark, Mark::Fail);
    }

    /// Unset and dumb terminals fail.
    #[test]
    fn checks_term() {
        assert_eq!(term_check(Some("xterm")).mark, Mark::Pass);
        assert_eq!(term_check(Some("dumb")).mark, Mark::Fail);
        assert_eq!(term_check(None).mark, Mark::Fail);
    }

    /// Loose, foreign and non-directory paths fail.
    #[test]
    fn checks_runtime_directories() {
        let dir = |is_dir, owned, mode| Dir {
            path: "/x".into(),
            is_dir,
            owned,
            mode,
        };
        assert_eq!(runtime_check(&[]).mark, Mark::Pass);
        assert_eq!(runtime_check(&[dir(true, true, 0o700)]).mark, Mark::Pass);
        for bad in [
            dir(true, true, 0o755),
            dir(false, true, 0o700),
            dir(true, false, 0o700),
        ] {
            assert_eq!(runtime_check(&[bad]).mark, Mark::Fail);
        }
    }

    /// Each conflict has its own verdict.
    #[test]
    fn checks_the_prefix() {
        assert_eq!(
            prefix_check(0x07, false, false, Some(0x1c)).mark,
            Mark::Pass
        );
        assert_eq!(prefix_check(0x02, true, false, None).mark, Mark::Fail);
        assert_eq!(prefix_check(0x01, false, true, None).mark, Mark::Fail);
        assert_eq!(prefix_check(0x07, true, false, None).mark, Mark::Unknown);
        let quit = prefix_check(0x1c, false, false, Some(0x1c));
        assert_eq!(quit.mark, Mark::Unknown);
        assert!(quit.text.starts_with("ctrl-\\ "));
    }

    /// Not seeing SSH proves nothing.
    #[test]
    fn checks_ssh() {
        assert_eq!(ssh_check(true).mark, Mark::Pass);
        assert_eq!(ssh_check(false).mark, Mark::Unknown);
    }

    /// The verdict follows logind, linger and the scope setting.
    #[test]
    fn checks_logout_survival() {
        let mark = |linger, kill, scope| {
            logout_check(Logout {
                linger,
                kill,
                scope,
            })
            .mark
        };
        assert_eq!(mark(None, None, false), Mark::Pass);
        assert_eq!(mark(Some(false), Some(false), false), Mark::Pass);
        assert_eq!(mark(Some(true), Some(true), true), Mark::Pass);
        assert_eq!(mark(Some(false), Some(true), true), Mark::Fail);
        assert_eq!(mark(Some(true), Some(true), false), Mark::Fail);
        assert_eq!(mark(Some(true), None, false), Mark::Unknown);
    }

    /// Only the two boolean answers are understood.
    #[test]
    fn parses_logind_answers() {
        assert_eq!(parse_bool_property("b true\n"), Some(true));
        assert_eq!(parse_bool_property("b false\n"), Some(false));
        assert_eq!(parse_bool_property("error"), None);
    }

    /// Every outcome of the clipboard check.
    #[test]
    fn checks_the_clipboard() {
        let with = |paste| {
            let probe = Probe {
                claims_osc52: true,
                paste,
            };
            clipboard_check(true, || Some(probe)).mark
        };
        assert_eq!(with(Paste::Matched), Mark::Pass);
        assert_eq!(with(Paste::Different), Mark::Fail);
        assert_eq!(with(Paste::Nothing), Mark::Unknown);
        assert_eq!(clipboard_check(true, || None).mark, Mark::Unknown);
        assert_eq!(clipboard_check(false, || None).mark, Mark::Fail);
    }

    /// Terminal answers are recognised.
    #[test]
    fn reads_terminal_answers() {
        assert_eq!(claims_osc52(b"\x1b[?62;22;52c"), Some(true));
        assert_eq!(claims_osc52(b"\x1b[?62;22c"), Some(false));
        assert_eq!(claims_osc52(b"\x1b[?62;52"), None);
        assert_eq!(judge(b"\x1b[200~word\x1b[201~", "word"), Paste::Matched);
        assert_eq!(judge(b"old\r", "word"), Paste::Different);
        assert_eq!(judge(b"\r", "word"), Paste::Nothing);
        assert!(answered(b"\x03", "word") && !answered(b"wo", "word"));
    }

    /// A silent terminal and a signal both end the wait.
    #[test]
    fn never_waits_past_the_deadline() {
        let (input, mut peer) = UnixStream::pair().unwrap();
        let (stop, mut signal) = UnixStream::pair().unwrap();
        let short = Duration::from_millis(20);
        let read = || read_until(input.as_fd(), stop.as_fd(), short, |_| false).unwrap();
        assert!(read().is_empty());
        peer.write_all(b"abc").unwrap();
        assert_eq!(read(), b"abc");
        peer.write_all(b"d").unwrap();
        signal.write_all(b"x").unwrap();
        assert!(read().is_empty());
    }
}
