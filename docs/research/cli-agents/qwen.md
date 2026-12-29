# Dossier: Qwen Code (`@qwen-code/qwen-code` `0.34.0`)

Deep code/doc-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from installed chunks/docs) · **[unverified — needs auth]** (requires API key / `/auth` login).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `0.34.0` (npm `@qwen-code/qwen-code`)
- **Latest stable:** `0.34.0` — GitHub `QwenLM/qwen-code` `v0.34.0` (`2026-12-29`, 7h prior to audit; `sdk-typescript-v0.1.64` is only the TS SDK tag)
- **Prerelease channels:** `preview` = `0.34.1-preview.0`, `nightly` = `0.32.0-nightly.20261228.ee82e1d0`
- **Runtime / startup latency:** Node (`v26.12.1`) · `1083 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** **`qwen --acp`** (flag, NOT subcommand — `qwen acp --help` falls through to top-level help). NDJSON JSON-RPC 2.0 over stdio (`ndJsonStream`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"qwen-code","title":"Qwen Code","version":"0.34.0"}`.
- **`agentCapabilities`:** `loadSession: true`, `promptCapabilities: {"image":true,"audio":true,"embeddedContext":true}`, `sessionCapabilities: {"delete":{},"close":{},"fork":{},"list":{},"resume":{}}`, `mcpCapabilities: {"sse":true,"http":true}`, `_meta: {"imageCapability":{"autoHandlesWrongModel":true,"maxBytes":10380902,"maxImagesPerTurn":4},"automaticMemory":{"optOut":true}}`.
- **`authMethods`:** `openai` (`_meta: {"type":"terminal","args":["--auth-type=openai"]}`). Pre-auth `session/new` returns **`-32000`** with `data.authMethods`.
- **Handled methods (`QwenAgent`, `chunks/acpAgent-E6UAM7R4.js`):**
  - `initialize`, `authenticate`, `session/{new,load,resume,fork,list,close,delete}`, `prompt`, `cancel`, `session/set_mode`, `session/set_model` (`unstable_setSessionModel`, supports persist-default `_meta`), `session/set_config_option` (`configId`: **`"mode"`**, **`"model"`**, **`"workflow_mode"`**, **`"reasoning_effort"`**!).
  - Rich vendor **`extMethod`** (`qwen/*`): `qwen/permissions/getSettings`, `qwen/providers/{list,connect}`, `qwen/session/{recordTextElements,mcp-app/*,sources/*}`, `qwen/settings/{getCore,getMemory,setCoreValue,setHook,...}`, `qwen/skills/{delete,install,setEnabled}`, `qwen/control/{session,workspace}/*`, `qwen/status/session/*`.
- **NOT implemented:** `logout`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants:** all 11 standard variants (`agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`, `current_mode_update`, `config_option_update`, `session_info_update`, `usage_update`) + custom **`shell_output`**, **`a2ui`**.
- **`session/request_permission` (`chunk-LTZVVDW4.js`):** option IDs include `proceed_once` (`allow_once`), `proceed_once_and_switch_to_default`, `proceed_always`, `proceed_always_project`, `proceed_always_user` (`allow_always`), `cancel` (`reject_once`), `execute_in_sub_session`, `restore_previous`, dynamic `allow_session_workspace` / `allow_session_directory`, and `question:<uuid>`. Also supports `elicitation/create` (`clientCapabilities._meta["qwen.structuredQuestions"]`).
- **Host callbacks:**
  - `fs/read_text_file` & `fs/write_text_file`: **YES** (`AcpFileSystemService`), **disabled when `config.getShellExecutionSandbox?.()` is truthy**.
  - `terminal/*`: **NO** (zero server-side calls in `acpAgent-E6UAM7R4.js`).
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config paths & precedence:** System > SystemDefaults > User (`~/.qwen/settings.json`) > Workspace (`.qwen/settings.json`, trust-gated + fingerprinted via `loadHookApprovals`; enforced in non-interactive/ACP mode too!). Managed via `qwen hooks {list,doctor,disable,enable,remove}` and live `disableAllHooks`.
- **4 hook types:** `command` (shell or exec-form `args`; timeout in **seconds** default `60`, legacy `>= 1000` read as ms), `http` (POST JSON, URL whitelist, DNS SSRF check blocking private IPs unless `allowPrivateNetworkHooks: true`), `function` (JS, session-only), `prompt` (LLM evaluator returning `{"ok": bool, "reason"?, "additionalContext"?}`).
- **23 events (Claude-Code compatible):** `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `UserPromptSubmit`, `UserPromptExpansion`, `SessionStart`, `SessionEnd`, `SessionDelete`, `MessageDisplay`, `Stop`, `StopFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Notification`, `PermissionRequest`, `PermissionDenied`, `TodoCreated`, `TodoCompleted`, `InstructionsLoaded`, `FileChanged`.
- **`if` rule filtering:** single permission rule (`Bash(rm *)`, `Edit(**/*.ts)`, `mcp__github__*`) on `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PermissionDenied`. Does not inspect inside `$(...)` or backticks (always matches). **Caveat:** docs explicitly state *"Managed HTTP hooks run by `qwen serve` do not evaluate `if` yet."*
- **Stdin / stdout JSON:** Claude-Code compatible (`session_id`, `transcript_path`, `source_type?`, **`agent_id?`** from `resolveHookExecutionOwner`; stdout `hookSpecificOutput.{permissionDecision, permissionDecisionReason, updatedInput, updatedToolOutput}`, `terminalSequence`, `additionalContext`, `systemMessage`, `continue`).
- **Exit codes & failure policy:** `0` = success, **`2` = blocking**, other non-zero = non-blocking error (`124` = timeout). **`onFailure: "continue" | "block"`** honored for non-async `command`/`http` hooks on 8 events (`PreToolUse`, `PostToolUse`, `PostToolBatch`, `UserPromptSubmit`, `UserPromptExpansion`, `PreCompact`, `PermissionRequest`, `TodoCreated`). **`prompt` hooks do NOT support `onFailure` and always fail open.**
- **Subagent `agent_id`:** **YES** (`createBaseInput` emits `agent_id`, and `SubagentStart`/`SubagentStop` emit `agent_id`, `agent_type`, `agent_transcript_path`).
- **CLI injection:** **NONE** (`--safe-mode` disables all customizations; `--bare` skips auto-discovery).

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `~/.qwen/projects/<projectDir>/chats/<sessionId>.jsonl` (segmented/indexed cache; `--chat-recording=false` disables persistence).
- **ACP-vs-PTY parity:** **YES** — shared `ChatRecordingService` / `SessionService`.
- **Resume / fork:** `-c/--continue`, `-r/--resume [id]`, `--session-id <id>`, `--fork-session` (paired with `--resume`/`--continue`), `--restore-ask-user-question`.

## 6. Secondary / Alternative Protocols **[verified]**
- **Bidirectional `stream-json`:** `--input-format text|stream-json`, `-o/--output-format text|json|stream-json`, `--include-partial-messages`, `--json-schema <json|@file>`. Emits Claude-like events (`system`, `assistant`, `user`, `result`, `stream_event`, `control_request`/`can_use_tool`, `control_response`, `tool_use`, `tool_result`, `tool_progress`, `goal_state`).
- **Dual-output TUI sync:** `--json-fd <fd>`, `--json-file <path>`, `--input-file <path>`.
- **`qwen serve` (Stage 1 experimental, `--http-bridge` default `true`, port `4170`):** spawns primary `qwen --acp` child; 80+ HTTP/SSE routes (`/health`, `/acp`, `/events/multiplex`, `/models`, `/files`, `/git/*`, `/session/:id/*`); `--require-auth`, `--token`/`QWEN_SERVER_TOKEN`, `--event-ring-size` (8000) / `--event-ring-max-bytes` (8 MiB) SSE replay. Also `qwen daemon`, `qwen attach`, `qwen agents`, `qwen worker`, `qwen channel`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` (one-shot default!), `-p` (deprecated), `-i/--prompt-interactive` |
| `permissions` | `--approval-mode plan\|default\|auto-edit\|auto\|yolo`, `-y/--yolo` |
| `supports_model` / `effort` | `true` (`-m`) / `false` on CLI (available in ACP via `reasoning_effort`!) |
| `supports_sandbox` | `true` (`-s true\|false\|docker\|podman\|sandbox-exec`) |
| `supports_custom_agent` | `false` (`--max-subagent-depth` default 5) |
| `has_transcript` | `true` (`~/.qwen/projects/<id>/chats/<sid>.jsonl`) |

- **Implementation gotchas:**
  1. Launch with **`qwen --acp`**, NOT `qwen acp`.
  2. Ignore or gracefully render custom `sessionUpdate` types `shell_output` and `a2ui`.
  3. Notice **Claude-compatible hooks WITH `agent_id`** — `protoagent`'s existing `hooks.rs` Claude parser can almost directly reuse Qwen's hook JSON!
  4. Do not depend on `qwen serve` (Stage 1 experimental) when `qwen --acp` is already full-featured.
