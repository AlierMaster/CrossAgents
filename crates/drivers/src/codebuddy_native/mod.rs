//! `codebuddy-native`: WorkBuddy's CodeBuddy CLI over its stream-json control protocol
//! (docs/DESIGN.md §9).
//!
//! CodeBuddy Code is a fork of Claude Code and keeps its control protocol: `control_request`
//! / `control_response`, `can_use_tool` permission requests, `--resume`, `--fork-session`,
//! `--mcp-config`, `--permission-mode`. Sessions therefore run on [`crate::stream_json`]'s
//! implementation; what this module adds is the program to launch, environment isolation,
//! and the models it accepts.
//!
//! It needs the standalone CLI (`npm install -g @tencent-ai/codebuddy-code`), signed in once
//! with `/login` or given `CODEBUDDY_API_KEY`. The copy inside WorkBuddy is not used: it is a
//! build without the interactive CLI or `/login`, and it only gets credentials from the
//! WorkBuddy app that launches it, so started on its own it waits forever without a word.
//! A standalone CLI that is not signed in ends the turn at once with "Authentication
//! required", which the session reports as the turn's error.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossagents_core::{
    Capabilities, CliStatus, CoreError, Driver, DriverKind, DriverSession, EgressPolicy,
    RateLimits, SessionSpec, TerminalResumeSpec,
};
use serde_json::{Value, json};

use crate::locate::Cli;
use crate::process::{check_proxy, system_proxy_env, without_internal_env};
use crate::stream_json::wire::{
    self, EffortControl, Start, StreamJsonDialect, UsageAccounting,
};
use crate::stream_json::{ENTRYPOINT, StreamJsonDriver, StreamJsonHooks};

/// How long [`probe`] waits for the CLI to answer `initialize`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// `CODEBUDDY_*` variables a session keeps when started from inside another CodeBuddy or
/// WorkBuddy session: the ones that say how to sign in.
const CODEBUDDY_KEPT_ENV: [&str; 3] = [
    "CODEBUDDY_API_KEY",
    "CODEBUDDY_AUTH_TOKEN",
    "CODEBUDDY_INTERNET_ENVIRONMENT",
];

/// Whether an inherited variable is withheld from a CodeBuddy child process.
pub fn withholds(key: &str) -> bool {
    key.to_ascii_uppercase().starts_with("CODEBUDDY_")
        && !CODEBUDDY_KEPT_ENV
            .iter()
            .any(|kept| kept.eq_ignore_ascii_case(key))
}

/// The API host CodeBuddy reaches through the proxy.
pub fn api_host(env: &[(String, String)]) -> String {
    if let Some(host) = wire::base_url_host(env) {
        return host;
    }
    let region = env
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case("CODEBUDDY_INTERNET_ENVIRONMENT"))
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var("CODEBUDDY_INTERNET_ENVIRONMENT").ok());
    if region.as_deref() == Some("internal") {
        "www.workbuddy.cn".to_owned()
    } else {
        "www.codebuddy.ai".to_owned()
    }
}

struct CodebuddyHooks;

impl StreamJsonHooks for CodebuddyHooks {
    fn driver_kind(&self) -> DriverKind {
        DriverKind::CODEBUDDY_NATIVE
    }

    fn program(&self) -> &'static str {
        "codebuddy"
    }

    fn dialect(&self) -> StreamJsonDialect {
        StreamJsonDialect {
            pass_verbose: true,
            strict_mcp_config: false,
            permission_prompt_tool_stdio: false,
            replay_user_messages: false,
            effort_flag: "--effort",
            snake_case_permission_mode: false,
            effort_control: EffortControl::SetConfigReasoningEffort,
            include_allowed_bool_in_permission_response: true,
            usage_accounting: UsageAccounting::InclusiveCumulative,
            emit_rate_limit_events: true,
        }
    }

    fn replays_on_resume(&self) -> bool {
        true
    }

    fn terminal_resume_spec(&self, _env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        Some(TerminalResumeSpec {
            args: vec!["--resume".into()],
            config_dir_env: Some("CODEBUDDY_CONFIG_DIR".into()),
            default_config_subdir: Some(".codebuddy".into()),
            inherit_system_proxy: true,
            session_file_cwd_scoped: true,
            ..TerminalResumeSpec::default()
        })
    }

    fn default_session_env(&self) -> Vec<(String, String)> {
        vec![
            (
                "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".to_owned(),
                "1".to_owned(),
            ),
            ("CLAUDE_CODE_ENTRYPOINT".to_owned(), ENTRYPOINT.to_owned()),
        ]
    }

    fn api_host(&self, env: &[(String, String)]) -> String {
        api_host(env)
    }

    fn prepare_env(&self, env: &mut Vec<(String, String)>) -> Vec<String> {
        prepare_env(env)
    }

    fn adopt_transcript(&self, from: &str, cwd: &Path, env: &[(String, String)]) {
        adopt_transcript(from, cwd, env);
    }

    fn fork_start(
        &self,
        from: &str,
        id: &str,
        at: Option<&str>,
        cwd: &Path,
        env: &[(String, String)],
    ) -> Result<Start, CoreError> {
        // CodeBuddy's `--fork-session` ignores `--session-id` and names the fork itself,
        // so the fork is written here, under our id, and resumed.
        fork_transcript(from, id, at, cwd, env)?;
        Ok(Start::Resume(id.to_owned()))
    }

    fn usage_request(&self) -> Option<Value> {
        Some(json!({ "subtype": "get_usage", "skip_behaviors": true }))
    }

    fn parse_usage_limits(&self, value: &Value) -> Option<RateLimits> {
        wire::usage_limits(value)
    }
}

/// The `codebuddy-native` driver for one Profile.
pub struct CodebuddyNativeDriver {
    inner: StreamJsonDriver,
    /// What to say when a session is asked of a CLI this machine does not have.
    missing: Option<String>,
}

impl CodebuddyNativeDriver {
    /// `cli` is the description's CLI: `CODEBUDDY_CLI` when it is set, else `codebuddy` on
    /// `PATH` (run through `node` when npm installed it as a `.cmd` wrapper). The
    /// stream-json arguments are added to it. Where it is is found per session, not here.
    pub fn new(name: impl Into<String>, cli: Cli, models: Vec<String>) -> Self {
        let name = name.into();
        let missing = cli.missing_message(&name);
        Self {
            inner: StreamJsonDriver::new(name, cli, models, Arc::new(CodebuddyHooks)),
            missing,
        }
    }

    /// Overrides the default API host checked against proxies (e.g. from `plugin.toml`).
    pub fn with_api_host(mut self, api_host: Option<String>) -> Self {
        self.inner = self.inner.with_api_host(api_host);
        self
    }

    /// Refuses a session no CLI can run, saying what to install, instead of failing to
    /// spawn `codebuddy`. Asked per session: the CLI may have been installed (or removed)
    /// since the hub started.
    fn check(&self, spec: &SessionSpec) -> Result<(), CoreError> {
        if spec.command.is_none() && !self.inner.installed() {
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
impl Driver for CodebuddyNativeDriver {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn kind(&self) -> DriverKind {
        DriverKind::CODEBUDDY_NATIVE
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn models(&self) -> Vec<String> {
        self.inner.models()
    }

    fn model_efforts(&self, model: &str) -> Option<Vec<String>> {
        default_codebuddy_home()
            .and_then(|home| cached_model_efforts(&home, None).remove(model))
    }

    fn installed(&self) -> bool {
        self.inner.installed()
    }

    async fn cli_status(&self) -> Option<CliStatus> {
        Some(self.inner.status().await)
    }

    fn terminal_resume_spec(&self, env: &[(String, String)]) -> Option<TerminalResumeSpec> {
        self.inner.terminal_resume_spec(env)
    }

    /// Asked at hub startup, in the background: `/v1/plugins` never waits for it.
    async fn probe_cli(&self) {
        self.inner.probe_cli().await;
    }

    /// The wrapper must forward every default-implemented method too, or takeover, refresh
    /// and the lookup report silently stop working for CodeBuddy (docs/DESIGN.md §9.1).
    fn refresh_cli(&self) {
        self.inner.refresh_cli();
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
        self.inner.adopt(session_id, turn_running, spec).await
    }
}

/// `$CODEBUDDY_CONFIG_DIR`, else `~/.codebuddy`.
fn default_codebuddy_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CODEBUDDY_CONFIG_DIR") {
        return Some(PathBuf::from(home));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(".codebuddy"))
}

/// Reasoning effort levels from one CodeBuddy cached model object (`reasoning.supportedEfforts`,
/// or `supportsReasoning: false` → empty). `None` when absent so the plugin's default list applies.
pub fn parse_model_efforts(entry: &Value) -> Option<Vec<String>> {
    if let Some(arr) = entry
        .pointer("/reasoning/supportedEfforts")
        .and_then(Value::as_array)
    {
        let mut levels = Vec::new();
        for item in arr {
            if let Some(effort) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let effort = effort.to_ascii_lowercase();
                if !levels.contains(&effort) {
                    levels.push(effort);
                }
            }
        }
        return Some(levels);
    }
    if entry.get("supportsReasoning").and_then(Value::as_bool) == Some(false) {
        return Some(Vec::new());
    }
    None
}

/// Per-model effort levels from CodeBuddy's `local_storage/` cache under `home`.
/// When `uid` is given, only entries for that user are read; otherwise every cached
/// model list is scanned.
pub fn cached_model_efforts(
    home: &Path,
    uid: Option<&str>,
) -> std::collections::HashMap<String, Vec<String>> {
    let mut out = std::collections::HashMap::new();
    let Ok(files) = std::fs::read_dir(home.join("local_storage")) else {
        return out;
    };
    for file in files.flatten() {
        let Ok(text) = std::fs::read_to_string(file.path()) else {
            continue;
        };
        let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let models = entries
            .iter()
            .filter(|e| uid.is_none_or(|u| e.get("userId").and_then(Value::as_str) == Some(u)))
            .filter_map(|e| e.pointer("/data/models")?.as_array())
            .flatten();
        for model in models {
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            if let Some(efforts) = parse_model_efforts(model) {
                out.insert(id.to_owned(), efforts);
            }
        }
    }
    out
}

/// Makes session `session_id` resumable from `cwd`. CodeBuddy keeps each session under
/// `projects/<cwd as a folder name>/` of its home and looks only in the folder of the
/// directory it runs in, so resuming or forking into another working directory (a fork
/// gets its own worktree) answers "No conversation found". The transcript is copied there
/// from wherever it is; a session already there is left alone. `env` is the session's
/// own, which may move the home.
pub(crate) fn adopt_transcript(session_id: &str, cwd: &Path, env: &[(String, String)]) {
    let Some(projects) = home(env).map(|home| home.join("projects")) else {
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
            "cannot copy CodeBuddy session {session_id} to {}: {err}",
            target.display()
        );
    }
}

/// Writes session `from`, up to and including its message `at` (all of it without one), as
/// session `id` in `cwd`'s folder, ready to be resumed: a fork made by hand, since the
/// CLI's own `--fork-session` names the fork itself.
pub(crate) fn fork_transcript(
    from: &str,
    id: &str,
    at: Option<&str>,
    cwd: &Path,
    env: &[(String, String)],
) -> Result<(), CoreError> {
    let projects = home(env)
        .map(|home| home.join("projects"))
        .ok_or_else(|| CoreError::Agent("cannot find CodeBuddy's home".into()))?;
    let source = find_transcript(&projects, from).ok_or_else(|| CoreError::NotFound {
        kind: "codebuddy session",
        id: from.to_owned(),
    })?;
    let text = std::fs::read_to_string(&source)
        .map_err(|e| CoreError::Agent(format!("cannot read {}: {e}", source.display())))?;
    let mut lines = Vec::new();
    let mut found = at.is_none();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
            lines.push(line.to_owned());
            continue;
        };
        if entry.get("sessionId").and_then(Value::as_str) == Some(from) {
            entry["sessionId"] = id.into();
        }
        lines.push(entry.to_string());
        if at.is_some() && entry.get("id").and_then(Value::as_str) == at {
            found = true;
            break;
        }
    }
    if !found {
        return Err(CoreError::NotFound {
            kind: "message",
            id: at.unwrap_or_default().to_owned(),
        });
    }
    let target = projects
        .join(project_folder(cwd))
        .join(format!("{id}.jsonl"));
    target
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&target, lines.join("\n") + "\n"))
        .map_err(|e| CoreError::Agent(format!("cannot write {}: {e}", target.display())))
}

/// `<projects>/<any folder>/<session_id>.jsonl`.
fn find_transcript(projects: &Path, session_id: &str) -> Option<PathBuf> {
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

/// CodeBuddy's home for a session with environment `env`: its `CODEBUDDY_CONFIG_DIR`, else
/// [`default_home`] (of its user's home, when `env` moves that). An inherited
/// `CODEBUDDY_CONFIG_DIR` does not count: sessions are started without it.
fn home(env: &[(String, String)]) -> Option<PathBuf> {
    let set = |key: &str| {
        env.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| PathBuf::from(v))
            .filter(|v| !v.as_os_str().is_empty())
    };
    if let Some(dir) = set("CODEBUDDY_CONFIG_DIR") {
        return Some(dir);
    }
    match set(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        Some(user) => Some(user.join(".codebuddy")),
        None => default_home(),
    }
}

/// `.codebuddy` in the user's home: where the CLI keeps its settings and transcripts when
/// nothing moves it.
pub fn default_home() -> Option<PathBuf> {
    let user = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(user).join(".codebuddy"))
}

/// The inherited variables a CodeBuddy process is started without (see [`withholds`]), for
/// processes this module does not start itself.
pub fn withheld_env() -> Vec<String> {
    std::env::vars_os()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .filter(|key| withholds(key))
        .collect()
}

/// Prepare a CodeBuddy child's environment. Empty auth overrides mean "use this
/// profile's saved login", but the CLI treats even an empty AUTH_TOKEN as an
/// explicit credential. Remove those variables, including inherited values,
/// rather than passing empty strings. Nonempty credentials remain supported.
pub fn prepare_env(env: &mut Vec<(String, String)>) -> Vec<String> {
    let mut remove = withheld_env();
    env.retain(|(key, value)| {
        let empty_auth = value.is_empty()
            && ["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"]
                .iter()
                .any(|auth| key.eq_ignore_ascii_case(auth));
        if empty_auth {
            remove.push(key.clone());
        }
        !empty_auth
    });
    remove
}

/// The arguments that make the CLI serve its web UI on `port` of this machine without a
/// password. The UI carries the login (the CLI itself logs in only inside its TUI).
pub fn serve_args(port: u16) -> Vec<String> {
    vec![
        "--serve".into(),
        "--port".into(),
        port.to_string(),
        "--auth".into(),
        "none".into(),
    ]
}

/// Asks the CLI who is signed in, without starting a session: its `initialize` answer,
/// which carries `account` (null when signed out) and `models`. `command` launches the CLI;
/// `env` is added to what it inherits, of which the enclosing session's `CODEBUDDY_*` is
/// withheld as for sessions.
pub async fn probe(command: &[String], env: &[(String, String)]) -> Result<Value, CoreError> {
    let (program, extra) = command
        .split_first()
        .ok_or_else(|| CoreError::Agent("empty codebuddy launch command".into()))?;
    // The CLI cannot answer `initialize` without reaching its API through the proxy.
    let host = api_host(env);
    // The hub passes the account's policy in `env`; a CodeBuddy login is domestic and keeps
    // the direct fallback unless the account says otherwise (docs/ACCOUNT-RISK.md).
    let egress = EgressPolicy::from_env(env)
        .unwrap_or_else(|| EgressPolicy::default_for_provider("codebuddy"));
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
            "--verbose",
            "--strict-mcp-config",
        ]
        .map(String::from),
    );
    let mut answers = crate::stream_json::probe_control(
        Path::new(program),
        &args,
        process_env,
        env_remove,
        &[("init", json!({ "subtype": "initialize" }))],
        PROBE_TIMEOUT,
        "codebuddy",
    )
    .await?;
    Ok(answers.pop().unwrap_or(Value::Null))
}

/// The folder CodeBuddy files a working directory's sessions under: the path with its
/// separators as `-`, the drive letter in lower case and its colon dropped
/// (`C:\Users\me\repo` → `c-Users-me-repo`).
fn project_folder(cwd: &Path) -> String {
    let path = cwd.display().to_string();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let mut chars = path.chars();
    let (first, second) = (chars.next(), chars.next());
    let path = match (first, second) {
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic() => {
            format!("{}{}", drive.to_ascii_lowercase(), chars.as_str())
        }
        _ => path.to_owned(),
    };
    path.replace(['\\', '/'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_auth_overrides_remove_credentials_instead_of_setting_empty_values() {
        let mut env = vec![
            ("CODEBUDDY_API_KEY".into(), String::new()),
            ("codebuddy_auth_token".into(), String::new()),
            ("CODEBUDDY_CONFIG_DIR".into(), "/private/login".into()),
            ("OTHER_EMPTY".into(), String::new()),
        ];
        let remove = prepare_env(&mut env);
        let mut command = std::process::Command::new("unused");
        // Simulate credentials inherited from the parent without mutating this
        // test process's environment (other account tests run concurrently).
        command.env("CODEBUDDY_API_KEY", "parent-key");
        command.env("codebuddy_auth_token", "parent-token");
        for key in remove {
            command.env_remove(key);
        }
        command.envs(env);
        let overrides: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        for key in ["CODEBUDDY_API_KEY", "codebuddy_auth_token"] {
            assert_eq!(overrides.get(std::ffi::OsStr::new(key)), Some(&None));
        }
        assert_eq!(
            overrides[std::ffi::OsStr::new("CODEBUDDY_CONFIG_DIR")],
            Some(std::ffi::OsStr::new("/private/login"))
        );
        assert_eq!(
            overrides[std::ffi::OsStr::new("OTHER_EMPTY")],
            Some(std::ffi::OsStr::new(""))
        );
    }

    #[test]
    fn explicit_and_default_api_logins_are_preserved() {
        let mut env = vec![
            ("CODEBUDDY_API_KEY".into(), "explicit-key".into()),
            ("CODEBUDDY_AUTH_TOKEN".into(), "explicit-token".into()),
        ];
        let original = env.clone();
        let remove = prepare_env(&mut env);
        assert_eq!(env, original);
        for key in ["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"] {
            assert!(
                !remove
                    .iter()
                    .any(|removed| removed.eq_ignore_ascii_case(key))
            );
        }
        // No account overrides: the machine's normal API login is inherited.
        let remove = prepare_env(&mut Vec::new());
        for key in ["CODEBUDDY_API_KEY", "CODEBUDDY_AUTH_TOKEN"] {
            assert!(
                !remove
                    .iter()
                    .any(|removed| removed.eq_ignore_ascii_case(key))
            );
        }
    }

    #[test]
    fn runs_on_the_codebuddy_driver_and_has_a_command() {
        let configured = CodebuddyNativeDriver::new(
            "codebuddy",
            Cli::at(vec!["my-cbc".into()]),
            vec!["hy3".into()],
        );
        assert_eq!(configured.kind(), DriverKind::CODEBUDDY_NATIVE);
        assert_eq!(configured.name(), "codebuddy");
        assert_eq!(configured.models(), ["hy3"]);
        assert!(configured.missing.is_none());
    }

    #[test]
    fn cached_model_efforts_reads_per_model_supported_efforts() {
        let home = tempfile::tempdir().unwrap();
        let ls = home.path().join("local_storage");
        std::fs::create_dir_all(&ls).unwrap();
        let payload = serde_json::json!([
            {
                "userId": "u1",
                "data": {
                    "models": [
                        { "id": "deepseek-v4.1-flash", "supportsReasoning": true, "reasoning": { "supportedEfforts": ["low", "high", "max"] } },
                        { "id": "hy4std", "supportsReasoning": true, "reasoning": { "supportedEfforts": ["high"] } },
                        { "id": "gpt-6.1-sol", "supportsReasoning": true, "reasoning": { "supportedEfforts": ["low", "medium", "high", "xhigh"] } },
                        { "id": "plain-chat", "supportsReasoning": false },
                        { "id": "legacy", "supportsReasoning": true, "reasoning": { "effort": "high" } }
                    ]
                }
            },
            {
                "userId": "u2",
                "data": {
                    "models": [
                        { "id": "other-only", "reasoning": { "supportedEfforts": ["low"] } }
                    ]
                }
            }
        ]);
        std::fs::write(ls.join("entry_test.info"), payload.to_string()).unwrap();

        let u1 = cached_model_efforts(home.path(), Some("u1"));
        assert_eq!(
            u1.get("deepseek-v4.1-flash"),
            Some(&vec!["low".into(), "high".into(), "max".into()])
        );
        assert_eq!(u1.get("hy4std"), Some(&vec!["high".into()]));
        assert_eq!(
            u1.get("gpt-6.1-sol"),
            Some(&vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()])
        );
        assert_eq!(u1.get("plain-chat"), Some(&Vec::new()));
        assert_eq!(u1.get("legacy"), None);
        assert_eq!(u1.get("other-only"), None);

        let all = cached_model_efforts(home.path(), None);
        assert_eq!(all.get("other-only"), Some(&vec!["low".into()]));
    }

    /// A session asked of a CLI this machine does not have says what the description says:
    /// what to install, how to sign in, and why not WorkBuddy's copy.
    #[test]
    fn a_missing_cli_says_how_to_install_itself() {
        let install: crate::locate::Install = toml::from_str(
            r#"
            label = "CodeBuddy"
            hint = "npm install -g @tencent-ai/codebuddy-code"
            login = "then sign in once with `codebuddy` and `/login` (or set CODEBUDDY_API_KEY)"
            notes = "The copy inside WorkBuddy cannot run outside the WorkBuddy app."
            "#,
        )
        .unwrap();
        let locator: crate::locate::Locator =
            toml::from_str(r#"commands = ["crossagents-no-such-codebuddy"]"#).unwrap();
        let driver = CodebuddyNativeDriver::new(
            "codebuddy",
            Cli::new(Vec::new(), locator, install),
            Vec::new(),
        );
        assert!(!driver.installed());
        assert_eq!(
            driver.missing.as_deref(),
            Some(
                "the CodeBuddy CLI is not installed: run `npm install -g @tencent-ai/codebuddy-code`, \
                 then sign in once with `codebuddy` and `/login` (or set CODEBUDDY_API_KEY). \
                 The copy inside WorkBuddy cannot run outside the WorkBuddy app."
            )
        );
    }

    #[test]
    fn project_folders_are_named_as_codebuddy_names_them() {
        // As found under ~/.codebuddy/projects.
        assert_eq!(
            project_folder(Path::new(r"C:\Users\Link\AppData\Local\Temp\.tmpHvXO7x")),
            "c-Users-Link-AppData-Local-Temp-.tmpHvXO7x"
        );
        assert_eq!(
            project_folder(Path::new(r"\\?\C:\Users\Link\Temp\cbc a.b_c~é")),
            "c-Users-Link-Temp-cbc a.b_c~é"
        );
    }

    #[test]
    fn a_session_is_copied_to_the_folder_of_its_new_directory() {
        let home = tempfile::tempdir().unwrap();
        let env = [(
            "CODEBUDDY_CONFIG_DIR".to_owned(),
            home.path().display().to_string(),
        )];
        let old = home.path().join("projects").join("c-old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("s1.jsonl"), "{}\n").unwrap();
        let cwd = Path::new(r"C:\work\fork");
        adopt_transcript("s1", cwd, &env);
        let adopted = home.path().join("projects").join(project_folder(cwd));
        assert_eq!(
            std::fs::read_to_string(adopted.join("s1.jsonl")).unwrap(),
            "{}\n"
        );
        // An unknown session is nobody's business.
        adopt_transcript("s2", cwd, &env);
        assert!(!adopted.join("s2.jsonl").exists());
    }

    #[test]
    fn a_fork_is_the_transcript_up_to_its_message_under_the_new_id() {
        let home = tempfile::tempdir().unwrap();
        let env = [(
            "CODEBUDDY_CONFIG_DIR".to_owned(),
            home.path().display().to_string(),
        )];
        let old = home.path().join("projects").join("c-old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(
            old.join("s1.jsonl"),
            [
                r#"{"id":"u1","sessionId":"s1","role":"user"}"#,
                r#"{"type":"file-history-snapshot"}"#,
                r#"{"id":"a1","sessionId":"s1","role":"assistant"}"#,
                r#"{"id":"u2","sessionId":"s1","role":"user"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        let cwd = Path::new(r"C:\work\fork");
        fork_transcript("s1", "f1", Some("a1"), cwd, &env).unwrap();
        let fork = std::fs::read_to_string(
            home.path()
                .join("projects")
                .join(project_folder(cwd))
                .join("f1.jsonl"),
        )
        .unwrap();
        let ids: Vec<Value> = fork
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[2]["id"], "a1");
        assert!(
            ids.iter()
                .all(|l| l.get("sessionId").is_none() || l["sessionId"] == "f1")
        );
        assert!(matches!(
            fork_transcript("s1", "f2", Some("nope"), cwd, &env),
            Err(CoreError::NotFound { .. })
        ));
    }

    #[test]
    fn codebuddy_withholds_enclosing_session_and_selects_site_api_host() {
        for key in [
            "CODEBUDDY_MCP_CONFIG",
            "CODEBUDDY_SESSION_ID",
            "CODEBUDDY_HOST",
            "CODEBUDDY_SERVICE_PROXY_URL",
            "codebuddy_force_lite_wb_bundle",
        ] {
            assert!(withholds(key), "{key}");
        }
        for key in [
            "CODEBUDDY_API_KEY",
            "CODEBUDDY_INTERNET_ENVIRONMENT",
            "HTTPS_PROXY",
        ] {
            assert!(!withholds(key), "{key}");
        }
        for (region, host) in [
            ("internal", "www.workbuddy.cn"),
            ("external", "www.codebuddy.ai"),
            ("", "www.codebuddy.ai"),
        ] {
            let env = vec![
                ("ANTHROPIC_BASE_URL".into(), String::new()),
                ("CODEBUDDY_INTERNET_ENVIRONMENT".into(), region.into()),
            ];
            assert_eq!(api_host(&env), host);
        }
    }
}
