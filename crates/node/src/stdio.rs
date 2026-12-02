//! Child-process stdio transport for out-of-process `driver-rpc` plugins.
//!
//! A `driver-rpc` plugin is a regular executable launched with no shell; it speaks the same
//! JSON-line `node-proto` v1 protocol as a remote node (`ToHub::Register`, `ToNode::Call`,
//! `ToHub::Return`, `ToHub::Event`, `ToHub::Ask`, `ToNode::Answer`, `ToNode::Ack`) over its
//! stdin and stdout.
//!
//! Process management:
//! - Spawned via [`crossagents_core::process::spawn_tree_strict`] so the entire child process
//!   tree (Windows Job Object / Unix process group) is terminated cleanly when dropped.
//! - Sensitive hub/agent tokens are stripped from the child environment.
//! - Stdout lines are bounded to 32 MiB to prevent unbounded memory growth.
//! - Stderr is drained continuously into a bounded 64 KiB tail reported when the child exits.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use crossagents_core::process::{Tree, spawn_tree_strict};
use crossagents_core::{Capabilities, CliStatus, Driver, DriverKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::protocol::{PluginSnapshot, RegisterInfo};
use crate::remote::{DriverInfo, HubLink, RemoteDriver, RemoteNode, RemoteNodeOptions};
use crate::transport::{Transport, TransportError};

/// Maximum size of a single JSON-line frame read from a `driver-rpc` child process.
const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum bytes retained from the child's stderr tail for diagnostics.
const STDERR_TAIL_LIMIT: usize = 64 * 1024;
const ERROR_SNIPPET_LIMIT: usize = 600;

const STRIPPED_CHILD_ENV: &[&str] = &[
    "CROSSAGENTS_AGENT_TOKEN",
    "CROSSAGENTS_HUB_TOKEN",
    "CROSSAGENTS_READ_TOKEN",
    "CROSSAGENTS_TOKEN",
];

/// One running `driver-rpc` child process speaking `node-proto` JSON lines over stdio.
pub struct StdioTransport {
    stdin: AsyncMutex<ChildStdin>,
    stdout: AsyncMutex<BufReader<ChildStdout>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    exit_note: Arc<Mutex<Option<String>>>,
    tree: Mutex<Option<Tree>>,
    program: String,
}

impl StdioTransport {
    pub fn spawn(
        command: &[String],
        cwd: Option<&PathBuf>,
        env: &[(String, String)],
    ) -> Result<Self, TransportError> {
        let Some((program, args)) = command.split_first() else {
            return Err(TransportError("driver-rpc command is empty".into()));
        };
        let resolved = resolve_program(program);
        let mut cmd = Command::new(&resolved);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
            cmd.env("CROSSAGENTS_PLUGIN_DIR", dir);
        }
        for key in STRIPPED_CHILD_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let (mut child, tree) = spawn_tree_strict(&mut cmd)
            .map_err(|err| TransportError(format!("cannot spawn driver-rpc {program:?}: {err}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| TransportError("driver-rpc child missing stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TransportError("driver-rpc child missing stdout pipe".into()))?;
        let stderr = child.stderr.take();

        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        if let Some(mut stderr) = stderr {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut guard = tail.lock().unwrap_or_else(|p| p.into_inner());
                    guard.extend_from_slice(&buf[..n]);
                    if guard.len() > STDERR_TAIL_LIMIT {
                        let drain = guard.len() - STDERR_TAIL_LIMIT;
                        guard.drain(..drain);
                    }
                }
            });
        }

        let exit_note = Arc::new(Mutex::new(None));
        let exit_note_bg = exit_note.clone();
        let program_owned = program.clone();
        tokio::spawn(async move {
            let note = match child.wait().await {
                Ok(status) => match status.code() {
                    Some(code) => format!("driver-rpc {program_owned:?} exited with code {code}"),
                    None => format!("driver-rpc {program_owned:?} terminated by signal"),
                },
                Err(err) => format!("driver-rpc {program_owned:?} wait failed: {err}"),
            };
            *exit_note_bg.lock().unwrap_or_else(|p| p.into_inner()) = Some(note);
        });

        Ok(Self {
            stdin: AsyncMutex::new(stdin),
            stdout: AsyncMutex::new(BufReader::new(stdout)),
            stderr_tail,
            exit_note,
            tree: Mutex::new(Some(tree)),
            program: program.clone(),
        })
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if let Some(mut tree) = self.tree.lock().unwrap_or_else(|p| p.into_inner()).take() {
            tree.end();
            tree.kill();
        }
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send_line(&self, line: String) -> Result<(), TransportError> {
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| TransportError(format!("driver-rpc stdin write failed: {err}")))?;
        if !line.ends_with('\n') {
            stdin
                .write_all(b"\n")
                .await
                .map_err(|err| TransportError(format!("driver-rpc stdin newline failed: {err}")))?;
        }
        stdin
            .flush()
            .await
            .map_err(|err| TransportError(format!("driver-rpc stdin flush failed: {err}")))
    }

    async fn recv_line(&self) -> Option<String> {
        let mut stdout = self.stdout.lock().await;
        let mut buf = Vec::new();
        loop {
            let available = match stdout.fill_buf().await {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::warn!(program = %self.program, %err, "driver-rpc stdout read failed");
                    return None;
                }
            };
            if available.is_empty() {
                return if buf.is_empty() {
                    None
                } else {
                    Some(String::from_utf8_lossy(&buf).into_owned())
                };
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if buf.len().saturating_add(take) > MAX_LINE_BYTES {
                    *self.exit_note.lock().unwrap_or_else(|p| p.into_inner()) = Some(format!(
                        "driver-rpc {:?} frame exceeded {} bytes",
                        self.program, MAX_LINE_BYTES
                    ));
                    return None;
                }
                buf.extend_from_slice(&available[..take]);
                stdout.consume(take);
                return Some(String::from_utf8_lossy(&buf).into_owned());
            }
            let n = available.len();
            if buf.len().saturating_add(n) > MAX_LINE_BYTES {
                *self.exit_note.lock().unwrap_or_else(|p| p.into_inner()) = Some(format!(
                    "driver-rpc {:?} frame exceeded {} bytes",
                    self.program, MAX_LINE_BYTES
                ));
                return None;
            }
            buf.extend_from_slice(available);
            stdout.consume(n);
        }
    }

    fn last_error(&self) -> Option<String> {
        let exit = self
            .exit_note
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let stderr_bytes = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let stderr = trim_snippet(&String::from_utf8_lossy(&stderr_bytes));
        match (exit, stderr.is_empty()) {
            (Some(note), true) => Some(note),
            (Some(note), false) => Some(format!("{note}: {stderr}")),
            (None, false) => Some(format!("driver-rpc {:?} stderr: {stderr}", self.program)),
            (None, true) => None,
        }
    }
}

/// [`HubLink`] spawning a local `driver-rpc` child process on each connection.
pub struct StdioHubLink {
    command: Vec<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
}

impl StdioHubLink {
    pub fn new(command: Vec<String>, cwd: Option<PathBuf>, env: Vec<(String, String)>) -> Self {
        Self { command, cwd, env }
    }
}

#[async_trait]
impl HubLink for StdioHubLink {
    async fn connect(&self) -> Result<Arc<dyn Transport>, TransportError> {
        let transport = StdioTransport::spawn(&self.command, self.cwd.as_ref(), &self.env)?;
        Ok(Arc::new(transport))
    }
}

/// [`DriverInfo`] for a local `driver-rpc` plugin: answers non-session metadata immediately
/// from plugin defaults + the latest `Register` snapshot + cached [`CliStatus`] updated by
/// `probe_cli()`, without ever spawning the child synchronously on `GET /v1/plugins`.
pub struct StdioDriverInfo {
    name: String,
    kind: DriverKind,
    default_capabilities: Capabilities,
    default_models: Vec<String>,
    default_efforts: Vec<String>,
    pinned_models: bool,
    described_by: Option<String>,
    register_rx: watch::Receiver<Option<RegisterInfo>>,
    cli_status: Mutex<Option<CliStatus>>,
}

impl StdioDriverInfo {
    pub fn new(
        name: impl Into<String>,
        kind: DriverKind,
        default_models: Vec<String>,
        default_efforts: Vec<String>,
        pinned_models: bool,
        described_by: Option<String>,
        register_rx: watch::Receiver<Option<RegisterInfo>>,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            default_capabilities: Capabilities {
                streaming: true,
                interrupt: true,
                mcp: true,
                resume: true,
                set_model: true,
                ..Capabilities::default()
            },
            default_models,
            default_efforts,
            pinned_models,
            described_by,
            register_rx,
            cli_status: Mutex::new(None),
        }
    }

    fn plugin_snapshot(&self) -> Option<PluginSnapshot> {
        let reg = self.register_rx.borrow();
        let info = reg.as_ref()?;
        info.plugins
            .iter()
            .find(|p| p.name == self.name)
            .or_else(|| info.plugins.first())
            .cloned()
    }
}

#[async_trait]
impl DriverInfo for StdioDriverInfo {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> DriverKind {
        self.kind.clone()
    }

    fn capabilities(&self) -> Capabilities {
        self.plugin_snapshot()
            .and_then(|p| p.capabilities)
            .unwrap_or_else(|| self.default_capabilities.clone())
    }

    fn models(&self) -> Vec<String> {
        if self.pinned_models {
            return self.default_models.clone();
        }
        self.plugin_snapshot()
            .map(|p| p.models)
            .filter(|models| !models.is_empty())
            .unwrap_or_else(|| self.default_models.clone())
    }

    fn model_efforts(&self, model: &str) -> Option<Vec<String>> {
        if let Some(snap) = self.plugin_snapshot() {
            if let Some(levels) = snap.efforts_by_model.get(model) {
                return Some(levels.clone());
            }
            if !snap.efforts.is_empty() {
                return Some(snap.efforts);
            }
        }
        (!self.default_efforts.is_empty()).then(|| self.default_efforts.clone())
    }

    fn installed(&self) -> bool {
        if let Some(status) = self
            .cli_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            return status.located.is_some();
        }
        self.plugin_snapshot().map(|p| p.installed).unwrap_or(true)
    }

    async fn cli_status(&self) -> Option<CliStatus> {
        self.cli_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn fetch_cli_status_on_probe(&self) -> bool {
        true
    }

    fn on_cli_status(&self, status: Option<CliStatus>) {
        let mut status = status;
        if let Some(s) = status.as_mut()
            && s.described_by.is_none()
        {
            s.described_by = self.described_by.clone();
        }
        *self.cli_status.lock().unwrap_or_else(|p| p.into_inner()) = status;
    }
}

/// Builds a ready-to-use out-of-process `driver-rpc` [`Driver`] speaking `node-proto` v1 over
/// child stdio with lazy startup and immediate crash notification.
#[allow(clippy::too_many_arguments)]
pub fn stdio_driver(
    plugin_name: impl Into<String>,
    kind: DriverKind,
    command: Vec<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
    default_models: Vec<String>,
    default_efforts: Vec<String>,
    pinned_models: bool,
    described_by: Option<String>,
) -> Arc<dyn Driver> {
    let plugin_name = plugin_name.into();
    let link = Arc::new(StdioHubLink::new(command, cwd, env));
    let node = Arc::new(RemoteNode::with_options(
        link,
        RemoteNodeOptions::local_process(),
    ));
    let info = Arc::new(StdioDriverInfo::new(
        plugin_name.clone(),
        kind.clone(),
        default_models,
        default_efforts,
        pinned_models,
        described_by,
        node.watch_register(),
    ));
    Arc::new(RemoteDriver::new(node, plugin_name, Some(kind), info))
}

fn resolve_program(program: &str) -> PathBuf {
    let path = PathBuf::from(program);
    if !cfg!(windows) || path.extension().is_some() || path.components().count() > 1 {
        return path;
    }
    if let Some(dirs) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&dirs) {
            for ext in ["exe", "cmd", "bat"] {
                let candidate = dir.join(program).with_extension(ext);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    path
}

fn trim_snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= ERROR_SNIPPET_LIMIT {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(ERROR_SNIPPET_LIMIT).collect::<String>() + "..."
    }
}
