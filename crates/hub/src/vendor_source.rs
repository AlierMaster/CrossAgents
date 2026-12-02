//! External vendor source registry: sync signed `index.json` catalogs, verify Minisign
//! Ed25519 signatures and per-file SHA-256 digests, install/uninstall plugin overlays and
//! external vendor adapters into `<home>/plugins/<name>/`, and hot-reload the hub.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use crossagents_api_types::{
    SaveVendorSourceRequest, VendorCatalogEntry, VendorCatalogKind, VendorSourceInfo,
    VendorSourcesResponse,
};
use crossagents_core::{CoreError, EventBus, EventKind};
use crossagents_plugins::PluginRegistry;
use ed25519_compact::{PublicKey, Signature};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::accounts::Accounts;
use crate::plugin_trust::PluginTrust;

pub const OFFICIAL_SOURCE_ID: &str = "official";
pub const OFFICIAL_SOURCE_NAME: &str = "CrossAgents 官方厂商源";
pub const OFFICIAL_SOURCE_URL: &str =
    "https://raw.githubusercontent.com/L1nkkkk/CrossAgents-vendors/main/index.json";
pub const OFFICIAL_SOURCE_MIRRORS: &[&str] =
    &["https://cdn.jsdelivr.net/gh/L1nkkkk/CrossAgents-vendors@main/index.json"];

/// Built-in CrossAgents official Minisign Ed25519 public key (key id `ED01753B7DF863F8`,
/// matching the Tauri updater signing key).
pub const OFFICIAL_VENDOR_PUBKEY: &str =
    "RWT4Y/h9O3UB7QI8iRiW3+gG79nTGhc1lgd0q27QA9r9h/ggum0/RgKO";

const SOURCES_FILE: &str = "vendor-sources.json";
const CACHE_FILE: &str = "vendor-source-cache.json";
const SOURCE_MARKER_FILE: &str = ".crossagents-source.json";
const FETCH_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES_PER_VENDOR: usize = 64;

/// On-disk definition of one configured vendor source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub official: bool,
}

fn default_true() -> bool {
    true
}

impl SourceConfig {
    pub fn official_default() -> Self {
        Self {
            id: OFFICIAL_SOURCE_ID.to_owned(),
            name: OFFICIAL_SOURCE_NAME.to_owned(),
            url: OFFICIAL_SOURCE_URL.to_owned(),
            mirrors: OFFICIAL_SOURCE_MIRRORS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            public_key: Some(OFFICIAL_VENDOR_PUBKEY.to_owned()),
            enabled: true,
            official: true,
        }
    }
}

/// Remote `index.json` schema v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorIndex {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub generated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub vendors: Vec<VendorIndexEntry>,
}

fn default_schema() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorIndexEntry {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: VendorCatalogKind,
    #[serde(default)]
    pub min_hub_version: Option<String>,
    #[serde(default)]
    pub files: Vec<VendorIndexFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorIndexFile {
    /// Relative path inside `<home>/plugins/<name>/` (forward slashes, no `..`).
    pub path: String,
    /// Relative to the fetched `index.json` URL, or an explicit `https://` URL.
    pub url: String,
    /// Lowercase SHA-256 hex digest of the file contents.
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CachedSource {
    #[serde(default)]
    fetched_from: Option<String>,
    #[serde(default)]
    synced_at: Option<DateTime<Utc>>,
    #[serde(default)]
    signature_verified: bool,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    vendors: Vec<VendorIndexEntry>,
}

/// Metadata written alongside an installed vendor directory (`<home>/plugins/<name>/.crossagents-source.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledSourceMarker {
    pub source_id: String,
    pub version: String,
    pub installed_at: DateTime<Utc>,
    pub signature_verified: bool,
}

#[derive(Default)]
struct State {
    sources: Vec<SourceConfig>,
    cache: BTreeMap<String, CachedSource>,
}

/// Manages external vendor sources, signed index sync, verified installs and hot-reloading.
pub struct VendorSources {
    home: PathBuf,
    client: reqwest::Client,
    state: Mutex<State>,
}

impl VendorSources {
    pub fn load(home: PathBuf) -> Self {
        let sources = load_sources(&home);
        let cache = load_cache(&home);
        Self {
            home,
            client: build_http_client(),
            state: Mutex::new(State { sources, cache }),
        }
    }

    /// Test helper: creates a `VendorSources` seeded with custom sources (without hitting the
    /// default public GitHub URL).
    #[cfg(test)]
    pub fn with_sources(home: PathBuf, sources: Vec<SourceConfig>) -> Self {
        let me = Self {
            home,
            client: build_http_client(),
            state: Mutex::new(State {
                sources,
                cache: BTreeMap::new(),
            }),
        };
        let _ = me.save_sources(&me.state.lock().unwrap().sources);
        me
    }

    /// Lists all configured sources and cached catalog entries combined with local install/trust
    /// state.
    pub fn snapshot(&self, trust: &PluginTrust) -> VendorSourcesResponse {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let installed = scan_installed_markers(&self.home.join("plugins"));
        let mut sources = Vec::with_capacity(state.sources.len());
        let mut entries = Vec::new();
        for src in &state.sources {
            let cached = state.cache.get(&src.id);
            sources.push(VendorSourceInfo {
                id: src.id.clone(),
                name: src.name.clone(),
                url: src.url.clone(),
                mirrors: src.mirrors.clone(),
                official: src.official,
                has_public_key: src
                    .public_key
                    .as_deref()
                    .is_some_and(|k| !k.trim().is_empty()),
                enabled: src.enabled,
                last_synced_at: cached.and_then(|c| c.synced_at),
                signature_verified: cached.is_some_and(|c| c.signature_verified),
                last_error: cached.and_then(|c| c.last_error.clone()),
            });
            if !src.enabled {
                continue;
            }
            if let Some(cached) = cached {
                for item in &cached.vendors {
                    let marker = installed.get(&item.name);
                    let installed_version = marker.map(|m| m.version.clone());
                    let installed_source_id = marker.map(|m| m.source_id.clone());
                    let update_available = installed_version
                        .as_deref()
                        .is_some_and(|cur| cur != item.version);
                    entries.push(VendorCatalogEntry {
                        source_id: src.id.clone(),
                        name: item.name.clone(),
                        version: item.version.clone(),
                        display_name: item
                            .display_name
                            .clone()
                            .unwrap_or_else(|| item.name.clone()),
                        description: item.description.clone(),
                        kind: item.kind,
                        min_hub_version: item.min_hub_version.clone(),
                        installed_version,
                        installed_source_id,
                        update_available,
                        is_builtin: crossagents_plugins::builtin::config(&item.name).is_some(),
                        signature_verified: cached.signature_verified,
                        trust: trust.info(&item.name),
                    });
                }
            }
        }
        VendorSourcesResponse { sources, entries }
    }

    /// Adds or updates a custom vendor source. The built-in official source's `url` and
    /// `public_key` stay pinned, though its `enabled` flag and `mirrors` may be adjusted.
    pub fn save_source(
        &self,
        req: SaveVendorSourceRequest,
        trust: &PluginTrust,
    ) -> Result<VendorSourcesResponse, CoreError> {
        let id = req.id.trim().to_owned();
        if crossagents_core::validate_slug(&id).is_err() {
            return Err(CoreError::Conflict(format!("invalid source id {id:?}")));
        }
        let name = req.name.trim().to_owned();
        if name.is_empty() {
            return Err(CoreError::Conflict("source name cannot be empty".into()));
        }
        validate_source_url(&req.url)?;
        for mirror in &req.mirrors {
            validate_source_url(mirror)?;
        }
        let public_key = req
            .public_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        if let Some(pk) = &public_key {
            parse_minisign_pubkey(pk)
                .map_err(|err| CoreError::Conflict(format!("invalid minisign public key: {err}")))?;
        }
        {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = state.sources.iter_mut().find(|s| s.id == id) {
                if existing.official {
                    existing.enabled = req.enabled;
                    if !req.mirrors.is_empty() {
                        existing.mirrors = req.mirrors;
                    }
                } else {
                    existing.name = name;
                    existing.url = req.url.trim().to_owned();
                    existing.mirrors = req.mirrors;
                    existing.public_key = public_key;
                    existing.enabled = req.enabled;
                }
            } else {
                state.sources.push(SourceConfig {
                    id,
                    name,
                    url: req.url.trim().to_owned(),
                    mirrors: req.mirrors,
                    public_key,
                    enabled: req.enabled,
                    official: false,
                });
            }
            self.save_sources(&state.sources)?;
        }
        Ok(self.snapshot(trust))
    }

    /// Removes a custom vendor source (the built-in official source cannot be deleted).
    pub fn remove_source(
        &self,
        id: &str,
        trust: &PluginTrust,
    ) -> Result<VendorSourcesResponse, CoreError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(pos) = state.sources.iter().position(|s| s.id == id) else {
            return Err(CoreError::NotFound {
                kind: "vendor source",
                id: id.to_owned(),
            });
        };
        if state.sources[pos].official {
            return Err(CoreError::Conflict(
                "the built-in official vendor source cannot be removed; disable it instead".into(),
            ));
        }
        state.sources.remove(pos);
        state.cache.remove(id);
        self.save_sources(&state.sources)?;
        let _ = self.save_cache(&state.cache);
        drop(state);
        Ok(self.snapshot(trust))
    }

    /// Fetches `index.json` (and `.sig` when a public key is configured) for one or all
    /// enabled sources.
    pub async fn sync(
        &self,
        source_id: Option<&str>,
        trust: &PluginTrust,
    ) -> Result<VendorSourcesResponse, CoreError> {
        let targets: Vec<SourceConfig> = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(id) = source_id {
                let Some(src) = state.sources.iter().find(|s| s.id == id) else {
                    return Err(CoreError::NotFound {
                        kind: "vendor source",
                        id: id.to_owned(),
                    });
                };
                vec![src.clone()]
            } else {
                state
                    .sources
                    .iter()
                    .filter(|s| s.enabled)
                    .cloned()
                    .collect()
            }
        };

        for src in targets {
            let outcome = self.fetch_source_index(&src).await;
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match outcome {
                Ok((fetched_from, index, signature_verified)) => {
                    state.cache.insert(
                        src.id.clone(),
                        CachedSource {
                            fetched_from: Some(fetched_from),
                            synced_at: Some(Utc::now()),
                            signature_verified,
                            last_error: None,
                            vendors: index.vendors,
                        },
                    );
                }
                Err(err) => {
                    let entry = state.cache.entry(src.id.clone()).or_default();
                    entry.last_error = Some(err.to_string());
                }
            }
            let _ = self.save_cache(&state.cache);
        }

        Ok(self.snapshot(trust))
    }

    /// Downloads every file of `name` from `source_id`, verifies SHA-256 against the cached
    /// (and signature-verified) index, installs into `<home>/plugins/<name>/`, updates trust,
    /// and hot-reloads `registry` and `accounts`.
    pub async fn install(
        &self,
        source_id: &str,
        name: &str,
        trust: &PluginTrust,
        registry: &PluginRegistry,
        accounts: &Accounts,
        bus: &EventBus,
    ) -> Result<VendorSourcesResponse, CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Err(CoreError::Conflict(format!("invalid vendor name {name:?}")));
        }
        let (src, base_url, signature_verified, entry) = {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let src = state
                .sources
                .iter()
                .find(|s| s.id == source_id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound {
                    kind: "vendor source",
                    id: source_id.to_owned(),
                })?;
            let cached = state.cache.get(source_id).ok_or_else(|| {
                CoreError::Conflict(format!(
                    "vendor source {source_id:?} has not been synced yet"
                ))
            })?;
            let entry = cached
                .vendors
                .iter()
                .find(|v| v.name == name)
                .cloned()
                .ok_or_else(|| CoreError::NotFound {
                    kind: "vendor",
                    id: name.to_owned(),
                })?;
            let base_url = cached
                .fetched_from
                .clone()
                .unwrap_or_else(|| src.url.clone());
            (src, base_url, cached.signature_verified, entry)
        };

        if src.public_key.is_some() && !signature_verified {
            return Err(CoreError::Conflict(format!(
                "refusing to install {name:?} from {source_id:?}: index signature is not verified"
            )));
        }
        if entry.files.is_empty() {
            return Err(CoreError::Conflict(format!(
                "vendor {name:?} declares no files to install"
            )));
        }
        if entry.files.len() > MAX_FILES_PER_VENDOR {
            return Err(CoreError::Conflict(format!(
                "vendor {name:?} exceeds the {MAX_FILES_PER_VENDOR}-file limit"
            )));
        }
        if !entry.files.iter().any(|f| f.path == "plugin.toml") {
            return Err(CoreError::Conflict(format!(
                "vendor {name:?} is missing plugin.toml"
            )));
        }

        let base = Url::parse(&base_url)
            .map_err(|err| CoreError::Conflict(format!("invalid source URL {base_url:?}: {err}")))?;

        // Stage into a temporary directory under `<home>/plugins/.staging-*` so the final move
        // stays on the same filesystem.
        let plugins_root = self.home.join("plugins");
        fs::create_dir_all(&plugins_root).map_err(storage)?;
        let stage_dir = plugins_root.join(format!(".staging-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&stage_dir).map_err(storage)?;

        let stage_result: Result<(), CoreError> = async {
            let mut total_bytes = 0usize;
            for file in &entry.files {
                let rel = sanitize_relative_path(&file.path)?;
                let want_hash = normalize_sha256(&file.sha256)?;
                let file_url = resolve_file_url(&base, &file.url)?;
                let bytes = self.download_bytes(&file_url, MAX_FILE_BYTES).await?;
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > MAX_TOTAL_BYTES {
                    return Err(CoreError::Conflict(format!(
                        "vendor {name:?} exceeds the {} MiB size limit",
                        MAX_TOTAL_BYTES / (1024 * 1024)
                    )));
                }
                let got_hash = sha256_hex(&bytes);
                if got_hash != want_hash {
                    return Err(CoreError::Conflict(format!(
                        "SHA-256 mismatch for {}: expected {want_hash}, got {got_hash}",
                        file.path
                    )));
                }
                let dest = stage_dir.join(&rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(storage)?;
                }
                fs::write(&dest, &bytes).map_err(storage)?;
            }

            // Validate plugin.toml parses cleanly and its name matches the catalog entry before
            // touching the live directory.
            let (parsed_name, _, _) = crossagents_plugins::manifest::load_manifest_in(&stage_dir)
                .map_err(|err| CoreError::Conflict(format!("invalid plugin.toml: {err}")))?;
            if parsed_name != name {
                return Err(CoreError::Conflict(format!(
                    "plugin.toml name {parsed_name:?} does not match catalog entry {name:?}"
                )));
            }

            let marker = InstalledSourceMarker {
                source_id: src.id.clone(),
                version: entry.version.clone(),
                installed_at: Utc::now(),
                signature_verified,
            };
            let marker_bytes = serde_json::to_vec_pretty(&marker).map_err(storage)?;
            fs::write(stage_dir.join(SOURCE_MARKER_FILE), marker_bytes).map_err(storage)?;
            Ok(())
        }
        .await;

        if let Err(err) = stage_result {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err);
        }

        let target = plugins_root.join(name);
        if let Err(err) = swap_dir(&stage_dir, &target) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err);
        }

        // Official Minisign-verified packages explicitly installed by an admin are auto-approved
        // for this exact snapshot fingerprint; third-party/unsigned packages go through the
        // regular Pending approval gate.
        if src.official && signature_verified {
            let _ = trust.approve_current(name)?;
        }

        let (changed, warnings) = trust.apply_reload(registry, accounts);
        for warning in warnings {
            tracing::warn!(plugin = name, "plugin reload warning: {warning}");
        }
        let mut notify: Vec<String> = changed;
        if !notify.iter().any(|p| p == name) {
            notify.push(name.to_owned());
        }
        for plugin in notify {
            let _ = bus.publish(EventKind::PluginChanged { name: plugin }).await;
        }

        Ok(self.snapshot(trust))
    }

    /// Removes an installed vendor directory from `<home>/plugins/<name>/`, clears its trust
    /// record, and hot-reloads the registry (reverting overlays to built-in baseline).
    pub async fn uninstall(
        &self,
        name: &str,
        trust: &PluginTrust,
        registry: &PluginRegistry,
        accounts: &Accounts,
        bus: &EventBus,
    ) -> Result<VendorSourcesResponse, CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Err(CoreError::Conflict(format!("invalid vendor name {name:?}")));
        }
        let target = self.home.join("plugins").join(name);
        if !target.exists() {
            return Err(CoreError::NotFound {
                kind: "installed vendor",
                id: name.to_owned(),
            });
        }
        fs::remove_dir_all(&target).map_err(storage)?;
        trust.remove_record(name)?;
        let (changed, warnings) = trust.apply_reload(registry, accounts);
        for warning in warnings {
            tracing::warn!(plugin = name, "plugin reload warning: {warning}");
        }
        let mut notify: Vec<String> = changed;
        if !notify.iter().any(|p| p == name) {
            notify.push(name.to_owned());
        }
        for plugin in notify {
            let _ = bus.publish(EventKind::PluginChanged { name: plugin }).await;
        }
        Ok(self.snapshot(trust))
    }

    async fn fetch_source_index(&self, src: &SourceConfig) -> Result<(String, VendorIndex, bool)> {
        let mut candidates = Vec::with_capacity(1 + src.mirrors.len());
        candidates.push(src.url.clone());
        candidates.extend(src.mirrors.iter().cloned());

        let mut last_err = None;
        for candidate in candidates {
            match self.fetch_one_index(&candidate, src.public_key.as_deref()).await {
                Ok((index, verified)) => return Ok((candidate, index, verified)),
                Err(err) => {
                    tracing::debug!(source = %src.id, url = %candidate, %err, "vendor source candidate failed");
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no URL configured for vendor source {}", src.id)))
    }

    async fn fetch_one_index(
        &self,
        url_str: &str,
        public_key: Option<&str>,
    ) -> Result<(VendorIndex, bool)> {
        let url = Url::parse(url_str).with_context(|| format!("invalid URL {url_str:?}"))?;
        let index_bytes = self
            .download_bytes(&url, MAX_INDEX_BYTES)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let verified = if let Some(pk) = public_key.filter(|k| !k.trim().is_empty()) {
            let sig_url = Url::parse(&format!("{url_str}.sig"))
                .with_context(|| format!("invalid signature URL for {url_str:?}"))?;
            let sig_bytes = self
                .download_bytes(&sig_url, 64 * 1024)
                .await
                .map_err(|e| anyhow!("cannot fetch index signature: {e}"))?;
            let sig_text = std::str::from_utf8(&sig_bytes)
                .context("index signature is not valid UTF-8")?;
            verify_minisign(pk, &index_bytes, sig_text)
                .context("index signature verification failed")?;
            true
        } else {
            false
        };

        let index: VendorIndex = serde_json::from_slice(&index_bytes)
            .context("index.json is not valid VendorIndex JSON")?;
        ensure!(
            index.schema == 1,
            "unsupported vendor index schema version {}",
            index.schema
        );
        for vendor in &index.vendors {
            ensure!(
                crossagents_core::validate_slug(&vendor.name).is_ok(),
                "invalid vendor slug {:?} in index",
                vendor.name
            );
        }
        Ok((index, verified))
    }

    async fn download_bytes(&self, url: &Url, limit: usize) -> Result<Vec<u8>, CoreError> {
        let resp = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|err| CoreError::Agent(format!("request to {url} failed: {err}")))?;
        if !resp.status().is_success() {
            return Err(CoreError::Agent(format!(
                "request to {url} returned HTTP {}",
                resp.status()
            )));
        }
        if let Some(len) = resp.content_length()
            && len as usize > limit
        {
            return Err(CoreError::Conflict(format!(
                "response from {url} exceeds {limit} bytes"
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| CoreError::Agent(format!("reading {url} failed: {err}")))?;
        if bytes.len() > limit {
            return Err(CoreError::Conflict(format!(
                "response from {url} exceeds {limit} bytes"
            )));
        }
        Ok(bytes.to_vec())
    }

    fn save_sources(&self, sources: &[SourceConfig]) -> Result<(), CoreError> {
        fs::create_dir_all(&self.home).map_err(storage)?;
        let tmp = self.home.join(format!("{SOURCES_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(sources).map_err(storage)?;
        fs::write(&tmp, bytes).map_err(storage)?;
        fs::rename(&tmp, self.home.join(SOURCES_FILE)).map_err(storage)
    }

    fn save_cache(&self, cache: &BTreeMap<String, CachedSource>) -> Result<(), CoreError> {
        fs::create_dir_all(&self.home).map_err(storage)?;
        let tmp = self.home.join(format!("{CACHE_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(cache).map_err(storage)?;
        fs::write(&tmp, bytes).map_err(storage)?;
        fs::rename(&tmp, self.home.join(CACHE_FILE)).map_err(storage)
    }
}

fn build_http_client() -> reqwest::Client {
    build_http_client_with_timeout(FETCH_TIMEOUT)
}

pub(crate) fn build_http_client_with_timeout(timeout: Duration) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(format!("CrossAgents/{}", crate::VERSION));
    // Honor Windows system proxy for remote HTTPS hosts while always bypassing loopback so
    // local tests and local mirrors never bounce through an external proxy.
    let env_proxy = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    if env_proxy.is_none()
        && let Some(sys_proxy) = crossagents_drivers::process::system_proxy_url()
    {
        builder = builder.proxy(reqwest::Proxy::custom(move |url| {
            let is_local = url
                .host_str()
                .is_some_and(|h| matches!(h, "localhost" | "127.0.0.1" | "::1"));
            if is_local {
                None
            } else {
                Some(sys_proxy.clone())
            }
        }));
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

fn load_sources(home: &Path) -> Vec<SourceConfig> {
    let mut list: Vec<SourceConfig> = fs::read(home.join(SOURCES_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let default_official = SourceConfig::official_default();
    if let Some(existing) = list.iter_mut().find(|s| s.id == OFFICIAL_SOURCE_ID) {
        // Keep official URL and built-in pubkey authoritative across upgrades.
        existing.official = true;
        existing.url = default_official.url;
        existing.public_key = default_official.public_key;
        if existing.mirrors.is_empty() {
            existing.mirrors = default_official.mirrors;
        }
    } else {
        list.insert(0, default_official);
    }
    list
}

fn load_cache(home: &Path) -> BTreeMap<String, CachedSource> {
    fs::read(home.join(CACHE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn scan_installed_markers(plugins_dir: &Path) -> BTreeMap<String, InstalledSourceMarker> {
    let mut out = BTreeMap::new();
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let marker_path = path.join(SOURCE_MARKER_FILE);
        if let Ok(bytes) = fs::read(&marker_path)
            && let Ok(marker) = serde_json::from_slice::<InstalledSourceMarker>(&bytes)
        {
            out.insert(name, marker);
        }
    }
    out
}

fn validate_source_url(raw: &str) -> Result<(), CoreError> {
    let url = Url::parse(raw.trim())
        .map_err(|err| CoreError::Conflict(format!("invalid source URL {raw:?}: {err}")))?;
    match url.scheme() {
        "https" => Ok(()),
        "http"
            if url
                .host_str()
                .is_some_and(|h| matches!(h, "127.0.0.1" | "localhost" | "::1")) =>
        {
            Ok(())
        }
        other => Err(CoreError::Conflict(format!(
            "vendor source URL must use https:// (got {other}://)"
        ))),
    }
}

fn resolve_file_url(base: &Url, raw: &str) -> Result<Url, CoreError> {
    let url = if raw.contains("://") {
        Url::parse(raw).map_err(|err| CoreError::Conflict(format!("invalid file URL {raw:?}: {err}")))?
    } else {
        base.join(raw)
            .map_err(|err| CoreError::Conflict(format!("invalid relative file URL {raw:?}: {err}")))?
    };
    validate_source_url(url.as_str())?;
    Ok(url)
}

fn sanitize_relative_path(raw: &str) -> Result<PathBuf, CoreError> {
    if raw.is_empty() || raw.contains('\\') || raw.contains('\0') {
        return Err(CoreError::Conflict(format!("invalid file path {raw:?}")));
    }
    let mut clean = PathBuf::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(part) => {
                let Some(s) = part.to_str() else {
                    return Err(CoreError::Conflict(format!("non-UTF-8 path {raw:?}")));
                };
                if s == SOURCE_MARKER_FILE || s.is_empty() {
                    return Err(CoreError::Conflict(format!("reserved file path {raw:?}")));
                }
                clean.push(s);
            }
            _ => {
                return Err(CoreError::Conflict(format!(
                    "disallowed path traversal or root component in {raw:?}"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(CoreError::Conflict("empty file path".into()));
    }
    Ok(clean)
}

pub(crate) fn normalize_sha256(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed)
    } else {
        Err(CoreError::Conflict(format!(
            "invalid sha256 digest {raw:?} (expected 64 hex chars)"
        )))
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn swap_dir(staged: &Path, target: &Path) -> Result<(), CoreError> {
    let backup = target.with_file_name(format!(
        ".backup-{}-{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugin"),
        uuid::Uuid::new_v4()
    ));
    let had_existing = target.exists();
    if had_existing {
        fs::rename(target, &backup).map_err(storage)?;
    }
    if let Err(err) = fs::rename(staged, target) {
        if had_existing {
            let _ = fs::rename(&backup, target);
        }
        return Err(storage(err));
    }
    if had_existing {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(())
}

fn storage(err: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(err.to_string())
}

// ---- Minisign Ed25519 signature verification -----------------------------------------------

/// Parses a Minisign Ed25519 public key from either:
/// - a raw base64 key line (`RWT4...`, 42 decoded bytes: `b"Ed" || key_id[8] || pk[32]`),
/// - a 2-line Minisign `.pub` text (`untrusted comment: ...\nRWT4...`), or
/// - a base64-encoded 2-line Minisign `.pub` string (as used by Tauri's `pubkey` config).
pub fn parse_minisign_pubkey(raw: &str) -> Result<([u8; 8], PublicKey)> {
    let trimmed = raw.trim();
    let candidate_line = if trimmed.contains('\n') {
        trimmed
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or_else(|| anyhow!("missing public key line"))?
            .to_owned()
    } else if let Ok(decoded) = STANDARD.decode(trimmed)
        && let Ok(text) = std::str::from_utf8(&decoded)
        && text.starts_with("untrusted comment:")
    {
        text.lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or_else(|| anyhow!("missing public key line in wrapped pubkey"))?
            .to_owned()
    } else {
        trimmed.to_owned()
    };

    let bytes = STANDARD
        .decode(candidate_line.trim())
        .context("invalid base64 in minisign public key")?;
    ensure!(
        bytes.len() == 42,
        "expected 42-byte minisign public key, got {} bytes",
        bytes.len()
    );
    ensure!(
        &bytes[0..2] == b"Ed",
        "unsupported minisign key algorithm {:?}",
        &bytes[0..2]
    );
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&bytes[2..10]);
    let pk = PublicKey::from_slice(&bytes[10..42]).map_err(|err| anyhow!("invalid Ed25519 key: {err}"))?;
    Ok((key_id, pk))
}

/// Verifies a standard 4-line Minisign signature (or a base64-wrapped 4-line signature) over
/// `message` against `pubkey_raw`. Supports both pure (`"Ed"`) and BLAKE2b-512 prehashed
/// (`"ED"`) Minisign modes and always checks the trusted-comment global signature.
pub fn verify_minisign(pubkey_raw: &str, message: &[u8], sig_raw: &str) -> Result<()> {
    let (want_key_id, pk) = parse_minisign_pubkey(pubkey_raw)?;

    let trimmed = sig_raw.trim();
    let decoded_sig_text;
    let text = if trimmed.contains('\n') {
        trimmed
    } else if let Ok(decoded) = STANDARD.decode(trimmed)
        && let Ok(s) = std::str::from_utf8(&decoded)
        && s.contains('\n')
    {
        decoded_sig_text = s.to_owned();
        decoded_sig_text.as_str()
    } else {
        bail!("minisign signature must contain 4 lines");
    };

    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    ensure!(
        lines.len() >= 4,
        "minisign signature expected 4 lines, got {}",
        lines.len()
    );
    ensure!(
        lines[0].starts_with("untrusted comment:"),
        "missing untrusted comment header in signature"
    );
    let sig_blob = STANDARD
        .decode(lines[1].trim())
        .context("invalid base64 in signature line 2")?;
    ensure!(
        sig_blob.len() == 74,
        "expected 74-byte minisign signature blob, got {} bytes",
        sig_blob.len()
    );
    let alg = &sig_blob[0..2];
    let prehashed = match alg {
        b"Ed" => false,
        b"ED" => true,
        _ => bail!("unsupported minisign signature algorithm {:?}", alg),
    };
    let sig_key_id = &sig_blob[2..10];
    ensure!(
        sig_key_id == want_key_id,
        "minisign signature key id mismatch"
    );
    let sig = Signature::from_slice(&sig_blob[10..74])
        .map_err(|err| anyhow!("invalid Ed25519 signature bytes: {err}"))?;

    if prehashed {
        let digest = blake2b_simd::blake2b(message);
        pk.verify(digest.as_bytes(), &sig)
            .map_err(|_| anyhow!("minisign prehashed signature verification failed"))?;
    } else {
        pk.verify(message, &sig)
            .map_err(|_| anyhow!("minisign signature verification failed"))?;
    }

    let trusted_comment = lines[2]
        .strip_prefix("trusted comment: ")
        .ok_or_else(|| anyhow!("missing 'trusted comment: ' prefix on line 3"))?;
    let global_sig_bytes = STANDARD
        .decode(lines[3].trim())
        .context("invalid base64 in global signature line 4")?;
    let global_sig = Signature::from_slice(&global_sig_bytes)
        .map_err(|err| anyhow!("invalid global Ed25519 signature: {err}"))?;
    let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
    global_msg.extend_from_slice(&sig_blob[10..74]);
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    pk.verify(&global_msg, &global_sig)
        .map_err(|_| anyhow!("minisign trusted-comment global signature verification failed"))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use crossagents_store_sqlite::SqliteStore;
    use ed25519_compact::{KeyPair, Seed};
    use std::sync::Arc;

    fn make_minisign_keypair(seed_byte: u8) -> (KeyPair, [u8; 8], String) {
        let kp = KeyPair::from_seed(Seed::new([seed_byte; 32]));
        let key_id = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, seed_byte];
        let mut pk_blob = Vec::with_capacity(42);
        pk_blob.extend_from_slice(b"Ed");
        pk_blob.extend_from_slice(&key_id);
        pk_blob.extend_from_slice(kp.pk.as_ref());
        (kp, key_id, STANDARD.encode(&pk_blob))
    }

    fn sign_minisign(kp: &KeyPair, key_id: [u8; 8], msg: &[u8], prehashed: bool) -> String {
        let sig = if prehashed {
            let digest = blake2b_simd::blake2b(msg);
            kp.sk.sign(digest.as_bytes(), None)
        } else {
            kp.sk.sign(msg, None)
        };
        let mut sig_blob = Vec::with_capacity(74);
        sig_blob.extend_from_slice(if prehashed { b"ED" } else { b"Ed" });
        sig_blob.extend_from_slice(&key_id);
        sig_blob.extend_from_slice(sig.as_ref());

        let trusted = "timestamp:1796190000\tfile:index.json";
        let mut global_msg = Vec::with_capacity(64 + trusted.len());
        global_msg.extend_from_slice(sig.as_ref());
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = kp.sk.sign(&global_msg, None);

        format!(
            "untrusted comment: test signature\n{}\ntrusted comment: {}\n{}\n",
            STANDARD.encode(&sig_blob),
            trusted,
            STANDARD.encode(global_sig.as_ref())
        )
    }

    #[test]
    fn official_pubkey_parses_cleanly() {
        let (key_id, _) = parse_minisign_pubkey(OFFICIAL_VENDOR_PUBKEY).unwrap();
        // ED01753B7DF863F8 in little-endian bytes
        assert_eq!(key_id, [0xF8, 0x63, 0xF8, 0x7D, 0x3B, 0x75, 0x01, 0xED]);
    }

    #[test]
    fn minisign_verifies_pure_prehashed_and_rejects_tampering() {
        let (kp, key_id, pubkey) = make_minisign_keypair(7);
        let msg = br#"{"schema":1,"vendors":[]}"#;

        for prehashed in [false, true] {
            let sig = sign_minisign(&kp, key_id, msg, prehashed);
            verify_minisign(&pubkey, msg, &sig).unwrap();
            // Base64-wrapped signature also verifies
            verify_minisign(&pubkey, msg, &STANDARD.encode(&sig)).unwrap();
            // Tampered payload fails
            assert!(verify_minisign(&pubkey, b"tampered", &sig).is_err());
            // Wrong pubkey fails
            let (_, _, other_pk) = make_minisign_keypair(9);
            assert!(verify_minisign(&other_pk, msg, &sig).is_err());
        }
    }

    #[test]
    fn sanitize_relative_path_rejects_traversal_and_reserved() {
        assert_eq!(
            sanitize_relative_path("plugin.toml").unwrap(),
            PathBuf::from("plugin.toml")
        );
        assert_eq!(
            sanitize_relative_path("scripts/adapter.mjs").unwrap(),
            PathBuf::from("scripts/adapter.mjs")
        );
        assert!(sanitize_relative_path("../escape.toml").is_err());
        assert!(sanitize_relative_path("/abs/path").is_err());
        assert!(sanitize_relative_path("a\\b.toml").is_err());
        assert!(sanitize_relative_path(SOURCE_MARKER_FILE).is_err());
    }

    #[tokio::test]
    async fn signed_official_sync_install_overlay_and_uninstall_round_trip() {
        let (kp, key_id, pubkey) = make_minisign_keypair(42);
        let plugin_toml = r#"
name = "qoder-cn"
api_host = "patched-gateway.qoder.com.cn"
"#
        .to_owned();
        let file_sha = sha256_hex(plugin_toml.as_bytes());
        let index = VendorIndex {
            schema: 1,
            generated_at: Some(Utc::now()),
            vendors: vec![VendorIndexEntry {
                name: "qoder-cn".into(),
                version: "1.0.1".into(),
                display_name: Some("Qoder CN".into()),
                description: Some("Hot-patch gateway host".into()),
                kind: VendorCatalogKind::Overlay,
                min_hub_version: Some("0.3.25".into()),
                files: vec![VendorIndexFile {
                    path: "plugin.toml".into(),
                    url: "vendors/qoder-cn/plugin.toml".into(),
                    sha256: file_sha,
                }],
            }],
        };
        let index_bytes = serde_json::to_vec(&index).unwrap();
        let sig_text = sign_minisign(&kp, key_id, &index_bytes, true);

        let app = Router::new()
            .route(
                "/index.json",
                get({
                    let body = index_bytes.clone();
                    move || async move { body.clone() }
                }),
            )
            .route(
                "/index.json.sig",
                get({
                    let sig = sig_text.clone();
                    move || async move { sig.clone() }
                }),
            )
            .route(
                "/vendors/qoder-cn/plugin.toml",
                get({
                    let toml = plugin_toml.clone();
                    move || async move { toml.clone() }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let sources = VendorSources::with_sources(
            home.clone(),
            vec![SourceConfig {
                id: OFFICIAL_SOURCE_ID.into(),
                name: "Test Official".into(),
                url: format!("http://{addr}/index.json"),
                mirrors: Vec::new(),
                public_key: Some(pubkey),
                enabled: true,
                official: true,
            }],
        );
        let trust = PluginTrust::load(home.clone(), BTreeMap::new());
        let registry = PluginRegistry::from_sources(&BTreeMap::new(), &[]);
        let store: Arc<dyn crossagents_core::Store> =
            Arc::new(SqliteStore::open_in_memory().await.unwrap());
        let bus = Arc::new(EventBus::new(store));
        let accounts = Accounts::new(bus.clone(), vec![], home.join("accounts"));

        let synced = sources.sync(None, &trust).await.unwrap();
        assert_eq!(synced.sources.len(), 1);
        assert!(synced.sources[0].signature_verified);
        assert_eq!(synced.entries.len(), 1);
        assert_eq!(synced.entries[0].installed_version, None);

        let after_install = sources
            .install(
                OFFICIAL_SOURCE_ID,
                "qoder-cn",
                &trust,
                &registry,
                &accounts,
                &bus,
            )
            .await
            .unwrap();
        assert_eq!(
            after_install.entries[0].installed_version.as_deref(),
            Some("1.0.1")
        );
        assert!(!after_install.entries[0].update_available);
        assert_eq!(
            registry
                .config("qoder-cn")
                .and_then(|c| c.api_host)
                .as_deref(),
            Some("patched-gateway.qoder.com.cn")
        );

        let after_uninstall = sources
            .uninstall("qoder-cn", &trust, &registry, &accounts, &bus)
            .await
            .unwrap();
        assert_eq!(after_uninstall.entries[0].installed_version, None);
        // Reverts cleanly to built-in manifest
        assert_eq!(
            registry
                .config("qoder-cn")
                .and_then(|c| c.api_host)
                .as_deref(),
            Some("gateway.qoder.com.cn")
        );
    }
}
