//! Check the environment and explain how to fix problems.

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Check the environment and explain how to fix problems.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
