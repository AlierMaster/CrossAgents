//! Unified vendor descriptors, open driver factories, and single-point registration.
//!
//! Adding a new built-in vendor requires adding its `agents/<id>.toml`, implementing its
//! driver/account provider, and appending one [`VendorDescriptor`] to [`VendorRegistry::builtin`]:
//! `crossagents-core`, `crossagents-hub`, `crossagents-orchestrator`, `crossagents-cli`, and
//! the frontends need no vendor-specific branches.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use crossagents_core::{AccountProvider, CoreError, Driver, DriverKind};
use crossagents_drivers::acp::{AcpDriver, CommandValidator};
use crossagents_drivers::antigravity_native::AntigravityDriver;
use crossagents_drivers::claude_native::ClaudeNativeDriver;
use crossagents_drivers::codebuddy_native::CodebuddyNativeDriver;
use crossagents_drivers::codex_native::CodexNativeDriver;
use crossagents_drivers::cursor_native::CursorNativeDriver;
use crossagents_drivers::gemini_native::GeminiNativeDriver;
use crossagents_drivers::qoder_native::{self, QoderNativeDriver, QoderRegion};
use crossagents_drivers::with_native::WithNativeDriver;

use crate::antigravity_account::AntigravityAccounts;
use crate::claude_account::ClaudeAccounts;
use crate::codebuddy_account::CodebuddyAccounts;
use crate::codex_account::CodexAccounts;
use crate::cursor_account::CursorAccounts;
use crate::gemini_account::GeminiAccounts;
use crate::qoder_account::QoderAccounts;
use crate::{PluginConfig, PluginRegistry, manifest};

/// Everything a [`DriverFactory`] needs to instantiate a [`Driver`] for a profile.
pub struct DriverBuildContext<'a> {
    pub plugin_name: &'a str,
    pub config: &'a PluginConfig,
    pub pinned_models: bool,
}

/// Constructs one open [`DriverKind`] for any plugin profile that selects it.
pub trait DriverFactory: Send + Sync {
    fn kind(&self) -> DriverKind;
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError>;
}

/// Open registry mapping [`DriverKind`] identifiers to their [`DriverFactory`].
#[derive(Clone, Default)]
pub struct DriverFactoryRegistry {
    factories: BTreeMap<DriverKind, Arc<dyn DriverFactory>>,
}

impl DriverFactoryRegistry {
    /// Every built-in driver factory (`acp-generic` plus every built-in vendor's native driver).
    pub fn builtin() -> Self {
        VendorRegistry::builtin().driver_factories()
    }

    pub fn register(&mut self, factory: Arc<dyn DriverFactory>) {
        self.factories.insert(factory.kind(), factory);
    }

    pub fn with_factory(mut self, factory: Arc<dyn DriverFactory>) -> Self {
        self.register(factory);
        self
    }

    pub fn contains(&self, kind: &DriverKind) -> bool {
        self.factories.contains_key(kind)
    }

    pub fn get(&self, kind: &DriverKind) -> Option<&Arc<dyn DriverFactory>> {
        self.factories.get(kind)
    }

    pub fn kinds(&self) -> Vec<DriverKind> {
        self.factories.keys().cloned().collect()
    }
}

/// Optional interactive login helper executed via `crossagents vendor-login --vendor <id> ...`.
#[async_trait]
pub trait VendorLoginHelper: Send + Sync {
    async fn run(&self, args: &[String]) -> Result<(), String>;
}

/// Hub startup inputs passed to each vendor's account factory.
pub struct VendorContext<'a> {
    pub plugins: &'a PluginRegistry,
    /// Builds the argv prefix for invoking this executable's `vendor-login` subcommand
    /// for a given vendor id, e.g. `[exe, "vendor-login", "--vendor", id]`.
    pub login_helper: &'a (dyn Fn(&str) -> Option<Vec<String>> + Send + Sync),
    /// Optional per-vendor configuration overrides (e.g. `"codex.usage_url"`).
    pub overrides: BTreeMap<String, String>,
}

type AccountFactory = Box<dyn Fn(&VendorContext<'_>) -> Arc<dyn AccountProvider> + Send + Sync>;

/// Complete registration unit for one built-in vendor/profile.
pub struct VendorDescriptor {
    pub id: &'static str,
    pub manifest_toml: &'static str,
    pub driver_factory: Option<Arc<dyn DriverFactory>>,
    pub account_factory: Option<AccountFactory>,
    pub login_helper: Option<Arc<dyn VendorLoginHelper>>,
    /// Optional command validator attached when this vendor is launched via `acp-generic`.
    pub acp_command_validator: Option<CommandValidator>,
}

/// Single-point registry of all built-in vendors and shared driver factories.
pub struct VendorRegistry {
    shared_drivers: Vec<Arc<dyn DriverFactory>>,
    vendors: Vec<VendorDescriptor>,
}

static BUILTIN_VENDORS: LazyLock<VendorRegistry> = LazyLock::new(VendorRegistry::build_builtin);

impl VendorRegistry {
    /// The global built-in vendor registry, in the order `GET /v1/plugins` lists them.
    pub fn builtin() -> &'static Self {
        &BUILTIN_VENDORS
    }

    fn build_builtin() -> Self {
        Self {
            shared_drivers: vec![Arc::new(AcpDriverFactory), Arc::new(DriverRpcFactory)],
            vendors: vec![
                VendorDescriptor {
                    id: "claude",
                    manifest_toml: include_str!("../agents/claude.toml"),
                    driver_factory: Some(Arc::new(ClaudeDriverFactory)),
                    account_factory: Some(Box::new(|_| Arc::new(ClaudeAccounts::default()))),
                    login_helper: None,
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "codex",
                    manifest_toml: include_str!("../agents/codex.toml"),
                    driver_factory: Some(Arc::new(CodexDriverFactory)),
                    account_factory: Some(Box::new(|ctx| {
                        let accounts = match ctx.overrides.get("codex.usage_url") {
                            Some(url) => CodexAccounts::with_usage_url(url.clone()),
                            None => CodexAccounts::default(),
                        };
                        Arc::new(accounts)
                    })),
                    login_helper: None,
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "codebuddy",
                    manifest_toml: include_str!("../agents/codebuddy.toml"),
                    driver_factory: Some(Arc::new(CodebuddyDriverFactory)),
                    account_factory: Some(Box::new(|_| Arc::new(CodebuddyAccounts::default()))),
                    login_helper: None,
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "with",
                    manifest_toml: include_str!("../agents/with.toml"),
                    driver_factory: Some(Arc::new(WithDriverFactory)),
                    account_factory: None,
                    login_helper: None,
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "cursor",
                    manifest_toml: include_str!("../agents/cursor.toml"),
                    driver_factory: Some(Arc::new(CursorDriverFactory)),
                    account_factory: Some(Box::new(|_| Arc::new(CursorAccounts::default()))),
                    login_helper: None,
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "gemini",
                    manifest_toml: include_str!("../agents/gemini.toml"),
                    driver_factory: Some(Arc::new(GeminiDriverFactory)),
                    account_factory: Some(Box::new(|ctx| {
                        Arc::new(GeminiAccounts::with_login((ctx.login_helper)("gemini")))
                    })),
                    login_helper: Some(Arc::new(GeminiLoginHelper)),
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "antigravity",
                    manifest_toml: include_str!("../agents/antigravity.toml"),
                    driver_factory: Some(Arc::new(AntigravityDriverFactory)),
                    account_factory: Some(Box::new(|ctx| {
                        Arc::new(AntigravityAccounts::with_login((ctx.login_helper)(
                            "antigravity",
                        )))
                    })),
                    login_helper: Some(Arc::new(AntigravityLoginHelper)),
                    acp_command_validator: None,
                },
                VendorDescriptor {
                    id: "qoder",
                    manifest_toml: include_str!("../agents/qoder.toml"),
                    driver_factory: Some(Arc::new(QoderDriverFactory)),
                    account_factory: Some(Box::new(|_| Arc::new(QoderAccounts::default()))),
                    login_helper: None,
                    acp_command_validator: Some(Arc::new(|cmd| {
                        qoder_native::validate_command(QoderRegion::International, cmd)
                    })),
                },
                VendorDescriptor {
                    id: "qoder-cn",
                    manifest_toml: include_str!("../agents/qoder-cn.toml"),
                    driver_factory: None, // shares `qoder-native` registered by `qoder`
                    account_factory: Some(Box::new(|ctx| {
                        let cli = ctx.plugins.config("qoder-cn").map(|c| c.cli());
                        Arc::new(QoderAccounts::cn(cli))
                    })),
                    login_helper: None,
                    acp_command_validator: Some(Arc::new(|cmd| {
                        qoder_native::validate_command(QoderRegion::China, cmd)
                    })),
                },
            ],
        }
    }

    pub fn vendors(&self) -> &[VendorDescriptor] {
        &self.vendors
    }

    pub fn acp_command_validator(&self, vendor: &str) -> Option<CommandValidator> {
        self.vendors
            .iter()
            .find(|v| v.id == vendor)
            .and_then(|v| v.acp_command_validator.clone())
    }

    /// Parses every built-in vendor manifest in API display order.
    pub fn manifests(&self) -> Vec<(String, PluginConfig)> {
        self.vendors
            .iter()
            .map(|vendor| {
                manifest::parse(vendor.manifest_toml, vendor.id).unwrap_or_else(|err| {
                    panic!("built-in agent description {}.toml: {err}", vendor.id)
                })
            })
            .collect()
    }

    /// Builds a [`DriverFactoryRegistry`] containing all shared and built-in driver factories.
    pub fn driver_factories(&self) -> DriverFactoryRegistry {
        let mut registry = DriverFactoryRegistry::default();
        for factory in &self.shared_drivers {
            registry.register(factory.clone());
        }
        for vendor in &self.vendors {
            if let Some(factory) = &vendor.driver_factory {
                registry.register(factory.clone());
            }
        }
        registry
    }

    /// Builds every built-in [`AccountProvider`] in vendor order.
    pub fn account_providers(&self, ctx: &VendorContext<'_>) -> Vec<Arc<dyn AccountProvider>> {
        self.vendors
            .iter()
            .filter_map(|vendor| vendor.account_factory.as_ref().map(|make| make(ctx)))
            .collect()
    }

    /// Executes the registered interactive login helper for `vendor`.
    pub async fn run_login_helper(&self, vendor: &str, args: &[String]) -> Result<(), String> {
        let helper = self
            .vendors
            .iter()
            .find(|v| v.id == vendor)
            .and_then(|v| v.login_helper.as_ref())
            .ok_or_else(|| format!("no login helper registered for vendor {vendor:?}"))?;
        helper.run(args).await
    }
}

// ---- Built-in driver factories --------------------------------------------------------------

struct AcpDriverFactory;
impl DriverFactory for AcpDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::ACP_GENERIC
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        if ctx.config.command.is_empty() {
            return Err(CoreError::Unsupported(format!(
                "plugin {:?} has no ACP command for the acp-generic driver",
                ctx.plugin_name
            )));
        }
        let mut driver = AcpDriver::new(
            ctx.plugin_name,
            ctx.config.command.clone(),
            ctx.config.models.clone(),
            ctx.config.model_env.clone(),
        );
        if let Some(validator) = VendorRegistry::builtin().acp_command_validator(ctx.plugin_name) {
            driver = driver.with_command_validator(validator);
        }
        if !ctx.config.locate.is_empty()
            && ctx.config.command.first().is_some_and(|program| {
                ctx.config
                    .locate
                    .commands
                    .get()
                    .into_iter()
                    .flatten()
                    .any(|cmd| cmd.eq_ignore_ascii_case(program))
            })
        {
            driver = driver.with_cli(ctx.config.cli());
        }
        Ok(Arc::new(driver))
    }
}

struct DriverRpcFactory;
impl DriverFactory for DriverRpcFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::DRIVER_RPC
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        if ctx.config.command.is_empty() {
            return Err(CoreError::Unsupported(format!(
                "plugin {:?} has no command for the driver-rpc driver",
                ctx.plugin_name
            )));
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(CoreError::Agent(
                "driver-rpc requires an active tokio runtime".into(),
            ));
        }
        Ok(crossagents_node::stdio_driver(
            ctx.plugin_name,
            DriverKind::DRIVER_RPC,
            ctx.config.command.clone(),
            ctx.config.plugin_dir.clone(),
            Vec::new(),
            ctx.config.models.clone(),
            ctx.config.efforts.clone(),
            ctx.pinned_models,
            ctx.config.described_by.clone(),
        ))
    }
}

struct CodexDriverFactory;
impl DriverFactory for CodexDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::CODEX_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(CodexNativeDriver::new(
            ctx.plugin_name,
            ctx.config.cli(),
            ctx.config.models.clone(),
        )))
    }
}

struct ClaudeDriverFactory;
impl DriverFactory for ClaudeDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::CLAUDE_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(
            ClaudeNativeDriver::new(ctx.plugin_name, ctx.config.cli(), ctx.config.models.clone())
                .with_api_host(ctx.config.api_host.clone()),
        ))
    }
}

struct CodebuddyDriverFactory;
impl DriverFactory for CodebuddyDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::CODEBUDDY_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(
            CodebuddyNativeDriver::new(
                ctx.plugin_name,
                ctx.config.cli(),
                ctx.config.models.clone(),
            )
            .with_api_host(ctx.config.api_host.clone()),
        ))
    }
}

struct WithDriverFactory;
impl DriverFactory for WithDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::WITH_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(
            WithNativeDriver::new(
                ctx.plugin_name,
                ctx.config.cli(),
                ctx.config.models.clone(),
            )
            .pinned(ctx.pinned_models),
        ))
    }
}

struct CursorDriverFactory;
impl DriverFactory for CursorDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::CURSOR_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(CursorNativeDriver::new(
            ctx.plugin_name,
            ctx.config.cli(),
            ctx.config.models.clone(),
        )))
    }
}

struct GeminiDriverFactory;
impl DriverFactory for GeminiDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::GEMINI_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(GeminiNativeDriver::new(
            ctx.plugin_name,
            ctx.config.cli(),
            ctx.config.models.clone(),
        )))
    }
}

struct AntigravityDriverFactory;
impl DriverFactory for AntigravityDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::ANTIGRAVITY_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        Ok(Arc::new(AntigravityDriver::new(
            ctx.plugin_name,
            ctx.config.cli(),
            ctx.config.models.clone(),
        )))
    }
}

struct QoderDriverFactory;
impl DriverFactory for QoderDriverFactory {
    fn kind(&self) -> DriverKind {
        DriverKind::QODER_NATIVE
    }
    fn build(&self, ctx: &DriverBuildContext<'_>) -> Result<Arc<dyn Driver>, CoreError> {
        use crossagents_core::VendorRegion;
        let region = match ctx.config.region {
            Some(VendorRegion::China) => QoderRegion::China,
            _ => QoderRegion::International,
        };
        Ok(Arc::new(
            QoderNativeDriver::with_region(
                ctx.plugin_name,
                ctx.config.cli(),
                ctx.config.models.clone(),
                region,
            )
            .with_api_host(ctx.config.api_host.clone())
            .pinned(ctx.pinned_models),
        ))
    }
}

// ---- Built-in login helpers -----------------------------------------------------------------

struct GeminiLoginHelper;

#[async_trait]
impl VendorLoginHelper for GeminiLoginHelper {
    async fn run(&self, args: &[String]) -> Result<(), String> {
        let (_, command) = parse_login_args(args, false)?;
        crossagents_drivers::gemini_native::login::login(&command)
            .await
            .map_err(|err| err.to_string())
    }
}

struct AntigravityLoginHelper;

#[async_trait]
impl VendorLoginHelper for AntigravityLoginHelper {
    async fn run(&self, args: &[String]) -> Result<(), String> {
        let (port, command) = parse_login_args(args, true)?;
        let port = port.ok_or_else(|| "missing required --port argument".to_owned())?;
        crossagents_drivers::antigravity_native::login::login(&command, port)
            .await
            .map_err(|err| err.to_string())
    }
}

/// Parses `--port <u16>` (optional) and `--command <argv...>` (consumes trailing args).
fn parse_login_args(
    args: &[String],
    allow_port: bool,
) -> Result<(Option<u16>, Vec<String>), String> {
    let mut port = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if allow_port => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--port requires a value".to_owned())?;
                port = Some(
                    raw.parse::<u16>()
                        .map_err(|err| format!("invalid --port {raw:?}: {err}"))?,
                );
                i += 2;
            }
            "--command" => {
                let command = args[i + 1..].to_vec();
                if command.is_empty() {
                    return Err("--command requires at least one argument".to_owned());
                }
                return Ok((port, command));
            }
            other => return Err(format!("unexpected login helper argument {other:?}")),
        }
    }
    Err("missing required --command argument".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_login_args_handles_gemini_and_antigravity_shapes() {
        let (port, cmd) = parse_login_args(
            &[
                "--command".into(),
                "node".into(),
                "gemini.js".into(),
                "--flag".into(),
            ],
            false,
        )
        .unwrap();
        assert_eq!(port, None);
        assert_eq!(cmd, ["node", "gemini.js", "--flag"]);

        let (port, cmd) = parse_login_args(
            &[
                "--port".into(),
                "8323".into(),
                "--command".into(),
                "agy".into(),
            ],
            true,
        )
        .unwrap();
        assert_eq!(port, Some(8323));
        assert_eq!(cmd, ["agy"]);

        assert!(parse_login_args(&["--port".into(), "8323".into()], true).is_err());
        assert!(parse_login_args(&["--command".into()], false).is_err());
    }

    #[test]
    fn builtin_registry_exposes_all_manifests_drivers_and_accounts() {
        let vendors = VendorRegistry::builtin();
        let factories = vendors.driver_factories();
        for kind in DriverKind::BUILTIN {
            assert!(factories.contains(&kind), "missing factory for {kind}");
        }
        assert!(
            factories.contains(&DriverKind::DRIVER_RPC),
            "missing driver-rpc factory"
        );
        let plugins = PluginRegistry::with_config(&BTreeMap::new());
        let helper = |id: &str| Some(vec!["crossagents".into(), "vendor-login".into(), "--vendor".into(), id.into()]);
        let ctx = VendorContext {
            plugins: &plugins,
            login_helper: &helper,
            overrides: BTreeMap::new(),
        };
        let providers = vendors.account_providers(&ctx);
        let names: Vec<&str> = providers.iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            [
                "claude",
                "codex",
                "codebuddy",
                "cursor",
                "gemini",
                "antigravity",
                "qoder",
                "qoder-cn",
            ]
        );
    }
}
