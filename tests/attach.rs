//! Acceptance tests of the attached client, on real terminals.
//!
//! What the user's terminal shows is checked on a second emulator, fed with the
//! raw bytes `nost` wrote, so that colours, cells and modes can be compared.

mod common;

use std::path::Path;
use std::time::Instant;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use common::{Env, PATIENCE, Term, until};
use nost::emu::Emulator;

/// The prefix key, `ctrl-\`, then `d`, `s`.
const DETACH_KEYS: &[u8] = b"\x1cd";
const SWITCH_KEYS: &[u8] = b"\x1cs";
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The user's terminal as a fresh emulator sees the bytes written so far.
/// Only right while the terminal was not resized.
fn user_terminal(term: &Term, rows: u16, cols: u16) -> Emulator {
    let mut emu = Emulator::new(rows, cols, 10_000);
    emu.feed(term.raw());
    emu
}

/// Every visible cell with its colours and attributes, the cursor and the modes.
fn picture(emu: &Emulator) -> (Vec<String>, (i32, usize), TermMode) {
    let grid = emu.grid();
    let mut cells = Vec::new();
    for line in 0..grid.screen_lines() as i32 {
        for column in 0..grid.columns() {
            let c = &grid[Line(line)][Column(column)];
            cells.push(format!(
                "{line},{column} {:?}{:?} {:?} {:?} {:?}",
                c.c,
                c.zerowidth().unwrap_or_default(),
                c.fg,
                c.bg,
                c.flags
            ));
        }
    }
    let at = grid.cursor.point;
    (cells, (at.line.0, at.column.0), emu.mode())
}

/// Read what `nost` wrote until `ready` accepts the terminal.
fn settle(term: &mut Term, rows: u16, cols: u16, what: &str, ready: impl Fn(&Emulator) -> bool) {
    until(what, || {
        term.send(b"");
        ready(&user_terminal(term, rows, cols)).then_some(())
    });
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Close the menu titled `title`, and wait until it is gone: what arrives in
/// the same read as the closing key is lost (see the ignored test below).
fn close_menu(term: &mut Term, title: &str) {
    term.wait_for(title);
    term.send(b"q");
    until("the menu to close", || {
        term.send(b"");
        (!term.screen()[0].starts_with(title)).then_some(())
    });
}

fn wait_clients(env: &Env, name: &str, clients: u64) {
    until("the number of clients", || {
        let sessions = env.sessions();
        let found = sessions.iter().find(|s| s["name"] == name)?;
        (found["clients"] == clients).then_some(())
    });
}

fn detach(term: &mut Term) {
    term.send(DETACH_KEYS);
    assert_eq!(term.wait_exit(), 0);
}

/// Wait for a file of at least `len` bytes and read it.
fn file_of(path: &Path, len: usize) -> Vec<u8> {
    until("the file to be complete", || {
        let bytes = std::fs::read(path).ok()?;
        (bytes.len() >= len).then_some(bytes)
    })
}

/// A session program that stores the next `len` bytes it reads in `HOME/in`.
fn sink(len: usize) -> String {
    format!("stty raw -echo; echo READY; head -c {len} > in; echo STORED; sleep 300")
}

/// The pid of the attached client started with these arguments.
fn client_pid(env: &Env, args: &str) -> i32 {
    until("the client process", || {
        let found = env.processes().into_iter().find(|(_, line)| {
            line.split(' ').next().is_some_and(|p| p.ends_with("/nost")) && line.contains(args)
        });
        found.map(|(pid, _)| pid)
    })
}

/// Bytes a process has read so far.
fn bytes_read(pid: i32) -> u64 {
    let io = std::fs::read_to_string(format!("/proc/{pid}/io")).unwrap();
    let line = io.lines().find_map(|l| l.strip_prefix("rchar: ")).unwrap();
    line.parse().unwrap()
}

/// Type `a`, and only once the client has read it type `b`, so that they
/// arrive in two reads. Polls without pause: a cut sequence is held 20 ms.
fn send_split(term: &mut Term, client: i32, a: &[u8], b: &[u8]) {
    let before = bytes_read(client);
    term.send(a);
    let start = Instant::now();
    while bytes_read(client) < before + a.len() as u64 {
        assert!(start.elapsed() < PATIENCE, "the client does not read");
        std::thread::yield_now();
    }
    term.send(b);
}

/// The lines of `history` that are numbers.
fn numbers(history: &[String]) -> Vec<u32> {
    history.iter().filter_map(|l| l.parse().ok()).collect()
}

#[test]
fn long_history_is_in_the_scrollback_once_and_in_order() {
    let env = Env::new();
    let script = "until [ -e go ]; do sleep 0.05; done; seq 1 300; echo LIVE; \
                  until [ -e more ]; do sleep 0.05; done; seq 301 900; echo AWAY; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    wait_clients(&env, "work", 1);
    std::fs::write(env.home().join("go"), "").unwrap();
    term.wait_for("LIVE");
    assert_eq!(numbers(&term.history()), (1..=300).collect::<Vec<_>>());
    detach(&mut term);

    std::fs::write(env.home().join("more"), "").unwrap();
    env.ok(&["wait", "work", "--match", "AWAY", "--timeout", "5s"]);
    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("AWAY");
    assert_eq!(numbers(&again.history()), (1..=900).collect::<Vec<_>>());
    // Beyond the screen, the lines are in the terminal's own scrollback.
    assert!(user_terminal(&again, 24, 80).grid().history_size() > 800);
}

/// Text of at least `len` bytes, with accents, emoji and many short lines.
fn paste_body(len: usize) -> Vec<u8> {
    let mut body = Vec::new();
    for i in 0.. {
        if body.len() >= len {
            break;
        }
        body.extend_from_slice(format!("{i} déjà vu 🎉 中文 $(x) 'q' \"d\"\t;\r").as_bytes());
    }
    body
}

fn paste_arrives_intact(input: &[u8]) {
    let env = Env::new();
    let script = sink(input.len());
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", &script], 24, 80);
    term.wait_for("READY");
    term.send(input);
    term.wait_for("STORED");
    let stored = file_of(&env.home().join("in"), input.len());
    assert_eq!(stored.len(), input.len());
    assert!(stored == input, "the pasted bytes were changed");
    assert_eq!(env.names(), ["work"]);
}

#[test]
fn large_paste_without_bracketed_paste_is_intact() {
    let body = paste_body(150 * 1024);
    paste_arrives_intact(&body);
}

#[test]
fn large_bracketed_paste_is_intact_even_with_the_prefix_in_it() {
    let mut body = paste_body(150 * 1024);
    for at in [0, 4095, 65_536, 100_000] {
        body.splice(at..at, *b"\x1cd\x1cs");
    }
    paste_arrives_intact(&[PASTE_START, &body, PASTE_END].concat());
}

#[test]
fn accents_wide_characters_and_colours_are_identical_after_reopening() {
    let env = Env::new();
    let text = "printf 'déjà e\\314\\201 ça 🎉 👍 中文 ｗｉｄｅ\\n\
        \\033[31mred \\033[1;92mbright \\033[0;38;5;208morange \
        \\033[38;2;10;20;30;48;2;200;100;50mtrue\\033[0m\\n\
        \\033[1mbold \\033[0;3mitalic \\033[0;4mline \\033[0;4:3mcurly \
        \\033[0;7mreverse \\033[0;9mstrike \\033[0;2mdim\\033[0m\\n\
        \\033[44m   blue blanks   \\033[0m\\nDONE\\n'; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", text], 24, 80);
    term.wait_for("DONE");
    let first = picture(&user_terminal(&term, 24, 80));
    detach(&mut term);

    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("DONE");
    let second = picture(&user_terminal(&again, 24, 80));
    assert_eq!(second.0, first.0);
}

/// Ask the shell for its size until it is `size`.
fn expect_size(term: &mut Term, size: &str) {
    let (head, tail) = size.split_at(2);
    let line = format!(
        "until [ \"$(stty size)\" = \"{head}\"\"{tail}\" ]; do sleep 0.05; done; echo S\"\"=$(stty size)\r"
    );
    term.send(line.as_bytes());
    term.wait_for(&format!("S={size}"));
}

#[test]
fn size_follows_the_terminal_while_attached_and_at_reopening() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    expect_size(&mut term, "24 80");
    term.resize(30, 100);
    expect_size(&mut term, "30 100");
    term.resize(20, 50);
    expect_size(&mut term, "20 50");
    detach(&mut term);

    let mut again = env.attach(&["open", "work"], 40, 120);
    again.wait_for("S=20 50");
    expect_size(&mut again, "40 120");
}

#[test]
fn full_screen_program_is_restored_after_reopening() {
    let env = Env::new();
    let script = "echo PRIMARY; printf '\\033[?1049h\\033[2J\\033[5;10H\\033[33mFULL\\033[0m\
                  \\033[24;1HSTATUS'; until [ -e go ]; do sleep 0.05; done; \
                  printf '\\033[?1049l'; echo LEFT; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    term.wait_for("STATUS");
    let first = picture(&user_terminal(&term, 24, 80));
    detach(&mut term);

    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("STATUS");
    let second = picture(&user_terminal(&again, 24, 80));
    assert_eq!(second, first);
    assert!(second.2.contains(TermMode::ALT_SCREEN));

    std::fs::write(env.home().join("go"), "").unwrap();
    again.wait_for("LEFT");
    assert!(
        !user_terminal(&again, 24, 80)
            .mode()
            .contains(TermMode::ALT_SCREEN)
    );
    assert_eq!(again.screen()[0], "PRIMARY");
    assert_eq!(again.screen()[1], "LEFT");
}

#[test]
fn menu_closes_with_the_screen_restored_cell_for_cell() {
    let env = Env::new();
    let script = "seq 1 100; printf '\\033[31mred 中 é\\033[44m bg \\033[0m\\nEND'; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    term.wait_for("END");
    let before = picture(&user_terminal(&term, 24, 80));
    for keys in [SWITCH_KEYS, b"\x1c?"] {
        for close in [&b"q"[..], b"\x1b", b"\r"] {
            term.send(keys);
            settle(&mut term, 24, 80, "the menu", |e| picture(e).0 != before.0);
            term.send(close);
            settle(&mut term, 24, 80, "the screen to be restored", |e| {
                picture(e) == before
            });
        }
    }
    let scrollback = numbers(&term.history());
    assert_eq!(scrollback, (1..=100).collect::<Vec<_>>());
}

#[test]
fn menu_over_running_output_loses_nothing() {
    let env = Env::new();
    let script = "i=0; while [ ! -e stop ]; do i=$((i+1)); echo $i; sleep 0.01; done; \
                  echo FINAL; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    term.wait_for("30");
    term.send(SWITCH_KEYS);
    term.wait_for("Sessions");
    let last = |env: &Env| {
        let text = env.ok(&["read", "work", "--lines", "5"]);
        text.lines().filter_map(|l| l.parse::<u32>().ok()).max()
    };
    let seen = last(&env).unwrap();
    until("output behind the menu", || {
        (last(&env)? > seen + 60).then_some(())
    });
    term.send(b"");
    assert!(
        term.screen()[0].starts_with("Sessions"),
        "output drawn over the menu: {:?}",
        term.screen()
    );
    term.send(b"q");
    std::fs::write(env.home().join("stop"), "").unwrap();
    term.wait_for("FINAL");

    let got = numbers(&term.history());
    let max = *got.last().unwrap();
    assert!(max > seen + 60);
    assert_eq!(got, (1..=max).collect::<Vec<_>>());
    let shown = picture(&user_terminal(&term, 24, 80));
    detach(&mut term);
    let mut again = env.attach(&["open", "work"], 24, 80);
    again.wait_for("FINAL");
    assert_eq!(picture(&user_terminal(&again, 24, 80)).0, shown.0);
}

#[test]
fn keys_typed_right_after_closing_the_menu_are_not_lost() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 24, 80);
    term.wait_for("$");
    term.send(SWITCH_KEYS);
    term.wait_for("Sessions");
    term.send(b"qecho TY''PED\r");
    term.wait_for("TYPED");
}

/// Start session `beta`, which prints `IN-BETA`.
fn start_beta(env: &Env) {
    let script = "echo IN-BETA; exec sleep 300";
    env.ok(&["new", "beta", "-d", "--", "sh", "-c", script]);
}

#[test]
fn switch_by_the_menu() {
    let env = Env::new();
    start_beta(&env);
    let mut term = env.attach(&["new", "alpha"], 24, 80);
    term.wait_for("$");
    term.send(SWITCH_KEYS);
    term.wait_for("Sessions");
    term.wait_for("q: close");
    let screen = term.screen();
    let row = screen.iter().find(|l| l.contains("beta")).unwrap();
    let number = row
        .trim_start_matches([' ', '*'])
        .split(' ')
        .next()
        .unwrap();
    term.send(number.as_bytes());
    term.wait_for("IN-BETA");
    wait_clients(&env, "beta", 1);
    wait_clients(&env, "alpha", 0);

    // And back.
    term.send(SWITCH_KEYS);
    term.wait_for("q: close");
    let other = if number == "1" { b"2" } else { b"1" };
    term.send(other);
    wait_clients(&env, "alpha", 1);
    term.send(b"echo AL''PHA\r");
    term.wait_for("ALPHA");
    detach(&mut term);
}

#[test]
fn switch_by_nost_open_inside_a_session() {
    let env = Env::new();
    start_beta(&env);
    let mut term = env.attach(&["new", "alpha"], 24, 80);
    term.wait_for("$");
    term.send(b"nost open beta\r");
    term.wait_for("IN-BETA");
    wait_clients(&env, "beta", 1);
    wait_clients(&env, "alpha", 0);
    detach(&mut term);
    assert_eq!(env.names(), ["alpha", "beta"]);
}

#[test]
fn prefix_split_across_reads_is_recognised() {
    let kitty: &[u8] = b"\x1b[92;5u";
    let cuts: [(&[u8], &[u8]); 4] = [
        (b"\x1c", b"d"),
        (&kitty[..1], b"[92;5ud"),
        (&kitty[..4], b";5ud"),
        (kitty, b"d"),
    ];
    for (a, b) in cuts {
        let env = Env::new();
        let mut term = env.attach(&["new", "work"], 24, 80);
        term.wait_for("$");
        let client = client_pid(&env, "new work");
        send_split(&mut term, client, a, b);
        assert_eq!(term.wait_exit(), 0, "{a:?} then {b:?}");
        assert_eq!(env.names(), ["work"]);
    }
}

#[test]
fn prefix_inside_a_paste_split_across_reads_does_nothing() {
    let env = Env::new();
    let paste = [PASTE_START, b"a\x1cdb", PASTE_END].concat();
    let script = sink(paste.len());
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", &script], 24, 80);
    term.wait_for("READY");
    let client = client_pid(&env, "new work");
    // Cut after the prefix byte.
    send_split(&mut term, client, &paste[..8], &paste[8..]);
    term.wait_for("STORED");
    assert_eq!(file_of(&env.home().join("in"), paste.len()), paste);
    wait_clients(&env, "work", 1);
    detach(&mut term);
}

#[test]
fn prefix_twice_sends_the_prefix_once() {
    let env = Env::new();
    let script = sink(3);
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", &script], 24, 80);
    term.wait_for("READY");
    term.send(b"a\x1c\x1cz");
    term.wait_for("STORED");
    assert_eq!(file_of(&env.home().join("in"), 3), b"a\x1cz");
    detach(&mut term);
}

/// Attach to a program that asks to copy `hello`, with this configuration.
fn copy_request(config: Option<&str>) -> Term {
    let env = Env::new();
    if let Some(config) = config {
        let dir = env.home().join(".config/nost");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), config).unwrap();
    }
    let script = "until [ -e go ]; do sleep 0.05; done; \
                  printf 'BE\\033]52;c;aGVsbG8=\\007FORE\\n\\033]52;c;aGVsbG8=\\033\\\\AFTER\\n'; \
                  sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    wait_clients(&env, "work", 1);
    std::fs::write(env.home().join("go"), "").unwrap();
    term.wait_for("BEFORE");
    term.wait_for("AFTER");
    // The `Env` goes away here; what was received stays readable.
    term
}

#[test]
fn osc52_passes_through_by_default() {
    let term = copy_request(None);
    assert_eq!(count(term.raw(), b"\x1b]52;c;aGVsbG8=\x07"), 1);
    assert_eq!(count(term.raw(), b"\x1b]52;c;aGVsbG8=\x1b\\"), 1);
}

#[test]
fn osc52_is_blocked_when_disabled() {
    let term = copy_request(Some("[clipboard]\nosc52 = false\n"));
    assert_eq!(count(term.raw(), b"]52;"), 0);
    assert_eq!(count(term.raw(), b"aGVsbG8="), 0);
}

#[test]
fn nost_itself_never_captures_the_mouse_or_takes_the_alternate_screen() {
    let env = Env::new();
    start_beta(&env);
    let mut term = env.attach(&["new", "alpha"], 24, 80);
    term.wait_for("$");
    term.send(b"seq 1 100\r");
    term.wait_for("100");
    term.send(b"\x1c?");
    close_menu(&mut term, "Help");
    term.send(SWITCH_KEYS);
    close_menu(&mut term, "Sessions");
    term.send(b"nost open beta\r");
    term.wait_for("IN-BETA");
    term.resize(30, 90);
    detach(&mut term);
    let mut again = env.attach(&["open", "alpha"], 24, 80);
    again.wait_for("100");
    detach(&mut again);

    for raw in [term.raw(), again.raw()] {
        // Every private mode that was switched on.
        for (at, _) in raw.windows(3).enumerate().filter(|(_, w)| w == b"\x1b[?") {
            let params: Vec<u8> = raw[at + 3..]
                .iter()
                .take_while(|c| c.is_ascii_digit() || **c == b';')
                .copied()
                .collect();
            if raw.get(at + 3 + params.len()) != Some(&b'h') {
                continue;
            }
            for mode in String::from_utf8(params).unwrap().split(';') {
                let forbidden = [
                    "9", "47", "1000", "1001", "1002", "1003", "1005", "1006", "1015", "1016",
                    "1047", "1049",
                ];
                assert!(!forbidden.contains(&mode), "nost switched on mode {mode}");
            }
        }
    }
}

#[test]
fn read_only_client_sends_nothing() {
    let env = Env::new();
    let script = sink(3);
    env.ok(&["new", "work", "-d", "--", "sh", "-c", &script]);
    let mut term = env.attach(&["open", "work", "--read-only"], 24, 80);
    term.wait_for("READY");
    term.send(b"abc\r\x03\x1b[A");
    term.send(&[PASTE_START, b"pasted", PASTE_END].concat());
    term.send(b"\x1c\x1c");
    // The keys before the detach are handled first, so all were dropped by now.
    detach(&mut term);

    let mut writer = env.attach(&["open", "work"], 24, 80);
    writer.wait_for("READY");
    writer.send(b"END");
    writer.wait_for("STORED");
    assert_eq!(file_of(&env.home().join("in"), 3), b"END");
}

#[test]
fn terminal_modes_are_reset_after_detach() {
    let env = Env::new();
    let script = "printf '\\033[?1049h\\033[?1h\\033=\\033[?2004h\\033[?1000h\\033[?1002h\
                  \\033[?1003h\\033[?1006h\\033[?1004h\\033[?25l\\033[?7l\\033[4h\\033[>1u\
                  \\033[5 q\\033[31mSET'; sleep 300";
    let mut term = env.attach(&["new", "work", "--", "sh", "-c", script], 24, 80);
    term.wait_for("SET");
    let clean = Emulator::new(24, 80, 10).mode();
    assert_ne!(user_terminal(&term, 24, 80).mode(), clean);
    detach(&mut term);
    let after = user_terminal(&term, 24, 80);
    assert_eq!(after.mode(), clean);
    let pen = &after.grid().cursor.template;
    let fresh = Emulator::new(24, 80, 10);
    assert_eq!(pen.fg, fresh.grid().cursor.template.fg);
    assert_eq!(after.cursor_style(), fresh.cursor_style());
}

#[test]
fn line_settings_of_the_terminal_are_restored_after_detach() {
    let env = Env::new();
    // The terminal of the inner client is the one of the outer session.
    let script = "stty -g > before; env -u NOST_ID nost new inner; stty -g > after; \
                  echo BA''CK; sleep 300";
    let mut term = env.attach(&["new", "outer", "--", "sh", "-c", script], 24, 80);
    term.wait_for("$");
    term.send(b"nost detach\r");
    term.wait_for("BACK");
    let before = std::fs::read_to_string(env.home().join("before")).unwrap();
    let after = file_of(&env.home().join("after"), before.len());
    assert_eq!(String::from_utf8(after).unwrap(), before);
}

/// Use `shell` in a session, leave it and come back.
fn shell_session(shell: &str) {
    let installed = ["/usr/bin", "/bin"]
        .iter()
        .any(|dir| Path::new(dir).join(shell).exists());
    if !installed {
        eprintln!("SKIPPED: {shell} not installed");
        return;
    }
    let env = Env::new();
    // Ubuntu's global zshrc may ask a question about insecure directories.
    std::fs::write(env.home().join(".zshenv"), "skip_global_compinit=1\n").unwrap();
    std::fs::write(env.home().join(".zshrc"), "PS1='$ '\n").unwrap();
    let mut term = env.attach(&["new", "work", "--", shell], 24, 80);
    term.send("echo IN''SIDE é 中\r".as_bytes());
    term.wait_for("INSIDE é 中");
    detach(&mut term);

    let mut again = env.attach(&["open", "work"], 30, 100);
    again.wait_for("INSIDE é 中");
    again.send(b"stty size\r");
    again.wait_for("30 100");
    again.send(b"nost detach\r");
    assert_eq!(again.wait_exit(), 0);
    assert_eq!(env.names(), ["work"]);
}

#[test]
fn zsh_session() {
    shell_session("zsh");
}

#[test]
fn fish_session() {
    shell_session("fish");
}

#[test]
fn terminal_without_a_size_gets_24_by_80() {
    let env = Env::new();
    let mut term = env.attach(&["new", "work"], 30, 100);
    term.wait_for("$");
    // The latest client sets the size, and `stty` takes away the size of this one.
    let open = "stty rows 0 cols 0; exec nost open work";
    env.ok(&[
        "new", "outer", "-d", "--", "env", "-u", "NOST_ID", "sh", "-c", open,
    ]);
    wait_clients(&env, "work", 2);
    env.ok(&["send", "work", "stty size"]);
    env.ok(&["wait", "work", "--match", "^24 80", "--timeout", "5s"]);
}
