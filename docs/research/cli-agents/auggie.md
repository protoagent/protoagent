# Dossier: Auggie (`@augmentcode/auggie` `1.3.1`)

Deep bundle-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from `auggie-v2.mjs`) · **[unverified — needs auth]** (requires `auggie auth login`).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `1.3.1` (npm `@augmentcode/auggie`, single 12.77 MB bundle `auggie-v2.mjs` — **notably built on Pi!**)
- **Latest stable:** `1.3.1` — npm `latest` (`1.2_latest` = `1.2.3`)
- **Prerelease channels:** `prerelease` / `preview` / `daemon` = `1.3.2-prerelease.202612281509`
- **Runtime / startup latency:** Node (`v26.12.1`) · `915 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **Invocation:** `auggie --acp`. NDJSON JSON-RPC 2.0 over stdio (`jnn`).
- **`initialize` response:** `protocolVersion: 1` (int), `jsonrpc: "2.0"`, `agentInfo: {"name":"auggie","title":"Auggie Coding Agent","version":"1.3.1"}`.
- **`agentCapabilities`:** `loadSession: true`, `mcpCapabilities: {"http":true,"sse":true}`, `promptCapabilities: {"image":true}` *(omits `audio` and `embeddedContext` keys!)*, `sessionCapabilities: {"resume":{},"close":{},"list":{},"additionalDirectories":{}}`, `_meta: {"_auggie/enhancePrompt": true}`.
- **`authMethods`:** `auggie-browser-login`. Pre-auth `session/new` returns **`-32000`** (`Run auggie auth login in your terminal, then retry.`).
- **Handled methods (`onRequest`/`onNotification` in `jnn`):**
  - `initialize`, `authenticate`
  - `session/{new,list,load,resume,close,prompt,cancel}`, `session/set_config_option` (`"model"` or `"thought_level"`)
  - **Custom RPC:** **`_auggie/enhancePrompt`** — `{sessionId, draft}` → `{enhancedPrompt}`
- **NOT implemented:** `logout`, `session/delete`, `session/fork`, `session/set_mode` (appear only in bundled SDK constants, NOT registered).

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`session/update` variants (8, `zJe`):** `agent_message_chunk`, `agent_thought_chunk`, `user_message_chunk`, `available_commands_update`, `notice` (`{severity, title}`), `tool_call`, `tool_call_update` (`in_progress|completed|failed`), `usage_update` (`{used, size, cost?: {amount, currency:"USD"}}`).
- **`session/request_permission` (`VMi`):** `{sessionId, toolCall: {toolCallId, title, status:"pending", content?}, options: [{optionId: String(idx), name, kind}]}` (`kind` inferred from option label: `allow_always`, `reject_always`, `reject_once`, `allow_once`).
- **Elicitation:** supports `elicitation/create` (`mode: "form"`, falls back if `-32601`).
- **Host callbacks:**
  - `fs/read_text_file`, `fs/write_text_file`: **NO** (zero call sites outside bundled SDK constants).
  - `terminal/*`: **NO** (zero call sites outside bundled SDK constants).
- Live post-auth payloads: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **Config:** plugin hooks (`hooks/hooks.json`) and `settings.hooks`.
- **Events (7, `Wwo`):** `PreToolUse`, `PostToolUse`, `SessionStart`, `SessionEnd`, `Stop`, `Notification`, `PromptSubmit`.
- **Legacy Cursor-style migration map:** `beforeShellExecution` → `PreToolUse/Bash`, `beforeMCPExecution` → `PreToolUse/MCP:.*`, `beforeReadFile` → `PreToolUse/Read`, `afterFileEdit` → `PostToolUse/Edit|Write`, `afterShellExecution` → `PostToolUse/Bash`, `afterMCPExecution` → `PostToolUse/MCP:.*`, `stop` → `Stop`.
- **Plugin env vars:** `PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `AUGMENT_PLUGIN_ROOT`, `AUGGIE_PLUGIN_ROOT`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Root:** `~/.augment` (`--augment-cache-dir` / `$AUGMENT_CACHE_DIR`).
- **v2 sessions:** JSONL files at `~/.augment/sessions-v2/--<encoded-cwd>--/*.jsonl` (first line `{"type":"session","id":"..."}`, Pi-style encoding!). Legacy `~/.augment/sessions`.
- **CLI session flags:** `-c/--continue`, `-r/--resume`, `--session <path>`, `--fork <path>`, `--session-dir <dir>`, `--no-session`, `session list [--all|--json|-n]`, `session stats`.

## 6. Secondary / Alternative Protocols **[verified]**
- **NO `--output-format` flag!** Uses `-p/--print` and **`--mode <text|stream|json|rpc|acp>`** (inheriting Pi's `--mode json` / `--mode rpc` heritage!) plus `--show-cost`.

## 7. `protoagent` Integration Blueprint
| `AgentCaps` Field | Value / Flag |
|---|---|
| `prompt_arg` | `Positional` (`[messages...]`, `@files...`) |
| `permissions` | `--permission <tool:policy>` (repeatable, most-restrictive-wins); **no `--dangerously-skip-permissions`** |
| `supports_model` / `effort` | `true` (`--model provider/id:<thinking>`, `--list-models`) / `true` (`--thinking <effort>`) |
| `supports_sandbox` | `false` |
| `supports_custom_agent` | `false` (`--plugin-dir`, `--extension`) |
| `reports_cost` | Potentially `true` over ACP (`usage_update.cost.amount` in USD) |
| `has_transcript` | `true` (`~/.augment/sessions-v2/--<cwd>--/*.jsonl`) |

- **Implementation gotchas:**
  1. Default omitted `promptCapabilities.{audio, embeddedContext}` to `false`.
  2. Do **not** assume `session/fork` or `session/set_mode` work in ACP (not registered).
  3. Notice `optionId` in `request_permission` is `String(idx)` (numeric string), not semantic slug like `"allow_once"`.
