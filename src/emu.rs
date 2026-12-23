//! Headless terminal that keeps the screen and history of a session.

use std::cell::RefCell;
use std::rc::Rc;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{
    CursorStyle, Handler, KeyboardModes, KeyboardModesApplyBehavior, Processor,
};

use crate::seq::Tracker;

/// Most bytes parsed between two looks at the history size.
const CHUNK: usize = 2048;
/// Lines kept above the limit before the history is trimmed.
const SLACK: usize = 1024;
/// Room above the limit, so that one chunk never fills the history unseen.
const HEADROOM: usize = 1 << 16;
/// Longest control string handed to the parser, whose buffer has no bound.
const STRING_MAX: usize = 16 << 20;
/// Part of a control string already seen when the tracker overflows.
const OVERFLOW_AT: usize = 1 << 20;
/// Largest number of rows or columns.
const SIDE_MAX: u16 = 4096;
const CAN: u8 = 0x18;

/// Collects the events the terminal raises while parsing.
#[derive(Clone, Default)]
struct Listener(Rc<RefCell<Vec<Event>>>);

impl EventListener for Listener {
    /// Queues the event until the current chunk is done.
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

/// Screen size in the form the terminal asks for.
struct Size {
    rows: usize,
    cols: usize,
}

impl Size {
    /// Builds a size, forced into the range the terminal supports.
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows: rows.clamp(1, SIDE_MAX).into(),
            cols: cols.clamp(2, SIDE_MAX).into(),
        }
    }
}

impl Dimensions for Size {
    /// Lines of a fresh grid: the screen only.
    fn total_lines(&self) -> usize {
        self.rows
    }

    /// Lines on screen.
    fn screen_lines(&self) -> usize {
        self.rows
    }

    /// Cells per line.
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Terminal settings for a history of `scrollback` lines.
fn config(scrollback: usize) -> Config {
    Config {
        scrolling_history: scrollback.saturating_add(HEADROOM),
        kitty_keyboard: true,
        osc52: Osc52::Disabled,
        ..Config::default()
    }
}

/// Terminal state of one session, fed with the program's output.
pub struct Emulator {
    term: Term<Listener>,
    parser: Processor,
    events: Listener,
    replies: Vec<u8>,
    title: Option<String>,
    /// Lines that have left the top of the primary screen.
    scrolled: u64,
    /// History size of the primary screen when last counted.
    history: usize,
    limit: usize,
    tracker: Tracker,
    /// Bytes of an oversized control string parsed so far.
    oversize: usize,
    skipping: bool,
}

impl Emulator {
    /// Creates an empty terminal keeping about `scrollback` lines of history.
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        let events = Listener::default();
        Self {
            term: Term::new(config(scrollback), &Size::new(rows, cols), events.clone()),
            parser: Processor::new(),
            events,
            replies: Vec::new(),
            title: None,
            scrolled: 0,
            history: 0,
            limit: scrollback,
            tracker: Tracker::default(),
            oversize: 0,
            skipping: false,
        }
    }

    /// Applies program output to the terminal.
    pub fn feed(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(CHUNK) {
            let chunk = self.skip_string(chunk);
            if !chunk.is_empty() {
                self.parse(chunk);
                self.bound_string(chunk);
            }
        }
    }

    /// Drops the rest of an oversized string and returns what follows it.
    fn skip_string<'a>(&mut self, chunk: &'a [u8]) -> &'a [u8] {
        if !self.skipping {
            return chunk;
        }
        for (i, byte) in chunk.iter().enumerate() {
            self.tracker.feed(std::slice::from_ref(byte));
            if self.tracker.is_ground() {
                self.skipping = false;
                return &chunk[i + 1..];
            }
        }
        &[]
    }

    /// Parses one chunk, then collects its events and counts its lines.
    fn parse(&mut self, chunk: &[u8]) {
        let was_alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        self.parser.advance(&mut self.term, chunk);
        // Nothing is drawn here, so synchronised updates are applied at once.
        if self.parser.sync_bytes_count() > 0 {
            self.parser.stop_sync(&mut self.term);
        }
        self.drain_events();
        // Reading the primary history under the alternate screen costs a copy,
        // so it is done only when the screen has just been switched.
        if !was_alt || !self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.count_lines();
        }
    }

    /// Cancels a control string that has grown past [`STRING_MAX`].
    fn bound_string(&mut self, chunk: &[u8]) {
        self.tracker.feed(chunk);
        if !self.tracker.overflowed() {
            self.oversize = 0;
            return;
        }
        self.oversize += chunk.len();
        if self.oversize > STRING_MAX - OVERFLOW_AT {
            self.parse(&[CAN]);
            self.oversize = 0;
            self.skipping = true;
        }
    }

    /// Keeps the replies and the title out of the queued events.
    fn drain_events(&mut self) {
        for event in self.events.0.take() {
            match event {
                Event::PtyWrite(text) => self.replies.extend_from_slice(text.as_bytes()),
                Event::Title(title) => self.title = Some(title),
                Event::ResetTitle => self.title = None,
                _ => {}
            }
        }
    }

    /// Adds the growth of the primary history to the counter and trims it.
    fn count_lines(&mut self) {
        let size = self.with_primary(Grid::history_size);
        self.scrolled += size.saturating_sub(self.history) as u64;
        self.history = size;
        if size > self.limit.saturating_add(SLACK) {
            self.trim();
        }
    }

    /// Cuts the primary history back to the limit.
    fn trim(&mut self) {
        let limit = self.limit;
        self.on_primary(|term| {
            term.grid_mut().update_history(limit);
            let room = limit.saturating_add(HEADROOM);
            term.grid_mut().update_history(room);
        });
        self.history = limit;
    }

    /// Runs `f` with the primary screen active, then restores the other one.
    fn on_primary<R>(&mut self, f: impl FnOnce(&mut Term<Listener>) -> R) -> R {
        if !self.term.mode().contains(TermMode::ALT_SCREEN) {
            return f(&mut self.term);
        }
        // Switching back clears the alternate grid, hence the copy.
        let alternate = self.term.grid().clone();
        let keyboard = keyboard_modes(self.mode());
        self.term.swap_alt();
        let result = f(&mut self.term);
        self.term.swap_alt();
        *self.term.grid_mut() = alternate;
        // Switching keeps only the pushed keyboard flags, not those set directly.
        self.term
            .set_keyboard_mode(keyboard, KeyboardModesApplyBehavior::Replace);
        result
    }

    /// Changes the screen size; the line counter is then approximate.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.term.resize(Size::new(rows, cols));
        self.drain_events();
        self.count_lines();
    }

    /// Takes the answers the terminal owes the program.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    /// Title last set by the program.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Terminal modes in force.
    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Grid of the screen in use, with its history and cursor.
    pub fn grid(&self) -> &Grid<Cell> {
        self.term.grid()
    }

    /// Cursor shape and blinking asked for by the program.
    pub fn cursor_style(&self) -> CursorStyle {
        self.term.cursor_style()
    }

    /// Absolute index of the first screen row.
    pub fn scrolled(&self) -> u64 {
        self.scrolled
    }

    /// Absolute index of the cursor row.
    pub fn cursor_line(&self) -> u64 {
        self.scrolled + self.grid().cursor.point.line.0.max(0) as u64
    }

    /// Up to `max` logical lines starting at the absolute row `from_line`,
    /// ending at the cursor or at the last row with text, whichever is lower.
    pub fn text(&self, from_line: u64, max: usize) -> Vec<String> {
        let grid = self.grid();
        let oldest = self.scrolled.saturating_sub(grid.history_size() as u64);
        let skipped = from_line.max(oldest) - oldest;
        let first = -(grid.history_size() as i64) + i64::try_from(skipped).unwrap_or(i64::MAX / 2);
        let cursor = i64::from(grid.cursor.point.line.0);
        let last = cursor.max(i64::from(self.last_row()) - 1);
        logical_lines(grid, first, last, max)
    }

    /// The screen, one string per row.
    pub fn screen_text(&self) -> Vec<String> {
        (0..self.grid().screen_lines())
            .map(|row| row_text(self.grid(), Line(row as i32)))
            .collect()
    }

    /// The row that holds the cursor.
    pub fn last_line(&self) -> String {
        row_text(self.grid(), self.grid().cursor.point.line)
    }

    /// Resizes like [`Self::resize`] and moves the absolute rows in `marks`
    /// to where reflow took their lines.
    pub fn resize_marked(&mut self, rows: u16, cols: u16, marks: &mut [u64]) {
        let top = self.scrolled as i64;
        let behind: Vec<_> = marks
            .iter()
            .map(|&mark| self.with_primary(|grid| lines_behind(grid, mark as i64 - top)))
            .collect();
        self.resize(rows, cols);
        let top = self.scrolled as i64;
        for (mark, behind) in marks.iter_mut().zip(behind) {
            let row = self.with_primary(|grid| row_behind(grid, behind));
            *mark = (top + row).max(0) as u64;
        }
    }

    /// Number, from 1, of the last screen row with text; 1 on a blank screen.
    pub fn last_row(&self) -> u16 {
        let rows = self.screen_text();
        let last = rows.iter().rposition(|row| !row.is_empty());
        last.map_or(1, |row| row as u16 + 1)
    }

    /// Runs `f` on the primary screen, even while the alternate one is shown.
    pub fn with_primary<R>(&mut self, f: impl FnOnce(&Grid<Cell>) -> R) -> R {
        self.on_primary(|term| f(term.grid()))
    }
}

/// The kitty keyboard flags of a terminal mode.
fn keyboard_modes(mode: TermMode) -> KeyboardModes {
    [
        (
            TermMode::DISAMBIGUATE_ESC_CODES,
            KeyboardModes::DISAMBIGUATE_ESC_CODES,
        ),
        (
            TermMode::REPORT_EVENT_TYPES,
            KeyboardModes::REPORT_EVENT_TYPES,
        ),
        (
            TermMode::REPORT_ALTERNATE_KEYS,
            KeyboardModes::REPORT_ALTERNATE_KEYS,
        ),
        (
            TermMode::REPORT_ALL_KEYS_AS_ESC,
            KeyboardModes::REPORT_ALL_KEYS_AS_ESC,
        ),
        (
            TermMode::REPORT_ASSOCIATED_TEXT,
            KeyboardModes::REPORT_ASSOCIATED_TEXT,
        ),
    ]
    .into_iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .fold(KeyboardModes::NO_MODE, |all, (_, flag)| all | flag)
}

/// Joins the soft-wrapped rows from `first` to `last` into right-trimmed lines.
fn logical_lines(grid: &Grid<Cell>, first: i64, last: i64, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut row = first;
    while row <= last && lines.len() < max {
        let at = Line(row as i32);
        push_row(grid, at, &mut line);
        if row == last || !wraps(grid, at) {
            line.truncate(line.trim_end_matches(' ').len());
            lines.push(std::mem::take(&mut line));
        }
        row += 1;
    }
    lines
}

/// True when a logical line begins at this row, which may be outside the grid.
fn starts(grid: &Grid<Cell>, row: i64) -> bool {
    let oldest = -(grid.history_size() as i64);
    let bottom = grid.screen_lines() as i64;
    row <= oldest || row >= bottom || !wraps(grid, Line(row as i32 - 1))
}

/// Logical lines from that of `row` down to that of the cursor; negative below it.
fn lines_behind(grid: &Grid<Cell>, row: i64) -> i64 {
    let cursor = i64::from(grid.cursor.point.line.0);
    let oldest = -(grid.history_size() as i64);
    let row = row.clamp(oldest, grid.screen_lines() as i64);
    let count = |from: i64, to: i64| (from + 1..=to).filter(|&r| starts(grid, r)).count() as i64;
    if row <= cursor {
        count(row, cursor)
    } else {
        -count(cursor, row)
    }
}

/// The first row of the logical line `behind` lines before that of the cursor.
fn row_behind(grid: &Grid<Cell>, behind: i64) -> i64 {
    let oldest = -(grid.history_size() as i64);
    let mut row = i64::from(grid.cursor.point.line.0);
    for _ in behind..0 {
        row += 1;
        while !starts(grid, row) {
            row += 1;
        }
    }
    while behind >= 0 && !starts(grid, row) {
        row -= 1;
    }
    for _ in 0..behind {
        if row <= oldest {
            break;
        }
        row -= 1;
        while !starts(grid, row) {
            row -= 1;
        }
    }
    row
}

/// True when the row continues on the next one.
fn wraps(grid: &Grid<Cell>, line: Line) -> bool {
    let last = Column(grid.columns() - 1);
    grid[line][last].flags.contains(Flags::WRAPLINE)
}

/// Appends the characters of one row, combining marks included.
fn push_row(grid: &Grid<Cell>, line: Line, out: &mut String) {
    let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
    for column in 0..grid.columns() {
        let cell = &grid[line][Column(column)];
        if cell.flags.intersects(spacers) {
            continue;
        }
        // A tab is stored in its first cell and the others stay blank.
        out.push(if cell.c == '\t' { ' ' } else { cell.c });
        out.extend(cell.zerowidth().into_iter().flatten());
    }
}

/// Text of one row without its trailing blanks.
fn row_text(grid: &Grid<Cell>, line: Line) -> String {
    let mut text = String::new();
    push_row(grid, line, &mut text);
    text.truncate(text.trim_end_matches(' ').len());
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `count` numbered lines.
    fn numbered(emu: &mut Emulator, count: usize) {
        for i in 0..count {
            emu.feed(format!("line {i}\r\n").as_bytes());
        }
    }

    #[test]
    fn counter_goes_past_the_history_limit() {
        let mut emu = Emulator::new(5, 20, 100);
        numbered(&mut emu, 10_000);
        assert_eq!(emu.scrolled(), 9_996);
        assert_eq!(emu.cursor_line(), 10_000);
        assert!(emu.grid().history_size() <= 100 + SLACK);
        assert_eq!(emu.text(9_998, 10), ["line 9998", "line 9999", ""]);
    }

    #[test]
    fn counter_is_exact_for_one_large_feed() {
        let mut emu = Emulator::new(5, 20, 10);
        emu.feed(&b"\n".repeat(20_000));
        assert_eq!(emu.scrolled(), 19_996);
    }

    #[test]
    fn clearing_history_does_not_move_the_counter_back() {
        let mut emu = Emulator::new(5, 20, 100);
        numbered(&mut emu, 50);
        emu.feed(b"\x1b[3J");
        assert_eq!(emu.scrolled(), 46);
        numbered(&mut emu, 3);
        assert_eq!(emu.scrolled(), 49);
    }

    #[test]
    fn wrapped_rows_are_joined() {
        let mut emu = Emulator::new(4, 5, 100);
        emu.feed(b"abcdefghijkl  \r\nxy");
        assert_eq!(emu.text(0, 10), ["abcdefghijkl", "xy"]);
        assert_eq!(emu.text(0, 1), ["abcdefghijkl"]);
        assert_eq!(emu.screen_text(), ["abcde", "fghij", "kl", "xy"]);
    }

    #[test]
    fn wide_characters_emoji_and_combining_marks_survive() {
        let mut emu = Emulator::new(4, 5, 100);
        let text = "日本語 👩\u{200d}💻 e\u{301}";
        emu.feed(text.as_bytes());
        assert_eq!(emu.text(0, 10), [text]);
    }

    #[test]
    fn tabs_read_as_spaces() {
        let mut emu = Emulator::new(2, 20, 10);
        emu.feed(b"a\tb");
        assert_eq!(emu.last_line(), "a       b");
    }

    #[test]
    fn primary_is_reachable_under_the_alternate_screen() {
        let mut emu = Emulator::new(4, 20, 100);
        emu.feed(b"shell\x1b[?1049h\x1b[Heditor");
        let mode = emu.mode();
        let primary = emu.with_primary(|grid| row_text(grid, Line(0)));
        assert_eq!(primary, "shell");
        assert_eq!(emu.screen_text()[0], "editor");
        assert_eq!(emu.mode(), mode);
        emu.feed(b"\x1b[?1049l");
        assert_eq!(emu.last_line(), "shell");
    }

    #[test]
    fn lines_before_the_alternate_screen_are_counted() {
        let mut emu = Emulator::new(4, 20, 10);
        let mut bytes = b"x\r\n".repeat(30);
        bytes.extend_from_slice(b"\x1b[?1049h");
        emu.feed(&bytes);
        assert_eq!(emu.scrolled(), 27);
        emu.feed(b"a\r\n\r\n\r\n\r\n\r\n\x1b[?1049l");
        assert_eq!(emu.scrolled(), 27);
    }

    #[test]
    fn resize_reflows_and_keeps_the_counter_monotonic() {
        let mut emu = Emulator::new(3, 10, 100);
        emu.feed(b"abcdefghij\r\nk\r\nl");
        emu.resize(3, 5);
        assert_eq!(emu.text(0, 10), ["abcdefghij", "k", "l"]);
        let scrolled = emu.scrolled();
        assert!(scrolled > 0);
        emu.resize(10, 40);
        assert_eq!(emu.scrolled(), scrolled);
        emu.resize(0, 0);
        assert_eq!(emu.screen_text().len(), 1);
    }

    #[test]
    fn replies_title_and_synchronised_updates() {
        let mut emu = Emulator::new(3, 20, 10);
        emu.feed(b"\x1b]2;name\x07\x1b[?2026hhidden\x1b[6n");
        assert_eq!(emu.title(), Some("name"));
        assert_eq!(emu.last_line(), "hidden");
        assert_eq!(emu.take_replies(), b"\x1b[1;7R");
        assert!(emu.take_replies().is_empty());
    }

    #[test]
    fn oversized_strings_are_cancelled() {
        let mut emu = Emulator::new(3, 20, 10);
        emu.feed(b"\x1b]2;");
        emu.feed(&vec![b'a'; STRING_MAX + 2 * CHUNK]);
        assert!(emu.skipping);
        emu.feed(b"tail\x07after");
        assert_eq!(emu.last_line(), "after");
    }

    /// Looking at the primary screen keeps the keyboard flags of the program.
    #[test]
    fn keyboard_flags_survive_a_look_at_the_primary_screen() {
        let mut emu = Emulator::new(5, 20, 10);
        emu.feed(b"\x1b[?1049h\x1b[=5;1u");
        let before = emu.mode();
        assert!(before.contains(TermMode::DISAMBIGUATE_ESC_CODES));
        emu.with_primary(|_| ());
        assert_eq!(emu.mode(), before);
    }
}
