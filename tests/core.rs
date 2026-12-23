//! Acceptance tests of the core commands, on the built binary and real terminals.

mod common;

use std::os::unix::fs::PermissionsExt;

use common::{Env, until};

/// The prefix key, `ctrl-\`, then `d`.
const DETACH_KEYS: &[u8] = b"\x1cd";

/// Wait until session `name` has `clients` terminals attached.
fn wait_clients(env: &Env, name: &str, clients: u64) {
    until("the number of clients", || {
        let sessions = env.sessions();
        let found = sessions.iter().find(|s| s["name"] == name)?;
        (found["clients"] == clients).then_some(())
    });
}

#[test]
fn long_process_survives_kill_9_of_the_client() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    term.send(b"sleep 300\r");
    let sleeper = env.process("sleep 300");
    term.kill9();
    wait_clients(&env, "work", 0);
    assert_eq!(env.process("sleep 300"), sleeper);

    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("sleep 300");
    again.send(b"\x03");
    again.send(b"echo BA''CK\r");
    again.wait_for("BACK");
}

#[test]
fn output_produced_while_detached_is_visible_after_reopening() {
    let env = Env::new();
    let script = "echo READY; until [ -e go ]; do sleep 0.05; done; \
                  seq 1000 1200; echo WHILE-AWAY; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    term.wait_for("READY");
    term.send(DETACH_KEYS);
    assert_eq!(term.wait_exit(), 0);

    std::fs::write(env.home().join("go"), "").unwrap();
    env.ok(&["wait", "work", "--match", "WHILE-AWAY", "--timeout", "5s"]);

    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("WHILE-AWAY");
    let history = again.history();
    for line in ["READY", "1000", "1100", "1200"] {
        assert_eq!(
            history.iter().filter(|l| *l == line).count(),
            1,
            "{line} in {history:?}"
        );
    }
}

#[test]
fn stop_leaves_no_process_and_no_socket() {
    let env = Env::new();
    let script = "setsid sleep 301 & sleep 302 & wait";
    env.ok(&["new", "work", "-d", "--", "sh", "-c", script]);
    env.process("sleep 301");
    env.process("sleep 302");
    let socket = env.runtime().join("work.sock");
    assert!(socket.exists());

    env.ok(&["stop", "work"]);
    assert!(!socket.exists());
    until("every process to be gone", || {
        env.processes().is_empty().then_some(())
    });
    assert!(env.names().is_empty());
}

#[test]
fn stop_group_stops_only_the_group() {
    let env = Env::new();
    for (name, line) in [("a", "311"), ("b", "312")] {
        env.ok(&["new", name, "-d", "--group", "ci", "--", "sleep", line]);
    }
    env.ok(&["new", "c", "-d", "--", "sleep", "313"]);
    env.process("sleep 311");
    let kept = env.process("sleep 313");

    env.ok(&["stop", "--group", "ci"]);
    assert_eq!(env.names(), ["c"]);
    assert_eq!(env.process("sleep 313"), kept);
    until("the group to be gone", || {
        let left = env.processes();
        let gone = !left
            .iter()
            .any(|(_, l)| l == "sleep 311" || l == "sleep 312");
        gone.then_some(())
    });

    let none = env.run(&["stop", "--group", "ci"]);
    assert_eq!(none.code, 3, "{}", none.err);
}

#[test]
fn existing_name_exits_4_with_a_hint() {
    let env = Env::new();
    env.ok(&["new", "work", "-d"]);
    let again = env.run(&["new", "work", "-d"]);
    assert_eq!(again.code, 4, "{}", again.err);
    assert!(again.err.contains("work"), "{}", again.err);
    assert!(again.err.contains("hint:"), "{}", again.err);
    assert_eq!(env.names(), ["work"]);
}

#[test]
fn rename_moves_the_session_to_the_new_name() {
    let env = Env::new();
    env.ok(&["new", "work", "-d"]);
    env.ok(&["new", "other", "-d"]);
    env.ok(&["rename", "work", "api"]);
    assert_eq!(env.names(), ["api", "other"]);
    assert!(!env.runtime().join("work.sock").exists());
    assert_eq!(env.run(&["read", "work"]).code, 3);
    assert_eq!(env.run(&["rename", "api", "other"]).code, 4);
    assert_eq!(env.run(&["rename", "api", "a/b"]).code, 2);
    assert_eq!(env.run(&["rename", "nope", "x"]).code, 3);

    let mut term = env.attach(&["open", "api"], 24, 80);
    term.wait_for("$");
    term.send(b"echo IN''SIDE\r");
    term.wait_for("INSIDE");
}

#[test]
fn detach_by_key_keeps_the_session() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    term.send(DETACH_KEYS);
    assert_eq!(term.wait_exit(), 0);
    assert_eq!(env.names(), ["work"]);
    wait_clients(&env, "work", 0);
}

#[test]
fn detach_by_command_keeps_the_session() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    term.send(b"nost detach\r");
    assert_eq!(term.wait_exit(), 0);
    assert_eq!(env.names(), ["work"]);
    wait_clients(&env, "work", 0);
}

#[test]
fn exit_codes_follow_the_contract() {
    let env = Env::new();
    let check = |args: &[&str], code: i32| {
        let run = env.run(args);
        assert_eq!(run.code, code, "nost {args:?}: {}{}", run.out, run.err);
    };
    check(&["--version"], 0);
    check(&["list"], 0);
    // Usage.
    check(&[], 2);
    check(&["frobnicate"], 2);
    check(&["new"], 2);
    check(&["new", ""], 2);
    check(&["new", "a b", "-d"], 2);
    check(&["new", "x", "-d", "--dir", "/nonexistent"], 2);
    check(&["stop"], 2);
    check(&["read", "x", "--lines", "0"], 2);
    check(&["wait", "x", "--idle", "soon"], 2);
    // Not found.
    check(&["stop", "nope"], 3);
    check(&["read", "nope"], 3);
    // Not possible without a terminal or outside a session.
    check(&["new", "x"], 9);
    check(&["detach"], 9);
    assert!(env.names().is_empty());

    env.ok(&["new", "work", "-d", "--", "sleep", "300"]);
    check(&["open", "work"], 9);
    check(
        &["wait", "work", "--state", "done", "--timeout", "200ms"],
        6,
    );

    let mut term = env.attach(&["open", "nope"], 24, 80);
    assert_eq!(term.wait_exit(), 3);
}

#[test]
fn directory_and_socket_are_private() {
    let env = Env::new();
    env.ok(&["new", "work", "-d"]);
    for path in [env.runtime(), env.runtime().join("work.sock")] {
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}: {mode:o}", path.display());
    }
}

#[test]
fn ended_session_stays_readable() {
    let env = Env::new();
    let script = "echo LAST-WORDS; exit 3";
    env.ok(&["new", "work", "-d", "--", "sh", "-c", script]);
    env.ok(&["wait", "work", "--state", "failed", "--timeout", "5s"]);
    assert!(env.ok(&["read", "work"]).contains("LAST-WORDS"));
    let session = &env.sessions()[0];
    assert_eq!(session["state"], "failed");
    assert_eq!(session["exit_code"], 3);

    let mut term = env.attach(&["open", "work"], 24, 80);
    term.wait_for("LAST-WORDS");
    term.send(DETACH_KEYS);
    term.wait_exit();
    assert_eq!(env.names(), ["work"]);
    env.ok(&["stop", "work"]);
    assert!(env.names().is_empty());
}

/// The terminal drops what is typed right around ctrl-c, so the session spaces it.
#[test]
fn text_sent_right_after_ctrl_c_is_intact() {
    let env = Env::new();
    env.ok(&["new", "work", "-d"]);
    env.ok(&["wait", "work", "--state", "idle", "--timeout", "5s"]);
    for i in 0..5 {
        env.ok(&["send", "work", "echo one\necho two"]);
        env.ok(&["send", "work", "--key", "ctrl-c"]);
        env.ok(&["send", "work", &format!("echo in''tact-{i}")]);
        let text = format!("^intact-{i}");
        env.ok(&["wait", "work", "--match", &text, "--timeout", "5s"]);
    }
}

/// Leaving says where the user is and how to come back.
#[test]
fn leaving_a_session_says_how_to_come_back() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    term.send(b"\x1cd");
    term.wait_for("detached from 'work'; come back with: nost open work");
    assert_eq!(term.wait_exit(), 0);

    let mut again = env.attach(&["open", "work"], 24, 80);
    wait_clients(&env, "work", 1);
    again.send(b"exit\r");
    again.wait_for("session 'work' has ended; remove it with: nost stop work");
    assert_eq!(again.wait_exit(), 0);
}
