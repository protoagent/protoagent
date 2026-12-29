# Dossier: Gemini CLI (`@google/gemini-cli` `0.74.1`)

Deep code/doc-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read directly from installed bundle/docs) · **[unverified — needs auth]** (requires post-auth `session/prompt` run).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `0.74.1` (npm `@google/gemini-cli`, `bundle/gemini.js`)
- **Latest stable:** `0.74.1` — GitHub `google-gemini/gemini-cli` `v0.74.1` (`2026-12-17`)
- **Prerelease channels:** `preview` = `0.75.0-preview.1`, `nightly` = `0.76.0-nightly.20261218.gd2cc59adf`
- **Runtime / startup latency:** Node (`v26.12.1`) · `1180 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `gemini --acp` (deprecated alias: `--experimental-acp`). NDJSON JSON-RPC 2.0 over stdio (`runAcpClient`, `ndJsonStream`, `AgentSideConnection`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"gemini-cli","title":"Gemini CLI","version":"0.74.1"}`.
- **`agentCapabilities`:** `loadSession: true`, `sessionCapabilities: {"close":{}}`, `promptCapabilities: {"image":true,"audio":true,"embeddedContext":true}`, `mcpCapabilities: {"http":true,"sse":true}`.
- **`authMethods`:** `oauth-personal` (same Google account works as `agy`, separate OAuth cache in `~/.gemini/`), `gemini-api-key` (`_meta.api-key.provider = "google"`), `vertex-ai`, `gateway` (`_meta.gateway: {protocol:"google", restartRequired:"false"}`).
- **Handled methods (`GeminiAgent`, `bundle/gemini-GJLCGG2Y.js:18736–18935`):**
  - `initialize`, `authenticate` (accepts `_meta["api-key"]`, `_meta.gateway.{baseUrl, headers}`)
  - `session/new` (returns `{sessionId, modes, models}` — **no `configOptions`**; emits `available_commands_update`)
  - `session/load` (replays history via `streamHistory(messages)` + `available_commands_update`)
  - `session/prompt` (`/` and `$` slash commands; returns `{stopReason, usage, _meta.quota.{token_count, model_usage}}`)
  - `session/cancel`, `session/set_mode` (`default`, `autoEdit`, `yolo`, `plan`), `session/set_model` (`unstable_setSessionModel`), `session/close` (`unstable_closeSession`)
- **NOT implemented:** `logout`, `session/resume`, `session/fork`, `session/list`, `session/delete`, `session/set_config_option`, vendor `extMethod`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **Emitted `session/update` variants:** `agent_message_chunk`, `agent_thought_chunk` (also retry notices & attachment warnings), `user_message_chunk` (in `streamHistory`), `tool_call` (`pending|in_progress|completed|failed`), `tool_call_update` (`completed|failed`), `available_commands_update`, `usage_update` (`{used, size}`).
  - **Quirk:** `handleApprovalModeChanged` emits `"[MODE_UPDATE] <mode>"` as `agent_message_chunk` text instead of `current_mode_update`!
  - Schema mentions `plan`, `current_mode_update`, `config_option_update`, `session_info_update` — **none emitted** by `Session`.
- **`session/request_permission`:** `{sessionId, options, toolCall: {toolCallId, status:"pending", title, content, locations, kind, _meta?: {"gemini-cli": {mcp: {server_name, tool_name}}}}}`.
  - Option IDs (`ToolConfirmationOutcome`): `proceed_once` (`allow_once`), `cancel` (`reject_once`), plus (unless `getDisableAlwaysAllow()`) `proceed_always` (`allow_always`, session), `proceed_always_and_save` (`allow_always`, if `enablePermanentToolApproval`), `proceed_always_server` / `proceed_always_tool` (`allow_always`, MCP only).
  - External `@file` outside workspace also fires a synthetic permission request (`proceed_once` / `cancel`).
- **Host callbacks:**
  - `fs/read_text_file`: **YES** (`AcpFileSystemService`, only when advertised AND path is inside `root` AND NOT inside `~/.gemini`).
  - `fs/write_text_file`: **YES** (same guard).
  - `terminal/*`: **NO** (zero server-side calls).
- Live post-auth streaming/permission payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config paths & precedence:** `.gemini/settings.json` (project, fingerprinted by `TrustedHooksManager`, blocked in untrusted folders) > `~/.gemini/settings.json` (`$GEMINI_CLI_HOME/settings.json`) > `/etc/gemini-cli/settings.json` (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`) > extensions.
- **Types:** `"command"` (timeout in **ms**, default `60000`) and internal `"runtime"`. No `"http"` or `"prompt"` hooks.
- **Events (11):** `SessionStart`, `SessionEnd`, `BeforeAgent`, `AfterAgent`, `BeforeModel`, `AfterModel` (fires on **every output chunk**!), `BeforeToolSelection` (union aggregation across hooks), `BeforeTool`, `AfterTool`, `PreCompress`, `Notification`.
- **Stdin JSON:** common `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `timestamp`; env vars `GEMINI_PROJECT_DIR`, `GEMINI_PLANS_DIR`, `GEMINI_CWD`, `GEMINI_SESSION_ID`, `CLAUDE_PROJECT_DIR`.
- **Stdout JSON:** `systemMessage`, `suppressOutput`, `continue`, `stopReason`, `decision` (`allow|deny|block`), `reason`; `hookSpecificOutput.{tool_input, additionalContext, tailToolCallRequest, clearContext, llm_request, llm_response, toolConfig.{mode, allowedFunctionNames}}`.
- **Exit codes & failure policy:** JSON on stdout (or stderr) is parsed directly regardless of exit code. Plain-text fallback: `0` → allow, `1` → allow with warning, **any other exit code (incl. `2`)** → **deny** (code diverges from docs claiming only `2` blocks!). Timeout, spawn error, missing command, untrusted folder → **fail-open** (no `onFailure` field).
- **Subagent `agent_id`:** **NO** (telemetry only, omitted from hook payloads).
- **CLI injection:** **NONE** (only `gemini hooks migrate [--from-claude]`).

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `~/.gemini/tmp/<projectIdentifier>/chats/session-<YYYY-MM-DDTHH-MM>-<shortId>.jsonl` (subagents: `chats/<parentSessionId>/<safeSessionId>.jsonl`; `$GEMINI_CLI_HOME` overrides root; legacy `.json` still readable).
- **Format:** **JSONL** (line 1 = session metadata `{sessionId, projectHash, startTime, lastUpdated, kind, directories?, summary?}`, then message records and `{$set: {memoryScratchpad}}` patches).
- **ACP-vs-PTY parity:** **YES** — both use `GeminiChat` → `ChatRecordingService`.
- **Resume / fork flags & pitfalls:** `-r, --resume [latest|index|id]`, `--session-file <path>` (imports with a **new** UUID), `--session-id <uuid>` (errors if exists), `--list-sessions`, `--delete-session <index|uuid>`. **No `--fork` flag** in CLI or ACP.

## 6. Secondary / Alternative Protocols **[verified]**
- `-o, --output-format text|json|stream-json` (one-shot `-p` mode). `stream-json` emits `init`, `message` (`delta?: true`), `tool_use`, `tool_result`, `error`, `result` (`stats`).
- No `serve`/HTTP daemon, no bidirectional `stream-json` input, no `--json-fd`/`--input-file`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` (interactive default); `-p/--prompt` (headless); `-i/--prompt-interactive` |
| `permissions` | `--approval-mode default\|auto_edit\|yolo\|plan`, `-y/--yolo` *(mutually exclusive with `--approval-mode`!)*, `--policy`, `--admin-policy`, `--skip-trust` |
| `supports_model` | `true` (`-m/--model`, `--list-models`, `gemini models`) |
| `supports_effort` | `false` (no CLI flag) |
| `supports_sandbox` | `true` (`-s/--sandbox`, boolean only) |
| `supports_custom_agent` | `false` |
| `has_transcript` | `true` (`~/.gemini/tmp/<id>/chats/session-*.jsonl`) |

- **`AcpBackend` (#928) gotchas:**
  1. Launch with `gemini --acp`; gate out Resume/Fork/List/Delete UI actions (`sessionCapabilities` only has `close`).
  2. Parse `modes` (`autoEdit` camelCase) + `models` (no `configOptions`). Note CLI uses **`auto_edit` (snake_case)**!
  3. Watch for `"[MODE_UPDATE] <mode>"` emitted inside `agent_message_chunk` instead of `current_mode_update`.
  4. `fs/*` callbacks are invoked inside `root` (excl. `~/.gemini`); disable `clientCapabilities.fs` if sandbox bypass is unwanted.
  5. `HookAdapter` must remember plain-text exit codes other than `0`/`1` deny execution and `agent_id` is absent.
