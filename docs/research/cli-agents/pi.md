# Dossier: Pi (`@earendil-works/pi-coding-agent` `1.12.0`)

Deep doc/code-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from installed `docs/*.md` / `dist/`) · **[unverified — needs auth]** (requires provider API key for live prompts).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `1.12.0` (npm `@earendil-works/pi-coding-agent`)
- **Latest stable:** `1.12.0` — GitHub `earendil-works/pi` `v1.12.0` (`2026-12-25`)
- **PACKAGE MIGRATION TRAP:** old npm package **`@mariozechner/pi-coding-agent` (`0.73.1`, `2026-05-07`)** is superseded by **`@earendil-works/pi-coding-agent` (`1.12.0`)**! (`legacy-node20` dist-tag = `0.74.2`.)
- **Runtime / startup latency:** Node (`v26.12.1`) · `189 ms` to `get_state` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **NO native ACP.** Custom minimal bidirectional JSONL state machine via **`pi --mode rpc [--no-session]`**.
- **CRITICAL framing rule (`docs/rpc.md`):** split stdout **strictly on LF (`\n`)** (accept optional preceding `\r`). Do **NOT** use generic line readers like Node `readline` that split on Unicode `U+2028`/`U+2029` (valid inside JSON strings!).
- **Correlation:** every command accepts optional string `id`; response echoes `id`, `type: "response"`, `command`, `success`, `data` / `error`.
- **RPC commands on stdin (`docs/rpc-commands.md`):**
  - Prompting: `prompt` (`message`, `images?`, `streamingBehavior?: "steer"|"followUp"` → `data.disposition: "started"|"queued"|"handled"`), `steer`, `follow_up`, `abort`, `clear_queue`, `new_session` (`parentSession?`)
  - State: `get_state`, `get_messages`, `get_commands`
  - Model / thinking: `set_model`, `cycle_model`, `get_available_models`, `set_thinking_level` (`off|minimal|low|medium|high|xhigh|max`), `cycle_thinking_level`, `get_available_thinking_levels`
  - Queue / compaction / retry: `set_steering_mode` (`all|one-at-a-time`), `set_follow_up_mode`, `compact`, `set_auto_compaction`, `set_auto_retry`, `abort_retry`
  - Bash: `bash` (`command`, `excludeFromContext?`), `abort_bash`
  - Session tree: `get_session_stats`, `export_html`, `switch_session`, `fork` (`entryId`), `clone`, `get_fork_messages`, `get_entries` (`since?`), `get_tree`, `get_last_assistant_text`, `set_session_name`
- **Shutdown:** stdin EOF, SIGTERM, SIGHUP.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **Stdout events (`docs/json.md`, shared by `--mode json` and `--mode rpc`):**
  - Lifecycle: `agent_start`, `agent_end` (`messages`, `willRetry`), **`agent_settled` (`aborted`)**, `turn_start`, `turn_end` (`message`, `toolResults`)
  - **CRITICAL completion rule:** `agent_end` marks only one low-level run (retries, compaction, steering, follow-ups may continue!). Wait for **`agent_settled`** to know Pi is truly idle. If `prompt` returns `disposition: "handled"`, no run started (don't wait for `agent_settled`).
  - Messages: `message_start`, `message_update` (`assistantMessageEvent`: `start|text_start|text_delta|text_end|thinking_start|thinking_delta|thinking_end|toolcall_start|toolcall_delta|toolcall_end|done|error`), `message_end`
  - Tools: `tool_execution_start`, `tool_execution_update`, `tool_execution_end` (`toolCallId`, `toolName`, `result`, `isError`, `durationMs`)
  - Queue / state / compaction / retry: `queue_update`, `entry_appended`, `session_info_changed`, `thinking_level_changed`, `compaction_{start,end}`, `auto_retry_{start,end}`, `summarization_retry_*`, `bash_execution_update` (echoes `id`), `extension_error`
- **Permissions / Extension UI (`docs/rpc-extension-ui.md`):**
  - Pi has **NO built-in tool approval prompts** — all enabled tools execute without asking unless an extension gates them via `tool_call` + `ctx.ui`.
  - Bidirectional `extension_ui_request` / `extension_ui_response`: dialogs (`select`, `confirm`, `input`, `editor` with optional `timeout` ms auto-resolve) and fire-and-forget (`notify`, `setStatus`, `setWidget`, `setTitle`, `set_editor_text`). `ctx.hasUI` is `true` in RPC mode.
- **`fs/*` & `terminal/*`:** N/A (not ACP).
- Live prompt turn events: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **In-process JS/TS extensions** (no subprocess stdin/stdout JSON protocol):
  - Global: `~/.pi/agent/extensions/` (`--agent-dir` / `PI_CODING_AGENT_DIR`).
  - Project: `.pi/extensions/` (trust-gated via `~/.pi/agent/trust.json`; CLI `-a/--approve`, `-na/--no-approve`).
  - Explicit: `-e, --extension <path|builtin:name>` (still loads under `-ne/--no-extensions`).
- **Events (30+, `docs/extensions.md`):** `project_trust`, `resources_discover`, `mcp_servers_change`, `session_{start,info_changed,before_switch,before_fork,before_compact,compact,compact_failed,before_tree,tree,shutdown}`, `before_agent_start`, `agent_{start,end,before_settle,settled}`, `ui_prompt_{start,end}`, `turn_{start,end}`, `message_{start,update,end}`, `tool_execution_{start,update,end}`, `context`, `context_with_system`, `before_provider_headers`, `before_provider_request`, `after_provider_response`, `provider_stream_event`, `cache_warming_decision`, `model_select`, `thinking_level_select`, **`tool_call`**, `tool_result`, **`user_bash`**, `input`.
- **Rewrite / block:** `tool_call` mutates `event.input` in place and can return `{block: true, reason?, terminate?}`; `tool_result` chains middleware; `input` transforms/handles user input; `before_agent_start` mutates `message`/`systemPrompt`.
- **Failure policy:** **`tool_call` and `user_bash` are FAIL-CLOSED** (thrown errors block execution). All other events are **fail-open** (emit `extension_error`).
- **Subagent `agent_id`:** no built-in `agent_id`; nested tool calls carry `parentToolCallId` and `<parentId>/<n>`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `~/.pi/agent/sessions/--<encoded-cwd>--/<timestamp>_<session-id>.jsonl` (`--session-dir` / `PI_CODING_AGENT_SESSION_DIR` overrides).
- **Format:** **JSONL v3 tree** (`id`/`parentId` per entry; header `{"type":"session","version":3,"id","timestamp","cwd","parentSession"?}`). Entry types: `message`, `model_change`, `thinking_level_change`, `usage`, `compaction`, `context_edit`, `branch_summary`, `custom`, `custom_message`, `label`, `session_info`.
- **Mode parity:** Full parity across interactive, print, `json`, and `rpc` (unless `--no-session`).
- **Resume / fork pitfalls:** `-c/--continue`, `-r/--resume`, `--session <path|id>`, `--session-id <id>`, `--fork <path|id>`. `--fork` cannot combine with `--session`/`--continue`/`--resume`/`--no-session`. Non-interactive modes error if recorded `cwd` no longer exists.

## 6. Secondary / Alternative Protocols **[verified]**
- `pi --mode json "<prompt>"`: emits `session` header line + same event stream as RPC, then exits.
- `-p/--print`: final assistant text (auto-active when redirected).

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` (RPC rejects `@file` args) |
| `permissions` | **None** (tool gating only via `-t/--tools`, `-xt/--exclude-tools`, `-nt/--no-tools`, or extensions) |
| `supports_model` / `effort` | `true` (`--provider` + `--model provider/id:<thinking>`) / `true` (`--thinking off\|minimal\|low\|medium\|high\|xhigh\|max`) |
| `supports_sandbox` | `false` |
| `supports_custom_agent` | `false` (extensions can register custom CLI flags) |
| `has_transcript` | `true` (JSONL v3 tree) |

- **Implementation note:** clean candidate for an optional lightweight `PiRpcBackend` (`HeadlessProtocol`) — map `agent_start` → `Submit`, `agent_settled` → `TurnEnd`, `extension_ui_request` (`select`/`confirm`/`input`/`editor`) → `HeadlessEvent::Ask`. Use strict LF line splitting!
