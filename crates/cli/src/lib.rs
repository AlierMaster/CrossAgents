//! The two executables of this package share these modules: `crossagents` (the command line a
//! person and the desktop shell run) and `crossagents-hub` (the Hub server, with the commands
//! the hub starts itself with).

pub mod cli;
pub mod client;
pub mod cmd;
pub mod output;

pub use cli::{Cli, Command, HubCli, HubTop, mark_hub_home};
