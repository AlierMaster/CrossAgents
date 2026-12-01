import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";

const cn = path.basename(process.argv[1]) === "qodercn.mjs";
const model = cn ? "cn-model" : "intl-model";
const args = process.argv.slice(2);
const config = process.env[cn ? "QODERCN_CONFIG_DIR" : "QODER_CONFIG_DIR"];
const value = flag => args[args.indexOf(flag) + 1];

if (args[0] === "--version") {
  console.log("1.1.103");
  process.exit(0);
}
if (cn) {
  assert(!Object.keys(process.env).some(key => /^(QODER_|QODERCLI_)/i.test(key)));
  assert(!process.env.QODERCN_PERSONAL_ACCESS_TOKEN);
  assert(!Object.hasOwn(process.env, "QODERCN_SERVICE_ACCOUNT_KEY"));
} else {
  const key = "QODERCN_SERVICE_ACCOUNT_KEY";
  assert(!Object.keys(process.env).some(name => /^QODERCN_/i.test(name) && name.toUpperCase() !== key));
  if (args.includes("--session-id")) {
    assert(process.env[key] === "mock-explicit-legacy-key", "expected explicit legacy credential");
  } else if (args.includes("--resume")) {
    assert(!Object.hasOwn(process.env, key), "expected empty override to clear legacy credential");
  } else if (process.env.CROSSAGENTS_TEST_QODER_LEGACY_INHERITED === "1") {
    assert(process.env[key] === "mock-inherited-legacy-key", "expected inherited legacy credential");
  }
}
assert(config);
const loggedIn = path.join(config, "logged-in");
const modeFile = path.join(config, "login-mode");
const mode = fs.existsSync(modeFile) ? fs.readFileSync(modeFile, "utf8") : "";
if (args[0] === "login") {
  assert(cn);
  assert.equal(process.env.NO_BROWSER, "1");
  console.error("mock-private-stderr-token");
  console.log("mock-private-stdout-token");
  console.log("Open https://qoder.cn/device?challenge=mock-private-challenge");
  if (mode === "failure") process.exit(5);
  if (mode === "no-status") process.exit(0);
  const interval = setInterval(() => {
    if (fs.existsSync(path.join(config, "mock-browser-approved"))) {
      fs.writeFileSync(loggedIn, "");
      clearInterval(interval);
    }
  }, 10);
} else if (args[0] === "status") {
  assert.deepEqual(args, ["status", "-o", "json"]);
  console.log(JSON.stringify({
    logged_in: fs.existsSync(loggedIn),
    auth_error_message: "mock-private-status-token",
  }, null, 2));
} else if (args[0] === "--list-models") {
  assert(fs.existsSync(loggedIn));
  console.log(`MODEL\nRegion model (${model})`);
} else {
  assert(fs.existsSync(loggedIn));
  assert.equal(value("--output-format"), "stream-json");
  if (args.includes("--model")) assert.equal(value("--model"), model);
  if (args.includes("--session-id")) {
    assert.equal(value("--setting-sources"), "project,local");
    assert(args.includes("--strict-mcp-config"));
    const mcp = JSON.parse(value("--mcp-config")).mcpServers;
    assert.deepEqual(Object.keys(mcp), [model]);
    fs.writeFileSync(path.join(config, value("--session-id")), "");
  }
  if (args.includes("--resume")) {
    assert(fs.existsSync(path.join(config, value("--resume"))));
  }
  const lines = readline.createInterface({ input: process.stdin });
  for await (const line of lines) {
    const frame = JSON.parse(line);
    if (frame.type === "control_request") {
      const req = frame.request;
      if (req.subtype === "get_usage_info") assert(!cn);
      if (req.subtype === "set_model") assert.equal(req.model, model);
      console.log(JSON.stringify({
        type: "control_response",
        response: { subtype: "success", request_id: frame.request_id, response: {} },
      }));
    }
    if (frame.type === "user") {
      console.log(JSON.stringify({
        type: "result", subtype: "success", is_error: false, result: model,
      }));
    }
  }
}
