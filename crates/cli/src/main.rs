//! `crossagents` command line. Every command except `hub …` talks to the hub's local API; `hub`
//! itself belongs to the `crossagents-hub` binary beside this one, which this runs.
//!
//! A program that was started under a shim's name (`cargo`, docs/tasks/LOCKS.md §4.6) is not
//! this command line at all: `main` hands it to `cmd::shim` before clap sees the arguments.

use std::process::ExitCode;

use clap::Parser;
use crossagents_cli::{Cli, Command, cmd};

fn main() -> ExitCode {
    // A program that was started as `cargo` (a shim, docs/tasks/LOCKS.md §4.6) has no
    // `crossagents` arguments to parse: everything after its name belongs to the real program.
    let argv0 = std::env::args_os().next().unwrap_or_default();
    if let Some(name) = crossagents_hub::shims::invoked_as(&argv0) {
        return cmd::shim::main(name);
    }
    // Before clap, so that every `hub` argument (the hidden `handoff` included) reaches the
    // hub binary as it was typed.
    if wants_the_hub() {
        return cmd::hub::delegate();
    }
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: cannot start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    // `exec` hands back the command's own exit code (and 75 for a lock timeout), so it cannot
    // go through `cmd::run`, which only knows success or failure.
    if let Command::Exec(args) = &cli.command {
        return match runtime.block_on(cmd::exec::run_cli(args.clone())) {
            Ok(code) => ExitCode::from(code.rem_euclid(256) as u8),
            Err(err) => {
                eprintln!("error: {err:#}");
                ExitCode::FAILURE
            }
        };
    }
    match runtime.block_on(cmd::run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// Whether this is `crossagents hub …`: the first argument that is not a flag says which
/// command it is, and `hub` is the hub binary's.
fn wants_the_hub() -> bool {
    std::env::args_os()
        .skip(1)
        .find(|arg| !arg.to_string_lossy().starts_with('-'))
        .is_some_and(|arg| arg == "hub")
}
