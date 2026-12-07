//! Profiles (still called plugins in the API and config) and the drivers that run them
//! (docs/DESIGN.md §9).
//!
//! A plugin entry names an agent and how to reach it. The built-in agents are description
//! files under `agents/`, compiled in ([`builtin`]): where their CLI is, how it is installed,
//! its models. An agent of your own uses the same format, dropped in as a directory with a
//! manifest ([`manifest`]) or added in `config.toml`; no code changes.
//!
//! Without a `driver` a plugin is an ACP agent (`acp-generic`), which is what every
//! configuration written before drivers existed means. Any ACP agent can be registered from
//! `config.toml` without code:
//!
//! ```toml
//! [plugins.gemini]
//! command = ["gemini", "--experimental-acp"]
//!
//! [plugins.codex]
//! driver = "acp-generic"    # use the codex-acp adapter instead of `codex app-server`
//! ```
//!
//! An agent can pick another driver than its plugin's default through its own `driver` field.

pub mod antigravity_account;
pub mod builtin;
pub mod claude_account;
pub mod codebuddy_account;
pub mod codex_account;
pub mod commands;
pub mod cursor_account;
pub mod external_account;
pub mod gemini_account;
pub mod manifest;
pub mod qoder_account;
pub mod vendor;
pub mod version;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crossagents_core::{
    CoreError, DeviceOs, Driver, DriverKind, EgressPolicy, NativeRulesConfig, ReasoningMode,
    SettingsControlMeta, VendorRegion,
};
use crossagents_drivers::locate::{Cli, Install, Locator};
use serde::{Deserialize, Deserializer};

pub use commands::{PluginCommandsConfig, merge_command_lists, resolve_commands};
pub use external_account::ExternalAccountProvider;
pub use vendor::{
    DriverBuildContext, DriverFactory, DriverFactoryRegistry, VendorContext, VendorDescriptor,
    VendorLoginHelper, VendorRegistry,
};

/// Configuration for an out-of-process account adapter (`account_adapter = [...]` or
/// `[account]` in `plugin.toml` / `config.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct AccountAdapterConfig {
    /// Executable and arguments (run directly without a shell).
    pub command: Vec<String>,
    /// Default account home directory for local login discovery (`~` and `%USERPROFILE%` expanded).
    pub default_home: Option<String>,
    /// Fast-path environment variable pointing isolated accounts at `account.home` without
    /// spawning the adapter on every session start.
    pub home_env: Option<String>,
    /// Hostname for local-browser login flows (e.g. `"qoder.cn"`).
    pub local_login_host: Option<String>,
    /// Per-call timeout in seconds (clamped to `1..=120`, default `30`).
    pub timeout_secs: Option<u32>,
    /// Static manual login instructions when interactive login is not automated.
    pub manual_login: Option<Vec<String>>,
    /// Supported operations (`status`, `models`, `sessions`, `usage_sessions`, `login_command`,
    /// `manual_login`, `agent_env`). Empty means all standard ops are supported.
    pub ops: Vec<String>,
    /// Default egress policy for accounts of this provider.
    pub default_egress: Option<EgressPolicy>,
}

impl AccountAdapterConfig {
    pub fn timeout(&self) -> Duration {
        external_account::clamp_timeout(self.timeout_secs)
    }

    pub fn supports_op(&self, op: &str) -> bool {
        self.ops.is_empty() || self.ops.iter().any(|candidate| candidate == op)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AccountAdapterField {
    Command(Vec<String>),
    Table(AccountAdapterConfig),
}

pub(crate) fn deserialize_account_adapter<'de, D>(
    deserializer: D,
) -> Result<Option<AccountAdapterConfig>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<AccountAdapterField>::deserialize(deserializer)?;
    Ok(raw.map(|field| match field {
        AccountAdapterField::Command(command) => AccountAdapterConfig {
            command,
            ..Default::default()
        },
        AccountAdapterField::Table(config) => config,
    }))
}

/// What `CliInfo.described_by` says for one of the built-in descriptions, and for an entry
/// in `config.toml` (a plugin directory's manifest reports its own path).
pub const BUILT_IN_ORIGIN: &str = "built-in";
pub const CONFIG_ORIGIN: &str = "config.toml";

/// A plugin entry in `config.toml`. For a built-in plugin it overrides the launch commands
/// and the default driver; otherwise it defines a new plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PluginConfig {
    /// ACP launch command (`acp-generic`).
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
    /// Environment variable that receives the agent's model, e.g. `ANTHROPIC_MODEL`.
    #[serde(default)]
    pub model_env: Option<String>,
    /// Default driver for this plugin's agents; `acp-generic` when absent.
    #[serde(default)]
    pub driver: Option<DriverKind>,
    /// Launch command for the native driver: `codex app-server` for `codex-native`,
    /// `claude` for `claude-native`, `codebuddy` (or `node <script>`) for
    /// `codebuddy-native`.
    #[serde(default)]
    pub native_command: Vec<String>,
    /// Reasoning effort levels the CLI accepts (`effort` in an agent's config), lowest
    /// first; empty when it has none. Composers offer exactly these.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// Where the CLI is, for the native drivers (docs/DESIGN.md §9.3).
    #[serde(default)]
    pub locate: Locator,
    /// What installing it takes; shown, never run.
    #[serde(default)]
    pub install: Install,
    /// The oldest CLI this description accepts (docs/research/multica.md §2.9). A machine
    /// whose CLI is older does not register the agent: no models, and the GUI says the
    /// version is too low.
    #[serde(default)]
    pub min_version: Option<String>,
    /// The upstream version series the driver was checked against (`"2.1"`), lowest first
    /// (docs/DESIGN.md §9.4). A CLI outside them still runs, and is marked unverified.
    #[serde(default)]
    pub verified: Vec<String>,
    /// Overrides the driver's `move_cwd`: `false` for a CLI that resumes a session only in
    /// the directory it ran in (docs/tasks/S1.md §3.1).
    #[serde(default)]
    pub move_cwd: Option<bool>,
    /// Human-readable display name shown in UIs (defaults to the plugin slug when absent).
    #[serde(default)]
    pub display_name: Option<String>,
    /// Icon identifier (defaults to the plugin slug when absent, e.g. `"qoder"` for `"qoder-cn"`).
    #[serde(default)]
    pub icon: Option<String>,
    /// Geographic service region (`china` / `international`), when a vendor separates them.
    #[serde(default)]
    pub region: Option<VendorRegion>,
    /// Default model family used when choosing a fallback model for this plugin.
    #[serde(default)]
    pub default_model_family: Option<String>,
    /// How this CLI expresses reasoning / thinking levels (`effort_flag`, `model_variants`, `hybrid`).
    #[serde(default)]
    pub reasoning_mode: ReasoningMode,
    /// Default egress policy for accounts/sessions of this plugin when not explicitly set.
    #[serde(default)]
    pub default_egress: Option<EgressPolicy>,
    /// Treat any reported version as unverified while `verified` is empty.
    #[serde(default)]
    pub unverified_when_empty: bool,
    /// Drivers permitted for this plugin; empty allows any driver supported by its config.
    #[serde(default)]
    pub allowed_drivers: Vec<DriverKind>,
    /// Which project rules files the CLI loads natively so the hub avoids duplicating them.
    #[serde(default)]
    pub rules: NativeRulesConfig,
    /// Declarative slash command catalog and skill/command directories (vendor-source updatable).
    #[serde(default, deserialize_with = "manifest::deserialize_commands")]
    pub commands: PluginCommandsConfig,
    /// Extra vendor-specific instructions explaining how to invoke mounted MCP tools.
    #[serde(default)]
    pub mcp_tool_instructions: Option<String>,
    /// Operating systems where interactive permission prompts cannot run and bypass is required.
    #[serde(default)]
    pub bypass_only_os: Vec<DeviceOs>,
    /// Explanation shown when interactive permissions are refused on one of `bypass_only_os`.
    #[serde(default)]
    pub bypass_only_reason: Option<String>,
    /// Declarative UI controls for CLIs supporting configurable setting sources and hooks.
    #[serde(default)]
    pub settings_control: Option<SettingsControlMeta>,
    /// Optional override for the vendor API hostname checked against proxies.
    #[serde(default)]
    pub api_host: Option<String>,
    /// Out-of-process account adapter (`account_adapter = [...]` or `[account]` table).
    #[serde(
        default,
        alias = "account",
        deserialize_with = "deserialize_account_adapter"
    )]
    pub account_adapter: Option<AccountAdapterConfig>,
    /// Directory owning this plugin's manifest (or its sealed approved snapshot), used as
    /// working directory for relative script paths in `account_adapter` and `driver-rpc`.
    #[serde(skip)]
    pub plugin_dir: Option<PathBuf>,
    /// Where this description came from (`built-in`, a manifest's path, `config.toml`),
    /// filled by [`PluginRegistry`]: what the install confirmation shows.
    #[serde(skip)]
    pub described_by: Option<String>,
}

impl PluginConfig {
    pub fn default_driver(&self) -> DriverKind {
        self.driver.clone().unwrap_or_default()
    }

    /// Whether the CLI that reported `version` is older than `min_version`. `false` when
    /// either is missing: a CLI that has not answered its version is not called too old.
    pub fn too_old(&self, version: Option<&str>) -> bool {
        let (Some(minimum), Some(version)) = (self.min_version.as_deref(), version) else {
            return false;
        };
        version::is_at_least(version, minimum) == Some(false)
    }

    /// Whether the CLI that reported `version` is outside every `verified` series: it still
    /// runs, the GUI just says the driver has not been checked against it. `false` when the
    /// description names no series, or the version is unknown.
    pub fn unverified(&self, version: Option<&str>) -> bool {
        if self.verified.is_empty() {
            return false;
        }
        let Some(version) = version.and_then(version::Version::parse) else {
            return false;
        };
        !self.verified.iter().any(|series| {
            version::Version::parse(series).is_some_and(|series| version.in_series(&series))
        })
    }

    /// Whether the CLI reporting `version` should be treated as unverified, including plugins
    /// marked `unverified_when_empty` while `verified` has no series yet.
    pub fn is_unverified(&self, version: Option<&str>) -> bool {
        (self.unverified_when_empty && self.verified.is_empty() && version.is_some())
            || self.unverified(version)
    }

    /// Reason this plugin cannot ask before each action on `os`, if it requires bypass there.
    pub fn bypass_only_reason_for(&self, os: DeviceOs) -> Option<&str> {
        if self.bypass_only_os.contains(&os) {
            Some(self.bypass_only_reason.as_deref().unwrap_or(
                "This agent cannot ask before each action on this OS; set permission to 自动执行 (bypass)",
            ))
        } else {
            None
        }
    }

    /// The CLI this entry launches, found once it is first asked for.
    pub fn cli(&self) -> Cli {
        Cli::new(
            self.native_command.clone(),
            self.locate.clone(),
            self.install.clone(),
        )
        .with_description(self.described_by.clone())
    }

    /// Whether an external directory plugin defines executable adapters or overrides a built-in
    /// command and therefore must pass the hub's snapshot approval gate before loading.
    pub fn requires_trust(&self, overrides_builtin: bool) -> bool {
        let has_account_adapter = self
            .account_adapter
            .as_ref()
            .is_some_and(|adapter| !adapter.command.is_empty());
        let is_driver_rpc = self.driver.as_ref().is_some_and(DriverKind::is_driver_rpc);
        let overrides_exec = overrides_builtin
            && (!self.command.is_empty() || !self.native_command.is_empty());
        has_account_adapter || is_driver_rpc || overrides_exec
    }

    /// A built-in (or plugin directory manifest) adjusted by a higher-precedence entry:
    /// launch commands, driver, models, effort levels, metadata and external adapters.
    pub fn overlay(mut self, over: &PluginConfig) -> Self {
        if !over.command.is_empty() {
            self.command = over.command.clone();
            // An ACP command alone means the entry is about ACP, as before drivers existed.
            if over.native_command.is_empty() && over.driver.is_none() {
                self.driver = None;
            }
        }
        if over.driver.is_some() {
            self.driver = over.driver.clone();
        }
        if !over.native_command.is_empty() {
            self.native_command = over.native_command.clone();
        }
        if over.model_env.is_some() {
            self.model_env = over.model_env.clone();
        }
        if !over.efforts.is_empty() {
            self.efforts = over.efforts.clone();
        }
        if !over.models.is_empty() {
            self.models = over.models.clone();
        }
        if !over.locate.is_empty() {
            self.locate.merge(&over.locate);
        }
        if !over.install.is_empty() {
            self.install.merge(&over.install);
        }
        if over.move_cwd.is_some() {
            self.move_cwd = over.move_cwd;
        }
        if over.min_version.is_some() {
            self.min_version = over.min_version.clone();
        }
        if !over.verified.is_empty() {
            self.verified = over.verified.clone();
        }
        if over.display_name.is_some() {
            self.display_name = over.display_name.clone();
        }
        if over.icon.is_some() {
            self.icon = over.icon.clone();
        }
        if over.region.is_some() {
            self.region = over.region;
        }
        if over.default_model_family.is_some() {
            self.default_model_family = over.default_model_family.clone();
        }
        if over.reasoning_mode != ReasoningMode::default() {
            self.reasoning_mode = over.reasoning_mode;
        }
        if over.default_egress.is_some() {
            self.default_egress = over.default_egress;
        }
        if over.unverified_when_empty {
            self.unverified_when_empty = true;
        }
        if !over.allowed_drivers.is_empty() {
            self.allowed_drivers = over.allowed_drivers.clone();
        }
        if over.rules != NativeRulesConfig::default() {
            self.rules = over.rules.clone();
        }
        self.commands.merge(&over.commands);
        if over.mcp_tool_instructions.is_some() {
            self.mcp_tool_instructions = over.mcp_tool_instructions.clone();
        }
        if !over.bypass_only_os.is_empty() {
            self.bypass_only_os = over.bypass_only_os.clone();
        }
        if over.bypass_only_reason.is_some() {
            self.bypass_only_reason = over.bypass_only_reason.clone();
        }
        if over.settings_control.is_some() {
            self.settings_control = over.settings_control.clone();
        }
        if over.api_host.is_some() {
            self.api_host = over.api_host.clone();
        }
        if over.account_adapter.is_some() {
            self.account_adapter = over.account_adapter.clone();
        }
        if over.plugin_dir.is_some() {
            self.plugin_dir = over.plugin_dir.clone();
        }
        self
    }
}

/// A driver for an agent, with a note when it is not the one asked for.
pub struct Resolved {
    pub driver: Arc<dyn Driver>,
    pub warning: Option<String>,
}

/// One plugin and the drivers built for it so far. Drivers are kept: `codex-native`
/// shares one app-server process between the plugin's sessions.
struct Profile {
    name: String,
    config: PluginConfig,
    /// The model list was written by hand (`models` in `config.toml` or a manifest), so it
    /// is offered as it is rather than replaced by what the accounts report.
    pinned_models: bool,
    drivers: Mutex<HashMap<DriverKind, Arc<dyn Driver>>>,
    /// What a registry with a [`DriverWrap`] hands out for each kind: built once, then the
    /// same every time (a `RemoteDriver` per `(plugin, kind)`).
    served: Mutex<HashMap<DriverKind, Arc<dyn Driver>>>,
}

impl Profile {
    fn new(name: &str, config: PluginConfig, pinned_models: bool) -> Self {
        Self {
            name: name.to_owned(),
            config,
            pinned_models,
            drivers: Mutex::default(),
            served: Mutex::default(),
        }
    }

    fn resolve(
        &self,
        kind: &DriverKind,
        factories: &DriverFactoryRegistry,
    ) -> Result<Resolved, CoreError> {
        if !self.config.allowed_drivers.is_empty() && !self.config.allowed_drivers.contains(kind) {
            return Err(CoreError::Conflict(format!(
                "driver {kind} is not allowed for plugin {:?}",
                self.name
            )));
        }
        let warning = None;
        let mut drivers = self.drivers.lock().expect("driver cache poisoned");
        if let Some(driver) = drivers.get(kind) {
            return Ok(Resolved {
                driver: driver.clone(),
                warning,
            });
        }
        let Some(factory) = factories.get(kind) else {
            let names: Vec<String> = factories
                .kinds()
                .into_iter()
                .map(|k| k.as_str().to_owned())
                .collect();
            return Err(CoreError::Unsupported(format!(
                "driver {:?} (registered: {})",
                kind.as_str(),
                names.join(", ")
            )));
        };
        let ctx = DriverBuildContext {
            plugin_name: &self.name,
            config: &self.config,
            pinned_models: self.pinned_models,
        };
        let driver = factory.build(&ctx)?;
        drivers.insert(kind.clone(), driver.clone());
        Ok(Resolved { driver, warning })
    }
}

/// Wraps the drivers a registry hands out, so the hub's built-in node can serve them
/// (docs/tasks/B1-NODE.md §8 B1.2). This crate does not depend on the node crate: the hub
/// supplies the wrapper.
pub trait DriverWrap: Send + Sync {
    /// `local` is the plugin's own driver for `kind`; the result is what callers get.
    fn wrap(&self, plugin: &str, kind: DriverKind, local: Arc<dyn Driver>) -> Arc<dyn Driver>;
}

/// Plugins by name. Cheap to clone; clones share drivers and observe [`PluginRegistry::reload`].
#[derive(Clone)]
pub struct PluginRegistry {
    profiles: Arc<RwLock<BTreeMap<String, Arc<Profile>>>>,
    factories: Arc<DriverFactoryRegistry>,
    /// When set, `driver`, `get` and `defaults` return what it wraps; `local_driver` never does.
    wrap: Option<Arc<dyn DriverWrap>>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self {
            profiles: Arc::new(RwLock::new(BTreeMap::new())),
            factories: Arc::new(DriverFactoryRegistry::builtin()),
            wrap: None,
        }
    }
}

fn build_entries(
    configs: &BTreeMap<String, PluginConfig>,
    dir_plugins: &[(String, PluginConfig, PathBuf)],
) -> BTreeMap<String, (PluginConfig, bool)> {
    let mut entries: BTreeMap<String, (PluginConfig, bool)> = BTreeMap::new();
    // Layer 1: built-ins.
    for (name, built_in) in builtin::all() {
        let mut config = built_in.clone();
        config.described_by = Some(BUILT_IN_ORIGIN.to_owned());
        entries.insert((*name).to_owned(), (config, false));
    }
    // Layer 2: external plugin directories (`plugins/<name>/plugin.toml`), overlaying built-ins
    // field by field rather than wiping metadata.
    for (name, dir_cfg, path) in dir_plugins {
        let origin = path.display().to_string();
        let (mut config, pinned) = match entries.remove(name) {
            Some((base, base_pinned)) => {
                let pinned = base_pinned || !dir_cfg.models.is_empty();
                (base.overlay(dir_cfg), pinned)
            }
            None => (dir_cfg.clone(), !dir_cfg.models.is_empty()),
        };
        config.described_by = Some(origin);
        entries.insert(name.clone(), (config, pinned));
    }
    // Layer 3: `config.toml` entries win field by field over both built-ins and plugin dirs.
    for (name, over) in configs {
        let (mut config, pinned) = match entries.remove(name) {
            Some((base, base_pinned)) => {
                let pinned = base_pinned || !over.models.is_empty();
                (base.overlay(over), pinned)
            }
            None => (over.clone(), !over.models.is_empty()),
        };
        config.described_by = Some(CONFIG_ORIGIN.to_owned());
        entries.insert(name.clone(), (config, pinned));
    }
    entries
}

impl PluginRegistry {
    /// Hands out wrapped drivers from now on (see [`DriverWrap`]). Clones taken before this
    /// call keep handing out the plain drivers.
    pub fn with_wrap(mut self, wrap: Arc<dyn DriverWrap>) -> Self {
        self.wrap = Some(wrap);
        self
    }

    /// Registers an additional [`DriverFactory`] (e.g. an out-of-process `driver-rpc` or test
    /// driver) without modifying `crossagents-core`.
    pub fn with_driver_factory(mut self, factory: Arc<dyn DriverFactory>) -> Self {
        let mut factories = (*self.factories).clone();
        factories.register(factory);
        self.factories = Arc::new(factories);
        self
    }

    /// Whether `driver` is a valid slug with a registered factory in this registry.
    pub fn has_driver(&self, driver: &str) -> bool {
        driver
            .parse::<DriverKind>()
            .ok()
            .is_some_and(|kind| self.factories.contains(&kind))
    }

    /// Every driver id registered in this registry, sorted.
    pub fn driver_kinds(&self) -> Vec<DriverKind> {
        self.factories.kinds()
    }

    /// The built-in plugins, adjusted and extended by `config.toml` entries.
    pub fn with_config(configs: &BTreeMap<String, PluginConfig>) -> Self {
        Self::from_sources(configs, &[])
    }

    /// Built-ins, overlaid by pre-validated plugin directory entries, overlaid by `config.toml`.
    pub fn from_sources(
        configs: &BTreeMap<String, PluginConfig>,
        dir_plugins: &[(String, PluginConfig, PathBuf)],
    ) -> Self {
        let entries = build_entries(configs, dir_plugins);
        let profiles = entries
            .into_iter()
            .map(|(name, (config, pinned))| (name.clone(), Arc::new(Profile::new(&name, config, pinned))))
            .collect();
        Self {
            profiles: Arc::new(RwLock::new(profiles)),
            ..Self::default()
        }
    }

    /// Built-ins, then plugin directories under `plugins_dir`, then `config.toml` entries;
    /// later sources overlay earlier ones field by field. Returns warnings for plugin
    /// manifests that were skipped.
    pub fn load(
        configs: &BTreeMap<String, PluginConfig>,
        plugins_dir: &Path,
    ) -> (Self, Vec<String>) {
        let (found, warnings) = manifest::load_dir(plugins_dir);
        (Self::from_sources(configs, &found), warnings)
    }

    /// Hot-reloads the registry from updated `config.toml` and approved plugin directory entries.
    /// Unchanged profiles keep their existing [`Profile`] (and live driver instances); only
    /// added, removed, or modified plugins are swapped. Returns the sorted list of changed
    /// plugin names.
    pub fn reload(
        &self,
        configs: &BTreeMap<String, PluginConfig>,
        dir_plugins: &[(String, PluginConfig, PathBuf)],
    ) -> Vec<String> {
        let next = build_entries(configs, dir_plugins);
        let mut profiles = self
            .profiles
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut changed = Vec::new();
        for existing_name in profiles.keys() {
            if !next.contains_key(existing_name) {
                changed.push(existing_name.clone());
            }
        }
        let mut updated = BTreeMap::new();
        for (name, (config, pinned)) in next {
            if let Some(existing) = profiles.get(&name)
                && existing.config == config
                && existing.pinned_models == pinned
            {
                updated.insert(name, existing.clone());
            } else {
                changed.push(name.clone());
                updated.insert(name.clone(), Arc::new(Profile::new(&name, config, pinned)));
            }
        }
        *profiles = updated;
        changed.sort();
        changed.dedup();
        changed
    }

    fn profile(&self, name: &str) -> Option<Arc<Profile>> {
        self.profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(name)
    }

    pub fn config(&self, name: &str) -> Option<PluginConfig> {
        self.profile(name).map(|p| p.config.clone())
    }

    /// Snapshot of every active plugin's resolved [`PluginConfig`], sorted by name.
    pub fn configs(&self) -> BTreeMap<String, PluginConfig> {
        self.profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(name, profile)| (name.clone(), profile.config.clone()))
            .collect()
    }

    /// Whether the plugin's models were listed by hand (`models` in its `config.toml` entry
    /// or its manifest): then they are what is offered, not what its accounts report.
    pub fn models_pinned(&self, name: &str) -> bool {
        self.profile(name).is_some_and(|p| p.pinned_models)
    }

    /// The driver for an agent of plugin `name`: `driver` if the agent names one, else the
    /// plugin's default.
    pub fn driver(&self, name: &str, driver: Option<&str>) -> Result<Resolved, CoreError> {
        let profile = self.profile(name).ok_or_else(|| CoreError::NotFound {
            kind: "plugin",
            id: name.to_owned(),
        })?;
        let kind = match driver {
            Some(driver) => driver.parse()?,
            None => profile.config.default_driver(),
        };
        self.serve(&profile, kind)
    }

    /// The plugin's own driver for an agent of plugin `name` (as [`Self::driver`] picks it),
    /// never wrapped: what the node that serves the wrapped ones runs.
    pub fn local_driver(
        &self,
        name: &str,
        driver: Option<&str>,
    ) -> Result<Arc<dyn Driver>, CoreError> {
        let profile = self.profile(name).ok_or_else(|| CoreError::NotFound {
            kind: "plugin",
            id: name.to_owned(),
        })?;
        let kind = match driver {
            Some(driver) => driver.parse()?,
            None => profile.config.default_driver(),
        };
        Ok(profile.resolve(&kind, &self.factories)?.driver)
    }

    /// The driver `kind` of `profile` as this registry hands it out.
    fn serve(&self, profile: &Profile, kind: DriverKind) -> Result<Resolved, CoreError> {
        let local = profile.resolve(&kind, &self.factories)?;
        let Some(wrap) = &self.wrap else {
            return Ok(local);
        };
        let mut served = profile.served.lock().expect("served driver cache poisoned");
        let driver = served
            .entry(kind.clone())
            .or_insert_with(|| wrap.wrap(&profile.name, kind, local.driver))
            .clone();
        Ok(Resolved {
            driver,
            warning: local.warning,
        })
    }

    /// The plugin's default driver.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Driver>> {
        self.driver(name, None).ok().map(|r| r.driver)
    }

    pub fn names(&self) -> Vec<String> {
        self.profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Every plugin's default driver, in name order (plugins whose driver cannot be built
    /// are skipped).
    pub fn defaults(&self) -> Vec<Arc<dyn Driver>> {
        let snapshot: Vec<Arc<Profile>> = self
            .profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        snapshot
            .into_iter()
            .filter_map(|p| self.serve(&p, p.config.default_driver()).ok())
            .map(|r| r.driver)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixed point of the migration (2026-10-26): field by field, what
    /// `PluginConfig::claude()/codex()/codebuddy()` returned before they went away. A change
    /// here changes behaviour, not formatting.
    #[test]
    fn the_built_in_descriptions_say_what_the_functions_said() {
        assert_eq!(builtin::all().len(), 9);

        let claude = builtin::config("claude").unwrap();
        assert_eq!(
            claude.command,
            ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
        );
        assert_eq!(claude.models, ["opus", "sonnet", "haiku"]);
        assert_eq!(claude.efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(claude.model_env.as_deref(), Some("ANTHROPIC_MODEL"));
        assert_eq!(claude.driver, Some(DriverKind::CLAUDE_NATIVE));
        assert!(claude.native_command.is_empty());

        let codex = builtin::config("codex").unwrap();
        assert_eq!(
            codex.command,
            ["npx", "-y", "@agentclientprotocol/codex-acp"]
        );
        assert!(codex.models.is_empty());
        assert_eq!(codex.efforts, ["low", "medium", "high"]);
        assert_eq!(codex.model_env, None);
        assert_eq!(codex.driver, Some(DriverKind::CODEX_NATIVE));
        assert!(codex.native_command.is_empty());

        let codebuddy = builtin::config("codebuddy").unwrap();
        assert!(codebuddy.command.is_empty());
        assert_eq!(
            codebuddy.models,
            [
                "default-model",
                "hy4-preview",
                "hy3",
                "deepseek-v4.1-flash",
                "glm-5.3",
                "kimi-k3-1"
            ]
        );
        assert_eq!(
            codebuddy.efforts,
            ["minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(codebuddy.driver, Some(DriverKind::CODEBUDDY_NATIVE));
        assert!(codebuddy.native_command.is_empty());
        // The copy inside WorkBuddy is never looked for.
        assert!(codebuddy.locate.bundled.is_empty());
    }

    #[test]
    fn builtin_macos_paths_are_platform_specific() {
        for (name, commands) in [
            ("codex", &["codex"][..]),
            ("claude", &["claude"][..]),
            ("codebuddy", &["codebuddy"][..]),
            ("cursor", &["agent", "cursor-agent"][..]),
            ("gemini", &["gemini"][..]),
            ("qoder", &["qodercli"][..]),
            ("with", &["with-cli"][..]),
        ] {
            let locator = builtin::locator(name).unwrap();
            let macos = locator.paths.get_for("macos").unwrap();
            for command in commands {
                for prefix in ["/opt/homebrew/bin", "/usr/local/bin"] {
                    assert!(macos.contains(&format!("{prefix}/{command}")), "{name}");
                }
            }
            for path in locator.paths.get_for("windows").into_iter().flatten() {
                assert!(!path.starts_with("/opt/homebrew/") && !path.starts_with("/usr/local/"));
            }
            #[cfg(windows)]
            for path in locator.searched(&crossagents_drivers::locate::Machine::default()) {
                assert!(!path.contains("/opt/homebrew/") && !path.contains("/usr/local/"));
            }
        }
    }

    /// What a session gets from a CodeBuddy that is not installed: the description's install
    /// hint, how to sign in, and why not WorkBuddy's copy -- the sentence the driver used to
    /// hard-code, word for word.
    #[test]
    fn codebuddy_says_how_to_install_itself() {
        let cli = builtin::cli("codebuddy").unwrap();
        assert_eq!(
            cli.missing_message("codebuddy").unwrap(),
            "the CodeBuddy CLI is not installed: run `npm install -g @tencent-ai/codebuddy-code`, \
             then sign in once with `codebuddy` and `/login` (or set CODEBUDDY_API_KEY). \
             The copy inside WorkBuddy cannot run outside the WorkBuddy app."
        );
    }

    #[test]
    fn the_built_in_descriptions_say_which_versions_they_run() {
        let claude = builtin::config("claude").unwrap();
        assert_eq!(claude.min_version.as_deref(), Some("2.0.0"));
        assert_eq!(claude.verified, ["2.1"]);
        assert!(claude.too_old(Some("1.9.0")));
        assert!(!claude.too_old(Some("2.1.317 (Claude Code)")));
        assert!(!claude.unverified(Some("2.1.317 (Claude Code)")));
        assert!(claude.unverified(Some("2.2.1 (Claude Code)")));

        let codex = builtin::config("codex").unwrap();
        assert_eq!(codex.min_version.as_deref(), Some("0.100.0"));
        assert_eq!(codex.verified, ["0.158", "0.166"]);
        assert!(codex.too_old(Some("0.99.0")));

        // CodeBuddy names a verified series but no floor: no version was ever refused.
        let codebuddy = builtin::config("codebuddy").unwrap();
        assert!(codebuddy.min_version.is_none());
        assert_eq!(codebuddy.verified, ["2.173"]);
        assert!(!codebuddy.too_old(Some("1.0.0")));
        assert!(codebuddy.unverified(Some("2.174.0")));

        assert_eq!(builtin::config("with").unwrap().verified, ["0.31"]);
    }

    #[test]
    fn config_can_replace_the_version_range() {
        let over: PluginConfig =
            toml::from_str("min_version = \"3.0.0\"\nverified = [\"3.0\"]").unwrap();
        let registry = PluginRegistry::with_config(&BTreeMap::from([("claude".to_owned(), over)]));
        let claude = registry.config("claude").unwrap();
        assert_eq!(claude.min_version.as_deref(), Some("3.0.0"));
        assert_eq!(claude.verified, ["3.0"]);
        // Launch commands and models are the built-in's, untouched.
        assert_eq!(claude.models, ["opus", "sonnet", "haiku"]);
    }

    #[test]
    fn config_overrides_builtins_and_adds_plugins() {
        let mut configs = BTreeMap::new();
        configs.insert(
            "claude".to_owned(),
            PluginConfig {
                command: vec!["my-claude".into()],
                ..Default::default()
            },
        );
        configs.insert(
            "mock".to_owned(),
            PluginConfig {
                command: vec!["mock-agent".into()],
                ..Default::default()
            },
        );
        let registry = PluginRegistry::with_config(&configs);
        assert_eq!(
            registry.names(),
            [
                "antigravity",
                "claude",
                "codebuddy",
                "codex",
                "cursor",
                "gemini",
                "mock",
                "qoder",
                "qoder-cn",
                "with"
            ]
        );
        assert_eq!(
            registry.get("claude").unwrap().models(),
            ["opus", "sonnet", "haiku"]
        );
        assert_eq!(registry.config("claude").unwrap().command, ["my-claude"]);
        assert!(registry.get("nope").is_none());
    }

    #[test]
    fn drivers_default_to_acp_and_can_be_chosen() {
        let config: PluginConfig = toml::from_str("command = [\"x\"]").unwrap();
        assert_eq!(config.driver, None);
        assert_eq!(config.default_driver(), DriverKind::ACP_GENERIC);

        let mut configs = BTreeMap::new();
        configs.insert(
            "codex".to_owned(),
            toml::from_str::<PluginConfig>("driver = \"codex-native\"").unwrap(),
        );
        let registry = PluginRegistry::with_config(&configs);
        // The built-in keeps its ACP command, so agents can still pick acp-generic.
        let codex = registry.driver("codex", None).unwrap();
        assert_eq!(codex.driver.kind(), DriverKind::CODEX_NATIVE);
        assert!(codex.driver.capabilities().resume);
        let acp = registry.driver("codex", Some("acp-generic")).unwrap();
        assert_eq!(acp.driver.kind(), DriverKind::ACP_GENERIC);
        // The same driver instance is handed out each time (it owns the app-server pool).
        let again = registry.driver("codex", Some("codex-native")).unwrap();
        assert!(Arc::ptr_eq(&codex.driver, &again.driver));

        // Without config the built-in codex is native; config can move it back to ACP.
        let plain = PluginRegistry::with_config(&BTreeMap::new());
        assert_eq!(plain.get("codex").unwrap().kind(), DriverKind::CODEX_NATIVE);
        configs.insert(
            "codex".to_owned(),
            toml::from_str::<PluginConfig>("driver = \"acp-generic\"").unwrap(),
        );
        let acp = PluginRegistry::with_config(&configs);
        assert_eq!(acp.get("codex").unwrap().kind(), DriverKind::ACP_GENERIC);
        // So does an entry that only replaces the ACP command.
        configs.insert(
            "codex".to_owned(),
            toml::from_str::<PluginConfig>("command = [\"my-codex-acp\"]").unwrap(),
        );
        let custom = PluginRegistry::with_config(&configs);
        assert_eq!(custom.get("codex").unwrap().kind(), DriverKind::ACP_GENERIC);
    }

    #[test]
    fn claude_defaults_to_its_native_driver_and_unknown_drivers_fail() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        assert_eq!(
            registry.get("claude").unwrap().kind(),
            DriverKind::CLAUDE_NATIVE
        );
        let acp = registry.driver("claude", Some("acp-generic")).unwrap();
        assert_eq!(acp.driver.kind(), DriverKind::ACP_GENERIC);
        assert!(acp.warning.is_none());
        assert!(!registry.has_driver("nope"));
        assert!(matches!(
            registry.driver("claude", Some("nope")),
            Err(CoreError::Unsupported(_))
        ));
        // Syntax errors still fail at TOML parse time; valid custom slugs are accepted
        // at parse time so external/registered drivers can use them.
        assert!(toml::from_str::<PluginConfig>("driver = \"Bad Name\"").is_err());
        assert_eq!(
            toml::from_str::<PluginConfig>("driver = \"custom-native\"")
                .unwrap()
                .driver
                .as_ref()
                .map(DriverKind::as_str),
            Some("custom-native")
        );
    }

    #[test]
    fn built_ins_declare_their_effort_levels_and_config_can_replace_them() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        let efforts = |name: &str| registry.config(name).unwrap().efforts.clone();
        assert_eq!(efforts("claude"), ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(efforts("codex"), ["low", "medium", "high"]);
        assert_eq!(
            efforts("codebuddy"),
            ["minimal", "low", "medium", "high", "xhigh", "max"]
        );
        let over: PluginConfig = toml::from_str(r#"efforts = ["minimal", "low", "high"]"#).unwrap();
        let registry = PluginRegistry::with_config(&BTreeMap::from([("codex".to_owned(), over)]));
        assert_eq!(
            registry.config("codex").unwrap().efforts,
            ["minimal", "low", "high"]
        );
    }

    #[test]
    fn config_can_replace_a_built_in_model_list() {
        let plain = PluginRegistry::with_config(&BTreeMap::new());
        assert!(!plain.models_pinned("codebuddy"));
        let over: PluginConfig = toml::from_str(r#"models = ["hy3", "glm-5.3"]"#).unwrap();
        let registry =
            PluginRegistry::with_config(&BTreeMap::from([("codebuddy".to_owned(), over)]));
        assert_eq!(
            registry.get("codebuddy").unwrap().models(),
            ["hy3", "glm-5.3"]
        );
        assert!(registry.models_pinned("codebuddy"));
        assert!(!registry.models_pinned("codex"));
    }

    #[test]
    fn codebuddy_is_built_in_and_runs_on_its_native_driver() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        let driver = registry.get("codebuddy").unwrap();
        assert_eq!(driver.kind(), DriverKind::CODEBUDDY_NATIVE);
        // The same protocol as Claude Code: sessions stream, resume, fork and ask.
        let capabilities = driver.capabilities();
        assert!(capabilities.streaming && capabilities.resume && capabilities.fork);
        assert!(capabilities.permission_callback && capabilities.mcp);
        assert!(!driver.models().is_empty());
        // Without a native command it finds the CLI itself.
        assert!(
            registry
                .config("codebuddy")
                .unwrap()
                .native_command
                .is_empty()
        );
    }

    #[test]
    fn with_is_built_in_and_runs_on_its_native_driver() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        let driver = registry.get("with").unwrap();
        assert_eq!(driver.kind(), DriverKind::WITH_NATIVE);
        let capabilities = driver.capabilities();
        assert!(capabilities.resume && capabilities.set_model && capabilities.mcp);
        assert!(!capabilities.fork && !capabilities.permission_callback);
        assert!(!driver.models().is_empty());
        let config = registry.config("with").unwrap();
        assert_eq!(config.efforts, ["low", "medium", "high", "xhigh", "max"]);
        // `with-cli acp` stays available as the fallback.
        let acp = registry.driver("with", Some("acp-generic")).unwrap();
        assert_eq!(acp.driver.kind(), DriverKind::ACP_GENERIC);
    }

    #[test]
    fn cursor_is_built_in_and_keeps_acp_as_a_fallback() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        let driver = registry.get("cursor").unwrap();
        assert_eq!(driver.kind(), DriverKind::CURSOR_NATIVE);
        assert!(driver.capabilities().resume && driver.capabilities().mcp);
        // `result.usage` gives the driver per-turn tokens; per-action permissions do not exist.
        assert!(!driver.capabilities().permission_callback && driver.capabilities().usage);
        assert!(!driver.models().is_empty());
        let config = registry.config("cursor").unwrap();
        assert!(config.efforts.is_empty());
        assert_eq!(config.command, ["agent", "acp"]);
        assert_eq!(
            registry
                .driver("cursor", Some("acp-generic"))
                .unwrap()
                .driver
                .kind(),
            DriverKind::ACP_GENERIC
        );
    }

    #[test]
    fn qoder_is_built_in_and_runs_on_its_native_driver() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());
        let driver = registry.get("qoder").unwrap();
        assert_eq!(driver.kind(), DriverKind::QODER_NATIVE);
        let caps = driver.capabilities();
        assert!(
            caps.streaming
                && caps.interrupt
                && caps.mcp
                && caps.resume
                && caps.move_cwd
                && caps.fork
                && caps.set_model
                && caps.usage
                && caps.rate_limits
                && caps.permission_callback
                && caps.compaction
        );
        assert!(!caps.steer);
        assert!(!driver.models().is_empty());
        let config = registry.config("qoder").unwrap();
        assert_eq!(
            config.efforts,
            ["none", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(config.command, ["qodercli", "--acp"]);
        assert_eq!(
            registry
                .driver("qoder", Some("acp-generic"))
                .unwrap()
                .driver
                .kind(),
            DriverKind::ACP_GENERIC
        );
    }

    /// Hands back the driver it was given, counting the calls.
    #[derive(Default)]
    struct Counting(std::sync::atomic::AtomicUsize);

    impl DriverWrap for Counting {
        fn wrap(
            &self,
            _plugin: &str,
            _kind: DriverKind,
            local: Arc<dyn Driver>,
        ) -> Arc<dyn Driver> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            local
        }
    }

    #[test]
    fn a_wrapped_registry_wraps_each_driver_once_and_local_drivers_are_never_wrapped() {
        let plugins = PluginRegistry::with_config(&BTreeMap::new());
        let counting = Arc::new(Counting::default());
        let wrapped = plugins.clone().with_wrap(counting.clone());

        let first = wrapped.driver("claude", None).unwrap().driver;
        let again = wrapped.driver("claude", None).unwrap().driver;
        assert!(Arc::ptr_eq(&first, &again), "one driver per (plugin, kind)");
        assert_eq!(counting.0.load(std::sync::atomic::Ordering::SeqCst), 1);

        wrapped.defaults();
        assert_eq!(
            counting.0.load(std::sync::atomic::Ordering::SeqCst),
            plugins.names().len(),
            "defaults wrap the plugins' drivers, each once"
        );
        wrapped.defaults();
        assert_eq!(
            counting.0.load(std::sync::atomic::Ordering::SeqCst),
            plugins.names().len()
        );

        // The node's own calls go through the local form, which is never wrapped, and a
        // clone taken before the wrap hands out the plain drivers.
        let local = wrapped.local_driver("claude", None).unwrap();
        assert_eq!(local.kind(), DriverKind::CLAUDE_NATIVE);
        assert_eq!(
            counting.0.load(std::sync::atomic::Ordering::SeqCst),
            plugins.names().len()
        );
        assert!(plugins.get("claude").is_some());
        assert_eq!(
            counting.0.load(std::sync::atomic::Ordering::SeqCst),
            plugins.names().len()
        );
    }

    #[test]
    fn built_in_metadata_and_helpers_match_vendor_rules() {
        let registry = PluginRegistry::with_config(&BTreeMap::new());

        let claude = registry.config("claude").unwrap();
        assert_eq!(claude.display_name.as_deref(), Some("Claude"));
        assert_eq!(claude.default_model_family.as_deref(), Some("claude"));
        assert_eq!(claude.default_egress, Some(EgressPolicy::ProxyOnly));
        assert_eq!(claude.rules.files, ["CLAUDE.md"]);
        assert!(claude.rules.requires_project_setting_source);
        assert!(claude.install.deprecated_via.contains_key("npm"));
        let claude_ctrl = claude.settings_control.as_ref().unwrap();
        assert!(claude_ctrl.allow_hooks);
        assert_eq!(claude_ctrl.presets.len(), 3);

        let codex = registry.config("codex").unwrap();
        assert_eq!(codex.display_name.as_deref(), Some("Codex"));
        assert_eq!(codex.default_model_family.as_deref(), Some("openai"));
        assert_eq!(codex.default_egress, Some(EgressPolicy::ProxyOnly));
        assert_eq!(codex.rules.files, ["AGENTS.md"]);
        assert!(
            codex
                .mcp_tool_instructions
                .as_deref()
                .is_some_and(|s| s.contains("mcp__crossagents__task_complete"))
        );

        let codebuddy = registry.config("codebuddy").unwrap();
        assert_eq!(codebuddy.display_name.as_deref(), Some("CodeBuddy"));
        assert_eq!(codebuddy.rules.files, ["AGENTS.md"]);
        assert!(codebuddy.rules.requires_project_setting_source);
        assert_eq!(codebuddy.rules.shadowed_by, ["CODEBUDDY.md", "CODEBUDDY.mdc"]);
        assert_eq!(
            codebuddy.settings_control.as_ref().unwrap().presets.len(),
            3
        );

        let cursor = registry.config("cursor").unwrap();
        assert_eq!(cursor.reasoning_mode, ReasoningMode::ModelVariants);
        assert!(cursor.bypass_only_reason_for(DeviceOs::Windows).is_some());
        assert!(cursor.bypass_only_reason_for(DeviceOs::Linux).is_none());

        let antigravity = registry.config("antigravity").unwrap();
        assert_eq!(antigravity.reasoning_mode, ReasoningMode::Hybrid);
        assert_eq!(antigravity.rules.files, ["AGENTS.md"]);

        let gemini = registry.config("gemini").unwrap();
        assert_eq!(gemini.default_model_family.as_deref(), Some("gemini"));
        assert!(gemini.rules.files.is_empty());

        let qoder = registry.config("qoder").unwrap();
        assert_eq!(qoder.region, Some(VendorRegion::International));
        assert!(qoder.rules.requires_project_setting_source);

        let qoder_cn = registry.config("qoder-cn").unwrap();
        assert_eq!(qoder_cn.display_name.as_deref(), Some("Qoder CN"));
        assert_eq!(qoder_cn.icon.as_deref(), Some("qoder"));
        assert_eq!(qoder_cn.region, Some(VendorRegion::China));
        assert_eq!(qoder_cn.default_driver(), DriverKind::ACP_GENERIC);
        assert_eq!(qoder_cn.command, ["qoderclicn", "--acp"]);
        assert!(!qoder_cn.is_unverified(Some("1.1.103")));
        assert!(!qoder_cn.is_unverified(None));
        assert_eq!(
            qoder_cn.allowed_drivers,
            [DriverKind::ACP_GENERIC, DriverKind::QODER_NATIVE]
        );
        assert_eq!(
            registry.driver("qoder-cn", Some("acp-generic")).unwrap().driver.kind(),
            DriverKind::ACP_GENERIC
        );
        assert_eq!(
            registry.driver("qoder-cn", Some("qoder-native")).unwrap().driver.kind(),
            DriverKind::QODER_NATIVE
        );
        assert!(matches!(
            registry.driver("qoder-cn", Some("claude-native")),
            Err(CoreError::Conflict(_))
        ));

        // Overlaying an unrelated field keeps built-in metadata intact.
        let over: PluginConfig = toml::from_str("models = [\"auto\"]").unwrap();
        let merged = PluginRegistry::with_config(&BTreeMap::from([("cursor".to_owned(), over)]));
        let merged_cursor = merged.config("cursor").unwrap();
        assert_eq!(merged_cursor.reasoning_mode, ReasoningMode::ModelVariants);
        assert!(merged_cursor.bypass_only_reason_for(DeviceOs::Windows).is_some());
    }

    #[test]
    fn load_layers_builtin_plugin_toml_and_config_toml_and_reload_preserves_unchanged_drivers() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("plugin.toml"),
            r#"
            name = "claude"
            verified = ["2.2"]
            account_adapter = ["node", "claude-acct.mjs"]
            "#,
        )
        .unwrap();

        let mut configs = BTreeMap::new();
        configs.insert(
            "claude".to_owned(),
            toml::from_str::<PluginConfig>(r#"models = ["opus-custom"]"#).unwrap(),
        );
        let (registry, warnings) = PluginRegistry::load(&configs, dir.path());
        assert!(warnings.is_empty(), "{warnings:?}");

        // Built-in -> plugin.toml -> config.toml all merge without dropping lower layers.
        let claude = registry.config("claude").unwrap();
        assert_eq!(claude.default_driver(), DriverKind::CLAUDE_NATIVE);
        assert_eq!(claude.verified, ["2.2"]);
        assert_eq!(claude.models, ["opus-custom"]);
        assert_eq!(
            claude.account_adapter.as_ref().unwrap().command,
            ["node", "claude-acct.mjs"]
        );
        assert_eq!(claude.plugin_dir.as_deref(), Some(claude_dir.as_path()));
        assert_eq!(claude.efforts, ["low", "medium", "high", "xhigh", "max"]);

        // Reloading with codex unchanged keeps the exact same Arc<dyn Driver>, while changing
        // claude swaps only claude and adds any new plugin.
        let codex_before = registry.get("codex").unwrap();
        let claude_before = registry.get("claude").unwrap();
        let extra = (
            "extra".to_owned(),
            PluginConfig {
                command: vec!["extra-acp".into()],
                models: vec!["e1".into()],
                ..Default::default()
            },
            dir.path().join("extra").join("plugin.toml"),
        );
        configs.insert(
            "claude".to_owned(),
            toml::from_str::<PluginConfig>(r#"models = ["opus-v2"]"#).unwrap(),
        );
        let changed = registry.reload(&configs, &[extra]);
        assert_eq!(changed, ["claude", "extra"]);
        assert!(Arc::ptr_eq(&codex_before, &registry.get("codex").unwrap()));
        assert!(!Arc::ptr_eq(&claude_before, &registry.get("claude").unwrap()));
        assert_eq!(registry.config("claude").unwrap().models, ["opus-v2"]);
        assert_eq!(registry.config("extra").unwrap().models, ["e1"]);

        // Removing `extra` reports it as changed and drops it.
        let removed = registry.reload(&configs, &[]);
        assert_eq!(removed, ["extra"]);
        assert!(!registry.contains("extra"));
    }
}
