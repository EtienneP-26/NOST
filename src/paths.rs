//! Runtime directory, socket names and lookup.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, Metadata, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Code, Error};

/// Longest session or group name, in bytes.
const MAX_NAME: usize = 32;
/// Longest socket path the kernel accepts, without the final NUL.
const MAX_SOCKET_PATH: usize = 107;
/// Extension of session sockets.
const SOCKET_SUFFIX: &str = ".sock";

/// The environment values that decide where sockets live.
#[derive(Default)]
struct Vars {
    nost: Option<OsString>,
    xdg_runtime: Option<OsString>,
    xdg_state: Option<OsString>,
    home: Option<OsString>,
    uid: u32,
}

impl Vars {
    /// Read the values from the process environment.
    fn from_env() -> Self {
        Self {
            nost: std::env::var_os("NOST_RUNTIME_DIR"),
            xdg_runtime: std::env::var_os("XDG_RUNTIME_DIR"),
            xdg_state: std::env::var_os("XDG_STATE_HOME"),
            home: std::env::var_os("HOME"),
            uid: rustix::process::geteuid().as_raw(),
        }
    }
}

/// Check a session or group name: `[A-Za-z0-9_-]{1,32}`, not starting with `-`.
pub fn valid_name(s: &str) -> Result<(), Error> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    if (1..=MAX_NAME).contains(&s.len()) && !s.starts_with('-') && s.bytes().all(allowed) {
        return Ok(());
    }
    Err(
        Error::new(Code::Usage, format!("invalid name '{}'", s.escape_debug()))
            .with_hint("use 1 to 32 letters, digits, '_' or '-', not starting with '-'"),
    )
}

/// Directories that may hold sockets, in lookup order. They may not exist.
pub fn candidates() -> Vec<PathBuf> {
    candidates_from(&Vars::from_env())
}

/// Compute the lookup order from explicit environment values.
fn candidates_from(vars: &Vars) -> Vec<PathBuf> {
    if let Some(dir) = vars.nost.as_ref().filter(|v| !v.is_empty()) {
        // The session process changes directory, so a relative path must be fixed now.
        return std::path::absolute(dir).into_iter().collect();
    }
    let xdg = absolute(&vars.xdg_runtime).map(|d| d.join("nost"));
    let fallback = state_dir(vars)
        .filter(|d| fits_socket(d))
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/nost-{}", vars.uid)));
    xdg.into_iter().chain([fallback]).collect()
}

/// Return the value as a path if it is absolute, as XDG requires.
fn absolute(value: &Option<OsString>) -> Option<PathBuf> {
    value
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The socket directory under the XDG state directory.
fn state_dir(vars: &Vars) -> Option<PathBuf> {
    let base = absolute(&vars.xdg_state)
        .or_else(|| absolute(&vars.home).map(|h| h.join(".local/state")))?;
    Some(base.join("nost/run"))
}

/// Tell whether the socket of the longest name still fits in `dir`.
fn fits_socket(dir: &Path) -> bool {
    dir.as_os_str().as_bytes().len() + 1 + MAX_NAME + SOCKET_SUFFIX.len() <= MAX_SOCKET_PATH
}

/// Choose the directory for a new socket, create it and check it.
pub fn create_dir() -> Result<PathBuf, Error> {
    let vars = Vars::from_env();
    create_from(&vars, linger_enabled() == Some(true))
}

/// Create the first candidate that may receive new sockets.
fn create_from(vars: &Vars, lingering: bool) -> Result<PathBuf, Error> {
    let dir = candidates_from(vars)
        .into_iter()
        .find(|d| usable(d, vars, lingering))
        .ok_or_else(|| {
            Error::new(Code::Other, "no runtime directory available")
                .with_hint("set NOST_RUNTIME_DIR to a private directory")
        })?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| io_error("cannot create", &dir, &e))?;
    check_dir(&dir)?;
    Ok(dir)
}

/// Apply the creation rule: the XDG runtime directory must exist and outlive logout.
fn usable(dir: &Path, vars: &Vars, lingering: bool) -> bool {
    if vars.nost.as_ref().is_some_and(|v| !v.is_empty()) {
        return true;
    }
    match absolute(&vars.xdg_runtime) {
        Some(xdg) if dir == xdg.join("nost") => {
            xdg.is_dir() && (lingering || !xdg.starts_with("/run/user"))
        }
        _ => true,
    }
}

/// Require a real directory owned by us and private; tighten its mode if needed.
pub fn check_dir(p: &Path) -> Result<(), Error> {
    check_owned(p, rustix::process::geteuid().as_raw())
}

/// Check `p` against the user `uid`.
fn check_owned(p: &Path, uid: u32) -> Result<(), Error> {
    // A trailing slash would make lstat follow a symlink.
    let p: PathBuf = p.components().collect();
    let meta = fs::symlink_metadata(&p).map_err(|e| io_error("cannot inspect", &p, &e))?;
    check_meta(&p, &meta, uid)?;
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(&p, Permissions::from_mode(0o700))
            .map_err(|e| io_error("cannot restrict", &p, &e))?;
    }
    Ok(())
}

/// Refuse anything that is not a directory owned by `uid`.
fn check_meta(p: &Path, meta: &Metadata, uid: u32) -> Result<(), Error> {
    let problem = if !meta.is_dir() {
        "is not a directory"
    } else if meta.uid() != uid {
        "belongs to another user"
    } else {
        return Ok(());
    };
    let msg = format!("runtime directory '{}' {problem}", p.display());
    Err(Error::new(Code::Other, msg)
        .with_hint("remove it, or set NOST_RUNTIME_DIR to a private directory"))
}

/// Describe a failed file operation.
fn io_error(what: &str, p: &Path, e: &std::io::Error) -> Error {
    Error::new(Code::Other, format!("{what} '{}': {e}", p.display()))
}

/// Take the exclusive lock of a runtime directory; dropping the file releases it.
pub fn lock(dir: &Path) -> Result<File, Error> {
    let path = dir.join(".lock");
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| io_error("cannot open", &path, &e))?;
    file.lock()
        .map_err(|e| io_error("cannot lock", &path, &e))?;
    Ok(file)
}

/// Path of the socket of session `name`, without checking that it answers.
pub fn find(name: &str) -> Option<PathBuf> {
    find_in(&candidates(), name)
}

/// Look for the socket of `name` in the trusted directories among `dirs`.
fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    valid_name(name).ok()?;
    dirs.iter()
        .filter(|d| check_dir(d).is_ok())
        .map(|d| d.join(format!("{name}{SOCKET_SUFFIX}")))
        .find(|p| is_socket(p))
}

/// Tell whether `p` itself is a socket.
fn is_socket(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_socket())
}

/// Every session socket with its name, sorted by name.
pub fn all_sockets() -> Vec<(String, PathBuf)> {
    sockets_in(&candidates())
}

/// List the sockets of `dirs`; the first directory wins for a repeated name.
fn sockets_in(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found = BTreeMap::new();
    for dir in dirs.iter().filter(|d| check_dir(d).is_ok()) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if let Some(name) = session_name(&entry.file_name())
                && is_socket(&entry.path())
            {
                found.entry(name).or_insert_with(|| entry.path());
            }
        }
    }
    found.into_iter().collect()
}

/// The session name of a socket file name, if it is a valid one.
fn session_name(file: &std::ffi::OsStr) -> Option<String> {
    let name = file.to_str()?.strip_suffix(SOCKET_SUFFIX)?;
    valid_name(name).ok()?;
    Some(name.to_owned())
}

/// Whether systemd keeps this user's processes after logout; `None` without systemd.
pub fn linger_enabled() -> Option<bool> {
    let user = user_name(rustix::process::geteuid().as_raw());
    linger_in(
        Path::new("/run/systemd/system"),
        Path::new("/var/lib/systemd/linger"),
        user.as_deref(),
    )
}

/// Look for the linger file of `user`, given the systemd marker and linger directories.
fn linger_in(marker: &Path, linger: &Path, user: Option<&str>) -> Option<bool> {
    if !marker.is_dir() {
        return None;
    }
    let plain = |u: &&str| !u.is_empty() && !u.contains('/') && *u != "." && *u != "..";
    Some(user.filter(plain).is_some_and(|u| linger.join(u).exists()))
}

/// Name of the user `uid`, from the password file or else `$USER`.
fn user_name(uid: u32) -> Option<String> {
    fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| name_in_passwd(&passwd, uid))
        .or_else(|| std::env::var("USER").ok())
}

/// Find the login name of `uid` in the text of a password file.
fn name_in_passwd(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id: u32 = fields.nth(1)?.parse().ok()?;
        (id == uid).then(|| name.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    use super::*;

    /// The permission bits of `p`.
    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().mode() & 0o777
    }

    /// Environment values with only a home and a runtime directory.
    fn vars(xdg: &Path, home: &str) -> Vars {
        Vars {
            xdg_runtime: Some(xdg.into()),
            home: Some(home.into()),
            uid: 1000,
            ..Vars::default()
        }
    }

    /// Names follow the documented pattern.
    #[test]
    fn names_are_validated() {
        let longest = "a".repeat(32);
        for good in ["a", "web-1", "A_b", "_x", longest.as_str()] {
            assert!(valid_name(good).is_ok(), "{good}");
        }
        let long = "a".repeat(33);
        for bad in [
            "",
            "-a",
            "a b",
            "a/b",
            "..",
            "a.sock",
            "é",
            "a\n",
            long.as_str(),
        ] {
            assert_eq!(valid_name(bad).unwrap_err().code, Code::Usage, "{bad:?}");
        }
    }

    /// The override is the only candidate, else XDG then state, or `/tmp` for long paths.
    #[test]
    fn candidates_follow_lookup_order() {
        let mut v = vars(Path::new("/run/user/1000"), "/h");
        let expected = ["/run/user/1000/nost", "/h/.local/state/nost/run"];
        assert_eq!(candidates_from(&v), expected.map(PathBuf::from));
        v.home = Some(format!("/{}", "h".repeat(60)).into());
        assert_eq!(candidates_from(&v)[1], Path::new("/tmp/nost-1000"));
        v.nost = Some("/x".into());
        assert_eq!(candidates_from(&v), [PathBuf::from("/x")]);
    }

    /// Under `/run/user`, the runtime directory is only used with linger.
    #[test]
    fn linger_rule_applies_under_run_user() {
        let v = vars(Path::new("/run/user/1000"), "/h");
        let dir = Path::new("/run/user/1000/nost");
        assert!(!usable(dir, &v, false));
        // Elsewhere, only the existence of the directory matters.
        let tmp = tempfile::tempdir().unwrap();
        let v = vars(tmp.path(), "/h");
        assert!(usable(&tmp.path().join("nost"), &v, false));
        let missing = tmp.path().join("gone");
        assert!(!usable(&missing.join("nost"), &vars(&missing, "/h"), true));
    }

    /// Linger is read from the file named after the user, only with systemd.
    #[test]
    fn linger_is_detected_from_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (marker, linger) = (tmp.path(), tmp.path().join("linger"));
        fs::create_dir(&linger).unwrap();
        fs::write(linger.join("ann"), "").unwrap();
        assert_eq!(linger_in(marker, &linger, Some("ann")), Some(true));
        assert_eq!(linger_in(marker, &linger, Some("bob")), Some(false));
        assert_eq!(linger_in(marker, &linger, Some("..")), Some(false));
        assert_eq!(linger_in(&marker.join("none"), &linger, Some("ann")), None);
        let passwd = "root:x:0:0::/root:/bin/sh\nann:x:1000:1000::/h:/bin/sh\n";
        assert_eq!(name_in_passwd(passwd, 1000).as_deref(), Some("ann"));
    }

    /// Created directories are private, and loose modes are tightened.
    #[test]
    fn directories_are_0700() {
        let tmp = tempfile::tempdir().unwrap();
        let v = Vars {
            nost: Some(tmp.path().join("a/b").into()),
            ..Vars::default()
        };
        let dir = create_from(&v, false).unwrap();
        assert_eq!(mode(&dir), 0o700);
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        check_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    /// Symlinks (even with a trailing slash), files and foreign owners are refused.
    #[test]
    fn unsafe_directories_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("link");
        symlink(tmp.path(), &link).unwrap();
        assert!(check_dir(&link).is_err());
        assert!(check_dir(&link.join("")).is_err());
        fs::write(tmp.path().join("file"), "").unwrap();
        assert!(check_dir(&tmp.path().join("file")).is_err());
        let other = rustix::process::geteuid().as_raw() + 1;
        let err = check_owned(tmp.path(), other).unwrap_err();
        assert!(err.msg.contains("another user"));
    }

    /// Only real sockets with valid names are found, the first directory winning.
    #[test]
    fn sockets_are_found_in_lookup_order() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let dirs = [one.path().to_owned(), two.path().to_owned()];
        let _keep = [
            UnixListener::bind(one.path().join("a.sock")).unwrap(),
            UnixListener::bind(two.path().join("a.sock")).unwrap(),
            UnixListener::bind(two.path().join("b.sock")).unwrap(),
        ];
        fs::write(one.path().join("c.sock"), "").unwrap();
        let names = sockets_in(&dirs);
        let expected = [("a", &one), ("b", &two)]
            .map(|(n, d)| (n.to_owned(), d.path().join(format!("{n}.sock"))));
        assert_eq!(names, expected);
        assert_eq!(find_in(&dirs, "b"), Some(two.path().join("b.sock")));
        assert_eq!(find_in(&dirs, "c"), None);
    }

    /// The lock is exclusive until the file is dropped.
    #[test]
    fn lock_is_exclusive() {
        let tmp = tempfile::tempdir().unwrap();
        let held = lock(tmp.path()).unwrap();
        let other = File::open(tmp.path().join(".lock")).unwrap();
        assert!(other.try_lock().is_err());
        drop(held);
        assert!(other.try_lock().is_ok());
    }
}
