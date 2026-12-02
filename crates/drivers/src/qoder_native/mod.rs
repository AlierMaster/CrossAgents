//! `qoder-native`: Qoder CLI (`qodercli`) over its stream-json control protocol
//! (docs/research/qoder-cli.md).
//!
//! Qoder CLI speaks the full Claude Code / Agent SDK stream-json control protocol
//! (`initialize`, `can_use_tool`, `interrupt`, `set_model`, `apply_flag_settings`,
//! `get_context_usage`, `get_usage_info`, `--strict-mcp-config`,
//! `--permission-prompt-tool stdio`, `--replay-user-messages`, `--resume`,
//! `--fork-session`, `--resume-session-at`). Sessions therefore run on
//! [`crate::stream_json`] via [`QoderRegion`]; this module adds Qoder's CLI lookup,
//! `qodercli --list-models` discovery, `qodercli status -o json` / `get_usage_info`
//! account probes, environment isolation, and cross-directory transcript adoption.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use crossagents_core::{
    Capabilities, CliStatus, CoreError, Credits, Driver, DriverKind, DriverSession, EgressPolicy,
    LimitGroup, RateLimits, RateWindow, SessionSpec, TerminalResumeSpec,
};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::locate::Cli;
use crate::process::{check_proxy, hide_console, system_proxy_env, without_internal_env};
use crate::stream_json::wire::{
    self, EffortControl, StreamJsonDialect, UsageAccounting,
};
use crate::stream_json::{StreamJsonDriver, StreamJsonHooks};

mod command;
pub use command::validate_command;

/// Qoder service region: international (`qodercli`) vs mainland China (`qodercn`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QoderRegion {
    #[default]
    International,
    China,
}

/// A historical authentication variable also recognized by the international CLI.
pub(crate) const QODER_LEGACY_SERVICE_ACCOUNT_KEY: &str = "QODERCN_SERVICE_ACCOUNT_KEY";

pub const QODER_CN_ENV_PREFIXES: &[&str] = &["QODERCN_", "QODER_", "QODERCLI_"];

/// Variables an international Qoder session keeps from another Qoder session:
/// credentials and region selection, never the enclosing session's id or runtime role.
const QODER_KEPT_ENV: [&str; 5] = [
    "QODER_PERSONAL_ACCESS_TOKEN",
    "QODER_SERVICE_ACCOUNT_KEY",
    QODER_LEGACY_SERVICE_ACCOUNT_KEY,
    "QODER_SDK_ACCESS_TOKEN",
    "QODER_REGION",
];

fn international_qoder_env(upper: &str) -> bool {
    upper.starts_with("QODER_") || upper.starts_with("QODERCLI_")
}

impl QoderRegion {
    pub fn other(self) -> Self {
        match self {
            Self::International => Self::China,
            Self::China => Self::International,
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Self::International => "qodercli",
            Self::China => "qodercn",
        }
    }

    pub fn withholds(self, key: &str) -> bool {
        let upper = key.to_ascii_uppercase();
        match self {
            Self::China => QODER_CN_ENV_PREFIXES
                .iter()
                .any(|prefix| upper.starts_with(prefix)),
            Self::International => {
                (international_qoder_env(&upper) || upper.starts_with("QODERCN_"))
                    && !QODER_KEPT_ENV
                        .iter()
                        .any(|kept| kept.eq_ignore_ascii_case(key))
            }
        }
    }

    pub fn api_host(self, env: &[(String, String)]) -> String {
        if self == Self::China {
            return "gateway.qoder.com.cn".to_owned();
        }
        if let Some(host) = wire::base_url_host(env) {
            return host;
        }
        let region = env
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case("QODER_REGION"))
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var("QODER_REGION").ok());
        if region
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("cn"))
        {
            "gateway.qoder.com.cn".to_owned()
        } else {
            "api.qoder.sh".to_owned()
        }
    }
}

struct QoderHooks(QoderRegion);

impl StreamJsonHooks for QoderHooks {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::QODER_NATIVE
    }

    fn program(&self) -> &'static str {
        self.0.program()
    }

    fn dialect(&self) -> StreamJsonDialect {
        StreamJsonDialect {
            pass_verbose: false,
            strict_mcp_config: true,
            permission_prompt_tool_stdio: true,
            replay_user_messages: true,
            effort_flag: "--reasoning-effort",
            snake_case_permission_mode: true,
            effort_control: EffortControl::ApplyFlagSettingsModelReasoningEffort,
            include_allowed_bool_in_permission_response: false,
            usage_accounting: UsageAccounting::AdaptiveRatio,
            emit_rate_limit_events: self.0 != QoderRegion::China,
        }
    }

    fn supports_rate_limits(&self) -> bool {
        self.0 != QoderRegion::China
    }

    fn supports_context_usage(&self) -> bool {
        true
    }

    fn requires_strict_env(&self) -> bool {
        true
    }

    fn set_model_includes_effort(&self) -> bool {
        true
    }

    fn validate_command(&self, command: &[String]) -> Result<(), CoreError> {
        validate_command(self.0, command)
    }

    fn terminal_resume_spec(&self, env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        match self.0 {
            QoderRegion::International => Some(TerminalResumeSpec {
                args: vec!["--resume".into()],
                config_dir_env: Some("QODER_CONFIG_DIR".into()),
                default_config_subdir: Some(".qoder".into()),
                inherit_system_proxy: true,
                session_file_cwd_scoped: true,
                config_dir: home_for(QoderRegion::International, env),
                ..TerminalResumeSpec::default()
            }),
            QoderRegion::China => Some(TerminalResumeSpec {
                args: vec!["--resume".into()],
                config_dir_env: Some("QODERCN_CONFIG_DIR".into()),
                default_config_subdir: None,
                scrub_env_prefixes: QODER_CN_ENV_PREFIXES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
                inherit_system_proxy: true,
                session_file_cwd_scoped: true,
                config_dir: home_for(QoderRegion::China, env),
                ..TerminalResumeSpec::default()
            }),
        }
    }

    fn user_mcp_config(&self, env: &[(String, String)]) -> Option<PathBuf> {
        Some(home_for(self.0, env)?.join("settings.json"))
    }

    fn default_session_env(&self) -> Vec<(String, String)> {
        match self.0 {
            QoderRegion::China => Vec::new(),
            QoderRegion::International => vec![
                // Without this, Qoder CLI zeroes out every token count in stream-json.
                ("QODER_EXPOSE_TOKEN_USAGE".to_owned(), "1".to_owned()),
            ],
        }
    }

    fn api_host(&self, env: &[(String, String)]) -> String {
        self.0.api_host(env)
    }

    fn prepare_env(&self, env: &mut Vec<(String, String)>) -> Vec<String> {
        prepare_env_for(self.0, env)
    }

    fn adopt_transcript(&self, from: &str, cwd: &Path, env: &[(String, String)]) {
        adopt_transcript_for(self.0, from, cwd, env);
    }

    fn usage_request(&self) -> Option<Value> {
        match self.0 {
            QoderRegion::China => None,
            QoderRegion::International => Some(json!({ "subtype": "get_usage_info" })),
        }
    }

    fn parse_usage_limits(&self, value: &Value) -> Option<RateLimits> {
        match self.0 {
            QoderRegion::China => None,
            QoderRegion::International => qoder_usage_limits(value),
        }
    }
}

/// How long `qodercli status -o json` and `qodercli --list-models` may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
/// How long [`probe_usage`] waits for `initialize` and `get_usage_info`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// Built-in Qoder model preset keys (`qodercli --list-models` prints their display names).
const PRESETS: [(&str, &str); 5] = [
    ("auto", "Auto"),
    ("ultimate", "Ultimate"),
    ("performance", "Performance"),
    ("efficient", "Efficient"),
    ("lite", "Lite"),
];

/// Auth env vars whose empty value means "unset / use saved login" rather than an explicit key.
const AUTH_ENV_VARS: [&str; 4] = [
    "QODER_PERSONAL_ACCESS_TOKEN",
    "QODER_SERVICE_ACCOUNT_KEY",
    QODER_LEGACY_SERVICE_ACCOUNT_KEY,
    "QODER_SDK_ACCESS_TOKEN",
];

/// The `qoder-native` driver for one Profile.
pub struct QoderNativeDriver {
    inner: StreamJsonDriver,
    cli: Cli,
    region: QoderRegion,
    /// Models explicitly pinned by configuration: skip replacing with `--list-models`.
    pinned: bool,
    /// Model ids discovered from `qodercli --list-models` during [`Driver::probe_cli`].
    discovered_models: Mutex<Option<Vec<String>>>,
    /// What to say when a session is asked of a CLI this machine does not have.
    missing: Option<String>,
}

impl QoderNativeDriver {
    /// `cli` is the description's CLI: `QODER_CLI` when set, else `qodercli` on `PATH` or
    /// its native install location (`~/.qoder/bin/qodercli/qodercli.exe` on Windows,
    /// `~/.local/bin/qodercli` on macOS/Linux).
    pub fn new(name: impl Into<String>, cli: Cli, models: Vec<String>) -> Self {
        Self::with_region(name, cli, models, QoderRegion::International)
    }

    pub fn with_region(
        name: impl Into<String>,
        cli: Cli,
        models: Vec<String>,
        region: QoderRegion,
    ) -> Self {
        let name = name.into();
        let missing = cli.missing_message(&name);
        Self {
            inner: StreamJsonDriver::new(name, cli.clone(), models, Arc::new(QoderHooks(region))),
            cli,
            region,
            pinned: false,
            discovered_models: Mutex::new(None),
            missing,
        }
    }

    /// Keep the configured `models` list rather than replacing it with `--list-models`.
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// Overrides the default API host checked against proxies (e.g. from `plugin.toml`).
    pub fn with_api_host(mut self, api_host: Option<String>) -> Self {
        self.inner = self.inner.with_api_host(api_host);
        self
    }

    fn command(&self) -> Option<Vec<String>> {
        lookup_command(self.region, &self.cli)
    }

    fn check(&self, spec: &SessionSpec) -> Result<(), CoreError> {
        if let Some(argv) = &spec.command {
            validate_command(self.region, argv)?;
        } else if checked_lookup(self.region, &self.cli)?.is_none() {
            let message = self
                .missing
                .clone()
                .unwrap_or_else(|| format!("the {} CLI is not installed", self.inner.name()));
            return Err(CoreError::Agent(message));
        }
        Ok(())
    }
}

#[async_trait]
impl Driver for QoderNativeDriver {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn kind(&self) -> DriverKind {
        DriverKind::QODER_NATIVE
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn models(&self) -> Vec<String> {
        if !self.pinned
            && let Some(models) = self
                .discovered_models
                .lock()
                .expect("discovered_models lock")
                .as_ref()
            && !models.is_empty()
        {
            return models.clone();
        }
        self.inner.models()
    }

    fn installed(&self) -> bool {
        self.command().is_some()
    }

    async fn cli_status(&self) -> Option<CliStatus> {
        if self.cli.command().is_some() && self.command().is_none() {
            return None;
        }
        Some(self.inner.status().await)
    }

    async fn terminal_command(&self, command: Option<&[String]>) -> Option<Vec<String>> {
        let Some(command) = command else {
            return self.command();
        };
        validate_command(self.region, command).ok()?;
        let argv = self.inner.command_for(Some(command));
        validate_command(self.region, &argv).ok()?;
        Some(argv)
    }

    fn terminal_resume_spec(&self, env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        self.inner.terminal_resume_spec(env)
    }

    fn requires_strict_env(&self) -> bool {
        true
    }

    /// Asked at hub startup, in the background: `/v1/plugins` never waits for it.
    async fn probe_cli(&self) {
        let Some(command) = self.command() else {
            return;
        };
        self.inner.probe_cli().await;
        if self.pinned {
            return;
        }
        if let Ok(models) = list_models_for(self.region, &command, &[]).await
            && !models.is_empty()
        {
            let ids = models.into_iter().map(|(id, _)| id).collect();
            *self
                .discovered_models
                .lock()
                .expect("discovered_models lock") = Some(ids);
        }
    }

    /// Forward every default-implemented method so takeover, refresh, and lookup reports work.
    fn refresh_cli(&self) {
        self.inner.refresh_cli();
        *self
            .discovered_models
            .lock()
            .expect("discovered_models lock") = None;
    }

    fn cli_places(&self) -> Vec<String> {
        self.inner.cli_places()
    }

    async fn open(&self, spec: SessionSpec) -> Result<Box<dyn DriverSession>, CoreError> {
        self.check(&spec)?;
        self.inner.open(spec).await
    }

    async fn resume(
        &self,
        session_id: &str,
        spec: SessionSpec,
    ) -> Result<Box<dyn DriverSession>, CoreError> {
        self.check(&spec)?;
        self.inner.resume(session_id, spec).await
    }

    async fn adopt(
        &self,
        session_id: &str,
        turn_running: bool,
        spec: SessionSpec,
    ) -> Result<Option<Box<dyn DriverSession>>, CoreError> {
        if let Some(command) = &spec.command {
            validate_command(self.region, command)?;
        }
        self.inner.adopt(session_id, turn_running, spec).await
    }
}

/// Makes session `session_id` resumable from `cwd`. Qoder stores transcripts under
/// `<QODER_CONFIG_DIR>/projects/<project_folder(cwd)>/<session_id>.jsonl`, so resuming or
/// forking into another working directory (such as a run worktree) may not find a transcript
/// written in the original directory. Copy it into the new directory's folder when absent.
#[cfg(test)]
fn adopt_transcript(session_id: &str, cwd: &Path, env: &[(String, String)]) {
    adopt_transcript_for(QoderRegion::International, session_id, cwd, env);
}

pub(crate) fn adopt_transcript_for(
    region: QoderRegion,
    session_id: &str,
    cwd: &Path,
    env: &[(String, String)],
) {
    let Some(projects) = home_for(region, env).map(|home| home.join("projects")) else {
        return;
    };
    let target = projects
        .join(project_folder(cwd))
        .join(format!("{session_id}.jsonl"));
    if target.is_file() {
        return;
    }
    let Some(source) = find_transcript(&projects, session_id) else {
        return;
    };
    let copied = target
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::copy(&source, &target));
    if let Err(err) = copied {
        tracing::warn!(
            "cannot copy Qoder session {session_id} to {}: {err}",
            target.display()
        );
    }
}

fn find_transcript(projects: &Path, session_id: &str) -> Option<PathBuf> {
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

/// Qoder's config directory for a session with environment `env`: its `QODER_CONFIG_DIR`,
/// else `~/.qoder` (under `env`'s `USERPROFILE`/`HOME` when overridden, else [`default_home`]).
pub fn config_root(region: QoderRegion) -> (&'static str, &'static str) {
    if region == QoderRegion::China {
        ("QODERCN_CONFIG_DIR", ".qoder-cn")
    } else {
        ("QODER_CONFIG_DIR", ".qoder")
    }
}

pub fn home_for(region: QoderRegion, env: &[(String, String)]) -> Option<PathBuf> {
    let (variable, directory) = config_root(region);
    let set = |key: &str| {
        env.iter()
            .rev()
            .find(|(k, _)| k == key || (cfg!(windows) && k.eq_ignore_ascii_case(key)))
            .map(|(_, v)| PathBuf::from(v))
            .filter(|v| !v.as_os_str().is_empty())
    };
    if let Some(dir) = set(variable) {
        return Some(dir);
    }
    match set(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        Some(user) => Some(user.join(directory)),
        None => default_home_for(region),
    }
}

/// `~/.qoder`: where `qodercli` keeps its settings and transcripts when nothing moves it.
/// Does not read an inherited `QODER_CONFIG_DIR` because a hub started inside another Qoder
/// session withholds enclosing `QODER_*` runtime variables.
pub fn default_home() -> Option<PathBuf> {
    default_home_for(QoderRegion::International)
}

pub fn default_home_for(region: QoderRegion) -> Option<PathBuf> {
    let user = if region == QoderRegion::China && !cfg!(windows) {
        std::env::var_os("HOME")
    } else {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
    }?;
    Some(PathBuf::from(user).join(config_root(region).1))
}

/// The inherited variables a Qoder process is started without (see [`QoderRegion::withholds`]).
fn withheld_env(region: QoderRegion) -> Vec<String> {
    std::env::vars_os()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .filter(|key| region.withholds(key))
        .collect()
}

/// Prepare a Qoder child's environment: withhold enclosing `QODER_*` session variables and
/// convert empty credential overrides into `env_remove` so saved logins win cleanly.
pub fn prepare_env(env: &mut Vec<(String, String)>) -> Vec<String> {
    prepare_env_for(QoderRegion::International, env)
}

pub fn prepare_env_for(region: QoderRegion, env: &mut Vec<(String, String)>) -> Vec<String> {
    let mut remove = withheld_env(region);
    env.retain(|(key, value)| {
        let upper = key.to_ascii_uppercase();
        let withheld = match region {
            QoderRegion::China => region.withholds(key) && upper != config_root(region).0,
            QoderRegion::International => {
                upper.starts_with("QODERCN_") && upper != QODER_LEGACY_SERVICE_ACCOUNT_KEY
            }
        };
        let empty_auth = value.is_empty()
            && AUTH_ENV_VARS
                .iter()
                .any(|auth| key.eq_ignore_ascii_case(auth));
        if empty_auth {
            remove.push(key.clone());
        }
        !withheld && !empty_auth
    });
    remove
}

pub fn lookup_command(region: QoderRegion, cli: &Cli) -> Option<Vec<String>> {
    checked_lookup(region, cli).ok().flatten()
}

fn checked_lookup(region: QoderRegion, cli: &Cli) -> Result<Option<Vec<String>>, CoreError> {
    let Some(path) = cli.path() else {
        return Ok(None);
    };
    // Validate the entry point too, since an npm shim may unwrap to a generic cli.js.
    validate_command(region, &[path.display().to_string()])?;
    let command = cli.command();
    if let Some(command) = &command {
        validate_command(region, command)?;
    }
    Ok(command)
}

/// The folder name `qodercli` uses under `projects/` for `cwd`: matches `tf(cwd)` in
/// `@qoder-ai/qodercli` 1.1.99 — every non-ASCII-alphanumeric character becomes `-`, and
/// names longer than 200 characters are truncated to 200 plus `-{djb2_base36}`.
pub(crate) fn project_folder(cwd: &Path) -> String {
    let raw = cwd.display().to_string();
    let path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let sanitized: String = path
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if sanitized.chars().count() <= 200 {
        return sanitized;
    }
    let prefix: String = sanitized.chars().take(200).collect();
    let mut hash: i32 = 5381;
    for unit in path.encode_utf16() {
        hash = hash.wrapping_mul(33) ^ (unit as i32);
    }
    let abs = (hash as i64).unsigned_abs();
    format!("{prefix}-{}", base36(abs))
}

fn base36(mut n: u64) -> String {
    if n == 0 {
        return "0".into();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    out.into_iter().rev().collect()
}

/// Runs `qodercli status -o json` for an account's environment. `None` when `qodercli`
/// cannot run or prints non-JSON output.
pub async fn auth_status_for(
    region: QoderRegion,
    command: &[String],
    env: &[(String, String)],
) -> Option<Value> {
    validate_command(region, command).ok()?;
    let (program, extra) = command.split_first()?;
    let mut process_env = system_proxy_env();
    process_env.extend(without_internal_env(env));
    let remove = prepare_env_for(region, &mut process_env);
    let mut cmd = Command::new(program);
    for key in remove {
        cmd.env_remove(key);
    }
    cmd.args(extra)
        .args(["status", "-o", "json"])
        .envs(process_env)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    hide_console(&mut cmd);
    let output = tokio::time::timeout(QUERY_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if region == QoderRegion::China && !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

/// Runs `qodercli --list-models` and parses `(model_id, display_name)` pairs.
pub async fn list_models_for(
    region: QoderRegion,
    command: &[String],
    env: &[(String, String)],
) -> Result<Vec<(String, String)>, CoreError> {
    validate_command(region, command)?;
    let (program, extra) = command
        .split_first()
        .ok_or_else(|| CoreError::Agent("empty Qoder launch command".into()))?;
    let mut process_env = system_proxy_env();
    process_env.extend(without_internal_env(env));
    let remove = prepare_env_for(region, &mut process_env);
    let mut cmd = Command::new(program);
    for key in remove {
        cmd.env_remove(key);
    }
    cmd.args(extra)
        .arg("--list-models")
        .envs(process_env)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut cmd);
    let output = tokio::time::timeout(QUERY_TIMEOUT, cmd.output())
        .await
        .map_err(|_| CoreError::Agent("qodercli --list-models timed out".into()))?
        .map_err(|e| CoreError::Agent(format!("cannot run {program}: {e}")))?;
    if !output.status.success() {
        if region == QoderRegion::China {
            return Err(CoreError::Agent("Qoder CN model list unavailable".into()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(CoreError::Agent(if detail.is_empty() {
            format!("qodercli --list-models exited with {}", output.status)
        } else {
            detail
        }));
    }
    Ok(parse_models(&String::from_utf8_lossy(&output.stdout)))
}

/// Parses `qodercli --list-models` output (`MODEL\n<displayName>\n<displayName> (<key>)\n...`)
/// into deduplicated `(id, display_name)` pairs.
pub fn parse_models(text: &str) -> Vec<(String, String)> {
    let clean = strip_ansi(text);
    let mut out: Vec<(String, String)> = Vec::new();
    for raw in clean.lines() {
        let line = raw.trim();
        if line.is_empty() || line.eq_ignore_ascii_case("MODEL") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("not logged in")
            || lower.starts_with("failed to ")
            || lower.starts_with("no models ")
            || lower.starts_with("warning:")
        {
            continue;
        }
        let (id, name) = if let Some((prefix, rest)) = line.rsplit_once(" (")
            && let Some(key) = rest.strip_suffix(')')
            && !key.is_empty()
            && !key.contains('…')
        {
            let name = prefix.trim();
            (
                key.trim().to_owned(),
                if name.is_empty() {
                    key.trim().to_owned()
                } else {
                    name.to_owned()
                },
            )
        } else if let Some((preset_id, preset_name)) = PRESETS
            .iter()
            .find(|(id, name)| line.eq_ignore_ascii_case(id) || line.eq_ignore_ascii_case(name))
        {
            ((*preset_id).to_owned(), (*preset_name).to_owned())
        } else if !line.contains(char::is_whitespace) {
            (line.to_owned(), line.to_owned())
        } else {
            continue;
        };
        if !id.is_empty() && !out.iter().any(|(seen, _)| seen == &id) {
            out.push((id, name));
        }
    }
    out
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Adaptive token usage helper for Qoder transcripts (delegating to [`wire::adaptive_input_tokens`]).
pub fn qoder_input_tokens(usage: &Value) -> (u64, u64, u64) {
    wire::adaptive_input_tokens(usage)
}

fn qoder_expiry(account: &Value) -> Option<DateTime<Utc>> {
    let raw = account
        .get("expiresAt")
        .or_else(|| account.get("expires_at"))?;
    match raw {
        Value::String(s) => s.parse().ok(),
        v => {
            let n = v.as_i64()?;
            if n <= 0 {
                None
            } else if n > 1_000_000_000_000 {
                DateTime::from_timestamp_millis(n)
            } else {
                DateTime::from_timestamp(n, 0)
            }
        }
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn qoder_quota_window(
    name: &str,
    q: &Value,
    resets_at: Option<DateTime<Utc>>,
) -> Option<RateWindow> {
    if !q.is_object() {
        return None;
    }
    if q.get("available").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let total = q
        .get("total")
        .or_else(|| q.get("cap"))
        .and_then(Value::as_f64);
    let used = q.get("used").and_then(Value::as_f64);
    let remaining = q
        .get("remaining")
        .and_then(Value::as_f64)
        .or_else(|| Some((total? - used?).max(0.0)));
    if total.is_some_and(|t| t <= 0.0) && remaining.is_none_or(|r| r <= 0.0) {
        return None;
    }
    let used_percent = q
        .get("percentage")
        .and_then(Value::as_f64)
        .or_else(|| {
            let t = total.filter(|&t| t > 0.0)?;
            let u = used.or_else(|| remaining.map(|r| (t - r).max(0.0)))?;
            Some(u / t * 100.0)
        })?
        .clamp(0.0, 100.0);
    Some(RateWindow {
        name: name.into(),
        used_percent,
        window_seconds: None,
        resets_at,
        remaining: remaining.map(round2),
        total: total.map(round2),
    })
}

/// Subscription expiration timestamp from a Qoder `get_usage_info` answer, if present.
pub fn qoder_subscription_until(answer: &Value) -> Option<DateTime<Utc>> {
    let account = answer
        .get("usage")
        .or_else(|| answer.get("accountUsage"))
        .filter(|v| v.is_object())?;
    qoder_expiry(account)
}

/// Quota limits from Qoder CLI's `get_usage_info` control response (`{ usage: { ... } }`).
pub fn qoder_usage_limits(answer: &Value) -> Option<RateLimits> {
    let account = answer
        .get("usage")
        .or_else(|| answer.get("accountUsage"))
        .filter(|v| v.is_object())?;
    let resets_at = qoder_expiry(account);
    let mut windows = Vec::new();
    for (key, label) in [
        ("userQuota", "套餐额度"),
        ("addOnQuota", "加油包额度"),
        ("orgResourcePackage", "组织额度"),
    ] {
        if let Some(q) = account.get(key)
            && let Some(w) = qoder_quota_window(label, q, resets_at)
        {
            windows.push(w);
        }
    }
    if windows.is_empty()
        && let Some(pct) = account
            .get("totalUsagePercentage")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite())
    {
        windows.push(RateWindow {
            name: "总额度".into(),
            used_percent: pct.clamp(0.0, 100.0),
            window_seconds: None,
            resets_at,
            remaining: None,
            total: None,
        });
    }
    let exceeded = account.get("isQuotaExceeded").and_then(Value::as_bool) == Some(true)
        || (!windows.is_empty() && windows.iter().all(|w| w.used_percent >= 100.0));
    let total_remaining: f64 = windows.iter().filter_map(|w| w.remaining).sum();
    let has_credit_pools = windows.iter().any(|w| w.remaining.is_some());
    let credits = has_credit_pools.then(|| Credits {
        has_credits: true,
        unlimited: false,
        balance: Some(format!("{:.2}", round2(total_remaining))),
    });
    let plan = account
        .get("userType")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if windows.is_empty() && plan.is_none() {
        return None;
    }
    let by_limit = if windows.is_empty() {
        Vec::new()
    } else {
        vec![LimitGroup {
            id: "all".into(),
            name: None,
            model: None,
            windows: windows.clone(),
            reached: exceeded,
        }]
    };
    Some(RateLimits {
        windows,
        credits,
        plan,
        reached: exceeded.then(|| "quota_exceeded".to_owned()),
        by_limit,
        reset_credits: None,
    })
}

/// Queries Qoder's live account quota without starting a conversation: spawns headless
/// stream-json, sends `initialize` + `get_usage_info`, and returns the `get_usage_info` answer.
pub async fn probe_usage(command: &[String], env: &[(String, String)]) -> Result<Value, CoreError> {
    validate_command(QoderRegion::International, command)?;
    let (program, extra) = command
        .split_first()
        .ok_or_else(|| CoreError::Agent("empty qodercli launch command".into()))?;
    let host = QoderRegion::International.api_host(env);
    let egress = EgressPolicy::from_env(env)
        .unwrap_or_else(|| EgressPolicy::default_for_provider("qodercli"));
    let direct = check_proxy(env, Some(&host), egress).await?;
    let mut process_env = system_proxy_env();
    process_env.extend(without_internal_env(env));
    process_env.extend(direct);
    let env_remove = prepare_env(&mut process_env);
    let mut args = extra.to_vec();
    args.extend(
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--strict-mcp-config",
            "--setting-sources",
            wire::DEFAULT_SETTING_SOURCES,
        ]
        .map(String::from),
    );
    let mut answers = crate::stream_json::probe_control(
        Path::new(program),
        &args,
        process_env,
        env_remove,
        &[
            ("init", json!({ "subtype": "initialize" })),
            ("usage", json!({ "subtype": "get_usage_info" })),
        ],
        PROBE_TIMEOUT,
        "qodercli",
    )
    .await?;
    Ok(answers.pop().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_auth_overrides_remove_credentials_instead_of_setting_empty_values() {
        let mut env = vec![
            ("QODER_PERSONAL_ACCESS_TOKEN".into(), String::new()),
            ("qoder_sdk_access_token".into(), String::new()),
            ("QODERCN_SERVICE_ACCOUNT_KEY".into(), String::new()),
            ("QODER_CONFIG_DIR".into(), "/private/qoder".into()),
            ("OTHER_EMPTY".into(), String::new()),
        ];
        let remove = prepare_env(&mut env);
        let mut command = std::process::Command::new("unused");
        command.env("QODER_PERSONAL_ACCESS_TOKEN", "parent-pat");
        command.env("qoder_sdk_access_token", "parent-sdk");
        command.env("QODERCN_SERVICE_ACCOUNT_KEY", "parent-legacy-key");
        for key in remove {
            command.env_remove(key);
        }
        command.envs(env);
        let overrides: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        for key in [
            "QODER_PERSONAL_ACCESS_TOKEN",
            "qoder_sdk_access_token",
            "QODERCN_SERVICE_ACCOUNT_KEY",
        ] {
            assert_eq!(overrides.get(std::ffi::OsStr::new(key)), Some(&None));
        }
        assert_eq!(
            overrides[std::ffi::OsStr::new("QODER_CONFIG_DIR")],
            Some(std::ffi::OsStr::new("/private/qoder"))
        );
        assert_eq!(
            overrides[std::ffi::OsStr::new("OTHER_EMPTY")],
            Some(std::ffi::OsStr::new(""))
        );
    }

    #[test]
    fn explicit_qoder_credentials_are_preserved() {
        let mut env = vec![
            ("QODER_PERSONAL_ACCESS_TOKEN".into(), "pat-123".into()),
            ("qodercn_service_account_key".into(), "legacy-key".into()),
            ("QODER_REGION".into(), "cn".into()),
        ];
        let original = env.clone();
        let remove = prepare_env(&mut env);
        assert_eq!(env, original);
        for key in [
            "QODER_PERSONAL_ACCESS_TOKEN",
            "QODERCN_SERVICE_ACCOUNT_KEY",
            "QODER_REGION",
        ] {
            assert!(
                !remove
                    .iter()
                    .any(|removed| removed.eq_ignore_ascii_case(key))
            );
        }
    }

    #[test]
    fn known_qoder_commands_cannot_be_used_by_the_other_region() {
        assert!(validate_command(QoderRegion::China, &["qodercli.exe".into()]).is_err());
        assert!(validate_command(QoderRegion::International, &["qoderclicn.cmd".into()]).is_err());
        assert!(
            validate_command(
                QoderRegion::International,
                &["node".into(), "qodercn.mjs".into()]
            )
            .is_err()
        );
        assert!(validate_command(QoderRegion::China, &["qoderclicn.exe".into()]).is_ok());

        assert!(QoderRegion::International.withholds("QODER_CONFIG_DIR"));
        assert!(QoderRegion::International.withholds("QODERCLI_SESSION_ID"));
        assert!(QoderRegion::International.withholds("QODERCN_RUNTIME"));
        assert!(!QoderRegion::International.withholds("qodercn_service_account_key"));
        assert!(QoderRegion::China.withholds("QODERCN_SERVICE_ACCOUNT_KEY"));
        assert!(!QoderRegion::International.withholds("QODER_PERSONAL_ACCESS_TOKEN"));
        assert!(!QoderRegion::International.withholds("QODER_REGION"));
        assert!(!QoderRegion::International.withholds("HTTPS_PROXY"));

        let unset = vec![
            ("ANTHROPIC_BASE_URL".into(), String::new()),
            ("QODER_REGION".into(), String::new()),
        ];
        assert_eq!(QoderRegion::International.api_host(&unset), "api.qoder.sh");
        assert_eq!(
            QoderRegion::International.api_host(&[
                ("ANTHROPIC_BASE_URL".into(), String::new()),
                ("QODER_REGION".into(), "cn".into()),
            ]),
            "gateway.qoder.com.cn"
        );
        assert_eq!(QoderRegion::China.api_host(&unset), "gateway.qoder.com.cn");

        let quota = qoder_usage_limits(&json!({
            "usage": {
                "userId": "u1",
                "userType": "pro",
                "totalUsagePercentage": 42.5,
                "expiresAt": 1793084400,
                "isQuotaExceeded": false,
                "usageType": "credits",
                "userQuota": { "total": 2000, "used": 850, "remaining": 1150, "percentage": 42.5, "unit": "credits" },
                "addOnQuota": { "total": 500, "used": 100, "remaining": 400, "percentage": 20.0, "unit": "credits" }
            },
            "session": { "total_credits": 1.5, "model_usage": {} }
        }))
        .unwrap();
        assert_eq!(quota.plan.as_deref(), Some("pro"));
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(
            quota.credits.as_ref().and_then(|c| c.balance.as_deref()),
            Some("1550.00")
        );
    }

    #[test]
    fn runs_on_the_qoder_driver_and_exposes_capabilities() {
        let driver = QoderNativeDriver::new(
            "qoder",
            Cli::at(vec!["my-qodercli".into()]),
            vec!["auto".into(), "ultimate".into()],
        );
        assert_eq!(driver.kind(), DriverKind::QODER_NATIVE);
        assert_eq!(driver.name(), "qoder");
        assert_eq!(driver.models(), ["auto", "ultimate"]);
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
    }

    #[test]
    fn project_folder_matches_qoder_tf_algorithm() {
        assert_eq!(
            project_folder(Path::new(r"C:\Users\Link\Dev\CrossAgents")),
            "C--Users-Link-Dev-CrossAgents"
        );
        assert_eq!(
            project_folder(Path::new("/home/me/my_repo.v2")),
            "-home-me-my-repo-v2"
        );
        // Long path (> 200 chars) truncates to 200 + `-{djb2_base36}`.
        let long = format!("/{}", "a".repeat(250));
        let folder = project_folder(Path::new(&long));
        assert!(folder.starts_with(&format!("-{}", "a".repeat(199))));
        let (prefix, suffix) = folder.rsplit_once('-').unwrap();
        assert_eq!(prefix.len(), 200);
        assert!(!suffix.is_empty());
        assert!(suffix.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn adopt_transcript_copies_session_across_directories() {
        let home = tempfile::tempdir().unwrap();
        let env = [(
            "QODER_CONFIG_DIR".to_owned(),
            home.path().display().to_string(),
        )];
        let old = home.path().join("projects").join("C--old-repo");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("s1.jsonl"), "{\"type\":\"user\"}\n").unwrap();
        let cwd = Path::new(r"C:\work\wt-1");
        adopt_transcript("s1", cwd, &env);
        let adopted = home.path().join("projects").join(project_folder(cwd));
        assert_eq!(
            std::fs::read_to_string(adopted.join("s1.jsonl")).unwrap(),
            "{\"type\":\"user\"}\n"
        );
        adopt_transcript("missing", cwd, &env);
        assert!(!adopted.join("missing.jsonl").exists());
    }

    #[test]
    fn parses_list_models_presets_and_custom_models() {
        let output = "\x1b[1mMODEL\x1b[0m\n\
            Auto\n\
            Ultimate\n\
            Performance\n\
            Efficient\n\
            Lite\n\
            Claude Sonnet 4.5 (claude-sonnet-4-5)\n\
            qwen3-coder-plus\n\
            Auto\n";
        let parsed = parse_models(output);
        assert_eq!(
            parsed,
            vec![
                ("auto".into(), "Auto".into()),
                ("ultimate".into(), "Ultimate".into()),
                ("performance".into(), "Performance".into()),
                ("efficient".into(), "Efficient".into()),
                ("lite".into(), "Lite".into()),
                ("claude-sonnet-4-5".into(), "Claude Sonnet 4.5".into()),
                ("qwen3-coder-plus".into(), "qwen3-coder-plus".into()),
            ]
        );
        assert!(parse_models("Not logged in. Run `qodercli login` to authenticate.\n").is_empty());
    }

    #[tokio::test]
    async fn mock_qoder_session_round_trips_protocol_env_usage_context_and_model_switch() {
        // Skip only if `node` is unavailable in the test environment.
        if std::process::Command::new("node")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock-qodercli.mjs");
        std::fs::write(
            &script,
            r#"
import readline from 'node:readline';
const argv = process.argv.slice(2);
if (argv.includes('--verbose')) {
  console.error('unexpected --verbose');
  process.exit(2);
}
if (process.env.QODER_EXPOSE_TOKEN_USAGE !== '1') {
  console.error('missing QODER_EXPOSE_TOKEN_USAGE=1');
  process.exit(3);
}
const rl = readline.createInterface({ input: process.stdin });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
let lastSetModel = null;
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.type === 'control_request') {
    const { request_id: id, request: req } = msg;
    if (req.subtype === 'initialize') {
      send({ type: 'control_response', response: { subtype: 'success', request_id: id, response: { commands: [], skills: [] } } });
      send({ type: 'system', subtype: 'init', session_id: 's1', slash_commands: ['compact'], skills: ['review'] });
    } else if (req.subtype === 'set_model') {
      lastSetModel = req;
      send({ type: 'control_response', response: { subtype: 'success', request_id: id, response: { ok: true } } });
    } else if (req.subtype === 'apply_flag_settings') {
      send({ type: 'control_response', response: { subtype: 'success', request_id: id, response: { applied: { effort: req.settings?.model?.reasoningEffort ?? null } } } });
    } else if (req.subtype === 'get_usage_info') {
      send({
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: id,
          response: {
            usage: {
              userId: 'u1',
              userType: 'pro',
              totalUsagePercentage: 25,
              expiresAt: 1793084400,
              isQuotaExceeded: false,
              usageType: 'credits',
              userQuota: { total: 1000, used: 250, remaining: 750, percentage: 25, unit: 'credits' }
            },
            session: { total_credits: 0.5, model_usage: {} }
          }
        }
      });
    } else if (req.subtype === 'get_context_usage') {
      send({
        type: 'control_response',
        response: {
          subtype: 'success',
          request_id: id,
          response: {
            model: lastSetModel?.model ?? 'auto',
            contextWindow: { usedPercentage: 5.0 },
            categories: [
              { type: 'system_prompt', percentage: 2.0 },
              { type: 'messages', percentage: 3.0 },
              { type: 'free_space', percentage: 95.0 }
            ]
          }
        }
      });
    } else if (req.subtype === 'interrupt') {
      send({ type: 'control_response', response: { subtype: 'success', request_id: id, response: { still_queued: [] } } });
    }
  } else if (msg.type === 'user') {
    send({ type: 'stream_event', parent_tool_use_id: null, event: { type: 'message_start', message: { id: 'm1', usage: { input_tokens: 10000, context_usage_ratio: 0.05 } } } });
    send({ type: 'stream_event', parent_tool_use_id: null, event: { type: 'content_block_delta', delta: { type: 'text_delta', text: 'hello from qoder' } } });
    send({ type: 'stream_event', parent_tool_use_id: null, event: { type: 'message_delta', usage: { input_tokens: 10000, cache_read_input_tokens: 4000, output_tokens: 20, context_usage_ratio: 0.05 } } });
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      result: 'hello from qoder',
      usage: { input_tokens: 10000, cache_read_input_tokens: 4000, cache_creation_input_tokens: 0, output_tokens: 20, context_usage_ratio: 0.05 },
      modelUsage: { auto: { contextWindow: 0 } }
    });
  }
});
"#,
        )
        .unwrap();

        let driver = QoderNativeDriver::new(
            "qoder",
            Cli::at(vec!["node".into(), script.display().to_string()]),
            vec!["auto".into()],
        );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let spec = SessionSpec {
            agent: crossagents_core::Agent {
                node: None,
                id: crossagents_core::AgentId::new(),
                name_source: crossagents_core::NameSource::Chosen,
                topic: None,
                archived_at: None,
                home: PathBuf::new(),
                name: "qoder-test".into(),
                plugin: "qoder".into(),
                driver: Some("qoder-native".into()),
                model: Some("auto".into()),
                role: crossagents_core::Role::Worker,
                cwd: dir.path().to_path_buf(),
                config: json!({ "effort": "high", "permission_mode": "acceptEdits" }),
                status: crossagents_core::AgentStatus::Stopped,
                created_at: chrono::Utc::now(),
                profile: Default::default(),
            },
            mcp_servers: vec![],
            permission: crossagents_core::PermissionPolicy::Bypass,
            permissions: None,
            command: None,
            instructions: None,
            env: vec![
                ("QODER_CONFIG_DIR".into(), dir.path().display().to_string()),
                ("HTTP_PROXY".into(), String::new()),
                ("HTTPS_PROXY".into(), String::new()),
                ("ALL_PROXY".into(), String::new()),
            ],
            events: tx,
        };
        let session = driver.open(spec).await.unwrap();
        let outcome = session.prompt("hi").await.unwrap();
        assert_eq!(outcome.stop_reason, crossagents_core::StopReason::EndTurn);
        session.set_model(Some("ultimate"), Some("xhigh")).await.unwrap();
        session.set_model(None, Some("low")).await.unwrap();
        session.shutdown().await;

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev.kind);
        }
        assert!(events.iter().any(|k| matches!(
            k,
            crossagents_core::SessionEventKind::Output { stream: crossagents_core::OutputStream::Text, text } if text == "hello from qoder"
        )));
        assert!(events.iter().any(|k| matches!(
            k,
            crossagents_core::SessionEventKind::Usage { used: 10_020, size: 200_000, tokens: Some(t), .. }
                if t.input == 10_000 && t.cached_input == 4_000 && t.output == 20
        )), "{events:?}");
        assert!(events.iter().any(|k| matches!(
            k,
            crossagents_core::SessionEventKind::ContextBreakdown { parts }
                if parts.len() == 3 && parts[0].id == "system_prompt" && parts[0].tokens == 4_000
        )), "{events:?}");
        assert!(events.iter().any(|k| matches!(
            k,
            crossagents_core::SessionEventKind::RateLimits { limits }
                if limits.plan.as_deref() == Some("pro") && limits.windows.len() == 1
        )), "{events:?}");
    }
}
