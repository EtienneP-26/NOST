//! Command-line definition of `nost`.

use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

const EXIT_CODES: &str = "\
Examples:
  nost new work                 create a session and enter it
  nost open                     enter the session that waits for you
  nost list                     see what is running

Exit codes:
  0 success                     5 refused by the policy
  1 other failure               6 wait timed out
  2 usage or config error       7 session ended before the condition
  3 session not found           8 incompatible session version
  4 name already exists         9 not possible here (no terminal, nested)";

/// Persistent terminal sessions over SSH, for humans and AI agents.
#[derive(Debug, Parser)]
#[command(name = "nost", version, after_help = EXIT_CODES)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Every command of `nost`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a session and enter it
    #[command(after_help = "Examples:
  nost new work
  nost new build -d --dir ~/app --group ci -- cargo build --release
  nost new agent \"claude\"")]
    New(NewArgs),
    /// Enter a session, or switch to it from inside one
    #[command(after_help = "Examples:
  nost open            the oldest waiting session, else pick from a list
  nost open work
  nost open work --read-only")]
    Open(OpenArgs),
    /// List the sessions and their state
    #[command(after_help = "Examples:
  nost list
  nost list --group ci
  nost list --json")]
    List(ListArgs),
    /// Stop a session and its process tree
    #[command(after_help = "Examples:
  nost stop work
  nost stop --group ci")]
    Stop(StopArgs),
    /// Leave the current session without stopping it
    #[command(after_help = "Example:
  nost detach          run inside a session; the prefix key then 'd' does the same")]
    Detach(NoArgs),
    /// Rename a session
    #[command(after_help = "Example:
  nost rename work api")]
    Rename(RenameArgs),
    /// Check the terminal, clipboard and system, and explain fixes
    #[command(after_help = "Example:
  nost doctor")]
    Doctor(NoArgs),
    /// Print shell completions
    #[command(after_help = "Examples:
  nost completions bash > ~/.local/share/bash-completion/completions/nost
  nost completions zsh > ~/.zfunc/_nost
  nost completions fish > ~/.config/fish/completions/nost.fish")]
    Completions(CompletionsArgs),
    /// Copy standard input to the clipboard of your local device
    #[command(after_help = "Example:
  cat key.pub | nost copy")]
    Copy(NoArgs),
    /// Type into a session (for agents; limited by default)
    #[command(after_help = "Examples:
  nost send build \"cargo test\" --limited
  nost send build --key ctrl-c
  cat script.sh | nost send build --stdin")]
    Send(SendArgs),
    /// Print the text of a session, without escape codes
    #[command(after_help = "Examples:
  nost read build
  nost read build --lines 200
  nost read build --since-last --json")]
    Read(ReadArgs),
    /// Block until a session reaches a state, shows a text or goes quiet
    #[command(after_help = "Examples:
  nost wait build --state done,failed --timeout 10m
  nost wait build --match 'listening on' --timeout 30s
  nost wait build --idle 2s")]
    Wait(WaitArgs),
    /// Prepare a command that you finish, for example to type a password
    #[command(after_help = "Examples:
  nost handoff install \"sudo apt install ripgrep\"
  nost handoff deploy --prefill --note 'check the host' \"./deploy.sh prod\"")]
    Handoff(HandoffArgs),
    /// Print the guide for AI agents
    #[command(after_help = "Example:
  nost agent-guide")]
    AgentGuide(NoArgs),
    /// Inspect the policy that limits agent commands
    #[command(after_help = "Example:
  nost policy show")]
    Policy(PolicyArgs),
    /// Internal: run a session process
    #[command(name = "__session", hide = true)]
    Session,
    /// Internal: print the man page
    #[command(name = "__man", hide = true)]
    Man,
}

/// A command without arguments.
#[derive(Debug, Args)]
pub struct NoArgs {}

/// Arguments of `nost new`.
#[derive(Debug, Args)]
pub struct NewArgs {
    /// Session name: letters, digits, '-' and '_'
    pub name: String,
    /// Directory to start in [default: current]
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Group of the session
    #[arg(long)]
    pub group: Option<String>,
    /// Create the session without entering it
    #[arg(short, long)]
    pub detached: bool,
    /// Program to run, after '--' [default: your shell]
    #[arg(last = true)]
    pub command: Vec<String>,
}

/// Arguments of `nost open`.
#[derive(Debug, Args)]
pub struct OpenArgs {
    /// Session to enter
    pub name: Option<String>,
    /// Watch without typing
    #[arg(long)]
    pub read_only: bool,
}

/// Arguments of `nost list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only the sessions of this group
    #[arg(long)]
    pub group: Option<String>,
    /// Print JSON for programs
    #[arg(long)]
    pub json: bool,
}

/// Arguments of `nost stop`: one session or one group.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").required(true)))]
pub struct StopArgs {
    /// Session to stop
    #[arg(group = "target")]
    pub name: Option<String>,
    /// Stop every session of this group
    #[arg(long, group = "target")]
    pub group: Option<String>,
}

/// Arguments of `nost rename`.
#[derive(Debug, Args)]
pub struct RenameArgs {
    /// Current name
    pub old: String,
    /// New name
    pub new: String,
}

/// Arguments of `nost completions`.
#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Shell to complete for: bash, zsh or fish
    #[arg(value_parser = shell, hide_possible_values = true)]
    pub shell: Shell,
}

/// Permission mode of `send` and `handoff`.
#[derive(Debug, Args)]
pub struct Mode {
    /// Apply the project policy (the default)
    #[arg(long, conflicts_with = "full")]
    pub limited: bool,
    /// Skip the policy; only when the user asks for it
    #[arg(long)]
    pub full: bool,
}

/// Arguments of `nost send`: text, keys or standard input.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("input").required(true).multiple(true)))]
pub struct SendArgs {
    /// Session to type into
    pub name: String,
    /// Text to type, followed by Enter
    #[arg(group = "input")]
    pub text: Option<String>,
    /// Key to press, such as ctrl-c, enter or up (repeatable)
    #[arg(long = "key", value_name = "KEY", group = "input")]
    pub keys: Vec<String>,
    /// Read the text from standard input
    #[arg(long, group = "input", conflicts_with = "text")]
    pub stdin: bool,
    /// Do not press Enter after the text
    #[arg(long)]
    pub no_enter: bool,
    #[command(flatten)]
    pub mode: Mode,
}

/// Arguments of `nost read`.
#[derive(Debug, Args)]
pub struct ReadArgs {
    /// Session to read
    pub name: String,
    /// Number of last lines, up to 10000 [default: 50]
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10_000))]
    pub lines: Option<u32>,
    /// Only the visible screen
    #[arg(long, conflicts_with = "lines")]
    pub screen: bool,
    /// Only what appeared since the previous such read
    #[arg(long, conflicts_with_all = ["lines", "screen"])]
    pub since_last: bool,
    /// Print JSON for programs
    #[arg(long)]
    pub json: bool,
}

/// States that `nost wait --state` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StateArg {
    Working,
    Waiting,
    Idle,
    Done,
    Failed,
}

/// Arguments of `nost wait`: exactly one condition.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("condition").required(true)))]
pub struct WaitArgs {
    /// Session to watch
    pub name: String,
    /// Wait for one of these states (comma separated)
    #[arg(long, value_enum, value_delimiter = ',', group = "condition")]
    pub state: Vec<StateArg>,
    /// Wait for a line matching this regular expression
    #[arg(long = "match", value_name = "REGEX", group = "condition")]
    pub pattern: Option<String>,
    /// Wait until there is no output for this long (500ms, 30s, 5m, 2h)
    #[arg(long, value_name = "DURATION", value_parser = duration, group = "condition")]
    pub idle: Option<Duration>,
    /// Give up after this long, with exit code 6
    #[arg(long, value_name = "DURATION", value_parser = duration)]
    pub timeout: Option<Duration>,
}

/// Arguments of `nost handoff`.
#[derive(Debug, Args)]
pub struct HandoffArgs {
    /// Name of the session to create
    pub name: String,
    /// Command for the human, as one quoted string
    pub command: String,
    /// Type the command without Enter, so the human reviews it first
    #[arg(long)]
    pub prefill: bool,
    /// Explanation shown to the human
    #[arg(long)]
    pub note: Option<String>,
    /// Directory to start in [default: current]
    #[arg(long)]
    pub dir: Option<PathBuf>,
    #[command(flatten)]
    pub mode: Mode,
}

/// Arguments of `nost policy`.
#[derive(Debug, Args)]
pub struct PolicyArgs {
    #[command(subcommand)]
    pub action: PolicyAction,
}

/// Actions of `nost policy`.
#[derive(Debug, Subcommand)]
pub enum PolicyAction {
    /// Show the effective rules for the current project
    Show,
}

/// Parse a shell name among the three supported ones.
fn shell(s: &str) -> Result<Shell, String> {
    match s {
        "bash" => Ok(Shell::Bash),
        "zsh" => Ok(Shell::Zsh),
        "fish" => Ok(Shell::Fish),
        _ => Err("expected bash, zsh or fish".into()),
    }
}

/// Parse `500ms`, `30s`, `5m`, `2h` or a plain number of seconds.
fn duration(s: &str) -> Result<Duration, String> {
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (number, unit) = s.split_at(split);
    let millis: u64 = match unit {
        "ms" => 1,
        "" | "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err("unknown unit, use ms, s, m or h".into()),
    };
    let number: u64 = number.parse().map_err(|_| "expected a number")?;
    number
        .checked_mul(millis)
        .map(Duration::from_millis)
        .ok_or_else(|| "duration too large".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Options are options, before or after the quoted handoff command.
    #[test]
    fn handoff_options_may_follow_the_command() {
        use clap::Parser;
        for args in [
            ["nost", "handoff", "x", "a b", "--note", "n", "--full"],
            ["nost", "handoff", "--full", "--note", "n", "x", "a b"],
        ] {
            let Command::Handoff(got) = Cli::try_parse_from(args).unwrap().command else {
                panic!("not a handoff");
            };
            assert_eq!(got.command, "a b");
            assert_eq!(got.note.as_deref(), Some("n"));
            assert!(got.mode.full);
        }
    }

    /// The program of `new` needs `--`, so that its options are never mixed up.
    #[test]
    fn new_takes_its_program_after_two_dashes() {
        use clap::Parser;
        assert!(Cli::try_parse_from(["nost", "new", "x", "top"]).is_err());
        assert!(Cli::try_parse_from(["nost", "new", "x", "-d", "--", "top", "-d", "1"]).is_ok());
    }
}
