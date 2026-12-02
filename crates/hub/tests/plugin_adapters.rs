//! End-to-end hub integration tests for no-compile external plugin adapters:
//! - Snapshot & approval trust gate (preventing silent hijacking of built-in vendors)
//! - Out-of-process `account_adapter` hot-reloading and overriding a built-in provider
//! - Source edit invalidation until re-approved, and revoke falling back to built-in
//! - Out-of-process `protocol = "driver-rpc"` plugin pending -> approve -> live probe & turn

use std::path::Path;

use crossagents_api_types::{ListPluginsResponse, PluginTrustStatus};
use crossagents_hub::{HubConfig, Paths, RunningHub};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

struct TestHub {
    hub: RunningHub,
    client: Client,
    base: String,
    paths: Paths,
    _home: tempfile::TempDir,
}

impl TestHub {
    async fn start_with_files(setup: impl FnOnce(&Path)) -> Self {
        let home = tempfile::tempdir().unwrap();
        setup(home.path());
        let paths = Paths::new(home.path());
        let mut config = HubConfig::new(paths.clone(), 0);
        config.detect_accounts = false;
        let hub = crossagents_hub::start(config).await.unwrap();
        let base = format!("http://{}", hub.addr);
        Self {
            hub,
            client: Client::new(),
            base,
            paths,
            _home: home,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.get(self.url(path)).bearer_auth(&self.hub.token)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(self.url(path))
            .bearer_auth(&self.hub.token)
    }
}

const ACCOUNT_ADAPTER_V1: &str = r#"
const chunks = [];
process.stdin.on('data', c => chunks.push(c));
process.stdin.on('end', () => {
  const req = JSON.parse(Buffer.concat(chunks).toString('utf8'));
  if (req.op === 'status') {
    process.stdout.write(JSON.stringify({
      logged_in: true,
      email: 'ext-v1@example.com',
      plan: 'ext-plan-v1'
    }));
  } else if (req.op === 'models') {
    process.stdout.write(JSON.stringify([
      { id: 'ext-codex-v1', name: 'Ext Codex V1' }
    ]));
  } else if (req.op === 'sessions') {
    process.stdout.write('[]');
  } else if (req.op === 'agent_env') {
    process.stdout.write(JSON.stringify({ EXT_CODEX_HOME: req.account.home }));
  } else {
    process.stdout.write('{}');
  }
});
"#;

const ACCOUNT_ADAPTER_V2: &str = r#"
const chunks = [];
process.stdin.on('data', c => chunks.push(c));
process.stdin.on('end', () => {
  const req = JSON.parse(Buffer.concat(chunks).toString('utf8'));
  if (req.op === 'status') {
    process.stdout.write(JSON.stringify({
      logged_in: true,
      email: 'ext-v2@example.com',
      plan: 'ext-plan-v2'
    }));
  } else if (req.op === 'models') {
    process.stdout.write(JSON.stringify([
      { id: 'ext-codex-v2', name: 'Ext Codex V2' }
    ]));
  } else {
    process.stdout.write('[]');
  }
});
"#;

const DRIVER_RPC_SCRIPT: &str = r#"
import readline from 'node:readline';
let seq = 0;
let n = 0;
const send = (f) => process.stdout.write(JSON.stringify(f) + '\n');
send({
  t: 'register',
  epoch: `e-${process.pid}`,
  protocol: { major: 1, minor: 0 },
  plugins: [{
    name: 'ext-rpc',
    installed: true,
    version: '0.9.0',
    driver: 'driver-rpc',
    models: ['ext-rpc-fast'],
    efforts: ['low', 'high'],
    capabilities: { streaming: true, interrupt: true, resume: true, set_model: true }
  }]
});
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.t !== 'call') return;
  const { id, op } = msg;
  const ok = (reply) => send({ t: 'return', seq: ++seq, id, result: { t: 'ok', reply } });
  if (op.op === 'probe_cli') ok({ t: 'unit' });
  else if (op.op === 'cli_status') {
    ok({
      t: 'cli_status',
      status: {
        located: { argv: ['node', 'driver.mjs'], path: process.cwd(), source: 'path', version: '0.9.0' }
      }
    });
  } else if (op.op === 'open') {
    const handle = `h${++n}`;
    send({ t: 'event', seq: ++seq, session: handle, event: { kind: { t: 'started', session_id: `s-${handle}` } } });
    ok({ t: 'session', session: { handle, session_id: `s-${handle}` } });
  } else if (op.op === 'prompt') {
    send({ t: 'event', seq: ++seq, session: op.session, event: { kind: { t: 'output', stream: 'text', text: 'hello from ext-rpc' } } });
    ok({ t: 'turn', outcome: { stop_reason: 'end_turn', turn_id: 't1' } });
  } else {
    ok({ t: 'unit' });
  }
});
"#;

#[tokio::test]
async fn external_account_adapter_requires_approval_shadows_builtin_and_invalidates_on_edit() {
    let t = TestHub::start_with_files(|home| {
        let dir = home.join("plugins").join("codex");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            r#"
name = "codex"
verified = ["0.199"]
account_adapter = ["node", "adapter.mjs"]
"#,
        )
        .unwrap();
        std::fs::write(dir.join("adapter.mjs"), ACCOUNT_ADAPTER_V1).unwrap();
    })
    .await;

    // 1. Before approval: codex plugin shows trust.status = pending & overrides_builtin = true,
    //    and the built-in Codex account provider is NOT shadowed.
    let list: ListPluginsResponse = t
        .get("/v1/plugins")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex = list.plugins.iter().find(|p| p.name == "codex").unwrap();
    let trust = codex.trust.as_ref().expect("codex trust metadata");
    assert_eq!(trust.status, PluginTrustStatus::Pending);
    assert!(trust.overrides_builtin);
    let fp_v1 = trust
        .pending_fingerprint
        .clone()
        .expect("pending fingerprint");

    // Create a Codex account pointing at an empty isolated dir: built-in Codex reports logged_in=false.
    let acct_home = t._home.path().join("acct-codex");
    std::fs::create_dir_all(&acct_home).unwrap();
    let created = t
        .post("/v1/accounts")
        .json(&json!({
            "id": "codex-test",
            "provider": "codex",
            "label": "Test",
            "home": acct_home.display().to_string()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);

    let st_before: Value = t
        .get("/v1/accounts/codex-test/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        st_before["logged_in"], false,
        "unapproved external adapter must NOT run: {st_before}"
    );

    // 2. Approving with wrong fingerprint is refused with 409 Conflict.
    let bad = t
        .post("/v1/plugins/codex/approve")
        .json(&json!({ "fingerprint": "0".repeat(64) }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::CONFLICT);

    // 3. Approving with exact pending fingerprint hot-reloads & shadows built-in codex immediately.
    let approved = t
        .post("/v1/plugins/codex/approve")
        .json(&json!({ "fingerprint": fp_v1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(approved.status(), StatusCode::OK);
    let approved_body: Value = approved.json().await.unwrap();
    assert_eq!(approved_body["trust"]["status"], "approved");

    let st_v1: Value = t
        .get("/v1/accounts/codex-test/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_v1["logged_in"], true, "{st_v1}");
    assert_eq!(st_v1["email"], "ext-v1@example.com");
    assert_eq!(st_v1["plan"], "ext-plan-v1");

    let models_v1: Value = t
        .get("/v1/accounts/codex-test/models")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models_v1[0]["id"], "ext-codex-v1", "{models_v1}");

    // 4. Editing source + refresh invalidates approval until re-approved: built-in takes back over.
    std::fs::write(
        t.paths.plugins().join("codex").join("adapter.mjs"),
        ACCOUNT_ADAPTER_V2,
    )
    .unwrap();
    let refreshed = t.post("/v1/plugins/refresh").send().await.unwrap();
    assert_eq!(refreshed.status(), StatusCode::ACCEPTED);

    let list2: ListPluginsResponse = t
        .get("/v1/plugins")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex2 = list2.plugins.iter().find(|p| p.name == "codex").unwrap();
    let trust2 = codex2.trust.as_ref().unwrap();
    assert_eq!(trust2.status, PluginTrustStatus::Pending);
    let fp_v2 = trust2.pending_fingerprint.clone().unwrap();
    assert_ne!(fp_v2, fp_v1);

    let st_invalidated: Value = t
        .get("/v1/accounts/codex-test/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        st_invalidated["logged_in"], false,
        "edited adapter must not execute before re-approval: {st_invalidated}"
    );

    // 5. Re-approve v2 -> observes ext-v2; then revoke -> falls back to built-in codex.
    assert_eq!(
        t.post("/v1/plugins/codex/approve")
            .json(&json!({ "fingerprint": fp_v2 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let st_v2: Value = t
        .get("/v1/accounts/codex-test/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_v2["email"], "ext-v2@example.com");

    let revoked = t.post("/v1/plugins/codex/revoke").send().await.unwrap();
    assert_eq!(revoked.status(), StatusCode::OK);
    let st_revoked: Value = t
        .get("/v1/accounts/codex-test/status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_revoked["logged_in"], false);

    t.hub.shutdown();
    t.hub.wait().await.unwrap();
}

#[tokio::test]
async fn external_driver_rpc_plugin_is_gated_until_approved_then_runs_live_agent() {
    let t = TestHub::start_with_files(|home| {
        let dir = home.join("plugins").join("ext-rpc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            r#"
name = "ext-rpc"
display_name = "External RPC"
protocol = "driver-rpc"
command = ["node", "driver.mjs"]
models = ["ext-rpc-fast"]
"#,
        )
        .unwrap();
        std::fs::write(dir.join("driver.mjs"), DRIVER_RPC_SCRIPT).unwrap();
    })
    .await;

    // 1. Listed as pending in GET /v1/plugins, but cannot create an agent yet.
    let list: ListPluginsResponse = t
        .get("/v1/plugins")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pending = list.plugins.iter().find(|p| p.name == "ext-rpc").unwrap();
    let trust = pending.trust.as_ref().unwrap();
    assert_eq!(trust.status, PluginTrustStatus::Pending);
    assert!(!trust.overrides_builtin);
    let fp = trust.pending_fingerprint.clone().unwrap();

    let cwd = t._home.path().display().to_string();
    let refused = t
        .post("/v1/agents")
        .json(&json!({
            "name": "rpc-agent",
            "plugin": "ext-rpc",
            "model": "ext-rpc-fast",
            "role": "worker",
            "cwd": cwd
        }))
        .send()
        .await
        .unwrap();
    assert!(
        !refused.status().is_success(),
        "unapproved driver-rpc plugin must not allow creating agents: {}",
        refused.status()
    );

    // 2. Approve the snapshot -> hot-reloads into PluginRegistry -> agent creation & driver open work.
    let approved = t
        .post("/v1/plugins/ext-rpc/approve")
        .json(&json!({ "fingerprint": fp }))
        .send()
        .await
        .unwrap();
    assert_eq!(approved.status(), StatusCode::OK);
    assert!(t.hub.runtime.plugins().contains("ext-rpc"));

    let driver = t.hub.runtime.plugins().get("ext-rpc").unwrap();
    driver.probe_cli().await;
    let status = driver.cli_status().await.expect("driver-rpc cli_status");
    assert_eq!(
        status.located.as_ref().and_then(|l| l.version.as_deref()),
        Some("0.9.0")
    );

    let created = t
        .post("/v1/agents")
        .json(&json!({
            "name": "rpc-agent",
            "plugin": "ext-rpc",
            "model": "ext-rpc-fast",
            "role": "worker",
            "cwd": cwd
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);

    t.hub.shutdown();
    t.hub.wait().await.unwrap();
}
