//! Entry point of `nost`: parses the command line, runs the command and maps errors to exit codes.

use std::process::ExitCode;

use clap::Parser;
use nost::cli::{Cli, Command};
use nost::config::Config;
use nost::error::{Error, shown};
use nost::{cmd, session};

/// Parse the arguments, run the command and report a failure on stderr.
fn main() -> ExitCode {
    let cli = Cli::parse();
    match Config::load().and_then(|cfg| dispatch(cli.command, &cfg)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report(&err),
    }
}

/// Send each command to the module that implements it.
fn dispatch(command: Command, cfg: &Config) -> Result<(), Error> {
    match command {
        Command::New(args) => cmd::new::run(args, cfg),
        Command::Open(args) => cmd::open::run(args, cfg),
        Command::List(args) => cmd::list::run(args, cfg),
        Command::Stop(args) => cmd::stop::run(args, cfg),
        Command::Detach(args) => cmd::detach::run(args, cfg),
        Command::Rename(args) => cmd::rename::run(args, cfg),
        Command::Doctor(args) => cmd::doctor::run(args, cfg),
        Command::Completions(args) => cmd::completions::run(args, cfg),
        Command::Copy(args) => cmd::copy::run(args, cfg),
        Command::Send(args) => cmd::send::run(args, cfg),
        Command::Read(args) => cmd::read::run(args, cfg),
        Command::Wait(args) => cmd::wait::run(args, cfg),
        Command::Handoff(args) => cmd::handoff::run(args, cfg),
        Command::AgentGuide(args) => cmd::guide::run(args, cfg),
        Command::Policy(args) => cmd::policy::run(args, cfg),
        Command::Session => session::run(cfg),
        Command::Man => cmd::completions::man(cfg),
    }
}

/// Print an error and its hint, and turn its code into the process exit code.
fn report(err: &Error) -> ExitCode {
    eprintln!("error: {}", shown(&err.msg));
    if let Some(hint) = &err.hint {
        eprintln!("  hint: {}", shown(hint));
    }
    ExitCode::from(err.code as u8)
}
