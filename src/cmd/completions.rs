//! Print shell completions and the man page.

use std::io::{self, ErrorKind, Write};

use clap::CommandFactory;
use clap_complete::Shell;

use crate::cli::{Cli, CompletionsArgs};
use crate::config::Config;
use crate::error::{Code, Error};

/// Appended for bash: session names as the first argument of the commands that take one.
const BASH_SESSIONS: &str = r#"
_nost_sessions() {
    nost list --json 2>/dev/null | grep -o '"name": *"[A-Za-z0-9_-]*"' | cut -d'"' -f4
}

_nost_dynamic() {
    local cur="${COMP_WORDS[COMP_CWORD]}"
    if [[ $COMP_CWORD -eq 2 && $cur != -* && ${COMP_WORDS[1]} =~ ^(open|stop|send|read|wait|rename)$ ]]; then
        COMPREPLY=($(compgen -W "$(_nost_sessions)" -- "$cur"))
        return
    fi
    _nost "$@"
}

complete -F _nost_dynamic -o bashdefault -o default nost
"#;

/// First line of the generated zsh function, renamed so that ours takes its place.
const ZSH_HEADER: &str = "\n_nost() {\n";

/// The end of the generated zsh script, which registers the completion.
const ZSH_REGISTER: &str = r#"if [ "$funcstack[1]" = "_nost" ]; then"#;

/// The zsh `_nost`: session names first, else the generated completion.
const ZSH_SESSIONS: &str = r#"_nost_sessions() {
    nost list --json 2>/dev/null | grep -o '"name": *"[A-Za-z0-9_-]*"' | cut -d'"' -f4
}

_nost() {
    if (( CURRENT == 3 )) && [[ $words[2] == (open|stop|send|read|wait|rename) && $words[CURRENT] != -* ]]; then
        local -a sessions
        sessions=(${(f)"$(_nost_sessions)"})
        compadd -a sessions
    else
        _nost_static "$@"
    fi
}

"#;

/// Appended for fish: session names as the first argument of the commands that take one.
const FISH_SESSIONS: &str = r#"
function __nost_sessions
    nost list --json 2>/dev/null | string match -ar '"name": *"[A-Za-z0-9_-]*"' | string split -f4 '"'
end

function __nost_wants_session
    set -l words (commandline -opc)
    test (count $words) -eq 2; and contains -- $words[2] open stop send read wait rename
end

complete -c nost -n __nost_wants_session -f -a '(__nost_sessions)'
"#;

/// Print the completion script of the asked shell.
pub fn run(args: CompletionsArgs, _cfg: &Config) -> Result<(), Error> {
    print(script(args.shell).as_bytes())
}

/// The generated completion script, extended with session names.
fn script(shell: Shell) -> String {
    let mut out = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "nost", &mut out);
    let generated = String::from_utf8_lossy(&out).into_owned();
    match shell {
        Shell::Bash => generated + BASH_SESSIONS,
        Shell::Zsh => zsh(&generated),
        Shell::Fish => generated + FISH_SESSIONS,
        _ => generated,
    }
}

/// Put our `_nost` in front of the generated one, so it survives autoloading.
fn zsh(generated: &str) -> String {
    let renamed = generated.replace(ZSH_HEADER, "\n_nost_static() {\n");
    renamed.replace(ZSH_REGISTER, &format!("{ZSH_SESSIONS}{ZSH_REGISTER}"))
}

/// Print the man page, as asked by the hidden `__man` command.
pub fn man(_cfg: &Config) -> Result<(), Error> {
    let mut out = Vec::new();
    clap_mangen::Man::new(Cli::command())
        .render(&mut out)
        .map_err(|e| Error::new(Code::Other, format!("cannot build the man page: {e}")))?;
    print(&out)
}

/// Write to standard output; a reader that left early is not a failure.
fn print(bytes: &[u8]) -> Result<(), Error> {
    let mut out = io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => {
            let msg = format!("cannot write to standard output: {e}");
            Err(Error::new(Code::Other, msg))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every shell gets the commands and the session names.
    #[test]
    fn scripts_complete_session_names() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let text = script(shell);
            assert!(text.contains("agent-guide"), "{shell}");
            assert!(text.contains("nost list --json"), "{shell}");
        }
        let zsh = script(Shell::Zsh);
        assert!(zsh.contains("_nost_static() {") && zsh.contains("_nost_static \"$@\""));
    }
}
