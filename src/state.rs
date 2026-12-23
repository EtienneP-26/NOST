//! Classification of a session as working, waiting, idle, done or failed.

use std::time::Duration;

use regex_lite::{Regex, RegexBuilder};

pub use crate::proto::State;
use crate::seq::printable;

/// Gap between the two samples that confirm a password prompt read from the terminal flags.
pub const ECHO_CONFIRM: Duration = Duration::from_millis(120);
/// Most characters of a prompt line shown in a reason.
const MAX_PROMPT: usize = 60;
/// Rows above a prompt that tell it apart from another with the same text.
const CONTEXT: usize = 3;
/// A line asking for a secret; it also selects the `password prompt` reason.
const PASSWORD_LINE: &str = r"(password|passphrase)[^:]{0,60}:\s*\**$";
/// Default patterns for the line holding the cursor.
const LINE_PATTERNS: [&str; 5] = [
    r"\[y/n\]\s*$",
    r"\(y/n\)\s*$",
    r"\(yes/no(/\[fingerprint\])?\)\??\s*$",
    r"(continue|proceed|overwrite)\?\s*$",
    PASSWORD_LINE,
];
/// Default patterns for the bottom of the screen.
const SCREEN_PATTERNS: [&str; 3] = [
    r"Do you want to (proceed|make this edit|create|allow)",
    r"❯\s*1\.\s*Yes",
    r"Press (any key|enter|return) to continue",
];

/// How the program of a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

/// What a session was started to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An interactive shell.
    Shell,
    /// A command.
    Command,
}

/// A prompt on screen: its absolute row, and its text with the rows above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    row: u64,
    text: String,
}

impl Prompt {
    /// Whether any key at all answers this prompt.
    pub fn takes_any_key(&self) -> bool {
        let row = self.text.rsplit('\n').next().unwrap_or_default();
        row.to_ascii_lowercase().contains("press any key")
    }

    /// Whether this is `shown` again; rows above it may have left the screen.
    fn covers(&self, shown: &Prompt) -> bool {
        self.row == shown.row && self.text.ends_with(&shown.text)
    }
}

/// What is known about a session at one instant.
#[derive(Debug, Clone, Copy)]
pub struct Probe<'a> {
    pub exit: Option<Exit>,
    pub handoff_pending: bool,
    pub kind: Kind,
    pub fg_is_shell: bool,
    /// Echo flag of the terminal. The caller reports `!echo && canonical` only
    /// once two samples [`ECHO_CONFIRM`] apart agree.
    pub echo: bool,
    pub canonical: bool,
    /// Time since the last output or the last `send`.
    pub quiet: Duration,
    /// Line holding the cursor, or the last one with text above it when that
    /// row is blank; blank once its prompt was answered.
    pub last_line: &'a str,
    /// The 15 last non-blank screen rows.
    pub bottom: &'a [String],
}

/// Delays and prompt patterns that decide `waiting` and `idle`.
#[derive(Debug, Clone)]
pub struct Waiting {
    pub quiet: Duration,
    pub idle: Duration,
    pub line: Vec<Regex>,
    pub screen: Vec<Regex>,
}

impl Default for Waiting {
    /// The delays and patterns used without configuration.
    fn default() -> Self {
        Self {
            quiet: Duration::from_millis(500),
            idle: Duration::from_millis(1000),
            line: default_patterns(&LINE_PATTERNS),
            screen: default_patterns(&SCREEN_PATTERNS),
        }
    }
}

impl Waiting {
    /// The prompt on row `at` of a screen whose first row is absolute row `first`.
    fn prompt_at(&self, rows: &[String], at: usize, first: u64) -> Option<Prompt> {
        let patterns = self.line.iter().chain(&self.screen);
        // What is typed after the match does not make it another prompt.
        let end = patterns
            .filter_map(|re| re.find(&rows[at]))
            .map(|found| found.end())
            .max()?;
        let mut text = rows[at.saturating_sub(CONTEXT)..at].join("\n");
        text.push('\n');
        text.push_str(&rows[at][..end]);
        Some(Prompt {
            row: first + at as u64,
            text,
        })
    }

    /// Every prompt on the screen.
    pub fn prompts(&self, rows: &[String], first: u64) -> Vec<Prompt> {
        (0..rows.len())
            .filter_map(|at| self.prompt_at(rows, at, first))
            .collect()
    }

    /// The screen with the rows of answered prompts left blank. An answered
    /// prompt that is gone is forgotten, so that it counts if it comes back.
    pub fn unanswered(
        &self,
        rows: &[String],
        first: u64,
        answered: &mut Vec<Prompt>,
    ) -> Vec<String> {
        let shown = self.prompts(rows, first);
        answered.retain(|a| shown.iter().any(|p| a.covers(p)));
        let done = |at| {
            let shown = self.prompt_at(rows, at, first);
            shown.is_some_and(|p| answered.iter().any(|a| a.covers(&p)))
        };
        let blank = |(at, row): (usize, &String)| match done(at) {
            true => String::new(),
            false => row.clone(),
        };
        rows.iter().enumerate().map(blank).collect()
    }
}

/// Compile a prompt pattern, ignoring case.
pub fn pattern(source: &str) -> Result<Regex, regex_lite::Error> {
    RegexBuilder::new(source).case_insensitive(true).build()
}

/// Compile built-in patterns.
fn default_patterns(sources: &[&str]) -> Vec<Regex> {
    // Invariant: the built-in patterns are valid, which the tests check.
    sources.iter().filter_map(|s| pattern(s).ok()).collect()
}

/// State of a session and why; the first matching rule wins.
pub fn classify(p: &Probe, w: &Waiting) -> (State, Option<String>) {
    if let Some(exit) = p.exit {
        return ended(exit);
    }
    if p.handoff_pending {
        return waiting("handoff");
    }
    if !p.echo && p.canonical {
        return waiting("password prompt");
    }
    running(p, w)
}

/// State of a program that neither ended nor hides its input.
fn running(p: &Probe, w: &Waiting) -> (State, Option<String>) {
    let shell = p.kind == Kind::Shell && p.fg_is_shell;
    if shell && !p.canonical {
        return at_shell(p.quiet, w);
    }
    if p.quiet >= w.quiet
        && let Some(reason) = prompt_reason(p, w)
    {
        return (State::Waiting, Some(reason));
    }
    if shell {
        return at_shell(p.quiet, w);
    }
    (State::Working, None)
}

/// State of a program that has ended.
fn ended(exit: Exit) -> (State, Option<String>) {
    match exit {
        Exit::Code(0) => (State::Done, Some("exit 0".into())),
        Exit::Code(code) => (State::Failed, Some(format!("exit {code}"))),
        Exit::Signal(signal) => (State::Failed, Some(format!("signal {signal}"))),
    }
}

/// The `waiting` state with a fixed reason.
fn waiting(reason: &str) -> (State, Option<String>) {
    (State::Waiting, Some(reason.into()))
}

/// State of a shell that has the foreground.
fn at_shell(quiet: Duration, w: &Waiting) -> (State, Option<String>) {
    if quiet >= w.idle {
        (State::Idle, None)
    } else {
        (State::Working, None)
    }
}

/// Reason to report when a pattern matches the cursor line or the screen.
fn prompt_reason(p: &Probe, w: &Waiting) -> Option<String> {
    let line = matching(&w.line, p.last_line).or_else(|| {
        p.bottom
            .iter()
            .find_map(|row| matching(&w.screen, row.as_str()))
    })?;
    if pattern(PASSWORD_LINE).is_ok_and(|re| re.is_match(line)) {
        return Some("password prompt".into());
    }
    let shown: String = printable(line.trim()).chars().take(MAX_PROMPT).collect();
    Some(format!("prompt: {shown}"))
}

/// `text`, if any of the patterns matches it.
fn matching<'a>(patterns: &[Regex], text: &'a str) -> Option<&'a str> {
    patterns.iter().any(|re| re.is_match(text)).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A running command that has been quiet for two seconds.
    fn probe() -> Probe<'static> {
        Probe {
            exit: None,
            handoff_pending: false,
            kind: Kind::Command,
            fg_is_shell: false,
            echo: true,
            canonical: true,
            quiet: Duration::from_secs(2),
            last_line: "",
            bottom: &[],
        }
    }

    /// A shell in the foreground with the given terminal flags and cursor line.
    fn shell(echo: bool, canonical: bool, line: &'static str) -> Probe<'static> {
        Probe {
            kind: Kind::Shell,
            fg_is_shell: true,
            echo,
            canonical,
            last_line: line,
            ..probe()
        }
    }

    /// Every rule and every row of the terminal-flags table.
    #[test]
    fn classifies_every_situation() {
        use State::*;
        let busy = Duration::from_millis(100);
        let ex = |exit| Probe {
            exit: Some(exit),
            handoff_pending: true,
            ..probe()
        };
        let pw = Some("password prompt");
        let table = [
            ("exit 0", ex(Exit::Code(0)), Done, Some("exit 0")),
            ("exit 2", ex(Exit::Code(2)), Failed, Some("exit 2")),
            ("signal", ex(Exit::Signal(9)), Failed, Some("signal 9")),
            (
                "handoff",
                Probe {
                    handoff_pending: true,
                    ..shell(false, true, "")
                },
                Waiting,
                Some("handoff"),
            ),
            ("read -s in shell", shell(false, true, ""), Waiting, pw),
            (
                "getpass",
                Probe {
                    echo: false,
                    quiet: busy,
                    ..probe()
                },
                Waiting,
                pw,
            ),
            ("bash prompt", shell(false, false, "$ "), Idle, None),
            ("zsh prompt", shell(false, false, "➜  ~ "), Idle, None),
            (
                "zsh correction",
                shell(false, false, "zsh: correct 'gti' to 'git' [nyae]? "),
                Idle,
                None,
            ),
            (
                "readline with a pattern",
                shell(false, false, "$ echo Continue?"),
                Idle,
                None,
            ),
            (
                "readline with password",
                shell(false, false, "$ grep password:"),
                Idle,
                None,
            ),
            (
                "typing",
                Probe {
                    quiet: busy,
                    ..shell(false, false, "$ ")
                },
                Working,
                None,
            ),
            (
                "sudo-rs",
                Probe {
                    echo: false,
                    canonical: false,
                    last_line: "[sudo: authenticate] Password: ***",
                    ..probe()
                },
                Waiting,
                pw,
            ),
            ("fish read -s", shell(false, false, "read> "), Idle, None),
            ("dash prompt", shell(true, true, "$ "), Idle, None),
            (
                "dash busy",
                Probe {
                    quiet: busy,
                    ..shell(true, true, "$ ")
                },
                Working,
                None,
            ),
            (
                "shell builtin question",
                shell(true, true, "Continue? "),
                Waiting,
                Some("prompt: Continue?"),
            ),
            (
                "question too fresh",
                Probe {
                    quiet: busy,
                    last_line: "Continue? ",
                    ..probe()
                },
                Working,
                None,
            ),
            ("silent command", probe(), Working, None),
            (
                "program in a shell",
                Probe {
                    kind: Kind::Shell,
                    ..probe()
                },
                Working,
                None,
            ),
            (
                "shell script as command",
                Probe {
                    fg_is_shell: true,
                    ..probe()
                },
                Working,
                None,
            ),
        ];
        for (name, p, state, reason) in table {
            let got = classify(&p, &super::Waiting::default());
            assert_eq!(got, (state, reason.map(String::from)), "{name}");
        }
    }

    /// Each default pattern has a sample that matches and one that does not.
    #[test]
    fn default_patterns_match_and_reject() {
        let w = Waiting::default();
        assert_eq!(w.line.len(), LINE_PATTERNS.len());
        assert_eq!(w.screen.len(), SCREEN_PATTERNS.len());
        let line = [
            ("Do it [Y/n] ", "[y/n] was chosen"),
            ("Remove file (y/N)", "(y/n) means yes or no."),
            (
                "continue connecting (yes/no/[fingerprint])? ",
                "answer (yes/no) below",
            ),
            ("Overwrite? ", "proceed? no, stopped"),
            ("Enter passphrase for key 'x': ", "password: accepted"),
        ];
        let screen = [
            ("Do you want to make this edit to a.rs?", "Do you want tea?"),
            (" ❯ 1. Yes", " ❯ 2. No"),
            ("press ENTER to continue", "Press the button to continue"),
        ];
        let cases = w.line.iter().zip(line).chain(w.screen.iter().zip(screen));
        for (re, (yes, no)) in cases {
            assert!(re.is_match(yes), "{re} should match {yes}");
            assert!(!re.is_match(no), "{re} should not match {no}");
        }
    }

    /// Screen patterns are searched on every row and long prompts are cut.
    #[test]
    fn screen_rows_give_a_short_reason() {
        let rows = [
            format!("Do you want to proceed with {}?", "x".repeat(80)),
            "> ".into(),
        ];
        let p = Probe {
            bottom: &rows,
            ..probe()
        };
        let (state, reason) = classify(&p, &Waiting::default());
        assert_eq!(state, State::Waiting);
        assert_eq!(reason, Some(format!("prompt: {}", &rows[0][..MAX_PROMPT])));
    }
}
