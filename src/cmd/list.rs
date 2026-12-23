//! List the sessions.

use crate::cli::ListArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// List the sessions.
pub fn run(_args: ListArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
