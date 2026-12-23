//! Helpers that follow and decode terminal byte streams.

/// Longest cut-off sequence kept by [`Tracker`].
const TAIL_MAX: usize = 1 << 20;
/// Longest OSC introducer held back by [`Osc52Filter`].
const HELD_MAX: usize = 64;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;
const DEL: u8 = 0x7f;

/// Parser position inside the output stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Esc,
    EscInter,
    Csi,
    /// Inside an OSC (`osc` true), DCS, APC, PM or SOS string.
    Str {
        osc: bool,
    },
    StrEsc,
    /// Number of UTF-8 continuation bytes still expected.
    Utf8(u8),
}

/// Follows a terminal output stream across reads.
#[derive(Debug, Default)]
pub struct Tracker {
    state: State,
    tail: Vec<u8>,
    overflowed: bool,
    alt: bool,
    region: Option<(u16, u16)>,
}

impl Tracker {
    /// Consumes the next chunk of output.
    pub fn feed(&mut self, b: &[u8]) {
        for &byte in b {
            self.step(byte);
        }
    }

    /// True when no sequence or character is cut.
    pub fn is_ground(&self) -> bool {
        self.state == State::Ground
    }

    /// Bytes of the cut-off sequence; empty at ground or after an overflow.
    pub fn tail(&self) -> &[u8] {
        &self.tail
    }

    /// True while the current sequence is too long to be kept.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// True while the alternate screen is selected.
    pub fn alt_screen(&self) -> bool {
        self.alt
    }

    /// Scroll region as `(top, bottom)`; a bottom of 0 means the last line.
    pub fn region(&self) -> Option<(u16, u16)> {
        self.region
    }

    /// Forgets the scroll region, as a terminal does on resize.
    pub fn resized(&mut self) {
        self.region = None;
    }

    /// Advances the parser by one byte.
    fn step(&mut self, b: u8) {
        match self.state {
            State::Ground => self.ground(b),
            State::Utf8(n) => self.utf8(n, b),
            _ if b == CAN || b == SUB => self.finish(),
            State::Str { osc } => self.string(osc, b),
            State::StrEsc => self.string_esc(b),
            _ if b == ESC => self.start(b, State::Esc),
            // Other controls run at once, so replaying them would run them twice.
            _ if !(0x20..DEL).contains(&b) => {}
            State::Esc => self.escape(b),
            State::EscInter => self.escape_inter(b),
            State::Csi => self.csi(b),
        }
    }

    /// Looks for the start of a sequence or of a multi-byte character.
    fn ground(&mut self, b: u8) {
        match b {
            ESC => self.start(b, State::Esc),
            0xc2..=0xdf => self.start(b, State::Utf8(1)),
            0xe0..=0xef => self.start(b, State::Utf8(2)),
            0xf0..=0xf4 => self.start(b, State::Utf8(3)),
            _ => {}
        }
    }

    /// Opens a new sequence with its first byte.
    fn start(&mut self, b: u8, state: State) {
        self.tail.clear();
        self.tail.push(b);
        self.overflowed = false;
        self.state = state;
    }

    /// Returns to ground and drops the kept bytes.
    fn finish(&mut self) {
        self.tail = Vec::new();
        self.overflowed = false;
        self.state = State::Ground;
    }

    /// Adds a byte to the tail, giving the tail up once it is too long.
    fn keep(&mut self, b: u8) {
        if self.tail.len() >= TAIL_MAX {
            self.tail = Vec::new();
            self.overflowed = true;
        } else if !self.overflowed {
            self.tail.push(b);
        }
    }

    /// Reads a UTF-8 continuation byte; anything else ends the character.
    fn utf8(&mut self, left: u8, b: u8) {
        if !(0x80..=0xbf).contains(&b) {
            self.finish();
            self.ground(b);
        } else if left == 1 {
            self.finish();
        } else {
            self.keep(b);
            self.state = State::Utf8(left - 1);
        }
    }

    /// Reads the byte that follows ESC.
    fn escape(&mut self, b: u8) {
        self.keep(b);
        match b {
            b'[' => self.state = State::Csi,
            b']' => self.state = State::Str { osc: true },
            b'P' | b'_' | b'^' | b'X' => self.state = State::Str { osc: false },
            0x20..=0x2f => self.state = State::EscInter,
            b'c' => self.reset_terminal(),
            _ => self.finish(),
        }
    }

    /// Reads an escape sequence that has intermediate bytes.
    fn escape_inter(&mut self, b: u8) {
        if b <= 0x2f {
            self.keep(b);
        } else {
            self.finish();
        }
    }

    /// Reads a control sequence up to its final byte.
    fn csi(&mut self, b: u8) {
        if b < 0x40 {
            self.keep(b);
            return;
        }
        if !self.overflowed {
            self.apply_csi(b);
        }
        self.finish();
    }

    /// Reads the body of a string sequence.
    fn string(&mut self, osc: bool, b: u8) {
        match b {
            BEL if osc => self.finish(),
            ESC => {
                self.keep(b);
                self.state = State::StrEsc;
            }
            _ => self.keep(b),
        }
    }

    /// Ends a string on ST; any other byte belongs to a new escape sequence.
    fn string_esc(&mut self, b: u8) {
        if b == b'\\' {
            self.finish();
        } else {
            self.start(ESC, State::Esc);
            self.step(b);
        }
    }

    /// Applies RIS.
    fn reset_terminal(&mut self) {
        self.alt = false;
        self.region = None;
        self.finish();
    }

    /// Records the modes changed by the control sequence ending with `last`.
    fn apply_csi(&mut self, last: u8) {
        let body = self.tail.get(2..).unwrap_or_default();
        match (body, last) {
            ([b'?', modes @ ..], b'h' | b'l') => {
                if has_alt_mode(modes) {
                    self.alt = last == b'h';
                }
            }
            (b"!", b'p') => self.region = None,
            (params, b'r') => {
                if let Some(region) = parse_region(params) {
                    self.region = region;
                }
            }
            _ => {}
        }
    }
}

/// True when a DEC private mode list names an alternate screen.
fn has_alt_mode(modes: &[u8]) -> bool {
    modes
        .split(|&b| b == b';')
        .any(|m| matches!(number(m), Some(47 | 1047 | 1049)))
}

/// Parses a decimal parameter; empty means 0, huge values saturate.
fn number(digits: &[u8]) -> Option<u16> {
    digits.iter().try_fold(0u16, |n, &d| {
        d.is_ascii_digit()
            .then(|| n.saturating_mul(10).saturating_add(u16::from(d - b'0')))
    })
}

/// Parses DECSTBM parameters; `None` when the terminal would ignore them.
fn parse_region(params: &[u8]) -> Option<Option<(u16, u16)>> {
    let mut fields = params.split(|&b| b == b';');
    let top = number(fields.next().unwrap_or_default())?.max(1);
    let bottom = number(fields.next().unwrap_or_default())?;
    if bottom != 0 && top >= bottom {
        return None;
    }
    Some((top != 1 || bottom != 0).then_some((top, bottom)))
}

/// Position of [`Osc52Filter`] in the stream.
#[derive(Debug, Clone, Copy, Default)]
enum Filtering {
    #[default]
    Pass,
    /// ESC is held back.
    Intro,
    /// `ESC ]` and the command number read so far are held back.
    Number(u16),
    /// Inside an OSC 52, which is discarded.
    Drop,
    DropEsc,
}

/// Removes OSC 52 (clipboard) sequences and passes everything else.
#[derive(Debug, Default)]
pub struct Osc52Filter {
    state: Filtering,
    held: Vec<u8>,
}

impl Osc52Filter {
    /// Appends to `out` the part of `input` that may reach the terminal.
    pub fn filter(&mut self, input: &[u8], out: &mut Vec<u8>) {
        for &b in input {
            self.step(b, out);
        }
    }

    /// Advances the filter by one byte.
    fn step(&mut self, b: u8, out: &mut Vec<u8>) {
        match self.state {
            Filtering::Pass if b == ESC => self.hold_esc(),
            Filtering::Pass => out.push(b),
            Filtering::Intro => self.intro(b, out),
            Filtering::Number(n) => self.command(n, b, out),
            Filtering::Drop => self.discard(b),
            Filtering::DropEsc if b == b'\\' => self.state = Filtering::Pass,
            Filtering::DropEsc => {
                self.hold_esc();
                self.intro(b, out);
            }
        }
    }

    /// Starts holding a possible OSC introducer.
    fn hold_esc(&mut self) {
        self.held.clear();
        self.held.push(ESC);
        self.state = Filtering::Intro;
    }

    /// Releases the held bytes, then treats `b` as ordinary input.
    fn release(&mut self, b: u8, out: &mut Vec<u8>) {
        out.append(&mut self.held);
        self.state = Filtering::Pass;
        self.step(b, out);
    }

    /// Reads the byte that follows ESC.
    fn intro(&mut self, b: u8, out: &mut Vec<u8>) {
        match b {
            b']' => {
                self.held.push(b);
                self.state = Filtering::Number(0);
            }
            CAN | SUB | ESC => self.release(b, out),
            // The terminal runs or ignores these without leaving the sequence.
            0..0x20 | DEL => out.push(b),
            _ => self.release(b, out),
        }
    }

    /// Reads the OSC command number; controls inside it are ignored by terminals.
    fn command(&mut self, n: u16, b: u8, out: &mut Vec<u8>) {
        match b {
            b'0'..=b'9' => {
                let n = n.saturating_mul(10).saturating_add(u16::from(b - b'0'));
                self.state = Filtering::Number(n);
                self.hold(b);
            }
            b';' if n == 52 => {
                self.held.clear();
                self.state = Filtering::Drop;
            }
            BEL | CAN | SUB | ESC => self.release(b, out),
            0..0x20 | DEL => self.hold(b),
            _ => self.release(b, out),
        }
    }

    /// Holds one more introducer byte, within the bound.
    fn hold(&mut self, b: u8) {
        if self.held.len() < HELD_MAX {
            self.held.push(b);
        }
    }

    /// Skips the OSC 52 body until its terminator.
    fn discard(&mut self, b: u8) {
        match b {
            BEL | CAN | SUB => self.state = Filtering::Pass,
            ESC => self.state = Filtering::DropEsc,
            _ => {}
        }
    }
}

/// Kind of a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

/// A key decoded from an extended keyboard sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: char,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub kind: KeyKind,
}

/// Decodes one whole kitty (`CSI ... u`) or `CSI 27;mods;code~` key sequence.
pub fn decode_key(seq: &[u8]) -> Option<KeyEvent> {
    let body = std::str::from_utf8(seq.strip_prefix(b"\x1b[")?).ok()?;
    if let Some(params) = body.strip_suffix('u') {
        return decode_kitty(params);
    }
    let params = body.strip_prefix("27;")?.strip_suffix('~')?;
    let (mods, code) = params.split_once(';')?;
    key_event(code, mods, "1")
}

/// Decodes `code[:alt[:base]];mods[:kind][;text]`.
fn decode_kitty(params: &str) -> Option<KeyEvent> {
    let mut fields = params.split(';');
    let code = fields.next()?.split(':').next()?;
    let mods = fields.next().unwrap_or("1");
    let (mods, kind) = mods.split_once(':').unwrap_or((mods, "1"));
    key_event(code, if mods.is_empty() { "1" } else { mods }, kind)
}

/// Builds an event; Super, Hyper and Meta chords are not reported.
fn key_event(code: &str, mods: &str, kind: &str) -> Option<KeyEvent> {
    let bits = mods.parse::<u32>().ok()?.checked_sub(1)?;
    if bits > 0xff || bits & (8 | 16 | 32) != 0 {
        return None;
    }
    let kind = match kind {
        "1" => KeyKind::Press,
        "2" => KeyKind::Repeat,
        "3" => KeyKind::Release,
        _ => return None,
    };
    Some(KeyEvent {
        code: char::from_u32(code.parse().ok()?)?,
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        ctrl: bits & 4 != 0,
        kind,
    })
}

/// True when `b` is made only of complete terminal replies, not key presses.
pub fn is_terminal_reply(mut b: &[u8]) -> bool {
    if b.is_empty() {
        return false;
    }
    while !b.is_empty() {
        match reply_len(b) {
            Some(len) => b = &b[len..],
            None => return false,
        }
    }
    true
}

/// Length of the reply at the start of `b`.
fn reply_len(b: &[u8]) -> Option<usize> {
    match b {
        [ESC, b'[', rest @ ..] => csi_reply_len(rest).map(|n| n + 2),
        [ESC, b']', rest @ ..] => string_len(rest, true).map(|n| n + 2),
        [ESC, b'P', rest @ ..] => string_len(rest, false).map(|n| n + 2),
        _ => None,
    }
}

/// Length of a CSI reply, counted after `CSI`.
fn csi_reply_len(rest: &[u8]) -> Option<usize> {
    let end = rest.iter().position(|b| !(0x20..0x40).contains(b))?;
    let reply = match rest[end] {
        b'c' | b'R' | b'n' | b'y' | b't' => true,
        b'I' | b'O' => end == 0,
        b'u' => rest[0] == b'?',
        _ => false,
    };
    reply.then_some(end + 1)
}

/// Length of a terminated string body, terminator included.
fn string_len(rest: &[u8], osc: bool) -> Option<usize> {
    let end = rest
        .iter()
        .position(|&b| matches!(b, BEL | CAN | SUB | ESC))?;
    match rest[end..] {
        [BEL, ..] if osc => Some(end + 1),
        [ESC, b'\\', ..] => Some(end + 2),
        _ => None,
    }
}

/// Copies `s` with control and text-direction characters made visible.
pub fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\0'..='\x1f' => out.extend(['^', char::from(c as u8 + 0x40)]),
            '\x7f' => out.push_str("^?"),
            _ if c.is_control() || is_direction(c) => out.extend(c.escape_unicode()),
            _ => out.push(c),
        }
    }
    out
}

/// True for characters that reorder the surrounding text.
fn is_direction(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Cut `line` to `width` columns, marking the cut with `~`.
pub fn clip(line: &str, width: usize) -> String {
    if columns(line) <= width {
        return line.into();
    }
    let mut used = 1;
    let mut out: String = line
        .chars()
        .take_while(|&c| {
            used += char_columns(c);
            used <= width
        })
        .collect();
    out.push('~');
    out
}

/// Columns that `s` takes on a terminal.
pub fn columns(s: &str) -> usize {
    s.chars().map(char_columns).sum()
}

/// Columns of one character: an approximation of East Asian width, without a dependency.
fn char_columns(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything observable about a tracker.
    type Seen = (bool, Vec<u8>, bool, bool, Option<(u16, u16)>);

    /// Reads the observable state.
    fn seen(t: &Tracker) -> Seen {
        (
            t.is_ground(),
            t.tail().to_vec(),
            t.overflowed(),
            t.alt_screen(),
            t.region(),
        )
    }

    /// Feeds a sample whole and byte by byte, and checks both agree.
    fn track(input: &[u8]) -> Seen {
        let (mut whole, mut bytes) = (Tracker::default(), Tracker::default());
        whole.feed(input);
        input.chunks(1).for_each(|c| bytes.feed(c));
        assert_eq!(seen(&whole), seen(&bytes), "{input:?}");
        seen(&whole)
    }

    /// Filters a sample whole and byte by byte, and checks both agree.
    fn filter(input: &[u8]) -> Vec<u8> {
        let (mut whole, mut bytes) = (Vec::new(), Vec::new());
        Osc52Filter::default().filter(input, &mut whole);
        let mut f = Osc52Filter::default();
        input.chunks(1).for_each(|c| f.filter(c, &mut bytes));
        assert_eq!(whole, bytes, "{input:?}");
        whole
    }

    #[test]
    fn complete_sequences_end_at_ground() {
        let samples: [&[u8]; 12] = [
            b"plain\r\n",
            "é€😀".as_bytes(),
            b"\x1b[1;31m",
            b"\x1b(B",
            b"\x1b7",
            b"\x1b]0;t\x07",
            b"\x1b]0;t\x1b\\",
            b"\x1bPq\x07x\x1b\\",
            b"\x1b_a\x1b\\\x1b^p\x1b\\\x1bXs\x1b\\",
            b"\x1b[12\x18",
            b"\x1b]0;t\x1a",
            b"\x1bPabc\x1b[m",
        ];
        for sample in samples {
            let (ground, tail, ..) = track(sample);
            assert!(ground && tail.is_empty(), "{sample:?}");
        }
    }

    #[test]
    fn cut_sequences_keep_their_tail() {
        let samples: [&[u8]; 7] = [
            b"\x1b",
            b"\x1b(",
            b"\x1b[1;3",
            b"\x1b]0;title",
            b"\x1bPdata\x1b",
            b"\xf0\x9f\x98",
            b"\x1b]0;a\x1b[2",
        ];
        for sample in samples {
            let (ground, tail, ..) = track(&[b"ab", sample].concat());
            let start = if sample.ends_with(b"[2") { 5 } else { 0 };
            assert!(!ground);
            assert_eq!(tail, sample[start..]);
        }
        assert_eq!(track(b"\x1b[1\r\n;2").1, b"\x1b[1;2");
        assert_eq!(track(b"\xe2\x1b[").1, b"\x1b[");
    }

    #[test]
    fn endless_sequence_is_bounded() {
        let mut long = b"\x1b]0;".to_vec();
        long.resize(TAIL_MAX + 10, b'a');
        let (ground, tail, overflowed, ..) = track(&long);
        assert!(!ground && tail.is_empty() && overflowed);
        long.push(BEL);
        let (ground, _, overflowed, ..) = track(&long);
        assert!(ground && !overflowed);
    }

    #[test]
    fn alternate_screen_is_followed() {
        for mode in ["47", "1047", "1049", "1;1049"] {
            assert!(track(format!("\x1b[?{mode}h").as_bytes()).3);
            assert!(!track(format!("\x1b[?{mode}h\x1b[?{mode}l").as_bytes()).3);
        }
        assert!(!track(b"\x1b[?25h\x1b[47h").3);
        assert!(!track(b"\x1b[?1049h\x1bc").3);
    }

    #[test]
    fn scroll_region_is_followed() {
        assert_eq!(track(b"\x1b[2;10r").4, Some((2, 10)));
        assert_eq!(track(b"\x1b[5r").4, Some((5, 0)));
        assert_eq!(track(b"\x1b[2;10r\x1b[9;3r\x1b[?1r").4, Some((2, 10)));
        for clear in [&b"\x1b[r"[..], b"\x1bc", b"\x1b[!p"] {
            assert_eq!(track(&[b"\x1b[2;10r", clear].concat()).4, None);
        }
        let mut t = Tracker::default();
        t.feed(b"\x1b[2;10r");
        t.resized();
        assert_eq!(t.region(), None);
    }

    #[test]
    fn osc52_is_removed() {
        let samples: [&[u8]; 7] = [
            b"\x1b]52;c;aGk=\x07",
            b"\x1b]52;c;aGk=\x1b\\",
            b"\x1b]52;c;?\x18",
            b"\x1b]052;c;aGk=\x07",
            b"\x1b]5\x002;c;aGk=\x07",
            b"\x1b]52;c;endless",
            b"\x1b]52;c;a\x1b]52;c;b\x07",
        ];
        for sample in samples {
            assert_eq!(filter(&[b"a", sample].concat()), b"a", "{sample:?}");
        }
        assert_eq!(filter(b"\x1b\n]52;c;x\x07b"), b"\nb");
        assert_eq!(filter(b"\x1b\x1b]52;c;x\x07"), b"\x1b");
        assert_eq!(filter(b"\x1b]52;c;x\x1b[m"), b"\x1b[m");
    }

    #[test]
    fn everything_else_passes_untouched() {
        let samples: [&[u8]; 8] = [
            b"text \x1b[31m red",
            b"\x1b]0;52;x\x07",
            b"\x1b]520;x\x1b\\",
            b"\x1b]5;x\x07",
            b"\x1b]52\x07",
            b"\x1bP1$r\x1b\\",
            b"\x1b] 52;x\x07",
            b"\x1b]8;;http://a\x1b\\",
        ];
        for sample in samples {
            assert_eq!(filter(sample), sample);
        }
    }

    #[test]
    fn endless_introducer_is_bounded() {
        let mut f = Osc52Filter::default();
        let mut out = Vec::new();
        f.filter(b"\x1b]", &mut out);
        f.filter(&[b'0'; 1000], &mut out);
        assert!(f.held.len() <= HELD_MAX);
        f.filter(b"52;x\x07", &mut out);
        assert!(out.is_empty());
    }

    /// Expected event with the given modifiers.
    fn key(code: char, ctrl: bool, alt: bool, shift: bool, kind: KeyKind) -> Option<KeyEvent> {
        Some(KeyEvent {
            code,
            ctrl,
            alt,
            shift,
            kind,
        })
    }

    #[test]
    fn keys_are_decoded() {
        use KeyKind::*;
        let ctrl = key('\\', true, false, false, Press);
        assert_eq!(decode_key(b"\x1b[92;5u"), ctrl);
        assert_eq!(decode_key(b"\x1b[92;197u"), ctrl);
        assert_eq!(decode_key(b"\x1b[27;5;92~"), ctrl);
        assert_eq!(
            decode_key(b"\x1b[97u"),
            key('a', false, false, false, Press)
        );
        assert_eq!(
            decode_key(b"\x1b[97:65:97;4:3;65u"),
            key('a', false, true, true, Release)
        );
        assert_eq!(
            decode_key(b"\x1b[97;1:2u"),
            key('a', false, false, false, Repeat)
        );
    }

    #[test]
    fn other_input_is_not_a_key() {
        let samples: [&[u8]; 9] = [
            b"",
            b"a",
            b"\x1b[?1u",
            b"\x1b[92;0u",
            b"\x1b[92;9u",
            b"\x1b[92;5:4u",
            b"\x1b[99999999;5u",
            b"\x1b[92;5",
            b"\x1b[27;5~",
        ];
        for sample in samples {
            assert_eq!(decode_key(sample), None, "{sample:?}");
        }
    }

    #[test]
    fn replies_are_told_from_keys() {
        let replies: [&[u8]; 11] = [
            b"\x1b[?62;52c",
            b"\x1b[12;40R",
            b"\x1b[0n",
            b"\x1b[?2004;1$y",
            b"\x1b[8;24;80t",
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[?5u",
            b"\x1b]11;rgb:0/0/0\x07",
            b"\x1bP>|term\x1b\\",
            b"\x1b[I\x1b[0n",
        ];
        assert!(replies.iter().all(|r| is_terminal_reply(r)));
        let keys: [&[u8]; 9] = [
            b"",
            b"a",
            b"\x1b",
            b"\x1b[A",
            b"\x1b[92;5u",
            b"\x1b]11;cut",
            b"\x1bP",
            b"\x1b[0na",
            b"\x1b[1;2",
        ];
        assert!(!keys.iter().any(|k| is_terminal_reply(k)));
    }

    #[test]
    fn printable_shows_controls() {
        assert_eq!(printable("a\x1b\n\x7fé"), "a^[^J^?é");
        assert_eq!(printable("\u{9b}\u{202e}"), "\\u{9b}\\u{202e}");
    }
}
