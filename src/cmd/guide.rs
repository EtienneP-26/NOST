//! Print the guide for AI agents.

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Print the guide for AI agents.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
