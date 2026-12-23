//! User configuration read from `config.toml`.

use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex_lite::Regex;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use crate::error::{Code, Error};
use crate::state::{Waiting, pattern};

/// Largest configuration file accepted, in bytes.
const MAX_FILE: u64 = 1 << 20;
/// Largest scrollback that can be asked for, in lines.
const MAX_SCROLLBACK: usize = 100_000;
/// Lines replayed at attach without configuration.
const DEFAULT_REPLAY: usize = 2000;

/// Settings of `nost`.
#[derive(Debug, Default)]
pub struct Config {
    pub keys: Keys,
    pub history: History,
    pub clipboard: Clipboard,
    pub session: Session,
    pub waiting: Waiting,
}

/// Keys recognised inside a session.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keys {
    /// Control byte of the prefix, `0x1c` for `ctrl-\`.
    #[serde(deserialize_with = "prefix_byte")]
    pub prefix: u8,
    #[serde(deserialize_with = "key_char")]
    pub detach: char,
    #[serde(deserialize_with = "key_char")]
    pub switch: char,
    #[serde(deserialize_with = "key_char")]
    pub help: char,
}

impl Default for Keys {
    /// `ctrl-\` then `d`, `s` or `?`.
    fn default() -> Self {
        Self {
            prefix: 0x1c,
            detach: 'd',
            switch: 's',
            help: '?',
        }
    }
}

/// Lines of history kept and replayed.
#[derive(Debug, Clone)]
pub struct History {
    pub scrollback: usize,
    pub replay: usize,
}

impl Default for History {
    /// 10000 lines kept, 2000 replayed.
    fn default() -> Self {
        Self {
            scrollback: 10_000,
            replay: DEFAULT_REPLAY,
        }
    }
}

/// Clipboard behaviour.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Clipboard {
    pub osc52: bool,
}

impl Default for Clipboard {
    /// Copy requests are passed on.
    fn default() -> Self {
        Self { osc52: true }
    }
}

/// How sessions are started.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Session {
    #[serde(deserialize_with = "term_name")]
    pub term: String,
    pub systemd_scope: bool,
}

impl Default for Session {
    /// `xterm-256color`, without a systemd scope.
    fn default() -> Self {
        Self {
            term: "xterm-256color".into(),
            systemd_scope: false,
        }
    }
}

/// The file as written, before the checks that involve several keys.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    keys: Keys,
    history: RawHistory,
    clipboard: Clipboard,
    session: Session,
    waiting: RawWaiting,
}

/// The `[history]` table as written.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawHistory {
    #[serde(deserialize_with = "scrollback_lines")]
    scrollback: Option<usize>,
    replay: Option<toml::Spanned<usize>>,
}

/// The `[waiting]` table as written.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawWaiting {
    quiet_ms: Option<u64>,
    idle_ms: Option<u64>,
    line_patterns: Option<Vec<Pattern>>,
    screen_patterns: Option<Vec<Pattern>>,
    extra_line_patterns: Vec<Pattern>,
    extra_screen_patterns: Vec<Pattern>,
}

/// A prompt pattern, compiled while reading so that errors carry their line.
struct Pattern(Regex);

impl<'de> Deserialize<'de> for Pattern {
    /// Compile the string.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let source = String::deserialize(d)?;
        pattern(&source)
            .map(Pattern)
            .map_err(|e| D::Error::custom(format!("invalid pattern '{source}': {e}")))
    }
}

/// Read `ctrl-x` as its control byte.
fn prefix_byte<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let text = String::deserialize(d)?;
    let mut rest = text.strip_prefix("ctrl-").unwrap_or_default().chars();
    match (rest.next(), rest.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() || "\\]^_".contains(c) => {
            Ok(c.to_ascii_uppercase() as u8 & 0x1f)
        }
        _ => Err(D::Error::custom(format!(
            "invalid prefix '{}', expected 'ctrl-' and a letter or one of \\ ] ^ _",
            text.escape_debug()
        ))),
    }
}

/// Read a key that follows the prefix.
fn key_char<'de, D: Deserializer<'de>>(d: D) -> Result<char, D::Error> {
    let c = char::deserialize(d)?;
    if c.is_control() {
        return Err(D::Error::custom("a key cannot be a control character"));
    }
    Ok(c)
}

/// Read a terminal name fit for the `TERM` variable.
fn term_name<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let term = String::deserialize(d)?;
    if term.is_empty() || !term.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(D::Error::custom("'term' must be a terminal name"));
    }
    Ok(term)
}

/// Read the scrollback size within its bounds.
fn scrollback_lines<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    let lines = usize::deserialize(d)?;
    if lines > MAX_SCROLLBACK {
        return Err(D::Error::custom(format!(
            "'scrollback' must be at most {MAX_SCROLLBACK}"
        )));
    }
    Ok(Some(lines))
}

impl Config {
    /// Load the user configuration, falling back to the defaults.
    pub fn load() -> Result<Config, Error> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        match config_path(xdg, std::env::var_os("HOME")) {
            Some(path) => load_from(&path),
            None => Ok(Config::default()),
        }
    }
}

/// Where the configuration lives; relative directories are ignored.
fn config_path(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let absolute = |v: Option<OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    let base = absolute(xdg).or_else(|| absolute(home).map(|h| h.join(".config")))?;
    Some(base.join("nost/config.toml"))
}

/// Load a configuration file; a missing one gives the defaults.
fn load_from(path: &Path) -> Result<Config, Error> {
    match read_bounded(path) {
        Ok(text) => parse(&text, path),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(Error::new(
            Code::Usage,
            format!("cannot read config '{}': {e}", path.display()),
        )),
    }
}

/// Read a text file of at most [`MAX_FILE`] bytes.
fn read_bounded(path: &Path) -> std::io::Result<String> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE {
        return Err(std::io::Error::other("larger than 1 MiB"));
    }
    Ok(text)
}

/// Turn the content of `path` into settings.
fn parse(text: &str, path: &Path) -> Result<Config, Error> {
    let raw: Raw = toml::from_str(text)
        .map_err(|e| invalid(path, text, e.span().map(|s| s.start), e.message()))?;
    Ok(Config {
        keys: raw.keys,
        history: history(raw.history, text, path)?,
        clipboard: raw.clipboard,
        session: raw.session,
        waiting: waiting(raw.waiting),
    })
}

/// An error naming the file and the line of byte `at`.
fn invalid(path: &Path, text: &str, at: Option<usize>, why: &str) -> Error {
    let before = &text.as_bytes()[..at.unwrap_or(0).min(text.len())];
    let line = 1 + before.iter().filter(|&&b| b == b'\n').count();
    let why = why.trim().replace('\n', ", ");
    let msg = format!("invalid config '{}' line {line}: {why}", path.display());
    Error::new(Code::Usage, msg).with_hint("fix or remove that line")
}

/// Apply the defaults and keep `replay` within `scrollback`.
fn history(raw: RawHistory, text: &str, path: &Path) -> Result<History, Error> {
    let scrollback = raw.scrollback.unwrap_or(History::default().scrollback);
    let replay = match raw.replay {
        Some(r) if *r.get_ref() > scrollback => {
            let why = format!("'replay' must be at most 'scrollback' ({scrollback})");
            return Err(invalid(path, text, Some(r.span().start), &why));
        }
        Some(r) => r.into_inner(),
        None => DEFAULT_REPLAY.min(scrollback),
    };
    Ok(History { scrollback, replay })
}

/// Combine the written delays and patterns with the defaults.
fn waiting(raw: RawWaiting) -> Waiting {
    let base = Waiting::default();
    let millis = |v: Option<u64>, d: Duration| v.map_or(d, Duration::from_millis);
    Waiting {
        quiet: millis(raw.quiet_ms, base.quiet),
        idle: millis(raw.idle_ms, base.idle),
        line: patterns(raw.line_patterns, base.line, raw.extra_line_patterns),
        screen: patterns(raw.screen_patterns, base.screen, raw.extra_screen_patterns),
    }
}

/// The replacement or the defaults, followed by the extra patterns.
fn patterns(replace: Option<Vec<Pattern>>, base: Vec<Regex>, extra: Vec<Pattern>) -> Vec<Regex> {
    let mut all = replace.map_or(base, |list| list.into_iter().map(|p| p.0).collect());
    all.extend(extra.into_iter().map(|p| p.0));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse text as if read from `/c/config.toml`.
    fn parsed(text: &str) -> Result<Config, Error> {
        parse(text, Path::new("/c/config.toml"))
    }

    /// Check that `text` is refused at `line` with `why` in the message.
    fn refused(text: &str, line: usize, why: &str) {
        let err = parsed(text).expect_err(text);
        assert_eq!(err.code, Code::Usage);
        let start = format!("invalid config '/c/config.toml' line {line}: ");
        assert!(err.msg.starts_with(&start), "{}", err.msg);
        assert!(err.msg.contains(why), "{}", err.msg);
    }

    /// An empty file and a missing one give the documented values.
    #[test]
    fn defaults_without_settings() {
        let dir = tempfile::tempdir().unwrap();
        let missing = load_from(&dir.path().join("config.toml")).unwrap();
        for c in [parsed("").unwrap(), missing] {
            assert_eq!(c.keys.prefix, 0x1c);
            assert_eq!((c.keys.detach, c.keys.switch, c.keys.help), ('d', 's', '?'));
            assert_eq!((c.history.scrollback, c.history.replay), (10_000, 2000));
            assert!(c.clipboard.osc52 && !c.session.systemd_scope);
            assert_eq!(c.session.term, "xterm-256color");
            assert_eq!(c.waiting.quiet, Duration::from_millis(500));
            assert_eq!(c.waiting.idle, Duration::from_millis(1000));
            assert_eq!((c.waiting.line.len(), c.waiting.screen.len()), (5, 3));
        }
    }

    /// Written values replace the defaults.
    #[test]
    fn reads_every_table() {
        let c = parsed(concat!(
            "[keys]\nprefix = \"ctrl-a\"\ndetach = \"q\"\n",
            "[history]\nscrollback = 100\n[clipboard]\nosc52 = false\n",
            "[session]\nterm = \"xterm\"\nsystemd_scope = true\n",
            "[waiting]\nquiet_ms = 1\nidle_ms = 2\nline_patterns = [\"a\"]\n",
            "extra_screen_patterns = [\"b\"]\n",
        ))
        .unwrap();
        assert_eq!((c.keys.prefix, c.keys.detach), (1, 'q'));
        assert_eq!((c.history.scrollback, c.history.replay), (100, 100));
        assert!(!c.clipboard.osc52 && c.session.systemd_scope);
        assert_eq!(c.session.term, "xterm");
        assert_eq!(c.waiting.idle, Duration::from_millis(2));
        assert_eq!((c.waiting.line.len(), c.waiting.screen.len()), (1, 4));
    }

    /// Unknown keys and tables are refused with their line.
    #[test]
    fn refuses_unknown_keys() {
        refused("[keys]\n\nprefx = \"ctrl-a\"\n", 3, "prefx");
        refused("\n[colours]\n", 2, "colours");
    }

    /// Values of the wrong type or out of range are refused with their line.
    #[test]
    fn refuses_wrong_values() {
        refused("[history]\nscrollback = \"many\"\n", 2, "invalid type");
        refused("[clipboard]\n\nosc52 = 1\n", 3, "invalid type");
        refused("[history]\nscrollback = 100001\n", 2, "at most");
        refused("[history]\nscrollback = 5\nreplay = 6\n", 3, "replay");
        refused("[keys]\ndetach = \"dd\"\n", 2, "character");
        refused("[session]\nterm = \"\"\n", 2, "term");
        refused("[waiting]\nline_patterns = [\"(\"]\n", 2, "pattern");
        refused("[keys]\nprefix =\n", 2, "");
    }

    /// The prefix is `ctrl-` and one of the listed characters.
    #[test]
    fn checks_the_prefix() {
        for (text, byte) in [("ctrl-Z", 26), ("ctrl-]", 29), ("ctrl-_", 31)] {
            let c = parsed(&format!("[keys]\nprefix = '{text}'")).unwrap();
            assert_eq!(c.keys.prefix, byte);
        }
        for bad in ["a", "ctrl-", "ctrl-1", "ctrl-ab", "alt-a", "ctrl-["] {
            refused(&format!("[keys]\nprefix = '{bad}'"), 2, "invalid prefix");
        }
    }

    /// The XDG directory wins over the home directory.
    #[test]
    fn locates_the_file() {
        let path = |x: &str, h: &str| config_path(Some(x.into()), Some(h.into()));
        assert_eq!(path("/x", "/h"), Some("/x/nost/config.toml".into()));
        let home = Some("/h/.config/nost/config.toml".into());
        assert_eq!(path("rel", "/h"), home);
        assert_eq!(config_path(None, None), None);
    }
}
