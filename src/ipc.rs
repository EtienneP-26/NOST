//! Session sockets: binding on the session side, blocking requests on the client side.

use std::fs::{self, File, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

use crate::error::{Code, Error};
use crate::paths;
use crate::proto::{self, FrameReader, Reply, Request, Response, SessionInfo};

/// Time `list` gives each session to answer.
const INFO_TIMEOUT: Duration = Duration::from_millis(500);

/// Create the socket of `name` in `dir`, mode 0700.
///
/// `lock` is the lock of `dir`, held until this returns.
pub fn bind(dir: &Path, name: &str, lock: &File) -> Result<UnixListener, Error> {
    let path = claim(dir, name, lock)?;
    let listener = UnixListener::bind(&path).map_err(|e| socket_error(name, &e))?;
    fs::set_permissions(&path, Permissions::from_mode(0o700))
        .map_err(|e| socket_error(name, &e))?;
    Ok(listener)
}

/// The socket path `name` may take in `dir`, for a new session or a rename.
///
/// Fails if a session of that name answers in any directory; removes a stale socket in `dir`.
/// `_lock` is the lock of `dir`: [`connect`] would deadlock on it, so use this instead.
pub fn claim(dir: &Path, name: &str, _lock: &File) -> Result<PathBuf, Error> {
    claim_in(&paths::candidates(), dir, name)
}

/// [`claim`] with the other directories to look in.
fn claim_in(others: &[PathBuf], dir: &Path, name: &str) -> Result<PathBuf, Error> {
    paths::valid_name(name)?;
    paths::check_dir(dir)?;
    let path = socket_path(dir, name);
    let trusted = others.iter().filter(|d| paths::check_dir(d).is_ok());
    let taken = trusted
        .map(|d| socket_path(d, name))
        .chain([path.clone()])
        .any(|p| !matches!(dial(&p), Err(e) if is_absent(&e)));
    if taken {
        let msg = format!("session '{name}' already exists");
        return Err(Error::new(Code::Exists, msg).with_hint(format!("nost open {name}")));
    }
    remove_socket(&path).map_err(|e| socket_error(name, &e))?;
    Ok(path)
}

/// Path of the socket of `name` in `dir`.
fn socket_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.sock"))
}

/// Tell whether a failed connection means that nothing listens.
fn is_absent(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused)
}

/// Remove `path` if it is a socket; anything else is left alone.
fn remove_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => fs::remove_file(path),
        Ok(_) => Err(io::Error::other(
            "a file that is not a socket is in the way",
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Connect without ever blocking on a session that stopped accepting.
fn dial(path: &Path) -> io::Result<UnixStream> {
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    let fd = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None)?;
    rustix::net::connect(&fd, &SocketAddrUnix::new(path)?)?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// Require the peer to be our own user, and return its process id.
pub fn check_peer(stream: &UnixStream) -> Result<i32, Error> {
    let cred = rustix::net::sockopt::socket_peercred(stream)
        .map_err(|e| Error::new(Code::Other, format!("cannot identify the peer: {e}")))?;
    check_uid(cred.uid.as_raw(), rustix::process::geteuid().as_raw())?;
    Ok(cred.pid.as_raw_nonzero().get())
}

/// Refuse a peer of another user.
fn check_uid(peer: u32, own: u32) -> Result<(), Error> {
    if peer == own {
        return Ok(());
    }
    let msg = format!("socket peer belongs to user {peer}");
    Err(Error::new(Code::Refused, msg))
}

/// Connect to session `name`, removing its socket if nothing listens any more.
pub fn connect(name: &str) -> Result<UnixStream, Error> {
    connect_in(&paths::candidates(), name)
}

/// [`connect`] in explicit directories.
fn connect_in(dirs: &[PathBuf], name: &str) -> Result<UnixStream, Error> {
    paths::valid_name(name)?;
    for dir in dirs.iter().filter(|d| paths::check_dir(d).is_ok()) {
        if let Some(stream) = connect_at(dir, name)? {
            check_peer(&stream)?;
            return Ok(stream);
        }
    }
    let msg = format!("no session named '{name}'");
    Err(Error::new(Code::NotFound, msg).with_hint("nost list"))
}

/// Connect to the socket of `name` in `dir`; `None` if there is no live one.
fn connect_at(dir: &Path, name: &str) -> Result<Option<UnixStream>, Error> {
    let path = socket_path(dir, name);
    match dial(&path) {
        Ok(stream) => Ok(Some(stream)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => retry_locked(dir, name),
        Err(e) => Err(socket_error(name, &e)),
    }
}

/// Try again under the lock, so a starting session is not mistaken for a dead one.
fn retry_locked(dir: &Path, name: &str) -> Result<Option<UnixStream>, Error> {
    let _lock = paths::lock(dir)?;
    let path = socket_path(dir, name);
    match dial(&path) {
        Ok(stream) => Ok(Some(stream)),
        Err(e) if is_absent(&e) => {
            // A file that is not a socket is not ours to remove.
            let _ = remove_socket(&path);
            Ok(None)
        }
        Err(e) => Err(socket_error(name, &e)),
    }
}

/// Describe a failed socket operation; a full or silent session is a timeout.
fn socket_error(name: &str, e: &io::Error) -> Error {
    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
        let msg = format!("session '{name}' does not answer");
        return Error::new(Code::Timeout, msg).with_hint(format!("nost stop {name}"));
    }
    Error::new(Code::Other, format!("session '{name}': {e}"))
}

/// Send one request to session `name` and wait for its reply, at most `timeout`.
pub fn request(name: &str, r: &Request, timeout: Option<Duration>) -> Result<Reply, Error> {
    let stream = connect(name)?;
    exchange(stream, name, r, timeout)
}

/// Write the request and read the single response.
fn exchange(
    mut stream: UnixStream,
    name: &str,
    r: &Request,
    timeout: Option<Duration>,
) -> Result<Reply, Error> {
    let frame = proto::encode_json(proto::REQUEST, r)?;
    let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
    stream
        .set_write_timeout(timeout.filter(|t| !t.is_zero()))
        .and_then(|()| stream.write_all(&frame))
        .map_err(|e| socket_error(name, &e))?;
    read_response(&mut stream, name, deadline)?.into_result()
}

/// Read frames until the response arrives or the deadline passes.
fn read_response(
    stream: &mut UnixStream,
    name: &str,
    deadline: Option<Instant>,
) -> Result<Response, Error> {
    let mut reader = FrameReader::default();
    let mut chunk = [0; 8192];
    loop {
        if let Some((ty, payload)) = reader.next()? {
            return parse_response(ty, &payload, name);
        }
        let n = read_before(stream, &mut chunk, deadline).map_err(|e| socket_error(name, &e))?;
        if n == 0 {
            let msg = format!("session '{name}' closed the connection");
            return Err(Error::new(Code::Other, msg));
        }
        reader.push(&chunk[..n]);
    }
}

/// One read that gives up at `deadline`.
fn read_before(
    stream: &mut UnixStream,
    buf: &mut [u8],
    deadline: Option<Instant>,
) -> io::Result<usize> {
    loop {
        if let Some(end) = deadline {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            stream.set_read_timeout(Some(left))?;
        }
        match stream.read(buf) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            done => return done,
        }
    }
}

/// Decode the frame that answers a request.
fn parse_response(ty: u8, payload: &[u8], name: &str) -> Result<Response, Error> {
    let parsed = (ty == proto::RESPONSE).then(|| proto::decode_json(payload));
    match parsed {
        Some(Ok(response)) => Ok(response),
        _ => {
            let msg = format!("session '{name}' sent an answer this version does not know");
            Err(Error::new(Code::Version, msg))
        }
    }
}

/// Every live session, sorted by name; those that do not answer are reported on stderr.
pub fn list() -> Vec<SessionInfo> {
    paths::all_sockets()
        .into_iter()
        .filter_map(|(name, _)| report(info(&name, connect(&name))))
        .collect()
}

/// Ask a connected session to describe itself.
fn info(name: &str, stream: Result<UnixStream, Error>) -> Result<SessionInfo, Error> {
    match exchange(stream?, name, &Request::Info, Some(INFO_TIMEOUT))? {
        Reply::Info(info) => Ok(info),
        _ => Err(Error::new(
            Code::Version,
            format!("session '{name}' sent no description"),
        )),
    }
}

/// Keep a description; warn about a failure other than a session that is gone.
fn report(result: Result<SessionInfo, Error>) -> Option<SessionInfo> {
    match result {
        Ok(info) => Some(info),
        Err(e) if e.code == Code::NotFound => None,
        Err(e) => {
            eprintln!("warning: {}", crate::seq::printable(&e.msg));
            None
        }
    }
}

/// The session this process runs in, found by `$NOST_ID`.
pub fn current() -> Option<SessionInfo> {
    let id = std::env::var("NOST_ID").ok().filter(|id| !id.is_empty())?;
    list().into_iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use std::thread::{self, JoinHandle};

    use super::*;
    use crate::proto::{State, VERSION};

    /// A private directory and the list that holds only it.
    fn runtime() -> (tempfile::TempDir, [PathBuf; 1]) {
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), Permissions::from_mode(0o700)).unwrap();
        let dirs = [tmp.path().to_owned()];
        (tmp, dirs)
    }

    /// Bind `name` as a session would.
    fn serve(dir: &Path, name: &str) -> UnixListener {
        let lock = paths::lock(dir).unwrap();
        bind(dir, name, &lock).unwrap()
    }

    /// Answer the next connection with `bytes` once its request has arrived.
    fn answer(listener: UnixListener, bytes: Vec<u8>) -> JoinHandle<()> {
        thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            check_peer(&peer).unwrap();
            let mut buf = [0; 1024];
            assert!(peer.read(&mut buf).unwrap() > 0);
            peer.write_all(&bytes).unwrap();
        })
    }

    /// The socket is private and a live name cannot be taken again.
    #[test]
    fn socket_is_0700_and_unique() {
        let (tmp, dirs) = runtime();
        let _live = serve(tmp.path(), "a");
        let mode = fs::metadata(tmp.path().join("a.sock"))
            .unwrap()
            .permissions();
        assert_eq!(mode.mode() & 0o777, 0o700);
        let (other, _) = runtime();
        let err = claim_in(&dirs, other.path(), "a").unwrap_err();
        assert_eq!(err.code, Code::Exists);
        let err = claim_in(&dirs, tmp.path(), "a").unwrap_err();
        assert_eq!(err.code, Code::Exists);
        assert!(claim_in(&dirs, tmp.path(), "../a").is_err());
    }

    /// A dead socket is removed, a live one and a plain file are kept.
    #[test]
    fn stale_sockets_are_removed() {
        let (tmp, dirs) = runtime();
        let live = serve(tmp.path(), "live");
        drop(serve(tmp.path(), "dead"));
        fs::write(tmp.path().join("file.sock"), "").unwrap();
        for name in ["dead", "file", "none"] {
            let err = connect_in(&dirs, name).unwrap_err();
            assert_eq!(err.code, Code::NotFound, "{name}");
        }
        assert!(!tmp.path().join("dead.sock").exists());
        assert!(tmp.path().join("file.sock").exists());
        connect_in(&dirs, "live").unwrap();
        assert!(tmp.path().join("live.sock").exists());
        drop(live);
        drop(serve(tmp.path(), "live"));
        drop(serve(tmp.path(), "live"));
    }

    /// A stale socket does not hide a live one in a later directory.
    #[test]
    fn stale_socket_does_not_shadow() {
        let (one, _) = runtime();
        let (two, _) = runtime();
        drop(serve(one.path(), "a"));
        let _live = serve(two.path(), "a");
        let dirs = [one.path().to_owned(), two.path().to_owned()];
        connect_in(&dirs, "a").unwrap();
        assert!(!one.path().join("a.sock").exists());
    }

    /// Only our own user is accepted.
    #[test]
    fn peer_uid_is_checked() {
        let (a, _b) = UnixStream::pair().unwrap();
        let pid = check_peer(&a).unwrap();
        assert_eq!(pid as u32, std::process::id());
        assert_eq!(check_uid(1, 2).unwrap_err().code, Code::Refused);
    }

    /// A request gets its reply, and a session error comes back as an error.
    #[test]
    fn request_returns_the_response() {
        let (tmp, dirs) = runtime();
        let listener = serve(tmp.path(), "a");
        let bytes = proto::encode_json(proto::RESPONSE, &Response::Ok(Reply::Info(sample())));
        let server = answer(listener, bytes.unwrap());
        let got = info("a", connect_in(&dirs, "a")).unwrap();
        assert_eq!(got, sample());
        server.join().unwrap();

        let listener = serve(tmp.path(), "b");
        let failure = Response::from(proto::version_error(1, "b"));
        let server = answer(
            listener,
            proto::encode_json(proto::RESPONSE, &failure).unwrap(),
        );
        let err = info("b", connect_in(&dirs, "b")).unwrap_err();
        assert_eq!(err.code, Code::Version);
        server.join().unwrap();
    }

    /// Silence, garbage and a closed connection are errors, not hangs.
    #[test]
    fn bad_sessions_are_errors() {
        let (tmp, dirs) = runtime();
        let _silent = serve(tmp.path(), "s");
        let stream = connect_in(&dirs, "s").unwrap();
        let wait = Some(Duration::from_millis(50));
        let err = exchange(stream, "s", &Request::Info, wait).unwrap_err();
        assert_eq!(err.code, Code::Timeout);
        for (name, bytes, code) in [
            ("junk", vec![0xff; 16], Code::Other),
            ("odd", proto::encode(proto::RESPONSE, b"{}"), Code::Version),
            ("shut", Vec::new(), Code::Other),
        ] {
            let server = answer(serve(tmp.path(), name), bytes);
            let err = info(name, connect_in(&dirs, name)).unwrap_err();
            assert_eq!(err.code, code, "{name}");
            server.join().unwrap();
        }
    }

    /// A session description.
    fn sample() -> SessionInfo {
        SessionInfo {
            proto: VERSION,
            version: "0.1.0".into(),
            id: "0".into(),
            name: "a".into(),
            group: None,
            pid: 1,
            child_pid: 2,
            tty: "/dev/pts/0".into(),
            state: State::Idle,
            reason: None,
            state_since: 0,
            created: 0,
            last_activity: 0,
            dir: "/".into(),
            command: "sh".into(),
            foreground: None,
            exit_code: None,
            exit_signal: None,
            clients: 0,
            rows: 24,
            cols: 80,
        }
    }
}
