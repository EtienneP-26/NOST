//! Prepare a command that the human finishes.

use crate::cli::HandoffArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Prepare a command that the human finishes.
pub fn run(_args: HandoffArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
