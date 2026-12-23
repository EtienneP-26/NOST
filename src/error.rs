//! User-visible errors and exit codes.

use rustix::io::Errno;

use crate::seq;

/// Exit code of a failed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    Other = 1,
    Usage = 2,
    NotFound = 3,
    Exists = 4,
    Refused = 5,
    Timeout = 6,
    Ended = 7,
    Version = 8,
    NotPossible = 9,
}

/// A failure shown to the user, with a hint when there is something to do.
#[derive(Debug)]
pub struct Error {
    pub code: Code,
    pub msg: String,
    pub hint: Option<String>,
}

impl Error {
    /// Build an error without a hint.
    pub fn new(code: Code, msg: impl Into<String>) -> Self {
        Self {
            code,
            msg: msg.into(),
            hint: None,
        }
    }

    /// Attach what the user can do about the error.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Whether the peer cut the connection instead of answering.
    pub fn is_reset(&self) -> bool {
        [Errno::CONNRESET, Errno::PIPE].iter().any(|errno| {
            let cause = std::io::Error::from_raw_os_error(errno.raw_os_error());
            self.msg.ends_with(&cause.to_string())
        })
    }
}

/// `text` made safe for a terminal; its line breaks are kept.
pub fn shown(text: &str) -> String {
    let lines: Vec<_> = text.split('\n').map(seq::printable).collect();
    lines.join("\n")
}

impl std::fmt::Display for Error {
    /// Write the message alone; the hint is printed separately.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers are part of the command-line contract.
    #[test]
    fn exit_codes_match_the_contract() {
        let codes = [
            Code::Other,
            Code::Usage,
            Code::NotFound,
            Code::Exists,
            Code::Refused,
            Code::Timeout,
            Code::Ended,
            Code::Version,
            Code::NotPossible,
        ];
        for (code, expected) in codes.into_iter().zip(1u8..) {
            assert_eq!(code as u8, expected);
        }
    }

    /// Escapes are made visible, line breaks stay.
    #[test]
    fn shown_text_keeps_only_line_breaks() {
        assert_eq!(shown("a\x1b[31m\nb\r"), "a^[[31m\nb^M");
    }

    /// The hint is optional and kept apart from the message.
    #[test]
    fn hint_is_separate_from_message() {
        let err = Error::new(Code::Other, "boom");
        assert!(err.hint.is_none());
        let err = err.with_hint("try again");
        assert_eq!(err.to_string(), "boom");
        assert_eq!(err.hint.as_deref(), Some("try again"));
    }
}
