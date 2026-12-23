//! Copy standard input to the local clipboard.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::cli::NoArgs;
use crate::config::Config;
use crate::error::{Code, Error};

/// Largest input accepted, in bytes.
const LIMIT: usize = 1024 * 1024;

/// Base64 size above which some terminals drop the sequence.
const SAFE_ENCODED: usize = 74_994;

/// Copy standard input to the local clipboard.
pub fn run(_args: NoArgs, cfg: &Config) -> Result<(), Error> {
    if !cfg.clipboard.osc52 {
        let msg = "clipboard copy is turned off";
        let hint = "set osc52 = true under [clipboard] in config.toml";
        return Err(Error::new(Code::NotPossible, msg).with_hint(hint));
    }
    let mut tty = open_tty()?;
    let data = read_limited(io::stdin().lock())?;
    let (sequence, encoded) = osc52(&data);
    if encoded > SAFE_ENCODED {
        eprintln!("warning: large copy, some terminals drop it");
    }
    tty.write_all(&sequence)
        .map_err(|e| Error::new(Code::Other, format!("cannot write to the terminal: {e}")))
}

/// Open the controlling terminal, so the sequence never lands in a pipe.
fn open_tty() -> Result<File, Error> {
    let tty = OpenOptions::new().write(true).open("/dev/tty");
    tty.map_err(|_| {
        let msg = "no terminal to copy through";
        let hint = "run it from an interactive shell; over ssh, use 'ssh -t'";
        Error::new(Code::NotPossible, msg).with_hint(hint)
    })
}

/// Read all of `input`, refusing nothing at all and more than [`LIMIT`] bytes.
fn read_limited(input: impl Read) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    input
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| Error::new(Code::Other, format!("cannot read standard input: {e}")))?;
    if data.is_empty() {
        return Err(Error::new(Code::Other, "nothing to copy"));
    }
    if data.len() > LIMIT {
        return Err(Error::new(Code::Other, "input is larger than 1 MiB"));
    }
    Ok(data)
}

/// The OSC 52 sequence that sets the clipboard, and the length of its base64.
fn osc52(data: &[u8]) -> (Vec<u8>, usize) {
    let encoded = STANDARD.encode(data);
    let sequence = format!("\x1b]52;c;{encoded}\x07");
    (sequence.into_bytes(), encoded.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sequence is the one terminals expect.
    #[test]
    fn builds_an_osc52_sequence() {
        let (sequence, encoded) = osc52(b"hi");
        assert_eq!(sequence, b"\x1b]52;c;aGk=\x07");
        assert_eq!(encoded, 4);
    }

    /// The limit is inclusive and empty input leaves the clipboard alone.
    #[test]
    fn bounds_the_input() {
        let full = vec![b'a'; LIMIT];
        assert_eq!(read_limited(&full[..]).unwrap().len(), LIMIT);
        let over = vec![b'a'; LIMIT + 1];
        assert!(read_limited(&over[..]).is_err());
        assert!(read_limited(&b""[..]).is_err());
    }
}
