//! `crossagents-hub`: the Hub process. It is what a hub upgrades itself into, what the desktop
//! shell ships beside its CLI, and what a machine that only runs agents has.
//!
//! Besides `hub …` it serves the commands the hub starts itself with (`mcp`, `runtime-host`,
//! the vendor login helpers) and `device`, which pairing a desktop over SSH runs on a machine
//! that has no command line installed.

use std::process::ExitCode;

use clap::Parser;
use crossagents_cli::{HubCli, HubTop, cmd, mark_hub_home};

fn main() -> ExitCode {
    let argv0 = std::env::args_os().next().unwrap_or_default();
    if let Some(name) = crossagents_hub::shims::invoked_as(&argv0) {
        return cmd::shim::main(name);
    }
    let cli = HubCli::parse();
    if let HubTop::Hub(cmd::hub::HubCommand::Run) = &cli.command {
        mark_hub_home();
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: cannot start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(cmd::run_hub(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
