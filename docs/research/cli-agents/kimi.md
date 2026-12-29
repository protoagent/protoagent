# Dossier: Kimi Code CLI (`@moonshot-ai/kimi-code` `2.11.1`)

Deep code-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `dist/main.mjs`) · **[unverified — needs auth]** (requires `kimi login`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `2.11.1` (npm `@moonshot-ai/kimi-code`)
- **Latest stable:** `2.11.1` — matches npm `latest`, `https://code.kimi.com/kimi-code/latest`, and `https://code.kimi.ai/kimi-code/latest`
- **Prerelease channels:** `canary` = `2.12.0-canary.20261229020126-ad911e3`
- **DEPRECATION TRAP:** PyPI **`kimi-cli` `1.52.0`** (`MoonshotAI/kimi-cli`) is **no longer maintained** — every command prints a stub notice pointing to `code.kimi.com/kimi-code/install.sh` / `@moonshot-ai/kimi-code`.
- **Runtime / startup latency:** Node (`v26.12.1`), unminified `dist/main.mjs` (24.7 MB) · `755 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `kimi acp [--login] [--region mainland-cn|global]`. NDJSON JSON-RPC 2.0 over stdio.
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"Kimi Code CLI","version":"2.11.1"}`.
- **`agentCapabilities`:** `loadSession: true`, `promptCapabilities: {"image":true,"audio":false,"embeddedContext":true}`, `sessionCapabilities: {"list":{},"resume":{},"close":{},"delete":{},"fork":{},"additionalDirectories":{}}`, `mcpCapabilities: {"http":true,"sse":true}`, `auth: {"logout":{}}`, `_meta: {"steering":{"supported":true}}`.
- **`authMethods`:** `login` (`type: "terminal"`, `_meta["terminal-auth"]` runs `kimi login` or `kimi acp --login`). Pre-auth `session/new` returns **`-32000`** (`Authentication required`) and logs JSON info to stderr.
- **Handled methods (`dist/main.mjs:23408995–23419215`):**
  - `initialize`, `authenticate` (`methodId: "login"` only), `logout`
  - `session/new` (honors `additionalDirectories` & `mcpServers`), `session/load` (replays history), `session/resume` (no replay), `session/fork` (warns & ignores `additionalDirectories`/`mcpServers`), `session/list` (**filters by `visibility: "acp"`!**), `session/close`, `session/delete`
  - `prompt`, `cancel`, `session/set_mode`, `session/set_model`, `session/set_config_option` (`configId`: `"model"`, `"mode"`, `"thinking"`)
  - **Vendor RPC:** **`_session/steering`** (`acpSession.steer(params.prompt)`)

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants:** all 11 standard variants (`agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`, `current_mode_update`, `config_option_update`, `session_info_update`, `usage_update`) + custom **`notice`**.
- **CRITICAL mode naming inversion (`ACP_MODES`):**
  - `default` (manual) · `plan` (read-only) · **`yolo`** ("Ask When Needed" — **LESS permissive!**) · **`auto`** ("Never Ask" — **MOST permissive!**)
- **`session/request_permission`:**
  - Standard: `approve_once` (`allow_once`), `approve_always` (`allow_always`), `reject` (`reject_once`); parser also accepts legacy `approve` / `approve_for_session`.
  - Plan review: `plan_opt_<i>` / `plan_approve` (`allow_once`), `plan_revise` / `plan_reject_and_exit` (`reject_once`).
  - `AskUserQuestion`: prefers `elicitation/create` (`clientCapabilities.elicitation.form`); otherwise falls back to `request_permission` with `q0_opt_<i>` / `q0_skip` (first question only).
- **Host callbacks — FULL `fs/*` AND `terminal/*`:**
  - `fs/read_text_file`, `fs/write_text_file`: **YES** (`AcpHostFileSystem`, fallback to local FS for `stat`/`readdir`/`walk`/`mkdir`/`remove`/binary).
  - `terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release`: **YES** (`AcpProcessService` + `ContextTerminalHandle`), triggered for `bash -c` invocations with `NO_COLOR=1` and `TERM=dumb` (4 MiB buffer, 250 ms polling).
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config path:** TOML **`[[hooks]]`** in `$KIMI_CODE_HOME/config.toml` (default `~/.kimi-code/config.toml`; also reloadable from `managedPolicy`). Schema: `{event, matcher?, command, timeout? (1..600s, default 30s)}`. No `.kimi/settings.json` loader; no `hooks` CLI subcommand.
- **Events (20, `HOOK_EVENT_TYPES`):** `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PermissionResult`, `UserPromptSubmit`, `UserPromptQueued`, `TurnStarted`, `Stop`, `StopFailure`, `Interrupt`, `SessionStart`, `SessionEnd`, `SessionHeartbeat`, `SubagentStart`, `SubagentStop`, `TaskStarted`, `PreCompact`, `PostCompact`, `Notification`.
- **Stdin JSON (snake_case):** `hook_event_name`, `session_id`, `cwd`, `session_title?`; `PreToolUse` (`tool_name`, `tool_input`, `tool_call_id`), `PostToolUse`/`Failure` (+ `tool_output` truncated to **2000 chars** / `error`), `TaskStarted` (`task_id`, `kind`, `description`, `status`, `detached`, `started_at`), `SubagentStart`/`Stop` (`agent_name`, `prompt`/`response`, `session_title`).
- **Stdout JSON (`HookJsonOutputSchema`):** `message`, `hookSpecificOutput.{message, permissionDecision ("deny" blocks), permissionDecisionReason, additionalContext, updatedInput, updatedToolOutput}`.
- **Exit codes & failure policy:** **`exitCode === 2` blocks** (`reason = stderr.trim()`); `0` parses stdout JSON (invalid JSON silently allowed); all other exit codes, timeouts (default 30s, SIGTERM + 100 ms SIGKILL), spawn errors → **fail-open** (`action: "allow"`). No external `onFailure` option.
- **Subagent `agent_id`:** **NO** (`agent_name` only on `SubagentStart`/`Stop`).
- **CLI injection:** **NONE**.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `~/.kimi-code/sessions/<handlerScope>/<sessionId>/` (`wire.jsonl`, `state.json`, `context.jsonl`, `session-meta/`). Subagents: `agents/<agentId>/wire.jsonl`.
- **ACP-vs-PTY parity:** Shared store, **BUT** ACP `session/list` filters by **`visibility: "acp"`**, so PTY sessions are hidden from ACP `session/list`! (`kimi session list` / `export` / `fork` see all.)
- **Resume / fork flags & bug:** `-S, --session [id]`, `-c, --continue`, `kimi fork`, `kimi export`, `kimi import-sessions` (from Claude Code & Codex!).
  - **Bug verified in `2.11.1`:** `writeResumeHint()` prints `kimi -r <sessionId>`, **but `-r` is NOT a valid CLI flag** (actual flag is `-S` / `--session`).

## 6. Secondary / Alternative Protocols **[verified]**
- `-p/--prompt` (`--stdin` / `--file`) with `--output-format text|stream-json` (OpenAI-style JSONL: `role: "meta" | "assistant" | "tool"`; note `writeThinkingDelta()` is a no-op).
- `kimi web` (hidden alias `kimi server` with `rotate-token`, `ensure-daemon`, `legacy-kill`) and `kimi rc|remote` (Remote Control web UI).

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Flag("-p")` (with `--stdin` / `--file`) |
| `permissions` | `--plan`, `-y/--yolo` (ask-when-needed!), `--auto` (never-ask!) |
| `supports_model` / `effort` | `true` (`-m`) / `false` on CLI (ACP `thinking` config option!) |
| `supports_sandbox` | `false` |
| `supports_custom_agent` | `true` (`--agent`, `--agent-file`, cannot combine with `-S`/`-c`) |
| `has_transcript` | `true` (`wire.jsonl`) |

- **Implementation gotchas:**
  1. **Critical:** map bypass mode to **`--auto`**, NOT `--yolo` (Kimi inverts the usual convention!).
  2. Be ready to handle **both `fs/*` AND `terminal/*` client callbacks** (sandbox them if advertised!).
  3. Support **`_session/steering`** (same method name as GitHub Copilot CLI — emerging de-facto convention!).
  4. Never rely on `kimi -r` from stdout hints; always use `kimi -S <id>`.
  5. Handle `visibility: "acp"` difference when listing sessions across ACP and PTY.
