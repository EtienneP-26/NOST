//! Print the text of a session.

use crate::cli::ReadArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Print the text of a session.
pub fn run(_args: ReadArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
