//! Prepare a command that the human finishes.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli::HandoffArgs;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::paths;
use crate::policy::check::{Ctx, Origin, check};
use crate::policy::load::{self, Policy};
use crate::seq::printable;
use crate::spawn::{self, Handoff, SessionSpec};

/// Size of the screen when `handoff` does not run in a terminal.
const SIZE: (u16, u16) = (24, 80);

/// Check the command, start its detached session and say how to open it.
pub fn run(args: HandoffArgs, cfg: &Config) -> Result<(), Error> {
    paths::valid_name(&args.name)?;
    let command = line(&args.command);
    visible(&command)?;
    let here = directory(Path::new("."))?;
    let dir = match &args.dir {
        Some(dir) => directory(dir)?,
        None => here.clone(),
    };
    // The caller's project counts too, so that `--dir` cannot escape its policy.
    let policies = [load::load(&here)?, load::load(&dir)?];
    permit(&command, args.mode.full, &dir, &policies)?;
    let handoff = Handoff {
        command,
        prefill: args.prefill,
        note: args.note,
    };
    let message = message(&args.name, &handoff);
    spawn::spawn_session(&spec(args.name, dir, handoff), cfg)?;
    // The session exists now: a closed pipe must not turn that into a failure.
    let _ = std::io::stdout().write_all(message.as_bytes());
    Ok(())
}

/// One shell line: a single string as it is, several words quoted.
fn line(words: &[String]) -> String {
    match words {
        [only] => only.clone(),
        _ => words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "),
    }
}

/// Quote a word so that the shell reads it back unchanged.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-+=:,./@%".contains(c);
    if !word.is_empty() && word.chars().all(plain) && !word.starts_with('=') {
        return word.into();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Refuse characters that the human could not see, in every mode.
fn visible(command: &str) -> Result<(), Error> {
    match command.chars().find(|&c| hidden(c)) {
        None => Ok(()),
        Some(c) => Err(Error::new(
            Code::Refused,
            format!("refused: hidden character {}", c.escape_unicode()),
        )
        .with_hint("write the command with visible characters only")),
    }
}

/// Whether a character is invisible, reorders text or passes for a plain space.
fn hidden(c: char) -> bool {
    if matches!(c, ' ' | '\n') {
        return false;
    }
    let invisible = matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{206f}'
        | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}');
    invisible || c.is_control() || c.is_whitespace() || printable(&c.to_string()) != c.to_string()
}

/// The absolute form of an existing directory.
fn directory(path: &Path) -> Result<PathBuf, Error> {
    let shown = printable(&path.to_string_lossy());
    let bad = |why: String| Error::new(Code::Usage, format!("cannot use '{shown}': {why}"));
    let found = path.canonicalize().map_err(|e| bad(e.to_string()))?;
    match found.is_dir() {
        true => Ok(found),
        false => Err(bad("not a directory".into())),
    }
}

/// Apply the mode: `--full` needs every policy to allow it, `limited` to pass each.
fn permit(command: &str, full: bool, dir: &Path, policies: &[Policy]) -> Result<(), Error> {
    for policy in policies {
        if !full {
            limited(command, dir, policy)?;
        } else if !policy.allow_full_from_agents {
            let msg = "refused by rule 'allow_full_from_agents': --full is turned off";
            return Err(Error::new(Code::Refused, msg).with_hint("run 'nost policy show'"));
        }
    }
    Ok(())
}

/// Check the command against one policy, as run from `dir`.
fn limited(command: &str, dir: &Path, policy: &Policy) -> Result<(), Error> {
    let ctx = Ctx {
        policy,
        cwd: dir.to_path_buf(),
        home: std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from),
        origin: Origin::Handoff,
    };
    check(command, &ctx).map_err(|r| {
        let msg = format!("refused by rule '{}': {}", r.rule, r.reason);
        Error::new(Code::Refused, printable(&msg))
            .with_hint("give the command to the user, or use --full if they ask for it")
    })
}

/// The detached session that waits for the human.
fn spec(name: String, dir: PathBuf, handoff: Handoff) -> SessionSpec {
    let size = rustix::termios::tcgetwinsize(std::io::stdout()).ok();
    let (rows, cols) = size
        .filter(|s| s.ws_row > 0 && s.ws_col > 0)
        .map_or(SIZE, |s| (s.ws_row, s.ws_col));
    SessionSpec {
        name,
        group: None,
        dir,
        command: None,
        rows,
        cols,
        handoff: Some(handoff),
    }
}

/// What to tell the caller once the session runs.
fn message(name: &str, handoff: &Handoff) -> String {
    let mut out = format!("session '{name}' is ready for the human\n");
    if let Some(note) = &handoff.note {
        out += &format!("  note: {}\n", printable(note));
    }
    out += &format!("  command: {}\n", printable(&handoff.command));
    if handoff.prefill {
        out += "  it is typed without Enter: check it, then press Enter\n";
    }
    out + &format!("open it with: nost open {name}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Several words are quoted, a single string is kept.
    #[test]
    fn builds_the_shell_line() {
        let words = |w: &[&str]| w.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(line(&words(&["a | b"])), "a | b");
        assert_eq!(
            line(&words(&["echo", "a b", "it's", ""])),
            r"echo 'a b' 'it'\''s' ''"
        );
    }

    /// Invisible characters are refused, accents and newlines are not.
    #[test]
    fn refuses_hidden_characters() {
        assert!(visible("echo été\nls").is_ok());
        for c in ['\t', '\r', '\x1b', '\u{202e}', '\u{200b}', '\u{a0}'] {
            let got = visible(&format!("echo a{c}b")).unwrap_err();
            assert_eq!(got.code, Code::Refused, "{c:?}");
        }
    }
}
