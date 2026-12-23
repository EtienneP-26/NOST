//! Print shell completions and the man page.

use crate::cli::CompletionsArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Print shell completions and the man page.
pub fn run(_args: CompletionsArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}

/// Print the man page, as asked by the hidden `__man` command.
pub fn man(_cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
