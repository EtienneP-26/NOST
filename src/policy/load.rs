//! Loading of the project policy file.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::rules::{DEFAULTS, compile};
use crate::error::{Code, Error};
use crate::seq::printable;

/// Name of the policy file at the project root.
const FILE: &str = ".nost.toml";
/// Largest policy file accepted, in bytes.
const MAX_FILE: u64 = 64 * 1024;

/// What a project allows to agents in `limited` mode.
#[derive(Debug, Clone)]
pub struct Policy {
    pub allow_full_from_agents: bool,
    /// The rules in force: the defaults, unless turned off, then those of the project.
    pub deny: Vec<String>,
    /// Absolute directories allowed besides the root.
    pub allow_paths: Vec<PathBuf>,
    /// The file that was read, if there is one.
    pub source: Option<PathBuf>,
    pub root: PathBuf,
}

/// The file as written.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    policy: Table,
}

/// The `[policy]` table as written.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Table {
    allow_full_from_agents: bool,
    use_default_deny: bool,
    deny: Vec<String>,
    allow_paths: Vec<String>,
}

impl Default for Table {
    /// The default rules, and `--full` allowed.
    fn default() -> Self {
        Self {
            allow_full_from_agents: true,
            use_default_deny: true,
            deny: Vec::new(),
            allow_paths: Vec::new(),
        }
    }
}

/// Load the policy of the project that holds `start`.
pub fn load(start: &Path) -> Result<Policy, Error> {
    let start = start
        .canonicalize()
        .map_err(|e| failure(start, &e.to_string()))?;
    let root = find_root(&start).to_path_buf();
    let path = root.join(FILE);
    let text = read(&path).map_err(|e| failure(&path, &e.to_string()))?;
    build(text.as_deref(), root, std::env::var_os("HOME"))
}

/// The nearest parent holding the policy file or `.git`, else `start`.
fn find_root(start: &Path) -> &Path {
    // A dangling link counts, so that it is reported rather than skipped.
    let marks = |d: &Path| [FILE, ".git"].iter().any(|m| present(&d.join(m)));
    start.ancestors().find(|d| marks(d)).unwrap_or(start)
}

/// Whether something, even a broken link, has this name.
fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The content of the policy file, `None` when there is none.
fn read(path: &Path) -> std::io::Result<Option<String>> {
    if !present(path) {
        return Ok(None);
    }
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_FILE {
        return Err(std::io::Error::other("larger than 64 KiB"));
    }
    Ok(Some(text))
}

/// A policy file that cannot be used.
fn failure(path: &Path, why: &str) -> Error {
    let why = why.trim().replace('\n', ", ");
    let msg = format!("invalid policy '{}': {why}", path.display());
    // The path and the file content may hold escape sequences.
    Error::new(Code::Refused, printable(&msg)).with_hint("fix or remove that file")
}

/// Turn the content of the file into the policy of `root`.
fn build(text: Option<&str>, root: PathBuf, home: Option<OsString>) -> Result<Policy, Error> {
    let path = root.join(FILE);
    let raw: Raw = toml::from_str(text.unwrap_or_default()).map_err(|e| {
        let at = e.span().map_or(0, |s| s.start);
        let before = &text.unwrap_or_default().as_bytes()[..at];
        let line = 1 + before.iter().filter(|&&b| b == b'\n').count();
        failure(&path, &format!("line {line}: {}", e.message()))
    })?;
    let table = raw.policy;
    let allow_paths = allowed(&table.allow_paths, &root, home.map(PathBuf::from))
        .map_err(|p| failure(&path, &format!("invalid path '{p}' in 'allow_paths'")))?;
    Ok(Policy {
        allow_full_from_agents: table.allow_full_from_agents,
        deny: deny_list(table.use_default_deny, table.deny)
            .map_err(|r| failure(&path, &format!("invalid rule '{r}' in 'deny'")))?,
        allow_paths,
        source: text.map(|_| path),
        root,
    })
}

/// The default rules, if wanted, followed by the valid rules of the project.
fn deny_list(defaults: bool, own: Vec<String>) -> Result<Vec<String>, String> {
    compile(&own)?;
    let base = DEFAULTS.iter().filter(|_| defaults);
    Ok(base.map(|s| s.to_string()).chain(own).collect())
}

/// Make the allowed paths absolute: `~` is the home, the rest is under `root`.
fn allowed(paths: &[String], root: &Path, home: Option<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let one = |p: &String| {
        let in_home = match p.strip_prefix('~') {
            Some("") => home.clone(),
            Some(rest) => rest
                .strip_prefix('/')
                .and_then(|r| home.as_ref().map(|h| h.join(r))),
            None if p.is_empty() => None,
            None => Some(root.join(p)),
        };
        in_home.filter(|d| d.is_absolute()).ok_or_else(|| p.clone())
    };
    paths.iter().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Load a project whose policy file holds `text`.
    fn project(text: &str) -> Result<Policy, Error> {
        build(Some(text), "/p".into(), Some("/home/u".into()))
    }

    /// The root is the nearest marked parent, else the start.
    #[test]
    fn root_is_the_nearest_marked_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let deep = top.join("a/b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir(top.join(".git")).unwrap();
        assert_eq!(load(&deep).unwrap().root, top);
        std::fs::write(top.join("a/.nost.toml"), "").unwrap();
        let policy = load(&deep).unwrap();
        assert_eq!(policy.root, top.join("a"));
        assert_eq!(policy.source, Some(top.join("a/.nost.toml")));
    }

    /// Without a file the defaults apply; a file can change them.
    #[test]
    fn defaults_and_settings() {
        let none = build(None, "/p".into(), None).unwrap();
        assert!(none.allow_full_from_agents && none.source.is_none());
        assert_eq!(none.deny, DEFAULTS);
        let set = project(
            "[policy]\nallow_full_from_agents = false\nuse_default_deny = false\n\
             deny = [\"make deploy\"]\nallow_paths = [\"../x\", \"~/c\", \"/opt\"]\n",
        )
        .unwrap();
        assert!(!set.allow_full_from_agents);
        assert_eq!(set.deny, ["make deploy"]);
        let paths = ["/p/../x", "/home/u/c", "/opt"].map(PathBuf::from);
        assert_eq!(set.allow_paths, paths);
    }

    /// Anything unexpected in the file is an error.
    #[test]
    fn bad_files_are_refused() {
        let bad = [
            "[policy",
            "other = 1",
            "[policy]\ndenny = []",
            "[policy]\ndeny = \"rm\"",
            "[policy]\ndeny = [\"-rf\"]",
            "[policy]\nallow_paths = [\"\"]",
            "[policy]\nallow_paths = [\"~bob/x\"]",
        ];
        for text in bad {
            let err = project(text).unwrap_err();
            assert_eq!(err.code, Code::Refused, "{text}");
            assert!(err.msg.contains("/p/.nost.toml"), "{}", err.msg);
        }
    }

    /// Neither the path nor the content puts raw controls in an error.
    #[test]
    fn errors_show_controls() {
        let text = "[policy]\ndeny = [\"-\\u001b[2J\"]";
        let in_path = build(Some("other = 1"), "/p\u{1b}]0;x\u{7}".into(), None);
        for err in [project(text).unwrap_err(), in_path.unwrap_err()] {
            assert!(!err.msg.chars().any(char::is_control), "{:?}", err.msg);
        }
    }

    /// A file too large, or a broken link, is refused rather than ignored.
    #[test]
    fn unreadable_files_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(FILE);
        std::fs::write(&file, "#".repeat(MAX_FILE as usize + 1)).unwrap();
        assert!(load(tmp.path()).is_err());
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/nonexistent", &file).unwrap();
        assert!(load(tmp.path()).is_err());
    }
}
