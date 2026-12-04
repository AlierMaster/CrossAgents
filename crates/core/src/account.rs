//! Accounts behind agents: login, plan, quota and token usage (docs/tasks/M5.md).
//!
//! An account is one login with a vendor (e.g. a ChatGPT account for Codex). Agents bind
//! to an account; the account's provider knows how to inspect it. Credentials never leave
//! the provider: nothing here carries a token.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One observed egress for an account. Missing values mean the lookup failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressRecord {
    pub account: String,
    pub egress_ip: Option<String>,
    pub asn: Option<String>,
    pub country: Option<String>,
    pub at: DateTime<Utc>,
}

use crate::error::CoreError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Account {
    /// Explicit CodeBuddy site: uses a private login profile as well as settings.
    /// None preserves the existing machine login behavior.
    #[serde(default)]
    pub codebuddy_site: Option<CodebuddySite>,
    /// Whether a session on this account may reach the vendor's API without the proxy.
    /// `None` takes [`EgressPolicy::default_for_provider`]'s answer, so accounts stored
    /// before the policy existed read as their provider's default (docs/ACCOUNT-RISK.md).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub egress: Option<EgressPolicy>,
    /// Optional proxy override for this account: `"direct"` for a direct connection without
    /// proxy, or a proxy URL (e.g. `"http://127.0.0.1:7890"`). `None` follows the system or
    /// hub environment proxy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub proxy: Option<String>,
    /// Unique, same rules as agent names (e.g. `codex-main`).
    pub id: String,
    /// The provider that manages it, e.g. `codex`.
    pub provider: String,
    pub label: String,
    /// The provider's home for this account (for Codex: its `CODEX_HOME`).
    pub home: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum CodebuddySite {
    China,
    International,
}

impl CodebuddySite {
    pub fn environment(self) -> &'static str {
        match self {
            Self::China => "internal",
            Self::International => "external",
        }
    }
}

impl Account {
    /// The egress policy to enforce: what the account says, else its provider's default.
    pub fn egress_policy(&self) -> EgressPolicy {
        self.egress
            .unwrap_or_else(|| EgressPolicy::default_for_provider(&self.provider))
    }
}

/// How far a session on an account may go to reach its vendor's API, in particular
/// whether a dead proxy may fall back to a direct connection (docs/ACCOUNT-RISK.md).
///
/// A direct connection carries no proxy node: the vendor sees this machine's own address,
/// and the login is the one thing CrossAgents exists to keep out of that position. Overseas
/// vendors default to [`EgressPolicy::ProxyOnly`]; a domestic vendor that is reachable
/// directly anyway keeps the old fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum EgressPolicy {
    /// Never fall back to a direct connection: a proxy that cannot carry the traffic fails
    /// the session instead.
    ProxyOnly,
    /// Fall back to a direct connection when the proxy cannot carry it, as CrossAgents did
    /// before this policy existed.
    AllowDirect,
}

/// The variable the hub sets in an agent's environment to pass its account's
/// [`EgressPolicy`]; drivers take it from there and do not read configuration.
pub const EGRESS_ENV: &str = "CROSSAGENTS_EGRESS_POLICY";

impl EgressPolicy {
    /// The policy an account gets when it does not name one.
    ///
    /// `claude` and `codex` logins are overseas vendors, where a bare-IP direct connection
    /// is exactly the exposure the policy exists to stop; everything else keeps the old
    /// behaviour. `[accounts] egress_default` / `egress_by_provider` in `config.toml`
    /// override this.
    pub fn default_for_provider(provider: &str) -> Self {
        match provider {
            "claude" | "codex" => Self::ProxyOnly,
            _ => Self::AllowDirect,
        }
    }

    /// The value written to [`EGRESS_ENV`] and `config.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProxyOnly => "proxy_only",
            Self::AllowDirect => "allow_direct",
        }
    }

    /// The policy named by [`EGRESS_ENV`] in `env` (the session's own environment), if any.
    pub fn from_env(env: &[(String, String)]) -> Option<Self> {
        env.iter()
            .find_map(|(key, value)| key.eq_ignore_ascii_case(EGRESS_ENV).then_some(value))
            .and_then(|value| match value.trim() {
                "proxy_only" => Some(Self::ProxyOnly),
                "allow_direct" => Some(Self::AllowDirect),
                _ => None,
            })
    }
}

/// Where a status figure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    /// Asked the vendor just now.
    Live,
    /// The last value recorded in local session logs.
    Snapshot,
}

/// One rate-limit window, e.g. "5% of the 30-day allowance used".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RateWindow {
    pub name: String,
    pub used_percent: f64,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub window_seconds: Option<u64>,
    pub resets_at: Option<DateTime<Utc>>,
    /// What is left and what there was, for a pool of credits rather than a time window
    /// (e.g. CodeBuddy's "套餐基础积分": 466 of 500).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub remaining: Option<f64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub total: Option<f64>,
}

/// One of an account's separate limits, e.g. the general Codex limit and one for a
/// particular model, each with its own windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LimitGroup {
    /// The vendor's id, e.g. `codex`.
    pub id: String,
    /// The vendor's name for it, when it has one.
    pub name: Option<String>,
    /// The model it applies to, when it is model-specific.
    pub model: Option<String>,
    pub windows: Vec<RateWindow>,
    /// The vendor says this limit is used up.
    pub reached: bool,
}

/// A credit that resets the limits once (Codex grants these, e.g. monthly).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ResetCredit {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    /// `available`, or the vendor's word for used / expired.
    pub status: String,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Credits {
    pub has_credits: bool,
    pub unlimited: bool,
    /// As reported by the vendor (a decimal string).
    pub balance: Option<String>,
}

/// Everything known about an account right now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct AccountStatus {
    pub logged_in: bool,
    /// e.g. `chatgpt` or `api_key`.
    pub auth_mode: Option<String>,
    /// Masked, e.g. `z***@gmail.com`.
    pub email: Option<String>,
    /// e.g. `free`, `plus`, `pro`.
    pub plan: Option<String>,
    pub subscription_until: Option<DateTime<Utc>>,
    pub rate_limits: Vec<RateWindow>,
    pub limit_reached: bool,
    pub credits: Option<Credits>,
    /// Every separate limit with its windows (when the vendor has several, e.g. one per
    /// model); `rate_limits` is the main one.
    pub limits: Vec<LimitGroup>,
    /// Credits that reset the limits once.
    pub reset_credits: Vec<ResetCredit>,
    /// Where the quota figures came from, and when.
    pub source: Option<DataSource>,
    pub as_of: Option<DateTime<Utc>>,
    /// Why live data is missing or degraded, if it is.
    pub note: Option<String>,
}

/// Token counts of one group of sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct TokenTotals {
    pub sessions: u32,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub input_tokens: u64,
    /// Part of `input_tokens` served from the prompt cache.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cached_input_tokens: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub output_tokens: u64,
    /// Part of `output_tokens` spent on reasoning.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reasoning_output_tokens: u64,
    /// Credits spent, for vendors that bill in credits (CodeBuddy); 0 elsewhere.
    pub credits: f64,
}

impl TokenTotals {
    pub fn add(&mut self, other: &TokenTotals) {
        self.sessions += other.sessions;
        self.input_tokens += other.input_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_output_tokens += other.reasoning_output_tokens;
        self.credits += other.credits;
    }

    /// Share of input served from cache, 0..=1.
    pub fn cache_hit_rate(&self) -> f64 {
        if self.input_tokens == 0 {
            0.0
        } else {
            self.cached_input_tokens as f64 / self.input_tokens as f64
        }
    }
}

/// Token use of one vendor session, as recorded by the vendor's own logs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    /// The vendor's session id (for ACP agents, the ACP session id).
    pub session_id: String,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub model: Option<String>,
    /// Who started it, e.g. `crossagents` or the vendor's own CLI.
    #[serde(default)]
    pub originator: Option<String>,
    #[serde(default)]
    pub totals: TokenTotals,
    /// Each model call of the session, oldest first, when the vendor's logs time them.
    /// Empty when only the session total is known: a session is then counted on the day it
    /// started, while a session with requests is counted per request (see
    /// [`crate::AccountProvider::usage_sessions`]).
    #[serde(default)]
    pub requests: Vec<RequestUsage>,
}

/// One model call (one request to the vendor), timed by the vendor's own log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestUsage {
    /// When the request was made (UTC; a usage series buckets it by local time).
    pub at: DateTime<Utc>,
    /// The model it asked for, when the log says (a session may switch models mid-way).
    #[serde(default)]
    pub model: Option<String>,
    /// What it used. `sessions` stays 0: a request is not a session.
    #[serde(default)]
    pub totals: TokenTotals,
}

/// A model the account may use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub context_window: Option<u64>,
    /// What a call costs relative to the vendor's base rate, for vendors that bill in
    /// credits (CodeBuddy's "x0.69 credits").
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub credit_multiplier: Option<f64>,
    /// Reasoning effort levels this model takes, lowest first, when the vendor reports them
    /// per model (`Some(vec![])` means none at all; `None` falls back to the plugin's list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub efforts: Option<Vec<String>>,
}

/// How a login is carried out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginCommand {
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Inherited variables the login tool must not see.
    #[serde(default)]
    pub env_remove: Vec<String>,
    /// Set when the command is a local server whose page carries the login, known before
    /// it starts. Such a server does not exit on its own: the hub opens this page, watches
    /// the account and stops the server once the login is done.
    #[serde(default)]
    pub serves: Option<String>,
    /// The tool opens the sign-in page itself, in the person's browser, and stays alive
    /// until the login is done. There is no page for the hub to show: it watches the
    /// account instead, and stops the tool once the account reports signed in.
    #[serde(default)]
    pub opens_browser: bool,
}

/// One selectable site/endpoint option for a provider (e.g. China vs International).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SiteOption {
    pub id: String,
    pub label: String,
}

fn default_true() -> bool {
    true
}

/// Declarative UI & capability metadata for one [`AccountProvider`], exposed on `GET /v1/quota`
/// so clients do not hardcode provider names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AccountProviderMeta {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub region: Option<crate::VendorRegion>,
    #[serde(default = "default_true")]
    pub supports_new_home: bool,
    #[serde(default = "default_true")]
    pub supports_local_home: bool,
    #[serde(default)]
    pub supports_copy_import: bool,
    #[serde(default)]
    pub local_browser_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub login_notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub shared_login_notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reset_credit_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub copy_import_hint: Option<String>,
    /// Set when the provider can use a personal access token the user pastes once; the text
    /// says where to create it. `None` hides the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub token_hint: Option<String>,
    #[serde(default)]
    pub sites: Vec<SiteOption>,
}

/// Where a machine-wide vendor login lives for one-click copy-import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountImportSource {
    /// Subdirectory under the user's home directory (e.g. `".codex"`, `".claude"`).
    pub directory: &'static str,
    /// Credential file inside `directory` (e.g. `"auth.json"`, `".credentials.json"`).
    pub file: &'static str,
    /// Warning shown to the user before copying.
    pub warning: &'static str,
}

/// Inputs passed to [`AccountProvider::prepare_account_create`].
#[derive(Debug, Clone)]
pub struct AccountCreateInput<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub home: Option<&'a str>,
    pub import_default: bool,
    pub codebuddy_site: Option<CodebuddySite>,
}

fn default_provider_display_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Vendor-specific rules for interpreting rate-limit windows, limit groups and credits
/// when judging account health.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QuotaPolicy {
    /// When true, `reached` is derived solely from 100% windows: once every exhausted
    /// window's `resets_at` has passed, `reached` is cleared even if other non-exhausted
    /// windows remain active.
    pub reached_from_windows: bool,
    /// When true, `credits` represent optional overage rather than the baseline subscription
    /// and never exhaust account health on their own.
    pub overage_credits: bool,
    /// When true, a limit group without an explicit `model` (and `id != "all"`) scopes
    /// itself by matching `group.id` against alphanumeric segments of the model name.
    pub group_id_is_model_scope: bool,
    /// When non-empty, limit groups for specific models only apply when `group.name`
    /// contains one of these family tokens and the model id starts with that token.
    pub group_name_families: &'static [&'static str],
}

/// One vendor's accounts (docs/tasks/M5.md §3).
#[async_trait]
pub trait AccountProvider: Send + Sync {
    /// The provider name, matching the plugin it serves (e.g. `codex`).
    fn name(&self) -> &str;
    /// Declarative UI/capability metadata for clients (`GET /v1/quota`).
    fn meta(&self) -> AccountProviderMeta {
        AccountProviderMeta {
            display_name: default_provider_display_name(self.name()),
            region: None,
            supports_new_home: true,
            supports_local_home: self.default_home().is_some(),
            supports_copy_import: self.import_source().is_some(),
            local_browser_only: self.local_login_host().is_some(),
            login_notice: None,
            shared_login_notice: None,
            reset_credit_hint: None,
            copy_import_hint: None,
            token_hint: None,
            sites: Vec::new(),
        }
    }
    /// Default egress policy when an account and `config.toml` do not set one.
    fn default_egress_policy(&self) -> EgressPolicy {
        EgressPolicy::default_for_provider(self.name())
    }
    /// Rules for interpreting quota windows, limit groups and credits when judging health.
    fn quota_policy(&self) -> QuotaPolicy {
        QuotaPolicy::default()
    }
    /// Sibling provider names whose homes/sessions must remain strictly isolated from this
    /// provider (e.g. `qoder` <-> `qoder-cn`).
    fn disjoint_providers(&self) -> &'static [&'static str] {
        &[]
    }
    /// Whether this provider's model list is ordered default-first, so the first non-alias
    /// entry identifies the account's default model.
    fn default_model_from_list(&self) -> bool {
        false
    }
    /// Machine-wide login source eligible for one-click copy-import (`GET /v1/accounts/import`).
    fn import_source(&self) -> Option<AccountImportSource> {
        None
    }
    /// Optional content validation for the copied credential file during import.
    fn validate_import_file(&self, _bytes: &[u8]) -> Result<(), CoreError> {
        Ok(())
    }
    /// Validates and prepares an account home path before creation. Runs after basic home
    /// resolution and before saving the account record.
    fn prepare_account_create(
        &self,
        _req: &AccountCreateInput<'_>,
        _home: &mut PathBuf,
        _existing: &[Account],
    ) -> Result<(), CoreError> {
        Ok(())
    }
    /// Validates and adjusts the environment built for a session using this provider.
    fn validate_agent_env(
        &self,
        _agent: &crate::Agent,
        _env: &mut Vec<(String, String)>,
        _existing: &[Account],
    ) -> Result<(), CoreError> {
        Ok(())
    }
    /// Extra environment variables applied to an unbound agent of this provider.
    fn unbound_agent_env(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// True when binding an agent to a mismatched provider account must always fail in
    /// `agent_env` as well as on create.
    fn requires_strict_binding(&self) -> bool {
        false
    }
    /// Where a new account's files go if none is given.
    fn default_home(&self) -> Option<PathBuf>;
    /// Login state, plan, quota and credits. Never fails: problems go into `note`.
    async fn status(&self, account: &Account) -> AccountStatus;
    /// Per-session token use from the vendor's local logs, newest first.
    async fn sessions(&self, account: &Account) -> Result<Vec<SessionUsage>, CoreError>;
    /// The same, with each request's own time and tokens (`SessionUsage::requests`) for the
    /// vendors whose logs record them. The default drops that detail, so a caller falls back
    /// to session-day figures.
    async fn usage_sessions(&self, account: &Account) -> Result<Vec<SessionUsage>, CoreError> {
        self.sessions(account).await
    }
    /// Models this account may use, best first. Empty if unknown.
    async fn models(&self, account: &Account) -> Vec<ModelInfo>;
    /// The command that logs this account in (interactive, usually opens a browser).
    async fn login_command(&self, account: &Account) -> LoginCommand;
    /// If set, the hub opens this exact HTTPS host on the execution machine. The login
    /// command's output is private and its URL never goes in API responses or events.
    fn local_login_host(&self) -> Option<String> {
        None
    }
    /// Verify the credentials after a local browser login tool exits successfully.
    async fn confirm_login(&self, account: &Account) -> AccountStatus {
        self.forget_status(account);
        self.status(account).await
    }
    /// For a login no command can carry out for the user (it happens inside the vendor's
    /// interactive CLI): what to type in a terminal, step by step. The hub then shows these
    /// instead of running [`Self::login_command`].
    async fn manual_login(&self, _account: &Account) -> Option<Vec<String>> {
        None
    }
    /// Stores the personal access token the user pasted for this account, or forgets it with
    /// `None`. The token never goes into the account record or an API response: where it
    /// lands is the provider's own business. Providers whose credential stays inside their
    /// CLI reject it.
    async fn set_token(&self, _account: &Account, _token: Option<&str>) -> Result<(), CoreError> {
        Err(CoreError::Unsupported(
            "this provider does not take a personal access token".into(),
        ))
    }
    /// Drops any status kept for this account, so the next [`Self::status`] asks the
    /// vendor (used while a login is being watched).
    fn forget_status(&self, _account: &Account) {}
    /// Environment for an agent process that uses this account.
    async fn agent_env(&self, account: &Account) -> Vec<(String, String)>;
}

/// `zhang@gmail.com` -> `z***@gmail.com`.
pub fn mask_email(email: &str) -> String {
    match email.split_once('@') {
        Some((user, domain)) => {
            let first: String = user.chars().take(1).collect();
            format!("{first}***@{domain}")
        }
        None => "***".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_email() {
        assert_eq!(mask_email("zhang@gmail.com"), "z***@gmail.com");
        assert_eq!(mask_email("nope"), "***");
    }

    #[test]
    fn codebuddy_accounts_keep_old_logins_and_sites_round_trip() {
        let old = serde_json::json!({"id":"codebuddy", "provider":"codebuddy", "label":"old", "home":"/old", "created_at":"2026-10-30T00:00:00Z"});
        let account: Account = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(account.codebuddy_site, None);
        for site in ["china", "international"] {
            let mut data = old.clone();
            data["codebuddy_site"] = site.into();
            let account: Account = serde_json::from_value(data).unwrap();
            assert_eq!(
                serde_json::to_value(account).unwrap()["codebuddy_site"],
                site
            );
        }
    }

    #[test]
    fn old_accounts_take_their_providers_egress_default_and_a_choice_round_trips() {
        let old = serde_json::json!({"id":"claude", "provider":"claude", "label":"old", "home":"/old", "created_at":"2026-10-30T00:00:00Z"});
        let account: Account = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(account.egress, None);
        assert_eq!(account.egress_policy(), EgressPolicy::ProxyOnly);
        let old: Account = serde_json::from_value(serde_json::json!({
            "id": "codebuddy", "provider": "codebuddy", "label": "old", "home": "/old",
            "created_at": "2026-10-30T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(old.egress_policy(), EgressPolicy::AllowDirect);
        // An explicit choice is kept, including one that differs from the provider default.
        let mut data = serde_json::json!({"id":"claude", "provider":"claude", "label":"old", "home":"/old", "created_at":"2026-10-30T00:00:00Z"});
        data["egress"] = "allow_direct".into();
        let account: Account = serde_json::from_value(data).unwrap();
        assert_eq!(account.egress_policy(), EgressPolicy::AllowDirect);
        assert_eq!(
            serde_json::to_value(&account).unwrap()["egress"],
            "allow_direct"
        );
    }

    #[test]
    fn the_egress_marker_in_a_sessions_env_is_read() {
        let env = [(EGRESS_ENV.to_owned(), "allow_direct".to_owned())];
        assert_eq!(
            EgressPolicy::from_env(&env),
            Some(EgressPolicy::AllowDirect)
        );
        assert_eq!(EgressPolicy::from_env(&[]), None);
        assert_eq!(
            EgressPolicy::from_env(&[(EGRESS_ENV.to_owned(), "nonsense".to_owned())]),
            None
        );
    }

    #[test]
    fn totals_add_and_hit_rate() {
        let mut a = TokenTotals {
            sessions: 1,
            input_tokens: 100,
            cached_input_tokens: 40,
            ..Default::default()
        };
        a.add(&TokenTotals {
            sessions: 1,
            input_tokens: 100,
            cached_input_tokens: 60,
            ..Default::default()
        });
        assert_eq!(a.sessions, 2);
        assert!((a.cache_hit_rate() - 0.5).abs() < 1e-9);
        assert_eq!(TokenTotals::default().cache_hit_rate(), 0.0);
    }
}
