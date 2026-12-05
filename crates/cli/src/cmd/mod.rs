pub mod account;
pub mod agent;
pub mod device;
pub mod events;
pub mod exec;
pub mod expertise;
pub mod hub;
pub mod lesson;
pub mod link;
pub mod mcp;
pub mod node;
pub mod plugin;
pub mod retro;
pub mod run;
pub mod session;
pub mod setup;
pub mod shim;
pub mod smoke;
pub mod usage;
pub mod work;

use anyhow::Result;
use crossagents_hub::Paths;

use crate::client::Client;
use crate::{Cli, Command, HubCli, HubTop};

pub async fn run(cli: Cli) -> Result<()> {
    if let Command::Mcp = cli.command {
        return mcp::run().await;
    }
    let paths = Paths::from_env()?;
    let ctx = Context {
        paths,
        json: cli.json,
    };
    match cli.command {
        Command::Agent(cmd) => agent::run(&ctx, cmd).await,
        Command::Events(args) => events::run(&ctx, args).await,
        Command::Send(args) => session::send(&ctx, args).await,
        Command::Attach(args) => session::attach(&ctx, args).await,
        Command::Session(cmd) => session::run(&ctx, cmd).await,
        Command::Plugin(cmd) => plugin::run(&ctx, cmd).await,
        Command::Run(args) => run::run(&ctx, args).await,
        Command::Work(cmd) => work::run(&ctx, cmd).await,
        Command::Usage(args) => usage::run(&ctx, args).await,
        Command::Expertise(cmd) => expertise::run(&ctx, cmd).await,
        Command::Lessons(cmd) => lesson::run(&ctx, cmd).await,
        Command::Account(cmd) => account::run(&ctx, cmd).await,
        Command::Device(cmd) => device::run(&ctx, cmd).await,
        Command::Node(cmd) => node::run(&ctx, cmd).await,
        Command::Link(cmd) => link::run(&ctx, cmd).await,
        Command::Setup(args) => setup::run(&ctx, args).await,
        Command::Mcp | Command::Exec(_) => {
            unreachable!("handled in main")
        }
    }
}

/// What `crossagents-hub` runs: the hub itself, and the commands it starts itself with.
pub async fn run_hub(cli: HubCli) -> Result<()> {
    match cli.command {
        HubTop::Mcp => return mcp::run().await,
        HubTop::RuntimeHost(args) => {
            return crossagents_drivers::host::serve(args.dir, args.id)
                .await
                .map_err(anyhow::Error::msg);
        }
        HubTop::VendorLogin(args) => {
            return crossagents_plugins::VendorRegistry::builtin()
                .run_login_helper(&args.vendor, &args.args)
                .await
                .map_err(anyhow::Error::msg);
        }
        HubTop::GeminiLogin(args) => {
            let mut forwarded = Vec::with_capacity(args.command.len() + 1);
            forwarded.push("--command".to_owned());
            forwarded.extend(args.command);
            return crossagents_plugins::VendorRegistry::builtin()
                .run_login_helper("gemini", &forwarded)
                .await
                .map_err(anyhow::Error::msg);
        }
        HubTop::AgyLogin(args) => {
            let mut forwarded = Vec::with_capacity(args.command.len() + 3);
            forwarded.push("--port".to_owned());
            forwarded.push(args.port.to_string());
            forwarded.push("--command".to_owned());
            forwarded.extend(args.command);
            return crossagents_plugins::VendorRegistry::builtin()
                .run_login_helper("antigravity", &forwarded)
                .await
                .map_err(anyhow::Error::msg);
        }
        HubTop::Hub(_) | HubTop::Device(_) => {}
    }
    let paths = Paths::from_env()?;
    let ctx = Context {
        paths,
        json: cli.json,
    };
    match cli.command {
        HubTop::Hub(cmd) => hub::run(&ctx, cmd).await,
        HubTop::Device(cmd) => device::run(&ctx, cmd).await,
        HubTop::Mcp
        | HubTop::RuntimeHost(_)
        | HubTop::VendorLogin(_)
        | HubTop::GeminiLogin(_)
        | HubTop::AgyLogin(_) => {
            unreachable!("handled above")
        }
    }
}

pub struct Context {
    pub paths: Paths,
    pub json: bool,
}

impl Context {
    pub fn client(&self) -> Result<Client> {
        Client::connect(&self.paths)
    }
}
