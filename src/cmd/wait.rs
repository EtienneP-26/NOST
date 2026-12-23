//! Block until a session meets a condition.

use crate::cli::WaitArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Block until a session meets a condition.
pub fn run(_args: WaitArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
