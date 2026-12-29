# Dossier: Block Goose (`goose` & `goose-acp` `1.64.0`)

Deep source/CLI-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `block/goose` source / CLI `--help`) · **[unverified — needs auth]** (requires `goose configure` setting `GOOSE_PROVIDER`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `1.64.0` (both `goose` and standalone `goose-acp` Linux `x86_64` release binaries)
- **Latest stable:** `1.64.0` — GitHub `block/goose` `v1.64.0` (`2026-12-17`)
- **Runtime / startup latency:** Rust native binaries · **`goose-acp`: `1 ms`** · **`goose acp`: `4 ms`** (fastest of all 14 targets!) · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:**
  - `goose acp [--with-builtin <NAME,...>] [--enable-scheduler]` (includes `_meta.goose.localInference`)
  - `goose-acp [--with-builtin <NAME,...>]` (standalone lightweight ACP binary, 24 MB vs 213 MB)
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"goose","version":"1.64.0"}`.
- **`agentCapabilities`:** `loadSession: true`, `promptCapabilities: {"image":true,"audio":false,"embeddedContext":true}`, `mcpCapabilities: {"http":true,"sse":false}`, `sessionCapabilities: {"list":{},"delete":{},"close":{}}`, `auth: {}`, `_meta: {"goose": {"recipeParameterScopes": {}, "localInference": {}}}` (`localInference` absent in `goose-acp`).
- **`authMethods`:** `goose-provider` (`goose configure`).
- **CRITICAL error-code quirk:** unconfigured `session/new` returns **`-32603` (Internal error)** with `data: "Failed to resolve provider and model: Configuration value not found: GOOSE_PROVIDER"` instead of `-32000` (Authentication required)!
- **Source modules (`block/goose` `crates/goose/src/acp/server/`):** `agent_mentions`, `agent_requests`, `apps`, `config`, `context_report`, `custom_dispatch`, `diagnostics`, `dictation`, `dispatch`, `elicitation`, `extensions`, `fork_session`, `list_sessions`, `live_voice`, `load_session`, `local_inference`, `manage_sessions`, `message_meta`, `new_session`, `onboarding`, `prompts`, `providers`, `recipe`, `resources`, `schedule`, `slash_commands`, `sources`, `tool_calls`, `tool_notifications`, `tools`.
- **Vendor custom RPC (`crates/goose-acp-types/src/custom_requests.rs`):**
  - `_goose/unstable/session/extensions/{add,remove}`
  - `_goose/unstable/tools/list`
  - `_goose/unstable/resources/read`
  - plus `recipe` and `schedule` custom request modules.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **Standard `session/update`:** `SessionInfoUpdate`, `CurrentModeUpdate`, plus standard ACP updates via `crates/goose/src/acp/` (`tool_call_notifier.rs`). Live post-auth update stream: **[unverified — needs auth]**.
- **Vendor custom notifications (`crates/goose-acp-types/src/custom_notifications.rs`):**
  - `_goose/unstable/session/update` with `sessionUpdate` tags: `usage_update` (`SessionUsageUpdate`), `status_message`, `message_usage`, `live_voice_interaction_ended`
  - `_goose/unstable/providers/authentication/device-code` (`ProviderDeviceCodeNotification`)
- **Permissions & host callbacks:** `agent_requests.rs` has zero references to `read_text_file` / `write_text_file` / `terminal` (tools execute through Goose's MCP/builtin extensions inside Goose itself). Full live `request_permission` payload: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **No Claude-style shell lifecycle hooks** verified in `goose --help`. Goose uses MCP extensions, recipes, and plugins (`goose plugin`, `goose recipe`).

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **CLI session management (`goose session`):** `list`, `remove`, `export`, `import` (**imports from JSON or Claude Code / Codex / Pi `.jsonl`!**), `diagnostics`, `rename`.
- **Flags:** `-n/--name`, `--session-id <id>`, `-r/--resume`, `--fork` (paired with `--resume`), `--edit` (opens session in `$EDITOR` before resuming/forking!), `--history`.
- **On-disk DB format:** SQLite (exact live path unverified pre-auth; no `~/.config/goose` created yet in clean environment).

## 6. Secondary / Alternative Protocols **[verified]**
- **`goose serve`:** starts **ACP over HTTP and WebSocket**! Flags: `--host` (`127.0.0.1`), `--port` (`3284`), `--tls`, `--tls-cert-path`, `--tls-key-path`, `--platform cli|desktop`, `--with-builtin`, `--dangerously-unauthenticated` (default requires `GOOSE_SERVER__SECRET_KEY`).
- `goose run` (instruction file or stdin), `goose mcp` (run bundled MCP server), `goose term` (terminal-integrated session), `goose gateway`, `goose schedule`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `goose run` (instruction file / stdin) |
| `permissions` | Via provider/extension config (no `--yolo` flag on top-level `goose session`) |
| `supports_model` / `effort` | Configured via `GOOSE_PROVIDER` / `GOOSE_MODEL` |
| `supports_sandbox` | `false` |
| `supports_custom_agent` | `false` (uses recipes & extensions) |
| `has_transcript` | `true` (`goose session export/import`) |

- **Implementation gotchas:**
  1. Treat **`-32603`** mentioning `GOOSE_PROVIDER` as an **auth/onboarding error**, not a crash!
  2. `goose-acp` (`1 ms`) is ideal for lightweight stdio ACP if `localInference` isn't needed; `goose acp` (`4 ms`) enables `localInference` and `--enable-scheduler`.
  3. Ignore `_goose/unstable/*` custom notifications unless specifically rendering Goose usage/status metadata.
