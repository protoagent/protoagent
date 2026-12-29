# Dossier: Cursor CLI (`cursor-agent` `2026.12.23-045d656`)

Deep bundle-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `acp-lab/cursor/dist-package/`) · **[unverified — needs auth]** (requires `cursor-agent login`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `2026.12.23-045d656` (SHA256-verified archive in `acp-lab/cursor/`; system `~/.local/bin/cursor-agent` left at `2026.01.28-fd13201`)
- **Latest stable:** `2026.12.23-045d656` (`https://cursor.com/install`)
- **Version gap:** older `2026.01.28-fd13201` had **no `acp` subcommand at all**.
- **Runtime / startup latency:** Bundled Node SEA package (`dist-package/`) · `425 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `cursor-agent acp` (alias `agent acp`). NDJSON JSON-RPC 2.0 over stdio (`6136.index.js`, `./src/acp/*`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, **`agentInfo: null` (absent!)**.
- **`agentCapabilities`:** `loadSession: true`, `mcpCapabilities: {"http":true,"sse":true}`, `promptCapabilities: {"audio":false,"embeddedContext":false,"image":true}`, `sessionCapabilities: {"list":{}}` (plus `subagents: {}` conditionally when client advertises `clientCapabilities.subagents` or `_meta.subagents`).
- **`authMethods`:** `cursor_login` (pre-auth `session/new` returns **`-32000`**, instructing `agent login` then `authenticate("cursor_login")`).
- **Handled methods (`./src/acp/cursor-acp-agent.ts`):**
  - `initialize`, `authenticate` (`methodId === "cursor_login"` only), `session/new`, `session/load` (from `acp-sessions/<id>/store.db`), `session/list` (`unstable_listSessions` — **rejects `cursor` pagination with `invalidParams`!**), `session/set_mode` (`agent|code` → `"default"`, `plan|architect` → `"plan"`, `ask|chat` → `"search"`), `session/set_config_option` (`"model"`, `"mode"`, variant options), `session/set_model` (`unstable_setSessionModel`), `prompt` (calls `rejectIfPinnedTeamChanged()`), `cancel`.
  - **Vendor `extMethod` inbound:** `cursor/list_available_models`.
  - **Vendor `extMethod` outbound (agent → client):** `cursor/ask_question`, `cursor/create_plan`, `cursor/update_todos`, `cursor/task`, `cursor/generate_image`.
- **NOT implemented:** `logout`, `session/fork`, `session/resume`, `session/close`, `session/delete`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants:** `agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`, `current_mode_update`, `session_info_update`, plus vendor **`subagent_spawned`**, **`subagent_state_update`** (`_meta.cursor: {toolCallId, agentId, model?}`) when `subagents` cap negotiated.
  - Does **not** emit `usage_update` or `config_option_update`.
- **`session/request_permission` (`./src/acp/acp-decision-provider.ts`):**
  - Payload: `{sessionId, toolCall: {toolCallId, title, kind ("edit"|"execute"|"read"|"other"), status:"pending", content}, options}`.
  - Options: `allow-once` (`allow_once`), `allow-always` (`allow_always`, persists to allowlist; omitted when MCP `teamControl === "connectorToolValue"`), `reject-once` (`reject_once`). Ask-question fallback uses `__ask_question_skip__` (`reject_once`).
- **Host callbacks:**
  - `fs/read_text_file`, `fs/write_text_file`: **NO** (zero references in `6136.index.js`).
  - `terminal/*`: **NO** (zero references in `6136.index.js`).
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config paths (`8497.index.js`):**
  1. Enterprise: `/etc/cursor/hooks.json` (macOS `/Library/Application Support/Cursor/hooks.json`, Windows `C:\ProgramData\Cursor\hooks.json`)
  2. Team: `<workspace>/.cursor/managed/active-team-hooks/hooks.json`
  3. User: `~/.cursor/hooks.json`
  4. Project: `<workspace>/.cursor/hooks.json`
  5. **Auto-loaded Claude compat:** `~/.claude/settings.json`, `<workspace>/.claude/settings.json`, `<workspace>/.claude/settings.local.json` (`Notification` and `PermissionRequest` explicitly unsupported/`null`; `Glob` unsupported).
- **Schema:** `{ version: 1, hooks: { <event>: [{ type?: "command"|"prompt", command?, prompt?, model?, matcher?: regex, timeout?: seconds (default 60), loop_limit?: int|null (default 5), failClosed?: boolean }] } }`.
- **Native events (21):** `beforeShellExecution`, `beforeMCPExecution`, `afterShellExecution`, `afterMCPExecution`, `beforeReadFile`, `afterFileEdit`, `beforeTabFileRead`, `afterTabFileEdit`, `stop`, `beforeSubmitPrompt`, `afterAgentResponse`, `afterAgentThought`, `sessionStart`, `sessionEnd`, `preCompact`, `subagentStart`, `subagentStop`, `preToolUse`, `postToolUse`, `postToolUseFailure`, `workspaceOpen`.
- **Stdin JSON:** `hook_event_name`, `cursor_version`, `workspace_roots`, `user_email`, `conversation_id`, `session_id`, `generation_id`, `model`, `transcript_path`; `subagentStart`/`Stop` add **`subagent_id`**, `subagent_type`, `parent_conversation_id`, `agent_transcript_path` (no `agent_id` field).
- **Stdout JSON:** `permission` (`"allow"|"deny"|"ask"`), `user_message`, `agent_message`, `updated_input` (`preToolUse`), `additional_context` (capped at 10,000 chars), `continue`, `followup_message` (`stop`/`subagentStop`). Optional nested Claude `hookSpecificOutput` compat.
- **Exit codes & failure policy:** **`exitCode === 2` blocks**. Other non-zero exit / timeout / spawn error / invalid JSON → **fail-open by default**, **fail-closed ONLY when `failClosed: true` is set on the hook entry** (Claude-mapped hooks default to `failClosed: false, loop_limit: null`).
- **CLI injection:** `--on-session-start` / `--on-session-end` exist on `worker` subcommand only; no top-level `--hooks-dir`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Config dir:** `$CURSOR_CONFIG_DIR` → `$XDG_CONFIG_HOME/cursor` → `~/.cursor`.
- **ACP sessions (SEPARATE!):** `<config-dir>/acp-sessions/<sessionId>/store.db` (SQLite) + `meta.json` (`{schemaVersion:1, cwd, title?}`).
- **CLI/PTY chats:** `<config-dir>/chats/...` (`store.db`) + `.cursor/projects/<slug>/agent-transcripts/`.
- **ACP-vs-PTY parity:** **NO** — `cursor-agent acp` `loadSession` reads **only** `acp-sessions/<id>/store.db`.
- **Resume / fork:** `--resume [chatId]`, `--continue`, `ls`, `resume`, `create-chat`. **No `--fork`** in CLI or ACP.

## 6. Secondary / Alternative Protocols **[verified]**
- `-p/--print --output-format text|json|stream-json` (`--stream-partial-output` for `stream-json`).
- NDJSON events (`7000.index.js`): `system/init`, `user`, `assistant`, `thinking/delta`, `tool_call` (`started|completed`), `result` (`success`, `duration_ms`, `usage`).

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` |
| `permissions` | `-f/--force`, `--yolo`, `--auto-review`, `--mode plan\|ask`, `--plan`, `--approve-mcps`, `--trust` |
| `supports_model` / `effort` | `true` (`--model 'model[context=1m,effort=high]'`) / `false` (no standalone flag) |
| `supports_sandbox` | `true` (`--sandbox enabled\|disabled`) |
| `supports_custom_agent` | `false` |
| `has_transcript` | `true` (separate `acp-sessions/` vs `chats/`) |

- **Implementation gotchas:**
  1. Handle `agentInfo: null` gracefully in `AcpBackend`.
  2. Never send `cursor` pagination param to `session/list` (`invalidParams`).
  3. Negotiate `clientCapabilities.subagents` to receive `subagent_spawned` / `subagent_state_update`.
  4. Remember `failClosed: true` is **per-hook** (default fail-open!), and `acp-sessions/` does NOT share storage with PTY `chats/`.
