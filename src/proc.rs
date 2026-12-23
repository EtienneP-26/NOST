//! Process tree inspection and termination.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::process::{Pid, PidfdFlags, Signal};

/// Longest command line that is read, in bytes.
const MAX_CMDLINE: u64 = 4096;
/// Most times the tree is killed and scanned again.
const KILL_ROUNDS: usize = 10;
/// Pause between two looks at the tree.
const PAUSE: Duration = Duration::from_millis(20);

/// One process as `/proc` described it.
#[derive(Clone, Copy)]
struct Proc {
    pid: Pid,
    parent: i32,
    zombie: bool,
    /// Start time in clock ticks; with the pid it identifies the process.
    start: u64,
}

/// Every process below `root`, without other sessions and their children.
pub fn descendants(root: Pid) -> Vec<Pid> {
    tree(root).iter().map(|p| p.pid).collect()
}

/// The command line of a process, arguments joined by spaces; empty if unreadable.
pub fn cmdline(pid: Pid) -> String {
    let raw = raw_cmdline(pid);
    let words: Vec<_> = raw
        .split(|&b| b == 0)
        .filter(|word| !word.is_empty())
        .map(String::from_utf8_lossy)
        .collect();
    words.join(" ")
}

/// The working directory of a process, if it may be read.
pub fn cwd(pid: Pid) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{}/cwd", pid.as_raw_nonzero())).ok()
}

/// Stop every descendant of `root` and return those that survived.
///
/// `root` itself and the calling process are never signalled. `reap` is called
/// while waiting so that the caller can collect its ended children.
pub fn kill_tree(root: Pid, grace: Duration, reap: &mut dyn FnMut()) -> Vec<(i32, String)> {
    for p in targets(root) {
        for sig in [Signal::HUP, Signal::CONT, Signal::TERM] {
            signal(&p, sig);
        }
    }
    wait_for_exit(root, grace, reap);
    for _ in 0..KILL_ROUNDS {
        let left = targets(root);
        if left.is_empty() {
            break;
        }
        left.iter().for_each(|p| signal(p, Signal::KILL));
        std::thread::sleep(PAUSE);
        reap();
    }
    survivors(root)
}

/// Wait up to `grace` for the tree to empty.
fn wait_for_exit(root: Pid, grace: Duration, reap: &mut dyn FnMut()) {
    let start = Instant::now();
    loop {
        reap();
        if targets(root).is_empty() || start.elapsed() >= grace {
            return;
        }
        std::thread::sleep(PAUSE);
    }
}

/// Describe the processes that are still alive.
fn survivors(root: Pid) -> Vec<(i32, String)> {
    targets(root)
        .iter()
        .map(|p| (p.pid.as_raw_nonzero().get(), cmdline(p.pid)))
        .collect()
}

/// Descendants that can be signalled: alive and not the caller.
fn targets(root: Pid) -> Vec<Proc> {
    let own = rustix::process::getpid();
    let mut found = tree(root);
    found.retain(|p| !p.zombie && p.pid != own);
    found
}

/// Walk the children of `root` in one snapshot of `/proc`.
fn tree(root: Pid) -> Vec<Proc> {
    let Some(top) = stat(root).filter(|_| !root.is_init()) else {
        return Vec::new();
    };
    let mut children = snapshot();
    let mut found = vec![top];
    let mut next = 0;
    while let Some(parent) = found.get(next).copied() {
        let below = children.remove(&parent.pid.as_raw_nonzero().get());
        // A child older than its parent means the parent's pid was reused.
        found.extend(
            below.into_iter().flatten().filter(|child| {
                child.start >= parent.start && !is_session(&raw_cmdline(child.pid))
            }),
        );
        next += 1;
    }
    found.split_off(1)
}

/// Every process, grouped by parent pid.
fn snapshot() -> HashMap<i32, Vec<Proc>> {
    let mut children: HashMap<i32, Vec<Proc>> = HashMap::new();
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    for entry in entries {
        let pid = entry.file_name().to_str().and_then(|n| n.parse().ok());
        if let Some(p) = pid.and_then(Pid::from_raw).and_then(stat) {
            children.entry(p.parent).or_default().push(p);
        }
    }
    children
}

/// Read `/proc/<pid>/stat`, if the process still exists.
fn stat(pid: Pid) -> Option<Proc> {
    let text = fs::read(format!("/proc/{}/stat", pid.as_raw_nonzero())).ok()?;
    parse_stat(pid, &String::from_utf8_lossy(&text))
}

/// Extract state, parent and start time from a `stat` line.
fn parse_stat(pid: Pid, line: &str) -> Option<Proc> {
    // The command name may contain spaces and parentheses: skip to the last one.
    let mut fields = line.rsplit_once(')')?.1.split_ascii_whitespace();
    let state = fields.next()?;
    let parent = fields.next()?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some(Proc {
        pid,
        parent,
        zombie: state == "Z" || state == "X",
        start,
    })
}

/// The first bytes of `/proc/<pid>/cmdline`.
fn raw_cmdline(pid: Pid) -> Vec<u8> {
    let mut raw = Vec::new();
    if let Ok(file) = File::open(format!("/proc/{}/cmdline", pid.as_raw_nonzero())) {
        // A process that just ended leaves the command line empty.
        let _ = file.take(MAX_CMDLINE).read_to_end(&mut raw);
    }
    raw
}

/// Whether a raw command line is that of a `nost __session` process.
fn is_session(raw: &[u8]) -> bool {
    let mut words = raw.split(|&b| b == 0);
    let program = words.next().map(|w| Path::new(OsStr::from_bytes(w)));
    let name = program.and_then(Path::file_name);
    name == Some(OsStr::new("nost")) && words.next() == Some(b"__session")
}

/// Send `sig` to `p`, unless its pid now belongs to another process.
fn signal(p: &Proc, sig: Signal) {
    // The descriptor pins one process, so the check below cannot go stale.
    let pinned = rustix::process::pidfd_open(p.pid, PidfdFlags::empty());
    if stat(p.pid).is_none_or(|now| now.start != p.start) {
        return;
    }
    // Failures are not lost: whatever stays alive is reported as a survivor.
    let _ = match pinned {
        Ok(fd) => rustix::process::pidfd_send_signal(fd, sig),
        Err(rustix::io::Errno::NOSYS) => rustix::process::kill_process(p.pid, sig),
        Err(e) => Err(e),
    };
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command, Stdio};

    use super::*;

    /// Variable holding the script that the helper process runs.
    const SCRIPT: &str = "NOST_TEST_SCRIPT";

    /// Not a test: a subreaper that runs a script, standing in for a session.
    #[test]
    #[ignore = "helper process of the tree tests"]
    fn subreaper_helper() {
        let (Some(script), own) = (std::env::var_os(SCRIPT), rustix::process::getpid()) else {
            return;
        };
        rustix::process::set_child_subreaper(Some(own)).unwrap();
        let mut shell = Command::new("bash").arg("-c").arg(script).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(30));
        let _ = shell.wait();
    }

    /// A helper whose whole tree is killed when the test ends.
    struct Helper(Child);

    impl Helper {
        /// Run `script` under a new subreaper, in the directory `dir`.
        fn start(script: &str, dir: &Path) -> Self {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "proc::tests::subreaper_helper", "--ignored"])
                .env(SCRIPT, script)
                .current_dir(dir)
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            Helper(child)
        }

        /// The pid of the helper.
        fn pid(&self) -> Pid {
            Pid::from_child(&self.0)
        }

        /// Wait for a descendant whose command line is `line`.
        fn find(&self, line: &str) -> Pid {
            let start = Instant::now();
            loop {
                let mut all = snapshot_below(self.pid()).into_iter();
                if let Some(pid) = all.find(|&pid| cmdline(pid) == line) {
                    return pid;
                }
                assert!(start.elapsed() < Duration::from_secs(10), "no '{line}'");
                std::thread::sleep(PAUSE);
            }
        }
    }

    impl Drop for Helper {
        /// Kill everything below the helper, sessions included, then the helper.
        fn drop(&mut self) {
            for pid in snapshot_below(self.pid()) {
                if let Some(p) = stat(pid) {
                    signal(&p, Signal::KILL);
                }
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// All descendants, including the sessions that `tree` leaves out.
    fn snapshot_below(root: Pid) -> Vec<Pid> {
        let mut children = snapshot();
        let mut found = vec![root];
        let mut next = 0;
        while let Some(parent) = found.get(next) {
            let below = children.remove(&parent.as_raw_nonzero().get());
            found.extend(below.into_iter().flatten().map(|p| p.pid));
            next += 1;
        }
        found.split_off(1)
    }

    /// Whether the process is gone or only waits to be reaped.
    fn dead(pid: Pid) -> bool {
        stat(pid).is_none_or(|p| p.zombie)
    }

    /// Stop the helper's tree and check that nothing is reported.
    fn stop(helper: &Helper) {
        let grace = Duration::from_millis(300);
        assert_eq!(kill_tree(helper.pid(), grace, &mut || {}), Vec::new());
    }

    /// A daemonised child stays in the tree and dies, even if it ignores signals.
    #[test]
    fn detached_double_forked_child_is_killed() {
        let script = "setsid bash -c 'trap \"\" HUP TERM; sleep 31 & ' & wait; sleep 32";
        let helper = Helper::start(script, Path::new("/"));
        let orphan = helper.find("sleep 31");
        let direct = helper.find("sleep 32");
        stop(&helper);
        assert!(dead(orphan) && dead(direct));
        assert!(!dead(helper.pid()), "the root is not signalled");
    }

    /// Another session started from inside keeps running with its children.
    #[test]
    fn nested_session_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("__session"), "sleep 33; :\n").unwrap();
        let script = "bash -c 'exec -a nost bash __session' & sleep 34";
        let helper = Helper::start(script, dir.path());
        let inner = helper.find("sleep 33");
        let session = helper.find("nost __session");
        let other = helper.find("sleep 34");
        stop(&helper);
        assert!(dead(other));
        assert!(!dead(session) && !dead(inner));
    }

    /// A pid that now names another process is not signalled.
    #[test]
    fn reused_pid_is_not_signalled() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let real = stat(Pid::from_child(&child)).unwrap();
        let stale = Proc {
            start: real.start - 1,
            ..real
        };
        signal(&stale, Signal::KILL);
        std::thread::sleep(PAUSE);
        let spared = child.try_wait().unwrap().is_none();
        signal(&real, Signal::KILL);
        let status = child.wait().unwrap();
        assert!(spared && !status.success());
    }

    /// The command name cannot shift the fields that are read.
    #[test]
    fn stat_survives_a_hostile_command_name() {
        let line = "7 (a) R 1 (b) Z 42 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 999 0";
        let p = parse_stat(Pid::from_raw(7).unwrap(), line).unwrap();
        assert_eq!((p.parent, p.zombie, p.start), (42, true, 999));
    }

    /// Only the hidden subcommand of `nost` marks a session.
    #[test]
    fn session_processes_are_recognised() {
        assert!(is_session(b"/usr/bin/nost\0__session\0"));
        assert!(!is_session(b"nost\0list\0"));
        assert!(!is_session(b"vim\0__session\0"));
    }

    /// The command line and directory of a process can be read.
    #[test]
    fn own_process_is_described() {
        let own = rustix::process::getpid();
        assert!(!cmdline(own).is_empty());
        assert_eq!(cwd(own), std::env::current_dir().ok());
    }
}
