//! Create a session and enter it.

use std::path::{Path, PathBuf};

use crate::cli::NewArgs;
use crate::client::{self, Opts, term};
use crate::cmd::open::{self, Place};
use crate::config::Config;
use crate::error::{Code, Error};
use crate::paths;
use crate::spawn::{self, SessionSpec};

/// Size of a session created without a terminal.
const DEFAULT_SIZE: (u16, u16) = (24, 80);

/// Create a session and enter it.
pub fn run(args: NewArgs, cfg: &Config) -> Result<(), Error> {
    paths::valid_name(&args.name)?;
    if let Some(group) = &args.group {
        paths::valid_name(group)?;
    }
    // Everything that forbids entering is checked before anything is created.
    let place = match args.detached {
        true => None,
        false => Some(open::place(&format!("new {}", args.name))?),
    };
    if place == Some(Place::Outside) {
        term::require_tty()?;
    }
    let name = args.name.clone();
    spawn::spawn_session(&spec(args)?, cfg)?;
    match place {
        None => Ok(()),
        Some(Place::Outside) => client::attach(&name, Opts { read_only: false }, cfg),
        Some(Place::Inside(current)) => open::switch(&current, &name),
    }
}

/// What the session process must start.
fn spec(args: NewArgs) -> Result<SessionSpec, Error> {
    let size = term::size().ok().filter(|&(r, c)| r > 0 && c > 0);
    let (rows, cols) = size.unwrap_or(DEFAULT_SIZE);
    Ok(SessionSpec {
        dir: directory(args.dir.as_deref())?,
        command: command(args.command),
        name: args.name,
        group: args.group,
        rows,
        cols,
        handoff: None,
    })
}

/// The absolute directory to start in; the current one by default.
fn directory(dir: Option<&Path>) -> Result<PathBuf, Error> {
    let dir = dir.unwrap_or(Path::new("."));
    match std::path::absolute(dir) {
        Ok(path) if path.is_dir() => Ok(path),
        _ => {
            let msg = format!("'{}' is not a directory", dir.display());
            Err(Error::new(Code::Usage, msg).with_hint("give an existing directory to --dir"))
        }
    }
}

/// The program and its arguments; a single quoted line is run by `/bin/sh`.
fn command(words: Vec<String>) -> Option<Vec<String>> {
    match words.as_slice() {
        [] => None,
        [line] if line.contains(char::is_whitespace) => {
            Some(vec!["/bin/sh".into(), "-c".into(), line.clone()])
        }
        _ => Some(words),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words stay as they are; one quoted line goes through the shell.
    #[test]
    fn builds_the_command() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(command(Vec::new()), None);
        let plain = words(&["cargo", "build"]);
        assert_eq!(command(plain.clone()), Some(plain));
        let quoted = command(words(&["echo a b"]));
        assert_eq!(quoted, Some(words(&["/bin/sh", "-c", "echo a b"])));
    }
}
