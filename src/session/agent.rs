//! Agent input, reads and waits inside a session.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use regex_lite::{Regex, RegexBuilder};

use super::{SHELLS, Session, interactive};
use crate::error::{Code, Error};
use crate::policy::check::{self, Ctx, Origin, Refusal};
use crate::policy::load::{self, Policy};
use crate::proto::{self, Reply, SendItem, State, WaitCond, WaitOutcome};
use crate::seq::{self, printable};
use crate::spawn::SessionSpec;
use crate::state::{Kind, Prompt};

/// Most text one `send` may carry, and most unentered text kept, in bytes.
const MAX_TEXT: usize = 1 << 20;
/// Most items in one `send`.
const MAX_ITEMS: usize = 256;
/// Pause before Enter, which full-screen programs would else take for a paste,
/// and around ctrl-c, which makes the terminal drop what was just typed.
const KEY_DELAY: Duration = Duration::from_millis(60);
/// Lines returned by `read` without a count.
const DEFAULT_LINES: u32 = 50;
/// Most lines returned by `read`.
const MAX_LINES: usize = 10_000;
/// Most bytes of text returned by `read`, so that the response fits a frame.
const MAX_READ: usize = 2 << 20;
/// Longest `wait --match` expression, in bytes.
const MAX_PATTERN: usize = 1000;
/// Most lines and characters of a line that `wait --match` looks at.
const MATCH_LINES: usize = 2000;
const MATCH_COLUMNS: usize = 4096;
/// Time between two looks at pending waits and prefill.
const POLL: Duration = Duration::from_millis(50);
/// Time a shell has to show a line editor before the prefill is typed anyway.
const PREFILL_LIMIT: Duration = Duration::from_secs(3);
/// Silence that shows the prompt is complete, modes included.
const PREFILL_QUIET: Duration = Duration::from_millis(100);
/// Longest handoff command and note, in bytes.
const MAX_COMMAND: usize = 64 << 10;
const MAX_NOTE: usize = 4 << 10;
/// Last bytes of a typed line that are remembered, to see a trailing backslash.
const TYPED_TAIL: usize = 64;

/// What is known of the line being typed.
#[derive(Clone, Default)]
struct Typed {
    /// Agent text checked and not yet entered.
    pending: String,
    /// The line holds something that was not checked.
    dirty: bool,
    /// A checked command that changes directory was entered, and the shell
    /// has not been seen back at its prompt.
    moved: bool,
}

impl Typed {
    /// The line was entered: remember whether that moves the shell.
    fn entered(&mut self) {
        self.moved |= changes_dir(&self.pending);
        self.dropped();
    }

    /// Text typed without a check; it is kept to see a change of directory.
    fn unchecked_text(&mut self, text: &str) {
        if self.pending.len() + text.len() > MAX_TEXT {
            self.moved |= changes_dir(&self.pending);
            self.pending.clear();
        }
        self.pending.push_str(text);
        self.moved |= text.contains('\n') && changes_dir(&self.pending);
        self.dirty = true;
    }

    /// The line is empty again.
    fn dropped(&mut self) {
        self.pending.clear();
        self.dirty = false;
    }
}

/// Which prompts some input answers, the weaker first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Answer {
    /// Only those that any key answers.
    AnyKey,
    All,
}

/// Bytes to type, and whether a pause comes first.
type Keystrokes = (Vec<u8>, bool);

/// A condition a `wait` is looking for.
enum Cond {
    State(Vec<State>),
    Match(Regex),
    Idle(Duration),
}

/// A connection waiting for its answer.
struct Waiter {
    client: u64,
    cond: Cond,
    deadline: Option<Instant>,
}

/// What the session remembers for agents.
#[derive(Default)]
pub(super) struct Agent {
    line: Typed,
    /// End of the line a person is typing.
    typed: Vec<u8>,
    /// A person answered, and the prompts on screen are still to be noted.
    answering: Option<Answer>,
    /// Prompts that were on screen when input answered them.
    answered: Vec<Prompt>,
    /// Absolute row where the next `read --since-last` starts.
    read_mark: u64,
    /// When the terminal is ready for more keys.
    settled: Option<Instant>,
    /// Absolute row where `wait --match` starts, once something was sent.
    match_from: Option<u64>,
    waiters: Vec<Waiter>,
    /// Command still to be typed, and when to stop waiting for the line editor.
    prefill: Option<(String, Instant)>,
    next_check: Option<Instant>,
}

impl Agent {
    /// When the loop must wake up for waits and prefill.
    pub(super) fn wake_at(&self) -> Option<Instant> {
        let busy = !self.waiters.is_empty() || self.prefill.is_some();
        let soon = Instant::now() + Duration::from_millis(1);
        busy.then(|| self.next_check.map_or(soon, |at| at.max(soon)))
    }

    /// Follow what a person typed; terminal replies change nothing.
    pub(super) fn human(&mut self, data: &[u8]) {
        if seq::is_terminal_reply(data) {
            return;
        }
        self.prefill = None;
        self.answering = self.answering.max(answers(data));
        data.iter().for_each(|&byte| self.human_byte(byte));
    }

    /// A person entered the line; after a backslash it goes on.
    fn human_enter(&mut self) {
        let slashes = self.typed.iter().rev().take_while(|&&b| b == b'\\');
        let continued = slashes.count() % 2 == 1;
        self.line.entered();
        self.line.dirty = continued;
        self.typed.clear();
    }

    /// Follow one typed byte; Ctrl-U is not trusted to empty the line.
    fn human_byte(&mut self, byte: u8) {
        match byte {
            b'\r' | b'\n' => self.human_enter(),
            0x03 => {
                self.line.dropped();
                self.typed.clear();
            }
            0x08 | 0x7f => {
                self.typed.pop();
                self.line.dirty = true;
            }
            _ => {
                if self.typed.len() >= TYPED_TAIL {
                    self.typed.remove(0);
                }
                self.typed.push(byte);
                self.line.dirty = true;
            }
        }
    }
}

/// What these bytes answer: Enter, ctrl-c, ctrl-d, escape or a menu digit
/// answer any prompt, another lone printable key only "press any key".
fn answers(data: &[u8]) -> Option<Answer> {
    let ends = data
        .iter()
        .any(|b| matches!(b, b'\r' | b'\n' | 0x03 | 0x04));
    match data {
        _ if ends => Some(Answer::All),
        [0x1b | b'0'..=b'9'] => Some(Answer::All),
        [b' '..=b'~'] => Some(Answer::AnyKey),
        _ => None,
    }
}

/// Whether a command may change the directory of the shell.
fn changes_dir(text: &str) -> bool {
    let bare = text.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    bare.split(|c: char| c.is_whitespace() || ";&|(){}<>`$!".contains(c))
        .any(|word| matches!(word, "cd" | "pushd" | "popd"))
}

/// Check the handoff of a new session and choose what it runs.
///
/// The command shown to the human is the one that runs: it replaces `command`.
pub(super) fn prepare(spec: &mut SessionSpec) -> Result<(), Error> {
    let Some(handoff) = &spec.handoff else {
        return Ok(());
    };
    let bad = |msg: &str| Err(Error::new(Code::Usage, msg));
    let note = handoff.note.as_deref().unwrap_or_default();
    if handoff.command.len() > MAX_COMMAND || note.len() > MAX_NOTE {
        return bad("the handoff command or note is too long");
    }
    if handoff.command.is_empty() || handoff.command.contains('\0') {
        return bad("invalid handoff command");
    }
    if handoff.prefill && handoff.command.chars().any(char::is_control) {
        return bad("a prefilled command cannot hold newlines or control characters");
    }
    let run = ["/bin/sh", "-c", &handoff.command].map(String::from);
    spec.command = (!handoff.prefill).then(|| run.to_vec());
    Ok(())
}

/// The policy verdict on a text.
fn verdict(text: &str, ctx: &Ctx) -> Result<(), Refusal> {
    // The session process of the tests can be given a verdict of its own.
    #[cfg(test)]
    if std::env::var_os("NOST_TEST_POLICY").is_some() {
        return match text.contains("rm -rf") {
            true => Err(Refusal::new("test rule", "test reason")),
            false => Ok(()),
        };
    }
    check::check(text, ctx)
}

/// The error of a send that is not allowed.
fn refused(rule: &str, reason: &str) -> Error {
    Error::new(Code::Refused, format!("refused by rule '{rule}': {reason}"))
        .with_hint("use 'nost handoff', or --full if the user asks for it")
}

/// The error of a send on a line that was not checked.
fn unchecked() -> Error {
    refused("dirty line", "the line holds unchecked input")
        .with_hint("'nost send <name> --key ctrl-c' clears the line")
}

/// Whether a command holds a word that depends on the directory it runs in.
fn needs_directory(text: &str) -> bool {
    let bare = text.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    bare.contains("..") || bare.contains(['/', '~', '$']) || changes_dir(text)
}

/// Refuse a request that is too large.
fn bounded(items: &[SendItem]) -> Result<(), Error> {
    let size = |item: &SendItem| match item {
        SendItem::Text(s) | SendItem::Key(s) => s.len(),
        SendItem::Enter => 1,
    };
    if items.len() > MAX_ITEMS || items.iter().map(size).sum::<usize>() > MAX_TEXT {
        return Err(Error::new(Code::Usage, "too much to send at once"));
    }
    Ok(())
}

/// Enter the line: it must be clean and complete in `limited` mode.
fn enter(full: bool, line: &mut Typed) -> Result<Keystrokes, Error> {
    if !full && line.dirty {
        return Err(unchecked());
    }
    let slashes = line
        .pending
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    if !full && slashes % 2 == 1 {
        return Err(refused("incomplete", "the command ends with a backslash"));
    }
    line.entered();
    Ok((b"\r".to_vec(), true))
}

/// The bytes of a key; arrows, home and end follow the cursor mode.
fn key_bytes(name: &str, app_cursor: bool) -> Option<Vec<u8>> {
    let cursor = |last: char| {
        let middle = if app_cursor { 'O' } else { '[' };
        format!("\x1b{middle}{last}").into_bytes()
    };
    Some(match name {
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "tab" => b"\t".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "space" => b" ".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "delete" => b"\x1b[3~".to_vec(),
        "pageup" => b"\x1b[5~".to_vec(),
        "pagedown" => b"\x1b[6~".to_vec(),
        _ => match name.strip_prefix("ctrl-")?.as_bytes() {
            [letter @ b'a'..=b'z'] => vec![letter & 0x1f],
            _ => return None,
        },
    })
}

/// Keys that move in or edit a line, allowed in `limited` mode outside a shell.
fn is_editing(name: &str) -> bool {
    let others = ["tab", "escape", "space", "backspace", "pageup", "pagedown"];
    ["up", "down", "left", "right", "home", "end"].contains(&name) || others.contains(&name)
}

/// What a key does to the line, or why it is not allowed.
fn press(name: &str, full: bool, at_shell: bool, line: &mut Typed) -> Result<(), Error> {
    if name == "ctrl-c" {
        line.dropped();
        return Ok(());
    }
    if !full && line.dirty {
        return Err(unchecked());
    }
    match name {
        "ctrl-u" => line.pending.clear(),
        // On a line with text, these change it in ways that are not followed.
        "ctrl-d" => line.dirty |= full || !line.pending.is_empty(),
        _ if full => line.dirty = true,
        _ if !is_editing(name) => return Err(refused("key", "this key needs --full")),
        _ if at_shell => return Err(refused("key", "not at a shell prompt: history")),
        _ => line.dirty |= !line.pending.is_empty(),
    }
    Ok(())
}

/// Refuse characters that would edit the line behind the check.
fn plain(text: &str) -> Result<(), Error> {
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(refused("control character", "only newlines are allowed"));
    }
    Ok(())
}

/// Compile the expression of `wait --match`.
fn compile(source: &str) -> Result<Regex, Error> {
    let bad = |why: String| Error::new(Code::Usage, format!("invalid expression: {why}"));
    if source.len() > MAX_PATTERN {
        return Err(bad("longer than 1000 bytes".into()));
    }
    RegexBuilder::new(source)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| bad(printable(&e.to_string())))
}

/// Keep the last lines that fit both limits; say whether some were dropped.
fn tail(mut lines: Vec<String>, max: usize) -> (Vec<String>, bool) {
    let mut size = 0;
    let fit = lines.iter().rev().take(max).take_while(|line| {
        size += line.len() + 1;
        size <= MAX_READ
    });
    let dropped = lines.len() - fit.count();
    lines.drain(..dropped);
    (lines, dropped > 0)
}

/// Remove the blank lines at the end.
fn trimmed(mut lines: Vec<String>) -> Vec<String> {
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

impl Session {
    /// Type what an agent sends; nothing is typed if any part is refused.
    pub(super) fn send(&mut self, items: Vec<SendItem>, full: bool) -> Result<Reply, Error> {
        if self.exit.is_some() {
            return Err(Error::new(Code::Ended, "the program has ended"));
        }
        bounded(&items)?;
        let policy = load::load(&self.start_dir)?;
        self.allowed(full, &policy)?;
        self.settle_directory();
        let mut line = self.agent.line.clone();
        let keys = items
            .iter()
            .map(|item| self.item(item, full, &policy, &mut line))
            .collect::<Result<Vec<_>, _>>()?;
        self.agent.line = line;
        self.deliver(keys);
        Ok(Reply::Done)
    }

    /// Whether the mode may type at all right now.
    fn allowed(&mut self, full: bool, policy: &Policy) -> Result<(), Error> {
        if full && !policy.allow_full_from_agents {
            return Err(refused("allow_full_from_agents", "--full is turned off"));
        }
        if !full && self.handoff.is_some() {
            return Err(refused("handoff pending", "a person has to act first"));
        }
        if !full && self.password_prompt() {
            return Err(refused("password prompt", "a password is being asked"));
        }
        Ok(())
    }

    /// Whether the program is asking for a secret, without waiting for confirmation.
    fn password_prompt(&mut self) -> bool {
        let (echo, canonical) = self.sample_echo();
        let found = self.classify(Duration::MAX);
        (!echo && canonical) || found.1.as_deref() == Some("password prompt")
    }

    /// Turn one item into keystrokes and follow its effect on the line.
    fn item(
        &self,
        item: &SendItem,
        full: bool,
        policy: &Policy,
        line: &mut Typed,
    ) -> Result<Keystrokes, Error> {
        match item {
            SendItem::Text(text) => self.text_item(text, full, policy, line),
            SendItem::Enter => enter(full, line),
            SendItem::Key(name) if name == "enter" => enter(full, line),
            SendItem::Key(name) => {
                let app = self.emu.mode().contains(TermMode::APP_CURSOR);
                let bytes = key_bytes(name, app).ok_or_else(|| {
                    let name = printable(&seq::clip(name, 20));
                    Error::new(Code::Usage, format!("unknown key '{name}'"))
                })?;
                press(name, full, self.at_shell(), line)?;
                Ok((bytes, name == "ctrl-c"))
            }
        }
    }

    /// Text to type; in `limited` mode the whole unentered command is checked.
    fn text_item(
        &self,
        text: &str,
        full: bool,
        policy: &Policy,
        line: &mut Typed,
    ) -> Result<Keystrokes, Error> {
        let text = text.replace("\r\n", "\n");
        let bytes = text.replace('\n', "\r").into_bytes();
        if full {
            line.unchecked_text(&text);
            return Ok((bytes, false));
        }
        if line.dirty {
            return Err(unchecked());
        }
        plain(&text)?;
        let unentered = line.pending.rfind('\n').map_or(0, |end| end + 1);
        line.pending.push_str(&text);
        if line.moved && needs_directory(&line.pending[unentered..]) {
            return Err(self.still_moving());
        }
        if line.pending.len() > MAX_TEXT {
            return Err(refused("length", "the command is too long"));
        }
        self.judge(&line.pending, policy)?;
        // A newline in the text already runs what comes before it.
        line.moved |= text.contains('\n') && changes_dir(&line.pending);
        Ok((bytes, false))
    }

    /// The refusal of a path while the directory of the shell is not known.
    fn still_moving(&self) -> Error {
        let wait = format!("'nost wait {} --state idle'", self.name);
        let hint = if self.at_shell() {
            format!("use {wait} first")
        } else {
            format!(
                "a program is still running: send it text without '/', '..', '~' or '$', \
                 or wait for the shell with {wait}"
            )
        };
        let why = "the shell may still be changing directory";
        refused("directory change", why).with_hint(&hint)
    }

    /// Ask the policy about a command typed where the program is.
    fn judge(&self, text: &str, policy: &Policy) -> Result<(), Error> {
        let front = self.pty.foreground().unwrap_or(self.pty.child);
        let cwd = crate::proc::cwd(front).unwrap_or_else(|| self.start_dir.clone());
        let ctx = Ctx {
            policy,
            cwd,
            home: std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from),
            origin: Origin::Send,
        };
        verdict(text, &ctx).map_err(|r| refused(&r.rule, &r.reason))
    }

    /// Whether a shell reads what is typed; one running a script does not.
    fn at_shell(&self) -> bool {
        let child = self.pty.foreground() == Some(self.pty.child);
        if child && self.kind == Kind::Shell {
            return true;
        }
        let words = self.front_words();
        SHELLS.contains(&self.front_name().as_str()) && interactive(words.get(1..).unwrap_or(&[]))
    }

    /// The command line of the program in the foreground.
    fn front_words(&self) -> Vec<String> {
        let front = self.pty.foreground();
        let command = front.map(crate::proc::cmdline).unwrap_or_default();
        command.split_whitespace().map(String::from).collect()
    }

    /// Name of the program in the foreground.
    fn front_name(&self) -> String {
        let words = self.front_words();
        let program = words.first().map(String::as_str).unwrap_or_default();
        let name = program.rsplit('/').next().unwrap_or_default();
        name.trim_start_matches('-').to_owned()
    }

    /// Forget a directory change once the shell is back at its prompt.
    fn settle_directory(&mut self) {
        if !self.agent.line.moved || !self.at_prompt() {
            return;
        }
        let pending = &mut self.agent.line.pending;
        // The lines already run must not move the checked directory again.
        if let Some(end) = pending.rfind('\n') {
            pending.drain(..=end);
        }
        self.agent.line.moved = false;
    }

    /// Whether a shell has nothing left to do and shows its prompt.
    fn at_prompt(&mut self) -> bool {
        let (_, canonical) = self.sample_echo();
        let quiet = self.status.active_at.elapsed() >= self.waiting.idle;
        // A line editor leaves canonical mode; dash has none.
        let editing = !canonical || ["sh", "dash"].contains(&self.front_name().as_str());
        quiet && self.input.pending == 0 && self.at_shell() && editing
    }

    /// The screen without the prompts that input has answered.
    pub(super) fn unanswered_screen(&mut self) -> Vec<String> {
        let rows = self.emu.screen_text();
        let first = self.emu.scrolled();
        self.waiting
            .unanswered(&rows, first, &mut self.agent.answered)
    }

    /// Note which of the prompts now on screen some input answers.
    fn note_answered(&mut self, answer: Answer) {
        let rows = self.emu.screen_text();
        let mut shown = self.waiting.prompts(&rows, self.emu.scrolled());
        if answer == Answer::AnyKey {
            shown.retain(Prompt::takes_any_key);
            self.agent.answered.append(&mut shown);
        } else {
            self.agent.answered = shown;
        }
    }

    /// Apply output to the screen, forgetting answered prompts as soon as they
    /// are gone, also between a clear and the redraw in the same output.
    pub(super) fn feed_screen(&mut self, bytes: &[u8]) {
        if self.agent.answered.is_empty() {
            return self.emu.feed(bytes);
        }
        // Every clear of the screen ends with `J`.
        for part in bytes.split_inclusive(|&b| b == b'J') {
            self.emu.feed(part);
            self.unanswered_screen();
        }
    }

    /// Resize the emulator, keeping the read and match marks on their lines.
    pub(super) fn resize_screen(&mut self, rows: u16, cols: u16) {
        let fresh = self.unanswered_screen();
        let answered = self.waiting.prompts(&fresh, self.emu.scrolled()).is_empty();
        let mut marks = [self.agent.read_mark, self.agent.match_from.unwrap_or(0)];
        self.emu.resize_marked(rows, cols, &mut marks);
        self.agent.read_mark = marks[0];
        self.agent.match_from = self.agent.match_from.map(|_| marks[1]);
        // Reflow moves answered prompts, which stay answered.
        if answered {
            self.note_answered(Answer::All);
        }
    }

    /// Queue keystrokes in order and count them as activity.
    fn deliver(&mut self, keys: Vec<Keystrokes>) {
        let earliest = [self.input.last(), self.agent.settled];
        let now = Instant::now();
        let mut at = earliest.into_iter().flatten().fold(now, Instant::max);
        if let Some(answer) = keys.iter().filter_map(|(bytes, _)| answers(bytes)).max() {
            self.note_answered(answer);
        }
        for (bytes, pause) in keys {
            if pause {
                at += KEY_DELAY;
            }
            let interrupt = bytes == [0x03];
            self.push_input(bytes, at);
            if interrupt {
                at += KEY_DELAY;
            }
        }
        self.agent.settled = Some(at);
        self.agent.match_from = Some(self.emu.cursor_line() + 1);
        self.status.touch();
    }

    /// The text of the terminal, as asked.
    pub(super) fn read(&mut self, lines: Option<u32>, screen: bool, since_last: bool) -> Reply {
        let alternate_screen = self.emu.mode().contains(TermMode::ALT_SCREEN);
        let (lines, truncated) = if screen || alternate_screen {
            tail(trimmed(self.emu.screen_text()), MAX_LINES)
        } else if since_last {
            self.read_new()
        } else {
            let max = (lines.unwrap_or(DEFAULT_LINES) as usize).min(MAX_LINES);
            tail(trimmed(self.emu.text(0, usize::MAX)), max)
        };
        self.refresh();
        Reply::Text {
            lines,
            truncated,
            alternate_screen,
            state: self.status.state,
            reason: self.status.reason.clone(),
        }
    }

    /// Lines from the mark to the cursor; the mark moves to the cursor line.
    fn read_new(&mut self) -> (Vec<String>, bool) {
        let cursor = self.emu.cursor_line();
        let mut from = self.agent.read_mark;
        // The screen was cleared or reset above the mark.
        if from > cursor {
            from = self.emu.scrolled();
        }
        let history = self.emu.grid().total_lines() - self.emu.grid().screen_lines();
        let lost = from < self.emu.scrolled().saturating_sub(history as u64);
        let start = self.line_start(cursor);
        let mut lines = self.emu.text(from, usize::MAX);
        let below = self.emu.text(start, usize::MAX).len();
        lines.truncate((lines.len() + 1).saturating_sub(below.max(1)));
        self.agent.read_mark = start;
        let (lines, dropped) = tail(trimmed(lines), MAX_LINES);
        (lines, lost || dropped)
    }

    /// The first row of the logical line that holds the absolute row `row`.
    fn line_start(&self, mut row: u64) -> u64 {
        let grid = self.emu.grid();
        let last = Column(grid.columns() - 1);
        let oldest = -(grid.history_size() as i64);
        loop {
            let above = row as i64 - self.emu.scrolled() as i64 - 1;
            let wraps = above >= oldest
                && grid[Line(above as i32)][last]
                    .flags
                    .contains(Flags::WRAPLINE);
            if !wraps || row == 0 {
                return row;
            }
            row -= 1;
        }
    }

    /// Keep a connection until its condition holds.
    pub(super) fn start_wait(&mut self, client: u64, cond: WaitCond, timeout_ms: Option<u64>) {
        let cond = match cond {
            WaitCond::State(states) => Ok(Cond::State(states)),
            WaitCond::Match(source) => compile(&source).map(Cond::Match),
            WaitCond::Idle(ms) => Ok(Cond::Idle(Duration::from_millis(ms))),
        };
        match cond {
            Ok(cond) => {
                let timeout = timeout_ms.map(Duration::from_millis);
                let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
                self.agent.waiters.push(Waiter {
                    client,
                    cond,
                    deadline,
                });
                self.agent.next_check = None;
            }
            Err(e) => self.respond(client, Err(e)),
        }
    }

    /// Look at the prefill and the waits, at most every [`POLL`].
    pub(super) fn agent_tick(&mut self) {
        // Called after input is received and before it is written.
        if let Some(answer) = self.agent.answering.take() {
            self.note_answered(answer);
        }
        let now = Instant::now();
        let idle = self.agent.waiters.is_empty() && self.agent.prefill.is_none();
        if idle || self.agent.next_check.is_some_and(|at| at > now) {
            return;
        }
        self.agent.next_check = Some(now + POLL);
        self.type_prefill();
        self.check_waits();
    }

    /// Answer the waits that are over and forget those whose client left.
    pub(super) fn check_waits(&mut self) {
        for waiter in std::mem::take(&mut self.agent.waiters) {
            if self.clients.get(waiter.client).is_none() {
                continue;
            }
            match self.outcome(&waiter) {
                Some(outcome) => self.answer_wait(waiter.client, outcome),
                None => self.agent.waiters.push(waiter),
            }
        }
    }

    /// How a wait ends, if it does now.
    fn outcome(&mut self, waiter: &Waiter) -> Option<WaitOutcome> {
        let matched = match &waiter.cond {
            Cond::State(states) => {
                self.refresh();
                states.contains(&self.status.state)
            }
            Cond::Match(expression) => self.matches(expression),
            Cond::Idle(quiet) => self.status.active_at.elapsed() >= *quiet,
        };
        if matched {
            Some(WaitOutcome::Matched)
        } else if self.exit.is_some() {
            Some(WaitOutcome::Ended)
        } else {
            let late = waiter.deadline.is_some_and(|at| at <= Instant::now());
            late.then_some(WaitOutcome::Timeout)
        }
    }

    /// Whether a line since the last send, else on the screen, matches.
    fn matches(&self, expression: &Regex) -> bool {
        let lines = if self.emu.mode().contains(TermMode::ALT_SCREEN) {
            self.emu.screen_text()
        } else {
            let top = self.emu.scrolled();
            // A cursor far above the mark means the screen was cleared.
            let from = self.agent.match_from;
            let from = from.filter(|&at| at <= self.emu.cursor_line() + 1);
            self.emu.text(from.unwrap_or(top), usize::MAX)
        };
        lines.iter().rev().take(MATCH_LINES).any(|line| {
            let end = line.char_indices().nth(MATCH_COLUMNS);
            expression.is_match(&line[..end.map_or(line.len(), |(i, _)| i)])
        })
    }

    /// Send the answer of a wait.
    fn answer_wait(&mut self, client: u64, outcome: WaitOutcome) {
        self.refresh();
        let reply = Reply::Waited {
            outcome,
            state: self.status.state,
            reason: self.status.reason.clone(),
        };
        self.respond(client, Ok(reply));
    }

    /// Show the handoff on the screen and schedule the prefill.
    pub(super) fn begin_handoff(&mut self) {
        let Some(handoff) = &self.handoff else {
            return;
        };
        let mut banner = String::from("[nost] A step is handed to you.\r\n");
        if let Some(note) = &handoff.note {
            banner += &format!("[nost] note: {}\r\n", printable(note));
        }
        banner += &format!("[nost] command: {}\r\n", printable(&handoff.command));
        if handoff.prefill {
            let at = Instant::now() + PREFILL_LIMIT;
            self.agent.prefill = Some((handoff.command.clone(), at));
        }
        // The banner is far below a frame, and no terminal is attached yet.
        debug_assert!(banner.len() < proto::MAX_FRAME);
        self.emu.feed(banner.as_bytes());
        self.tracker.feed(banner.as_bytes());
    }

    /// Type the prefilled command, without Enter, once the shell is ready.
    fn type_prefill(&mut self) {
        let Some((_, limit)) = self.agent.prefill else {
            return;
        };
        let (_, canonical) = self.sample_echo();
        let quiet = self.status.active_at.elapsed() >= PREFILL_QUIET;
        let ready = !canonical && quiet && self.at_shell();
        if !ready && Instant::now() < limit {
            return;
        }
        if let Some((mut command, _)) = self.agent.prefill.take() {
            if self.emu.mode().contains(TermMode::BRACKETED_PASTE) {
                command = format!("\x1b[200~{command}\x1b[201~");
            }
            self.agent.line.dirty = true;
            self.push_input(command.into_bytes(), Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Peer, Running};
    use super::*;
    use crate::proto::Request;
    use crate::spawn::Handoff;

    /// A shell whose policy refuses only `rm -rf`.
    fn shell() -> Running {
        Running::launch(None, None, &[("NOST_TEST_POLICY", "1")])
    }

    /// Text then Enter.
    fn line(text: &str) -> Vec<SendItem> {
        vec![SendItem::Text(text.into()), SendItem::Enter]
    }

    /// One text without Enter.
    fn text(text: &str) -> Vec<SendItem> {
        vec![SendItem::Text(text.into())]
    }

    /// One key.
    fn key(name: &str) -> Vec<SendItem> {
        vec![SendItem::Key(name.into())]
    }

    /// Send to the session.
    fn send(s: &Running, items: Vec<SendItem>, full: bool) -> Result<Reply, Error> {
        s.request("t", &Request::Send { items, full })
    }

    /// The message of a refused limited send.
    fn refusal(s: &Running, items: Vec<SendItem>) -> String {
        let error = send(s, items, false).unwrap_err();
        assert_eq!(error.code, Code::Refused, "{}", error.msg);
        error.msg
    }

    /// Read lines, with their truncation and alternate screen marks.
    fn read(
        s: &Running,
        lines: Option<u32>,
        screen: bool,
        since_last: bool,
    ) -> (Vec<String>, bool) {
        let request = Request::Read {
            lines,
            screen,
            since_last,
        };
        match s.request("t", &request).unwrap() {
            Reply::Text {
                lines, truncated, ..
            } => (lines, truncated),
            other => panic!("unexpected reply {other:?}"),
        }
    }

    /// Wait and give the outcome.
    fn wait(s: &Running, cond: WaitCond, timeout_ms: u64) -> WaitOutcome {
        let request = Request::Wait {
            cond,
            timeout_ms: Some(timeout_ms),
        };
        match s.request("t", &request).unwrap() {
            Reply::Waited { outcome, .. } => outcome,
            other => panic!("unexpected reply {other:?}"),
        }
    }

    /// Wait for a line matching `expression`.
    fn found(s: &Running, expression: &str) {
        let outcome = wait(s, WaitCond::Match(expression.into()), 20_000);
        assert_eq!(outcome, WaitOutcome::Matched, "{expression}");
    }

    /// A full send runs; without an injected verdict the real check decides.
    #[test]
    fn full_runs_and_the_real_check_is_called() {
        let s = Running::spawn(None);
        // No walker lets an unclosed quote through.
        refusal(&s, line("echo 'abc"));
        send(&s, line("echo $((6*7))"), true).unwrap();
        found(&s, "^42$");
    }

    /// Limited text is checked as the whole unentered line.
    #[test]
    fn limited_checks_the_joined_line() {
        let s = shell();
        send(&s, line("echo $((6*7))"), false).unwrap();
        found(&s, "^42$");
        let message = refusal(&s, line("rm -rf /nonexistent"));
        assert!(message.contains("'test rule': test reason"), "{message}");
        send(&s, text("rm -r"), false).unwrap();
        assert!(refusal(&s, text("f /nonexistent")).contains("test rule"));
        send(&s, key("ctrl-u"), false).unwrap();
        send(&s, line("echo cle\\"), false).unwrap_err();
        assert!(refusal(&s, text("a\u{15}b")).contains("control character"));
    }

    /// Typed or unchecked input blocks limited mode until the line is entered.
    #[test]
    fn a_dirty_line_is_refused() {
        let s = shell();
        let mut peer = s.attach(24, 80, false);
        peer.send(proto::INPUT, b"ec");
        peer.expect("ec");
        for items in [text("x"), vec![SendItem::Enter], key("ctrl-u")] {
            assert!(refusal(&s, items).contains("dirty line"));
        }
        peer.send(proto::INPUT, b"ho\r");
        send(&s, text("echo a"), false).unwrap();
        send(&s, text("echo b"), true).unwrap();
        assert!(refusal(&s, vec![SendItem::Enter]).contains("dirty line"));
        send(&s, key("ctrl-c"), false).unwrap();
        send(&s, line("echo ok"), false).unwrap();
    }

    /// Editing keys need a program other than the shell; others need `--full`.
    #[test]
    fn keys() {
        let s = shell();
        assert!(refusal(&s, key("up")).contains("history"));
        assert!(refusal(&s, key("ctrl-a")).contains("needs --full"));
        let unknown = send(&s, key("hyper"), true).unwrap_err();
        assert_eq!(unknown.code, Code::Usage);
        let cat = Running::launch(
            Some(vec!["cat".into(), "-v".into()]),
            None,
            &[("NOST_TEST_POLICY", "1")],
        );
        send(&cat, key("up"), false).unwrap();
        send(&cat, vec![SendItem::Key("enter".into())], false).unwrap();
        found(&cat, r"\^\[\[A");
        assert_eq!(key_bytes("up", true).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes("ctrl-c", false).unwrap(), [3]);
    }

    /// A password is never typed by limited agents, nor shown to them.
    #[test]
    fn password_prompt() {
        let s = shell();
        let script = "stty -echo; printf 'Password: '; read p; stty echo; echo; echo got";
        send(&s, line(script), false).unwrap();
        s.until(|i| i.reason.as_deref() == Some("password prompt"));
        assert!(refusal(&s, line("hello")).contains("password prompt"));
        let mut peer = s.attach(24, 80, false);
        peer.send(proto::INPUT, b"s3cret\r");
        found(&s, "^got$");
        for (lines, screen, since) in [
            (None, false, false),
            (None, true, false),
            (None, false, true),
        ] {
            assert!(
                !read(&s, lines, screen, since)
                    .0
                    .join("\n")
                    .contains("s3cret")
            );
        }
    }

    /// `--full` can be turned off by the project.
    #[test]
    fn full_can_be_turned_off() {
        let s = shell();
        let file = "[policy]\nallow_full_from_agents = false\n";
        std::fs::write(s.dir.path().join(".nost.toml"), file).unwrap();
        let error = send(&s, line("echo"), true).unwrap_err();
        assert!(
            error.msg.contains("allow_full_from_agents"),
            "{}",
            error.msg
        );
    }

    /// Last lines, screen, and each new line exactly once.
    #[test]
    fn reads() {
        let s = Running::start("seq 100; echo end1; read x; seq 101 200; echo end2; cat");
        found(&s, "end1");
        let (lines, truncated) = read(&s, Some(2), false, false);
        assert_eq!(
            (lines, truncated),
            (vec!["100".into(), "end1".into()], true)
        );
        assert_eq!(read(&s, None, false, false).0.len(), 50);
        assert_eq!(read(&s, None, true, false).0.len(), 23);
        let mut all = read(&s, None, false, true).0;
        send(&s, line(""), true).unwrap();
        found(&s, "end2");
        all.extend(read(&s, None, false, true).0);
        let mut wanted: Vec<String> = (1..=100).map(|n| n.to_string()).collect();
        wanted.extend(["end1".into(), String::new()]);
        wanted.extend((101..=200).map(|n| n.to_string()));
        wanted.push("end2".into());
        assert_eq!(all, wanted);
        assert!(read(&s, None, false, true).0.is_empty());
    }

    /// Waits end on a match, a state, silence, a timeout or the end.
    #[test]
    fn waits() {
        let s = Running::start("read x; echo READY; read y; exit 0");
        let ready = || WaitCond::Match("READY".into());
        assert_eq!(wait(&s, ready(), 100), WaitOutcome::Timeout);
        assert_eq!(wait(&s, WaitCond::Idle(200), 20_000), WaitOutcome::Matched);
        send(&s, line(""), true).unwrap();
        assert_eq!(wait(&s, ready(), 20_000), WaitOutcome::Matched);
        let bad = Request::Wait {
            cond: WaitCond::Match("(".into()),
            timeout_ms: None,
        };
        assert_eq!(s.request("t", &bad).unwrap_err().code, Code::Usage);
        let mut peer = s.connect("t");
        let never = Request::Wait {
            cond: WaitCond::Match("never".into()),
            timeout_ms: None,
        };
        peer.send(proto::REQUEST, &serde_json::to_vec(&never).unwrap());
        send(&s, line(""), true).unwrap();
        assert!(ended(&mut peer));
        let done = WaitCond::State(vec![State::Done]);
        assert_eq!(wait(&s, done, 20_000), WaitOutcome::Matched);
        assert_eq!(send(&s, line(""), true).unwrap_err().code, Code::Ended);
    }

    /// Whether the response of a wait says the session ended.
    fn ended(peer: &mut Peer) -> bool {
        let (_, payload) = peer.next().expect("no response");
        String::from_utf8_lossy(&payload).contains("\"ended\"")
    }

    /// A handoff of `command`.
    fn handoff(command: &str, prefill: bool, env: &[(&str, &str)]) -> Running {
        let handoff = Handoff {
            command: command.into(),
            prefill,
            note: Some("check\u{1b}it".into()),
        };
        Running::launch(None, Some(handoff), env)
    }

    /// A handed command runs at once, behind a banner, and waits for the human.
    #[test]
    fn handoff_runs_the_command() {
        let s = handoff(
            "read x; echo \"got $x\"",
            false,
            &[("NOST_TEST_POLICY", "1")],
        );
        s.until(|i| i.reason.as_deref() == Some("handoff"));
        let screen = read(&s, None, true, false).0.join("\n");
        assert!(screen.contains("note: check^[it"), "{screen}");
        assert!(screen.contains("command: read x"), "{screen}");
        assert!(refusal(&s, line("y")).contains("handoff pending"));
        let mut peer = s.attach(24, 80, false);
        s.until(|i| i.reason.as_deref() == Some("handoff"));
        peer.send(proto::INPUT, b"yes\r");
        peer.expect("got yes");
        s.until(|i| i.state == State::Done);
    }

    /// A prefilled command is typed, not run, until the human presses Enter.
    #[test]
    fn handoff_prefill() {
        for program in ["/bin/sh", "/bin/bash"] {
            let env = [("SHELL", program), ("NOST_TEST_POLICY", "1")];
            let s = handoff("echo $((6*7))", true, &env);
            found(&s, r"[$#] echo \$\(\(6\*7\)\)");
            assert!(!read(&s, None, true, false).0.contains(&"42".into()));
            assert!(refusal(&s, vec![SendItem::Enter]).contains("handoff pending"));
            let mut peer = s.attach(24, 80, false);
            peer.send(proto::INPUT, b"\r");
            found(&s, "^42$");
            s.until(|i| i.reason.as_deref() != Some("handoff"));
        }
    }

    /// A prefill cannot carry what would press Enter.
    #[test]
    fn handoff_is_validated() {
        let spec = |command: &str, prefill| SessionSpec {
            name: "t".into(),
            group: None,
            dir: "/".into(),
            command: None,
            rows: 24,
            cols: 80,
            handoff: Some(Handoff {
                command: command.into(),
                prefill,
                note: None,
            }),
        };
        assert!(prepare(&mut spec("a\nb", true)).is_err());
        assert!(prepare(&mut spec("", false)).is_err());
        let mut run = spec("a\nb", false);
        prepare(&mut run).unwrap();
        assert_eq!(run.command.unwrap(), ["/bin/sh", "-c", "a\nb"]);
    }
}
