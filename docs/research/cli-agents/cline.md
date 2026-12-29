# Dossier: Cline CLI (`cline` `3.0.77`)

Deep binary-bundle-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from embedded JS inside `bin/.cline`) · **[unverified — needs auth]** (requires `cline auth`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `3.0.77` (npm `cline`, Bun single-file binary `bin/.cline`)
- **Latest stable CLI:** `3.0.77` — GitHub `cline/cline` tag **`cli-v3.0.77`** (`2026-12-16`). *(Note: GitHub `Latest` release `v4.1.30` is the **VS Code extension**, not the CLI!)*
- **Prerelease channels:** `nightly` = `3.0.73-nightly.1792632285` (older than stable)
- **Runtime / startup latency:** Bun single-file binary · `489 ms` to `initialize` response · zero stdout noise (stderr logs `[acp] starting ACP mode over stdio…`)

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `cline --acp`. NDJSON JSON-RPC 2.0 over stdio (`class ae` / `AcpAgent`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"cline","version":"3.0.77"}`.
- **`agentCapabilities` (most minimalist of all 12 ACP CLIs!):** `loadSession: true`, `promptCapabilities: {"image":true,"audio":false,"embeddedContext":false}` — **NO `sessionCapabilities`, NO `mcpCapabilities`**.
- **`authMethods`:** `cline`, `cline-pass`, `openai-codex`. Pre-auth `session/new` returns **`-32000`** (`Authentication required: Call authenticate before starting a session`).
- **Handled methods:** `initialize`, `authenticate`, `session/new` (returns `modes: ["plan","act"]`, `models`, `configOptions`), `session/load` (replays messages; `resourceNotFound` if empty), `prompt`, `cancel`, `session/set_mode` (`plan|act` only), `session/set_model` (`unstable_setSessionModel`), `session/set_config_option` (`"provider"`, `"organization"`, `"model"`, `"mode"`, `"auto_approve"` boolean).
- **NOT implemented:** `logout`, `session/{list,fork,resume,close,delete}`, `extMethod`, `extNotification`.
- **VERIFIED BUG in `3.0.77`:** `newSession` and `loadSession` store `mcpServers` on the session entry, **but `buildConfig` and `ensureSessionManager` never read or forward `mcpServers`!** `buildConfig` also hardcodes `sandbox: false`, `defaultToolAutoApprove: false`, `toolPolicies: {"*":{autoApprove:false}}`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants:** `agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `tool_call`, `tool_call_update`, `current_mode_update`, `config_option_update`, `session_info_update` (`updatedAt` only at end of `prompt`).
  - Does **NOT** emit `plan`, `available_commands_update`, or `usage_update` (live usage/done/error events return `[]`).
- **`session/request_permission`:** `{sessionId, toolCall: {toolCallId, title: "<toolName>: <summary>", kind, status:"pending", rawInput}, options}`.
  - Options: `allow_once` (`allow_once`), `allow_always` (`allow_always`), `reject_once` (`reject_once`).
  - Emits `tool_call_update` (`pending`) before asking and `in_progress`/`failed` after.
- **Host callbacks:**
  - `fs/read_text_file`, `fs/write_text_file`: **NO**.
  - `terminal/*`: **NO**.
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **CRITICAL BUG verified in `3.0.77`:** CLI flag **`--hooks-dir <path>`** only runs `process.env.CLINE_HOOKS_DIR = t.hooksDir.trim()` — **`CLINE_HOOKS_DIR` has ZERO readers anywhere in `.cline`!** Runtime hook injection via `--hooks-dir` is currently a no-op!
- **Actual hook directories scanned (`CA(n)`):**
  1. `~/Documents/Cline/Hooks`
  2. `<CLINE_DIR>/hooks` (default `~/.cline/hooks`)
  3. `<workspace>/.clinerules/hooks`
  4. `<workspace>/.cline/hooks`
  - Scripts matched case-insensitively by event name with extensions `""`, `.sh`, `.bash`, `.zsh`, `.js`, `.mjs`, `.cjs`, `.ts`, `.mts`, `.cts`, `.py`, `.ps1`.
- **Events (9 active, `PreCompact` unmapped):** `TaskStart`, `TaskResume`, `TaskCancel`, `TaskComplete`, `TaskError`, `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `SessionShutdown` (`PreCompact` defined in enum, unmapped).
- **Stdin JSON:** `clineVersion`, `hookName`, `timestamp`, `taskId`, `sessionContext.rootSessionId`, `workspaceRoots`, `workspaceInfo`, `userId`, **`agent_id`**, **`parent_agent_id`**, plus event-specific payloads.
- **Stdout JSON:** full stdout or last line prefixed with `HOOK_CONTROL\t` → `{contextModification?, context?, cancel?: bool, review?: bool, errorMessage?, overrideInput?}` (context truncated to 50,000 chars).
- **Exit codes & failure policy:** **exit codes are NOT checked for blocking** (no exit-2 convention!). Errors, timeouts, and JSON parse failures **ALWAYS fail open**. Lifecycle hooks (`TaskStart` unless `blockingRunStartHooks`, `TaskComplete`, `TaskCancel`, `TaskError`, `UserPromptSubmit`, `SessionShutdown`) run detached.
- **`cline hook` subcommand:** reads JSON from stdin, logs to `CLINE_HOOKS_LOG_PATH` (default `hooks.jsonl`), prints `{}` and exits `0`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Paths:** `$CLINE_DIR` / `--config` (`~/.cline`), `$CLINE_DATA_DIR` / `--data-dir` (`~/.cline/data`), SQLite `<data-dir>/tasks.db`, session files `<data-dir>/sessions/<sessionId>/<sessionId>.messages.json` + `.compaction.json`.
- **ACP-vs-PTY parity:** Shared!
- **Resume / fork:** `--id <session-id>`, `cline history|h [delete|update|export <id>]` (`--json`, `--limit`). **No `--continue`, `--resume`, or `--fork`.**

## 6. Secondary / Alternative Protocols **[verified]**
- `cline --json "<prompt>"` (non-interactive NDJSON): emits `{"type":"agent_event","event":{...}}` and `{"type":"run_result",...}`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` *(WARNING: one-shot defaults to **yolo**! Pass `--auto-approve false` to opt out)* |
| `permissions` | `-p/--plan`, `-y/--yolo`, `--auto-approve <bool>` |
| `supports_model` / `effort` | `true` (`-P/--provider`, `-m/--model`) / `true` (`--thinking none\|low\|medium\|high\|xhigh`) |
| `supports_sandbox` | `false` (no `--sandbox` flag; `--data-dir` isolates state) |
| `supports_custom_agent` | `false` |
| `has_transcript` | `true` (`tasks.db` + `*.messages.json`) |

- **Implementation gotchas:**
  1. Do **NOT** rely on `--hooks-dir` in `3.0.77` until upstream wires `CLINE_HOOKS_DIR` into `CA(n)`.
  2. Do **NOT** expect `mcpServers` passed in `session/new` to work in `3.0.77`.
  3. Gate out all session list/resume/fork/close/delete controls and plan/usage widgets in `AcpBackend`.
  4. For one-shot CLI steps, always pass `--auto-approve false` (or `--plan`) unless yolo is explicitly intended!
