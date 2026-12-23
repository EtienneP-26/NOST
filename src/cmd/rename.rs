//! Rename a session.

use crate::cli::RenameArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Rename a session.
pub fn run(_args: RenameArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
