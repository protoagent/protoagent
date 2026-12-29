# Dossier: GitHub Copilot CLI (`@github/copilot` `1.0.129`)

Deep capture/doc-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from built-in `copilot help acp|hooks|sessions` and official docs) · **[unverified — needs auth]** (requires `copilot login` for live turns).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `1.0.129` (npm `@github/copilot`, native binary `copilot-linux-x64/copilot` 258 MB)
- **Latest stable:** `1.0.129` — GitHub `github/copilot-cli` `v1.0.129` (`2026-12-18`)
- **Prerelease channels:** `prerelease` = `1.0.130-15`, `unstable` = `1.0.122-1.unstable...`
- **Runtime / startup latency:** Compiled binary · `1257 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `copilot --acp` (also `--acp --stdio`). NDJSON JSON-RPC 2.0 over stdio.
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"Copilot","title":"Copilot","version":"1.0.129"}`.
- **`agentCapabilities`:** `auth: {"logout":{}}`, `loadSession: true`, `mcpCapabilities: {"http":true,"sse":true}`, `promptCapabilities: {"image":true,"audio":false,"embeddedContext":true}`, `sessionCapabilities: {"close":{},"list":{}}`, `_meta: {"steering":{"supported":true},"github.com/copilot":{"approveReadOnlyShellCommands":false}}`.
- **`authMethods`:** `copilot-login` (`_meta["terminal-auth"]` runs `copilot login`).
- **Pre-auth `session/new`:** **SUCCEEDS**, returning `sessionId`, `modes` (URI-formatted IDs: `https://agentclientprotocol.com/protocol/session-modes#agent`, `#plan`, `#autopilot`), and `configOptions` (`mode`, `allow_all` permissions: `"off"` Manual / `"auto"` Assisted / `"on"` Allow All; eligible models add `contextTier`) — **no `models` top-level key**. Emits `available_commands_update` (×3, 36 commands) + `config_option_update`. `session/list` returns `[]`.
- **Documented ACP methods (`copilot help acp`):** `initialize`, `session/{new,load,list,prompt,set_config_option}`, `elicitation/create` (`mode: "form"` only), plus vendor **`_session/steering`** (`{sessionId, prompt}` → `{outcome: "injected"}` or `{outcome: "promptRequired", reason: "noRunningTurn"}`; never starts a turn!).
- **Foreground activity opt-in:** pass `clientCapabilities._meta["github.com/copilot"].events: ["assistant.turn_start", "assistant.idle", "session.idle"]` at `initialize` to receive **`github.com/copilot/sessionEvent`** notifications (`{sessionId, type, data, agentId?}`).

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update`:** `available_commands_update`, `config_option_update` observed live; full turn updates: **[unverified — needs auth]**.
- **Read-only shell permission quirk (`copilot help acp`):** in manual mode, Copilot prompts via `session/request_permission` even for **read-only shell commands** (`toolCall.kind: "execute"`, one-run only, `_meta: {"github.com/copilot": {readOnly: true}}`). Opt in to auto-approval via `clientCapabilities._meta["github.com/copilot"].approveReadOnlyShellCommands: true`.
- **Host callbacks (`fs/*` & `terminal/*`):** NOT documented in `copilot help acp`; unverified inside compiled 258 MB binary (**[unverified — needs auth]**).

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config paths (`copilot help hooks`):**
  - `~/.copilot/hooks/*.json` (`$COPILOT_HOME/hooks`)
  - `.github/hooks/*.json` (repo-level, requires folder trust)
  - `hooks` key in `settings.json`, `.github/copilot/settings.json`, or **`.claude/settings.json`**!
- **Schema:** `{ "version": 1, "hooks": { "<event>": [{ "type": "command", "bash"?, "powershell"?, "command"?, "matcher"?: regex, "cwd"?, "env"?, "timeoutSec"?: 30 }] } }` (OS overrides: `windows`, `linux`, `osx`).
- **Events:** both **lowerCamelCase** (`sessionStart`, `sessionEnd`, `userPromptSubmitted`, `preToolUse`, `postToolUse`, `agentStop`, `errorOccurred`) AND **Claude Code PascalCase** (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `SessionStart`, `SessionEnd`, `UserPromptSubmit`, `ErrorOccurred`, `Stop`, `SubagentStop`, `PreCompact`) which receive Claude snake_case stdin fields! `PermissionRequest`, `SubagentStart`, `Notification` keep camelCase fields + **`agent_id`**, `agent_type`, `parent_agent_id`.
- **`preToolUse` stdout JSON:** `{"permissionDecision": "deny"|"ask", "permissionDecisionReason": "..."}`.
- **Failure policy:** **timeout lets call run (fail-open)**; **hook failure denies it (fail-closed)**!

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path (`copilot help sessions`):** `~/.copilot/session-state/<session-id>/` (`events.jsonl`, `workspace.yaml`, `plan.md`, `session.db` SQLite for todos/sql tool, `checkpoints/`, `files/`). Index: `~/.copilot/session-store.db`. Permissions: `~/.copilot/permissions-config.json`.
- **CLI query:** `copilot sessions list --json`.
- **Resume / fork:** `-r/--resume [value]`, `--continue`, `-n/--name`. No `--fork` flag observed.

## 6. Secondary / Alternative Protocols **[verified]**
- `-p/--prompt <text> --output-format text|json` (JSONL), `--stream on|off`, `--usage-output-file <file>`, `--fleet`, `--decision boolean|choice`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Flag("-i")` (interactive) / `Flag("-p")` (print) |
| `permissions` | `--allow-all`/`--yolo`, `--allow-all-tools`, `--allow-all-paths`, `--allow-all-urls`, `--assisted-approval`, `--allow-tool`, `--deny-tool` |
| `supports_model` / `effort` | `true` (`--model`, `auto` allowed) / `true` (`--reasoning-effort none\|minimal\|low\|medium\|high\|xhigh\|max`) |
| `supports_sandbox` | `true` (`--sandbox`) |
| `supports_custom_agent` | `true` (`--agent <agent>`) |
| `has_transcript` | `true` (`~/.copilot/session-state/<sid>/events.jsonl`) |

- **Implementation gotchas:**
  1. Render mode **`name`**, never raw URI `id` (`https://agentclientprotocol.com/protocol/session-modes#agent`).
  2. Support **`_session/steering`** (shared convention with Kimi Code CLI!).
  3. Opt in to `github.com/copilot/sessionEvent` for clean foreground idle/turn signals if needed.
  4. Note asymmetric hook failure policy: timeout = allow, non-zero failure = deny.
