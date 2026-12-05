use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use reqwest::Client;
use semver::Version;
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::{Hub, hub_home};

#[derive(Default)]
pub struct BundledHub {
    last_attempt: Mutex<Option<(Instant, Result<(), String>)>>,
}

impl BundledHub {
    pub async fn ensure_running(&self, client: &Client) -> Result<(), String> {
        let mut last_attempt = self.last_attempt.lock().await;
        if let Some((when, result)) = &*last_attempt
            && when.elapsed() < Duration::from_secs(if result.is_ok() { 5 } else { 30 })
        {
            return result.clone();
        }
        let healthy = if let Ok(hub) = Hub::discover().await
            && let Ok(url) = hub.base.join("/v1/info")
            && client
                .get(url)
                .bearer_auth(&hub.token)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
        {
            true
        } else {
            false
        };
        let result = tauri::async_runtime::spawn_blocking(move || {
            let replace = if healthy {
                let home = hub_home()?;
                // A bundled binary that cannot report its version leaves a healthy Hub alone.
                let Some(upgrade) = shipped_version().ok().and_then(|shipped| outdated(&home, &shipped))
                else {
                    return Ok(());
                };
                Some(upgrade)
            } else {
                None
            };
            start(replace)
        })
        .await
        .map_err(|err| err.to_string())
        .and_then(|result| result);
        *last_attempt = Some((Instant::now(), result.clone()));
        result
    }

    pub async fn use_shipped(&self) -> Result<(), String> {
        let mut last_attempt = self.last_attempt.lock().await;
        let result = tauri::async_runtime::spawn_blocking(|| {
            let home = hub_home()?;
            let hub = running(&home)
                .filter(|hub| inside(&hub.exe, &home.join("shadow")))
                .ok_or("当前运行的 Hub 不属于开发版本")?;
            start(Some(hub))
        })
        .await
        .map_err(|err| err.to_string())?;
        *last_attempt = None;
        result
    }

    pub async fn stop_all(&self) -> Result<(), String> {
        let mut last_attempt = self.last_attempt.lock().await;
        let result = tauri::async_runtime::spawn_blocking(|| {
            let home = hub_home()?;
            let shipped = shipped_executable()?;
            let output = run(&shipped, &["hub", "stop", "--agents"], Some(&home))
                .map_err(|err| err.to_string())?;
            if output.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).trim().into())
            }
        })
        .await
        .map_err(|err| err.to_string())?;
        // Keep relays from restarting a Hub while the desktop process exits.
        *last_attempt = Some((Instant::now(), Err("正在退出 CrossAgents".into())));
        result
    }
}

#[derive(Deserialize, PartialEq, Eq)]
struct Running {
    pid: u32,
    exe: PathBuf,
    version: String,
}

fn running(home: &Path) -> Option<Running> {
    serde_json::from_slice(&fs::read(home.join("hub.json")).ok()?).ok()
}

fn inside(file: &Path, base: &Path) -> bool {
    file.canonicalize()
        .ok()
        .zip(base.canonicalize().ok())
        .is_some_and(|(file, base)| file.starts_with(&base) && file != base)
}

/// The version the bundled Hub binary reports for itself. The desktop app's own version says
/// nothing about it: the two are released independently.
fn shipped_version() -> Result<Version, String> {
    let exe = shipped_executable()?;
    let version = version_of(&exe).map_err(|err| err.to_string())?;
    let version = version.ok_or("随附的 Hub 没有报告版本号")?;
    Version::parse(&version).map_err(|err| err.to_string())
}

/// The running Hub the bundled binary should replace: one installed under `<home>/bin` that is
/// older than it. A development Hub under `<home>/shadow` and a newer self-upgraded one stay.
fn outdated(home: &Path, shipped: &Version) -> Option<Running> {
    running(home).filter(|hub| {
        inside(&hub.exe, &home.join("bin"))
            && Version::parse(&hub.version).is_ok_and(|version| version < *shipped)
    })
}

pub async fn development_hub() -> Option<serde_json::Value> {
    tauri::async_runtime::spawn_blocking(|| {
        let home = hub_home().ok()?;
        let hub = running(&home)?;
        let shipped = shipped_version().ok()?;
        inside(&hub.exe, &home.join("shadow")).then(|| {
            serde_json::json!({
                "exe": hub.exe, "running": hub.version, "shipped": shipped.to_string(),
            })
        })
    })
    .await
    .ok()
    .flatten()
}

/// The Hub binary this desktop app ships: the `crossagents-hub` sidecar beside the app's own
/// executable. It is a build of its own, versioned apart from this app.
fn shipped_executable() -> Result<PathBuf, String> {
    Ok(std::env::current_exe()
        .map_err(|err| err.to_string())?
        .with_file_name(hub_sidecar()))
}

fn hub_sidecar() -> &'static str {
    if cfg!(windows) {
        "crossagents-hub.exe"
    } else {
        "crossagents-hub"
    }
}

fn start(replace: Option<Running>) -> Result<(), String> {
    let home = hub_home()?;
    let shipped = shipped_executable()?;
    let result = (|| -> std::io::Result<_> {
        let version = match version_of(&shipped)? {
            Some(version) => version,
            None => return Err(std::io::Error::other("invalid bundled Hub version")),
        };
        let exe = install(&shipped, &home, &version)?;
        // Cold start: if the Hub was previously self-upgraded to a newer binary under
        // `<home>/bin/<ver>/`, launch that newer binary instead of downgrading to the bundled
        // copy (falling back to the bundled binary if the upgraded one fails to start).
        if replace.is_none()
            && let Ok(shipped_ver) = Version::parse(&version)
            && let Some(newer) = newest_installed(&home, &shipped_ver)
        {
            if let Ok(output) = run(&newer, &["hub", "start"], Some(&home))
                && output.status.success()
            {
                return Ok(output);
            }
        }
        if replace
            .as_ref()
            .is_some_and(|expected| running(&home).as_ref() == Some(expected))
        {
            let stopped = run(&exe, &["hub", "stop"], Some(&home))?;
            if !stopped.status.success() {
                return Err(std::io::Error::other(
                    String::from_utf8_lossy(&stopped.stderr).trim(),
                ));
            }
        }
        run(&exe, &["hub", "start"], Some(&home))
    })()
    .map_err(|err| format!("无法启动随附的 Hub：{err}"))?;
    if result.status.success() {
        Ok(())
    } else {
        Err(format!(
            "无法启动随附的 Hub：{}",
            String::from_utf8_lossy(&result.stderr).trim()
        ))
    }
}

/// Returns the highest semver binary installed under `<home>/bin/<ver>/` that is strictly newer
/// than `shipped`, so cold-starting the desktop app after a reboot never downgrades a remotely
/// self-upgraded Hub.
fn newest_installed(home: &Path, shipped: &Version) -> Option<PathBuf> {
    let entries = fs::read_dir(home.join("bin")).ok()?;
    let mut best: Option<(Version, PathBuf)> = None;
    for entry in entries.flatten() {
        if !entry.file_type().ok().is_some_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            continue;
        };
        let Ok(ver) = Version::parse(text.trim_start_matches(['v', 'V'])) else {
            continue;
        };
        if ver <= *shipped {
            continue;
        }
        let exe = entry.path().join(hub_executable());
        if exe.is_file() && best.as_ref().is_none_or(|(cur, _)| ver > *cur) {
            best = Some((ver, exe));
        }
    }
    best.map(|(_, exe)| exe)
}

/// The name a Hub is installed under (`<home>/bin/<version>/`): a hub upgrades itself into
/// this name and older desktops look for it there, so it stays what it always was.
fn hub_executable() -> &'static str {
    if cfg!(windows) {
        "crossagents.exe"
    } else {
        "crossagents"
    }
}

/// The version a binary reports for itself, which is the last word of its `--version` line
/// (`crossagents-hub 0.4.0`) whatever the binary is called.
fn version_of(exe: &Path) -> std::io::Result<Option<String>> {
    let output = run(exe, &["--version"], None)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split_whitespace().next_back();
    Ok(version
        .filter(|value| {
            output.status.success()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
                && value.as_bytes().first().is_some_and(u8::is_ascii_digit)
        })
        .map(str::to_owned))
}

fn install(shipped: &Path, home: &Path, version: &str) -> std::io::Result<PathBuf> {
    let directory = home.join("bin").join(version);
    let target = directory.join(hub_executable());
    if target.is_file() {
        return Ok(target);
    }
    fs::create_dir_all(&directory)?;
    let partial = tempfile::NamedTempFile::new_in(&directory)?;
    fs::copy(shipped, partial.path())?;
    match partial.persist_noclobber(&target) {
        Ok(_) => Ok(target),
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists && target.is_file() => {
            Ok(target)
        }
        Err(err) => Err(err.error),
    }
}

fn run(exe: &Path, args: &[&str], home: Option<&Path>) -> std::io::Result<std::process::Output> {
    let mut command = Command::new(exe);
    command.args(args).stdin(Stdio::null());
    if let Some(home) = home {
        command.env("CROSSAGENTS_HOME", home);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    command.output()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_installed_prefers_strictly_newer_remote_upgrade_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let bin = home.join("bin");
        for ver in ["0.3.28", "0.3.29", "0.3.31", "0.3.30"] {
            let dir = bin.join(ver);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(hub_executable()), b"bin").unwrap();
        }
        // Empty version directory without the executable must be ignored.
        fs::create_dir_all(bin.join("0.9.0")).unwrap();

        let shipped = Version::parse("0.3.29").unwrap();
        assert_eq!(
            newest_installed(home, &shipped),
            Some(bin.join("0.3.31").join(hub_executable()))
        );
        let up_to_date = Version::parse("0.3.31").unwrap();
        assert_eq!(newest_installed(home, &up_to_date), None);
    }

    fn hub_json(home: &Path, exe: &Path, version: &str) {
        fs::write(
            home.join("hub.json"),
            serde_json::json!({ "pid": 1, "exe": exe, "version": version }).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn outdated_replaces_only_an_older_hub_installed_under_bin() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let exe = home.join("bin").join("0.3.29").join(hub_executable());
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"bin").unwrap();
        hub_json(home, &exe, "0.3.29");

        assert!(outdated(home, &Version::parse("0.3.30").unwrap()).is_some());
        // The bundled binary is the same version or older: the running Hub stays.
        assert!(outdated(home, &Version::parse("0.3.29").unwrap()).is_none());
        assert!(outdated(home, &Version::parse("0.3.28").unwrap()).is_none());
    }

    #[test]
    fn outdated_leaves_a_development_hub_and_an_unreadable_version_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dev = home.join("shadow").join("abc123").join(hub_executable());
        fs::create_dir_all(dev.parent().unwrap()).unwrap();
        fs::write(&dev, b"bin").unwrap();
        hub_json(home, &dev, "0.0.1");
        assert!(outdated(home, &Version::parse("9.9.9").unwrap()).is_none());

        let installed = home.join("bin").join("0.3.29").join(hub_executable());
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, b"bin").unwrap();
        hub_json(home, &installed, "not-a-version");
        assert!(outdated(home, &Version::parse("9.9.9").unwrap()).is_none());
    }
}
