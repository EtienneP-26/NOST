//! Create a session and enter it.

use crate::cli::NewArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Create a session and enter it.
pub fn run(_args: NewArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
