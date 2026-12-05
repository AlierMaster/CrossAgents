//! The command lines of the two executables: `crossagents` for a person (and the desktop
//! shell), `crossagents-hub` for the Hub process and the commands it starts itself with.

use clap::{Parser, Subcommand};

use crate::cmd;

#[derive(Debug, Parser)]
#[command(
    name = "crossagents",
    version,
    about = "Orchestrate coding agents across vendors",
    after_help = "`crossagents hub …` runs the separate crossagents-hub binary beside this one."
)]
pub struct Cli {
    /// Print machine-readable JSON instead of human-readable text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Manage agents.
    #[command(subcommand)]
    Agent(cmd::agent::AgentCommand),
    /// Send a message to an agent (starts it if needed).
    Send(cmd::session::SendArgs),
    /// Watch an agent live and talk to it from the terminal.
    Attach(cmd::session::AttachArgs),
    /// Look into a session: what its turns changed.
    #[command(subcommand)]
    Session(cmd::session::SessionCommand),
    /// Print the event log.
    Events(cmd::events::EventsArgs),
    /// List available agent plugins.
    #[command(subcommand)]
    Plugin(cmd::plugin::PluginCommand),
    /// Plan, approve and follow orchestrated runs.
    Run(cmd::run::RunArgs),
    /// Work groups: the rounds (runs) each one has, one after another.
    #[command(subcommand)]
    Work(cmd::work::WorkCommand),
    /// Reported cost and context use, grouped by role, model, run or agent.
    Usage(cmd::usage::UsageArgs),
    /// Expertise profiles: what good work looks like for this person and this project.
    #[command(subcommand)]
    Expertise(cmd::expertise::ExpertiseCommand),
    /// Troubleshooting records: problems earlier agents hit in a project and what they did.
    #[command(subcommand)]
    Lessons(cmd::lesson::LessonsCommand),
    /// Vendor accounts: login, plan, quota, token use.
    #[command(subcommand)]
    Account(cmd::account::AccountCommand),
    /// Issue, list and revoke device credentials.
    #[command(subcommand)]
    Device(cmd::device::DeviceCommand),
    /// Run a remote execution node or control connected Windows/macOS/Linux nodes.
    #[command(subcommand)]
    Node(cmd::node::NodeCommand),
    /// The built-in hole-punching entrance: on, off, status and one-time pairing codes.
    #[command(subcommand)]
    Link(cmd::link::LinkCommand),
    /// Guided setup of a vendor: account, login, models and agents.
    Setup(cmd::setup::SetupArgs),
    /// Run a command under the local resource locks (docs/tasks/LOCKS.md §4).
    Exec(cmd::exec::ExecArgs),
    /// Serve the collaboration tools over MCP on stdio (started by the hub for agents).
    #[command(hide = true)]
    Mcp,
}

/// `crossagents-hub`: the Hub process, its own version line, and the hidden commands it starts
/// itself with (`mcp`, `runtime-host`, the vendor login helpers) or that a machine holding
/// only the hub needs (`device`).
#[derive(Debug, Parser)]
#[command(
    name = "crossagents-hub",
    version = crossagents_hub::VERSION,
    about = "The CrossAgents hub: agents, sessions and the local API"
)]
pub struct HubCli {
    /// Print machine-readable JSON instead of human-readable text.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: HubTop,
}

#[derive(Debug, Subcommand)]
pub enum HubTop {
    /// Manage the hub process.
    #[command(subcommand)]
    Hub(cmd::hub::HubCommand),
    /// Issue, list and revoke device credentials (pairing a desktop over SSH runs this).
    #[command(hide = true, subcommand)]
    Device(cmd::device::DeviceCommand),
    /// Serve the collaboration tools over MCP on stdio (started by the hub for agents).
    #[command(hide = true)]
    Mcp,
    /// Run one agent process so it outlives the hub (started by the hub).
    #[command(hide = true)]
    RuntimeHost(RuntimeHostArgs),
    /// Run a vendor's interactive login helper (started by the hub).
    #[command(hide = true)]
    VendorLogin(VendorLoginArgs),
    /// Compatibility alias for `vendor-login --vendor gemini` (older hubs).
    #[command(hide = true)]
    GeminiLogin(GeminiLoginArgs),
    /// Compatibility alias for `vendor-login --vendor antigravity` (older hubs).
    #[command(hide = true)]
    AgyLogin(AgyLoginArgs),
}

#[derive(Debug, clap::Args)]
pub struct VendorLoginArgs {
    /// Registered vendor id (e.g. `gemini`, `antigravity`).
    #[arg(long)]
    pub vendor: String,
    /// Vendor-specific helper arguments forwarded verbatim.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub struct AgyLoginArgs {
    /// The Antigravity command to run, program first.
    #[arg(long, num_args = 1.., allow_hyphen_values = true, required = true)]
    pub command: Vec<String>,
    /// The local port the login page is served on.
    #[arg(long)]
    pub port: u16,
}

#[derive(Debug, clap::Args)]
pub struct GeminiLoginArgs {
    /// The Gemini command to run, program first (`--command node /path/to/gemini.js`).
    #[arg(long, num_args = 1.., allow_hyphen_values = true, required = true)]
    pub command: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub struct RuntimeHostArgs {
    /// Where hosts keep their records; the spec is `<dir>/<id>.spec.json`.
    #[arg(long)]
    pub dir: std::path::PathBuf,
    #[arg(long)]
    pub id: String,
}

/// `hub run` notes its home in its own environment for every process it starts (runtime
/// hosts, agents, their shells), so they can tell which hub runs them (docs/tasks/DOGFOOD.md
/// §1). Done before any other thread exists.
#[allow(unsafe_code)]
pub fn mark_hub_home() {
    let Ok(paths) = crossagents_hub::Paths::from_env() else {
        return;
    };
    // SAFETY: called first thing in `main`, before the runtime or any thread starts.
    unsafe { std::env::set_var(crossagents_hub::HUB_HOME_ENV, &paths.home) };
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
        HubCli::command().debug_assert();
    }

    #[test]
    fn the_hub_reports_its_own_version() {
        let version = HubCli::command().get_version().unwrap().to_owned();
        assert_eq!(version, crossagents_hub::VERSION);
    }

    #[test]
    fn parses_agent_add() {
        let cli = Cli::try_parse_from([
            "crossagents",
            "agent",
            "add",
            "alice",
            "--plugin",
            "claude",
            "--model",
            "haiku",
            "--role",
            "worker",
            "--json",
        ])
        .unwrap();
        assert!(cli.json);
        let Command::Agent(cmd::agent::AgentCommand::Add(args)) = cli.command else {
            panic!("wrong command");
        };
        assert_eq!(args.name, "alice");
        assert_eq!(args.model.as_deref(), Some("haiku"));
    }

    #[test]
    fn parses_expertise_export() {
        let cli = Cli::try_parse_from([
            "crossagents",
            "expertise",
            "export",
            "--owner",
            "project:p1",
            "--domain",
            "rust",
        ])
        .unwrap();
        let Command::Expertise(cmd::expertise::ExpertiseCommand::Export(args)) = cli.command else {
            panic!("wrong command");
        };
        assert_eq!(args.owner, "project:p1");
        assert_eq!(args.domain.as_deref(), Some("rust"));

        // The person's profile by default.
        let cli = Cli::try_parse_from(["crossagents", "expertise", "export"]).unwrap();
        let Command::Expertise(cmd::expertise::ExpertiseCommand::Export(args)) = cli.command else {
            panic!("wrong command");
        };
        assert_eq!(args.owner, "person:me");
        assert_eq!(args.domain, None);
    }

    #[test]
    fn rejects_unknown_role() {
        assert!(
            Cli::try_parse_from([
                "crossagents",
                "agent",
                "add",
                "a",
                "--plugin",
                "p",
                "--role",
                "boss"
            ])
            .is_err()
        );
    }

    /// What the hub starts itself with, and what it upgrades into: the arguments an older hub
    /// hands the new binary have to keep parsing.
    #[test]
    fn the_hub_keeps_the_commands_it_is_started_with() {
        // `--version` prints and exits, which `try_parse_from` reports as an error of its own.
        assert_eq!(
            HubCli::try_parse_from(["crossagents-hub", "--version"])
                .unwrap_err()
                .kind(),
            clap::error::ErrorKind::DisplayVersion
        );
        for args in [
            vec!["crossagents-hub", "hub", "run"],
            vec!["crossagents-hub", "hub", "start"],
            vec!["crossagents-hub", "hub", "stop", "--agents"],
            vec!["crossagents-hub", "mcp"],
            vec![
                "crossagents-hub",
                "runtime-host",
                "--dir",
                "d",
                "--id",
                "i",
            ],
            vec![
                "crossagents-hub",
                "vendor-login",
                "--vendor",
                "gemini",
                "--",
                "--flag",
            ],
            vec![
                "crossagents-hub",
                "gemini-login",
                "--command",
                "node",
                "gemini.js",
            ],
            vec![
                "crossagents-hub",
                "agy-login",
                "--port",
                "1234",
                "--command",
                "agy",
            ],
            vec![
                "crossagents-hub",
                "hub",
                "handoff",
                "--wait-pid",
                "42",
                "--target-version",
                "0.4.0",
                "--fallback-exe",
                "old",
            ],
            vec!["crossagents-hub", "device", "add", "laptop", "--json"],
        ] {
            assert!(
                HubCli::try_parse_from(&args).is_ok(),
                "{args:?} no longer parses"
            );
        }
        // The command line has no `hub` of its own any more: it runs the hub binary's.
        assert!(Cli::try_parse_from(["crossagents", "hub", "status"]).is_err());
    }
}
