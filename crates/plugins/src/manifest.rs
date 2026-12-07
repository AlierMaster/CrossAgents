//! Agents as description files: `<home>/plugins/<name>/plugin.toml`, and the built-ins in
//! `agents/*.toml` (docs/DESIGN.md §9.3).
//!
//! ```toml
//! name = "gemini"
//! protocol = "acp"                  # or "native"
//! command = ["gemini", "--experimental-acp"]     # ACP launch command
//! # driver = "acp-generic"          # the default
//! # native_command = [...]           # launch command, overriding everything below
//! # models = ["gemini-3-pro"]        # or the [models] section
//! # efforts = ["low", "high"]        # reasoning effort levels
//! # min_version = "2.0.0"            # older CLIs are not registered
//! # verified = ["2.1"]               # upstream series the driver was checked against
//!
//! [models]
//! fallback = ["gemini-3-pro", "gemini-3-flash"]
//! efforts = ["low", "high"]
//!
//! [locate]
//! env = "GEMINI_CLI"                # checked first, after native_command
//! commands = ["gemini"]             # then PATH
//! paths = ["~/.local/bin/gemini"]   # then the vendor's own install locations
//! bundled = ["%LOCALAPPDATA%/Gemini/bin/*/gemini.exe"]   # then another app's copy
//! shim = "node-script"              # how to see through an npm wrapper
//! version = ["--version"]
//!
//! [locate.paths]                    # any of them per system
//! windows = ["%LOCALAPPDATA%/Gemini/bin/gemini.exe"]
//! macos = ["/usr/local/bin/gemini"]
//!
//! [install]
//! hint = "npm install -g @google/gemini-cli"
//! docs = "https://..."
//! ```
//!
//! Without a `driver` the plugin protocol is ACP: any executable that speaks it can be a
//! plugin. A native driver needs no ACP command, but its `locate` section then says where its
//! CLI is.

use std::path::{Path, PathBuf};

use crossagents_core::{
    AgentCommand, AgentCommandKind, DeviceOs, DriverKind, EgressPolicy, NativeRulesConfig,
    ReasoningMode, SettingsControlMeta, VendorRegion,
};
use crossagents_drivers::locate::{Install, Locator};
use serde::{Deserialize, Deserializer};

use crate::{
    AccountAdapterConfig, PluginCommandsConfig, PluginConfig, deserialize_account_adapter,
};

pub const MANIFEST: &str = "plugin.toml";

#[derive(Debug, Deserialize)]
struct Manifest {
    name: String,
    #[serde(default = "default_protocol")]
    protocol: String,
    #[serde(default)]
    command: Vec<String>,
    /// The model list: `models = [...]`, or the `[models]` section below.
    #[serde(default)]
    models: Models,
    #[serde(default)]
    model_env: Option<String>,
    #[serde(default)]
    driver: Option<DriverKind>,
    #[serde(default)]
    native_command: Vec<String>,
    /// Effort levels, when they are given beside `models` rather than in its section.
    #[serde(default)]
    efforts: Vec<String>,
    /// The oldest CLI this agent runs on (docs/research/multica.md §2.9).
    #[serde(default)]
    min_version: Option<String>,
    /// Upstream version series the driver was checked against (docs/DESIGN.md §9.4).
    #[serde(default)]
    verified: Vec<String>,
    #[serde(default)]
    locate: Locator,
    #[serde(default)]
    install: Install,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    region: Option<VendorRegion>,
    #[serde(default)]
    default_model_family: Option<String>,
    #[serde(default)]
    reasoning_mode: ReasoningMode,
    #[serde(default)]
    default_egress: Option<EgressPolicy>,
    #[serde(default)]
    unverified_when_empty: bool,
    #[serde(default)]
    allowed_drivers: Vec<DriverKind>,
    #[serde(default)]
    rules: NativeRulesConfig,
    #[serde(default, deserialize_with = "deserialize_commands")]
    commands: PluginCommandsConfig,
    #[serde(default)]
    mcp_tool_instructions: Option<String>,
    #[serde(default)]
    bypass_only_os: Vec<DeviceOs>,
    #[serde(default)]
    bypass_only_reason: Option<String>,
    #[serde(default)]
    settings_control: Option<SettingsControlMeta>,
    #[serde(default)]
    api_host: Option<String>,
    #[serde(
        default,
        alias = "account",
        deserialize_with = "deserialize_account_adapter"
    )]
    account_adapter: Option<AccountAdapterConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Models {
    List(Vec<String>),
    Section(ModelSection),
}

impl Default for Models {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ModelSection {
    /// What the CLI accepts; the same as the flat `models` list.
    fallback: Vec<String>,
    efforts: Vec<String>,
}

fn default_command_kind() -> AgentCommandKind {
    AgentCommandKind::Command
}

#[derive(Debug, Deserialize)]
struct ManifestCommand {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default = "default_command_kind")]
    kind: AgentCommandKind,
}

impl From<ManifestCommand> for AgentCommand {
    fn from(raw: ManifestCommand) -> Self {
        Self {
            name: raw.name,
            description: raw.description,
            kind: raw.kind,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ManifestCommandsSection {
    builtin: Vec<ManifestCommand>,
    skill_dirs: Vec<String>,
    command_dirs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ManifestCommandsField {
    List(Vec<ManifestCommand>),
    Section(ManifestCommandsSection),
}

pub(crate) fn deserialize_commands<'de, D>(
    deserializer: D,
) -> Result<PluginCommandsConfig, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<ManifestCommandsField>::deserialize(deserializer)?;
    Ok(match raw {
        None => PluginCommandsConfig::default(),
        Some(ManifestCommandsField::List(list)) => PluginCommandsConfig {
            builtin: list.into_iter().map(Into::into).collect(),
            ..PluginCommandsConfig::default()
        },
        Some(ManifestCommandsField::Section(section)) => PluginCommandsConfig {
            builtin: section.builtin.into_iter().map(Into::into).collect(),
            skill_dirs: section.skill_dirs,
            command_dirs: section.command_dirs,
        },
    })
}

fn default_protocol() -> String {
    "acp".into()
}

/// Loads a single plugin directory's `plugin.toml`, resolving relative executable paths
/// against `plugin_dir` and recording `plugin_dir` on the resulting [`PluginConfig`].
pub fn load_manifest_in(plugin_dir: &Path) -> Result<(String, PluginConfig, PathBuf), String> {
    let path = plugin_dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let (name, config) = parse_in(&text, &path.display().to_string(), Some(plugin_dir))?;
    Ok((name, config, path))
}

/// Plugins found in `dir` (with the manifest each came from), plus a warning for every
/// manifest that could not be used.
pub fn load_dir(dir: &Path) -> (Vec<(String, PluginConfig, PathBuf)>, Vec<String>) {
    let mut plugins = Vec::new();
    let mut warnings = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (plugins, warnings); // no plugins directory is fine
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join(MANIFEST).is_file())
        .collect();
    dirs.sort();
    for plugin_dir in dirs {
        match load_manifest_in(&plugin_dir) {
            Ok(entry) => plugins.push(entry),
            Err(err) => warnings.push(format!("{}: {err}", plugin_dir.join(MANIFEST).display())),
        }
    }
    (plugins, warnings)
}

/// One manifest, without a directory of its own (the built-in descriptions).
pub(crate) fn parse(text: &str, origin: &str) -> Result<(String, PluginConfig), String> {
    parse_in(text, origin, None)
}

fn rewrite_relative_program(program: &mut String, plugin_dir: Option<&Path>) {
    // A relative path with a directory part points inside the plugin.
    if (program.contains('/') || program.contains('\\'))
        && Path::new(program).is_relative()
        && let Some(dir) = plugin_dir
    {
        *program = dir.join(&*program).display().to_string();
    }
}

fn parse_in(
    text: &str,
    origin: &str,
    plugin_dir: Option<&Path>,
) -> Result<(String, PluginConfig), String> {
    let manifest: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
    if !matches!(manifest.protocol.as_str(), "acp" | "native" | "driver-rpc") {
        return Err(format!(
            "unsupported protocol {:?} (only \"acp\", \"native\", and \"driver-rpc\")",
            manifest.protocol
        ));
    }
    if crossagents_core::validate_slug(&manifest.name).is_err() {
        return Err(format!("invalid plugin name {:?}", manifest.name));
    }
    let driver = match manifest.protocol.as_str() {
        "driver-rpc" => Some(manifest.driver.clone().unwrap_or(DriverKind::DRIVER_RPC)),
        _ => manifest.driver.clone(),
    };
    let effective_driver = driver.clone().unwrap_or_default();
    let is_builtin_overlay =
        plugin_dir.is_some() && crate::builtin::config(&manifest.name).is_some();
    if effective_driver.is_driver_rpc() && manifest.command.is_empty() {
        return Err("command is empty".into());
    }
    if manifest.protocol == "acp"
        && effective_driver.is_acp()
        && manifest.command.is_empty()
        && !is_builtin_overlay
    {
        return Err("command is empty".into());
    }
    let (models, efforts) = match manifest.models {
        Models::List(models) => (models, manifest.efforts),
        Models::Section(section) => {
            let efforts = if section.efforts.is_empty() {
                manifest.efforts
            } else {
                section.efforts
            };
            (section.fallback, efforts)
        }
    };
    let mut command = manifest.command;
    let mut native_command = manifest.native_command;
    let mut account_adapter = manifest.account_adapter;
    for program in [command.first_mut(), native_command.first_mut()]
        .into_iter()
        .flatten()
    {
        rewrite_relative_program(program, plugin_dir);
    }
    if let Some(adapter) = account_adapter.as_mut()
        && let Some(program) = adapter.command.first_mut()
    {
        rewrite_relative_program(program, plugin_dir);
    }
    tracing::debug!(origin, name = manifest.name, "agent description");
    Ok((
        manifest.name,
        PluginConfig {
            command,
            models,
            model_env: manifest.model_env,
            driver,
            native_command,
            efforts,
            min_version: manifest.min_version,
            verified: manifest.verified,
            locate: manifest.locate,
            install: manifest.install,
            move_cwd: None,
            display_name: manifest.display_name,
            icon: manifest.icon,
            region: manifest.region,
            default_model_family: manifest.default_model_family,
            reasoning_mode: manifest.reasoning_mode,
            default_egress: manifest.default_egress,
            unverified_when_empty: manifest.unverified_when_empty,
            allowed_drivers: manifest.allowed_drivers,
            rules: manifest.rules,
            commands: manifest.commands,
            mcp_tool_instructions: manifest.mcp_tool_instructions,
            bypass_only_os: manifest.bypass_only_os,
            bypass_only_reason: manifest.bypass_only_reason,
            settings_control: manifest.settings_control,
            api_host: manifest.api_host,
            account_adapter,
            plugin_dir: plugin_dir.map(Path::to_path_buf),
            described_by: None,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) {
        let d = dir.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(MANIFEST), body).unwrap();
    }

    #[test]
    fn loads_valid_manifests_and_reports_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "good",
            "name = \"good\"\ncommand = [\"./bin/agent\", \"--acp\"]\nmodels = [\"m\"]\n",
        );
        write(
            dir.path(),
            "global",
            "name = \"global\"\ncommand = [\"node\", \"x.js\"]\n",
        );
        write(
            dir.path(),
            "wrong",
            "name = \"wrong\"\nprotocol = \"grpc\"\ncommand = [\"x\"]\n",
        );
        write(dir.path(), "broken", "this is not toml [");
        std::fs::create_dir_all(dir.path().join("no-manifest")).unwrap();

        let (plugins, warnings) = load_dir(dir.path());
        let names: Vec<&str> = plugins.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ["global", "good"]);
        let good = &plugins[1].1;
        assert!(
            Path::new(&good.command[0]).is_absolute(),
            "{:?}",
            good.command
        );
        assert!(good.command[0].contains("good"));
        assert_eq!(plugins[0].1.command[0], "node");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn missing_directory_is_empty() {
        let (plugins, warnings) = load_dir(Path::new("/definitely/not/here"));
        assert!(plugins.is_empty() && warnings.is_empty());
    }

    #[test]
    fn native_plugins_need_no_acp_command() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "cx",
            "name = \"cx\"\nprotocol = \"native\"\ndriver = \"codex-native\"\nnative_command = [\"./bin/codex\", \"app-server\"]\nefforts = [\"low\", \"high\"]\n",
        );
        write(dir.path(), "acp", "name = \"acp\"\n");
        let (plugins, warnings) = load_dir(dir.path());
        assert_eq!(plugins.len(), 1, "{warnings:?}");
        let (name, config, manifest_path) = &plugins[0];
        assert_eq!(name, "cx");
        assert_eq!(config.driver, Some(DriverKind::CODEX_NATIVE));
        assert!(manifest_path.ends_with("plugin.toml"), "{manifest_path:?}");
        assert!(Path::new(&config.native_command[0]).is_absolute());
        assert_eq!(config.efforts, ["low", "high"]);
        assert!(warnings[0].contains("command is empty"), "{warnings:?}");
    }

    #[test]
    fn a_description_can_name_the_versions_it_runs() {
        let (_, config) = parse(
            "name = \"demo\"\ncommand = [\"demo\"]\nmin_version = \"2.0.0\"\nverified = [\"2.1\", \"2.2\"]\n",
            "test",
        )
        .unwrap();
        assert_eq!(config.min_version.as_deref(), Some("2.0.0"));
        assert_eq!(config.verified, ["2.1", "2.2"]);
        assert!(config.too_old(Some("1.9.9")));
        assert!(!config.too_old(Some("2.0.0")));
        // An unasked version, or a description without a floor, is never too old.
        assert!(!config.too_old(None));
        let (_, bare) = parse("name = \"bare\"\ncommand = [\"bare\"]\n", "test").unwrap();
        assert!(bare.min_version.is_none() && bare.verified.is_empty());
        assert!(!bare.too_old(Some("0.0.1")));
        assert!(!bare.unverified(Some("0.0.1")));
        assert!(!config.unverified(Some("2.1.317")));
        assert!(config.unverified(Some("2.3.0")));
    }

    #[test]
    fn the_models_section_holds_the_list_and_the_efforts() {
        let config: Manifest = toml::from_str(
            "name = \"m\"\n[models]\nfallback = [\"a\", \"b\"]\nefforts = [\"low\"]\n",
        )
        .unwrap();
        let (models, efforts) = match config.models {
            Models::Section(section) => (section.fallback, section.efforts),
            Models::List(_) => panic!("a section"),
        };
        assert_eq!(models, ["a", "b"]);
        assert_eq!(efforts, ["low"]);
        // The flat list still works, and so do efforts beside it.
        let flat: Manifest =
            toml::from_str("name = \"m\"\nmodels = [\"a\"]\nefforts = [\"high\"]\n").unwrap();
        assert!(matches!(flat.models, Models::List(_)));
        assert_eq!(flat.efforts, ["high"]);
    }

    #[test]
    fn a_description_can_say_where_its_cli_is() {
        let (name, config) = parse(
            r#"
            name = "demo"
            driver = "codebuddy-native"
            [locate]
            env = "DEMO_CLI"
            commands = ["demo"]
            shim = "node-script"
            version = ["--version"]
            [locate.paths]
            windows = ["%LOCALAPPDATA%/demo/demo.exe"]
            macos = ["/usr/local/bin/demo"]
            [install]
            hint = "npm install -g demo"
            "#,
            "test",
        )
        .unwrap();
        assert_eq!(name, "demo");
        assert_eq!(config.locate.shim.as_deref(), Some("node-script"));
        assert_eq!(
            config.locate.env.get().map(String::as_str),
            Some("DEMO_CLI")
        );
        assert!(config.locate.paths.get_for("windows").is_some());
        assert!(config.locate.paths.get_for("linux").is_none());
        assert_eq!(config.install.hint.as_deref(), Some("npm install -g demo"));
    }

    #[test]
    fn a_description_can_declare_metadata_rules_and_controls() {
        let (name, config) = parse(
            r#"
            name = "demo-cn"
            display_name = "Demo CN"
            icon = "demo"
            driver = "qoder-native"
            region = "china"
            default_model_family = "claude"
            reasoning_mode = "hybrid"
            default_egress = "proxy_only"
            unverified_when_empty = true
            allowed_drivers = ["qoder-native"]
            mcp_tool_instructions = "Call tools via mcp__crossagents__<tool>."
            bypass_only_os = ["windows"]
            bypass_only_reason = "Bypass required on Windows"

            [install]
            hint = "demo install"

            [install.deprecated_via]
            npm = "use native installer"

            [rules]
            files = ["AGENTS.md"]
            requires_project_setting_source = true
            shadowed_by = ["DEMO.md"]

            [settings_control]
            label = "Demo settings"
            allow_hooks = true

            [[settings_control.presets]]
            value = "default"
            label = "Project and local"
            "#,
            "test",
        )
        .unwrap();
        assert_eq!(name, "demo-cn");
        assert_eq!(config.display_name.as_deref(), Some("Demo CN"));
        assert_eq!(config.icon.as_deref(), Some("demo"));
        assert_eq!(config.region, Some(VendorRegion::China));
        assert_eq!(config.default_model_family.as_deref(), Some("claude"));
        assert_eq!(config.reasoning_mode, ReasoningMode::Hybrid);
        assert_eq!(config.default_egress, Some(EgressPolicy::ProxyOnly));
        assert!(config.unverified_when_empty);
        assert_eq!(config.allowed_drivers, [DriverKind::QODER_NATIVE]);
        assert_eq!(
            config.mcp_tool_instructions.as_deref(),
            Some("Call tools via mcp__crossagents__<tool>.")
        );
        assert_eq!(config.bypass_only_os, [DeviceOs::Windows]);
        assert_eq!(
            config.bypass_only_reason.as_deref(),
            Some("Bypass required on Windows")
        );
        assert_eq!(
            config
                .install
                .deprecated_via
                .get("npm")
                .map(String::as_str),
            Some("use native installer")
        );
        assert_eq!(config.rules.files, ["AGENTS.md"]);
        assert!(config.rules.requires_project_setting_source);
        assert_eq!(config.rules.shadowed_by, ["DEMO.md"]);
        let ctrl = config.settings_control.as_ref().unwrap();
        assert_eq!(ctrl.label, "Demo settings");
        assert!(ctrl.allow_hooks);
        assert_eq!(ctrl.presets.len(), 1);
        assert_eq!(ctrl.presets[0].value, "default");
        assert_eq!(ctrl.presets[0].label, "Project and local");
    }

    #[test]
    fn supports_driver_rpc_account_adapter_and_builtin_partial_overlay() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "rpc-vendor",
            r#"
            name = "rpc-vendor"
            protocol = "driver-rpc"
            command = ["node", "driver.mjs"]
            models = ["v1"]

            [account]
            command = ["./bin/acct", "--serve"]
            home_env = "RPC_HOME"
            default_home = "~/.rpc-vendor"
            timeout_secs = 15
            "#,
        );
        write(
            dir.path(),
            "rpc-missing-cmd",
            "name = \"rpc-missing-cmd\"\nprotocol = \"driver-rpc\"\n",
        );
        write(
            dir.path(),
            "claude",
            "name = \"claude\"\nverified = [\"2.2\"]\naccount_adapter = [\"node\", \"acct.mjs\"]\n",
        );
        let (plugins, warnings) = load_dir(dir.path());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("command is empty"), "{warnings:?}");

        let by_name: std::collections::BTreeMap<_, _> =
            plugins.into_iter().map(|(n, c, _)| (n, c)).collect();
        let rpc = by_name.get("rpc-vendor").unwrap();
        assert_eq!(rpc.default_driver(), DriverKind::DRIVER_RPC);
        assert_eq!(rpc.command, ["node", "driver.mjs"]);
        assert_eq!(rpc.plugin_dir.as_deref(), Some(dir.path().join("rpc-vendor").as_path()));
        let acct = rpc.account_adapter.as_ref().unwrap();
        assert!(Path::new(&acct.command[0]).is_absolute(), "{:?}", acct.command);
        assert_eq!(acct.home_env.as_deref(), Some("RPC_HOME"));
        assert_eq!(acct.timeout_secs, Some(15));
        assert!(rpc.requires_trust(false));

        let claude = by_name.get("claude").unwrap();
        assert_eq!(claude.verified, ["2.2"]);
        assert_eq!(
            claude.account_adapter.as_ref().unwrap().command,
            ["node", "acct.mjs"]
        );
        assert!(claude.requires_trust(true));
    }

    #[test]
    fn parses_commands_section_shorthand_and_overlay_merge() {
        let (_, section) = parse(
            r#"
            name = "demo"
            command = ["demo", "--acp"]

            [commands]
            skill_dirs = [".agents/skills"]
            command_dirs = [".demo/commands"]

            [[commands.builtin]]
            name = "plan"
            description = "Plan first"

            [[commands.builtin]]
            name = "deploy"
            kind = "skill"
            "#,
            "demo.toml",
        )
        .unwrap();
        assert_eq!(section.commands.skill_dirs, [".agents/skills"]);
        assert_eq!(section.commands.command_dirs, [".demo/commands"]);
        assert_eq!(section.commands.builtin.len(), 2);
        assert_eq!(section.commands.builtin[0].kind, AgentCommandKind::Command);
        assert_eq!(section.commands.builtin[1].kind, AgentCommandKind::Skill);

        let (_, shorthand) = parse(
            r#"
            name = "short"
            command = ["short", "--acp"]

            [[commands]]
            name = "goal"
            description = "Keep going"
            "#,
            "short.toml",
        )
        .unwrap();
        assert_eq!(shorthand.commands.builtin.len(), 1);
        assert_eq!(shorthand.commands.builtin[0].name, "goal");

        // Built-in antigravity manifest carries its command catalog, and an overlay overrides it.
        let agy = crate::builtin::config("antigravity").unwrap().clone();
        assert!(agy.commands.builtin.iter().any(|c| c.name == "goal"));
        assert!(!agy.commands.skill_dirs.is_empty());
        let agy = agy.overlay(&shorthand);
        assert_eq!(agy.commands.builtin.len(), 1);
        assert_eq!(agy.commands.builtin[0].name, "goal");
        // Empty skill_dirs in overlay preserves built-in skill_dirs.
        assert!(!agy.commands.skill_dirs.is_empty());
    }
}
