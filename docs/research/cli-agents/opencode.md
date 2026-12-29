# Dossier: OpenCode (`anomalyco/opencode` `v2.6.7`)

Deep source/API-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `anomalyco/opencode` Rust ACP source / OpenAPI) · **[unverified — needs auth]** (requires live `session/prompt` run; `Z.AI Coding Plan` API key is already stored).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `v2.6.7` (GitHub release `opencode-linux-x64.tar.gz`; system `~/.opencode/bin/opencode` left at `v2.5.1`)
- **Latest stable:** `v2.6.7` — GitHub `anomalyco/opencode` `v2.6.7` (`2026-12-22`)
- **Distribution trap:** npm `opencode-ai` is older (`1.19.6`) — always use GitHub release binaries or official installer for v2.x!
- **Runtime / startup latency:** Native compiled binary (Rust ACP crate `packages/cli-rs/crates/acp/`) · `503 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `opencode acp [--login]` (with global `--standalone` to run a private server instead of the shared background service, and `--server <url>` to attach to an existing one).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"OpenCode","version":"2.6.7"}`.
- **`agentCapabilities`:** `loadSession: true`, `mcpCapabilities: {"http":true,"sse":false}`, `promptCapabilities: {"embeddedContext":true,"image":true}` (`audio` omitted → false), `sessionCapabilities: {"additionalDirectories":{},"close":{},"delete":{},"fork":{},"list":{},"resume":{}}`, `_meta: {"opencode/child-session-updates": true}`.
- **`authMethods`:** `opencode-login` (`opencode auth login`).
- **Client capability opt-ins (`packages/cli-rs/crates/acp/src/capabilities.rs`):**
  - `_meta["opencode/child-session-updates"]: true`
  - `elicitation.form`
  - `session.compaction`
- **`session/new` response:** succeeds pre-auth; returns **only `configOptions`** (`model`, `thought_level`, `mode`) — **no top-level `modes` or `models` keys**! Emits `available_commands_update`. `session/list` works pre-auth.
- **ACP implementation modules (`packages/cli-rs/crates/acp/src/`):** `agent.rs`, `capabilities.rs`, `catalog.rs`, `child.rs`, `client.rs`, `compaction.rs`, `config_option.rs`, `connection.rs`, `content.rs`, `directories.rs`, `elicitation.rs`, `error.rs`, `permission.rs`, `prompt.rs`, `replay.rs`, `service.rs`, `sessions.rs`, `tools.rs`, `translate.rs`, `turn.rs`, `update.rs`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants (`packages/cli-rs/crates/acp/src/update.rs`):**
  - `agent_message_chunk` (`messageId` = `<msg>` or `<msg>:text:<ordinal>`, `content: text|image`)
  - `agent_thought_chunk` (`messageId` = `<msg>:reasoning:<ordinal>`)
  - `tool_call`, `tool_call_update`
  - `session_info_update`
  - `compaction_update`, `compaction_summary_chunk` (`compactionId`, `content`)
  - Vendor `_meta` on updates: `opencode/retry`, `opencode/compaction`, `opencode/child-session`
  - Also `available_commands_update` observed live on `session/new`.
- **`session/request_permission` (`packages/cli-rs/crates/acp/src/permission.rs`):**
  - Options: `once` (`allow_once`, `"Allow once"`), `always` (`allow_always`, `"Always allow"` — optional), `reject` (`reject_once`, `"Reject"`).
  - Includes **structured diff previews** (`completed_diff`, `patch_previews`, `permission_content`, `permission_locations`).
- **Elicitation:** supports `elicitation.form` (`elicitation.rs`) when client declares capability.
- **Host callbacks (`fs/*` & `terminal/*`):** `client.rs` is the internal HTTP/SSE client to OpenCode's server (NOT an ACP callback wrapper); ACP executes tools inside OpenCode's own server runtime. Live turn verification of zero `fs/*`/`terminal/*` callbacks: **[unverified — needs auth]** (Phase 2 live run).

## 4. Hooks & Lifecycle Signals **[verified]**
- **No Claude-style shell lifecycle hooks.** Extensibility is via **JS/TS plugins** (`opencode plugin {list,add,check,update,remove}`, `/api/plugin*`).
- **Live event stream:** `GET /api/event` (SSE) on `opencode serve`.
- **Current `protoagent` baseline:** `OpencodeBackend::hooks()` returns `None`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Store:** SQLite `opencode.db`, table `session` (`id`, `title`, `directory`, `parent_id`, `time_created`, `time_updated`, `time_archived`).
- **Current `protoagent` baseline (`crates/core/src/detect/opencode.rs`):** read-only cached connection pool (`MAX_CONNS = 16`, inode-checked) filtering `parent_id IS NULL AND time_archived IS NULL`.
- **ACP-vs-PTY parity:** Shared via the same OpenCode backend service / SQLite DB (`session/list` returned both ACP-created and prior CLI sessions).
- **CLI session management:** `opencode session {list,delete,export,import}`, `opencode run -c/-s/--fork/-w` (git worktree!).

## 6. Secondary / Alternative Protocols **[verified]**
- **`opencode serve [--hostname] [--port] [--cors] [--service] [--stdio]`:**
  - Prints `server listening on http://127.0.0.1:<port>` and an ephemeral `server password <secret>` to stdout.
  - All `/api/*` and `/openapi.json` routes require **HTTP Basic auth** (`opencode:<password>`); Bearer returns `401`.
  - Unknown GET paths (`/health`, `/doc`) return `200 text/html` (WASM web SPA) rather than `404`!
  - **`/openapi.json`** exposes **OpenAPI `3.1.0`** (`opencode HttpApi v0.0.1`, **174 paths**):
    - `/api/session*` (33 paths: `active`, `agent`, `background`, `command`, `compact`, `context`, `diff`, `environment`, `fork`, `form/{formID}/reply`, `generate`, `inbox`, `interrupt`, `message`, `model`, `move`, `permission/{requestID}/reply`, `prompt`, `revert`, `shell`, `synthetic`, `view`)
    - `/api/event`, `/api/rpc/{rpcID}/{method}`, `/api/permission/{request,saved}`, `/api/form`
    - `/api/{agent,command,config,credential,model,provider,skill,reference,project}`
    - `/api/{integration,mcp,plugin}*`, `/api/{fs,pty,shell,vcs,websearch,worktree}*`
    - `/api/experimental/*` (~76 paths incl. `persistent-pty/*`, `automation/*`, `artifacts/*`, `machine/*`, `session/{id}/{export,context/raw,terminal,wait}`, `voice/*`, `space/*`)
- **`opencode run --format json`** (one-shot JSON events).
- **`opencode service {start,restart,status,stop,get,set,unset}`** (background daemon lifecycle — **note:** running `opencode acp` without `--standalone` may spawn `opencode serve --service` in the background!).

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Current Stub (`OPENCODE_CAPS`) | Target with `AcpBackend` (#928) |
|---|---|---|
| `prompt_arg` | `None` | `None` (or `opencode run` for headless one-shot) |
| `permissions` | `None` | `--auto` (CLI) / `request_permission` (ACP) |
| `supports_model` | `false` | `true` (`-m provider/model#variant` / `configOptions`) |
| `headless` | `false` | **`true`** via `AcpBackend` (`opencode acp --standalone`) |
| `has_transcript` | `false` | `true` (SQLite `opencode.db`) |
| `movable` | `false` | `false` (until bundle export/import built) |

- **Implementation gotchas:**
  1. **Always check whether to pass `--standalone`** (note: `opencode acp --help` lists `--standalone` in global flags of top-level CLI — verify per-subcommand behavior before shipping, because in our probe `opencode acp` spawned a lingering `opencode serve --service`!).
  2. Read options from **`configOptions`** (`model`, `thought_level`, `mode`) — do not expect top-level `modes` or `models`.
  3. Default omitted `promptCapabilities.audio` to `false`.
  4. Do **not** build a second HTTP adapter around `opencode serve` when `opencode acp` already gives clean native ACP, structured diffs, and `session/fork`/`resume`/`delete`.
