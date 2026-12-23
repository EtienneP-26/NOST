//! Copy standard input to the local clipboard.

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Copy standard input to the local clipboard.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
