//! Prefix key recognition in the user's input.

use std::time::{Duration, Instant};

use crate::config::Keys;
use crate::seq::{KeyEvent, KeyKind, decode_key, is_terminal_reply};

/// Longest time bytes are held while they may still form a known sequence.
const HOLD: Duration = Duration::from_millis(20);
/// Longest sequence held or read as one key.
const SEQ_MAX: usize = 64;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const ESC: u8 = 0x1b;

/// What the client does with a piece of input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Forward(Vec<u8>),
    Detach,
    Switch,
    Help,
}

/// Separates the prefix commands from the bytes meant for the program.
pub struct InputFilter {
    keys: Keys,
    /// Bytes of a sequence that is not complete yet.
    pending: Vec<u8>,
    deadline: Option<Instant>,
    /// The prefix was pressed and the next key decides.
    waiting: bool,
    /// Inside a bracketed paste, the number of end marker bytes matched.
    paste: Option<usize>,
}

impl InputFilter {
    /// Build a filter for the given keys.
    pub fn new(keys: &Keys) -> Self {
        Self {
            keys: keys.clone(),
            pending: Vec::new(),
            deadline: None,
            waiting: false,
            paste: None,
        }
    }

    /// Take the next bytes typed or pasted by the user.
    pub fn push(&mut self, b: &[u8], now: Instant) -> Vec<Action> {
        let mut out = self.flush(now);
        let held = self.pending.len();
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(b);
        let used = self.consume(&buf, &mut out);
        self.pending = buf.split_off(used);
        if self.pending.is_empty() {
            self.deadline = None;
        } else if used > 0 || held == 0 {
            self.deadline = Some(now + HOLD);
        }
        out
    }

    /// When [`InputFilter::flush`] must be called, if bytes are held.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Release the held bytes once their time is over.
    pub fn flush(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if self.deadline.is_some_and(|d| now >= d) {
            self.deadline = None;
            let held = std::mem::take(&mut self.pending);
            // A cut key after the prefix is an unknown key: dropped.
            if !std::mem::take(&mut self.waiting) {
                forward(&mut out, &held);
            }
        }
        out
    }

    /// Handle as much of `buf` as possible and return how much that was.
    fn consume(&mut self, buf: &[u8], out: &mut Vec<Action>) -> usize {
        let mut at = 0;
        while at < buf.len() {
            let rest = &buf[at..];
            let used = if self.paste.is_some() {
                self.pasted(rest, out)
            } else if self.waiting {
                self.command(rest, out)
            } else {
                self.plain(rest, out)
            };
            match used {
                Some(n) => at += n,
                None => break,
            }
        }
        at
    }

    /// Forward pasted bytes up to and including the end marker.
    fn pasted(&mut self, b: &[u8], out: &mut Vec<Action>) -> Option<usize> {
        let mut matched = self.paste.unwrap_or(0);
        let mut used = 0;
        while used < b.len() && matched < PASTE_END.len() {
            matched = if b[used] == PASTE_END[matched] {
                matched + 1
            } else {
                usize::from(b[used] == ESC)
            };
            used += 1;
        }
        self.paste = (matched < PASTE_END.len()).then_some(matched);
        forward(out, &b[..used]);
        Some(used)
    }

    /// Outside a paste and a command: look for the prefix or a paste start.
    fn plain(&mut self, b: &[u8], out: &mut Vec<Action>) -> Option<usize> {
        let special = |&c: &u8| c == ESC || c == self.keys.prefix;
        let run = b.iter().position(special).unwrap_or(b.len());
        if run > 0 {
            forward(out, &b[..run]);
            return Some(run);
        }
        if b[0] == self.keys.prefix {
            self.waiting = true;
            return Some(1);
        }
        self.escape(b, out)
    }

    /// Read what starts with ESC; `None` while it may still be special.
    fn escape(&mut self, b: &[u8], out: &mut Vec<Action>) -> Option<usize> {
        if b.starts_with(PASTE_START) {
            self.paste = Some(0);
            forward(out, PASTE_START);
            return Some(PASTE_START.len());
        }
        if let Some(len) = key_len(b)
            && decode_key(&b[..len]).is_some_and(|k| k.kind == KeyKind::Press && self.is_prefix(k))
        {
            self.waiting = true;
            return Some(len);
        }
        if self.may_be_special(b) {
            return None;
        }
        forward(out, &b[..1]);
        Some(1)
    }

    /// True when `b` is a proper prefix of an encoding of the prefix or of a paste start.
    fn may_be_special(&self, b: &[u8]) -> bool {
        let code = u32::from(prefix_char(self.keys.prefix));
        let other = format!("\x1b[27;5;{code}~");
        let kitty = format!("\x1b[{code}");
        let proper = |full: &[u8]| b.len() < full.len() && full.starts_with(b);
        if proper(PASTE_START) || proper(other.as_bytes()) || kitty.as_bytes().starts_with(b) {
            return true;
        }
        b.len() < SEQ_MAX
            && b.strip_prefix(kitty.as_bytes()).is_some_and(|params| {
                matches!(params.first(), Some(b';' | b':'))
                    && params
                        .iter()
                        .all(|c| matches!(c, b'0'..=b'9' | b';' | b':'))
            })
    }

    /// Read the key that follows the prefix.
    fn command(&mut self, b: &[u8], out: &mut Vec<Action>) -> Option<usize> {
        if b.starts_with(PASTE_START) {
            self.waiting = false;
            return Some(0);
        }
        let len = key_len(b)?;
        let key = &b[..len];
        if is_terminal_reply(key) {
            forward(out, key);
        } else if !is_ignored(key) {
            self.waiting = false;
            self.decide(key, out);
        }
        Some(len)
    }

    /// Act on the key pressed after the prefix.
    fn decide(&self, key: &[u8], out: &mut Vec<Action>) {
        let event = decode_key(key);
        if key == [self.keys.prefix] || event.is_some_and(|k| self.is_prefix(k)) {
            forward(out, key);
            return;
        }
        let pressed = match event {
            Some(k) => (!k.alt).then(|| shifted(key, k)),
            None => plain_char(key),
        };
        match pressed {
            Some(c) if c == self.keys.detach => out.push(Action::Detach),
            Some(c) if c == self.keys.switch => out.push(Action::Switch),
            Some(c) if c == self.keys.help => out.push(Action::Help),
            _ => {}
        }
    }

    /// True when the event is the prefix chord.
    fn is_prefix(&self, k: KeyEvent) -> bool {
        k.ctrl && !k.alt && !k.shift && k.code == prefix_char(self.keys.prefix)
    }
}

/// Append bytes to the last `Forward`, or start one.
fn forward(out: &mut Vec<Action>, b: &[u8]) {
    if b.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(Action::Forward(last)) => last.extend_from_slice(b),
        _ => out.push(Action::Forward(b.to_vec())),
    }
}

/// The key that, with Ctrl, sends the control byte `prefix`.
fn prefix_char(prefix: u8) -> char {
    char::from(prefix | 0x40).to_ascii_lowercase()
}

/// Length of the key or reply at the start of `b`; `None` while it is cut.
fn key_len(b: &[u8]) -> Option<usize> {
    let len = match b {
        [] | [ESC] => return None,
        [ESC, b'[', rest @ ..] => csi_len(rest),
        [ESC, b'O', rest @ ..] => (!rest.is_empty()).then_some(3),
        [ESC, b']' | b'P', rest @ ..] => rest
            .iter()
            .position(|&c| c == 0x07 || c == b'\\')
            .map(|n| n + 3),
        [ESC, ESC, ..] => Some(1),
        [ESC, ..] => Some(2),
        [first, ..] => char_len(*first, b.len()),
    };
    // An endless sequence is cut at the bound.
    len.or((b.len() >= SEQ_MAX).then_some(b.len()))
}

/// Length of a control sequence, given what follows `CSI`.
fn csi_len(rest: &[u8]) -> Option<usize> {
    let end = rest.iter().position(|c| !(0x20..0x40).contains(c))?;
    // Any other byte ends the sequence without being part of it.
    Some(end + 2 + usize::from((0x40..=0x7e).contains(&rest[end])))
}

/// Length of the UTF-8 character starting with `first`, if it is all there.
fn char_len(first: u8, available: usize) -> Option<usize> {
    let len = match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    };
    (available >= len).then_some(len)
}

/// True for key releases, key repeats and bare modifier or lock keys.
fn is_ignored(key: &[u8]) -> bool {
    match decode_key(key) {
        Some(k) => {
            k.kind != KeyKind::Press || matches!(u32::from(k.code), 57358..=57360 | 57441..=57454)
        }
        // Arrows and function keys carry their event type the same way.
        None => key.starts_with(b"\x1b[") && key.windows(2).any(|w| w == b":2" || w == b":3"),
    }
}

/// The character of a key sent without an extended encoding.
fn plain_char(key: &[u8]) -> Option<char> {
    match *key {
        // Ctrl held with a letter.
        [c @ 1..=26] => Some(char::from(c | 0x60)),
        _ => std::str::from_utf8(key)
            .ok()?
            .chars()
            .next()
            .filter(|&c| c != '\x1b'),
    }
}

/// The character typed by a decoded key, taking Shift into account.
fn shifted(key: &[u8], event: KeyEvent) -> char {
    if !event.shift || !key.ends_with(b"u") {
        return event.code;
    }
    let first = key[2..].split(|&c| c == b';' || c == b'u').next();
    let reported = first
        .and_then(|f| f.split(|&c| c == b':').nth(1))
        .and_then(|d| std::str::from_utf8(d).ok()?.parse().ok())
        .and_then(char::from_u32);
    // Without the reported key, assume a US layout for `?`.
    reported.unwrap_or(if event.code == '/' { '?' } else { event.code })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIXES: [&[u8]; 5] = [
        b"\x1c",
        b"\x1b[92;5u",
        b"\x1b[92;197u",
        b"\x1b[92;5:1u",
        b"\x1b[27;5;92~",
    ];

    /// Filter the chunks in order without letting any time pass.
    fn run(chunks: &[&[u8]]) -> Vec<Action> {
        let mut filter = InputFilter::new(&Keys::default());
        let now = Instant::now();
        let mut out = Vec::new();
        for chunk in chunks {
            for action in filter.push(chunk, now) {
                match action {
                    Action::Forward(b) => forward(&mut out, &b),
                    other => out.push(other),
                }
            }
        }
        out
    }

    /// Check the result whole, cut in two anywhere, and byte by byte.
    fn check(input: &[u8], expected: &[Action]) {
        assert_eq!(run(&[input]), expected, "{input:?}");
        for at in 0..=input.len() {
            let (a, b) = input.split_at(at);
            assert_eq!(run(&[a, b]), expected, "{input:?} cut at {at}");
        }
        let bytes: Vec<&[u8]> = input.chunks(1).collect();
        assert_eq!(run(&bytes), expected, "{input:?} byte by byte");
    }

    /// A `Forward` action.
    fn fwd(b: &[u8]) -> Action {
        Action::Forward(b.to_vec())
    }

    #[test]
    fn every_prefix_encoding_runs_the_commands() {
        for prefix in PREFIXES {
            let cases: [(&[u8], Action); 10] = [
                (b"d", Action::Detach),
                (b"\x04", Action::Detach),
                (b"\x1b[100u", Action::Detach),
                (b"\x1b[100;5u", Action::Detach),
                (b"\x1b[27;5;100~", Action::Detach),
                (b"s", Action::Switch),
                (b"?", Action::Help),
                (b"\x1b[47;2u", Action::Help),
                (b"\x1b[44:63;2u", Action::Help),
                (b"\x1b[27;2;63~", Action::Help),
            ];
            for (key, action) in cases {
                check(
                    &[b"a", prefix, key, b"z"].concat(),
                    &[fwd(b"a"), action, fwd(b"z")],
                );
            }
        }
    }

    #[test]
    fn prefix_twice_sends_the_literal_key() {
        for first in PREFIXES {
            for second in PREFIXES {
                check(&[first, second].concat(), &[fwd(second)]);
            }
        }
    }

    #[test]
    fn releases_and_modifiers_are_skipped() {
        let noise = b"\x1b[92;5:3u\x1b[57442;5u\x1b[92;5:2u\x1b[1;1:3A";
        check(&[b"\x1c", &noise[..], b"d"].concat(), &[Action::Detach]);
        check(b"\x1b[92;5:3u", &[fwd(b"\x1b[92;5:3u")]);
    }

    #[test]
    fn unknown_keys_are_dropped() {
        for key in [&b"x"[..], "é".as_bytes(), b"\x1b[A", b"\x1bOP", b"\x1bd"] {
            check(&[b"\x1c", key, b"z"].concat(), &[fwd(b"z")]);
        }
    }

    #[test]
    fn terminal_replies_do_not_answer_the_prefix() {
        check(b"\x1c\x1b[Id", &[fwd(b"\x1b[I"), Action::Detach]);
    }

    #[test]
    fn other_sequences_are_untouched() {
        let input = b"\x1b[A\x1b[92;3u\x1b[9\x1b\x1b[27;5;93~\x1b]11;x\x07";
        check(input, &[fwd(input)]);
    }

    #[test]
    fn prefix_in_a_paste_does_nothing() {
        let paste = b"\x1b[200~a\x1cd\x1b[92;5ud\x1b[20\x1b[201~";
        check(
            &[&paste[..], b"\x1cd"].concat(),
            &[fwd(paste), Action::Detach],
        );
        check(&[b"\x1c", &paste[..]].concat(), &[fwd(paste)]);
    }

    #[test]
    fn large_paste_is_identical() {
        let body: Vec<u8> = (0..200 * 1024).map(|i| (i % 251) as u8).collect();
        let input = [PASTE_START, &body, PASTE_END].concat();
        for size in [1, 4096, 65_536] {
            let chunks: Vec<&[u8]> = input.chunks(size).collect();
            assert!(run(&chunks) == [fwd(&input)], "chunks of {size}");
        }
    }

    #[test]
    fn lone_escape_is_held_20_ms_at_most() {
        let mut filter = InputFilter::new(&Keys::default());
        let start = Instant::now();
        assert!(filter.push(b"\x1b", start).is_empty());
        assert_eq!(filter.deadline(), Some(start + HOLD));
        assert!(filter.flush(start + HOLD / 2).is_empty());
        assert_eq!(filter.flush(start + HOLD), [fwd(b"\x1b")]);
        assert_eq!(filter.deadline(), None);
    }

    #[test]
    fn more_bytes_do_not_extend_the_delay() {
        let mut filter = InputFilter::new(&Keys::default());
        let start = Instant::now();
        filter.push(b"\x1b", start);
        filter.push(b"[", start + HOLD / 2);
        assert_eq!(filter.deadline(), Some(start + HOLD));
        assert_eq!(filter.push(b"x", start + HOLD), [fwd(b"\x1b[x")]);
    }

    #[test]
    fn prefix_has_no_timeout() {
        let mut filter = InputFilter::new(&Keys::default());
        let start = Instant::now();
        filter.push(b"\x1c", start);
        assert_eq!(filter.deadline(), None);
        assert_eq!(filter.push(b"d", start + HOLD * 1000), [Action::Detach]);
    }

    #[test]
    fn letter_prefix_is_recognised() {
        let keys = Keys {
            prefix: 0x01,
            ..Keys::default()
        };
        let mut filter = InputFilter::new(&keys);
        let out = filter.push(b"\x1b[97;5ud\x01s", Instant::now());
        assert_eq!(out, [Action::Detach, Action::Switch]);
    }
}
