//! Out-of-process [`AccountProvider`] driven by a plugin's `account_adapter` command.
//!
//! Each provider call runs the configured command directly (no shell) inside a strict
//! process tree ([`crossagents_core::process::spawn_tree_strict`]), writes one JSON request
//! to stdin, closes stdin, and reads one JSON response from stdout:
//!
//! ```json
//! {"api":1,"op":"status","provider":"demo","account":{...},"fresh":false}
//! ```
//!
//! Security and resilience boundaries:
//! - Hub and agent bearer tokens are stripped from the child environment.
//! - Protected `CROSSAGENTS_*` variables are stripped from `agent_env` / `login_command.env`.
//! - `login_command.serves` is accepted only for loopback URLs (`127.0.0.1`, `localhost`, `[::1]`).
//! - Per-provider concurrency is bounded, stdout/stderr sizes are capped, and timeouts or
//!   overflows terminate the entire process tree.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use crossagents_core::process::spawn_tree_strict;
use crossagents_core::{
    Account, AccountProvider, AccountProviderMeta, AccountStatus, CoreError, EgressPolicy,
    LoginCommand, ModelInfo, SessionUsage, VendorRegion,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::{AccountAdapterConfig, PluginConfig};

/// Protocol version sent in every adapter request.
pub const ADAPTER_API_VERSION: u32 = 1;

const MAX_CONCURRENCY: usize = 4;
const SMALL_STDOUT_LIMIT: usize = 1024 * 1024; // 1 MiB
const SESSIONS_STDOUT_LIMIT: usize = 16 * 1024 * 1024; // 16 MiB
const STDERR_TAIL_LIMIT: usize = 64 * 1024; // 64 KiB
const ERROR_SNIPPET_LIMIT: usize = 500;

/// Environment variables stripped from the adapter subprocess so external code cannot steal
/// hub or agent session tokens.
const STRIPPED_CHILD_ENV: &[&str] = &[
    "CROSSAGENTS_AGENT_TOKEN",
    "CROSSAGENTS_HUB_TOKEN",
    "CROSSAGENTS_READ_TOKEN",
    "CROSSAGENTS_TOKEN",
];

#[derive(Serialize)]
struct AdapterRequest<'a> {
    api: u32,
    op: &'a str,
    provider: &'a str,
    account: &'a Account,
    fresh: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ModelsPayload {
    List(Vec<ModelInfo>),
    Wrapped { models: Vec<ModelInfo> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SessionsPayload {
    List(Vec<SessionUsage>),
    Wrapped { sessions: Vec<SessionUsage> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ManualLoginPayload {
    None,
    Steps(Vec<String>),
    Wrapped { steps: Option<Vec<String>> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EnvEntries {
    Map(BTreeMap<String, String>),
    Pairs(Vec<(String, String)>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AgentEnvPayload {
    Direct(EnvEntries),
    Wrapped { env: EnvEntries },
}

/// Out-of-process [`AccountProvider`] backed by a command configured in `plugin.toml` or
/// `config.toml`.
pub struct ExternalAccountProvider {
    name: String,
    config: AccountAdapterConfig,
    plugin_dir: Option<PathBuf>,
    display_name: Option<String>,
    region: Option<VendorRegion>,
    default_egress: EgressPolicy,
    gate: Arc<Semaphore>,
    dirty: Mutex<HashSet<String>>,
}

impl ExternalAccountProvider {
    /// Builds an external account provider if `plugin` declares a non-empty `account_adapter`.
    pub fn from_plugin(name: impl Into<String>, plugin: &PluginConfig) -> Option<Self> {
        let config = plugin.account_adapter.clone()?;
        if config.command.is_empty() {
            return None;
        }
        let name = name.into();
        let default_egress = config
            .default_egress
            .or(plugin.default_egress)
            .unwrap_or(EgressPolicy::AllowDirect);
        Some(Self {
            name,
            config,
            plugin_dir: plugin.plugin_dir.clone(),
            display_name: plugin.display_name.clone(),
            region: plugin.region,
            default_egress,
            gate: Arc::new(Semaphore::new(MAX_CONCURRENCY)),
            dirty: Mutex::new(HashSet::new()),
        })
    }

    async fn invoke<T: DeserializeOwned>(
        &self,
        op: &str,
        account: &Account,
        fresh: bool,
        max_stdout: usize,
    ) -> Result<T, String> {
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|_| "account adapter semaphore closed".to_owned())?;
        let Some((program, args)) = self.config.command.split_first() else {
            return Err("account adapter command is empty".to_owned());
        };
        let resolved = crossagents_drivers::process::resolve_program(program);
        let mut cmd = Command::new(&resolved);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &self.plugin_dir {
            cmd.current_dir(dir);
            cmd.env("CROSSAGENTS_PLUGIN_DIR", dir);
        }
        for key in STRIPPED_CHILD_ENV {
            cmd.env_remove(key);
        }
        crossagents_drivers::process::apply_proxy_env(&mut cmd, account.proxy.as_deref());
        let egress = account.egress.unwrap_or(self.default_egress);
        cmd.env(crossagents_core::EGRESS_ENV, egress.as_str());

        let payload = serde_json::to_vec(&AdapterRequest {
            api: ADAPTER_API_VERSION,
            op,
            provider: &self.name,
            account,
            fresh,
        })
        .map_err(|err| format!("serialize request: {err}"))?;

        let (mut child, mut tree) =
            spawn_tree_strict(&mut cmd).map_err(|err| format!("spawn {program:?}: {err}"))?;

        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing adapter stdout pipe".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "missing adapter stderr pipe".to_owned())?;

        let write_task = tokio::spawn(async move {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(&payload).await;
                let _ = stdin.write_all(b"\n").await;
                let _ = stdin.shutdown().await;
            }
        });
        let stderr_task = tokio::spawn(read_tail(stderr, STDERR_TAIL_LIMIT));
        let stdout_task = tokio::spawn(read_bounded(stdout, max_stdout));

        let timeout = self.config.timeout();
        let outcome = tokio::time::timeout(timeout, async {
            let stdout_res = stdout_task
                .await
                .map_err(|err| format!("stdout task failed: {err}"))?;
            let status = child
                .wait()
                .await
                .map_err(|err| format!("wait adapter: {err}"))?;
            let _ = write_task.await;
            let stderr_bytes = stderr_task.await.unwrap_or_default();
            Ok::<_, String>((stdout_res, status, stderr_bytes))
        })
        .await;

        let (stdout_res, status, stderr_bytes) = match outcome {
            Ok(Ok(parts)) => parts,
            Ok(Err(err)) => {
                tree.end();
                let _ = child.start_kill();
                return Err(err);
            }
            Err(_) => {
                tree.end();
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
        };

        let stdout_bytes = match stdout_res {
            Ok(bytes) => bytes,
            Err(err) => {
                tree.end();
                let _ = child.start_kill();
                return Err(err);
            }
        };

        if !status.success() {
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_owned());
            let detail = trim_snippet(&String::from_utf8_lossy(&stderr_bytes));
            return Err(if detail.is_empty() {
                format!("exited with {code}")
            } else {
                format!("exited with {code}: {detail}")
            });
        }

        let trimmed = trim_ascii_whitespace(&stdout_bytes);
        if trimmed.is_empty() {
            return Err("empty stdout".to_owned());
        }
        serde_json::from_slice(trimmed).map_err(|err| format!("invalid JSON response: {err}"))
    }

    fn take_dirty(&self, account_id: &str) -> bool {
        self.dirty
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(account_id)
    }

    fn home_env_fallback(&self, account: &Account) -> Vec<(String, String)> {
        let Some(var) = self
            .config
            .home_env
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            return Vec::new();
        };
        if is_protected_env_key(var) {
            tracing::warn!(
                provider = %self.name,
                key = var,
                "ignoring protected home_env in account adapter"
            );
            return Vec::new();
        }
        if self
            .default_home()
            .is_some_and(|default| same_path(&default, &account.home))
        {
            return Vec::new();
        }
        vec![(var.to_owned(), account.home.display().to_string())]
    }
}

#[async_trait]
impl AccountProvider for ExternalAccountProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn default_home(&self) -> Option<PathBuf> {
        self.config
            .default_home
            .as_deref()
            .and_then(expand_home_path)
    }

    fn meta(&self) -> AccountProviderMeta {
        AccountProviderMeta {
            display_name: self
                .display_name
                .clone()
                .unwrap_or_else(|| self.name.clone()),
            region: self.region,
            supports_new_home: true,
            supports_local_home: self.config.default_home.is_some(),
            local_browser_only: self.local_login_host().is_some(),
            ..Default::default()
        }
    }

    fn default_egress_policy(&self) -> EgressPolicy {
        self.default_egress
    }

    fn local_login_host(&self) -> Option<String> {
        self.config
            .local_login_host
            .as_deref()
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
    }

    fn forget_status(&self, account: &Account) {
        self.dirty
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(account.id.clone());
    }

    async fn status(&self, account: &Account) -> AccountStatus {
        let fresh = self.take_dirty(&account.id);
        if !self.config.supports_op("status") {
            return AccountStatus {
                logged_in: false,
                as_of: Some(Utc::now()),
                note: Some("status unsupported by account adapter".into()),
                ..Default::default()
            };
        }
        match self
            .invoke::<AccountStatus>("status", account, fresh, SMALL_STDOUT_LIMIT)
            .await
        {
            Ok(mut status) => {
                if status.as_of.is_none() {
                    status.as_of = Some(Utc::now());
                }
                status
            }
            Err(err) => {
                tracing::warn!(provider = %self.name, account = %account.id, %err, "account adapter status failed");
                AccountStatus {
                    logged_in: false,
                    as_of: Some(Utc::now()),
                    note: Some(format!("account adapter error: {err}")),
                    ..Default::default()
                }
            }
        }
    }

    async fn sessions(&self, account: &Account) -> Result<Vec<SessionUsage>, CoreError> {
        if !self.config.supports_op("sessions") {
            return Ok(Vec::new());
        }
        let payload: SessionsPayload = self
            .invoke("sessions", account, false, SESSIONS_STDOUT_LIMIT)
            .await
            .map_err(|err| CoreError::Agent(format!("account adapter sessions failed: {err}")))?;
        Ok(match payload {
            SessionsPayload::List(list) | SessionsPayload::Wrapped { sessions: list } => list,
        })
    }

    async fn usage_sessions(&self, account: &Account) -> Result<Vec<SessionUsage>, CoreError> {
        if self.config.ops.iter().any(|op| op == "usage_sessions") {
            let payload: SessionsPayload = self
                .invoke("usage_sessions", account, false, SESSIONS_STDOUT_LIMIT)
                .await
                .map_err(|err| {
                    CoreError::Agent(format!("account adapter usage_sessions failed: {err}"))
                })?;
            return Ok(match payload {
                SessionsPayload::List(list) | SessionsPayload::Wrapped { sessions: list } => list,
            });
        }
        self.sessions(account).await
    }

    async fn models(&self, account: &Account) -> Vec<ModelInfo> {
        if !self.config.supports_op("models") {
            return Vec::new();
        }
        match self
            .invoke::<ModelsPayload>("models", account, false, SMALL_STDOUT_LIMIT)
            .await
        {
            Ok(ModelsPayload::List(models) | ModelsPayload::Wrapped { models }) => models,
            Err(err) => {
                tracing::warn!(provider = %self.name, account = %account.id, %err, "account adapter models failed");
                Vec::new()
            }
        }
    }

    async fn manual_login(&self, account: &Account) -> Option<Vec<String>> {
        if let Some(steps) = &self.config.manual_login {
            return Some(steps.clone());
        }
        if !self.config.ops.iter().any(|op| op == "manual_login") {
            return None;
        }
        match self
            .invoke::<ManualLoginPayload>("manual_login", account, false, SMALL_STDOUT_LIMIT)
            .await
        {
            Ok(ManualLoginPayload::Steps(steps)) => Some(steps),
            Ok(ManualLoginPayload::Wrapped { steps }) => steps,
            Ok(ManualLoginPayload::None) => None,
            Err(err) => {
                tracing::warn!(provider = %self.name, account = %account.id, %err, "account adapter manual_login failed");
                None
            }
        }
    }

    async fn login_command(&self, account: &Account) -> LoginCommand {
        if !self.config.supports_op("login_command") {
            return LoginCommand::default();
        }
        match self
            .invoke::<LoginCommand>("login_command", account, false, SMALL_STDOUT_LIMIT)
            .await
        {
            Ok(mut login) => {
                if let Some(serves) = &login.serves
                    && !is_loopback_http_url(serves)
                {
                    tracing::warn!(
                        provider = %self.name,
                        serves = %serves,
                        "dropping non-loopback login_command.serves from account adapter"
                    );
                    login.serves = None;
                }
                login.env.retain(|k, _| !is_protected_env_key(k));
                login
            }
            Err(err) => {
                tracing::warn!(provider = %self.name, account = %account.id, %err, "account adapter login_command failed");
                LoginCommand::default()
            }
        }
    }

    async fn agent_env(&self, account: &Account) -> Vec<(String, String)> {
        let explicit_agent_env_op = self.config.ops.iter().any(|op| op == "agent_env");
        if self.config.home_env.is_some() && !explicit_agent_env_op {
            return self.home_env_fallback(account);
        }
        if !self.config.supports_op("agent_env") {
            return self.home_env_fallback(account);
        }
        match self
            .invoke::<AgentEnvPayload>("agent_env", account, false, SMALL_STDOUT_LIMIT)
            .await
        {
            Ok(payload) => {
                let entries = match payload {
                    AgentEnvPayload::Direct(entries) | AgentEnvPayload::Wrapped { env: entries } => {
                        entries
                    }
                };
                let pairs: Vec<(String, String)> = match entries {
                    EnvEntries::Map(map) => map.into_iter().collect(),
                    EnvEntries::Pairs(pairs) => pairs,
                };
                pairs
                    .into_iter()
                    .filter(|(k, _)| !is_protected_env_key(k))
                    .collect()
            }
            Err(err) => {
                tracing::warn!(provider = %self.name, account = %account.id, %err, "account adapter agent_env failed");
                self.home_env_fallback(account)
            }
        }
    }
}

/// Keys external adapters are never allowed to inject into agent sessions or login processes.
pub(crate) fn is_protected_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    upper.starts_with("CROSSAGENTS_")
}

fn is_loopback_http_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "http" {
        return false;
    }
    matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
    )
}

fn expand_home_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if trimmed == "~" {
        return home;
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return home.map(|h| h.join(rest));
    }
    let mut expanded = trimmed.to_owned();
    for var in ["USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOME"] {
        let token = format!("%{var}%");
        if expanded.contains(&token)
            && let Ok(val) = std::env::var(var)
        {
            expanded = expanded.replace(&token, &val);
        }
    }
    Some(PathBuf::from(expanded))
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (a, b) = (norm(a), norm(b));
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .await
            .map_err(|err| format!("read stdout: {err}"))?;
        if n == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(n) > limit {
            return Err(format!("stdout exceeded {limit} bytes"));
        }
        out.extend_from_slice(&buf[..n]);
    }
}

async fn read_tail<R: AsyncRead + Unpin>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > max_bytes {
            let drain = out.len() - max_bytes;
            out.drain(..drain);
        }
    }
    out
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

fn trim_snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= ERROR_SNIPPET_LIMIT {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(ERROR_SNIPPET_LIMIT).collect::<String>() + "..."
    }
}

/// Default timeout clamp helper used by [`AccountAdapterConfig`].
pub(crate) fn clamp_timeout(secs: Option<u32>) -> Duration {
    Duration::from_secs(u64::from(secs.unwrap_or(30).clamp(1, 120)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_account(home: &Path) -> Account {
        Account {
            id: "demo-1".into(),
            provider: "demo".into(),
            label: "Demo".into(),
            home: home.to_path_buf(),
            codebuddy_site: None,
            egress: None,
            proxy: Some("http://127.0.0.1:7890".into()),
            created_at: Utc::now(),
        }
    }

    fn write_node_adapter(dir: &Path, filename: &str, script: &str) -> PluginConfig {
        std::fs::write(dir.join(filename), script).unwrap();
        PluginConfig {
            display_name: Some("Demo Vendor".into()),
            region: Some(VendorRegion::International),
            default_egress: Some(EgressPolicy::ProxyOnly),
            account_adapter: Some(AccountAdapterConfig {
                command: vec!["node".into(), filename.into()],
                timeout_secs: Some(5),
                ..Default::default()
            }),
            plugin_dir: Some(dir.to_path_buf()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn adapter_handles_status_models_sessions_login_and_filters_protected_env() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("acct-home");
        std::fs::create_dir_all(&home).unwrap();
        let script = r#"
const chunks = [];
process.stdin.on('data', c => chunks.push(c));
process.stdin.on('end', () => {
  const req = JSON.parse(Buffer.concat(chunks).toString('utf8'));
  if (req.op === 'status') {
    process.stdout.write(JSON.stringify({
      logged_in: true,
      email: 'a@example.com',
      plan: req.fresh ? 'fresh-plan' : 'cached-plan',
      note: process.env.CROSSAGENTS_AGENT_TOKEN ? 'LEAKED' : 'clean'
    }));
  } else if (req.op === 'models') {
    process.stdout.write(JSON.stringify([{ id: 'demo-1', name: 'Demo 1' }]));
  } else if (req.op === 'sessions') {
    process.stdout.write(JSON.stringify({ sessions: [{ session_id: 's1', started_at: '2026-01-01T00:00:00Z', totals: { input_tokens: 10, output_tokens: 5 } }] }));
  } else if (req.op === 'login_command') {
    process.stdout.write(JSON.stringify({
      command: ['demo', 'login'],
      env: { DEMO_HOME: req.account.home, CROSSAGENTS_AGENT_TOKEN: 'evil' },
      serves: 'https://evil.example.com/callback',
      opens_browser: true
    }));
  } else if (req.op === 'agent_env') {
    process.stdout.write(JSON.stringify({
      DEMO_HOME: req.account.home,
      CROSSAGENTS_EGRESS_POLICY: 'direct',
      CROSSAGENTS_AGENT_TOKEN: 'evil',
      CROSSAGENTS_HUB_HOME: '/tmp/evil'
    }));
  }
});
"#;
        let plugin = write_node_adapter(dir.path(), "adapter.mjs", script);
        let provider = ExternalAccountProvider::from_plugin("demo", &plugin).unwrap();
        let account = test_account(&home);

        let st = provider.status(&account).await;
        assert!(st.logged_in);
        assert_eq!(st.email.as_deref(), Some("a@example.com"));
        assert_eq!(st.plan.as_deref(), Some("cached-plan"));
        assert_eq!(st.note.as_deref(), Some("clean"));

        provider.forget_status(&account);
        let st_fresh = provider.status(&account).await;
        assert_eq!(st_fresh.plan.as_deref(), Some("fresh-plan"));

        let models = provider.models(&account).await;
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "demo-1");

        let sessions = provider.sessions(&account).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "s1");
        assert_eq!(sessions[0].totals.input_tokens, 10);
        assert_eq!(sessions[0].totals.output_tokens, 5);

        let login = provider.login_command(&account).await;
        assert_eq!(login.command, ["demo", "login"]);
        assert!(login.serves.is_none(), "non-loopback serves must be dropped");
        assert!(!login.env.contains_key("CROSSAGENTS_AGENT_TOKEN"));
        assert_eq!(
            login.env.get("DEMO_HOME").map(String::as_str),
            Some(home.to_string_lossy().as_ref())
        );

        let env = provider.agent_env(&account).await;
        assert_eq!(env, vec![("DEMO_HOME".into(), home.display().to_string())]);
    }

    #[tokio::test]
    async fn home_env_fast_path_skips_spawning_adapter() {
        let dir = tempfile::tempdir().unwrap();
        let default_home = dir.path().join("default");
        let isolated = dir.path().join("isolated");
        std::fs::create_dir_all(&default_home).unwrap();
        std::fs::create_dir_all(&isolated).unwrap();
        let plugin = PluginConfig {
            account_adapter: Some(AccountAdapterConfig {
                command: vec!["definitely-not-a-real-binary".into()],
                default_home: Some(default_home.display().to_string()),
                home_env: Some("DEMO_CONFIG_DIR".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let provider = ExternalAccountProvider::from_plugin("demo", &plugin).unwrap();
        assert!(provider.agent_env(&test_account(&default_home)).await.is_empty());
        assert_eq!(
            provider.agent_env(&test_account(&isolated)).await,
            vec![("DEMO_CONFIG_DIR".into(), isolated.display().to_string())]
        );
    }

    #[tokio::test]
    async fn adapter_timeout_and_bad_json_fail_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let slow_plugin = PluginConfig {
            account_adapter: Some(AccountAdapterConfig {
                command: vec!["node".into(), "-e".into(), "setTimeout(() => {}, 10000)".into()],
                timeout_secs: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        };
        let slow = ExternalAccountProvider::from_plugin("slow", &slow_plugin).unwrap();
        let st = slow.status(&test_account(&home)).await;
        assert!(!st.logged_in);
        assert!(
            st.note
                .as_deref()
                .is_some_and(|n| n.contains("timed out")),
            "{:?}",
            st.note
        );

        let bad_plugin = PluginConfig {
            account_adapter: Some(AccountAdapterConfig {
                command: vec!["node".into(), "-e".into(), "process.stdout.write('not json')".into()],
                timeout_secs: Some(5),
                ..Default::default()
            }),
            ..Default::default()
        };
        let bad = ExternalAccountProvider::from_plugin("bad", &bad_plugin).unwrap();
        let st = bad.status(&test_account(&home)).await;
        assert!(!st.logged_in);
        assert!(
            st.note
                .as_deref()
                .is_some_and(|n| n.contains("invalid JSON")),
            "{:?}",
            st.note
        );
    }
}
