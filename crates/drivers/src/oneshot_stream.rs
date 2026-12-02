//! Shared lifecycle base for one-process-per-turn streaming native drivers
//! (`cursor-native`, `gemini-native`, `with-native`).
//!
//! Each turn runs one CLI subprocess reading JSON lines from stdout while the CLI itself
//! persists conversation history under a session id. [`OneshotSession`] owns the shared
//! turn serialization, cancellation/shutdown coordination, stdin delivery, stdout reading,
//! process exit timeout, error reporting, and [`DriverSession`] implementation; each vendor
//! supplies only an [`OneshotAdapter`] for command building, line translation, usage, and
//! optional graceful cancel.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use crossagents_core::{
    CoreError, DriverSession, Prompt, SessionEvent, SessionEventKind, StopReason, TurnOutcome,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::launch::{ExitInfo, LaunchSpec, Launched, ProcessHandle};

/// Launch parameters for a single turn subprocess.
pub struct OneshotTurnLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub label: String,
    /// Optional stdin payload written immediately after launch before closing stdin.
    pub stdin: Option<String>,
}

/// Output of translating one stdout line from a turn subprocess.
pub enum OneshotLine {
    Events(Vec<SessionEvent>),
    Text(String),
    Ignored,
}

/// Final per-turn settlement produced by [`OneshotTurnState::finish`].
pub struct OneshotTurnResult {
    /// Known terminal stop reason reported by the CLI stream or exit code; `None` falls back
    /// to an error built from process exit status, plain text lines, and stderr.
    pub stop_reason: Option<StopReason>,
    pub turn_id: Option<String>,
    /// When true, cancellation takes precedence over any parsed `stop_reason`. When false,
    /// an already-completed turn (`StopReason::EndTurn` or `StopReason::Error`) wins over a
    /// late cancellation.
    pub cancelled_overrides_stop_reason: bool,
}

/// Mutable per-turn parser state created by [`OneshotAdapter::prepare_turn`].
pub trait OneshotTurnState: Send {
    fn on_line(&mut self, line: &str) -> OneshotLine;

    /// Called once stdout closes and the child exits; emits any end-of-turn warnings/usage
    /// and returns the turn's terminal outcome metadata.
    fn finish(
        self: Box<Self>,
        exit: Option<&ExitInfo>,
        cancelled: bool,
        events: &mpsc::UnboundedSender<SessionEvent>,
    ) -> OneshotTurnResult;
}

/// Vendor-specific hooks plugged into [`OneshotSession`].
#[async_trait]
pub trait OneshotAdapter: Send + Sync + 'static {
    fn session_id(&self) -> &str;
    /// CLI name used in process exit / error reports (e.g. `"Cursor agent"`, `"Gemini CLI"`).
    fn cli_label(&self) -> &'static str;
    /// Label used when reading stdout fails.
    fn output_label(&self) -> &'static str {
        self.cli_label()
    }
    fn exit_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn text_lines_limit(&self) -> usize {
        20
    }
    fn events(&self) -> &mpsc::UnboundedSender<SessionEvent>;

    fn prepare_turn(
        &self,
        prompt: &Prompt,
    ) -> Result<(OneshotTurnLaunch, Box<dyn OneshotTurnState>), CoreError>;

    /// Called if launching the subprocess fails before it starts.
    fn on_launch_error(&self) {}

    /// Stops an in-flight turn subprocess. Defaults to killing its process tree immediately.
    async fn stop_running(&self, process: &Arc<ProcessHandle>) {
        process.start_kill();
    }

    fn set_model(&self, model: Option<&str>, effort: Option<&str>) -> Result<(), CoreError>;

    /// Cleans up session-scoped temporary files on [`DriverSession::shutdown`].
    fn cleanup(&self) {}
}

/// Shared [`DriverSession`] implementation for one-process-per-turn streaming CLIs.
pub struct OneshotSession<A: OneshotAdapter> {
    adapter: A,
    turn: tokio::sync::Mutex<()>,
    running: Mutex<Option<Arc<ProcessHandle>>>,
    cancelled: AtomicBool,
    closed: AtomicBool,
}

impl<A: OneshotAdapter> OneshotSession<A> {
    pub fn with_adapter(adapter: A) -> Self {
        Self {
            adapter,
            turn: tokio::sync::Mutex::new(()),
            running: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }
    }

    pub fn adapter(&self) -> &A {
        &self.adapter
    }

    #[cfg(test)]
    pub(crate) fn has_running_process(&self) -> bool {
        self.running.lock().expect("running").is_some()
    }
}

impl<A: OneshotAdapter> std::ops::Deref for OneshotSession<A> {
    type Target = A;

    fn deref(&self) -> &Self::Target {
        &self.adapter
    }
}

impl<A: OneshotAdapter> OneshotSession<A> {

    fn emit(&self, kind: SessionEventKind) {
        let _ = self.adapter.events().send(kind.into());
    }

    async fn run(&self, prompt: &Prompt) -> Result<TurnOutcome, CoreError> {
        let _guard = self.turn.lock().await;
        if self.closed.load(Ordering::SeqCst) {
            return Err(CoreError::Agent("the session has ended".into()));
        }
        self.cancelled.store(false, Ordering::SeqCst);

        let (turn_launch, mut state) = self.adapter.prepare_turn(prompt)?;
        self.emit(SessionEventKind::TurnStarted { turn_id: None });

        let launched = crate::launch::launch(LaunchSpec {
            program: turn_launch.program,
            args: turn_launch.args,
            cwd: turn_launch.cwd,
            env: turn_launch.env,
            label: turn_launch.label,
            ..LaunchSpec::default()
        })
        .await;
        let Launched {
            mut stdin,
            stdout,
            stderr,
            process,
        } = match launched {
            Ok(launched) => launched,
            Err(err) => {
                self.adapter.on_launch_error();
                self.emit(SessionEventKind::Error {
                    message: err.to_string(),
                });
                self.emit(SessionEventKind::TurnCompleted {
                    turn_id: None,
                    stop_reason: StopReason::Error,
                });
                return Err(err);
            }
        };
        if let Some(payload) = turn_launch.stdin {
            let _ = stdin.write_all(payload.as_bytes()).await;
        }
        drop(stdin);

        let process = Arc::new(process);
        *self.running.lock().expect("running") = Some(process.clone());
        // An interrupt or shutdown may have arrived while `launch` awaited process creation.
        if self.cancelled.load(Ordering::SeqCst) || self.closed.load(Ordering::SeqCst) {
            process.start_kill();
        }

        let mut text_lines = Vec::new();
        let text_limit = self.adapter.text_lines_limit();
        let mut lines = BufReader::new(stdout).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => match state.on_line(&line) {
                    OneshotLine::Events(events) => {
                        for event in events {
                            let _ = self.adapter.events().send(event);
                        }
                    }
                    OneshotLine::Text(text) if text_lines.len() < text_limit => {
                        text_lines.push(text);
                    }
                    OneshotLine::Text(_) | OneshotLine::Ignored => {}
                },
                Ok(None) => break,
                Err(err) => {
                    let label = self.adapter.output_label();
                    tracing::debug!(%err, "{label}");
                    if text_lines.len() < text_limit {
                        text_lines.push(format!("{label}: {err}"));
                    }
                    break;
                }
            }
        }

        let exit = process.exit_within(self.adapter.exit_timeout()).await;
        if exit.is_none() {
            process.start_kill();
        }
        *self.running.lock().expect("running") = None;

        let cancelled = self.cancelled.load(Ordering::SeqCst);
        let result = state.finish(exit.as_ref(), cancelled, self.adapter.events());
        let stop_reason = if cancelled && result.cancelled_overrides_stop_reason {
            StopReason::Cancelled
        } else if let Some(reason) = result.stop_reason {
            reason
        } else if cancelled {
            StopReason::Cancelled
        } else {
            let cli = self.adapter.cli_label();
            let what = match &exit {
                Some(exit) => exit.describe(cli),
                None => format!("{cli} stopped answering"),
            };
            let message = if text_lines.is_empty() {
                stderr
                    .describe(&format!("{what} before the turn ended"))
                    .await
            } else {
                format!("{what}: {}", text_lines.join("\n"))
            };
            self.emit(SessionEventKind::Error { message });
            StopReason::Error
        };

        let turn_id = result.turn_id;
        self.emit(SessionEventKind::TurnCompleted {
            turn_id: turn_id.clone(),
            stop_reason,
        });
        Ok(TurnOutcome {
            stop_reason,
            turn_id,
        })
    }

    async fn stop(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let running = self.running.lock().expect("running").clone();
        if let Some(process) = running {
            self.adapter.stop_running(&process).await;
        }
    }
}

#[async_trait]
impl<A: OneshotAdapter> DriverSession for OneshotSession<A> {
    fn session_id(&self) -> &str {
        self.adapter.session_id()
    }

    async fn prompt(&self, text: &str) -> Result<TurnOutcome, CoreError> {
        self.run(&Prompt::text(text)).await
    }

    async fn prompt_with(&self, prompt: &Prompt) -> Result<TurnOutcome, CoreError> {
        self.run(prompt).await
    }

    async fn interrupt(&self) -> Result<(), CoreError> {
        self.stop().await;
        Ok(())
    }

    async fn suspend(&self) -> Result<(), CoreError> {
        if self.turn.try_lock().is_err() {
            return Err(CoreError::Agent("a turn is running".into()));
        }
        Ok(())
    }

    async fn set_model(&self, model: Option<&str>, effort: Option<&str>) -> Result<(), CoreError> {
        self.adapter.set_model(model, effort)
    }

    async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.stop().await;
        let _guard = self.turn.lock().await;
        self.adapter.cleanup();
    }
}
