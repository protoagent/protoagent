# Dossier: Antigravity CLI (`agy` `1.6.5` — `protoagent` Baseline)

Deep source/capture-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `crates/core/src/backend/agy.rs`, `feed/agy.rs`, `detect/agy.rs`, and `agy --help`) · **[unverified — needs auth]** (post-auth `session/prompt` ACP live run pending).

## 1. Version & Distribution Audit **[verified]**
- **Installed in system & symlinked in `acp-lab`:** `1.6.5` (`/home/mike/.local/bin/agy`, updated `2026-12-29`)
- **Runtime / startup latency:** Native compiled binary · **`81 ms`** to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `agy acp`. NDJSON JSON-RPC 2.0 over stdio.
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"Antigravity ACP Server","version":"1.6.5"}`.
- **Quirk — duplicated camelCase & snake_case capability keys:** emits *both* `loadSession` + `load_session`, `sessionCapabilities` + `session_capabilities`, `mcpCapabilities` + `mcp_capabilities`.
- **`agentCapabilities`:** `loadSession: true`, `promptCapabilities: {"image":true,"audio":true,"embeddedContext":true}`, `sessionCapabilities: {"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{},"fork":{}}`, `mcpCapabilities: {"http":true}`, `auth: {"logout":{}}`, `_meta: {"antigravity":{"tier":true,"systemPrompt":{"append":true},"autoReview":true,"turnUsage":true}}`.
- **`authMethods`:** `oauth-personal` (Google account), `gemini-api-key`, `agent-platform` (Vertex AI ADC).
- **`session/new` response:** succeeds immediately with existing login; returns **ALL THREE** option schemas simultaneously: `modes` (`default`, `accept-edits`, `plan`), `models` (23 entries), *and* `configOptions` (3 categories: `model`, `thought_level`, `mode`), plus `_meta`. Emits `available_commands_update` and `usage_update`. `session/list` returns live sessions.

## 3. Streaming Updates, Permissions & Host Callbacks
- Initial notifications: `available_commands_update`, `usage_update` **[verified]**.
- Full live `session/prompt` / `request_permission` / `fs/*` / `terminal/*` trace: **[unverified — needs auth/Phase 2 live run]** (already authenticated locally).

## 4. Hooks & Lifecycle Signals **[verified]**
- **No shell lifecycle hooks** (`hooks() -> None`).
- Uses native **OSC 7501** turn reporting (`osc7501_turns: true`, checked in `crates/daemon/src/registry.rs:71`), native `stream-json` `HeadlessProtocol`, and `--settings` inline/file JSON overrides for session-only settings.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Paths (`~/.gemini/antigravity-cli/`):**
  - `conversation_summaries.db` (SQLite: `snapshot`, `probe`, `list_sessions`, `session_titles`, `agy_subagents`, `agy_subagent_counts`, `summary_fallback`). A subagent is at work when `status` is `CASCADE_RUN_STATUS_RUNNING` or `not_fully_idle` is set (its turn ended, it waits for its own subagents); `killed = 0` alone also matches finished ones
  - `conversations/<sid>.db`
  - `brain/<sid>/.system_generated/logs/transcript.jsonl` (`PLANNER_RESPONSE`, `GENERIC`, `SYSTEM_MESSAGE`, `USER_INPUT`) + subagent transcripts & artifacts
- **`MoveBundle` (`AgyMoveBundle`):** exports/imports `conversations/<sid>.db` + `brain/<sid>/**` + `summary.json` for cross-node session migration!
- **Catalog cache:** `<home>/cache/agy-models.json` (`AGY_MODEL_CACHE_TTL = 6 * 3600s`) + `agy_custom_agents(workdir)`.
- **PID → session id:** `supports_pid_session_id() = true`.
- **Resume flags:** `-c/--continue`, `-r/--resume/--conversation <id>`.

## 6. Secondary / Alternative Protocols **[verified]**
- **Interactive `stream-json` (`feed/agy.rs`, `AgyHeadless`):** `--input-format stream-json --output-format stream-json` (`--json-schema` supported for final result). Events: `init`, `user` (daemon-echoed because `echoes_input: false`), `step_update` (`thinking|thought`, `agent_response` with `text_delta`, `tool` with PascalCase param normalization), `result` (`usage`, `context_window`, `status`, `cost_usd: 0.0`).
- **Web UI & Remote Control:** `--hub [--hub-port]`, `--remote-control`, `--remote-agent`, `agy server`, `agy agentview`, `agy mic-serve`.

## 7. `protoagent` Integration Blueprint (`AGY_CAPS` Baseline)
| `AgentCaps` Field | Current Value in `crates/protocol/src/agent.rs` |
|---|---|
| `prompt_arg` | `Flag("-i")` (remapped to `-p` when `--output-format` present) |
| `permissions` | `--mode accept-edits`, `--mode auto`, `--dangerously-skip-permissions` |
| `supports_model` / `effort` | `true` (`--model`) / `true` (`--effort`, requires explicit `--model`) |
| `supports_sub_roles` | `true` (composite/orchestrator models) |
| `supports_sandbox` / `custom_agent` | `true` (`--sandbox`) / `true` (`--agent`) |
| `headless` / `headless_images` | `true` / `false` |
| `reports_cost` / `control_requests` | `false` / `false` *(key gap ACP closes!)* |
| `echoes_input` / `osc7501_turns` | `false` / `true` |
| `has_transcript` / `movable` | `true` / `true` (`AgyMoveBundle`) |

- **Why `agy acp` matters for #928:** closes `stream-json`'s current gaps — interactive permission buttons (`session/request_permission`), clean `session/cancel`, and on-the-fly model/mode/thought-level switching via `configOptions` without restarting the process.
- **Gotcha:** deserialize camelCase before snake_case in `agentCapabilities`, and prefer `configOptions` over redundant `modes`/`models`.
