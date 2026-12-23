//! User-visible errors and exit codes.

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
