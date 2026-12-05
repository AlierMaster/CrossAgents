<div align="center">
  <img src="docs/brand/crossagents-mark.svg" width="72" height="72" alt="CrossAgents Logo" />
  <h1>CrossAgents</h1>
  <p><strong>A Local-First Orchestration OS & Multi-Node Desktop Workbench for Coding Agents</strong></p>
  <p>Strong models plan & review · Fast models build in isolated Git worktrees · Multi-machine dispatch · 3-mode desktop shell</p>
  <p>
    <a href="README.md">简体中文</a> ·
    <a href="https://github.com/L1nkkkk/CrossAgents-releases/releases/latest">Download Releases</a> ·
    <a href="docs/DESIGN.md">Architecture</a> ·
    <a href="docs/AGENT-WORKSPACE.md">Workspace Model</a> ·
    <a href="docs/MULTI-NODE.md">Multi-Node</a> ·
    <a href="docs/EXTENSIONS.md">Extensions</a>
  </p>
</div>

---

CrossAgents is a local-first multi-agent coding orchestrator and Tauri desktop workbench. It lets you combine coding agents across vendors, subscription tiers, and even separate machines in a single workflow: **use frontier models for architecture, task decomposition, multi-model Council debates, and code review, while dispatching cost-effective or separate-quota models to build in parallel**.

Every task runs in its own isolated `git worktree`. When an agent finishes a task, the local `hub` executes your repository's verification commands itself—automatically sending failures back for retry, escalating to stronger models when needed, and merging verified changes into an integration branch for your final approval.

![CrossAgents Efficiency Workbench](docs/screens/showcase/workbench-dark.png)

## Visual Showcase

### Three-Mode Desktop Shell & Cross-Machine Node Control

Switch seamlessly between **Efficiency Mode (Full Workbench)**, **Classic Mode (Narrow QQ-style side panel with native DWM-VSync edge-dock drawer)**, and **Mini HUD (Always-on-top floating monitor)** via `Alt+Shift+1 / 2 / 3`. Classic Mode includes a floating multi-node switcher, vertical OS node dock, full-parity New Session composer, and in-pane live chat.

<table>
  <tr>
    <td align="center" width="35%">
      <img src="docs/screens/showcase/classic-nodes.png" alt="Classic narrow panel with multi-node switcher" /><br />
      <sub><strong>Classic Mode · Multi-Node Popover & Rail Dock</strong><br />Windows centre + macOS / Linux remote nodes at a glance</sub>
    </td>
    <td align="center" width="35%">
      <img src="docs/screens/showcase/classic-new-session.png" alt="Classic full-featured new session composer" /><br />
      <sub><strong>Classic Mode · Full-Parity New Session</strong><br />Chat / Work, node, directory browser, models, effort & attachments</sub>
    </td>
    <td align="center" width="30%">
      <img src="docs/screens/showcase/mini-hud.png" alt="Mini always-on-top floating HUD" /><br />
      <sub><strong>Mini HUD · Always-On-Top Overlay</strong><br />Auto-fade opacity with live cross-node run status</sub>
    </td>
  </tr>
</table>

### Parallel Multi-Agent Swimlanes & Git Worktree Isolation

Track every worker's lifecycle in real time: task dispatch, commits, deterministic Hub verification passes/failures, automatic retries, quota-based rerouting, context compaction, and human approval checkpoints.

![CrossAgents Multi-Agent Swimlane](docs/screens/showcase/swimlane-dark.png)

### Multi-Model Council (Parallel & 2-Round Debate)

Convene 2–5 models or teammates directly from any session for independent parallel opinions or a 2-round cross-critique debate—each with an optional custom perspective—and feed the synthesized digest straight back into your conversation.

![CrossAgents Multi-Model Council](docs/screens/showcase/council-modal.png)

### Multi-Account Quota & Token Cost Analytics

Manage multiple isolated vendor accounts side by side with live quota windows, cache-hit metrics, and token / API-equivalent cost breakdowns by model, source, agent, or run.

![CrossAgents Usage and Quota](docs/screens/showcase/usage-dark.png)

---

## Key Features

- **Three-Mode Native Desktop Shell (Tauri)**:
  - **Efficiency Mode**: Full multi-pane workbench with split views, commit graphs, diffs, and workspace file inspector.
  - **Classic Mode**: Narrow floating panel with full-featured in-pane New Session & Chat, vertical OS Node Dock, and native Windows `DwmFlush()` display-refresh edge-dock drawer (zero Aero Snap deformation).
  - **Mini HUD**: Compact always-on-top overlay with collapsible status pill, opacity presets, and blur auto-fade.
- **Cross-Platform Multi-Node Execution (Windows / macOS / Linux)**: Control your local hub alongside connected remote `crossagents node run` daemons (with built-in NAT traversal, WebRTC P2P relay, and remote directory browsing) from one unified UI.
- **Peer Agents & Deterministic Worktree Verification**: The `hub` contains no LLM of its own—it enforces deterministic scheduling, `git worktree` isolation, `setup` scripts, and path-filtered `checks` declared in [`crossagents.toml`](crossagents.toml). Standalone chats also support one-click isolated Git worktrees.
- **Hub-Managed Background Jobs & Automatic Wakeups**: Long-running builds, tests, or release scripts launched via `job_start` or `crossagents exec --bg` are owned directly by the Hub—surviving turn boundaries, image turns, model switches, and CLI restarts. The GUI shows a live continuous-running status bar with tail logs and stop controls, and the Hub automatically wakes the owning session with exit code and output tail upon completion.
- **Multi-Model Council, Batch Step Compression & `@session` References**: Run 2–5 seat cross-model consultations; compress consecutive edits/reads into expandable batch rows with zero extra token cost; attach read-only past sessions via `@session` or drag-and-drop.
- **Persistent Agent Hosts & Zero-Downtime Takeover**: Each agent runs inside a dedicated `runtime-host` process that outlives both the GUI and the `hub`. Restarting or upgrading the `hub` never interrupts an active coding turn; the new `hub` re-adopts running hosts and replays buffered output (see [Process Supervision](docs/PROCESS-SUPERVISION.md)).
- **Native Vendor Drivers + Universal ACP Fallback**: First-class native drivers unlock session resumption, branching, rollback, image/PDF attachments, structured per-turn diffs, and live quota inspection. Any agent speaking [ACP (Agent Client Protocol)](https://agentclientprotocol.com) plugs in via config with zero code changes.
- **Built-in Controlled Browser & Human Takeover**: Through built-in GUI browser tabs and Chrome bridge integration, agents invoke `browser_*` tools to read accessibility snapshots, click, type, and take screenshots—with prompt-injection boundaries and instant human takeover (see [Browser Docs](docs/BROWSER.md)).
- **Zero-Compile Hot-Reloadable Extensions & Knowledge Base**: Drop manifests/scripts into `~/.crossagents/extensions/` to add custom tools, prompt appendices, streaming rules, event hooks, background services, and custom GUI panels (see [Extensions Docs](docs/EXTENSIONS.md)). Built-in `Expertise` profiles and `Lessons` let subsequent agents inherit architectural conventions and debugging history automatically.

## Supported Agent Drivers

| Plugin / Vendor | Default Driver | Integration & Capabilities |
|---|---|---|
| **Claude Code** | `claude-native` | `claude -p` (`stream-json` control protocol); auto-discovers `PATH`, `~/.local/bin/claude`, or bundled binary; multi-account & live quota |
| **Codex** | `codex-native` | `codex app-server` protocol; multi-account login, one-click local Codex session import & live quota queries |
| **Antigravity CLI** | `antigravity-native` | Persistent `agy` `stream-json` protocol; Google AI Pro / Ultra login, adaptive reasoning effort, native image & PDF attachment support without tearing down background tasks |
| **Gemini CLI** | `gemini-native` | Native session & streaming driver; can also switch to `--experimental-acp` via `acp-generic` |
| **Cursor CLI** | `cursor-native` | Native Cursor CLI sessions, reasoning variant pickers, permission controls & workspace ops |
| **Qoder CLI** | `qoder-native` | `qodercli -p` (`stream-json`) with resume, cross-directory continuation, branching, approvals, context breakdown & quota; keeps `qodercli --acp` fallback |
| **CodeBuddy / With** | `codebuddy-native` / `with-native` | Tencent CodeBuddy CLI (including [CN / i18n site isolation](docs/CODEBUDDY-SITES.md)) and With CLI |
| **Any ACP Agent** | `acp-generic` | Any agent implementing [ACP](https://agentclientprotocol.com) (e.g., Goose) via `config.toml` or plugin manifests |

## Download & Installation

Prebuilt installers are published on [CrossAgents-releases](https://github.com/L1nkkkk/CrossAgents-releases/releases/latest):

| Platform | Package | Notes |
|---|---|---|
| **Windows (x64)** | `CrossAgents-Tauri-<version>-x64-setup.exe` | **Recommended**. Tauri desktop installer bundling a matching `hub` binary with automatic startup and signed in-app auto-updates |
| **macOS (Apple Silicon)** | `CrossAgents-<version>-arm64.dmg` / `.zip` | Desktop GUI client (ad-hoc signed); connects to a locally built `hub` or a remote `hub` (see [macOS Install Guide](docs/INSTALL-MAC.md)) |
| **macOS (Intel) / Linux** | Build from source | See [Building from Source](#building-from-source) below; can also run `crossagents node run` as a remote execution node |

## Quick Start

### Option 1: Desktop GUI (Recommended)

On Windows, launch CrossAgents directly—the bundled `hub` starts in the background automatically:

1. **Add Accounts & Projects**: Open a project repository (or start a standalone chat) and connect your Claude Code, Codex, Antigravity, Gemini, Cursor, or Qoder accounts.
2. **Direct Chat or Orchestrated Work**:
   - **Direct Chat**: Pick node, folder, model, and reasoning effort. Supports image/PDF attachments, `@session` drag-and-drop context references, isolated Git worktrees, and Multi-Model Council consultations; every turn shows file-change stats and batch-compressed tool steps.
   - **Orchestrated Work**: Start a Work run to have a lead model plan tasks, dispatch workers across isolated worktrees, verify via Hub checks & code review, and merge verified results back into your workspace.
3. **Switch Window Modes Anytime**: Use **Efficiency Mode** (`Alt+Shift+1`) for deep work, **Classic Edge-Dock Panel** (`Alt+Shift+2`) beside your editor, and **Mini HUD** (`Alt+Shift+3`) while monitoring long-running background jobs.

### Option 2: Command-Line Interface (CLI)

Use the interactive setup wizard to check your environment, sign in, inspect quotas, and register teammates:

```sh
# Guided Codex onboarding (env check → account selection/login → quota check → model pick → agent creation)
crossagents setup codex
```

Or start the `hub` and orchestrate runs manually. The `hub` is a separate binary, `crossagents-hub` (it sits beside the CLI, and `crossagents hub …` runs it), with a version line of its own: it can be upgraded without reinstalling the desktop app:

```sh
# 1. Start the background hub
crossagents hub start

# 2. Register agent collaborators in your Git repository
crossagents agent add leo  --plugin claude --model opus  --cwd ~/proj
crossagents agent add iris --plugin claude --model haiku --cwd ~/proj

# 3. Start an orchestrated run (leo leads planning, iris executes tasks in parallel)
crossagents run "Add OAuth2 login and integration tests" --planner leo --worker iris

# 4. Inspect, approve, and track progress
crossagents run show <run-id>          # Review the submitted task plan
crossagents run approve <run-id>       # Approve plan to dispatch worktrees, verify, and merge
crossagents run show <run-id> -v       # Track task states; -v shows verification output & diffs

# 5. Merge the verified integration branch into your working branch
git merge crossagents/<run-id>
```

#### Common CLI Commands

```sh
# Direct interaction & turn diffs
crossagents send leo "Explain the scheduler lock design" --wait --file docs/DESIGN.md
crossagents attach leo                              # Live interactive terminal attachment
crossagents session diff leo --turn 3               # View full git diff produced by turn #3

# Multi-node execution & Hub-managed background jobs
crossagents node run --hub <hub-url> --token <node-token>   # Connect a macOS / Linux node to the centre Hub
crossagents exec --bg --label "Release build" -- cargo build --release  # Hub-managed background job with auto-wakeup

# Inspect Work groups and multi-round history
crossagents work ls
crossagents work show <work-id>

# Advanced orchestration flags
crossagents run "Refactor database layer" --planner leo --worker iris \
  --reviewer orion \                                # Require code review by orion after checks pass
  --escalate leo \                                  # Escalate to leo in the same worktree after repeated failures
  --max-parallel 3 \                                # Max concurrent tasks (overlapping file scopes serialize automatically)
  --continue-run                                    # Enable bounded automatic wakeups when stalled

# Multi-account & token usage
crossagents account ls
crossagents account add codex-work                  # Create an isolated vendor account profile
crossagents account login codex-work                # Sign in via browser
crossagents account status codex-work               # Live plan, rate-limit windows, reset times & balance
crossagents usage --by model                        # Breakdown usage by role / model / agent / run

# Observability & troubleshooting
crossagents hub status                              # Inspect background runtime hosts, active sessions & errors
crossagents events --follow                         # Stream live SSE events
crossagents events --log                            # Read persisted daily JSONL event logs (works when hub is stopped)
crossagents lessons ls                              # Browse recorded project troubleshooting lessons
```

Every CLI command supports `--json` for structured machine-readable output.

## How It Works

```mermaid
flowchart TD
    User["User (Efficiency / Classic Dock / Mini HUD / CLI)"] -->|"Set goal / Start Work"| Lead["Lead Session (Frontier Model)"]
    Lead -->|"Submit plan (plan_submit)"| Hub["Local Hub (Model-Free Deterministic Kernel + Job Manager)"]
    Hub -->|"Spawn isolated Git Worktree per task"| Worker["Worker Sessions 1..N (Local or Remote Nodes)"]
    Worker -->|"Complete task (task_complete)"| Verify["Hub runs verification suite (crossagents.toml checks)"]
    Verify -->|"Failed: return output for retry"| Worker
    Verify -->|"Repeated failures: escalate"| Escalate["Escalation Session"]
    Verify -->|"Passed"| Review["(Optional) Reviewer Session"]
    Review -->|"Request changes"| Worker
    Review -->|"Approved: merge into crossagents/run branch"| Done["Ready to land into workspace"]
```

1. **The Hub Does Not Think—It Enforces Rules**: All reasoning, planning, and code review happen inside agent sessions. The `hub` manages Git worktrees, mounts role-scoped MCP collaboration tools, supervises long-running background jobs, executes verification commands, and drives the state machine.
2. **Self-Describing Repository Checks (`crossagents.toml`)**: Place a `crossagents.toml` at your repository root to declare per-worktree bootstrap commands (`setup`) and pre-merge verification checks (`checks`, triggered conditionally by changed `paths`):

```toml
[run]
setup = [
    { command = "npm ci", dir = "apps/gui", paths = ["apps/gui/package.json"] },
]
checks = [
    { command = "cargo test --workspace", paths = ["crates", "Cargo.toml"] },
    { command = "npm --prefix apps/gui run typecheck", paths = ["apps/gui"] },
]
timeout_secs = 1800
```

3. **Three-Tier Credentials & Local Security Boundary**: The `hub` binds strictly to `127.0.0.1` by default. API access is partitioned into `read`, `write`, and `admin` credentials. Each agent session receives a scoped token restricted to `/v1/me*` endpoints, preventing privilege escalation. The Tauri desktop webview communicates with its Rust backend through an explicit method-and-path allowlist, keeping tokens out of the webview context (see [API Auth & Access Levels](docs/API-AUTH.md)).

## Global Configuration & Custom Plugins

Local state and configuration live under `~/.crossagents/` (override with `CROSSAGENTS_HOME`). Configure ports, override binary paths, or register ACP agents in `~/.crossagents/config.toml`:

```toml
[hub]
port = 7420

# Override built-in plugin binary path (auto-detected if omitted)
[plugins.claude]
native_command = ["C:/tools/claude.exe"]

# Switch a built-in plugin to the generic ACP driver
[plugins.gemini]
command = ["gemini", "--experimental-acp"]
driver = "acp-generic"
```

You can also register custom ACP agents via directory manifests at `~/.crossagents/plugins/<name>/plugin.toml`:

```toml
name = "my-agent"
protocol = "acp"
command = ["./bin/my-agent", "--acp"]
models = ["fast", "smart"]
```

> **Windows Proxy Note**: Claude Code does not read the Windows system proxy by default. When `HTTPS_PROXY` is unset in the `hub` environment, `hub` automatically forwards the Windows system proxy to child agent processes (excluding loopback addresses).

## Building from Source

### Prerequisites

- **Rust Toolchain**: Latest stable Rust (`cargo`, `rustfmt`, `clippy`)
- **Node.js**: Node.js 20+ and `npm` (for `apps/gui`)
- **Git**: 2.30+ (with `git worktree` support)

### Build & Run

```sh
# 1. Build CLI and Hub
cargo build --release
# Binary is produced at target/release/crossagents (or crossagents.exe)

# 2. Run the Desktop GUI in development mode (Tauri)
cd apps/gui
npm install
npm run tauri:dev          # Launch Tauri dev window with hot reload
npm run preview:mock       # Preview UI in browser with built-in mock scenarios (no hub required)
npm run tauri:bundle       # Package Tauri desktop application with bundled hub
```

### Testing

The workspace includes a programmable mock agent (`crates/mock-agent`) that exercises the full orchestration pipeline—planning, worktree dispatch, verification retries, merges, and `hub` restart takeover—without requiring any LLM API keys or external accounts:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib -j 4            # All Rust unit tests (~1 min)
cargo test -p crossagents-hub --test api -j 4 # Hub HTTP API integration tests
cargo test --manifest-path apps/gui/src-tauri/Cargo.toml -j 4

# Frontend typecheck and unit tests
npm --prefix apps/gui run typecheck
npm --prefix apps/gui test
```

When modifying shared API types in `crates/api-types`, run `cargo test -p crossagents-api-types -j 4` to regenerate TypeScript bindings under `bindings/`.

## Architecture & Design Docs

- [System Architecture (DESIGN.md)](docs/DESIGN.md): Control plane vs. execution plane, state machines, and driver traits
- [Peer Agents & Project Sidebar (AGENT-WORKSPACE.md)](docs/AGENT-WORKSPACE.md): Dynamic task responsibilities and workspace navigation
- [Session-First Workflow (SESSION-FIRST.md)](docs/SESSION-FIRST.md): Bridging conversational sessions with multi-round orchestrated runs
- [Process Supervision & Takeover (PROCESS-SUPERVISION.md)](docs/PROCESS-SUPERVISION.md): `runtime-host` lifecycle, output buffering, and Windows Job Objects
- [Extension System (EXTENSIONS.md)](docs/EXTENSIONS.md): Zero-compile tools, prompts, rules, hooks, services, and GUI panels
- [Built-in Browser (BROWSER.md)](docs/BROWSER.md): GUI browser tabs, Chrome bridge, prompt-injection wrapping, and human takeover
- [API Auth & Access Control (API-AUTH.md)](docs/API-AUTH.md): Three-tier credentials, desktop allowlist, and endpoint matrix
- [Stall Recovery & Continuation (CONTINUATION.md)](docs/CONTINUATION.md): Bounded automatic wakeups for unattended runs
- [Multi-Node & Device Pairing (MULTI-NODE.md)](docs/MULTI-NODE.md): Cross-device pairing, NAT traversal, and remote hub architecture

## License

Licensed under the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE) for copyright details.
