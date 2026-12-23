//! Type into a session.

use crate::cli::SendArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Type into a session.
pub fn run(_args: SendArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
