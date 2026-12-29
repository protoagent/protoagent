# Dossier: Mistral Vibe CLI (`mistral-vibe` `3.2.9`)

Deep source-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from installed Python packages in `acp-lab/uv-vibe/`) · **[unverified — needs auth]** (requires Mistral AI Studio login / `MISTRAL_API_KEY`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `3.2.9` (PyPI `mistral-vibe` via `uv` venv; installs `vibe`, **`vibe-acp`**, **`vibe-app-server`**)
- **Latest stable:** `3.2.9` — GitHub `mistralai/mistral-vibe` `v3.2.9` (`2026-12-23`) == PyPI `3.2.9`
- **Runtime / startup latency:** Python `3.13.5` + `mistralai-vibe-harness 0.1.53` · **`4231 ms`** to `initialize` response (slowest of all 14 targets!) · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** **`vibe-acp`** (separate binary, NOT `vibe --acp`). NDJSON JSON-RPC 2.0 over stdio (`vibe/acp/agent.py`, built atop `vibe-app-server` / `LocalHarnessHost`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"@mistralai/mistral-vibe","title":"Mistral Vibe","version":"3.2.9"}`.
- **`agentCapabilities`:** `loadSession: true`, `promptCapabilities: {"image":true,"audio":false,"embeddedContext":true}`, `mcpCapabilities: {"http":true,"sse":false}`, `sessionCapabilities: {"list":{},"delete":{},"fork":{},"resume":{},"close":{}}`, `auth: {"logout":{}}`.
- **`authMethods`:** `browser-auth` (plus `vibe-setup` terminal auth if client sets `_meta["terminal-auth"]: true`). Pre-auth `session/new` returns **`-32000`** (`Sign in to Mistral to continue.`).
- **Handled standard methods:** `initialize`, `authenticate`, `logout`, `session/{new,load,list,fork,resume,close,delete}`, `prompt`, `cancel`, `session/set_mode`, `session/set_config_option` (`"mode"`, `"agent"`, `"model"`, `"thinking"`, `"max_turns"`, `"max_tokens"`).
  - **NOT implemented:** `session/set_model` (must use `set_config_option` with `configId: "model"`!). SSE MCP transport raises `ConfigurationError`.
- **Vendor `extMethod` (prefixed `_`):** `auth/{status,signOut}`, `config/schema`, `session/{set_title,delete}`, `trust/{status,decision}`, `rewind/{preview,to}`, `loops/{list,create,delete,clear}`, `review/{state,baseline,turnDiff,hunks,approve,revert}`, `connectors/*`, `identity/read`, `account/read`, `logLevel/{read,write}`, `voice/*`. Vendor notifications: `_session/retrying`, `_config/changed`, `_voice/*`.

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants:** `agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `tool_call`, `tool_call_update`, `plan`, `available_commands_update`, `config_option_update`, `session_info_update`, `usage_update` (resent every 60s as keepalive).
- **`session/request_permission` (`agent.py:1565`, `utils.py:34`):**
  - Options: `allow_once`, `allow_once_outside_workspace` (`allow_once`), `allow_always` / `allow_session_exact` / `allow_session_directory_recursive` (`allow_always` session), `allow_always_permanent` / `allow_permanent_exact` / `allow_permanent_directory_recursive` (`allow_always` permanent), `reject_once` (`reject_once` with feedback).
  - Supports `elicitation.form` for `ask_user_question`.
- **Host callbacks — FULL `fs/*` AND `terminal/*`:**
  - `fs/read_text_file`, `fs/write_text_file`: **YES** (`AcpClientToolHandler`, `vibe/acp/tool_io.py`).
  - `terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release`: **YES** (when advertised in `clientCapabilities.terminal`).
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config paths & precedence:**
  1. Managed: `/etc/mistral-vibe/hooks.toml` + `/etc/mistral-vibe/hooks.d/*.toml` (always active, ignores folder trust)
  2. Project: `<root>/.vibe/hooks.toml`
  3. User: `$VIBE_HOME/hooks.toml` (default `~/.vibe/hooks.toml`)
  - Format: TOML `[[hooks]]` (`name`, `type`, `command`, `match?`, `timeout?` default `60s`, **`strict?: bool` default `false`**, `description?`). Max 65,536 bytes / 128 hooks per plugin. No `--hooks-dir` flag.
- **Events (9 total):**
  - Turn hooks (6 authorable): `pre_tool`, `post_tool`, `pre_agent`, `pre_llm`, `post_llm`, `post_agent`
  - Host lifecycle (3): `notification` (`approval_requested|question_asked|turn_completed|turn_failed`, fire-and-forget), `session_start` (`startup|resume|clear|fork`, supports `additional_context`), `session_end` (`exit|clear|other`, 2s close grace)
- **Foreign hook adapters (`vibe/core/plugins/`):**
  - **Claude Code (`_claude.py`):** translates `PreToolUse` → `pre_tool`, `PostToolUse` → `post_tool`, `Stop` → `post_agent` (sync shell only; rejects `if`/`args`/`shell`/`async`).
  - **Kimi Code (`_kimi.py`):** translates `PreToolUse`, `PostToolUse`, `Stop`.
  - **Codex (`_codex.py`):** explicitly unsupported (`hooks_unsupported`).
  - **OpenCode (`_foreign.py`):** skills + declarative MCP only (plugins rejected).
- **Stdin JSON:** `session_id`, `transcript_path`, `cwd`, `parent_session_id`, `hook_event_name`, plus event payloads (no `agent_id`; uses `agent_name`, `turn_id`, `parent_session_id`).
- **Stdout JSON (REWRITE/REPLACE!):** `{decision?: "deny", reason?, system_message?, hook_specific_output?: {tool_input?, prompt?, additional_context?}}`.
  - `pre_tool`: deny skips tool; `tool_input` rewrites args.
  - `post_tool`: deny replaces tool result; `additional_context` appends.
  - `pre_agent`: deny skips message; `prompt` rewrites prompt; `additional_context` appends.
  - `pre_llm`: deny stops turn. `post_llm`/`post_agent`: deny triggers retry with `reason` as feedback.
- **Exit codes & `strict`:** **NO exit-code-2 convention** — any non-zero exit / timeout / invalid JSON raises `HookCommandError`:
  - `strict: false` (default) → **fail-open** (warning + continue).
  - `strict: true` (allowed on `pre_tool`, `post_tool`, `pre_agent`, `pre_llm`, `post_llm`) → **fail-closed** (skip/clear/reject).

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `~/.vibe/logs/session/<session-dir>/` (`$VIBE_HOME` overrides).
- **Format:** `meta.json`, `CURRENT`, `journal/<16-digits>.jsonl` or `logs/<16-digits>-<32-hex>.jsonl`, `generations/`, `scheduled-loops.json`, `tool-calls.jsonl` (legacy also `.session_index.json` + `messages.jsonl`).
- **ACP-vs-PTY parity:** **YES** — both `vibe` and `vibe-acp` run on `vibe-app-server` / `LocalHarnessHost`.
- **Resume / fork:** `-c/--continue`, `--resume [id]`, `--session-id <UUID>`. No CLI `--fork` (ACP/app-server only).

## 6. Secondary / Alternative Protocols **[verified]**
- `vibe -p ... --output text|json|streaming` (`--max-turns`, `--max-price`, `--max-tokens`, `--time-limit`, `--output-dir` writes `export.json` + `session/` + `subagents/`).
- **`vibe-app-server`** (`--multiplex`, `--cli-plugins`, `--no-target-preload`, `--disable-external-monitoring`): compact NDJSON JSON-RPC 2.0 with 100+ methods (`session/*`, `hooks/{list,save,delete}`, `review/*`, `loops/*`, `mcp/*`, `plugins/*`, `skills/*`, `goal/*`).

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` / `-p` / `--prompt-file` |
| `permissions` | `--approval-policy ask\|accept-edits\|smart-approve\|auto-approve`, `--auto-approve` (`--yolo`), `--smart-approve`, `--trust` |
| `supports_model` / `effort` | `true` (`--model`) / `true` (`--thinking off\|low\|medium\|high\|xhigh\|max`) |
| `supports_sandbox` | `false` |
| `supports_custom_agent` | `true` (`--agent <NAME>`) |
| `has_transcript` | `true` (`~/.vibe/logs/session/`) |

- **Implementation gotchas:**
  1. Launch binary is **`vibe-acp`**, and handshake timeout **must be `>= 10–15s`** (`4.2s` cold start).
  2. Switch models via `session/set_config_option` (`configId: "model"`), NOT `session/set_model`.
  3. Advertise `fs`/`terminal` carefully — Vibe **actually invokes all 7 callbacks**.
  4. `hooks.toml` has no exit-2 convention; use `strict: true` for fail-closed gating.
