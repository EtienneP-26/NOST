//! Limits of a session process: memory, slow clients, bad input and process trees.

mod common;

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use common::{Env, PATIENCE, until};
use nost::proto::{self, Request, WaitCond};
use rustix::process::{Pid, Signal};

/// The only `nost __session` process of this world.
fn session_pid(env: &Env) -> i32 {
    let found: Vec<_> = env
        .processes()
        .into_iter()
        .filter(|(_, line)| line.ends_with(" __session"))
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].0
}

/// A field of `/proc/<pid>/status`, in KiB.
fn memory(pid: i32, field: &str) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = status.lines().find(|l| l.starts_with(field)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn heavy_output_with_nobody_attached_keeps_memory_bounded() {
    let env = Env::new();
    // 500 million bytes in lines of 1000, then a marker.
    let text = "yes \"$(printf '%0999d' 0)\" | head -c 500000000; echo; echo FINISHED; sleep 300";
    env.ok(&["new", "big", "-d", "--", "sh", "-c", text]);
    let pid = session_pid(&env);
    let start = Instant::now();
    // Longer than PATIENCE: each `wait` is short and is repeated.
    loop {
        let run = env.run(&["wait", "big", "--match", "^FINISHED$", "--timeout", "5s"]);
        if run.code == 0 {
            break;
        }
        assert_eq!(run.code, 6, "{}", run.err);
        assert!(start.elapsed() < Duration::from_secs(85), "not finished");
    }
    let (rss, peak) = (memory(pid, "VmRSS:"), memory(pid, "VmHWM:"));
    println!(
        "500 MB in {:?}: VmRSS {rss} KiB, VmHWM {peak} KiB",
        start.elapsed()
    );
    assert!(peak < 100 * 1024, "VmHWM {peak} KiB");
    assert!(rss <= peak);
}

#[test]
fn a_stopped_client_does_not_block_the_program_and_resyncs() {
    let env = Env::new();
    let text = "echo READY; until [ -e go ]; do sleep 0.05; done; \
                seq 1 1000000; touch written; echo LAST-LINE; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", text], 24, 80);
    term.wait_for("READY");
    let client = env
        .processes()
        .into_iter()
        .find(|(_, line)| line.contains("nost new work") && !line.ends_with(" __session"));
    let client = Pid::from_raw(client.expect("no client").0).unwrap();
    rustix::process::kill_process(client, Signal::STOP).unwrap();

    // About 7 MB, far above what is queued for one client.
    std::fs::write(env.home().join("go"), "").unwrap();
    until("the program to write everything", || {
        env.home().join("written").exists().then_some(())
    });
    env.ok(&["wait", "work", "--match", "^LAST-LINE$", "--timeout", "8s"]);
    let peak = memory(session_pid(&env), "VmHWM:");
    assert!(peak < 100 * 1024, "VmHWM {peak} KiB");

    rustix::process::kill_process(client, Signal::CONT).unwrap();
    term.wait_for("LAST-LINE");
    let screen = term.screen();
    let at = screen
        .iter()
        .position(|l| l == "LAST-LINE")
        .expect("not visible");
    assert_eq!(screen[at - 1], "1000000", "{screen:?}");
    // The dropped output is not replayed in full.
    assert!(term.raw().len() < 4 << 20, "{} bytes", term.raw().len());
}

fn connect(env: &Env, name: &str) -> UnixStream {
    let stream = UnixStream::connect(env.runtime().join(format!("{name}.sock"))).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    stream.set_write_timeout(Some(PATIENCE)).unwrap();
    stream
}

/// Read until the session closes the connection.
fn closed(mut stream: UnixStream) -> Vec<u8> {
    let mut got = Vec::new();
    match stream.read_to_end(&mut got) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        Err(e) => panic!("the connection was not closed: {e}"),
    }
    got
}

/// Ask for `Info` and check that an answer comes.
fn answered(stream: UnixStream) {
    let mut stream = stream;
    let frame = proto::encode_json(proto::REQUEST, &Request::Info).unwrap();
    stream.write_all(&frame).unwrap();
    let got = closed(stream);
    assert_eq!(got.first(), Some(&proto::RESPONSE), "{got:?}");
}

#[test]
fn silent_connections_leave_room_and_expire() {
    let env = Env::new();
    env.ok(&["new", "work", "-d", "--", "sleep", "300"]);
    let mut held: Vec<_> = (0..32).map(|_| connect(&env, "work")).collect();
    assert_eq!(env.names(), ["work"]);
    // The oldest one gave its place.
    assert!(closed(held.remove(0)).is_empty());
    let start = Instant::now();
    assert!(closed(held.pop().unwrap()).is_empty());
    assert!(start.elapsed() < Duration::from_secs(8));
    env.ok(&["stop", "work"]);
    assert!(env.names().is_empty());
}

/// A connection that waits for output that never comes.
fn waiting(env: &Env, name: &str) -> UnixStream {
    let mut stream = connect(env, name);
    let request = Request::Wait {
        cond: WaitCond::Match("NEVER".into()),
        timeout_ms: Some(60_000),
    };
    let frame = proto::encode_json(proto::REQUEST, &request).unwrap();
    stream.write_all(&frame).unwrap();
    stream
}

#[test]
fn stop_ends_a_session_whose_places_are_all_taken() {
    let env = Env::new();
    env.ok(&["new", "work", "-d", "--", "sleep", "340"]);
    let _held: Vec<_> = (0..32).map(|_| waiting(&env, "work")).collect();
    // Let the session read the requests; a newcomer replaces only unread ones.
    std::thread::sleep(Duration::from_millis(500));
    assert!(closed(connect(&env, "work")).is_empty());
    env.ok(&["stop", "work"]);
    until("every process to be gone", || {
        env.processes().is_empty().then_some(())
    });
}

#[test]
fn garbage_and_oversize_frames_do_not_kill_the_session() {
    let env = Env::new();
    env.ok(&["new", "work", "-d", "--", "sleep", "300"]);
    let pid = session_pid(&env);
    let header = |ty: u8, len: u32| [&[ty][..], &len.to_le_bytes()].concat();
    let noise: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let bad = [
        b"GET / HTTP/1.1\r\n\r\n".to_vec(),
        noise,
        header(proto::INPUT, u32::MAX),
        header(proto::INPUT, (proto::MAX_INPUT + 1) as u32),
        header(proto::REQUEST, (proto::MAX_FRAME + 1) as u32),
        header(proto::RESIZE, 5),
        header(0x7f, 0),
        proto::encode(proto::REQUEST, b"not json"),
        proto::encode(proto::ATTACH, b"{}"),
    ];
    for bytes in bad {
        let mut stream = connect(&env, "work");
        // The session may close before all is written.
        let _ = stream.write_all(&bytes);
        closed(stream);
    }
    // A frame cut short, then the peer leaves.
    let mut cut = connect(&env, "work");
    cut.write_all(&header(proto::REQUEST, 100)).unwrap();
    drop(cut);

    answered(connect(&env, "work"));
    assert_eq!(session_pid(&env), pid);
    assert_eq!(env.names(), ["work"]);
    assert!(memory(pid, "VmHWM:") < 100 * 1024);
}

#[test]
fn a_nested_session_survives_the_stop_of_the_outer_one() {
    let env = Env::new();
    env.ok(&["new", "outer", "-d"]);
    env.ok(&["send", "outer", "nost new inner -d -- sleep 320", "--full"]);
    let inner = env.process("sleep 320");
    until("both sessions", || {
        (env.names() == ["inner", "outer"]).then_some(())
    });
    env.ok(&["stop", "outer"]);
    assert_eq!(env.names(), ["inner"]);
    assert_eq!(env.process("sleep 320"), inner);
    assert_eq!(session_pid(&env), {
        let status = std::fs::read_to_string(format!("/proc/{inner}/status")).unwrap();
        let parent = status
            .lines()
            .find_map(|l| l.strip_prefix("PPid:"))
            .unwrap();
        parent.trim().parse::<i32>().unwrap()
    });
}

#[test]
fn stop_kills_double_forked_children() {
    let env = Env::new();
    let text = "(sleep 330 &); (setsid sh -c 'sleep 331 & sleep 332 &' &); sleep 333";
    env.ok(&["new", "work", "-d", "--", "sh", "-c", text]);
    for line in ["sleep 330", "sleep 331", "sleep 332", "sleep 333"] {
        env.process(line);
    }
    env.ok(&["stop", "work"]);
    until("every process to be gone", || {
        env.processes().is_empty().then_some(())
    });
}

/// The inodes of all TCP and UDP sockets of the machine.
fn inet_sockets() -> HashSet<String> {
    let tables = ["tcp", "tcp6", "udp", "udp6"];
    let rows = tables
        .iter()
        .filter_map(|t| std::fs::read_to_string(format!("/proc/net/{t}")).ok());
    rows.flat_map(|table| {
        let inode = |row: &str| row.split_whitespace().nth(9).map(str::to_owned);
        table.lines().skip(1).filter_map(inode).collect::<Vec<_>>()
    })
    .collect()
}

/// The inodes of the sockets a process holds.
fn sockets_of(pid: i32) -> Vec<String> {
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten();
    fds.filter_map(|fd| {
        let target = std::fs::read_link(fd.path()).ok()?;
        let name = target.to_str()?.strip_prefix("socket:[")?;
        Some(name.trim_end_matches(']').to_owned())
    })
    .collect()
}

#[test]
fn no_tcp_or_udp_socket_is_ever_opened() {
    // The method finds a socket that does exist.
    let control = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let inet = inet_sockets();
    let own = sockets_of(std::process::id() as i32);
    assert!(own.iter().any(|s| inet.contains(s)));
    drop(control);

    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    let mut waiting = env
        .cmd(&["wait", "work", "--match", "NEVER", "--timeout", "8s"])
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    until("the session, the client and the wait", || {
        let lines: Vec<_> = env.processes().into_iter().map(|(_, l)| l).collect();
        let has = |part: &str| lines.iter().any(|l| l.contains(part));
        (has(" __session") && has("nost new work") && has("nost wait work")).then_some(())
    });
    let mut unix = 0;
    for (pid, line) in env.processes() {
        let sockets = sockets_of(pid);
        unix += sockets.len();
        let inet = inet_sockets();
        assert!(!sockets.iter().any(|s| inet.contains(s)), "{line}");
    }
    assert!(unix > 0, "no socket was seen at all");
    let _ = waiting.kill();
    let _ = waiting.wait();
}

#[test]
fn errors_never_send_escapes_to_the_terminal() {
    let env = Env::new();
    let run = env.run(&["new", "q", "-d", "--dir", "/nope\x1b[31m"]);
    assert_ne!(run.code, 0);
    assert!(run.err.contains("/nope^[[31m"), "{}", run.err);
    assert!(!run.err.contains('\x1b'), "{:?}", run.err);

    let dir = env.home().join(".config/nost");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "\"bad\\u001b[31m\" = 1\n").unwrap();
    let run = env.run(&["list"]);
    assert_ne!(run.code, 0);
    assert!(run.err.contains("bad^[[31m"), "{}", run.err);
    assert!(!run.err.contains('\x1b'), "{:?}", run.err);
    assert!(run.err.lines().count() > 1, "{}", run.err);
    std::fs::remove_file(dir.join("config.toml")).unwrap();
}
