//! Stop sessions and their processes.

use crate::cli::StopArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Stop sessions and their processes.
pub fn run(_args: StopArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
