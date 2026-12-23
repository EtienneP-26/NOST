//! Render an asciicast v2 file as one animated SVG, without any script.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::Write as _;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use nost::emu::Emulator;
use serde_json::Value;

/// Width of one cell, in SVG units.
const CW: f64 = 8.4;
/// Height of one row.
const LH: usize = 18;
/// Space around the text.
const PAD: usize = 10;
/// Frames per second at most.
const FPS: f64 = 10.0;
/// Seconds the last frame stays before the loop restarts.
const HOLD: f64 = 3.0;
/// Background of the terminal, the same on dark and light pages.
const BG: &str = "#16181d";
/// Default text colour.
const FG: &str = "#d8dee9";
/// The sixteen basic colours.
const PALETTE: [&str; 16] = [
    "#3b4252", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#d8dee9",
    "#7f848e", "#ff7b86", "#b5e890", "#ffd68a", "#7cc5ff", "#de8ff5", "#6fd6e2", "#ffffff",
];

/// A recording: its screen size and timed output.
struct Cast {
    rows: u16,
    cols: u16,
    events: Vec<(f64, String)>,
}

/// The drawings of one screen, with the time each one appears.
type Frame = (f64, Vec<String>);

/// When a drawing is visible, in frame numbers: from the first to before the second.
type Span = (usize, usize);

/// Read the cast named first and write the SVG named second.
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = args.as_slice() else {
        return Err("usage: cast2svg <in.cast> <out.svg>".into());
    };
    let cast = parse(&std::fs::read_to_string(input)?)?;
    std::fs::write(output, svg(&cast, &frames(&cast)))?;
    Ok(())
}

/// Parse the header line and the output events.
fn parse(text: &str) -> Result<Cast, Box<dyn Error>> {
    let mut lines = text.lines();
    let header: Value = serde_json::from_str(lines.next().ok_or("empty cast")?)?;
    let side = |key: &str| {
        let value = header[key].as_u64().filter(|v| (1..=500).contains(v));
        value.map(|v| v as u16).ok_or("bad size in the header")
    };
    let mut events = Vec::new();
    for line in lines {
        let (time, kind, data): (f64, String, String) = serde_json::from_str(line)?;
        if kind == "o" {
            events.push((time, data));
        }
    }
    let (rows, cols) = (side("height")?, side("width")?);
    Ok(Cast { rows, cols, events })
}

/// Replay the cast, keeping one screen per time slot and only the changes.
fn frames(cast: &Cast) -> Vec<Frame> {
    let mut emu = Emulator::new(cast.rows, cast.cols, 100);
    let mut frames: Vec<Frame> = Vec::new();
    let slot = |time: f64| (time * FPS) as u64;
    for (i, (time, data)) in cast.events.iter().enumerate() {
        emu.feed(data.as_bytes());
        let next = cast.events.get(i + 1);
        if next.is_some_and(|(t, _)| slot(*t) == slot(*time)) {
            continue;
        }
        let drawn = screen(&emu);
        if frames.last().is_none_or(|(_, last)| *last != drawn) {
            frames.push((*time, drawn));
        }
    }
    frames
}

/// The drawings of the current screen: rows with content, then the cursor.
fn screen(emu: &Emulator) -> Vec<String> {
    let grid = emu.grid();
    let mut out: Vec<String> = (0..grid.screen_lines())
        .map(|row| {
            let cells: Vec<&Cell> = (0..grid.columns())
                .map(|col| &grid[Line(row as i32)][Column(col)])
                .collect();
            draw_row(row, &cells)
        })
        .filter(|drawing| !drawing.is_empty())
        .collect();
    out.extend(cursor(emu));
    out
}

/// The cursor block, when the program shows it.
fn cursor(emu: &Emulator) -> Option<String> {
    let point = emu.grid().cursor.point;
    let row = point.line.0.max(0) as usize;
    let visible = emu.mode().contains(TermMode::SHOW_CURSOR);
    visible.then(|| rect(row, point.column.0, 1, "#d8dee980"))
}

/// A filled rectangle over `len` cells.
fn rect(row: usize, col: usize, len: usize, fill: &str) -> String {
    format!(
        "<rect x=\"{:.1}\" y=\"{}\" width=\"{:.1}\" height=\"{LH}\" fill=\"{fill}\"/>",
        PAD as f64 + col as f64 * CW,
        PAD + row * LH,
        len as f64 * CW
    )
}

/// One row, cut into runs of cells that share a style.
fn draw_row(row: usize, cells: &[&Cell]) -> String {
    let mut out = String::new();
    let mut start = 0;
    for run in cells.chunk_by(|a, b| style(a) == style(b)) {
        out.push_str(&draw_run(row, start, run));
        start += run.len();
    }
    out
}

/// Foreground, background and the attributes that change the drawing.
fn style(cell: &Cell) -> (String, String, Flags) {
    let flags = cell.flags & (Flags::BOLD | Flags::DIM | Flags::UNDERLINE);
    let mut fg = colour(cell.fg, FG);
    let mut bg = colour(cell.bg, BG);
    if cell.flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    (fg, bg, flags)
}

/// The CSS colour of a terminal colour; `default` for the unnamed ones.
fn colour(colour: Color, default: &str) -> String {
    match colour {
        Color::Spec(rgb) => format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) => indexed(i),
        Color::Named(NamedColor::Foreground) => FG.into(),
        Color::Named(NamedColor::Background) => BG.into(),
        Color::Named(name) => PALETTE
            .get(name as usize)
            .map_or_else(|| default.into(), |c| (*c).into()),
    }
}

/// A colour of the 256-colour table.
fn indexed(i: u8) -> String {
    let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
    match i {
        0..16 => PALETTE[usize::from(i)].into(),
        16..232 => {
            let n = i - 16;
            let (r, g, b) = (level(n / 36), level(n / 6 % 6), level(n % 6));
            format!("#{r:02x}{g:02x}{b:02x}")
        }
        _ => {
            let grey = 8 + 10 * (i - 232);
            format!("#{grey:02x}{grey:02x}{grey:02x}")
        }
    }
}

/// The background and the text of a run of cells with one style.
fn draw_run(row: usize, col: usize, run: &[&Cell]) -> String {
    let (fg, bg, flags) = style(run[0]);
    let mut out = String::new();
    if bg != BG {
        out = rect(row, col, run.len(), &bg);
    }
    let lead = run.iter().take_while(|c| c.c == ' ').count();
    let trail = run.iter().rev().take_while(|c| c.c == ' ').count();
    if lead < run.len() {
        let cells = &run[lead..run.len() - trail];
        out.push_str(&text(row, col + lead, cells, &fg, flags));
    }
    out
}

/// A text element stretched to the cells it covers.
fn text(row: usize, col: usize, cells: &[&Cell], fg: &str, flags: Flags) -> String {
    let spacers = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
    let words: String = cells
        .iter()
        .filter(|c| !c.flags.intersects(spacers))
        .map(|c| if c.c == '\t' { ' ' } else { c.c })
        .collect();
    let mut attrs = String::new();
    if fg != FG {
        let _ = write!(attrs, " fill=\"{fg}\"");
    }
    for (flag, attr) in [
        (Flags::BOLD, " font-weight=\"bold\""),
        (Flags::DIM, " opacity=\".6\""),
        (Flags::UNDERLINE, " text-decoration=\"underline\""),
    ] {
        if flags.contains(flag) {
            attrs.push_str(attr);
        }
    }
    format!(
        "<text x=\"{:.1}\" y=\"{}\" textLength=\"{:.1}\"{attrs}>{}</text>",
        PAD as f64 + col as f64 * CW,
        PAD + row * LH + 13,
        cells.len() as f64 * CW,
        escape(&words)
    )
}

/// Escape the characters XML reserves.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Group the drawings by the time span during which they stay on screen.
fn spans(frames: &[Frame]) -> BTreeMap<Span, String> {
    let mut groups: BTreeMap<Span, String> = BTreeMap::new();
    let mut open: HashMap<&str, usize> = HashMap::new();
    let mut previous: &[String] = &[];
    let end = std::iter::once(&[] as &[String]);
    let screens = frames.iter().map(|(_, s)| s.as_slice()).chain(end);
    for (i, screen) in screens.enumerate() {
        for gone in previous.iter().filter(|d| !screen.contains(d)) {
            if let Some(from) = open.remove(gone.as_str()) {
                groups.entry((from, i)).or_default().push_str(gone);
            }
        }
        open_new(&mut open, screen, i);
        previous = screen;
    }
    groups
}

/// Remember since which frame each drawing of `screen` has been there.
fn open_new<'a>(open: &mut HashMap<&'a str, usize>, screen: &'a [String], frame: usize) {
    for drawing in screen {
        open.entry(drawing).or_insert(frame);
    }
}

/// The animation that shows group `n` from `from` to `to`, in percent of the loop.
fn keyframes(n: usize, from: f64, to: f64) -> String {
    let mut steps = String::new();
    if from > 0.0 {
        steps.push_str("0%{visibility:hidden}");
    }
    let _ = write!(steps, "{from:.3}%{{visibility:visible}}");
    if to < 100.0 {
        let _ = write!(steps, "{to:.3}%,100%{{visibility:hidden}}");
    } else {
        steps.push_str("100%{visibility:visible}");
    }
    format!("@keyframes k{n}{{{steps}}}#g{n}{{animation-name:k{n}}}\n")
}

/// The whole document: style, background and one group per time span.
fn svg(cast: &Cast, frames: &[Frame]) -> String {
    let start = frames.first().map_or(0.0, |f| f.0);
    let total = frames.last().map_or(0.0, |f| f.0) - start + HOLD;
    let percent = |i: usize| {
        frames
            .get(i)
            .map_or(100.0, |f| (f.0 - start) * 100.0 / total)
    };
    let (mut css, mut body) = (String::new(), String::new());
    for (n, ((from, to), drawings)) in spans(frames).iter().enumerate() {
        css.push_str(&keyframes(n, percent(*from), percent(*to)));
        let class = if *to == frames.len() { "f l" } else { "f" };
        let _ = writeln!(body, "<g id=\"g{n}\" class=\"{class}\">{drawings}</g>");
    }
    document(cast, total, &css, &body)
}

/// Wrap the groups; without motion only the last screen shows.
fn document(cast: &Cast, total: f64, css: &str, body: &str) -> String {
    let width = (f64::from(cast.cols) * CW) as usize + 2 * PAD;
    let height = usize::from(cast.rows) * LH + 2 * PAD;
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" \
         width=\"{width}\" height=\"{height}\" role=\"img\" aria-label=\"Recorded terminal session\">\n\
         <style>\ntext{{font:14px ui-monospace,Menlo,Consolas,'DejaVu Sans Mono',monospace;\
         fill:{FG};white-space:pre}}\n.f{{visibility:hidden;animation:{total:.2}s step-end infinite}}\n\
         .l{{visibility:visible}}\n{css}\
         @media (prefers-reduced-motion:reduce){{.f{{animation:none!important}}}}\n</style>\n\
         <rect width=\"{width}\" height=\"{height}\" rx=\"8\" fill=\"{BG}\"/>\n{body}</svg>\n"
    )
}
