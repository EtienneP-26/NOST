//! Print the guide for AI agents.

use std::io::{ErrorKind, Write};

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// The guide, embedded so it cannot drift from the binary.
const GUIDE: &str = include_str!("../../docs/for-agents.md");

/// Print the guide for AI agents.
pub fn run(_args: NoArgs, _cfg: &Config) -> Result<(), Error> {
    write_guide(&mut std::io::stdout())
}

/// Write the guide as it is; a closed pipe is not a failure.
fn write_guide(out: &mut impl Write) -> Result<(), Error> {
    match out.write_all(GUIDE.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => {
            Err(Error::new(Code::Other, format!("cannot write: {e}")))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use serde_json::{Value, json};

    use super::*;
    use crate::cli::ListArgs;
    use crate::cmd::list::{self, fake};
    use crate::proto::{Reply, Response, SessionInfo};

    /// Set in the child process that only prints the list.
    const CHILD: &str = "NOST_SCHEMA_CHILD";

    /// The output of `nost list --json`, run by this test again in a child process.
    fn real_list(dir: &Path) -> String {
        let test = std::thread::current().name().unwrap().to_owned();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([test.as_str(), "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("NOST_RUNTIME_DIR", dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let start = text.find("{\"schema\"").expect("no JSON printed");
        text[start..].lines().next().unwrap().to_owned()
    }

    /// The real output matches the published schema, and wrong documents do not.
    #[test]
    fn list_json_matches_the_schema() {
        if std::env::var_os(CHILD).is_some() {
            let args = ListArgs {
                group: None,
                json: true,
            };
            return list::run(args, &Config::default()).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        fake::session(dir.path(), "empty", None);
        let full = SessionInfo {
            reason: Some("exit 2".into()),
            foreground: Some("make".into()),
            exit_code: Some(2),
            exit_signal: Some(9),
            ..fake::info("full", Some("ci"))
        };
        fake::serve(dir.path(), "full", move |_| {
            Response::Ok(Reply::Info(full.clone()))
        });
        let real: Value = serde_json::from_str(&real_list(dir.path())).unwrap();
        assert_eq!(real["sessions"].as_array().unwrap().len(), 2);
        let schema = include_str!("../../docs/schemas/list.v1.json");
        let schema = serde_json::from_str(schema).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(validator.is_valid(&real), "{real}");

        for (field, value) in [("state", json!("asleep")), ("pid", json!("10"))] {
            let mut wrong = real.clone();
            wrong["sessions"][0][field] = value;
            assert!(!validator.is_valid(&wrong), "{field}");
        }
        let mut missing = real.clone();
        missing["sessions"][0]
            .as_object_mut()
            .unwrap()
            .remove("reason");
        assert!(!validator.is_valid(&missing));
        assert!(!validator.is_valid(&json!({"schema": 2, "sessions": []})));
    }

    /// What is printed is the file, byte for byte.
    #[test]
    fn guide_is_the_file() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/for-agents.md");
        let mut out = Vec::new();
        write_guide(&mut out).unwrap();
        assert_eq!(out, std::fs::read(file).unwrap());
    }
}
