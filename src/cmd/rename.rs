//! Rename a session.

use std::time::Duration;

use crate::cli::RenameArgs;
use crate::config::Config;
use crate::error::{Code, Error};
use crate::proto::{Reply, Request};
use crate::{ipc, paths};

/// Time the session has to answer.
const ANSWER: Duration = Duration::from_secs(10);

/// Rename a session.
pub fn run(args: RenameArgs, _cfg: &Config) -> Result<(), Error> {
    paths::valid_name(&args.new)?;
    let request = Request::Rename { new: args.new };
    match ipc::request(&args.old, &request, Some(ANSWER))? {
        Reply::Done => Ok(()),
        _ => {
            let msg = format!("session '{}' sent an unexpected answer", args.old);
            Err(Error::new(Code::Version, msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::list::fake;
    use crate::proto::Response;

    /// Run `rename` with the default configuration.
    fn rename(old: &str, new: &str) -> Result<(), Error> {
        let args = RenameArgs {
            old: old.into(),
            new: new.into(),
        };
        run(args, &Config::default())
    }

    /// The session receives the new name.
    #[test]
    fn sends_the_new_name() {
        let Some(dir) = fake::sandbox() else { return };
        let requests = fake::session(&dir, "web", None);
        rename("web", "api").unwrap();
        let expected = Request::Rename { new: "api".into() };
        assert_eq!(requests.try_recv().unwrap(), expected);
        assert_eq!(rename("web", "a/b").unwrap_err().code, Code::Usage);
        assert!(requests.try_recv().is_err());
        assert_eq!(rename("nope", "api").unwrap_err().code, Code::NotFound);
    }

    /// The refusal of the session reaches the user.
    #[test]
    fn reports_a_taken_name() {
        let Some(dir) = fake::sandbox() else { return };
        fake::serve(&dir, "web", |_| {
            Response::from(Error::new(Code::Exists, "session 'db' already exists"))
        });
        assert_eq!(rename("web", "db").unwrap_err().code, Code::Exists);
    }
}
