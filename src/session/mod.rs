//! Session process: owns the PTY and serves clients.

pub mod agent;
pub mod clients;
pub mod requests;

use crate::config::Config;
use crate::error::{Code, Error};

/// Run a session process, as started by the hidden `__session` command.
pub fn run(_cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
