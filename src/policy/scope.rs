//! Path scope: which files and directories a command line may name.

use std::path::{Component, Path, PathBuf};

use super::load::Policy;
use super::words::Refusal;

/// Devices that may always be named.
const DEVICES: &[&str] = &["/dev/null", "/dev/stdout", "/dev/stderr"];
/// Name of the policy file, which agents may not write.
const POLICY_FILE: &str = ".nost.toml";
/// Most directories a line may be in, depending on which `cd` succeeds.
const MAX_CWDS: usize = 16;

/// How a search command reads its options.
struct Syntax {
    /// Short options without a value.
    flags: &'static str,
    /// Short options with a value; `e` gives a pattern and `f` a file of them.
    valued: &'static str,
    /// The short option whose value, if any, is attached.
    attached: Option<char>,
    long_flags: &'static [&'static str],
    long_valued: &'static [&'static str],
    /// The long spelling of `e`.
    pattern: &'static str,
}

/// What one option says about the words that follow.
#[derive(PartialEq)]
enum Kind {
    Flag,
    Value,
    Pattern,
    File,
}

#[rustfmt::skip]
const GREP: Syntax = Syntax {
    flags: "EFGPiwxzsvVbnHhoqaIrRLlcZTU0123456789",
    valued: "efmABCdD",
    attached: None,
    long_flags: &[
        "extended-regexp", "fixed-strings", "basic-regexp", "perl-regexp", "ignore-case",
        "word-regexp", "line-regexp", "no-messages", "invert-match", "line-number",
        "with-filename", "no-filename", "only-matching", "quiet", "silent", "text", "recursive",
        "dereference-recursive", "files-without-match", "files-with-matches", "count", "color",
        "colour", "null",
    ],
    long_valued: &[
        "max-count", "after-context", "before-context", "context", "include", "exclude",
        "exclude-dir",
    ],
    pattern: "regexp",
};

#[rustfmt::skip]
const RG: Syntax = Syntax {
    flags: "FiwxsSnNHIclovqaLUPpuz0.",
    valued: "efABCEgtTmMrdj",
    attached: None,
    long_flags: &[
        "ignore-case", "hidden", "no-ignore", "files-with-matches", "fixed-strings",
        "line-number", "no-line-number", "word-regexp", "count", "smart-case", "case-sensitive",
        "no-heading", "heading", "json", "multiline", "only-matching", "invert-match", "quiet",
        "vimgrep", "follow", "pcre2",
    ],
    long_valued: &[
        "glob", "type", "type-not", "max-count", "context", "after-context", "before-context",
        "max-depth", "color", "sort", "replace",
    ],
    pattern: "regexp",
};

#[rustfmt::skip]
const SED: Syntax = Syntax {
    flags: "nErsuz",
    valued: "efl",
    attached: Some('i'),
    long_flags: &[
        "quiet", "silent", "regexp-extended", "separate", "unbuffered", "null-data", "posix",
        "in-place",
    ],
    long_valued: &["line-length"],
    pattern: "expression",
};

impl Syntax {
    /// What `arg` is, and whether its value is the next word; `None` if unknown.
    fn option(&self, arg: &str) -> Option<(Kind, bool)> {
        match arg.strip_prefix("--") {
            Some(long) => self.long(long),
            None => self.short(&arg[1..]),
        }
    }

    /// The same for a cluster of short options.
    fn short(&self, cluster: &str) -> Option<(Kind, bool)> {
        for (at, c) in cluster.char_indices() {
            if self.attached == Some(c) {
                break;
            }
            if self.valued.contains(c) {
                let kind = match c {
                    'e' => Kind::Pattern,
                    'f' => Kind::File,
                    _ => Kind::Value,
                };
                return Some((kind, at + 1 == cluster.len()));
            }
            if !self.flags.contains(c) {
                return None;
            }
        }
        Some((Kind::Flag, false))
    }

    /// The same for a long option, written in full.
    fn long(&self, long: &str) -> Option<(Kind, bool)> {
        let (name, next) = match long.split_once('=') {
            Some((name, _)) => (name, false),
            None => (long, true),
        };
        match name {
            _ if name == self.pattern => Some((Kind::Pattern, next)),
            "file" => Some((Kind::File, next)),
            _ if self.long_valued.contains(&name) => Some((Kind::Value, next)),
            _ if self.long_flags.contains(&name) => Some((Kind::Flag, false)),
            _ => None,
        }
    }

    /// The indexes of the patterns: the values of `-e`, else the first operand.
    fn patterns(&self, args: &[String]) -> Option<Vec<usize>> {
        let (mut given, mut first, mut named) = (Vec::new(), None, false);
        let mut rest = args.iter().enumerate();
        let mut options = true;
        while let Some((i, arg)) = rest.next() {
            if options && arg == "--" {
                options = false;
            } else if options && arg.len() > 1 && arg.starts_with('-') {
                let (kind, next) = self.option(arg)?;
                let at = if next { rest.next()?.0 } else { i };
                named |= matches!(kind, Kind::Pattern | Kind::File);
                given.extend((kind == Kind::Pattern).then_some(at));
            } else {
                first.get_or_insert(i);
            }
        }
        given.extend(first.filter(|_| !named));
        Some(given)
    }
}

/// The arguments of a search command that are patterns; none if an option is unknown.
pub fn patterns(name: &str, args: &[String]) -> Vec<usize> {
    let syntax = match name {
        "grep" | "egrep" | "fgrep" => &GREP,
        "rg" => &RG,
        "sed" | "gsed" => &SED,
        _ => return Vec::new(),
    };
    syntax.patterns(args).unwrap_or_default()
}

/// The refusal of a path.
fn outside(path: &str) -> Refusal {
    Refusal::new("path", format!("'{path}' is outside the project"))
}

/// Follow `path` from `base` as the kernel does; `None` for a broken link.
pub fn resolve(base: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => out = PathBuf::from("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                if out.is_symlink() {
                    out = out.canonicalize().ok()?;
                }
            }
        }
    }
    Some(out)
}

/// Whether a resolved path is under the root or an allowed directory.
pub fn inside(path: &Path, policy: &Policy) -> bool {
    let under =
        |dir: &PathBuf| resolve(Path::new("/"), dir).is_some_and(|dir| path.starts_with(dir));
    path.starts_with(&policy.root) || policy.allow_paths.iter().any(under)
}

/// The text after `scheme://`, and whether the scheme is `file`.
fn url(word: &str) -> Option<(bool, &str)> {
    let (scheme, rest) = word.split_once("://")?;
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c));
    valid.then_some((scheme.eq_ignore_ascii_case("file"), rest))
}

/// The part of an argument that may name a file.
fn named(word: &str) -> &str {
    let option = word.starts_with('-');
    let value = match word.split_once('=') {
        Some((_, value)) => value,
        None if option && word.ends_with("..") => "..",
        None if option => word.find('/').map_or("", |i| &word[i..]),
        None => word,
    };
    match url(value) {
        Some((true, rest)) => rest,
        Some((false, _)) => "",
        None => value,
    }
}

/// Whether a component is a glob that may match `..` or a hidden file.
fn hidden_glob(path: &str) -> bool {
    path.split('/')
        .any(|c| c.starts_with('.') && c.contains(['*', '?', '[']))
}

/// Check one argument from every directory the line may be in.
pub fn argument(
    word: &str,
    cwds: &[PathBuf],
    policy: &Policy,
    writes: bool,
) -> Result<(), Refusal> {
    let path = named(word);
    let looks = path.contains('/') || path == ".." || path == "~";
    let link = cwds.iter().any(|d| d.join(path).is_symlink());
    if hidden_glob(path) {
        return Err(Refusal::new("path", "a glob on hidden names"));
    }
    if looks || link || (writes && path.ends_with(POLICY_FILE)) {
        file(path, cwds, policy, writes)?;
    }
    Ok(())
}

/// Check a word that is certainly a file, such as the target of a redirection.
pub fn file(path: &str, cwds: &[PathBuf], policy: &Policy, writes: bool) -> Result<(), Refusal> {
    if DEVICES.contains(&path) {
        return Ok(());
    }
    if path == "~" || hidden_glob(path) {
        return Err(outside(path));
    }
    for cwd in cwds {
        let full = resolve(cwd, Path::new(path)).ok_or_else(|| outside(path))?;
        if !inside(&full, policy) {
            return Err(outside(path));
        }
        if writes && full.file_name().is_some_and(|n| n == POLICY_FILE) {
            return Err(Refusal::new("policy-file", "the policy cannot be changed"));
        }
    }
    Ok(())
}

/// Add the directories of `more` that `cwds` lacks.
pub fn merge(cwds: &mut Vec<PathBuf>, more: &[PathBuf]) -> Result<(), Refusal> {
    for dir in more {
        if !cwds.contains(dir) {
            cwds.push(dir.clone());
        }
    }
    if cwds.len() > MAX_CWDS {
        return Err(Refusal::new("cd", "too many changes of directory"));
    }
    Ok(())
}

/// The directories after `cd target`, logical and physical readings included.
pub fn change(target: &str, cwds: &[PathBuf], policy: &Policy) -> Result<Vec<PathBuf>, Refusal> {
    let mut out = Vec::new();
    for cwd in cwds {
        let physical = resolve(cwd, Path::new(target));
        // The shell removes `..` from the text before it follows links.
        let logical = resolve(Path::new("/"), &textual(&cwd.join(target)));
        for dir in [physical, logical] {
            let dir = dir.filter(|d| inside(d, policy));
            merge(&mut out, &[dir.ok_or_else(|| outside(target))?])?;
        }
    }
    Ok(out)
}

/// Remove `.` and `..` from an absolute path without looking at the disk.
fn textual(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}
