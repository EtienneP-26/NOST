//! Show the policy of the current project.

use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::cli::{PolicyAction, PolicyArgs};
use crate::config::Config;
use crate::error::{Code, Error};
use crate::policy::load::{self, Policy};
use crate::seq::printable;

/// Show the policy of the current project.
pub fn run(args: PolicyArgs, _cfg: &Config) -> Result<(), Error> {
    let PolicyAction::Show = args.action;
    let text = render(&load::load(Path::new("."))?);
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => {
            Err(Error::new(Code::Other, format!("cannot write: {e}")))
        }
        _ => Ok(()),
    }
}

/// The effective rules as text, with control characters made visible.
fn render(policy: &Policy) -> String {
    let path = |p: &Path| printable(&p.to_string_lossy());
    let source = policy.source.as_deref().map(path);
    let full = match policy.allow_full_from_agents {
        true => "allowed",
        false => "refused",
    };
    let mut out = format!(
        "root: {}\npolicy file: {}\n--full from agents: {full}\n",
        path(&policy.root),
        source.unwrap_or_else(|| "none, defaults apply".into()),
    );
    out += &list("deny rules", policy.deny.iter().map(|r| printable(r)));
    let allowed = std::iter::once(&policy.root).chain(&policy.allow_paths);
    out + &list("allowed paths", allowed.map(|p| path(p)))
}

/// A titled, indented list; `none` when it is empty.
fn list(title: &str, items: impl Iterator<Item = String>) -> String {
    let mut body: String = items.map(|item| format!("  {item}\n")).collect();
    if body.is_empty() {
        body = "  none\n".into();
    }
    format!("{title}:\n{body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every part of the policy is shown, neutralised.
    #[test]
    fn shows_the_effective_rules() {
        let policy = Policy {
            allow_full_from_agents: false,
            deny: vec!["rm\x1b".into()],
            allow_paths: vec!["/srv/data".into()],
            source: None,
            root: "/srv/app".into(),
        };
        assert_eq!(
            render(&policy),
            "root: /srv/app\npolicy file: none, defaults apply\n--full from agents: refused\n\
             deny rules:\n  rm^[\nallowed paths:\n  /srv/app\n  /srv/data\n"
        );
    }
}
