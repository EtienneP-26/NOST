//! Show the policy of the current project.

use crate::cli::PolicyArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Show the policy of the current project.
pub fn run(_args: PolicyArgs, _cfg: &Config) -> Result<(), Error> {
    Err(Error {
        code: Code::Other,
        msg: "not implemented yet".into(),
        hint: None,
    })
}
