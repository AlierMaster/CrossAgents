//! Snapshot & human-approval trust gate for external plugin directories (`<home>/plugins/`).
//!
//! External plugin directories that define executable adapters (`account_adapter`,
//! `protocol = "driver-rpc"`) or override a built-in vendor's commands must be snapshotted
//! read-only under `<home>/plugin-versions/<name>/<sha256>/` and explicitly approved by an
//! admin human before any adapter process runs or shadows a built-in vendor.
//!
//! Plain non-builtin ACP manifests and pure declarative overlays (e.g. patching `models` or
//! `verified`) load without requiring approval.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use crossagents_api_types::{PluginTrustInfo, PluginTrustStatus};
use crossagents_core::CoreError;
use crossagents_plugins::{ExternalAccountProvider, PluginConfig, PluginRegistry, manifest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::accounts::Accounts;
use crate::extensions::snapshot::{MAX_BYTES, metadata, remove};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct TrustRecord {
    #[serde(default)]
    approved_fingerprint: Option<String>,
    #[serde(default)]
    pending_fingerprint: Option<String>,
    #[serde(default)]
    auto_trust: bool,
}

#[derive(Debug, Clone)]
struct PendingExternal {
    config: PluginConfig,
    info: PluginTrustInfo,
}

#[derive(Default)]
struct State {
    records: BTreeMap<String, TrustRecord>,
    infos: BTreeMap<String, PluginTrustInfo>,
    /// External plugins that require trust and are NOT currently approved/loaded.
    pending_only: BTreeMap<String, PendingExternal>,
}

/// Manages `<home>/plugins/`, `<home>/plugin-versions/`, and `<home>/plugins-trust.json`.
pub struct PluginTrust {
    home: PathBuf,
    config_plugins: BTreeMap<String, PluginConfig>,
    state: Mutex<State>,
}

impl PluginTrust {
    pub fn load(home: PathBuf, config_plugins: BTreeMap<String, PluginConfig>) -> Self {
        let trust_file = home.join("plugins-trust.json");
        let mut records: BTreeMap<String, TrustRecord> = fs::read(&trust_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        records.retain(|name, rec| {
            crossagents_core::validate_slug(name).is_ok()
                && rec
                    .approved_fingerprint
                    .iter()
                    .chain(rec.pending_fingerprint.iter())
                    .all(|fp| valid_fingerprint(fp))
        });
        Self {
            home,
            config_plugins,
            state: Mutex::new(State {
                records,
                ..State::default()
            }),
        }
    }

    pub fn config_plugins(&self) -> &BTreeMap<String, PluginConfig> {
        &self.config_plugins
    }

    fn plugins_dir(&self) -> PathBuf {
        self.home.join("plugins")
    }

    fn versions_dir(&self) -> PathBuf {
        self.home.join("plugin-versions")
    }

    fn trust_file(&self) -> PathBuf {
        self.home.join("plugins-trust.json")
    }

    fn save(&self, records: &BTreeMap<String, TrustRecord>) -> Result<(), CoreError> {
        fs::create_dir_all(&self.home).map_err(storage)?;
        let tmp = self.home.join("plugins-trust.json.tmp");
        let bytes = serde_json::to_vec_pretty(records).map_err(storage)?;
        fs::write(&tmp, bytes)
            .and_then(|_| fs::rename(&tmp, self.trust_file()))
            .map_err(storage)
    }

    /// Scans `<home>/plugins/`, creates sealed read-only snapshots for trust-gated plugins,
    /// and returns `(trusted_directory_plugins, warnings)`.
    ///
    /// Approved trust-gated plugins are loaded strictly from their sealed snapshot directories
    /// under `<home>/plugin-versions/<name>/<fp>/` so source edits cannot affect live execution
    /// until explicitly re-approved.
    pub fn scan(&self) -> (Vec<(String, PluginConfig, PathBuf)>, Vec<String>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut trusted = Vec::new();
        let mut warnings = Vec::new();
        let mut next_infos = BTreeMap::new();
        let mut next_pending = BTreeMap::new();
        let mut dirty_records = false;

        let plugins_dir = self.plugins_dir();
        let mut dirs: Vec<PathBuf> = match fs::read_dir(&plugins_dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.join(manifest::MANIFEST).is_file())
                .collect(),
            Err(_) => Vec::new(),
        };
        dirs.sort();

        let mut seen = BTreeSet::new();
        for dir in dirs {
            let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if crossagents_core::validate_slug(&dir_name).is_err() {
                warnings.push(format!(
                    "{}: invalid plugin directory name {:?}",
                    dir.display(),
                    dir_name
                ));
                continue;
            }
            seen.insert(dir_name.clone());
            let overrides_builtin = crossagents_plugins::builtin::config(&dir_name).is_some();

            let (name, source_config, manifest_path) = match manifest::load_manifest_in(&dir) {
                Ok(parsed) => parsed,
                Err(err) => {
                    warnings.push(err.clone());
                    next_infos.insert(
                        dir_name.clone(),
                        PluginTrustInfo {
                            status: PluginTrustStatus::Error,
                            fingerprint: state
                                .records
                                .get(&dir_name)
                                .and_then(|r| r.approved_fingerprint.clone()),
                            pending_fingerprint: None,
                            auto_trust: state
                                .records
                                .get(&dir_name)
                                .is_some_and(|r| r.auto_trust),
                            overrides_builtin,
                            error: Some(err),
                        },
                    );
                    continue;
                }
            };

            if name != dir_name {
                let err = format!(
                    "{}: manifest name {:?} must match directory name {:?}",
                    manifest_path.display(),
                    name,
                    dir_name
                );
                warnings.push(err.clone());
                next_infos.insert(
                    dir_name.clone(),
                    PluginTrustInfo {
                        status: PluginTrustStatus::Error,
                        fingerprint: None,
                        pending_fingerprint: None,
                        auto_trust: false,
                        overrides_builtin,
                        error: Some(err),
                    },
                );
                continue;
            }

            if !source_config.requires_trust(overrides_builtin) {
                trusted.push((name, source_config, manifest_path));
                continue;
            }

            let snap = match snapshot_dir(&dir, &self.versions_dir().join(&name)) {
                Ok(snap) => snap,
                Err(err) => {
                    let msg = err.to_string();
                    warnings.push(format!("{}: {msg}", dir.display()));
                    let rec = state.records.get(&name);
                    let info = PluginTrustInfo {
                        status: PluginTrustStatus::Error,
                        fingerprint: rec.and_then(|r| r.approved_fingerprint.clone()),
                        pending_fingerprint: None,
                        auto_trust: rec.is_some_and(|r| r.auto_trust),
                        overrides_builtin,
                        error: Some(msg),
                    };
                    next_infos.insert(name.clone(), info.clone());
                    if !overrides_builtin {
                        next_pending.insert(
                            name,
                            PendingExternal {
                                config: source_config,
                                info,
                            },
                        );
                    }
                    continue;
                }
            };

            let rec = state.records.entry(name.clone()).or_default();
            if rec.auto_trust {
                if rec.approved_fingerprint.as_deref() != Some(snap.fingerprint.as_str())
                    || rec.pending_fingerprint.is_some()
                {
                    rec.approved_fingerprint = Some(snap.fingerprint.clone());
                    rec.pending_fingerprint = None;
                    dirty_records = true;
                }
            } else if rec.approved_fingerprint.as_deref() == Some(snap.fingerprint.as_str()) {
                if rec.pending_fingerprint.is_some() {
                    rec.pending_fingerprint = None;
                    dirty_records = true;
                }
            } else if rec.pending_fingerprint.as_deref() != Some(snap.fingerprint.as_str()) {
                rec.pending_fingerprint = Some(snap.fingerprint.clone());
                dirty_records = true;
            }

            let is_approved = rec.approved_fingerprint.as_deref() == Some(snap.fingerprint.as_str());
            let info = if is_approved {
                PluginTrustInfo {
                    status: PluginTrustStatus::Approved,
                    fingerprint: Some(snap.fingerprint.clone()),
                    pending_fingerprint: None,
                    auto_trust: rec.auto_trust,
                    overrides_builtin,
                    error: None,
                }
            } else {
                PluginTrustInfo {
                    status: PluginTrustStatus::Pending,
                    fingerprint: rec.approved_fingerprint.clone(),
                    pending_fingerprint: Some(snap.fingerprint.clone()),
                    auto_trust: rec.auto_trust,
                    overrides_builtin,
                    error: None,
                }
            };

            let keep: BTreeSet<String> = rec
                .approved_fingerprint
                .iter()
                .chain(rec.pending_fingerprint.iter())
                .cloned()
                .collect();
            prune_old_snapshots(&self.versions_dir().join(&name), &keep);

            if is_approved {
                match manifest::load_manifest_in(&snap.path) {
                    Ok(loaded) => {
                        trusted.push(loaded);
                        next_infos.insert(name, info);
                    }
                    Err(err) => {
                        warnings.push(err.clone());
                        let err_info = PluginTrustInfo {
                            status: PluginTrustStatus::Error,
                            error: Some(err),
                            ..info
                        };
                        next_infos.insert(name.clone(), err_info.clone());
                        if !overrides_builtin {
                            next_pending.insert(
                                name,
                                PendingExternal {
                                    config: source_config,
                                    info: err_info,
                                },
                            );
                        }
                    }
                }
            } else {
                next_infos.insert(name.clone(), info.clone());
                if !overrides_builtin {
                    next_pending.insert(
                        name,
                        PendingExternal {
                            config: source_config,
                            info,
                        },
                    );
                }
            }
        }

        // Clear stale pending pointers for directories that were removed.
        for (name, rec) in &mut state.records {
            if !seen.contains(name) && rec.pending_fingerprint.is_some() {
                rec.pending_fingerprint = None;
                dirty_records = true;
            }
        }

        if dirty_records && let Err(err) = self.save(&state.records) {
            tracing::warn!(%err, "cannot save plugins-trust.json");
        }
        state.infos = next_infos;
        state.pending_only = next_pending;
        (trusted, warnings)
    }

    /// Re-scans external plugins, hot-reloads `registry`, and refreshes external account
    /// providers on `accounts`. Returns `(changed_plugin_names, warnings)`.
    pub fn apply_reload(
        &self,
        registry: &PluginRegistry,
        accounts: &Accounts,
    ) -> (Vec<String>, Vec<String>) {
        let (trusted, warnings) = self.scan();
        let changed = registry.reload(&self.config_plugins, &trusted);
        sync_external_accounts(registry, accounts);
        (changed, warnings)
    }

    /// Approves the exact pending (or already approved) snapshot fingerprint for `name`.
    pub fn approve(&self, name: &str, fingerprint: &str) -> Result<PluginTrustInfo, CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        }
        if !valid_fingerprint(fingerprint) {
            return Err(CoreError::Conflict("invalid plugin fingerprint".into()));
        }
        // Re-scan first so we observe the latest source directory state.
        let _ = self.scan();
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(rec) = state.records.get_mut(name) else {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        };
        let matches_pending = rec.pending_fingerprint.as_deref() == Some(fingerprint);
        let matches_approved = rec.approved_fingerprint.as_deref() == Some(fingerprint);
        if !matches_pending && !matches_approved {
            return Err(CoreError::Conflict(format!(
                "fingerprint mismatch for plugin {name:?}: expected {:?}",
                rec.pending_fingerprint
                    .as_deref()
                    .or(rec.approved_fingerprint.as_deref())
            )));
        }
        let snap_path = self.versions_dir().join(name).join(fingerprint);
        let verified = hash_dir(&snap_path).map_err(|err| {
            CoreError::Conflict(format!("snapshot for plugin {name:?} is missing or corrupt: {err}"))
        })?;
        if verified != fingerprint {
            return Err(CoreError::Conflict(format!(
                "snapshot integrity check failed for plugin {name:?}"
            )));
        }
        rec.approved_fingerprint = Some(fingerprint.to_owned());
        rec.pending_fingerprint = None;
        self.save(&state.records)?;
        drop(state);

        let _ = self.scan();
        self.info(name).ok_or_else(|| CoreError::NotFound {
            kind: "plugin",
            id: name.to_owned(),
        })
    }

    /// Revokes approval (and auto-trust) for `name`, falling back to built-in or unloading it.
    pub fn revoke(&self, name: &str) -> Result<Option<PluginTrustInfo>, CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(rec) = state.records.get_mut(name) else {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        };
        rec.approved_fingerprint = None;
        rec.auto_trust = false;
        self.save(&state.records)?;
        drop(state);

        let _ = self.scan();
        Ok(self.info(name))
    }

    /// Enables or disables automatic approval on future source changes for `name`.
    pub fn set_auto_trust(&self, name: &str, auto_trust: bool) -> Result<PluginTrustInfo, CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        }
        let _ = self.scan();
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.infos.contains_key(name) && !state.records.contains_key(name) {
            return Err(CoreError::NotFound {
                kind: "plugin",
                id: name.to_owned(),
            });
        }
        let rec = state.records.entry(name.to_owned()).or_default();
        rec.auto_trust = auto_trust;
        if auto_trust && let Some(pending) = rec.pending_fingerprint.take() {
            rec.approved_fingerprint = Some(pending);
        }
        self.save(&state.records)?;
        drop(state);

        let _ = self.scan();
        self.info(name).ok_or_else(|| CoreError::NotFound {
            kind: "plugin",
            id: name.to_owned(),
        })
    }

    /// Approves the current source directory snapshot for `name` (used only after cryptographic
    /// verification of an official signed vendor source package installed by an admin).
    pub fn approve_current(&self, name: &str) -> Result<Option<PluginTrustInfo>, CoreError> {
        let _ = self.scan();
        let Some(info) = self.info(name) else {
            return Ok(None);
        };
        if let Some(fp) = info
            .pending_fingerprint
            .as_deref()
            .or(info.fingerprint.as_deref())
        {
            return self.approve(name, fp).map(Some);
        }
        Ok(Some(info))
    }

    /// Removes stored trust records and snapshots for an uninstalled external plugin directory.
    pub fn remove_record(&self, name: &str) -> Result<(), CoreError> {
        if crossagents_core::validate_slug(name).is_err() {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let removed = state.records.remove(name).is_some();
        state.infos.remove(name);
        state.pending_only.remove(name);
        if removed {
            self.save(&state.records)?;
        }
        drop(state);
        let snap_root = self.versions_dir().join(name);
        if snap_root.exists() {
            let _ = remove(&snap_root);
        }
        Ok(())
    }

    pub fn info(&self, name: &str) -> Option<PluginTrustInfo> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .infos
            .get(name)
            .cloned()
    }

    /// External (non-builtin) plugins that are currently pending approval or failed snapshot,
    /// returned so `GET /v1/plugins` can display them with their `pending_fingerprint`.
    pub fn pending_only(&self) -> Vec<(String, PluginConfig, PluginTrustInfo)> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_only
            .iter()
            .map(|(name, item)| (name.clone(), item.config.clone(), item.info.clone()))
            .collect()
    }
}

/// Builds [`ExternalAccountProvider`] instances from every active plugin configuration in
/// `registry` and updates `accounts`.
pub fn sync_external_accounts(registry: &PluginRegistry, accounts: &Accounts) {
    let mut external: BTreeMap<String, Arc<dyn crossagents_core::AccountProvider>> =
        BTreeMap::new();
    for (name, cfg) in registry.configs() {
        if let Some(provider) = ExternalAccountProvider::from_plugin(&name, &cfg) {
            external.insert(name, Arc::new(provider));
        }
    }
    accounts.set_external_providers(external);
}

struct Snapshot {
    fingerprint: String,
    path: PathBuf,
}

fn hash_dir(root: &Path) -> Result<String> {
    let files = metadata(root)?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    for (path, (len, _)) in &files {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update(len.to_le_bytes());
        let mut f = fs::File::open(root.join(path))?;
        let mut buf = [0u8; 65536];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            bytes += n as u64;
            ensure!(bytes <= MAX_BYTES, "plugin exceeds 50 MB");
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn snapshot_dir(source: &Path, versions: &Path) -> Result<Snapshot> {
    let before = metadata(source)?;
    fs::create_dir_all(versions)?;
    let tmp = versions.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&tmp)?;
    let result = (|| {
        let mut total = 0u64;
        for path in before.keys() {
            let src = source.join(path);
            ensure!(
                !fs::symlink_metadata(&src)?.file_type().is_symlink(),
                "symbolic link during copy"
            );
            let dest = tmp.join(path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut input = fs::File::open(&src)?.take(MAX_BYTES - total + 1);
            let copied = std::io::copy(&mut input, &mut fs::File::create(&dest)?)?;
            fs::set_permissions(&dest, input.get_ref().metadata()?.permissions())?;
            total += copied;
            ensure!(total <= MAX_BYTES, "plugin exceeds 50 MB");
        }
        ensure!(
            before == metadata(source)?,
            "plugin source changed while taking snapshot; retry"
        );
        let fingerprint = hash_dir(&tmp)?;
        seal(&tmp)?;
        let dest = versions.join(&fingerprint);
        if dest.exists() {
            ensure!(
                hash_dir(&dest)? == fingerprint,
                "existing plugin snapshot is corrupt"
            );
            remove(&tmp)?;
        } else {
            fs::rename(&tmp, &dest)?;
        }
        Ok(Snapshot {
            fingerprint,
            path: dest,
        })
    })();
    if tmp.exists() {
        let _ = remove(&tmp);
    }
    result
}

fn seal(path: &Path) -> Result<()> {
    if path.is_dir() {
        for e in fs::read_dir(path)? {
            seal(&e?.path())?;
        }
    }
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)?;
    Ok(())
}

fn prune_old_snapshots(versions: &Path, keep: &BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(versions) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(".tmp-") || keep.contains(name_str) {
            continue;
        }
        let _ = remove(&entry.path());
    }
}

fn valid_fingerprint(fp: &str) -> bool {
    fp.len() == 64 && fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn storage(err: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(err.to_string())
}
