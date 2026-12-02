//! `claude-native`: drives Claude Code through the shared [`crate::stream_json`] control
//! protocol (`claude -p --input-format stream-json --output-format stream-json`).
//!
//! One process per session. Sessions persist in Claude Code's own transcripts (under the
//! account's `CLAUDE_CONFIG_DIR`), so a suspended session resumes by id in a new process,
//! from any directory. Protocol notes: docs/research/claude-stream-json.md.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use crossagents_core::{
    Capabilities, CliStatus, CoreError, Driver, DriverKind, DriverSession, RateLimits,
    SessionSpec, TerminalResumeSpec,
};
use serde_json::{Value, json};
use tokio::process::Command;

pub use crate::stream_json::{ENTRYPOINT, StreamJsonSession as ClaudeSession, wire};
use crate::locate::Cli;
use crate::process::{hide_console, system_proxy_env, without_internal_env};
use crate::stream_json::{CLEANUP_TIMEOUT, INIT_TIMEOUT, StreamJsonDriver, StreamJsonHooks};

struct ClaudeHooks;

impl StreamJsonHooks for ClaudeHooks {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::CLAUDE_NATIVE
    }

    fn program(&self) -> &'static str {
        "claude"
    }

    fn supports_steer(&self) -> bool {
        true
    }

    fn supports_context_usage(&self) -> bool {
        true
    }

    fn terminal_resume_spec(&self, _env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        Some(TerminalResumeSpec {
            args: vec!["--resume".into()],
            config_dir_env: Some("CLAUDE_CONFIG_DIR".into()),
            default_config_subdir: Some(".claude".into()),
            inherit_system_proxy: true,
            session_file_cwd_scoped: true,
            ..TerminalResumeSpec::default()
        })
    }

    fn user_mcp_config(&self, env: &[(String, String)]) -> Option<PathBuf> {
        match crate::mcp_config::env_var_path(env, "CLAUDE_CONFIG_DIR") {
            // Claude Code keeps `.claude.json` *inside* `CLAUDE_CONFIG_DIR`, beside `~/.claude`
            // when that is unset (crates/plugins/src/claude_account.rs).
            Some(dir) => Some(dir.join(".claude.json")),
            None => Some(crate::mcp_config::user_home_dir()?.join(".claude.json")),
        }
    }

    fn default_session_env(&self) -> Vec<(String, String)> {
        vec![
            (
                "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".to_owned(),
                "1".to_owned(),
            ),
            // Names the sessions' origin in Claude Code's transcripts (usage by origin).
            ("CLAUDE_CODE_ENTRYPOINT".to_owned(), ENTRYPOINT.to_owned()),
        ]
    }

    fn api_host(&self, env: &[(String, String)]) -> String {
        wire::base_url_host(env).unwrap_or_else(|| "api.anthropic.com".to_owned())
    }

    fn usage_request(&self) -> Option<Value> {
        Some(json!({ "subtype": "get_usage", "skip_behaviors": true }))
    }

    fn parse_usage_limits(&self, value: &Value) -> Option<RateLimits> {
        wire::usage_limits(value)
    }
}

/// The `claude-native` driver for one Profile.
pub struct ClaudeNativeDriver {
    inner: StreamJsonDriver,
}

impl ClaudeNativeDriver {
    /// `cli` is the description's CLI: `native_command` when it gives one, else whatever the
    /// description finds. The stream-json arguments are added to it.
    pub fn new(name: impl Into<String>, cli: Cli, models: Vec<String>) -> Self {
        Self {
            inner: StreamJsonDriver::new(name, cli, models, Arc::new(ClaudeHooks)),
        }
    }

    /// Overrides the default API host checked against proxies (e.g. from `plugin.toml`).
    pub fn with_api_host(mut self, api_host: Option<String>) -> Self {
        self.inner = self.inner.with_api_host(api_host);
        self
    }

    /// The CLI behind this driver, as this machine has it.
    pub async fn status(&self) -> CliStatus {
        self.inner.status().await
    }
}

#[async_trait]
impl Driver for ClaudeNativeDriver {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn kind(&self) -> DriverKind {
        self.inner.kind()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn models(&self) -> Vec<String> {
        self.inner.models()
    }

    fn installed(&self) -> bool {
        self.inner.installed()
    }

    async fn cli_status(&self) -> Option<CliStatus> {
        self.inner.cli_status().await
    }

    fn terminal_resume_spec(&self, env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        self.inner.terminal_resume_spec(env)
    }

    async fn probe_cli(&self) {
        self.inner.probe_cli().await;
    }

    fn refresh_cli(&self) {
        self.inner.refresh_cli();
    }

    fn cli_places(&self) -> Vec<String> {
        self.inner.cli_places()
    }

    async fn open(&self, spec: SessionSpec) -> Result<Box<dyn DriverSession>, CoreError> {
        self.inner.open(spec).await
    }

    async fn resume(
        &self,
        session_id: &str,
        spec: SessionSpec,
    ) -> Result<Box<dyn DriverSession>, CoreError> {
        self.inner.resume(session_id, spec).await
    }

    async fn adopt(
        &self,
        session_id: &str,
        turn_running: bool,
        spec: SessionSpec,
    ) -> Result<Option<Box<dyn DriverSession>>, CoreError> {
        self.inner.adopt(session_id, turn_running, spec).await
    }
}

/// `claude auth status` for a config directory (`env` carries its `CLAUDE_CONFIG_DIR`):
/// logged in or not, how, the email and the plan. `None` when `claude` cannot run.
pub async fn auth_status(program: &Path, env: &[(String, String)]) -> Option<Value> {
    let mut command = Command::new(program);
    command
        .args(["auth", "status"])
        .envs(system_proxy_env())
        .envs(without_internal_env(env))
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    hide_console(&mut command);
    let output = tokio::time::timeout(CLEANUP_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

/// Asks Claude Code about an account without starting a session: the `initialize` answer
/// (account, models) and `get_usage` (plan and limits).
pub async fn probe_account(
    program: &Path,
    env: &[(String, String)],
) -> Result<(Value, Value), CoreError> {
    let mut process_env = system_proxy_env();
    process_env.extend(without_internal_env(env));
    let args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--setting-sources",
        wire::DEFAULT_SETTING_SOURCES,
    ]
    .map(String::from)
    .to_vec();
    let mut answers = crate::stream_json::probe_control(
        program,
        &args,
        process_env,
        Vec::new(),
        &[
            ("init", json!({ "subtype": "initialize" })),
            (
                "usage",
                json!({ "subtype": "get_usage", "skip_behaviors": true }),
            ),
        ],
        INIT_TIMEOUT,
        "claude",
    )
    .await?;
    let usage = answers.pop().unwrap_or(Value::Null);
    let init = answers.pop().unwrap_or(Value::Null);
    Ok((init, usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks_select_api_host_and_user_mcp_config() {
        let unset = vec![("ANTHROPIC_BASE_URL".into(), String::new())];
        assert_eq!(ClaudeHooks.api_host(&unset), "api.anthropic.com");
        assert_eq!(
            ClaudeHooks.api_host(&[(
                "ANTHROPIC_BASE_URL".into(),
                "https://api.deepseek.com/anthropic".into()
            )]),
            "api.deepseek.com"
        );
        let dir = tempfile::tempdir().unwrap();
        let env = vec![(
            "claude_config_dir".into(),
            dir.path().display().to_string(),
        )];
        assert_eq!(
            ClaudeHooks.user_mcp_config(&env).unwrap(),
            dir.path().join(".claude.json")
        );
    }
}
