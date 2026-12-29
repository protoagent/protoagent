# Implementation Plan: Integrating All 13 CLI Agents into `protoagent` via ACP & Unified Headless RPC

Detailed, crate-by-crate engineering plan for connecting all 13 researched coding CLI agents (**11 native ACP** + **`codex app-server`** + **`pi --mode rpc`**) into `protoagent`, tracked by [protoagent#928](https://github.com/protoagent/protoagent/issues/928) (`AcpBackend`) and [protoagent#927](https://github.com/protoagent/protoagent/issues/927) (`CodexAppServer`).

Empirical ground truth comes from [`acp-cli-matrix.md`](acp-cli-matrix.md) and the 13 per-agent dossiers under [`cli-agents/`](cli-agents/) (verified `2026-12-29`). All design choices obey [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md):
- **Sync `core` (no `tokio`), `std::thread + mio` daemon (no `tokio`)** — `tokio` stays strictly in `crates/ui`.
- **Single-writer persistence & crash-only recovery** — daemon owns session state; UI/CLI remain thin socket views.
- **Bounded queues, strict lock ordering (`crates/daemon/src/lock_order.rs`), zero zombies** (subreaper + `spawn_own`).
- **Frozen v1 formats & backwards-compatible v2 wire additions** (optional serde fields + `HelloAck::caps` feature flag).

---

## 1. Executive Summary & Architectural Thesis

### Why ACP Cannot Reuse `stream-json` Passthrough

Today's headless pipeline (`crates/core/src/feed.rs` + `crates/daemon/src/manager/reader.rs`) treats stdout as a **stateless, append-only NDJSON log** echoed straight into `RotatingLog` and `Hub`, while `input-mux` writes raw user lines to stdin. That works for Claude Code and `agy --output-format stream-json`, but breaks for ACP for four structural reasons:

1. **Stateful handshake:** `initialize` → `session/new` (or `session/load` / `session/resume`) must run and correlate JSON-RPC `id`s before any user prompt can be sent.
2. **Turn boundaries live in RPC replies, not notifications:** `session/prompt` completes via its matching JSON-RPC response (`stopReason`, `usage`), not a standalone `result` line.
3. **Bidirectional agent → client requests:** `session/request_permission`, `elicitation/create`, `fs/{read,write}_text_file`, and `terminal/*` carry an agent-assigned JSON-RPC `id` that the daemon must answer on stdin.
4. **Wide vendor variation across 11 native ACP CLIs:** three launch shapes, nullable `agentInfo`, camelCase+snake_case duplicates, three incompatible `session/new` option schemas, `-32603` auth errors, sparse capability objects, URI mode IDs, and custom `sessionUpdate` / vendor RPC methods.

### Core Design: Daemon-Owned `AcpDriver` → Canonical `protoagent_acp_v1` Event Stream

```text
  Child CLI (stdio NDJSON)         protoagentd (out-mux / input-mux)              RotatingLog / Hub / UI
 ┌───────────────────────┐        ┌──────────────────────────────────┐           ┌────────────────────────┐
 │ gemini --acp          │        │  AcpDriver (sync state machine)  │           │ Canonical NDJSON log   │
 │ opencode acp          │◄──────►│  • initialize / session/new|load │──emit────►│ (protoagent_acp_v1)    │
 │ qwen --acp / kimi acp │  raw   │  • JSON-RPC id correlation       │           │   ↓                    │
 │ vibe-acp / goose-acp  │  ACP   │  • AcpQuirks normalization       │           │ core::feed::acp::apply │
 │ ...                   │        │  • replay suppression on resume  │           │   ↓                    │
 │ codex app-server      │◄──────►│  CodexAppServerDriver            │──emit────►│ Same Feed, same UI,    │
 │ pi --mode rpc         │◄──────►│  PiRpcDriver                     │──emit────►│ same replay after kill │
 └───────────────────────┘        └──────────────────────────────────┘           └────────────────────────┘
```

1. **Zero per-session threads, zero `tokio`:** `AcpDriver` runs synchronously inside the existing sharded `out-mux-<k>` reader loop (`crates/daemon/src/manager/reader.rs`) and writes through the existing `input-mux` queue (`reserve_input`).
2. **One replayable canonical event stream (`protoagent_acp_v1`):** Raw wire ACP/Codex/Pi frames are translated in the daemon into compact, versioned canonical NDJSON lines written to `RotatingLog` and broadcast to `Hub`. Re-reading a session log after a daemon or UI restart calls the **same pure function** (`core::feed::acp::apply`) with zero protocol state reconstruction!
3. **One generic `AgentKind::Acp` family + optional `[acp]` on existing families:**
   - New or ACP Registry agents require **only a TOML profile** with `[acp]` (zero Rust code).
   - Existing first-class families (`AgentKind::Agy`, `AgentKind::Opencode`) keep their `ConversationStore`, `TranscriptAdapter`, `AgentCatalog`, and `MoveBundle`, while opting into ACP transport via `[acp]`.
4. **Non-ACP protocols converge on the same canonical feed:** `CodexAppServerDriver` (#927) and optional `PiRpcDriver` emit the **exact same `protoagent_acp_v1` NDJSON events**, so UI Feed, permission cards, diffs, plans, and log replay require **zero Codex- or Pi-specific UI code**.

### 13-Agent Classification Matrix

| Tier | Agents | Count | Transport | Rollout Wave | Notes |
|---|---|---:|---|---|---|
| **Tier A** — First-Wave Native ACP | `agy`, `opencode`, `gemini`, `qwen`, `kimi` | 5 | `AcpDriver` | Wave 2 | High-value ecosystems; clean handshake; covers all major option/hook/callback shapes |
| **Tier B** — Second-Wave Native ACP | `cursor`, `cline`, `vibe`, `goose`/`goose-acp`, `copilot`, `auggie` | 6 | `AcpDriver` | Wave 3 | Extra quirks (`agentInfo: null`, `4.2s` cold start, `-32603` auth, URI mode IDs, upstream bugs) |
| **Tier C** — Non-ACP Stateful RPC | `codex` (`codex app-server`) | 1 | `CodexAppServerDriver` (or external `codex-acp` via `[acp]`) | Wave 4 | Flagship #927; omits `"jsonrpc": "2.0"`, 111/88/10 v2 schema, 14 hooks |
| **Tier D** — Non-ACP Minimalist RPC | `pi` (`pi --mode rpc`) | 1 | `PiRpcDriver` (or external `pi-acp` via `[acp]`) | Wave 4 (optional) | Tiny JSONL state machine (`189 ms`), strict LF framing, `agent_settled` |

---

## 2. Per-Agent Integration Cards (All 13 Agents)

### Tier A — First-Wave Native ACP

#### 1. `agy` (`1.6.5` — [`cli-agents/agy.md`](cli-agents/agy.md))
- **Profile & Transport:** Add `[acp]` (`args = ["acp"]`) to `AGY_TOML`, keeping `AgentKind::Agy`, `DetectKind::Agy`, `AgyMoveBundle`, `conversation_summaries.db`, `agy-models.json` catalog, and `osc7501_turns = true`. Add explicit opt-in/default switch (`headless_transport = "acp"` vs `"stream-json"` rollback flag).
- **`AcpQuirks`:** `accept_snake_case_caps = true` (duplicates `loadSession`/`load_session`, `sessionCapabilities`/`session_capabilities`, `mcpCapabilities`/`mcp_capabilities`); prefer `configOptions` (`model`, `thought_level`, `mode`) over redundant `modes`+`models`.
- **Resume / Replay:** Prefer `session/resume` (advertised in `sessionCapabilities`); fall back to `session/load` with replay suppression.
- **PTY Fallback:** Unchanged (`agy` + OSC 7501, no hooks).
- **Win over `stream-json`:** Closes `stream-json`'s exact gaps — interactive permission cards, clean `session/cancel`, and live model/effort/mode switching without restart.

#### 2. `opencode` (`v2.6.7` — [`cli-agents/opencode.md`](cli-agents/opencode.md))
- **Profile & Transport:** Add `[acp]` (`args = ["acp"]`, test/verify `--standalone` behavior — see Risk Matrix §6!) to `OPENCODE_TOML`, keeping `AgentKind::Opencode` and `DetectKind::Sqlite` (`opencode.db`). `sandbox_writable = [".local/share/opencode", ".config/opencode"]`.
- **`AcpQuirks`:** `configOptions`-only (`model`, `thought_level`, `mode` — no top-level `modes`/`models`); default omitted `promptCapabilities.audio = false`; opt into `_meta["opencode/child-session-updates"] = true`, `elicitation.form`, `session.compaction`.
- **Resume / Replay:** `session/resume` → fallback `session/load` (with replay suppression). Structured diff previews on `request_permission` flow directly into `Item::Permission.patch`.
- **PTY Fallback:** Existing `opencode` TUI + SQLite `opencode.db` (`hooks() -> None`).
- **Avoid:** Do **not** integrate `opencode serve` HTTP/Basic-auth daemon; native `opencode acp` (`503 ms`) avoids dual-daemon lifecycle.

#### 3. `gemini` (`0.74.1` — [`cli-agents/gemini.md`](cli-agents/gemini.md))
- **Profile & Transport:** Built-in `GEMINI_TOML` (`family = "acp"`, `launch = "gemini"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".gemini"]`, `sandbox_env = ["GEMINI_API_KEY"]`).
- **`AcpQuirks`:** `sessionCapabilities` = `{close}` only (disable Resume/Fork/List/Delete buttons — rely on `session/load` with `loadSession: true`!); read `modes` (`autoEdit` camelCase — note CLI uses `auto_edit` snake_case!) + `models` (no `configOptions`); filter/convert `"[MODE_UPDATE] <mode>"` emitted as `agent_message_chunk` into `config_update`.
- **Host Callbacks:** Gemini calls `fs/read_text_file` & `fs/write_text_file` (never `terminal/*`) when advertised, guarded to `root` excl. `~/.gemini`. Disable `clientCapabilities.fs` when running in unsandboxed direct mode, or enable via daemon `host_callbacks` in Wave 3.
- **Resume / Replay:** `session/load` with replay suppression (no `session/resume`, no `session/fork`).
- **PTY Fallback:** Optional Wave 5 `GeminiHookAdapter` (`.gemini/settings.json`, 11 events incl. `BeforeModel`/`BeforeToolSelection`/`BeforeTool`; remember plain-text exit ≠ `0`/`1` denies and `agent_id` is absent).

#### 4. `qwen` (`0.34.0` — [`cli-agents/qwen.md`](cli-agents/qwen.md))
- **Profile & Transport:** Built-in `QWEN_TOML` (`family = "acp"`, `launch = "qwen"`, `[acp] args = ["--acp"]` — **flag, NOT subcommand!**, `sandbox_writable = [".qwen"]`, `sandbox_env = ["OPENAI_API_KEY", "DASHSCOPE_API_KEY"]`).
- **`AcpQuirks`:** Handle custom `sessionUpdate` tags `shell_output` (append to active tool output) and `a2ui` (render as notice / ignore cleanly); map `configOptions.reasoning_effort` + `workflow_mode`; advertise `elicitation.form` + `_meta["qwen.structuredQuestions"]` if desired.
- **Host Callbacks:** Calls `fs/*` (disabled automatically inside Qwen sandbox); never calls `terminal/*`.
- **Auth:** Pre-auth `session/new` returns `-32000` with `data.authMethods` (`_meta.type = "terminal"`, `args = ["--auth-type=openai"]`) → surface as `AuthRequired` card.
- **Resume / Replay:** `session/resume` → fallback `session/load`.
- **PTY Fallback:** Optional Wave 5 `QwenHookAdapter` — 23 **Claude-compatible** events **with `agent_id`**, reusing `daemon/src/hooks.rs` almost verbatim! Avoid `qwen serve` (Stage 1 experimental).

#### 5. `kimi` (`2.11.1` — [`cli-agents/kimi.md`](cli-agents/kimi.md))
- **Profile & Transport:** Built-in `KIMI_TOML` (`family = "acp"`, `launch = "kimi"`, `[acp] args = ["acp"]`, `sandbox_writable = [".kimi-code"]`, `sandbox_env = ["MOONSHOT_API_KEY", "KIMI_API_KEY"]`). **Never reference deprecated PyPI `kimi-cli 1.52.0`.**
- **`AcpQuirks`:**
  - **CRITICAL permission inversion:** map bypass to **`--auto`** ("Never Ask"), NOT `--yolo` ("Ask When Needed")!
  - Advertise `steering` support / call **`_session/steering`** when user submits mid-turn.
  - `session/list` filters by `visibility: "acp"` (PTY sessions hidden from ACP list — surface warning in docs/UI if user tries to resume a PTY session via ACP).
  - Never parse/use `kimi -r` from stdout hints (`writeResumeHint` bug in `2.11.1`; real CLI flag is `-S`).
- **Host Callbacks:** **Invokes ALL 7 callbacks (`fs/*` AND `terminal/*`)** when advertised! Wave 2 disables `clientCapabilities.fs`/`terminal` so Kimi runs internally; Wave 3 enables sandboxed daemon `host_callbacks`.
- **Resume / Replay:** `session/resume` → `session/load` (`session/fork` supported, ignores `mcpServers`/`additionalDirectories`).
- **PTY Fallback:** Optional Wave 5 TOML `[[hooks]]` (`~/.kimi-code/config.toml`, 20 events, `exitCode === 2` blocks, fail-open otherwise, `agent_name` only).

### Tier B — Second-Wave Native ACP (With Notable Quirks)

#### 6. `cursor` (`2026.12.23-045d656` — [`cli-agents/cursor.md`](cli-agents/cursor.md))
- **Profile & Transport:** Built-in `CURSOR_TOML` (`family = "acp"`, `launch = "cursor-agent"`, `[acp] args = ["acp"]`, `sandbox_writable = [".cursor"]`, `sandbox_env = ["CURSOR_API_KEY"]`). Requires `>= 2026.12.x` (`2026.01.28` lacks `acp`!).
- **`AcpQuirks`:** `agent_info_nullable = true` (`agentInfo: null` → fall back to profile name); `no_list_cursor = true` (rejects `cursor` pagination with `invalidParams`); opt into `clientCapabilities.subagents = {}` to render `subagent_spawned`/`subagent_state_update`; ignore unknown vendor `cursor/*` outbound requests cleanly (`-32601`).
- **Host Callbacks:** None (`fs/*` and `terminal/*` never called).
- **Resume / Replay:** `session/load` only — **CRITICAL:** `acp-sessions/<id>/store.db` is **separate** from PTY `chats/`! No `session/fork`.
- **PTY Fallback:** Optional Wave 5 `CursorHookAdapter` (`.cursor/hooks.json`, 21 events, per-hook `failClosed: true` default fail-open; note Cursor also auto-loads `.claude/settings.json`!).

#### 7. `cline` (`3.0.77` — [`cli-agents/cline.md`](cli-agents/cline.md))
- **Profile & Transport:** Built-in `CLINE_TOML` (`family = "acp"`, `launch = "cline"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".cline"]`).
- **`AcpQuirks`:** Most minimalist ACP set (`sessionCapabilities` & `mcpCapabilities` absent); warn in UI/logs that **`3.0.77` silently drops `mcpServers` in `session/new`**; no `plan`, `available_commands_update`, or `usage_update`; `set_config_option` exposes `"provider"`, `"organization"`, `"model"`, `"mode"`, `"auto_approve"`.
- **Host Callbacks:** None.
- **Resume / Replay:** `session/load` (`resourceNotFound` if empty); no `session/list`/`fork`/`resume`/`close`/`delete`.
- **PTY Fallback & Bugs:** **Do NOT pass `--hooks-dir`** in `3.0.77` (`CLINE_HOOKS_DIR` is never read anywhere in `.cline`!). One-shot CLI defaults to **yolo** — always pass `--auto-approve false` unless bypass requested.

#### 8. `vibe` (`3.2.9` — [`cli-agents/vibe.md`](cli-agents/vibe.md))
- **Profile & Transport:** Built-in `VIBE_TOML` (`family = "acp"`, **`launch = "vibe-acp"`** — dedicated binary, NOT `vibe --acp`!, `sandbox_writable = [".vibe"]`, `sandbox_env = ["MISTRAL_API_KEY"]`).
- **`AcpQuirks`:** **`handshake_timeout_ms = 15_000`** (`4.2s` Python cold start!); `no_set_session_model = true` (always route model changes through `session/set_config_option` with `configId = "model"`); ignore SSE MCP servers (`ConfigurationError`); handle `_session/retrying` notice.
- **Host Callbacks:** **Invokes ALL 7 callbacks (`fs/*` AND `terminal/*`)** when advertised! Same Wave 2 (`false`) → Wave 3 (sandboxed daemon handlers) strategy as Kimi.
- **Resume / Replay:** Full `session/{resume,load,fork,list,close,delete}`.
- **PTY Fallback:** Optional Wave 5 `VibeHookAdapter` (`hooks.toml`, 9 events, per-hook `strict: true` — no exit-2 convention, supports prompt/tool/response rewrites and Claude/Kimi plugin adapters).

#### 9. `goose` / `goose-acp` (`1.64.0` — [`cli-agents/goose.md`](cli-agents/goose.md))
- **Profile & Transport:** Built-in `GOOSE_TOML` (`family = "acp"`, `launch = "goose-acp"` — `1 ms` Rust binary — with fallback `goose acp` `4 ms` if `localInference` / `--enable-scheduler` needed; `sandbox_writable = [".config/goose"]`).
- **`AcpQuirks`:** **`auth_error_codes = [-32000, -32603]` with substring match `"GOOSE_PROVIDER"`** so unconfigured provider surfaces `AuthRequired` (`goose configure`) instead of a daemon crash! Parse or ignore `_goose/unstable/session/update` (`usage_update`, `status_message`).
- **Host Callbacks:** None verified (`agent_requests.rs`).
- **Resume / Replay:** `session/load` (`sessionCapabilities`: `list`, `delete`, `close`; `fork` lives in CLI `goose session --fork`).

#### 10. `copilot` (`1.0.129` — [`cli-agents/copilot.md`](cli-agents/copilot.md))
- **Profile & Transport:** Built-in `COPILOT_TOML` (`family = "acp"`, `launch = "copilot"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".copilot"]`).
- **`AcpQuirks`:** Strip URI prefix on `modes` / `configOptions.mode` display labels (`https://agentclientprotocol.com/protocol/session-modes#agent` → `"Agent"`, preserving raw URI as wire `value`!); opt into `clientCapabilities._meta["github.com/copilot"].events = ["assistant.turn_start", "assistant.idle", "session.idle"]` and optionally `approveReadOnlyShellCommands` (only when user selects auto/accept-edits, never in manual Ask mode!); wire **`_session/steering`** identically to Kimi.
- **Resume / Replay:** `session/load` (`sessionCapabilities`: `close`, `list`).
- **PTY Fallback:** Optional Wave 5 hooks (`.github/hooks/*.json` / `~/.copilot/hooks/*.json` / `.claude/settings.json` compat; note asymmetric policy: timeout = allow, error = deny).

#### 11. `auggie` (`1.3.1` — [`cli-agents/auggie.md`](cli-agents/auggie.md))
- **Profile & Transport:** Built-in `AUGGIE_TOML` (`family = "acp"`, `launch = "auggie"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".augment"]`).
- **`AcpQuirks`:** Sparse `promptCapabilities` (`{"image": true}` — default omitted `audio`/`embeddedContext` to `false`); `optionId` in `request_permission` is numeric string `"0"`, `"1"`, … (never assume semantic slug IDs — match by `kind`!); no `session/fork` or `session/set_mode`; map `usage_update.cost.amount` (USD) for pipeline `max_usd`! Optional `_auggie/enhancePrompt` composer action later.
- **Host Callbacks:** None.
- **Resume / Replay:** `session/resume` → `session/load` (`close`, `list`, `resume`, `additionalDirectories`).

### Tier C — Non-ACP Stateful RPC

#### 12. `codex` (`0.180.0` — [`cli-agents/codex.md`](cli-agents/codex.md), Issue #927)
- **Primary Transport (Wave 4):** **`CodexAppServerDriver`** (`codex app-server --listen stdio://`), emitting the **exact same canonical `protoagent_acp_v1` NDJSON events**.
  - **MUST tolerate missing `"jsonrpc": "2.0"`** on every inbound frame (`schemas/codex/JSONRPCMessage.json` omits it completely).
  - Exact mapping:
    - `initialize` → `initialized` notification → `thread/start` or `thread/resume` or `thread/fork` (`lastTurnId`!)
    - `turn/start` (`input: [{type:"text"|"image", ...}]`, `model`, `effort`, `approvalPolicy`, `sandboxPolicy`) → `turn/started` (`Submit`) → `turn/completed` (`TurnEnd`)
    - `turn/steer` (requires `expectedTurnId`!) and `turn/interrupt` (`threadId`, `turnId`)
    - `item/agentMessage/delta` → `text_delta`, `item/reasoning/*Delta` → `thought_delta`, `turn/diff/updated` → inline patch on active tool / diff card, `turn/plan/updated` → `plan`, `thread/tokenUsage/updated` → `usage`
    - `ServerRequest`: `item/{commandExecution,fileChange,permissions}/requestApproval` → `permission_request` (`accept`, `acceptForSession`, `decline`, `cancel`); `item/tool/requestUserInput` → `elicitation_request`; `serverRequest/resolved` → `permission_resolved`.
- **Zero-code fallback:** External `codex-acp` adapter works out-of-the-box via TOML `[acp]` profile.
- **Hooks upgrade (Wave 5):** Upgrade `CodexHookAdapter` beyond legacy `notify` to optional 14-event TOML hooks (`command`, `mcp_tool`, `prompt`, `agent`, `onFailure`, `trusted_hash` / `--dangerously-bypass-hook-trust`).

### Tier D — Non-ACP Minimalist RPC

#### 13. `pi` (`1.12.0` — [`cli-agents/pi.md`](cli-agents/pi.md))
- **Primary Transport (Wave 4, optional):** **`PiRpcDriver`** (`pi --mode rpc`, ~200 LOC), emitting canonical `protoagent_acp_v1` NDJSON events.
  - **Package:** `@earendil-works/pi-coding-agent` (NOT `@mariozechner/pi-coding-agent`).
  - **Strict LF-only framing** (`\n`, never Unicode `U+2028`/`U+2029`).
  - Wait for **`agent_settled`** (NOT `agent_end`!) for `TurnEnd`; check `prompt` reply `data.disposition == "handled"`.
  - Map `extension_ui_request` (`select`, `confirm`, `input`, `editor`) → `elicitation_request` (`extension_ui_response` on reply); `notify`/`setStatus` → `notice`.
  - **Important:** Pi has **no built-in tool approval prompts** (unless user installs an extension using `tool_call` + `ctx.ui`). Communicate this explicitly in UI profile description.
- **Zero-code fallback:** External `pi-acp` shim works via TOML `[acp]` profile.

---

## 3. Target Architecture & Crate-by-Crate Changes

### 3.1 `crates/protocol`

1. **`crates/protocol/src/agent.rs`:**
   - Add `AgentKind::Acp` (update `from_name`, `from_wire_lossy`, `config_client_name` → `"acp"`, exhaustive matches across workspace — compiler catches every site!).
   - Define `ACP_CAPS` (`headless: true`, `control_requests: true`, `echoes_input: false`, `has_transcript: false`, `movable: false`, `supports_model: true`, `supports_effort: true`, `default_bypass: false` — dynamic session capabilities come from live `acp:init`!).
   - Add `HeadlessTransport` enum (`StreamJson`, `Acp`, `CodexAppServer`, `PiRpc`) for daemon dispatch and UI badges.
2. **`crates/protocol/src/control.rs`:** (strictly backwards-compatible serde additions)
   - Extend `PermissionDecision` with `SelectOption { option_id: String }` (alongside `Allow`/`Deny`, which `core::acp` maps by option `kind` when UI uses semantic shortcuts).
   - Extend `SessionControl` with:
     - `SetConfigOption { config_id: String, value: serde_json::Value }`
     - `Steer { text: String }` (maps to `_session/steering` on Kimi/Copilot, `turn/steer` on Codex, `steer` on Pi)
     - `Authenticate { method_id: String }`
     - `ElicitationReply { request_id: String, action: String, content: Option<serde_json::Value> }`
3. **`crates/protocol/src/types.rs` & `requests.rs`:**
   - Add `cap::ACP = "acp"` to `cap::ALL`.
   - Add `Request::SessionPrompt { name: String, text: String, #[serde(default)] images: Vec<(String, String)> }` so the daemon owns JSON-RPC `id` generation, `sessionId` injection, pending-prompt buffering during handshake, and canonical `user` echo! (Existing `Write` remains for raw PTY input and legacy `stream-json`.)

### 3.2 `crates/core` (Pure Synchronous, Zero `tokio`)

1. **`crates/core/src/acp.rs` *(new)*:**
   - `RpcId` enum (`Int(i64) | Str(String)`), `#[serde(untagged)]`.
   - Lenient wire structs (`InitResult`, `AgentCapabilities`, `SessionCapabilities`, `PromptCapabilities`, `McpCapabilities`, `AuthMethod`, `SessionNewResult`, `ConfigOption`, `ModeInfo`, `ModelInfo`, `PermissionRequest`, `PermissionOption`) using `#[serde(default)]`, `Option<AgentInfo>`, and camelCase→snake_case aliases (`#[serde(alias = "load_session")]`, etc.).
   - `AcpQuirks` struct (serializable in TOML `[acp.quirks]`):
     - `handshake_timeout_ms: u64` (default `10_000`; Vibe `15_000`)
     - `auth_error_codes: Vec<i64>` (default `[-32000]`; Goose `[-32000, -32603]`)
     - `auth_error_contains: Vec<String>` (Goose `["GOOSE_PROVIDER"]`)
     - `no_list_cursor: bool` (Cursor `true`)
     - `no_set_session_model: bool` (Vibe `true`)
     - `agent_info_nullable: bool` (Cursor `true`)
     - `steering_method: Option<String>` (Kimi/Copilot `Some("_session/steering")`)
     - `mode_update_text_prefix: Option<String>` (Gemini `Some("[MODE_UPDATE] ")`)
     - `ignore_mcp_servers_warn: bool` (Cline `true`)
     - `enable_fs_callbacks: bool` / `enable_terminal_callbacks: bool` (default `false` in Wave 2, opt-in sandboxed in Wave 3)
     - `client_meta: Option<serde_json::Value>` (OpenCode/Copilot/Cursor opt-in capabilities)
   - Pure normalization functions (100% unit-testable against real `acp-lab/captures/*.json`!):
     - `normalize_session_options(res: &SessionNewResult) -> Vec<NormalizedConfigOption>` (prefers `configOptions`, falls back to `modes`+`models`, strips URI prefixes like `https://agentclientprotocol.com/protocol/session-modes#` for display `label` while preserving exact raw wire `id`).
     - `normalize_tool_kind(raw_kind: Option<&str>, title: &str) -> ToolKind`.
     - `resolve_permission_option(options: &[PermissionOption], decision: &PermissionDecision) -> Option<String>` (matches `SelectOption` directly, or maps `Allow`/`Deny` by `PermissionOptionKind` — handles Auggie's numeric `"0"`/`"1"` IDs cleanly!).
     - `classify_auth_error(err: &serde_json::Value, quirks: &AcpQuirks) -> bool`.
2. **`crates/core/src/profiles.rs`:**
   - Add optional `#[serde(default, skip_serializing_if = "Option::is_none")] pub acp: Option<AcpProfileCfg>` to `Profile` (v1 frozen-format compliant).
   - `AcpProfileCfg`: `{ args: Vec<String>, binary: Option<String>, transport: HeadlessTransport, quirks: AcpQuirks, auth_hint: Option<String> }`.
   - Add built-in TOML profiles for `gemini`, `qwen`, `kimi`, `cursor`, `cline`, `vibe`, `goose`, `copilot`, `auggie` (and later `pi`), plus `[acp]` sections on `AGY_TOML` and `OPENCODE_TOML`.
   - Mark `BUILTIN` / `NodeConfig` so the UI launch picker highlights installed binaries and folds missing CLIs under "Not installed" (avoiding clutter).
3. **`crates/core/src/feed/acp.rs` *(new)* & `crates/core/src/feed.rs`:**
   - Canonical **`protoagent_acp_v1`** NDJSON envelope (`{"v":1,"proto":"acp","event":"<kind>",...}`):
     - `init` (`agent_name`, `agent_version`, `session_id`, `capabilities`, `config_options`, `auth_methods`)
     - `auth_required` (`message`, `auth_methods`, `terminal_cmd?`)
     - `user` (`text`, `attachments`)
     - `text_delta` / `thought_delta` (`text`, `message_id?`)
     - `tool_call` (`id`, `title`, `kind`, `input`, `locations`, `patch`)
     - `tool_update` (`id`, `status`, `output?`, `is_error`, `patch?`)
     - `plan` (`entries: [{content, priority, status}]`)
     - `permission_request` (`request_id`, `tool_call_id`, `title`, `kind`, `input`, `patch`, `options: [{id, name, kind}]`)
     - `permission_resolved` (`request_id`, `outcome`)
     - `elicitation_request` (`request_id`, `message`, `schema`)
     - `config_update` (`config_options`)
     - `commands_update` (`commands: [{name, description, argument_hint}]`)
     - `usage` (`used`, `size`, `cost_usd?`)
     - `notice` (`severity`, `message`)
     - `turn_end` (`stop_reason`, `error?`, `usage?`)
     - `stderr` (`text`)
   - Extend `Item` in `crates/core/src/feed.rs` with `#[serde(default)] options: Vec<PermissionOption>` on `Item::Permission`, plus `Item::Plan`, `Item::Elicitation`, and `Item::AuthRequired` (all backwards-compatible with existing serialized feed snapshots).
   - Pure `feed::acp::apply(feed: &mut Feed, line: &str)` used identically for live stream and log replay.
4. **`crates/core/src/backend/acp.rs` *(new)* & `crates/core/src/backend/mod.rs`:**
   - `AcpBackend` implements `AgentBackend` + `AcpHeadless` (`HeadlessProtocol` operating on canonical `protoagent_acp_v1` lines).
   - `AgyBackend` / `OpencodeBackend` keep their own `ConversationStore` / `TranscriptAdapter` / `MoveBundle` / `catalog`; when a session is spawned with `transport == HeadlessTransport::Acp`, `manager` selects `AcpDriver` + `feed::acp`.

### 3.3 `crates/daemon` (Pure `std::thread + mio`, Zero `tokio`)

1. **`crates/daemon/src/lock_order.rs` & `crates/daemon/src/registry.rs`:**
   - Add ranked lock `ACP` (between `CHILD` and `LEAF` — never hold `TURN` or `INFO` while writing to `input-mux`!).
   - Store `pub acp: Ranked<Option<Box<AcpSessionState>>, { lock_order::ACP }>` on `Session`.
2. **`crates/daemon/src/acp/mod.rs` & `crates/daemon/src/acp/state.rs` *(new)*:**
   - Synchronous finite state machine: `Starting` → `Initializing` → `OpeningSession` → `Ready` ↔ `Prompting` (or `AuthRequired` / `Failed`).
   - `pending_prompts: VecDeque<QueuedPrompt>` bounded at `MAX_PENDING_PROMPTS = 4` (rejects excess with clear error — obeys `ARCHITECTURE.md` §3.2!).
   - `pending_requests: HashMap<RpcId, PendingOp>` (bounded; entries timed out by watchdog).
   - **Replay suppression flag (`loading_replay: bool`):** when reconnecting via `session/load` (used by `gemini`, `cursor`, `cline`, `goose`, `copilot`), suppress replayed history chunks already present in `RotatingLog` (or only emit if `RotatingLog` is empty on a fresh adopt!). Prefer `session/resume` whenever advertised (`agy`, `opencode`, `qwen`, `kimi`, `vibe`, `auggie`).
   - **Strict `Turn::Event` mapping:**
     - `session/prompt` sent → `Event::Submit`
     - `session/request_permission` / `elicitation/create` → `Event::Prompt(Asker::Main, title)`
     - reply sent or cancelled → `Event::Input` / `Event::Denied(Asker::Main)`
     - `session/prompt` response (`stopReason` / error) → `Event::TurnEnd(last_text)`
   - **Clean shutdown sequence:** if `Prompting`, send `session/cancel` (500 ms grace) → if `sessionCapabilities.close`, send `session/close` → close stdin EOF → SIGTERM process group → timeout → SIGKILL → reaper `waitpid`.
3. **`crates/daemon/src/acp/host_callbacks.rs` *(new, Wave 3)*:**
   - `fs/read_text_file` & `fs/write_text_file`: reuse path-containment helpers from `crates/daemon/src/fs.rs`; allow **only** inside `cwd` + session `additionalDirectories`; deny writes when `read_only_workdir == true` (parallel pipeline review steps!) and deny access to `~/.ssh`, `~/.aws`, `~/.protoagent`, etc.
   - `terminal/{create,output,wait_for_exit,kill,release}`: spawn via `protoagent_sys::spawn_own` with session `SandboxPolicy` (same `bwrap` / Seatbelt policy!), bounded 4 MiB ring buffer per terminal, max 8 concurrent terminals per session, cleaned up on session stop (zero zombies!).
   - `elicitation/create`: forward `mode: "form"` to canonical `elicitation_request` and block **only** the agent's request (never `out-mux`!) until `SessionControl::ElicitationReply` arrives.
4. **`crates/daemon/src/manager/{spawn,reader,mod,watchdog}.rs`:**
   - `spawn.rs`: detect `headless && profile.acp.is_some()` (or `HeadlessTransport::CodexAppServer`/`PiRpc`); build raw ACP argv (`binary.unwrap_or(launch)` + `args`), **always use strict LF line splitting** (never split on `U+2028`/`U+2029`!), start `AcpSessionState`, send `initialize` immediately after spawn. Note: **never** shell-quote/pass `prompt` on CLI for ACP sessions — queue it in `pending_prompts` until `Ready`!
   - `reader.rs`: route stdout chunks through `AcpStreamScanner` (strict LF framing!) which calls `AcpDriver::on_line()`, emits canonical `protoagent_acp_v1` bytes into `RotatingLog` + `Hub`, and queues outbound JSON-RPC frames on `input-mux`. Keep `stderr` capture (`{name}.stderr`, 16 MiB cap) routed as canonical `stderr` lines.
   - `watchdog.rs`: enforce `handshake_timeout_ms` (default `10s`, Vibe `15s`) and `pending_requests` timeouts without blocking `out-mux`.
   - `mod.rs`: handle `Request::SessionPrompt`, extend `session_permission` and `session_control` to route through `AcpSessionState` when `session.acp` is `Some(_)`.
   - `pipelines.rs`: allow headless pipeline steps (`run_step`) to launch any ACP profile, sending the step prompt via `SessionPrompt`, reading completion from canonical `turn_end` (`stop_reason`, `error`, `usage.cost_usd`), and honoring `read_only_workdir` on parallel reviewers.

### 3.4 `crates/ui` & `crates/cli`

- **`crates/ui/src/app/term/feed_strategy.rs`:** Add `AcpFeedStrategy` (selected when `session.transport == HeadlessTransport::Acp | CodexAppServer | PiRpc`). Populates live model/mode/effort/command pickers from canonical `init` + `config_update` + `commands_update`; dispatches `SetConfigOption`, `Interrupt`, `Steer`, `Authenticate`, `ElicitationReply`.
- **`crates/ui/src/views/feed/permission.rs`:** Render dynamic `options: Vec<PermissionOption>` buttons (grouping `allow_once` Primary, `allow_always` Normal, `reject_*` subtle/danger) + `Item::Elicitation` form card (select/boolean/text from JSON Schema subset) + `Item::AuthRequired` onboarding card (login command + "Retry" button).
- **`crates/ui/src/views/feed/items.rs`:** Render `Item::Plan` checklist card using existing `theme.rs` tokens (`docs/ui/SYSTEM.md`).
- **`crates/ui/src/modal/launch.rs`:** Group installed vs missing ACP profiles cleanly (via `NodeConfig` binary discovery) so users see ready agents first.
- **`crates/cli/src/main.rs`:** Support `protoagent new -a <profile> --headless` and `protoagent prompt <session> <text>` calling `Request::SessionPrompt`.

---

## 4. Handling Non-ACP Agents (`codex app-server` & `pi --mode rpc`)

| Aspect | `CodexAppServerDriver` (`codex` #927) | `PiRpcDriver` (`pi`) |
|---|---|---|
| **Spawn command** | `codex app-server --listen stdio://` | `pi --mode rpc` |
| **Framing quirk** | NDJSON **without `"jsonrpc": "2.0"`** | Strict LF-only JSONL (`U+2028`/`U+2029` safe!) |
| **Session open** | `initialize` → `initialized` → `thread/start\|resume\|fork` | `get_state` + `get_available_models` + `get_commands` |
| **Turn start / end** | `turn/start` → `turn/completed` | `prompt` (check `disposition != "handled"`) → **`agent_settled`** (NOT `agent_end`!) |
| **Mid-turn steer / stop** | `turn/steer` (`expectedTurnId`) / `turn/interrupt` | `steer` / `abort` |
| **Approvals / UI** | `item/{commandExecution,fileChange,permissions}/requestApproval`, `item/tool/requestUserInput` | No built-in approval gate; `extension_ui_request` (`select`/`confirm`/`input`/`editor`) |
| **Output stream** | Emits canonical **`protoagent_acp_v1`** | Emits canonical **`protoagent_acp_v1`** |
| **LOC estimate** | ~450–600 LOC (`crates/daemon/src/codex_rpc.rs`) | ~200–250 LOC (`crates/daemon/src/pi_rpc.rs`) |
| **External ACP fallback** | `codex-acp` via TOML `[acp]` profile | `pi-acp` via TOML `[acp]` profile |

---

## 5. Phased Implementation Roadmap (Waves 0–5)

| Wave | Scope | Key Files | Verification & Exit Criteria |
|---|---|---|---|
| **Wave 0** — Protocol & Pure Core | `AgentKind::Acp`, `HeadlessTransport`, `cap::ACP`, `Request::SessionPrompt`, `PermissionDecision::SelectOption`, `SessionControl` variants, `core::acp` lenient structs + `AcpQuirks` + normalizers, `core::feed::acp` canonical codec, `Profile::acp` | `crates/protocol/src/{agent,control,types,requests}.rs`, `crates/core/src/{acp.rs,profiles.rs,feed.rs,feed/acp.rs,backend/acp.rs,backend/mod.rs}` | `cargo test -p protoagent-protocol -p protoagent-core`; golden unit tests replaying sanitized `acp-lab/captures/*.json` (`agy`, `gemini`, `opencode`, `qwen`, `kimi`, `cursor`, `cline`, `vibe`, `goose`, `copilot`, `auggie`); `./scripts/arch-check.sh` |
| **Wave 1** — Daemon `AcpDriver` Core | `AcpSessionState`, strict-LF `AcpStreamScanner`, `out-mux`/`input-mux` integration, replay suppression, `Turn::Event` mapping, handshake timeout in watchdog, clean shutdown (`cancel`→`close`→EOF→SIGTERM→SIGKILL) | `crates/daemon/src/{lock_order.rs,registry.rs,acp/mod.rs,acp/state.rs,manager/{spawn,reader,mod,watchdog}.rs,server/dispatch.rs}` | Synthetic mock-ACP server binary test (full turn, cancel, permission allow/deny, auth error `-32000`/`-32603`, crash/resume without duplicate log lines, slow `4.5s` init, `U+2028` inside JSON string); `crates/daemon/tests/inv_*.rs` (zero zombies, bounded queue, kill-9 recovery) |
| **Wave 2** — UI Feed + **Tier A (5 Agents)** | `AcpFeedStrategy`, dynamic permission buttons, `Item::Plan`, `Item::Elicitation`, `Item::AuthRequired` card, installed-binary grouping in launch modal; enable built-in profiles for **`agy`**, **`opencode`**, **`gemini`**, **`qwen`**, **`kimi`** (`enable_fs`/`enable_terminal = false` initially) | `crates/ui/src/app/term/feed_strategy.rs`, `crates/ui/src/views/feed/{permission,items,init}.rs`, `crates/ui/src/modal/`, `crates/cli/src/main.rs` | `scripts/ui-shots.sh` before/after snapshots for Plan/Auth/dynamic-permission cards; Phase 2 live smoke test via `acp-lab` (`agy` & `opencode` immediately, `gemini`/`qwen`/`kimi` after login); `./scripts/ci.sh` |
| **Wave 3** — Host Callbacks + **Tier B (6 Agents)** + Pipelines | Sandboxed `fs/{read,write}_text_file`, `terminal/*` (bounded 4 MiB ring, `spawn_own`, subreaper), `elicitation/create` (`mode: "form"`); enable **`cursor`**, **`cline`**, **`vibe`**, **`goose`/`goose-acp`**, **`copilot`**, **`auggie`**; wire headless pipeline steps (`run_step`) + `read_only_workdir` write denial | `crates/daemon/src/acp/host_callbacks.rs`, `crates/daemon/src/pipelines.rs`, `crates/core/src/profiles.rs` | Sandbox-escape unit tests (`..` traversal, symlink outside `cwd`, write denied when `read_only_workdir`), terminal zombie test (`inv_*`), pipeline step E2E on mock ACP agent; live smoke tests as accounts are authenticated |
| **Wave 4** — Non-ACP RPC (**#927 Codex** & Optional **Pi**) | `CodexAppServerDriver` (omitted `"jsonrpc"`, v2 schema, `thread/fork(lastTurnId)`, `turn/steer`, live diffs, approvals) + optional `PiRpcDriver` (`agent_settled`, strict LF, `extension_ui_request`) | `crates/daemon/src/codex_rpc.rs`, `crates/daemon/src/pi_rpc.rs`, `crates/core/src/backend/codex.rs` | Recorded golden-frame tests generated from `schemas/codex/` + mock `pi --mode rpc` script; live smoke test after `codex login` |
| **Wave 5** — PTY Hooks & Store Parity *(optional)* | `HookAdapter` implementations for Gemini (11), Qwen (23 Claude-compat w/ `agent_id`), Kimi (20 TOML), Cursor (21), Vibe (9 `hooks.toml`), Codex (14 TOML); `ConversationStore` / `MoveBundle` additions where demand warrants | `crates/core/src/backend/*.rs`, `crates/daemon/src/hooks.rs` | Per-agent hook fixture tests; skip Cline `--hooks-dir` until upstream fixes `CLINE_HOOKS_DIR` |

---

## 6. Risk Matrix & Architectural Invariant Checklist

| Risk / Edge Case | Impact | Mitigation |
|---|---|---|
| **Async runtime creep (`tokio` in `core`/`daemon`)** | Breaks `ARCH-02` & `waitpid(-1)` reaper | All drivers run synchronously inside `out-mux-<k>` + `input-mux` + `watchdog`; verified by `./scripts/arch-check.sh` |
| **Duplicate history on `session/load` reconnect** | Pollutes `RotatingLog` & Feed after daemon restart | Track `loading_replay` in `AcpSessionState`; suppress replayed chunks when `RotatingLog` already contains prior history; prefer `session/resume` where advertised |
| **Orphan background daemon (`opencode serve --service`)** | Escapes session budgets & subreaper | Investigate/pass `--standalone` on `opencode acp` in Wave 2 live testing; document exact behavior if `acp` subcommand ignores it |
| **Host callback sandbox escape (`fs/*`, `terminal/*`)** | Agent reads/writes outside worktree or bypasses parallel-review read-only | Default `enable_fs_callbacks = false`, `enable_terminal_callbacks = false` in Wave 2; Wave 3 enforces `cwd` + `additionalDirectories` canonical-path checks, `read_only_workdir` write rejection, `SandboxPolicy`, and `spawn_own` |
| **Unbounded pending prompts / terminal output** | Memory exhaustion / stalls `out-mux` | Cap `pending_prompts = 4`, terminal output ring = `4 MiB`, concurrent terminals = `8` per session; never block `out-mux` on client UI replies (`elicitation/create`, `request_permission`) |
| **Lock-order deadlock (`TURN` / `INFO` / `ACP` / `CHILD`)** | Daemon hang | Add `lock_order::ACP` rank in `crates/daemon/src/lock_order.rs` (debug-checked at runtime!); drop `ACP` guard before calling `s.on_turn(...)` or `reg.notify()` |
| **Slow Python startup (`vibe-acp` `4.2s`)** | Spurious timeout | Per-profile `handshake_timeout_ms` (default `10_000`, Vibe `15_000`); UI shows `"Starting <agent>…"` state |
| **Upstream CLI bugs** | Silent failures / security inversion | Hardcoded in `AcpQuirks` & profile comments: Kimi `--auto` > `--yolo` & broken `kimi -r`; Cline unread `CLINE_HOOKS_DIR`, dropped `mcpServers`, yolo default; Codex omitted `"jsonrpc"`; Cursor `agentInfo: null`, separate `acp-sessions/`, no pagination cursor; Gemini `auto_edit`/`autoEdit` & `"[MODE_UPDATE]"` text; Goose `-32603` auth error; Pi `U+2028`/`U+2029` & `agent_settled` |
| **Auth UX & secret leakage** | Poor onboarding or leaked keys | Surface `AuthRequired` card with login command (`_meta["terminal-auth"]` or `auth_hint`); never log raw `authenticate` payloads or API keys |
