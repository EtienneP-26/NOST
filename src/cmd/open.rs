//! Enter a session.

use crate::cli::OpenArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Enter a session.
pub fn run(_args: OpenArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
