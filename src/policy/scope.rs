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
