//! Qoder CLI accounts: one config directory per login (`QODER_CONFIG_DIR`; the default is
//! `~/.qoder`). Login state, email and plan come from `qodercli status -o json`; available
//! models from `qodercli --list-models`; live quota from `get_usage_info` over stream-json;
//! token usage from session transcripts under `projects/*/*.jsonl`. Login runs `qodercli login`
//! with `NO_BROWSER=1`, which prints the browser OAuth URL to stdout and waits until auth
//! finishes.
//!
//! Qoder CN has no such quota channel: its CLI dropped the stream-json control mode and ACP
//! carries no account method. Its quota is read from the account API instead, with a personal
//! access token the user pastes once. The gateway refuses that token as it stands, so it is
//! exchanged for the short-lived session token the CLI itself uses (see
//! [`QoderAccounts::cn_quota`]).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use crossagents_core::{
    Account, AccountCreateInput, AccountProvider, AccountProviderMeta, AccountStatus, Agent,
    CoreError, DataSource, LoginCommand, ModelInfo, RequestUsage, SessionUsage, TokenTotals,
    VendorRegion, mask_email,
};
use crossagents_drivers::locate::Cli;
use crossagents_drivers::process::system_proxy_env;
use crossagents_drivers::qoder_native::{self, QoderRegion};
use serde_json::Value;

/// Live status and quota are asked at most once a minute per account.
const LIVE_TTL: Duration = Duration::from_secs(60);

/// Qoder CN's account API: the same host the CLI talks to for `account.getQuotaUsage`.
const CN_ORIGIN: &str = "https://gateway.qoder.com.cn";
const CN_QUOTA_PATH: &str = "/api/v2/quota/usage";
const CN_PLAN_PATH: &str = "/api/v2/user/plan";
/// The gateway answers a personal access token with `token is not active`: it takes the session
/// token its CLI exchanges the pasted token for, and nothing else.
const CN_JOB_TOKEN_PATH: &str = "/api/v1/jobToken/exchange";
const CN_JOB_TOKEN_REFRESH_PATH: &str = "/api/v1/jobToken/refresh";
const CN_TIMEOUT: Duration = Duration::from_secs(15);
/// A session token is renewed this many seconds before it expires.
const CN_TOKEN_MARGIN_SECS: i64 = 60;

/// Where a pasted token is kept: in the account's own home, so it never reaches the account
/// record, an API response or an event.
fn token_path(home: &Path) -> PathBuf {
    home.join(".crossagents-pat")
}

fn read_token(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(token_path(home)).ok()?;
    let token = text.lines().next()?.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn write_token(home: &Path, token: &str) -> Result<(), CoreError> {
    let path = token_path(home);
    std::fs::create_dir_all(home)
        .and_then(|()| std::fs::write(&path, token))
        .map_err(|e| CoreError::Storage(format!("cannot write {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn remove_token(home: &Path) -> Result<(), CoreError> {
    let path = token_path(home);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(CoreError::Storage(format!(
            "cannot remove {}: {e}",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// Why a call to Qoder CN's account API failed. A rejected token is told apart from the rest so
/// the caller can exchange the pasted token again instead of reporting the failure.
#[derive(Debug)]
enum CnError {
    Unauthorized,
    Other(String),
}

impl std::fmt::Display for CnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("the session token was rejected"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

/// One call against Qoder CN's account API. The gateway answers JSON for failures too, so a
/// body that is not JSON on a successful call means the payload was encrypted for the CLI's
/// own decoder.
async fn cn_call(
    method: reqwest::Method,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    proxy: Option<&str>,
) -> Result<Value, CnError> {
    let mut builder = reqwest::Client::builder()
        .timeout(CN_TIMEOUT)
        .user_agent(concat!("CrossAgents/", env!("CARGO_PKG_VERSION")));
    match proxy.map(str::trim).filter(|p| !p.is_empty()) {
        Some("direct") => builder = builder.no_proxy(),
        Some(url) => {
            let proxy =
                reqwest::Proxy::all(url).map_err(|e| CnError::Other(e.without_url().to_string()))?;
            builder = builder.proxy(proxy);
        }
        None => {}
    }
    let http = builder.build().map_err(|e| CnError::Other(e.to_string()))?;
    let mut request = http
        .request(method, format!("{CN_ORIGIN}{path}"))
        .header("Accept", "application/json");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .map_err(|e| CnError::Other(e.without_url().to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| CnError::Other(e.without_url().to_string()))?;
    let body: Value = serde_json::from_str(&text).map_err(|_| {
        CnError::Other(if status.is_success() {
            "the answer is not readable JSON (the gateway encrypts it for the CLI)".to_owned()
        } else {
            format!(
                "HTTP {} {}",
                status.as_u16(),
                text.trim().chars().take(120).collect::<String>()
            )
        })
    })?;
    if !status.is_success() {
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(CnError::Unauthorized);
        }
        let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(CnError::Other(format!(
            "HTTP {} {code} {message}",
            status.as_u16()
        )));
    }
    Ok(body
        .get("data")
        .filter(|data| data.is_object())
        .cloned()
        .unwrap_or(body))
}

/// The session token Qoder CN's gateway takes, with what renews it. It lives in memory only: it
/// never reaches the account record, an API response, an event or a log.
#[derive(Clone)]
struct JobToken {
    token: String,
    refresh_token: Option<String>,
    expires_at: DateTime<Utc>,
    refresh_expires_at: Option<DateTime<Utc>>,
}

fn pick<'a>(body: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|key| body.get(*key))
        .find_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// An expiry the gateway states as a timestamp, else as a span: `expires_in` counts
/// milliseconds, the way the CLI reads it.
fn pick_at(body: &Value, at: &[&str], within: &[&str], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    pick(body, at)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc))
        .or_else(|| {
            within
                .iter()
                .filter_map(|key| body.get(*key))
                .find_map(Value::as_i64)
                .map(|ms| now + chrono::Duration::milliseconds(ms))
        })
}

/// Reads the answer of an exchange or a refresh. An answer without a token is no session token;
/// one without an expiry is taken as already due for renewal.
fn parse_job_token(body: &Value, now: DateTime<Utc>) -> Option<JobToken> {
    Some(JobToken {
        token: pick(body, &["token", "device_token", "access_token"])?.to_owned(),
        refresh_token: pick(body, &["refresh_token", "refreshToken"]).map(str::to_owned),
        expires_at: pick_at(body, &["expires_at", "expiresAt"], &["expires_in", "expiresIn"], now)
            .unwrap_or(now),
        refresh_expires_at: pick_at(
            body,
            &["refresh_token_expires_at", "refreshTokenExpiresAt"],
            &["refresh_token_expires_in", "refreshTokenExpiresIn"],
            now,
        ),
    })
}

/// What to do with a remembered session token before reading the quota.
#[derive(Debug, PartialEq, Eq)]
enum TokenStep {
    Use,
    Refresh,
    Exchange,
}

fn token_step(remembered: Option<&JobToken>, now: DateTime<Utc>) -> TokenStep {
    let Some(remembered) = remembered else {
        return TokenStep::Exchange;
    };
    let margin = chrono::Duration::seconds(CN_TOKEN_MARGIN_SECS);
    if remembered.expires_at - margin > now {
        return TokenStep::Use;
    }
    if remembered.refresh_token.is_some()
        && remembered
            .refresh_expires_at
            .is_none_or(|at| at - margin > now)
    {
        return TokenStep::Refresh;
    }
    TokenStep::Exchange
}

/// The gateway answers snake_case (`user_quota`, `is_quota_exceeded`); the CLI's control
/// answer, which the shared reader parses, is camelCase.
fn cn_usage_answer(quota: &Value, plan: &Value) -> Value {
    let mut usage = serde_json::Map::new();
    for (snake, camel) in [
        ("user_quota", "userQuota"),
        ("add_on_quota", "addOnQuota"),
        ("org_resource_package", "orgResourcePackage"),
        ("total_usage_percentage", "totalUsagePercentage"),
        ("is_quota_exceeded", "isQuotaExceeded"),
        ("expires_at", "expiresAt"),
    ] {
        if let Some(value) = quota.get(snake).or_else(|| quota.get(camel)) {
            usage.insert(camel.to_owned(), value.clone());
        }
    }
    for (snake, camel) in [("user_type", "userType"), ("plan_tier_name", "planTierName")] {
        if !usage.contains_key(camel)
            && let Some(value) = plan.get(snake).or_else(|| plan.get(camel))
        {
            usage.insert(camel.to_owned(), value.clone());
        }
    }
    serde_json::json!({ "usage": Value::Object(usage) })
}

type ScanEntry = (SystemTime, u64, Option<SessionUsage>);
type LiveEntry = (Instant, AccountStatus, Vec<ModelInfo>);

enum CliLookup {
    /// Look up `qodercli` on demand so an install while the hub runs is picked up.
    Live(Option<Cli>),
    /// Fixed command (or `None` to simulate an uninstalled CLI) for tests.
    Fixed(Option<Vec<String>>),
}

pub struct QoderAccounts {
    region: QoderRegion,
    command: CliLookup,
    live: Mutex<HashMap<PathBuf, LiveEntry>>,
    scanned: Mutex<HashMap<PathBuf, ScanEntry>>,
    job_tokens: Mutex<HashMap<PathBuf, JobToken>>,
}

impl Default for QoderAccounts {
    fn default() -> Self {
        Self {
            region: QoderRegion::International,
            command: CliLookup::Live(crate::builtin::cli("qoder")),
            live: Mutex::default(),
            scanned: Mutex::default(),
            job_tokens: Mutex::default(),
        }
    }
}

impl QoderAccounts {
    pub fn cn(cli: Option<Cli>) -> Self {
        Self {
            region: QoderRegion::China,
            command: CliLookup::Live(cli),
            live: Mutex::default(),
            scanned: Mutex::default(),
            job_tokens: Mutex::default(),
        }
    }

    pub fn new(command: Option<Vec<String>>) -> Self {
        Self::with_command(QoderRegion::International, command)
    }

    pub fn with_command(region: QoderRegion, command: Option<Vec<String>>) -> Self {
        Self {
            region,
            command: CliLookup::Fixed(command),
            live: Mutex::default(),
            scanned: Mutex::default(),
            job_tokens: Mutex::default(),
        }
    }

    fn command(&self) -> Option<Vec<String>> {
        match &self.command {
            CliLookup::Live(cli) => qoder_native::lookup_command(self.region, cli.as_ref()?),
            CliLookup::Fixed(command) => command
                .as_ref()
                .filter(|command| qoder_native::validate_command(self.region, command).is_ok())
                .cloned(),
        }
    }

    /// `QODER_CONFIG_DIR` for non-default accounts; empty for `~/.qoder`.
    fn env_for(&self, account: &Account) -> Vec<(String, String)> {
        if self.region == QoderRegion::International
            && self
                .default_home()
                .is_some_and(|home| same_path(&home, &account.home))
        {
            return Vec::new();
        }
        vec![(
            qoder_native::config_root(self.region).0.to_owned(),
            account.home.display().to_string(),
        )]
    }

    fn probe_env(&self, account: &Account) -> Vec<(String, String)> {
        let mut env = self.env_for(account);
        if self.region == QoderRegion::China {
            env.extend(crossagents_drivers::process::explicit_proxy_env(
                account.proxy.as_deref(),
            ));
        }
        env
    }

    async fn read_status(&self, account: &Account) -> (AccountStatus, Vec<ModelInfo>) {
        let mut status = AccountStatus {
            logged_in: false,
            auth_mode: None,
            email: None,
            plan: None,
            subscription_until: None,
            rate_limits: Vec::new(),
            limit_reached: false,
            credits: None,
            limits: Vec::new(),
            reset_credits: Vec::new(),
            source: None,
            as_of: None,
            note: None,
        };
        let Some(command) = self.command() else {
            status.note = Some(
                if self.region == QoderRegion::China {
                    "the Qoder CN CLI is not installed"
                } else {
                    "the Qoder CLI is not installed (npm install -g @qoder-ai/qodercli)"
                }
                .into(),
            );
            return (status, Vec::new());
        };
        let env = self.probe_env(account);
        let Some(auth) = qoder_native::auth_status_for(self.region, &command, &env).await else {
            status.note = Some(format!("cannot read {} CLI status", self.name()));
            return (status, Vec::new());
        };
        let cn_token = (self.region == QoderRegion::China)
            .then(|| read_token(&account.home))
            .flatten();
        if self.region == QoderRegion::China {
            status.logged_in = auth.get("logged_in").and_then(Value::as_bool) == Some(true);
            if auth.get("logged_in").is_some_and(Value::is_boolean) {
                status.source = Some(DataSource::Live);
                status.as_of = Some(Utc::now());
            }
            status.note = if status.logged_in {
                cn_token
                    .is_none()
                    .then(|| "Qoder CN account quota is unavailable".to_owned())
            } else if status.source.is_some() {
                Some("not logged in".to_owned())
            } else {
                Some("cannot read Qoder CN login state".to_owned())
            };
        } else {
            apply_auth_status(&mut status, &auth);
        }
        if !status.logged_in {
            return (status, Vec::new());
        }
        let (models_res, usage_res) = tokio::join!(
            qoder_native::list_models_for(self.region, &command, &env),
            async {
                match self.region {
                    QoderRegion::International => Some(
                        qoder_native::probe_usage(&command, &env)
                            .await
                            .map_err(|e| e.to_string()),
                    ),
                    QoderRegion::China => match &cn_token {
                        Some(token) => Some(
                            self.cn_quota(&account.home, token, account.proxy.as_deref())
                                .await,
                        ),
                        None => None,
                    },
                }
            },
        );
        let models = match models_res {
            Ok(list) => list
                .into_iter()
                .map(|(id, name)| ModelInfo {
                    id,
                    name,
                    description: None,
                    context_window: None,
                    credit_multiplier: None,
                    // `--list-models` says only id and display name.
                    efforts: None,
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        match usage_res {
            Some(Ok(usage)) => {
                if let Some(limits) = qoder_native::qoder_usage_limits(&usage) {
                    status.rate_limits = limits.windows;
                    status.limit_reached = limits.reached.is_some();
                    status.credits = limits.credits;
                    status.limits = limits.by_limit;
                    status.plan = status.plan.or(limits.plan);
                } else if let Some(err) = usage.get("usage_error").and_then(Value::as_str) {
                    status.note = Some(err.to_owned());
                }
                if let Some(tier) = usage
                    .pointer("/usage/planTierName")
                    .and_then(Value::as_str)
                    .filter(|tier| !tier.is_empty())
                {
                    status.plan = Some(tier.to_owned());
                }
                if status.subscription_until.is_none() {
                    status.subscription_until = qoder_native::qoder_subscription_until(&usage);
                }
                status.source = Some(DataSource::Live);
                status.as_of = Some(Utc::now());
            }
            Some(Err(err)) => {
                status.note = Some(format!("cannot read quota: {err}"));
            }
            None => {}
        }
        (status, models)
    }

    fn conflicts_with_other_region(&self, home: &Path, existing: &[Account]) -> bool {
        let other_region = self.region.other();
        let disjoint = self.disjoint_providers();
        let identity = crossagents_core::exec::identity(home);
        let matches = |dir: &Path| crossagents_core::exec::identity(dir) == identity;
        qoder_native::default_home_for(other_region).is_some_and(|dir| matches(&dir))
            || existing
                .iter()
                .any(|a| disjoint.contains(&a.provider.as_str()) && matches(&a.home))
    }

    async fn refresh_live(&self, account: &Account) -> AccountStatus {
        let started = Instant::now();
        let (status, models) = self.read_status(account).await;
        let mut live = self.live.lock().unwrap();
        if let Some((at, status, _)) = live.get(&account.home)
            && *at > started
        {
            return status.clone();
        }
        live.insert(account.home.clone(), (started, status.clone(), models));
        status
    }

    /// Reads the Qoder CN quota with the pasted token. The gateway refuses that token, so it is
    /// exchanged for the session token the CLI itself uses; a session token the gateway rejects
    /// is exchanged once more before giving up.
    async fn cn_quota(
        &self,
        home: &Path,
        pat: &str,
        proxy: Option<&str>,
    ) -> Result<Value, String> {
        let token = self.session_token(home, pat, proxy).await?;
        let usage = match self.cn_usage(&token, proxy).await {
            Err(CnError::Unauthorized) => {
                self.forget_session_token(home);
                let token = self.session_token(home, pat, proxy).await?;
                self.cn_usage(&token, proxy).await
            }
            other => other,
        };
        let (quota, plan) = usage.map_err(|e| e.to_string())?;
        Ok(cn_usage_answer(&quota, &plan))
    }

    /// Quota and plan together; the plan only names the tier, so a failing plan call must not
    /// cost the quota.
    async fn cn_usage(&self, token: &str, proxy: Option<&str>) -> Result<(Value, Value), CnError> {
        let (quota, plan) = tokio::join!(
            cn_call(
                reqwest::Method::GET,
                CN_QUOTA_PATH,
                Some(token),
                None,
                proxy
            ),
            cn_call(reqwest::Method::GET, CN_PLAN_PATH, Some(token), None, proxy),
        );
        Ok((quota?, plan.unwrap_or(Value::Null)))
    }

    /// The session token for this account home. It is kept in memory and renewed before it
    /// expires, so a quota read costs one call instead of three.
    async fn session_token(
        &self,
        home: &Path,
        pat: &str,
        proxy: Option<&str>,
    ) -> Result<String, String> {
        let remembered = self.job_tokens.lock().unwrap().get(home).cloned();
        let step = token_step(remembered.as_ref(), Utc::now());
        if step == TokenStep::Use
            && let Some(token) = remembered
        {
            return Ok(token.token);
        }
        let refreshed = match (
            step,
            remembered.as_ref().and_then(|t| t.refresh_token.as_deref()),
        ) {
            (TokenStep::Refresh, Some(refresh)) => self
                .exchange(
                    CN_JOB_TOKEN_REFRESH_PATH,
                    &serde_json::json!({ "refresh_token": refresh }),
                    proxy,
                )
                .await
                .ok(),
            _ => None,
        };
        let token = match refreshed {
            Some(token) => token,
            None => {
                self.exchange(
                    CN_JOB_TOKEN_PATH,
                    &serde_json::json!({ "personal_token": pat }),
                    proxy,
                )
                .await?
            }
        };
        let value = token.token.clone();
        self.job_tokens
            .lock()
            .unwrap()
            .insert(home.to_path_buf(), token);
        Ok(value)
    }

    async fn exchange(
        &self,
        path: &str,
        body: &Value,
        proxy: Option<&str>,
    ) -> Result<JobToken, String> {
        let answer = cn_call(reqwest::Method::POST, path, None, Some(body), proxy)
            .await
            .map_err(|e| e.to_string())?;
        parse_job_token(&answer, Utc::now())
            .ok_or_else(|| "the gateway's answer carries no session token".to_owned())
    }

    fn forget_session_token(&self, home: &Path) {
        self.job_tokens.lock().unwrap().remove(home);
    }
}

fn apply_auth_status(status: &mut AccountStatus, auth: &Value) {
    let text = |key: &str| {
        auth.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    status.logged_in = auth.get("logged_in").and_then(Value::as_bool) == Some(true);
    status.auth_mode = text("login_method")
        .or_else(|| text("auth_source"))
        .or_else(|| text("account_type"))
        .map(str::to_owned);
    status.email = text("email").map(mask_email);
    status.plan = text("plan")
        .or_else(|| text("user_type"))
        .map(str::to_owned);
    status.source = Some(DataSource::Live);
    status.as_of = Some(Utc::now());
    if !status.logged_in {
        status.note = Some(
            text("auth_error_message")
                .or_else(|| text("auth_error_reason"))
                .unwrap_or("not logged in")
                .to_owned(),
        );
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// Transcripts: `<home>/projects/<directory>/<session id>.jsonl`.
fn transcript_files(home: &Path) -> Vec<PathBuf> {
    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
        return Vec::new();
    };
    projects
        .flatten()
        .filter_map(|dir| std::fs::read_dir(dir.path()).ok())
        .flat_map(|files| files.flatten().map(|f| f.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect()
}

type Reply = (Option<DateTime<Utc>>, Option<String>, Value);

fn parse_timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value {
        Some(Value::String(s)) => s.parse().ok(),
        Some(v) => v.as_i64().and_then(|n| {
            if n > 1_000_000_000_000 {
                DateTime::from_timestamp_millis(n)
            } else {
                DateTime::from_timestamp(n, 0)
            }
        }),
        None => None,
    }
}

/// Token use of one Qoder session transcript. Each assistant message may appear on multiple
/// lines; the last entry per `message.id` carries its complete usage.
fn scan_transcript(path: &Path) -> Option<SessionUsage> {
    let file = std::fs::File::open(path).ok()?;
    let mut started_at: Option<DateTime<Utc>> = None;
    let mut model = None;
    let mut originator = None;
    let mut replies: HashMap<String, Reply> = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let at = parse_timestamp(entry.get("timestamp"));
        if started_at.is_none() {
            started_at = at;
        }
        if originator.is_none() {
            originator = entry
                .get("entrypoint")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let message = entry.get("message").unwrap_or(&Value::Null);
        let asked = message
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty() && !m.starts_with('<'))
            .map(str::to_owned);
        if model.is_none() {
            model = asked.clone();
        }
        if let (Some(id), Some(usage)) = (
            message.get("id").and_then(Value::as_str),
            message.get("usage"),
        ) {
            replies.insert(id.to_owned(), (at, asked, usage.clone()));
        }
    }
    if replies.is_empty() {
        return None;
    }
    let mut totals = TokenTotals {
        sessions: 1,
        ..TokenTotals::default()
    };
    let mut requests = Vec::with_capacity(replies.len());
    for (at, asked, usage) in replies.into_values() {
        let (input, cached, _cache_write) = qoder_native::qoder_input_tokens(&usage);
        let output = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if input == 0 && output == 0 {
            continue;
        }
        let reasoning = usage
            .pointer("/output_tokens_details/thinking_tokens")
            .or_else(|| usage.pointer("/completion_tokens_details/reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let credits = usage.get("credits").and_then(Value::as_f64).unwrap_or(0.0);
        let call = TokenTotals {
            sessions: 0,
            input_tokens: input,
            cached_input_tokens: cached,
            output_tokens: output,
            reasoning_output_tokens: reasoning,
            credits,
        };
        totals.input_tokens += call.input_tokens;
        totals.cached_input_tokens += call.cached_input_tokens;
        totals.output_tokens += call.output_tokens;
        totals.reasoning_output_tokens += call.reasoning_output_tokens;
        totals.credits += call.credits;
        requests.push(RequestUsage {
            at: at.or(started_at).unwrap_or_default(),
            model: asked.clone().or_else(|| model.clone()),
            totals: call,
        });
    }
    if requests.is_empty() {
        return None;
    }
    requests.sort_by_key(|r| r.at);
    Some(SessionUsage {
        session_id: path.file_stem()?.to_string_lossy().into_owned(),
        started_at: started_at.unwrap_or_default(),
        model,
        originator,
        totals,
        requests,
    })
}

#[async_trait]
impl AccountProvider for QoderAccounts {
    fn name(&self) -> &str {
        if self.region == QoderRegion::China {
            "qoder-cn"
        } else {
            "qoder"
        }
    }

    fn meta(&self) -> AccountProviderMeta {
        if self.region == QoderRegion::China {
            AccountProviderMeta {
                display_name: "Qoder CN".into(),
                region: Some(VendorRegion::China),
                supports_new_home: true,
                supports_local_home: self.default_home().is_some(),
                supports_copy_import: false,
                local_browser_only: true,
                login_notice: Some(
                    "Qoder CN 是中国站的独立服务，账号与配置目录都与国际版分开，请单独添加。授权在 Hub 所在电脑的浏览器里完成：用企业邮箱/SSO 登录，或使用管理员已启用的 RAM 成员账号，都在 Qoder CN 厂商页面上操作。CrossAgents 不采集密码；只有你主动粘贴的个人访问令牌会存进该账号目录，用来读取额度。"
                        .into(),
                ),
                shared_login_notice: None,
                reset_credit_hint: None,
                copy_import_hint: None,
                token_hint: Some(
                    "Qoder CN 的 CLI 不提供额度接口。粘贴一个个人访问令牌（在 https://qoder.cn/account/integrations 创建，需与当前登录的是同一账号）后，CrossAgents 会先向厂商换取一个短期会话令牌，再直连账号接口读取套餐额度。令牌只保存在该账号目录里，不会出现在任何接口响应或日志中。"
                        .into(),
                ),
                sites: Vec::new(),
            }
        } else {
            AccountProviderMeta {
                display_name: "Qoder".into(),
                region: Some(VendorRegion::International),
                supports_new_home: true,
                supports_local_home: self.default_home().is_some(),
                supports_copy_import: false,
                local_browser_only: false,
                login_notice: None,
                shared_login_notice: None,
                reset_credit_hint: None,
                copy_import_hint: None,
                token_hint: None,
                sites: Vec::new(),
            }
        }
    }

    fn disjoint_providers(&self) -> &'static [&'static str] {
        if self.region == QoderRegion::China {
            &["qoder"]
        } else {
            &["qoder-cn"]
        }
    }

    fn requires_strict_binding(&self) -> bool {
        true
    }

    fn prepare_account_create(
        &self,
        req: &AccountCreateInput<'_>,
        home: &mut PathBuf,
        existing: &[Account],
    ) -> Result<(), CoreError> {
        if self.region == QoderRegion::China && !home.is_absolute() {
            if req.home.is_some() {
                return Err(CoreError::Conflict(
                    "Qoder CN account home must be an absolute path".into(),
                ));
            }
            *home = std::path::absolute(home.as_path()).map_err(|e| {
                CoreError::Storage(format!("cannot resolve Qoder CN account home: {e}"))
            })?;
        }
        if self.conflicts_with_other_region(home, existing)
            || (self.region == QoderRegion::China
                && existing.iter().any(|a| {
                    same_path(&a.home, home)
                        || crossagents_core::exec::identity(&a.home)
                            == crossagents_core::exec::identity(home)
                }))
        {
            return Err(CoreError::Conflict(
                "Qoder CN and other accounts require separate config directories".into(),
            ));
        }
        Ok(())
    }

    fn validate_agent_env(
        &self,
        agent: &Agent,
        env: &mut Vec<(String, String)>,
        existing: &[Account],
    ) -> Result<(), CoreError> {
        let home = qoder_native::home_for(self.region, env).ok_or_else(|| {
            CoreError::Conflict("cannot determine the Qoder config directory".into())
        })?;
        // Resolve relative paths against the CLI's working directory. The hub also reads
        // this path directly to find transcripts and MCP settings.
        let home = if home.is_absolute() {
            home
        } else {
            agent.cwd.join(home)
        };
        if !home.is_absolute() {
            return Err(CoreError::Conflict(
                "cannot resolve Qoder config directory from the agent working directory".into(),
            ));
        }
        if self.conflicts_with_other_region(&home, existing) {
            return Err(CoreError::Conflict(
                "Qoder session config directory belongs to the other Qoder region".into(),
            ));
        }
        // Pin the checked directory for every launcher, including ACP and terminal
        // resume, which can otherwise inherit a different config directory.
        let (name, _) = qoder_native::config_root(self.region);
        env.retain(|(key, _)| key != name && !(cfg!(windows) && key.eq_ignore_ascii_case(name)));
        env.push((name.into(), home.display().to_string()));
        if self.region == QoderRegion::China
            && !env
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case("QODERCN_EXPOSE_TOKEN_USAGE"))
        {
            env.push(("QODERCN_EXPOSE_TOKEN_USAGE".into(), "1".into()));
        }
        Ok(())
    }

    fn unbound_agent_env(&self) -> Vec<(String, String)> {
        if self.region == QoderRegion::China
            && let Some(home) = self.default_home()
        {
            return vec![("QODERCN_CONFIG_DIR".into(), home.display().to_string())];
        }
        Vec::new()
    }

    fn default_home(&self) -> Option<PathBuf> {
        qoder_native::default_home_for(self.region)
    }

    async fn status(&self, account: &Account) -> AccountStatus {
        if let Some((at, status, _)) = self.live.lock().unwrap().get(&account.home)
            && at.elapsed() < LIVE_TTL
        {
            return status.clone();
        }
        self.refresh_live(account).await
    }

    async fn sessions(&self, account: &Account) -> Result<Vec<SessionUsage>, CoreError> {
        let files = transcript_files(&account.home);
        let mut result = Vec::with_capacity(files.len());
        let mut to_scan = Vec::new();
        {
            let cache = self.scanned.lock().unwrap();
            for path in files {
                let Ok(meta) = path.metadata() else { continue };
                let key = (
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    meta.len(),
                );
                match cache.get(&path) {
                    Some((m, l, usage)) if (*m, *l) == key => result.extend(usage.clone()),
                    _ => to_scan.push((path, key)),
                }
            }
        }
        let scanned = tokio::task::spawn_blocking(move || {
            to_scan
                .into_iter()
                .map(|(path, key)| {
                    let usage = scan_transcript(&path);
                    (path, key, usage)
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| CoreError::Storage(format!("cannot scan Qoder transcripts: {e}")))?;
        let mut cache = self.scanned.lock().unwrap();
        for (path, (modified, len), usage) in scanned {
            result.extend(usage.clone());
            cache.insert(path, (modified, len, usage));
        }
        result.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        Ok(result)
    }

    async fn models(&self, account: &Account) -> Vec<ModelInfo> {
        if !self.live.lock().unwrap().contains_key(&account.home) {
            self.status(account).await;
        }
        self.live
            .lock()
            .unwrap()
            .get(&account.home)
            .map(|(_, _, models)| models.clone())
            .unwrap_or_default()
    }

    /// Runs `qodercli login` with `NO_BROWSER=1`: the CLI prints the OAuth URL to stdout
    /// (which the hub extracts for the GUI) and exits 0 once browser login finishes.
    async fn login_command(&self, account: &Account) -> LoginCommand {
        let mut command = self.command().unwrap_or_else(|| {
            if self.region == QoderRegion::China {
                Vec::new()
            } else {
                vec!["qodercli".into()]
            }
        });
        if !command.is_empty() {
            command.push("login".into());
        }
        let mut env: Vec<_> = system_proxy_env()
            .into_iter()
            .chain(self.env_for(account))
            .chain([("NO_BROWSER".to_owned(), "1".to_owned())])
            .collect();
        let env_remove = qoder_native::prepare_env_for(self.region, &mut env);
        LoginCommand {
            command,
            env: env.into_iter().collect::<BTreeMap<_, _>>(),
            env_remove,
            serves: None,
            opens_browser: false,
        }
    }

    fn local_login_host(&self) -> Option<String> {
        (self.region == QoderRegion::China).then(|| "qoder.cn".to_owned())
    }

    async fn confirm_login(&self, account: &Account) -> AccountStatus {
        self.refresh_live(account).await
    }

    fn forget_status(&self, account: &Account) {
        self.live.lock().unwrap().remove(&account.home);
    }

    async fn set_token(&self, account: &Account, token: Option<&str>) -> Result<(), CoreError> {
        if self.region != QoderRegion::China {
            return Err(CoreError::Unsupported(
                "only Qoder CN reads its quota with a personal access token".into(),
            ));
        }
        match token.map(str::trim).filter(|token| !token.is_empty()) {
            Some(token) => write_token(&account.home, token)?,
            None => remove_token(&account.home)?,
        }
        self.forget_session_token(&account.home);
        self.forget_status(account);
        Ok(())
    }

    async fn agent_env(&self, account: &Account) -> Vec<(String, String)> {
        self.env_for(account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(home: PathBuf) -> Account {
        Account {
            id: "qoder".into(),
            provider: "qoder".into(),
            label: String::new(),
            home,
            codebuddy_site: None,
            egress: None,
            proxy: None,
            created_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn default_home_keeps_qoder_config_dir_unset_and_login_sets_no_browser() {
        let provider = QoderAccounts::new(Some(vec!["qodercli".into()]));
        if let Some(default) = provider.default_home() {
            assert!(provider.agent_env(&account(default)).await.is_empty());
        }
        let other = account(PathBuf::from("/accounts/qoder-work"));
        assert_eq!(
            provider.agent_env(&other).await,
            [(
                "QODER_CONFIG_DIR".to_owned(),
                other.home.display().to_string()
            )]
        );
        let login = provider.login_command(&other).await;
        assert_eq!(login.command, ["qodercli", "login"]);
        assert_eq!(login.env.get("NO_BROWSER").map(String::as_str), Some("1"));
        assert_eq!(
            login.env.get("QODER_CONFIG_DIR").map(String::as_str),
            Some(other.home.display().to_string().as_str())
        );
        assert!(login.serves.is_none());
        assert!(!login.opens_browser);
    }

    #[test]
    fn auth_status_parses_signed_in_and_signed_out_json() {
        let mut status = AccountStatus {
            logged_in: false,
            auth_mode: None,
            email: None,
            plan: None,
            subscription_until: None,
            rate_limits: Vec::new(),
            limit_reached: false,
            credits: None,
            limits: Vec::new(),
            reset_credits: Vec::new(),
            source: None,
            as_of: None,
            note: None,
        };
        apply_auth_status(
            &mut status,
            &json!({
                "logged_in": true,
                "version": "1.1.99",
                "auth_source": "oauth",
                "account_type": "user",
                "login_method": "browser",
                "username": "alice",
                "email": "alice@example.com",
                "user_type": "pro",
                "plan": "Pro",
            }),
        );
        assert!(status.logged_in);
        assert_eq!(status.auth_mode.as_deref(), Some("browser"));
        assert_eq!(status.email.as_deref(), Some("a***@example.com"));
        assert_eq!(status.plan.as_deref(), Some("Pro"));
        assert!(status.note.is_none());

        let mut signed_out = AccountStatus {
            logged_in: false,
            auth_mode: None,
            email: None,
            plan: None,
            subscription_until: None,
            rate_limits: Vec::new(),
            limit_reached: false,
            credits: None,
            limits: Vec::new(),
            reset_credits: Vec::new(),
            source: None,
            as_of: None,
            note: None,
        };
        apply_auth_status(
            &mut signed_out,
            &json!({
                "logged_in": false,
                "version": "1.1.99",
                "auth_error_reason": "not_authenticated",
                "auth_error_message": "Please run /login",
            }),
        );
        assert!(!signed_out.logged_in);
        assert_eq!(signed_out.note.as_deref(), Some("Please run /login"));
    }

    #[test]
    fn scans_transcript_deduping_replies_for_gateway_and_byok_usage() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("projects").join("C--work");
        std::fs::create_dir_all(&dir).unwrap();
        // Gateway style (input_tokens includes cached) and Anthropic BYOK style (cache > input).
        let text = [
            json!({ "type": "user", "timestamp": "2026-11-20T08:00:00Z", "entrypoint": "cli" })
                .to_string(),
            json!({ "type": "assistant", "timestamp": "2026-11-20T08:00:02Z",
                "message": { "id": "m1", "model": "auto", "usage": {
                    "input_tokens": 1000, "cache_read_input_tokens": 400, "output_tokens": 10 } } })
            .to_string(),
            json!({ "type": "assistant", "timestamp": "2026-11-20T08:00:03Z",
                "message": { "id": "m1", "model": "auto", "usage": {
                    "input_tokens": 1000, "cache_read_input_tokens": 400, "output_tokens": 25,
                    "credits": 0.5 } } })
            .to_string(),
            json!({ "type": "assistant", "timestamp": "2026-11-20T08:00:10Z",
                "message": { "id": "m2", "model": "claude-sonnet-4-5", "usage": {
                    "input_tokens": 12, "cache_read_input_tokens": 1200, "cache_creation_input_tokens": 88,
                    "output_tokens": 30, "output_tokens_details": { "thinking_tokens": 10 } } } })
            .to_string(),
        ]
        .join("\n");
        std::fs::write(dir.join("s1.jsonl"), text).unwrap();
        std::fs::write(dir.join("empty.jsonl"), "{\"type\":\"user\"}\n").unwrap();

        let usage = scan_transcript(&dir.join("s1.jsonl")).unwrap();
        assert_eq!(usage.session_id, "s1");
        assert_eq!(usage.originator.as_deref(), Some("cli"));
        assert_eq!(usage.requests.len(), 2);
        // m1: 1000 input (400 cached), 25 out; m2: 12+1200+88=1300 input (1200 cached), 30 out
        assert_eq!(usage.totals.input_tokens, 2300);
        assert_eq!(usage.totals.cached_input_tokens, 1600);
        assert_eq!(usage.totals.output_tokens, 55);
        assert_eq!(usage.totals.reasoning_output_tokens, 10);
        assert!((usage.totals.credits - 0.5).abs() < 1e-9);
        assert!(scan_transcript(&dir.join("empty.jsonl")).is_none());
    }

    #[test]
    fn cn_gateway_answer_reads_through_the_shared_quota_reader() {
        let answer = cn_usage_answer(
            &json!({
                "user_quota": { "total": 500, "used": 34, "remaining": 466, "percentage": 6.8 },
                "add_on_quota": { "total": 100, "used": 0, "remaining": 100, "percentage": 0 },
                "total_usage_percentage": 5.7,
                "is_quota_exceeded": false,
                "expires_at": 1_796_409_863_879i64,
            }),
            &json!({ "user_type": "teams", "plan_tier_name": "Teams" }),
        );
        let limits = qoder_native::qoder_usage_limits(&answer).unwrap();
        assert_eq!(limits.windows.len(), 2);
        assert_eq!(limits.windows[0].name, "套餐额度");
        assert_eq!(limits.windows[0].remaining, Some(466.0));
        assert_eq!(
            limits.credits.as_ref().and_then(|c| c.balance.as_deref()),
            Some("566.00")
        );
        assert_eq!(limits.plan.as_deref(), Some("teams"));
        assert!(limits.reached.is_none());
        assert_eq!(
            answer.pointer("/usage/planTierName").and_then(Value::as_str),
            Some("Teams")
        );
    }

    #[test]
    fn cn_gateway_camel_case_answer_reads_through_the_shared_quota_reader() {
        let answer = cn_usage_answer(
            &json!({
                "userQuota": { "total": 3000, "used": 698, "remaining": 2302, "percentage": 23.3 },
                "totalUsagePercentage": 23.3,
                "isQuotaExceeded": false,
                "expiresAt": 1_796_918_400_000i64,
            }),
            &json!({ "user_type": "teams", "plan_tier_name": "Teams" }),
        );
        let limits = qoder_native::qoder_usage_limits(&answer).unwrap();
        assert_eq!(limits.windows.len(), 1);
        assert_eq!(limits.windows[0].remaining, Some(2302.0));
        assert_eq!(limits.plan.as_deref(), Some("teams"));
        assert!(limits.reached.is_none());
    }

    #[test]
    fn reads_the_session_token_answer_in_both_shapes() {
        let now = DateTime::parse_from_rfc3339("2026-12-05T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let stamped = parse_job_token(
            &json!({
                "token": "jt-1",
                "expires_at": "2026-12-06T00:00:00Z",
                "refresh_token": "jrt-1",
                "refresh_token_expires_at": "2026-12-07T00:00:00Z",
            }),
            now,
        )
        .unwrap();
        assert_eq!(stamped.token, "jt-1");
        assert_eq!(stamped.refresh_token.as_deref(), Some("jrt-1"));
        assert_eq!(stamped.expires_at, now + chrono::Duration::days(1));
        assert_eq!(
            stamped.refresh_expires_at,
            Some(now + chrono::Duration::days(2))
        );

        let spanned = parse_job_token(
            &json!({
                "token": " jt-2 ",
                "expires_in": 86_400_000,
                "refresh_token": "jrt-2",
                "refresh_token_expires_in": 172_800_000,
            }),
            now,
        )
        .unwrap();
        assert_eq!(spanned.token, "jt-2");
        assert_eq!(spanned.expires_at, now + chrono::Duration::days(1));
        assert_eq!(
            spanned.refresh_expires_at,
            Some(now + chrono::Duration::days(2))
        );

        assert!(parse_job_token(&json!({ "code": "TOKEN_INVALID" }), now).is_none());
        assert_eq!(
            parse_job_token(&json!({ "token": "jt-3" }), now)
                .unwrap()
                .expires_at,
            now
        );
    }

    #[test]
    fn a_session_token_is_used_then_refreshed_then_exchanged() {
        let now = DateTime::parse_from_rfc3339("2026-12-05T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let live = JobToken {
            token: "jt".into(),
            refresh_token: Some("jrt".into()),
            expires_at: now + chrono::Duration::hours(1),
            refresh_expires_at: Some(now + chrono::Duration::hours(2)),
        };
        assert_eq!(token_step(None, now), TokenStep::Exchange);
        assert_eq!(token_step(Some(&live), now), TokenStep::Use);
        assert_eq!(
            token_step(
                Some(&JobToken {
                    expires_at: now + chrono::Duration::seconds(30),
                    ..live.clone()
                }),
                now
            ),
            TokenStep::Refresh
        );
        assert_eq!(
            token_step(
                Some(&JobToken {
                    expires_at: now,
                    refresh_expires_at: Some(now),
                    ..live.clone()
                }),
                now
            ),
            TokenStep::Exchange
        );
        assert_eq!(
            token_step(
                Some(&JobToken {
                    expires_at: now,
                    refresh_token: None,
                    ..live
                }),
                now
            ),
            TokenStep::Exchange
        );
    }

    #[tokio::test]
    async fn a_pasted_token_stays_in_the_account_home_and_only_qoder_cn_takes_one() {
        let home = tempfile::tempdir().unwrap();
        let account = account(home.path().to_path_buf());
        let cn = QoderAccounts::with_command(QoderRegion::China, None);
        cn.job_tokens.lock().unwrap().insert(
            account.home.clone(),
            JobToken {
                token: "jt".into(),
                refresh_token: None,
                expires_at: Utc::now() + chrono::Duration::hours(1),
                refresh_expires_at: None,
            },
        );
        cn.set_token(&account, Some("  pt-token\n")).await.unwrap();
        assert_eq!(read_token(&account.home).as_deref(), Some("pt-token"));
        // A new pasted token must not be read with the session token of the old one.
        assert!(cn.job_tokens.lock().unwrap().is_empty());
        cn.set_token(&account, None).await.unwrap();
        assert!(read_token(&account.home).is_none());
        cn.set_token(&account, None).await.unwrap();

        let international = QoderAccounts::new(None);
        assert!(matches!(
            international.set_token(&account, Some("pt-token")).await,
            Err(CoreError::Unsupported(_))
        ));
    }
}
