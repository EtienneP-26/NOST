//! User configuration read from `config.toml`.

use crate::error::Error;

/// Settings of `nost`.
#[derive(Debug, Default)]
pub struct Config {}

impl Config {
    /// Load the user configuration, falling back to the defaults.
    pub fn load() -> Result<Config, Error> {
        Ok(Config::default())
    }
}
