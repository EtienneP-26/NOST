//! Overlay menu to switch sessions and show help.
//!
//! The menu only turns a size and a list into bytes, and input bytes into a
//! [`MenuResult`]. The attach loop does the I/O and restores the screen with a
//! repaint from the session.

use crate::config::Keys;
use crate::proto::SessionInfo;
use crate::seq::{self, clip, columns};

/// Hide the cursor, and neutralise every mode of the program that would move or
/// restyle the text of the menu. The repaint of the session restores them.
const PREPARE: &str = "\x1b[?25l\x1b[?6l\x1b[?7l\x1b[?2026l\x1b[4l\x1b(B\x0f\x1b]8;;\x1b\\\x1b[0m";

/// What the menu wants after some input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuResult {
    /// Stay open; draw again.
    Pending,
    /// Close and stay in the current session.
    Close,
    /// Switch to the session of this name.
    Pick(String),
}

/// A key that means something to the menu.
#[derive(Debug, Clone, Copy)]
enum Key {
    Digit(char),
    Enter,
    Erase,
    Cancel,
}

/// The session list or the help, drawn over the screen.
pub struct Menu {
    title: &'static str,
    /// One line for each session, or for each line of help.
    lines: Vec<String>,
    /// Names that the numbers pick, in order; empty for the help.
    names: Vec<String>,
    current: String,
    /// Digits typed so far.
    typed: String,
    page: usize,
    /// Inside a bracketed paste, which the menu ignores.
    pasting: bool,
    /// Input that came after the key that ended the menu.
    leftover: Vec<u8>,
    rows: u16,
    cols: u16,
}

impl Menu {
    /// The numbered list of the sessions, `current` being the attached one.
    pub fn switch(sessions: Vec<SessionInfo>, current: &str, rows: u16, cols: u16) -> Self {
        let lines = entries(&sessions, current, usize::from(cols));
        let names = sessions.into_iter().map(|s| s.name).collect();
        Self {
            names,
            current: current.into(),
            ..Self::new("Sessions", lines, rows, cols)
        }
    }

    /// The keys that follow the prefix.
    pub fn help(keys: &Keys, rows: u16, cols: u16) -> Self {
        Self::new("Help", help_lines(keys), rows, cols)
    }

    /// A menu on its first page, with nothing to pick.
    fn new(title: &'static str, lines: Vec<String>, rows: u16, cols: u16) -> Self {
        Self {
            title,
            lines,
            names: Vec::new(),
            current: String::new(),
            typed: String::new(),
            page: 0,
            pasting: false,
            leftover: Vec::new(),
            rows,
            cols,
        }
    }

    /// Bytes that draw the whole menu. They never scroll the terminal.
    pub fn draw(&self) -> Vec<u8> {
        let mut out = PREPARE.to_owned();
        let text = self.page_text();
        for row in 0..usize::from(self.rows) {
            out.push_str(&format!("\x1b[{};1H\x1b[2K", row + 1));
            if let Some(line) = text.get(row) {
                out.push_str(&clip(line, usize::from(self.cols)));
            }
        }
        out.into_bytes()
    }

    /// The title, the lines of the current page and the hint.
    fn page_text(&self) -> Vec<String> {
        let size = self.page_size();
        let mut title = self.title.to_owned();
        if self.pages() > 1 {
            title.push_str(&format!(" {}/{} (0: next)", self.page + 1, self.pages()));
        }
        let body = self.lines.iter().skip(self.page * size).take(size);
        let mut text = vec![title];
        text.extend(body.cloned());
        text.push(self.hint());
        text
    }

    /// What can be typed now.
    fn hint(&self) -> String {
        if self.names.is_empty() {
            "Enter or q: close".into()
        } else if self.names.len() <= 9 {
            "Number: switch  q: close".into()
        } else {
            format!("Number, Enter  q: close > {}", self.typed)
        }
    }

    /// Lines that fit between the title and the hint.
    fn page_size(&self) -> usize {
        usize::from(self.rows).saturating_sub(2).max(1)
    }

    /// Number of pages, at least one.
    fn pages(&self) -> usize {
        self.lines.len().div_ceil(self.page_size()).max(1)
    }

    /// Take the next bytes typed by the user.
    pub fn input(&mut self, b: &[u8]) -> MenuResult {
        if seq::is_terminal_reply(b) {
            return MenuResult::Pending;
        }
        let mut rest = b;
        while !rest.is_empty() {
            let (sequence, after) = rest.split_at(sequence_len(rest));
            rest = after;
            let result = self.sequence(sequence);
            if result != MenuResult::Pending {
                self.leftover = rest.to_vec();
                return result;
            }
        }
        MenuResult::Pending
    }

    /// Take the input typed after the menu ended, meant for the program.
    pub fn leftover(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.leftover)
    }

    /// Handle one byte or one escape sequence.
    fn sequence(&mut self, sequence: &[u8]) -> MenuResult {
        match sequence {
            b"\x1b[200~" => self.pasting = true,
            b"\x1b[201~" => self.pasting = false,
            _ if !self.pasting => {
                if let Some(key) = key(sequence) {
                    return self.press(key);
                }
            }
            _ => {}
        }
        MenuResult::Pending
    }

    /// Act on one key.
    fn press(&mut self, key: Key) -> MenuResult {
        match key {
            Key::Cancel => return MenuResult::Close,
            Key::Enter if self.typed.is_empty() => return MenuResult::Close,
            Key::Enter => return self.pick(),
            Key::Erase => {
                self.typed.pop();
            }
            Key::Digit('0') if self.typed.is_empty() => {
                self.page = (self.page + 1) % self.pages();
            }
            Key::Digit(digit) if !self.names.is_empty() && self.typed.len() < 4 => {
                self.typed.push(digit);
                if self.names.len() <= 9 {
                    return self.pick();
                }
            }
            Key::Digit(_) => {}
        }
        MenuResult::Pending
    }

    /// The session of the typed number; a number out of range is forgotten.
    fn pick(&mut self) -> MenuResult {
        let number: usize = std::mem::take(&mut self.typed).parse().unwrap_or(0);
        match number.checked_sub(1).and_then(|i| self.names.get(i)) {
            Some(name) if *name == self.current => MenuResult::Close,
            Some(name) => MenuResult::Pick(name.clone()),
            None => MenuResult::Pending,
        }
    }
}

/// One line for each session: mark, number, name, state and reason.
fn entries(sessions: &[SessionInfo], current: &str, cols: usize) -> Vec<String> {
    let digits = sessions.len().to_string().len();
    let names: Vec<String> = sessions.iter().map(|s| seq::printable(&s.name)).collect();
    // Long names are cut so that the state stays on the screen.
    let room = cols.saturating_sub(digits + 10).max(4);
    let longest = names.iter().map(|n| columns(n)).max().unwrap_or(0);
    let width = longest.min(room);
    let numbered = sessions.iter().zip(&names).enumerate();
    numbered
        .map(|(i, (session, name))| {
            let mark = if session.name == current { '*' } else { ' ' };
            let name = clip(name, width);
            let pad = " ".repeat(width.saturating_sub(columns(&name)));
            let reason = seq::printable(session.reason.as_deref().unwrap_or_default());
            let state = session.state.name();
            format!("{mark}{:>digits$} {name}{pad} {state:<7} {reason}", i + 1)
        })
        .collect()
}

/// The help text, short enough for a phone.
fn help_lines(keys: &Keys) -> Vec<String> {
    let letter = char::from(keys.prefix ^ 0x40).to_ascii_lowercase();
    let prefix = format!("ctrl-{letter}");
    let key = |c: char| seq::printable(&c.to_string());
    vec![
        format!("Press {prefix}, then:"),
        format!("  {}  switch session", key(keys.switch)),
        format!("  {}  detach", key(keys.detach)),
        format!("  {}  this help", key(keys.help)),
        format!("{prefix} twice sends it"),
    ]
}

/// Length of the byte or escape sequence at the start of `b`, which is not empty.
fn sequence_len(b: &[u8]) -> usize {
    let len = match b {
        // A legacy mouse report: its three bytes may look like digits.
        [0x1b, b'[', b'M', ..] => 6,
        [0x1b, b'[', rest @ ..] => end_of(rest, |c| (0x40..=0x7e).contains(&c)) + 2,
        // OSC and DCS end with BEL or with the backslash of ST.
        [0x1b, b']' | b'P', rest @ ..] => end_of(rest, |c| c == 0x07 || c == b'\\') + 2,
        [0x1b, b'O', _, ..] => 3,
        [0x1b, _, ..] => 2,
        _ => 1,
    };
    len.min(b.len())
}

/// Length of `rest` up to and with the first byte that ends a sequence.
fn end_of(rest: &[u8], last: impl Fn(u8) -> bool) -> usize {
    rest.iter()
        .position(|&c| last(c))
        .map_or(rest.len(), |at| at + 1)
}

/// The meaning of one sequence, in any keyboard mode of the terminal.
fn key(sequence: &[u8]) -> Option<Key> {
    match sequence {
        [0x1b] | [0x03] => Some(Key::Cancel),
        [byte] => plain_key(char::from(*byte)),
        // The application keypad.
        [0x1b, b'O', b'M'] => Some(Key::Enter),
        [0x1b, b'O', digit @ b'p'..=b'y'] => Some(Key::Digit(char::from(digit - b'p' + b'0'))),
        _ => extended_key(sequence),
    }
}

/// The meaning of a kitty or `modifyOtherKeys` sequence.
fn extended_key(sequence: &[u8]) -> Option<Key> {
    let event = seq::decode_key(sequence)?;
    if event.kind == seq::KeyKind::Release || event.alt {
        return None;
    }
    if event.ctrl {
        return (event.code == 'c').then_some(Key::Cancel);
    }
    match u32::from(event.code) {
        27 => Some(Key::Cancel),
        // Kitty codes of the keypad digits and of keypad Enter.
        code @ 57399..=57408 => char::from_digit(code - 57399, 10).map(Key::Digit),
        57414 => Some(Key::Enter),
        _ => plain_key(event.code),
    }
}

/// The meaning of one character.
fn plain_key(c: char) -> Option<Key> {
    match c {
        '0'..='9' => Some(Key::Digit(c)),
        '\r' | '\n' => Some(Key::Enter),
        '\x08' | '\x7f' => Some(Key::Erase),
        'q' => Some(Key::Cancel),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};

    use super::*;
    use crate::cmd::list::fake;
    use crate::emu::Emulator;
    use crate::replay;
    use crate::seq::Tracker;

    /// Sessions with the given names, the first being the current one.
    fn menu(names: &[&str], rows: u16, cols: u16) -> Menu {
        let sessions = names.iter().map(|n| fake::info(n, None)).collect();
        Menu::switch(sessions, names[0], rows, cols)
    }

    /// `count` sessions called `s1`, `s2` and so on.
    fn many(count: usize, rows: u16) -> Menu {
        let names: Vec<String> = (1..=count).map(|i| format!("s{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        menu(&names, rows, 30)
    }

    /// The screen of an empty terminal after the menu is drawn.
    fn screen(menu: &Menu) -> Vec<String> {
        let mut emu = Emulator::new(menu.rows, menu.cols, 100);
        emu.feed(&menu.draw());
        emu.screen_text()
    }

    /// Every cell, the history size, the cursor, the modes and the title.
    fn state(emu: &Emulator) -> impl PartialEq + std::fmt::Debug {
        let grid = emu.grid();
        let mut cells = Vec::new();
        for line in -(grid.history_size() as i32)..24 {
            for column in 0..30 {
                let cell = &grid[Line(line)][Column(column)];
                let link = cell.hyperlink().map(|l| l.uri().to_owned());
                cells.push((cell.c, cell.fg, cell.bg, cell.flags, link));
            }
        }
        let cursor = (grid.cursor.point, grid.cursor.input_needs_wrap);
        let pen = (grid.cursor.template.fg, grid.cursor.template.flags);
        let style = (
            emu.mode(),
            emu.cursor_style(),
            emu.title().map(str::to_owned),
        );
        (cells, grid.history_size(), cursor, pen, style)
    }

    /// Draw over a program, repaint, and compare with the program alone.
    fn restores(input: &[u8]) {
        let (mut session, mut terminal) = (Emulator::new(24, 30, 100), Emulator::new(24, 30, 100));
        let mut tracker = Tracker::default();
        session.feed(input);
        terminal.feed(input);
        tracker.feed(input);
        let history = terminal.grid().history_size();
        terminal.feed(&many(30, 24).draw());
        assert_eq!(terminal.grid().history_size(), history, "scrolled");
        terminal.feed(&replay::repaint(&mut session, &tracker));
        assert_eq!(state(&terminal), state(&session));
    }

    #[test]
    fn repaint_restores_the_screen() {
        restores("line\r\n".repeat(40).as_bytes());
        restores(b"\x1b[31;1mred \x1b]8;;http://a\x1b\\link\x1b[5;20r\x1b[?6h\x1b[4h\x1b(0qq");
        restores(b"\x1b[?2004h\x1b[?1000h\x1b[?1h\x1b=\x1b[?25l\x1b[5 q\x1b]2;t\x07x");
        restores("\x1b[24;1H\u{4e2d}".repeat(3).as_bytes());
        restores(b"\x1b[24;1H123456789012345678901234567890");
        restores(b"before\x1b[?1049h\x1b[2;3Hfull screen program");
    }

    #[test]
    fn draw_never_uses_the_alternate_screen_or_scrolls() {
        let bytes = String::from_utf8(many(50, 24).draw()).unwrap();
        for forbidden in ["1049", "\x1b[2J", "\n", "\r", "\x1b7"] {
            assert!(!bytes.contains(forbidden), "{forbidden:?}");
        }
    }

    #[test]
    fn fits_a_small_screen_with_wide_names() {
        let wide = "\u{4e2d}".repeat(40);
        let list = menu(&["web", &wide, "a\x1bb"], 24, 30);
        let text = screen(&list);
        assert!(text[1].starts_with("*1 web"), "{text:?}");
        assert!(
            text[2].contains('~') && text[2].contains("idle"),
            "{text:?}"
        );
        assert!(text[3].contains("a^[b"), "{text:?}");
        assert!(list.page_text().iter().all(|l| columns(&clip(l, 30)) <= 30));
    }

    #[test]
    fn pages_when_taller_than_the_screen() {
        let mut list = many(30, 24);
        assert!(screen(&list)[0].contains("1/2"));
        assert!(screen(&list)[22].contains("22 s22"));
        assert_eq!(list.input(b"0"), MenuResult::Pending);
        assert!(screen(&list)[1].contains("23 s23"));
        assert_eq!(list.input(b"0"), MenuResult::Pending);
        assert!(screen(&list)[1].contains(" 1 s1"));
    }

    #[test]
    fn digits_pick_at_once_up_to_nine_sessions() {
        let mut list = many(9, 24);
        assert_eq!(list.input(b"3"), MenuResult::Pick("s3".into()));
        assert_eq!(list.input(b"1"), MenuResult::Close);
        assert_eq!(many(3, 24).input(b"7"), MenuResult::Pending);
    }

    #[test]
    fn enter_confirms_above_nine_sessions() {
        let mut list = many(12, 24);
        assert_eq!(list.input(b"1"), MenuResult::Pending);
        assert_eq!(list.input(b"3\x7f2\r"), MenuResult::Pick("s12".into()));
        assert_eq!(list.input(b"99\r"), MenuResult::Pending);
        assert_eq!(list.input(b"\r"), MenuResult::Close);
    }

    #[test]
    fn closing_keys_in_every_encoding() {
        let keys: [&[u8]; 7] = [
            b"q",
            b"\x1b",
            b"\r",
            b"\x1b[27u",
            b"\x1b[13u",
            b"\x1b[27;5;99~",
            b"\x1bOM",
        ];
        for key in keys {
            assert_eq!(many(3, 24).input(key), MenuResult::Close, "{key:?}");
        }
        assert_eq!(
            many(3, 24).input(b"\x1b[50u"),
            MenuResult::Pick("s2".into())
        );
        assert_eq!(many(3, 24).input(b"\x1bOr"), MenuResult::Pick("s2".into()));
    }

    #[test]
    fn replies_mouse_paste_and_releases_are_ignored() {
        let noise: [&[u8]; 6] = [
            b"\x1b[24;80R",
            b"\x1b[<0;2;2M",
            b"\x1b[M 22",
            b"\x1b[200~2q\r\x1b[201~",
            b"\x1b[50;1:3u",
            b"\x1b]11;rgb:2/2/2\x07x",
        ];
        for bytes in noise {
            assert_eq!(many(3, 24).input(bytes), MenuResult::Pending, "{bytes:?}");
        }
    }

    #[test]
    fn help_shows_the_keys() {
        let mut help = Menu::help(&Keys::default(), 24, 30);
        let text = screen(&help).join("\n");
        assert!(
            text.contains("ctrl-\\") && text.contains("detach"),
            "{text}"
        );
        assert_eq!(help.input(b"1"), MenuResult::Pending);
        assert_eq!(help.input(b"q"), MenuResult::Close);
    }
}
