//! Leave the current session without stopping it.

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Leave the current session without stopping it.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
