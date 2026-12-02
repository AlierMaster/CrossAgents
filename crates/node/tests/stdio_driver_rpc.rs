//! End-to-end tests for out-of-process `driver-rpc` drivers over child stdio (`StdioTransport`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use crossagents_core::{
    Agent, AgentId, AgentStatus, DriverKind, ExitCause, NameSource, OutputStream,
    PermissionDecision, PermissionHandler, PermissionPolicy, PermissionRequest, Role,
    SessionEvent, SessionEventKind, SessionSpec, StopReason,
};
use crossagents_node::stdio_driver;
use tokio::sync::mpsc;

struct AllowAll(Arc<AtomicUsize>);

#[async_trait]
impl PermissionHandler for AllowAll {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        self.0.fetch_add(1, Ordering::SeqCst);
        PermissionDecision::Allow
    }
}

fn spec(
    plugin: &str,
    events: mpsc::UnboundedSender<SessionEvent>,
    permissions: Option<Arc<dyn PermissionHandler>>,
) -> SessionSpec {
    SessionSpec {
        agent: Agent {
            id: AgentId::new(),
            name: "rpc-worker".into(),
            name_source: NameSource::Chosen,
            plugin: plugin.into(),
            driver: Some("driver-rpc".into()),
            model: Some("rpc-v1".into()),
            node: None,
            role: Role::Worker,
            home: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            config: serde_json::Value::Null,
            status: AgentStatus::Idle,
            created_at: chrono::Utc::now(),
            profile: Default::default(),
            topic: None,
            archived_at: None,
        },
        mcp_servers: vec![],
        permission: PermissionPolicy::Guard,
        permissions,
        command: None,
        instructions: None,
        env: vec![],
        events,
    }
}

const MOCK_DRIVER_RPC_JS: &str = r#"
import readline from 'node:readline';
import fs from 'node:fs';
import path from 'node:path';

const bootFile = process.env.BOOT_MARKER;
if (bootFile) {
  const prev = fs.existsSync(bootFile) ? Number(fs.readFileSync(bootFile, 'utf8')) : 0;
  fs.writeFileSync(bootFile, String(prev + 1));
}

let seq = 0;
let nextSession = 0;
const pendingAsks = new Map();

function send(frame) {
  process.stdout.write(JSON.stringify(frame) + '\n');
}

send({
  t: 'register',
  epoch: `e-${process.pid}-${Date.now()}`,
  protocol: { major: 1, minor: 0 },
  plugins: [{
    name: 'demo-rpc',
    installed: true,
    version: '1.2.3',
    driver: 'driver-rpc',
    models: ['rpc-v1', 'rpc-v2'],
    efforts: ['low', 'high'],
    capabilities: {
      streaming: true,
      interrupt: true,
      mcp: true,
      resume: true,
      set_model: true,
      permission_callback: true
    }
  }]
});

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.t === 'answer') {
    const cb = pendingAsks.get(msg.id);
    if (cb) {
      pendingAsks.delete(msg.id);
      cb(msg.decision);
    }
    return;
  }
  if (msg.t !== 'call') return;
  const { id, op } = msg;
  const ok = (reply) => send({ t: 'return', seq: ++seq, id, result: { t: 'ok', reply } });

  if (op.op === 'probe_cli') {
    ok({ t: 'unit' });
  } else if (op.op === 'cli_status') {
    ok({
      t: 'cli_status',
      status: {
        located: {
          argv: ['node', 'driver.mjs'],
          path: path.join(process.cwd(), 'driver.mjs'),
          source: 'path',
          version: '1.2.3'
        },
        probing: false,
        can_upgrade: false
      }
    });
  } else if (op.op === 'open') {
    const handle = `h${++nextSession}`;
    send({
      t: 'event',
      seq: ++seq,
      session: handle,
      event: { kind: { t: 'started', session_id: `sid-${handle}` } }
    });
    ok({
      t: 'session',
      session: { handle, session_id: `sid-${handle}`, outlives_hub: false }
    });
  } else if (op.op === 'set_model') {
    ok({ t: 'unit' });
  } else if (op.op === 'shutdown') {
    ok({ t: 'unit' });
  } else if (op.op === 'prompt') {
    const text = op.prompt.text;
    if (text === 'CRASH') {
      process.stderr.write('simulated fatal boom\n');
      process.exit(42);
    }
    const askId = `ask-${++seq}`;
    pendingAsks.set(askId, (decision) => {
      send({
        t: 'event',
        seq: ++seq,
        session: op.session,
        event: {
          kind: {
            t: 'output',
            stream: 'text',
            text: `echo:${text}:${decision}`
          }
        }
      });
      ok({
        t: 'turn',
        outcome: { stop_reason: 'end_turn', turn_id: 't1' }
      });
    });
    send({
      t: 'ask',
      seq: ++seq,
      id: askId,
      session: op.session,
      request: {
        id: askId,
        turn_id: null,
        kind: 'tool',
        title: 'Run demo tool'
      }
    });
  } else {
    ok({ t: 'unit' });
  }
});
"#;

#[tokio::test]
async fn stdio_driver_rpc_lazy_probe_session_permissions_and_crash_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("driver.mjs");
    let marker_path = dir.path().join("boots.txt");
    std::fs::write(&script_path, MOCK_DRIVER_RPC_JS).unwrap();

    let driver = stdio_driver(
        "demo-rpc",
        DriverKind::DRIVER_RPC,
        vec!["node".into(), "driver.mjs".into()],
        Some(dir.path().to_path_buf()),
        vec![("BOOT_MARKER".into(), marker_path.display().to_string())],
        vec!["fallback-m".into()],
        vec![],
        false,
        Some("test-manifest".into()),
    );

    // 1. Lazy start: inspecting cli_status() or metadata must NOT spawn the child process.
    assert!(driver.cli_status().await.is_none());
    assert_eq!(driver.models(), ["fallback-m"]);
    assert!(!marker_path.exists(), "driver-rpc must not spawn before first call");

    // 2. probe_cli() spawns the child, negotiates Register, and populates CliStatus + models.
    driver.probe_cli().await;
    assert_eq!(std::fs::read_to_string(&marker_path).unwrap(), "1");
    let status = driver.cli_status().await.expect("cached cli_status after probe");
    assert_eq!(
        status.located.as_ref().and_then(|l| l.version.as_deref()),
        Some("1.2.3")
    );
    assert_eq!(status.described_by.as_deref(), Some("test-manifest"));
    assert_eq!(driver.models(), ["rpc-v1", "rpc-v2"]);
    assert_eq!(driver.model_efforts("rpc-v1"), Some(vec!["low".into(), "high".into()]));
    assert!(driver.capabilities().permission_callback);

    // 3. Full session lifecycle: open, set_model, prompt with Ask/Answer permission callback + Output.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let asks = Arc::new(AtomicUsize::new(0));
    let session = driver
        .open(spec("demo-rpc", tx, Some(Arc::new(AllowAll(asks.clone())))))
        .await
        .unwrap();
    assert_eq!(session.session_id(), "sid-h1");
    session.set_model(Some("rpc-v2"), Some("high")).await.unwrap();

    let outcome = session.prompt("hello").await.unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(asks.load(Ordering::SeqCst), 1);

    let mut saw_output = false;
    while let Ok(ev) = rx.try_recv() {
        if let SessionEventKind::Output {
            stream: OutputStream::Text,
            text,
        } = ev.kind
            && text == "echo:hello:allow"
        {
            saw_output = true;
        }
    }
    assert!(saw_output, "expected assistant output from driver-rpc");

    // 4. Child crash mid-prompt: pending call fails immediately with stderr detail and the
    //    session receives Exited { cause: Crashed }.
    let err = tokio::time::timeout(Duration::from_secs(5), session.prompt("CRASH"))
        .await
        .expect("prompt must fail promptly on child crash, not hang")
        .unwrap_err();
    let err_text = err.to_string();
    assert!(
        err_text.contains("simulated fatal boom") || err_text.contains("exited"),
        "unexpected crash error: {err_text}"
    );

    let mut saw_crashed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
            && let SessionEventKind::Exited {
                cause: Some(ExitCause::Crashed),
                ..
            } = ev.kind
        {
            saw_crashed = true;
            break;
        }
    }
    assert!(saw_crashed, "expected Exited(Crashed) event on session");
    drop(session);

    // Give the actor a brief moment to settle: since lazy_connect is on, it must NOT respawn
    // in the background while nobody is calling it.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        std::fs::read_to_string(&marker_path).unwrap(),
        "1",
        "must not respawn while idle"
    );

    // 5. Next open() cleanly respawns a fresh child process and succeeds.
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let session2 = driver
        .open(spec("demo-rpc", tx2, Some(Arc::new(AllowAll(asks.clone())))))
        .await
        .unwrap();
    let outcome2 = session2.prompt("recovered").await.unwrap();
    assert_eq!(outcome2.stop_reason, StopReason::EndTurn);
    assert_eq!(std::fs::read_to_string(&marker_path).unwrap(), "2");
    session2.shutdown().await;
}
