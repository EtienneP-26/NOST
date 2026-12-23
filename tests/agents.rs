//! Acceptance tests of the agent commands: states, handoff, `send`, `read` and `wait`.

mod common;

use std::path::Path;

use common::{Env, Run, until};
use serde_json::Value;

/// Run a command and check its exit code.
fn exit(env: &Env, args: &[&str], code: i32) -> Run {
    let run = env.run(args);
    assert_eq!(run.code, code, "nost {args:?}: {}{}", run.out, run.err);
    run
}

/// The entry of session `name` in `list --json`.
fn info(env: &Env, name: &str) -> Value {
    let found = env.sessions().into_iter().find(|s| s["name"] == name);
    found.unwrap_or_else(|| panic!("no session {name}"))
}

/// Wait for a state, and return the reason that `list --json` gives.
fn reach(env: &Env, name: &str, state: &str) -> Value {
    env.ok(&["wait", name, "--state", state, "--timeout", "8s"]);
    let session = info(env, name);
    assert_eq!(session["state"], state, "{session}");
    session["reason"].clone()
}

/// A detached session running a script.
fn script(env: &Env, name: &str, shell: &str, text: &str) {
    env.ok(&["new", name, "-d", "--", shell, "-c", text]);
}

/// A detached shell session, at its prompt.
fn shell(env: &Env, name: &str) {
    env.ok(&["new", name, "-d"]);
    reach(env, name, "idle");
}

fn matching(env: &Env, name: &str, pattern: &str) {
    env.ok(&["wait", name, "--match", pattern, "--timeout", "8s"]);
}

/// The policy of the project at HOME.
fn policy(env: &Env, table: &str) {
    std::fs::write(
        env.home().join(".nost.toml"),
        format!("[policy]\n{table}\n"),
    )
    .unwrap();
}

#[test]
fn a_program_reading_with_echo_off_is_waiting_for_a_password() {
    let env = Env::new();
    script(&env, "pw", "bash", "read -s x");
    assert_eq!(reach(&env, "pw", "waiting"), "password prompt");
}

#[test]
fn a_yes_no_question_is_waiting_with_the_question() {
    let env = Env::new();
    script(&env, "q", "bash", "printf 'Install it [Y/n] '; read x");
    assert_eq!(reach(&env, "q", "waiting"), "prompt: Install it [Y/n]");
}

#[test]
fn a_pending_handoff_is_waiting() {
    let env = Env::new();
    env.ok(&["handoff", "h", "--limited", "sleep 300"]);
    assert_eq!(reach(&env, "h", "waiting"), "handoff");
}

#[test]
fn an_idle_prompt_is_never_waiting() {
    let env = Env::new();
    shell(&env, "work");
    assert_eq!(info(&env, "work")["reason"], Value::Null);
    // A question that was only printed, then the prompt again.
    env.ok(&["send", "work", "echo 'Continue? [Y/n]'", "--limited"]);
    reach(&env, "work", "idle");
    let args = ["wait", "work", "--state", "waiting", "--timeout", "2s"];
    let run = exit(&env, &args, 6);
    assert!(run.err.contains("(idle)"), "{}", run.err);
}

#[test]
fn working_done_and_failed() {
    let env = Env::new();
    shell(&env, "work");
    env.ok(&["send", "work", "sleep 300", "--limited"]);
    env.process("sleep 300");
    assert_eq!(info(&env, "work")["state"], "working");
    // Quiet for longer than the idle delay is still working.
    env.ok(&["wait", "work", "--idle", "1500ms", "--timeout", "8s"]);
    assert_eq!(info(&env, "work")["state"], "working");

    script(&env, "good", "sh", "exit 0");
    script(&env, "bad", "sh", "exit 2");
    script(&env, "killed", "sh", "kill -TERM $$");
    assert_eq!(reach(&env, "good", "done"), "exit 0");
    assert_eq!(reach(&env, "bad", "failed"), "exit 2");
    assert_eq!(reach(&env, "killed", "failed"), "signal 15");
}

/// Whether any regular file below `dir` holds `word`.
fn holding(dir: &Path, word: &str, found: &mut Vec<String>, seen: &mut usize) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            holding(&entry.path(), word, found, seen);
        } else if kind.is_file() {
            *seen += 1;
            let bytes = std::fs::read(entry.path()).unwrap();
            if bytes.windows(word.len()).any(|w| w == word.as_bytes()) {
                found.push(entry.path().display().to_string());
            }
        }
    }
}

#[test]
fn handoff_cycle_never_shows_the_typed_word() {
    let env = Env::new();
    let word = "throwaway-Zq7vK";
    let command = "stty -echo; printf 'Password: '; read x; stty echo; echo; echo $x | wc -c";
    let message = env.ok(&[
        "handoff",
        "h",
        "--limited",
        "--note",
        "type a word",
        command,
    ]);
    assert!(message.contains("nost open h"), "{message}");
    assert_eq!(reach(&env, "h", "waiting"), "handoff");
    exit(&env, &["send", "h", "nope", "--limited"], 5);

    let mut term = env.attach(&["open", "h"], 24, 80);
    term.wait_for("type a word");
    term.wait_for("Password:");
    term.send(format!("{word}\r").as_bytes());
    term.wait_for("16");
    assert_eq!(reach(&env, "h", "done"), "exit 0");

    assert!(!String::from_utf8_lossy(term.raw()).contains(word));
    for args in [
        &["read", "h"][..],
        &["read", "h", "--json"],
        &["read", "h", "--screen"],
        &["list", "--json"],
        &["list"],
    ] {
        let out = env.ok(args);
        assert!(!out.contains(word), "{args:?}: {out}");
    }
    assert!(lines(&env.ok(&["read", "h"])).contains(&"16"));
    let (mut found, mut seen) = (Vec::new(), 0);
    holding(&env.home(), word, &mut found, &mut seen);
    holding(&env.runtime(), word, &mut found, &mut seen);
    assert!(seen > 0);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn prefill_is_typed_and_waits_for_the_human() {
    let env = Env::new();
    env.ok(&[
        "handoff",
        "p",
        "--limited",
        "--prefill",
        "echo pre''filled-ran",
    ]);
    matching(&env, "p", r"\$ echo pre''filled-ran");
    assert_eq!(reach(&env, "p", "waiting"), "handoff");
    assert!(!env.ok(&["read", "p"]).contains("prefilled-ran"));
    exit(&env, &["send", "p", "--key", "enter", "--limited"], 5);

    let mut term = env.attach(&["open", "p"], 24, 80);
    term.wait_for("echo pre''filled-ran");
    term.send(b"\r");
    term.wait_for("prefilled-ran");
    reach(&env, "p", "idle");
}

#[test]
fn limited_send_is_accepted_or_refused_as_a_whole() {
    let env = Env::new();
    policy(&env, "deny = [\"echo forbidden\"]");
    shell(&env, "work");
    env.ok(&["send", "work", "echo al''lowed", "--limited"]);
    matching(&env, "work", "^allowed$");
    reach(&env, "work", "idle");

    let run = exit(&env, &["send", "work", "echo forbidden", "--limited"], 5);
    assert!(run.err.contains("echo forbidden"), "{}", run.err);
    // The default mode is limited.
    exit(&env, &["send", "work", "echo forbidden"], 5);
    assert!(!env.ok(&["read", "work"]).contains("forbidden"));

    // Split over two sends.
    env.ok(&["send", "work", "echo for", "--no-enter", "--limited"]);
    exit(&env, &["send", "work", "bidden", "--limited"], 5);
    env.ok(&["send", "work", "--key", "ctrl-u", "--limited"]);
    env.ok(&["send", "work", "echo af''ter", "--limited"]);
    matching(&env, "work", "^after$");
    assert!(!env.ok(&["read", "work"]).contains("forbidden"));

    exit(&env, &["handoff", "no", "--limited", "echo forbidden"], 5);
    assert_eq!(env.names(), ["work"]);
}

#[test]
fn full_is_refused_when_the_policy_turns_it_off() {
    let env = Env::new();
    policy(&env, "allow_full_from_agents = false");
    shell(&env, "work");
    let run = exit(&env, &["send", "work", "echo never-typed", "--full"], 5);
    assert!(run.err.contains("allow_full_from_agents"), "{}", run.err);
    assert!(!env.ok(&["read", "work"]).contains("never-typed"));
    exit(&env, &["handoff", "h", "--full", "true"], 5);
    assert_eq!(env.names(), ["work"]);
}

#[test]
fn send_reports_usage_and_missing_sessions() {
    let env = Env::new();
    shell(&env, "work");
    exit(&env, &["send", "work"], 2);
    exit(&env, &["send", "work", "--key", "nokey"], 2);
    exit(&env, &["send", "work", "--stdin"], 2);
    exit(&env, &["send", "work", "x", "--full", "--limited"], 2);
    exit(&env, &["send", "nope", "x"], 3);
    script(&env, "ended", "sh", "exit 0");
    reach(&env, "ended", "done");
    exit(&env, &["send", "ended", "x", "--limited"], 7);
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

#[test]
fn read_variants() {
    let env = Env::new();
    script(&env, "n", "sh", "seq 1 200; sleep 300");
    matching(&env, "n", "^200$");
    let numbers = |from: u32| (from..=200).map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(lines(&env.ok(&["read", "n"])), numbers(151));
    assert_eq!(lines(&env.ok(&["read", "n", "--lines", "3"])), numbers(198));
    assert_eq!(
        lines(&env.ok(&["read", "n", "--lines", "10000"])),
        numbers(1)
    );
    // A detached session is 24 rows high; the cursor is on the empty last one.
    assert_eq!(lines(&env.ok(&["read", "n", "--screen"])), numbers(178));
    let json: Value = serde_json::from_str(&env.ok(&["read", "n", "--json"])).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["name"], "n");
    assert_eq!(json["alternate_screen"], false);
    assert_eq!(json["lines"].as_array().unwrap().len(), 50);
    assert!(json["state"].is_string());
    exit(&env, &["read", "n", "--lines", "10001"], 2);
    exit(&env, &["read", "n", "--screen", "--since-last"], 2);
    exit(&env, &["read", "nope"], 3);

    script(&env, "empty", "sh", "sleep 300");
    assert_eq!(env.ok(&["read", "empty"]), "");

    script(
        &env,
        "full",
        "sh",
        "echo BEFORE; printf '\\033[?1049hINSIDE'; sleep 300",
    );
    matching(&env, "full", "INSIDE");
    let json: Value = serde_json::from_str(&env.ok(&["read", "full", "--json"])).unwrap();
    assert_eq!(json["alternate_screen"], true);
    let text = json["lines"].to_string();
    assert!(
        text.contains("INSIDE") && !text.contains("BEFORE"),
        "{text}"
    );
}

#[test]
fn read_since_last_gives_only_what_is_new() {
    let env = Env::new();
    shell(&env, "work");
    env.ok(&["send", "work", "echo fi''rst", "--limited"]);
    matching(&env, "work", "^first$");
    reach(&env, "work", "idle");
    let before = env.ok(&["read", "work", "--since-last"]);
    assert!(lines(&before).contains(&"first"), "{before}");

    env.ok(&["send", "work", "echo sec''ond", "--limited"]);
    matching(&env, "work", "^second$");
    reach(&env, "work", "idle");
    let after = env.ok(&["read", "work", "--since-last"]);
    assert!(lines(&after).contains(&"second"), "{after}");
    assert!(!lines(&after).contains(&"first"), "{after}");
}

#[test]
fn wait_exit_codes() {
    let env = Env::new();
    let gate = "echo READY; until [ -e go ]; do sleep 0.05; done";
    script(&env, "w", "sh", gate);
    let run = exit(
        &env,
        &["wait", "w", "--match", "READY", "--timeout", "8s"],
        0,
    );
    assert!(run.out.starts_with("working"), "{}", run.out);
    exit(
        &env,
        &["wait", "w", "--match", "NEVER", "--timeout", "200ms"],
        6,
    );
    exit(
        &env,
        &["wait", "w", "--state", "done,failed", "--timeout", "0"],
        6,
    );

    // The session ends while the wait is pending.
    let pending = env
        .cmd(&["wait", "w", "--match", "NEVER", "--timeout", "8s"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut pending = pending;
    std::fs::write(env.home().join("go"), "").unwrap();
    let status = until("the wait to end", || pending.try_wait().unwrap());
    assert_eq!(status.code(), Some(7));
    // And when it had already ended.
    exit(
        &env,
        &["wait", "w", "--state", "waiting", "--timeout", "8s"],
        7,
    );
    exit(
        &env,
        &["wait", "w", "--state", "done", "--timeout", "8s"],
        0,
    );

    exit(&env, &["wait", "w"], 2);
    exit(&env, &["wait", "w", "--idle", "1s", "--match", "x"], 2);
    exit(&env, &["wait", "w", "--match", "("], 2);
    exit(&env, &["wait", "w", "--state", "asleep"], 2);
    exit(&env, &["wait", "nope", "--idle", "1s"], 3);
}

#[test]
fn list_json_of_real_sessions_matches_the_schema() {
    let env = Env::new();
    let schema = serde_json::from_str(include_str!("../docs/schemas/list.v1.json")).unwrap();
    let schema = jsonschema::validator_for(&schema).unwrap();
    let check = || {
        let document: Value = serde_json::from_str(&env.ok(&["list", "--json"])).unwrap();
        let errors: Vec<_> = schema
            .iter_errors(&document)
            .map(|e| e.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?} in {document}");
        document
    };
    assert_eq!(check()["sessions"].as_array().unwrap().len(), 0);

    env.ok(&["new", "sh", "-d", "--group", "ci"]);
    script(&env, "run", "sh", "sleep 300");
    script(&env, "done", "sh", "exit 0");
    script(&env, "failed", "sh", "exit 2");
    script(&env, "signal", "sh", "kill -TERM $$");
    env.ok(&["handoff", "hand", "--limited", "sleep 300"]);
    reach(&env, "sh", "idle");
    reach(&env, "done", "done");
    reach(&env, "failed", "failed");
    reach(&env, "signal", "failed");
    assert_eq!(check()["sessions"].as_array().unwrap().len(), 6);
}

#[test]
fn agent_guide_is_the_documentation() {
    let env = Env::new();
    assert_eq!(
        env.ok(&["agent-guide"]),
        include_str!("../docs/for-agents.md")
    );
}

/// Wait until the session stops waiting, then check that it stays so.
fn answered(env: &Env, name: &str) {
    reach(env, name, "working");
    let args = ["wait", name, "--state", "waiting", "--timeout", "2s"];
    exit(env, &args, 6);
}

#[test]
fn an_answered_password_prompt_is_not_waiting() {
    let env = Env::new();
    let text = "stty -echo; printf 'Password: '; read x; stty echo; echo; sleep 30";
    script(&env, "pw", "bash", text);
    assert_eq!(reach(&env, "pw", "waiting"), "password prompt");
    env.ok(&["send", "pw", "word", "--full"]);
    answered(&env, "pw");
}

#[test]
fn an_answered_screen_prompt_is_not_waiting_until_a_new_one() {
    let env = Env::new();
    let ask = "printf 'Press enter to continue'; read x";
    let text = format!("{ask}; sleep 3; echo; {ask}; sleep 30");
    script(&env, "go", "bash", &text);
    reach(&env, "go", "waiting");
    env.ok(&["send", "go", "--key", "enter", "--full"]);
    reach(&env, "go", "working");
    // The second question, further down, counts.
    reach(&env, "go", "waiting");
    let mut term = env.attach(&["open", "go"], 24, 80);
    term.wait_for("Press enter");
    term.send(b"\r");
    answered(&env, "go");
}

#[test]
fn a_shell_with_options_is_a_shell() {
    let env = Env::new();
    env.ok(&["new", "b", "-d", "--", "bash", "--norc"]);
    reach(&env, "b", "idle");
    let run = exit(
        &env,
        &["send", "b", "--key", "up", "--key", "enter", "--limited"],
        5,
    );
    assert!(run.err.contains("history"), "{}", run.err);
}

#[test]
fn text_is_refused_until_a_directory_change_is_done() {
    let env = Env::new();
    std::fs::create_dir(env.home().join("sub")).unwrap();
    shell(&env, "work");
    env.ok(&["send", "work", "sleep 2; cd sub", "--limited"]);
    let run = exit(&env, &["send", "work", "cat ../x", "--limited"], 5);
    assert!(run.err.contains("nost wait work"), "{}", run.err);
    reach(&env, "work", "idle");
    env.ok(&["send", "work", "echo mo''ved", "--limited"]);
    matching(&env, "work", "^moved$");
}

#[test]
fn a_resize_does_not_repeat_old_lines() {
    let env = Env::new();
    let text = "for i in 1 2 3 4 5 6 7 8; do printf 'old-%060d\\n' $i; done; \
                echo READY; read x; echo NEW; sleep 30";
    script(&env, "r", "sh", text);
    matching(&env, "r", "^READY$");
    env.ok(&["read", "r", "--since-last"]);
    let mut term = env.attach(&["open", "r"], 24, 40);
    term.wait_for("READY");
    env.ok(&["send", "r", "", "--full"]);
    matching(&env, "r", "^NEW$");
    let new = env.ok(&["read", "r", "--since-last"]);
    assert!(lines(&new).contains(&"NEW"), "{new}");
    assert!(!new.contains("old-"), "{new}");
}

#[test]
fn a_human_backslash_or_ctrl_u_leaves_the_line_dirty() {
    let env = Env::new();
    shell(&env, "work");
    let mut term = env.attach(&["open", "work"], 24, 80);
    term.wait_for("$");
    let refused = || {
        let run = exit(&env, &["send", "work", "echo x", "--limited"], 5);
        assert!(run.err.contains("--key ctrl-c"), "{}", run.err);
    };
    term.send(b"echo one \\\r");
    term.wait_for(">");
    refused();
    env.ok(&["send", "work", "--key", "ctrl-c", "--limited"]);
    reach(&env, "work", "idle");
    term.send(b"two");
    term.wait_for("two");
    term.send(b"\x15");
    until("ctrl-u to empty the line", || {
        let screen = env.ok(&["read", "work", "--screen"]);
        (!screen.contains("two")).then_some(())
    });
    refused();
    env.ok(&["send", "work", "--key", "ctrl-c", "--limited"]);
    env.ok(&["send", "work", "echo cle''an", "--limited"]);
    matching(&env, "work", "^clean$");
}

#[test]
fn the_same_question_drawn_again_is_waiting() {
    let env = Env::new();
    let ask = |n| format!("printf '\\033[H\\033[2JProceed? [y/n] '; touch asked-{n}; read x");
    let other = "printf '\\033[H\\033[2Jbusy'; sleep 0.3";
    let (one, two, three) = (ask(1), ask(2), ask(3));
    let text = format!("printf '\\033[?1049h'; {one}; {other}; {two}; {three}; sleep 30");
    script(&env, "q", "bash", &text);
    for n in 1..=3 {
        // The state of the question before must not be taken for this one.
        let asked = env.home().join(format!("asked-{n}"));
        until("the question", || asked.exists().then_some(()));
        std::thread::sleep(std::time::Duration::from_millis(600));
        reach(&env, "q", "waiting");
        env.ok(&["send", "q", "y", "--full"]);
    }
    answered(&env, "q");
}

#[test]
fn a_question_ending_with_a_newline_is_waiting_until_answered() {
    let env = Env::new();
    let text = "echo 'Proceed? [y/n]'; read x; sleep 30";
    script(&env, "q", "bash", text);
    assert_eq!(reach(&env, "q", "waiting"), "prompt: Proceed? [y/n]");
    env.ok(&["send", "q", "", "--full"]);
    answered(&env, "q");
}

#[test]
fn a_pending_directory_change_only_blocks_paths() {
    let env = Env::new();
    std::fs::create_dir(env.home().join("a")).unwrap();
    std::fs::write(env.home().join("ask.sh"), "read x; echo hi-$x\n").unwrap();
    shell(&env, "c");
    env.ok(&["send", "c", "cd a && sh ../ask.sh", "--limited"]);
    env.process("sh ../ask.sh");
    let run = exit(&env, &["send", "c", "cat ../x", "--limited"], 5);
    assert!(run.err.contains("still running"), "{}", run.err);
    env.ok(&["send", "c", "bob", "--limited"]);
    matching(&env, "c", "^hi-bob$");
}

#[test]
fn a_directory_change_sent_in_full_is_tracked() {
    let env = Env::new();
    std::fs::create_dir(env.home().join("a")).unwrap();
    shell(&env, "c");
    env.ok(&["send", "c", "sleep 2; cd a", "--full"]);
    let run = exit(&env, &["send", "c", "cat ../x", "--limited"], 5);
    assert!(run.err.contains("nost wait c"), "{}", run.err);
}

#[test]
fn a_shell_running_a_script_takes_arrows() {
    let env = Env::new();
    let menu = "read -rsn3 k; echo; echo got-menu; sleep 30\n";
    std::fs::write(env.home().join("menu.sh"), menu).unwrap();
    env.ok(&["new", "mn", "-d", "--", "bash", "menu.sh"]);
    env.process("bash menu.sh");
    env.ok(&["send", "mn", "--key", "down", "--limited"]);
    matching(&env, "mn", "got-menu");
}

#[test]
fn press_any_key_is_answered_by_space() {
    let env = Env::new();
    let text = "printf 'Press any key to continue'; read -rsn1 x; sleep 30";
    script(&env, "k", "bash", text);
    reach(&env, "k", "waiting");
    env.ok(&["send", "k", "--key", "space", "--limited"]);
    answered(&env, "k");
}
