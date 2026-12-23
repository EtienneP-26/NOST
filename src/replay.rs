//! Byte streams that rebuild a screen on the user's terminal.

use std::io::Write as _;

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, CursorStyle, StandardCharset,
};

use crate::emu::Emulator;
use crate::seq::Tracker;

/// Modes that are off on a reset terminal, with the bytes that set them.
const MODES: [(TermMode, &str); 10] = [
    (TermMode::APP_CURSOR, "\x1b[?1h"),
    (TermMode::ORIGIN, "\x1b[?6h"),
    (TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h"),
    (TermMode::MOUSE_DRAG, "\x1b[?1002h"),
    (TermMode::MOUSE_MOTION, "\x1b[?1003h"),
    (TermMode::UTF8_MOUSE, "\x1b[?1005h"),
    (TermMode::SGR_MOUSE, "\x1b[?1006h"),
    (TermMode::FOCUS_IN_OUT, "\x1b[?1004h"),
    (TermMode::BRACKETED_PASTE, "\x1b[?2004h"),
    (TermMode::APP_KEYPAD, "\x1b="),
];

/// Kitty keyboard flags in the order of their bit values.
const KITTY: [TermMode; 5] = [
    TermMode::DISAMBIGUATE_ESC_CODES,
    TermMode::REPORT_EVENT_TYPES,
    TermMode::REPORT_ALTERNATE_KEYS,
    TermMode::REPORT_ALL_KEYS_AS_ESC,
    TermMode::REPORT_ASSOCIATED_TEXT,
];

/// SGR parameter of each attribute.
const ATTRIBUTES: [(Flags, &str); 11] = [
    (Flags::BOLD, ";1"),
    (Flags::DIM, ";2"),
    (Flags::ITALIC, ";3"),
    (Flags::UNDERLINE, ";4"),
    (Flags::DOUBLE_UNDERLINE, ";4:2"),
    (Flags::UNDERCURL, ";4:3"),
    (Flags::DOTTED_UNDERLINE, ";4:4"),
    (Flags::DASHED_UNDERLINE, ";4:5"),
    (Flags::INVERSE, ";7"),
    (Flags::HIDDEN, ";8"),
    (Flags::STRIKEOUT, ";9"),
];

/// Cell flags that describe the layout and not the look.
const LAYOUT: Flags = Flags::WRAPLINE
    .union(Flags::WIDE_CHAR)
    .union(Flags::WIDE_CHAR_SPACER)
    .union(Flags::LEADING_WIDE_CHAR_SPACER);

/// Everything an SGR sequence selects.
#[derive(Clone, Copy, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
}

impl Pen {
    /// The look of a cell.
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags.difference(LAYOUT),
            underline: cell.underline_color(),
        }
    }
}

/// What to restore besides the cells.
struct State<'a> {
    mode: TermMode,
    style: CursorStyle,
    title: Option<&'a str>,
}

/// Output under construction, with the pen and link the terminal then has.
struct Painter {
    out: Vec<u8>,
    pen: Pen,
    link: Option<Hyperlink>,
}

impl Painter {
    /// Starts with `prelude`, which must leave the default pen and no link.
    fn new(prelude: &str) -> Self {
        Self {
            out: prelude.as_bytes().to_vec(),
            pen: Pen::of(&Cell::default()),
            link: None,
        }
    }

    /// Appends text as it is.
    fn put(&mut self, text: &str) {
        self.out.extend_from_slice(text.as_bytes());
    }

    /// Moves to a position counted from 0.
    fn goto(&mut self, line: i32, column: usize) {
        let _ = write!(self.out, "\x1b[{};{}H", line + 1, column + 1);
    }

    /// Selects the pen if it differs from the current one.
    fn style(&mut self, pen: Pen) {
        if pen == self.pen {
            return;
        }
        self.pen = pen;
        self.put("\x1b[0");
        for (flag, parameter) in ATTRIBUTES {
            if pen.flags.contains(flag) {
                self.put(parameter);
            }
        }
        self.colour(pen.fg, 30);
        self.colour(pen.bg, 40);
        if let Some(colour) = pen.underline {
            self.colour(colour, 50);
        }
        self.put("m");
    }

    /// Adds the SGR parameters of a colour; `base` is 30, 40 or 50 (underline).
    fn colour(&mut self, colour: Color, base: usize) {
        let extended = base + 8;
        let _ = match colour {
            Color::Spec(c) => write!(self.out, ";{extended};2;{};{};{}", c.r, c.g, c.b),
            Color::Indexed(i) => write!(self.out, ";{extended};5;{i}"),
            Color::Named(name) => match name as usize {
                n @ 0..8 => write!(self.out, ";{}", base + n),
                n @ 8..16 => write!(self.out, ";{}", base + 52 + n),
                // The default colour, already selected by the leading 0.
                _ => Ok(()),
            },
        };
    }

    /// Opens, changes or closes the hyperlink.
    fn link(&mut self, link: Option<Hyperlink>) {
        if link == self.link {
            return;
        }
        let _ = match &link {
            Some(l) => {
                let (id, uri) = (visible(l.id()), visible(l.uri()));
                write!(self.out, "\x1b]8;id={id};{uri}\x1b\\")
            }
            None => write!(self.out, "\x1b]8;;\x1b\\"),
        };
        self.link = link;
    }

    /// Returns to the default pen and no link.
    fn plain(&mut self) {
        self.style(Pen::of(&Cell::default()));
        self.link(None);
    }

    /// Writes one cell, using `c` as its character.
    fn cell(&mut self, cell: &Cell, c: char) {
        self.style(Pen::of(cell));
        self.link(cell.hyperlink());
        let mut buffer = [0; 4];
        self.put(c.encode_utf8(&mut buffer));
        for &mark in cell.zerowidth().unwrap_or_default() {
            self.put(mark.encode_utf8(&mut buffer));
        }
    }

    /// Writes one row and erases what is left of the line. A row `joined` to the
    /// previous one gets at least one cell, which makes the terminal wrap.
    fn row(&mut self, grid: &Grid<Cell>, line: Line, joined: bool) {
        let end = length(grid, line, joined);
        for column in 0..end {
            if let Some(c) = shown(grid, line, column) {
                self.cell(&grid[line][Column(column)], c);
            }
        }
        if end < grid.columns() {
            self.plain();
            self.put("\x1b[K");
        }
    }

    /// Writes the history from row `first` and the screen as a stream of lines.
    fn flow(&mut self, grid: &Grid<Cell>, first: i32) {
        for row in first..grid.screen_lines() as i32 {
            let joined = row > first && wraps(grid, Line(row - 1));
            if row > first && !joined {
                self.plain();
                self.put("\r\n");
            }
            self.row(grid, Line(row), joined);
        }
    }

    /// Paints the screen in place; soft wraps are kept unless the wrap would
    /// scroll the region.
    fn screen(&mut self, grid: &Grid<Cell>, region: Option<(u16, u16)>) {
        let bottom = region.map_or(0, |(_, bottom)| i32::from(bottom));
        for row in 0..grid.screen_lines() as i32 {
            let joined = row > 0 && row != bottom && wraps(grid, Line(row - 1));
            if !joined {
                self.plain();
                self.goto(row, 0);
                self.put("\x1b[2K");
            }
            self.row(grid, Line(row), joined);
        }
    }

    /// Puts the cursor, its pending wrap, its pen and its link back. `top` is
    /// the line positions are counted from.
    fn cursor(&mut self, grid: &Grid<Cell>, top: i32) {
        let cursor = &grid.cursor;
        let line = cursor.point.line;
        let mut column = cursor.point.column.0;
        let spacer = grid[line][Column(column)]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER);
        if cursor.input_needs_wrap && spacer {
            column = column.saturating_sub(1);
        }
        self.goto((line.0 - top).max(0), column);
        if cursor.input_needs_wrap {
            let c = shown(grid, line, column).unwrap_or(' ');
            self.cell(&grid[line][Column(column)], c);
        }
        self.style(Pen::of(&cursor.template));
        self.link(cursor.template.hyperlink());
    }

    /// Restores the modes that do not change how cells are written.
    fn modes(&mut self, state: &State) {
        for (mode, bytes) in MODES {
            if state.mode.contains(mode) {
                self.put(bytes);
            }
        }
        if !state.mode.contains(TermMode::LINE_WRAP) {
            self.put("\x1b[?7l");
        }
        self.kitty(state.mode);
        self.shape(state.style);
        if let Some(title) = state.title {
            let _ = write!(self.out, "\x1b]2;{}\x1b\\", visible(title));
        }
    }

    /// Sets the kitty keyboard flags.
    fn kitty(&mut self, mode: TermMode) {
        let flags = KITTY
            .iter()
            .enumerate()
            .filter(|(_, flag)| mode.contains(**flag))
            .fold(0, |sum, (bit, _)| sum | 1 << bit);
        if flags != 0 {
            let _ = write!(self.out, "\x1b[={flags};1u");
        }
    }

    /// Sets the cursor shape, unless the program left the default.
    fn shape(&mut self, style: CursorStyle) {
        if style == CursorStyle::default() {
            return;
        }
        let steady = match style.shape {
            CursorShape::Underline => 4,
            CursorShape::Beam => 6,
            _ => 2,
        };
        let _ = write!(self.out, "\x1b[{} q", steady - u8::from(style.blinking));
    }

    /// Restores modes, cursor and pen, then the cut-off sequence.
    fn finish(mut self, grid: &Grid<Cell>, state: &State, t: &Tracker) -> Vec<u8> {
        self.plain();
        self.modes(state);
        let origin = state.mode.contains(TermMode::ORIGIN);
        let top = t.region().filter(|_| origin);
        self.cursor(grid, top.map_or(0, |(top, _)| i32::from(top) - 1));
        // These would alter the cell reprinted for a pending wrap.
        if state.mode.contains(TermMode::INSERT) {
            self.put("\x1b[4h");
        }
        if grid.cursor.charsets[CharsetIndex::G0] == StandardCharset::SpecialCharacterAndLineDrawing
        {
            self.put("\x1b(0");
        }
        let visibility = state.mode.contains(TermMode::SHOW_CURSOR);
        self.put(if visibility { "\x1b[?25h" } else { "\x1b[?25l" });
        self.out.extend_from_slice(t.tail());
        self.out
    }

    /// Sets the scroll region on a terminal that has none.
    fn region(&mut self, region: Option<(u16, u16)>) {
        let _ = match region {
            Some((top, 0)) => write!(self.out, "\x1b[{top}r"),
            Some((top, bottom)) => write!(self.out, "\x1b[{top};{bottom}r"),
            None => Ok(()),
        };
    }
}

/// Text with its control characters removed, safe inside a string sequence.
fn visible(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// True when the row continues on the next one.
fn wraps(grid: &Grid<Cell>, line: Line) -> bool {
    let last = Column(grid.columns() - 1);
    grid[line][last].flags.contains(Flags::WRAPLINE)
}

/// Number of cells of the row up to the last one that is not blank.
fn used(grid: &Grid<Cell>, line: Line) -> usize {
    let blank = Cell::default();
    (0..grid.columns())
        .rposition(|column| grid[line][Column(column)] != blank)
        .map_or(0, |column| column + 1)
}

/// True when a wide neighbour already draws this cell.
fn covered(grid: &Grid<Cell>, line: Line, column: usize) -> bool {
    let flags = |line: Line, column: usize| grid[line][Column(column)].flags;
    let own = flags(line, column);
    let spacer = own.contains(Flags::WIDE_CHAR_SPACER)
        && column > 0
        && flags(line, column - 1).contains(Flags::WIDE_CHAR);
    let leading = own.contains(Flags::LEADING_WIDE_CHAR_SPACER)
        && line < grid.bottommost_line()
        && flags(line + 1, 0).contains(Flags::WIDE_CHAR);
    spacer || leading
}

/// Character to write for a cell; `None` when a wide neighbour covers it.
/// Halves of a broken wide character become spaces, to keep the columns.
fn shown(grid: &Grid<Cell>, line: Line, column: usize) -> Option<char> {
    if covered(grid, line, column) {
        return None;
    }
    let cell = &grid[line][Column(column)];
    let next = Column(column + 1);
    let broken = cell.flags.contains(Flags::WIDE_CHAR)
        && (next.0 == grid.columns() || !grid[line][next].flags.contains(Flags::WIDE_CHAR_SPACER));
    Some(if broken || cell.c == '\t' {
        ' '
    } else {
        cell.c
    })
}

/// Number of cells to write for a row.
fn length(grid: &Grid<Cell>, line: Line, joined: bool) -> usize {
    let end = if wraps(grid, line) {
        grid.columns()
    } else {
        used(grid, line)
    };
    if joined { end.max(1) } else { end }
}

/// Writes the primary history and screen and, when the alternate screen is in
/// use, saves the primary cursor and switches to it.
fn primary(painter: &mut Painter, grid: &Grid<Cell>, above: u64, alt: bool) {
    let above = above.min(grid.history_size() as u64);
    painter.flow(grid, -(above as i32));
    if alt {
        painter.plain();
        painter.cursor(grid, 0);
        painter.put("\x1b[?1049h");
    }
}

/// Bytes that fill a reset terminal with the history from the absolute row
/// `from_line`, the screen and the state. `t` follows the same output as `emu`.
pub fn snapshot(emu: &mut Emulator, from_line: u64, t: &Tracker) -> Vec<u8> {
    // Read first: looking under the alternate screen may change the modes.
    let (mode, style) = (emu.mode(), emu.cursor_style());
    let title = emu.title().map(str::to_owned);
    let state = State {
        mode,
        style,
        title: title.as_deref(),
    };
    let above = emu.scrolled().saturating_sub(from_line);
    let alt = mode.contains(TermMode::ALT_SCREEN);
    let mut painter = Painter::new("\x1b[0m\x1b[?7h\r");
    emu.with_primary(|grid| primary(&mut painter, grid, above, alt));
    if alt {
        painter.screen(emu.grid(), None);
    }
    painter.region(t.region());
    painter.finish(emu.grid(), &state, t)
}

/// Bytes that redraw the screen in place on a terminal already showing this
/// session.
pub fn repaint(emu: &mut Emulator, t: &Tracker) -> Vec<u8> {
    let state = State {
        mode: emu.mode(),
        style: emu.cursor_style(),
        title: emu.title(),
    };
    // Insert mode, charsets and pen left by the program would spoil the cells.
    let mut painter = Painter::new("\x1b[?25l\x1b[?6l\x1b[?7h\x1b[4l\x1b(B\x0f\x1b[0m");
    painter.screen(emu.grid(), t.region());
    painter.finish(emu.grid(), &state, t)
}

/// Bytes that bring the user's terminal back to its normal state. The caller
/// says whether the alternate screen is selected, and places the cursor after.
pub fn reset(alt_screen: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if alt_screen {
        out.extend_from_slice(b"\x1b[?1049l");
    }
    out.extend_from_slice(
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1004l\
\x1b[?2004l\x1b[?2026l\x1b[?1l\x1b[?6l\x1b[?7h\x1b[?25h\x1b[4l\x1b>\x1b[>4;0m\x1b[<99u\
\x1b[=0;1u\x1b[0 q\x1b(B\x0f\x1b]8;;\x1b\\\x1b7\x1b[r\x1b8\x1b[0m",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: u16 = 6;
    const COLS: u16 = 20;

    /// An emulator and the tracker that followed the same bytes.
    fn source(input: &[u8]) -> (Emulator, Tracker) {
        let mut emu = Emulator::new(ROWS, COLS, 100);
        let mut tracker = Tracker::default();
        emu.feed(input);
        tracker.feed(input);
        (emu, tracker)
    }

    /// Everything visible in a cell.
    fn look(cell: &Cell) -> impl PartialEq + std::fmt::Debug {
        let link = cell
            .hyperlink()
            .map(|l| (l.id().to_owned(), l.uri().to_owned()));
        (
            if cell.c == '\t' { ' ' } else { cell.c },
            (cell.fg, cell.bg, cell.flags, cell.underline_color()),
            cell.zerowidth().unwrap_or_default().to_vec(),
            link,
        )
    }

    /// Compares two grids: cells, history, cursor and pen.
    fn same_grid(a: &Grid<Cell>, b: &Grid<Cell>) {
        assert_eq!(a.history_size(), b.history_size(), "history size");
        for line in -(a.history_size() as i32)..i32::from(ROWS) {
            for column in 0..usize::from(COLS) {
                let (x, y) = (
                    &a[Line(line)][Column(column)],
                    &b[Line(line)][Column(column)],
                );
                assert_eq!(look(x), look(y), "cell {line},{column}");
            }
        }
        assert_eq!(a.cursor.point, b.cursor.point, "cursor");
        assert_eq!(a.cursor.input_needs_wrap, b.cursor.input_needs_wrap);
        assert_eq!(look(&a.cursor.template), look(&b.cursor.template));
        assert_eq!(a.cursor.charsets, b.cursor.charsets);
    }

    /// Compares all that a snapshot must carry over.
    fn same(a: &mut Emulator, b: &mut Emulator) {
        assert_eq!(a.mode(), b.mode());
        assert_eq!(a.title(), b.title());
        assert_eq!(a.cursor_style(), b.cursor_style());
        assert_eq!(a.text(0, 1000), b.text(0, 1000));
        same_grid(a.grid(), b.grid());
        let primary = a.with_primary(Grid::clone);
        b.with_primary(|grid| same_grid(&primary, grid));
    }

    /// Snapshots the input into a fresh terminal, checks it, then sends `rest`
    /// to both and checks again.
    fn round_trip_then(input: &[u8], rest: &[u8]) {
        let (mut a, tracker) = source(input);
        let bytes = snapshot(&mut a, 0, &tracker);
        assert!(!bytes.windows(4).any(|w| w == b"\x1b[2J"));
        let mut b = Emulator::new(ROWS, COLS, 100);
        b.feed(&bytes);
        same(&mut a, &mut b);
        a.feed(rest);
        b.feed(rest);
        same(&mut a, &mut b);
    }

    /// Round trip of the input alone, then of some output that scrolls.
    fn round_trip(input: &[u8]) {
        round_trip_then(input, b"");
        round_trip_then(input, b"Z\r\n\nafter\n\n\n\n\n\nend");
    }

    #[test]
    fn attributes_and_colours() {
        round_trip(
            b"\x1b[1;2;3;4;7;8;9mall\x1b[0m \x1b[31;102mnamed\r\n\
\x1b[38;5;1;48;5;200mindexed\x1b[38;2;1;2;3;48;2;4;5;6mrgb\r\n\
\x1b[0;4:2md\x1b[4:3;58;5;9mc\x1b[4:4;58;2;9;8;7mo\x1b[4:5ma\r\n\x1b[0;44m\x1b[Kblue\n\ttab",
        );
    }

    #[test]
    fn wide_characters_combining_marks_and_hyperlinks() {
        round_trip("日本語 e\u{301} 👩\u{200d}💻\r\n".as_bytes());
        round_trip("0123456789012345678日本\r\n".as_bytes());
        round_trip(b"\x1b]8;;http://a/b;c\x07link\x1b]8;id=x;http://d\x07two\x1b]8;;\x07 no");
        round_trip(b"\x1b]8;;http://open\x07still open");
    }

    #[test]
    fn history_longer_than_the_screen_with_soft_wraps() {
        let mut input = Vec::new();
        for i in 0..40 {
            let line = format!("\x1b[4{}m{}\x1b[m{i}\r\n", i % 8, "x".repeat(i));
            input.extend_from_slice(line.as_bytes());
        }
        input.extend_from_slice(&[b'w'; 40]);
        input.extend_from_slice(b"\r\n\x1b[41m");
        input.extend_from_slice(&[b'y'; 21]);
        round_trip(&input);
    }

    #[test]
    fn pending_wrap() {
        round_trip_then(b"01234567890123456789", b"next");
        round_trip_then("012345678901234567日".as_bytes(), b"next");
        round_trip_then(b"\x1b[4h\x1b[3;1H\x1b[32m01234567890123456789", b"next");
    }

    #[test]
    fn scroll_region_and_origin_mode() {
        round_trip(b"a\r\nb\r\nc\r\nd\x1b[2;4r\x1b[3;5H");
        round_trip_then(b"top\x1b[2;4r\x1b[?6h\x1b[2;3Hin", b"\n\n\n\nx\x1b[Hy");
        round_trip_then(b"\x1b[3r\x1b[6;1Hlow", b"\n\n\nmore");
    }

    #[test]
    fn modes_cursor_title_and_charset() {
        round_trip(
            b"\x1b]2;my title\x07\x1b[?1h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b=\
\x1b[>5u\x1b[5 q\x1b[?25l\x1b[?7l\x1b(0lqk",
        );
        round_trip(b"\x1b[?1000h\x1b[?1005h\x1b[4 q");
        round_trip(b"\x1b[?1003h\x1b[4hinsert");
    }

    #[test]
    fn alternate_screen() {
        let mut input = b"one\r\ntwo\r\n\n\n\n\n\n\nshell$ \x1b[33m".to_vec();
        input.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[0;7meditor\x1b[m\r\n");
        input.extend_from_slice(&[b'z'; 30]);
        input.extend_from_slice(b"\x1b[5;4H");
        round_trip_then(&input, b"more\x1b[?1049lback");
    }

    #[test]
    fn a_cut_sequence_continues() {
        round_trip_then(b"abc\x1b[3", b"1mred");
        round_trip_then(b"abc\xe6\x97", b"\xa5!");
        round_trip_then(b"\x1b]2;ti", b"tle\x07x");
    }

    #[test]
    fn stale_content_is_overwritten() {
        let (mut a, tracker) = source(b"a\r\n\r\nshort");
        let mut b = Emulator::new(ROWS, COLS, 100);
        b.feed(&[b'#'; 90]);
        b.feed(b"\x1b[2;3H");
        b.feed(&snapshot(&mut a, 0, &tracker));
        assert_eq!(a.screen_text(), b.screen_text());
    }

    #[test]
    fn from_line_limits_the_history() {
        let (mut a, tracker) = source("line\r\n".repeat(20).as_bytes());
        let mut b = Emulator::new(ROWS, COLS, 100);
        let from_line = a.scrolled() - 3;
        b.feed(&snapshot(&mut a, from_line, &tracker));
        assert_eq!(b.grid().history_size(), 3);
    }

    #[test]
    fn repaint_redraws_without_touching_history() {
        let mut input = b"x\r\n\n\n\n\n\n\n".to_vec();
        input.extend_from_slice(&[b'w'; 30]);
        input.extend_from_slice(b"\x1b[2;4r\x1b[?6h\x1b[2;2H\x1b[31mred");
        let (mut a, tracker) = source(&input);
        let (mut b, _) = source(&input);
        b.feed(b"\x1b[?6l\x1b[4h\x1b(0\x1b[1;1Hgarbage\x1b[6;1Hjunk\x1b[44m");
        let bytes = repaint(&mut a, &tracker);
        assert!(!bytes.windows(4).any(|w| w == b"\x1b[2J"));
        b.feed(&bytes);
        b.feed(b"\x1b[4l");
        same(&mut a, &mut b);
    }

    #[test]
    fn reset_clears_modes_and_leaves_the_cursor() {
        let (mut emu, _) =
            source(b"\x1b[?1h\x1b[?1003h\x1b[?2004h\x1b[>5u\x1b[4h\x1b[?25l\x1b[3;4H");
        emu.feed(&reset(false));
        assert_eq!(
            emu.mode(),
            Emulator::new(ROWS, COLS, 1).mode(),
            "modes after reset"
        );
        assert_eq!(emu.grid().cursor.point.line, Line(2));
        assert!(!reset(false).windows(6).any(|w| w == b"?1049l"));
        assert!(reset(true).starts_with(b"\x1b[?1049l"));
    }
}
