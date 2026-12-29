# Research: ACP, RPC & Hook Compatibility Matrix Across 13 Coding CLI Agents (2026-12-29)

Empirical deep-research synthesis of 12 target CLI agents plus `agy` (baseline) and `goose-acp` (standalone Rust binary) — **14 probed targets** with **all 13 CLIs verified at latest stable upstream versions** and backed by full per-agent dossiers under [`cli-agents/`](cli-agents/).

Built to guide:
- `AcpBackend` design & normalization rules ([protoagent#928](https://github.com/protoagent/protoagent/issues/928))
- `CodexBackend` migration to `codex app-server` ([protoagent#927](https://github.com/protoagent/protoagent/issues/927))
- Fact-checking [`01-cli-agent-protocols.ru.md`](https://github.com/mikeshukshin/protoagent-content/blob/main/articles/01-cli-agent-protocols.ru.md)

Status markers:
- **[verified]** — directly observed by running the CLI binary in Phase 1 or reading its installed bundle/source/JSON schema or upstream GitHub source.
- **[unverified — needs auth]** — requires user login / API key before Phase 2 live runs (`session/prompt`, streaming `session/update`, interactive `session/request_permission`).

## Methodology & Isolated Lab

- **Date:** `2026-12-29`
- **Host:** Linux `x86_64` (Ubuntu 26.04), Node `v26.12.1`, Python `3.13.5` (`uv`), clean child env (`TERM_PROGRAM`, `TERM_PROGRAM_VERSION`, `KITTY_WINDOW_ID`, `ITERM_SESSION_ID`, `WT_SESSION`, `TMUX`, `TMUX_PANE` stripped).
- **Lab location (outside this repo):** `/home/mike/projects/mike/protoagent-research/acp-lab/` (per-agent npm prefixes, uv venvs, standalone binaries, SHA256-verified `cursor-agent`, clean git `workdir/`). Global `~/.local/bin`, `~/.opencode`, `~/.cursor`, `~/.claude`, `~/.gemini` untouched.
- **Harness & raw artifacts:** `acp-lab/probe.py`, `acp-lab/captures/*.json`, `captures/opencode-openapi-paths.json`, and `schemas/codex/` (full v1 + v2 JSON schemas).
- **Privacy:** Private session titles (`agy`, `opencode`) and ephemeral server passwords (`opencode serve`) are omitted from all docs.

---

## 0. Complete Upstream Version Audit (`2026-12-29` — `[verified]`)

| Agent | Installed in `acp-lab` | Latest Stable Upstream | Prerelease / Other Channels | Release Date | Status | Dossier |
|---|---|---|---|---|---|---|
| **`agy`** (baseline) | `1.6.5` | `1.6.5` (local binary, updated `2026-12-29`) | — | `2026-12-29` | **LATEST** | [`agy.md`](cli-agents/agy.md) |
| **Gemini CLI** | `0.74.1` | `0.74.1` (`@google/gemini-cli` / GitHub `v0.74.1`) | `preview` `0.75.0-preview.1`, `nightly` `0.76.0-nightly.20261218` | `2026-12-17` | **LATEST** | [`gemini.md`](cli-agents/gemini.md) |
| **OpenAI Codex CLI** | `0.180.0` | `0.180.0` (`@openai/codex` / GitHub `rust-v0.180.0`) | `alpha` `0.181.0-alpha.34` | `2026-12-23` | **LATEST** | [`codex.md`](cli-agents/codex.md) |
| **OpenCode** | `v2.6.7` | `v2.6.7` (GitHub `anomalyco/opencode`; npm `opencode-ai` is older `1.19.6`, system `v2.5.1`) | — | `2026-12-22` | **LATEST** | [`opencode.md`](cli-agents/opencode.md) |
| **Qwen Code** | `0.34.0` | `0.34.0` (`@qwen-code/qwen-code` / GitHub `v0.34.0`; `sdk-typescript-v0.1.64` is SDK only) | `preview` `0.34.1-preview.0`, `nightly` `0.32.0-nightly.20261228` | `2026-12-29` | **LATEST** | [`qwen.md`](cli-agents/qwen.md) |
| **Kimi Code CLI** | `2.11.1` | `2.11.1` (`@moonshot-ai/kimi-code` == `code.kimi.com` == `code.kimi.ai`; **PyPI `kimi-cli 1.52.0` deprecated!**) | `canary` `2.12.0-canary.20261229` | `2026-12` | **LATEST** | [`kimi.md`](cli-agents/kimi.md) |
| **Cursor CLI** | `2026.12.23-045d656` | `2026.12.23-045d656` (`cursor.com/install`; system `2026.01.28-fd13201` lacked `acp`) | — | `2026-12-23` | **LATEST** | [`cursor.md`](cli-agents/cursor.md) |
| **Pi** | `1.12.0` | `1.12.0` (`@earendil-works/pi-coding-agent` / GitHub `v1.12.0`; old `@mariozechner/pi-coding-agent 0.73.1` superseded) | `legacy-node20` `0.74.2` | `2026-12-25` | **LATEST** | [`pi.md`](cli-agents/pi.md) |
| **Cline CLI** | `3.0.77` | `3.0.77` (npm `cline` / GitHub `cli-v3.0.77`; GitHub `v4.1.30` is VS Code extension!) | `nightly` `3.0.73-nightly` | `2026-12-16` | **LATEST** | [`cline.md`](cli-agents/cline.md) |
| **Mistral Vibe CLI** | `3.2.9` | `3.2.9` (PyPI `mistral-vibe` / GitHub `v3.2.9`) | — | `2026-12-23` | **LATEST** | [`vibe.md`](cli-agents/vibe.md) |
| **Block Goose** | `1.64.0` | `1.64.0` (GitHub `block/goose` `v1.64.0`; both `goose` and `goose-acp`) | — | `2026-12-17` | **LATEST** | [`goose.md`](cli-agents/goose.md) |
| **GitHub Copilot CLI** | `1.0.129` | `1.0.129` (`@github/copilot` / GitHub `github/copilot-cli` `v1.0.129`) | `prerelease` `1.0.130-15` | `2026-12-18` | **LATEST** | [`copilot.md`](cli-agents/copilot.md) |
| **Auggie** | `1.3.1` | `1.3.1` (`@augmentcode/auggie` `latest`; `1.2_latest` = `1.2.3`) | `prerelease`/`preview`/`daemon` `1.3.2-prerelease.20261228` | `2026-12` | **LATEST** | [`auggie.md`](cli-agents/auggie.md) |

---

## 1. Master ACP / RPC Handshake Matrix (Phase 1 — `[verified]`)

All 12 ACP targets responded with `protocolVersion: 1` (int), clean **NDJSON** framing, and **zero non-JSON stdout noise** before `initialize`.

| Target | Version | Invocation | Startup (ms) | `jsonrpc` | `agentInfo` | `loadSession` | `sessionCapabilities` | `promptCapabilities` | `mcpCapabilities` | Pre-auth `session/new` |
|---|---|---|---:|:---:|---|:---:|---|---|---|---|
| **`agy`** | `1.6.5` | `agy acp` | 81 | `true` | `Antigravity ACP Server` | `true` | `addDir`, `close`, `fork`, `list`, `load`, `resume` | `audio`, `embeddedContext`, `image` | `http` | **OK** (`modes`+`models`+`configOptions`+`_meta`) |
| **Gemini CLI** | `0.74.1` | `gemini --acp` | 1180 | `true` | `gemini-cli` | `true` | `close` | `audio`, `embeddedContext`, `image` | `http`, `sse` | **OK** (`modes`+`models`) |
| **Codex CLI** | `0.180.0` | `codex app-server` | 385 | **`false`** | `userAgent` | n/a | `thread/{start,resume,fork,list,revert,delete}` | JSON-RPC v2 | config | n/a (`thread/list` OK) |
| **OpenCode** | `v2.6.7` | `opencode acp` | 503 | `true` | `OpenCode` | `true` | `addDir`, `close`, `delete`, `fork`, `list`, `resume` | `embeddedContext`, `image` | `http` | **OK** (`configOptions` only) |
| **Qwen Code** | `0.34.0` | `qwen --acp` | 1083 | `true` | `qwen-code` | `true` | `close`, `delete`, `fork`, `list`, `resume` | `audio`, `embeddedContext`, `image` | `http`, `sse` | **ERR `-32000`** |
| **Kimi Code** | `2.11.1` | `kimi acp` | 755 | `true` | `Kimi Code CLI` | `true` | `addDir`, `close`, `delete`, `fork`, `list`, `resume` | `embeddedContext`, `image` | `http`, `sse` | **ERR `-32000`** |
| **Cursor CLI** | `2026.12.23` | `cursor-agent acp` | 425 | `true` | **`null`** | `true` | `list` | `image` | `http`, `sse` | **ERR `-32000`** |
| **Pi** | `1.12.0` | `pi --mode rpc --no-session` | 189 | n/a | n/a | n/a | `switch_session`, `fork`, `clone`, `get_tree` | custom JSONL | built-in | n/a (`get_state` OK) |
| **Cline CLI** | `3.0.77` | `cline --acp` | 489 | `true` | `cline` | `true` | *(absent)* | `image` | *(absent)* | **ERR `-32000`** |
| **Mistral Vibe** | `3.2.9` | `vibe-acp` | 4231 | `true` | `@mistralai/mistral-vibe` | `true` | `close`, `delete`, `fork`, `list`, `resume` | `embeddedContext`, `image` | `http` | **ERR `-32000`** |
| **Goose** | `1.64.0` | `goose acp` | 4 | `true` | `goose` | `true` | `close`, `delete`, `list` | `embeddedContext`, `image` | `http` | **ERR `-32603`** (`GOOSE_PROVIDER`) |
| **Goose ACP** | `1.64.0` | `goose-acp` | 1 | `true` | `goose` | `true` | `close`, `delete`, `list` | `embeddedContext`, `image` | `http` | **ERR `-32603`** (`GOOSE_PROVIDER`) |
| **Copilot CLI** | `1.0.129` | `copilot --acp` | 1257 | `true` | `Copilot` | `true` | `close`, `list` | `embeddedContext`, `image` | `http`, `sse` | **OK** (`modes` URI + `configOptions`) |
| **Auggie** | `1.3.1` | `auggie --acp` | 915 | `true` | `auggie` | `true` | `addDir`, `close`, `list`, `resume` | `image` *(sparse)* | `http`, `sse` | **ERR `-32000`** |

---

## 2. Cross-Agent Deep Comparison Matrices

### 2A. ACP Methods, Vendor Extensions & Host Callbacks (`fs/*`, `terminal/*`) **[verified]**

| Agent | `logout` | `set_model` | `set_config_option` keys | Calls `fs/*`? | Calls `terminal/*`? | Vendor RPC / `_meta` Extensions |
|---|:---:|:---:|---|:---:|:---:|---|
| **`agy`** | Yes | *(via `configOptions`)* | `model`, `thought_level`, `mode` | *[unverified]* | *[unverified]* | `_meta.antigravity.{tier,systemPrompt.append,autoReview,turnUsage}` |
| **Gemini** | No | Yes (`unstable`) | No | **Yes** (inside `root`, excl `~/.gemini`) | **No** | `_meta.api-key`, `_meta.gateway` |
| **OpenCode** | No | *(via `configOptions`)* | `model`, `thought_level`, `mode` | **No** (server runtime) | **No** | `opencode/{child-session-updates,retry,compaction,child-session}`, `elicitation.form`, `session.compaction` |
| **Qwen** | No | Yes (`unstable`) | `mode`, `model`, `workflow_mode`, `reasoning_effort` | **Yes** (off in sandbox) | **No** | `qwen/*` (`extMethod`), `imageCapability`, `automaticMemory`, `qwen.structuredQuestions` |
| **Kimi** | Yes | Yes | `model`, `mode`, `thinking` | **Yes** | **Yes** (all 5, `bash -c` + `NO_COLOR=1` + `TERM=dumb`) | **`_session/steering`** |
| **Cursor** | No | Yes (`unstable`) | `model`, `mode`, variants | **No** | **No** | `cursor/list_available_models`, outbound `cursor/{ask_question,create_plan,update_todos,task,generate_image}`, `subagents` |
| **Cline** | No | Yes (`unstable`) | `provider`, `organization`, `model`, `mode`, `auto_approve` | **No** | **No** | *(none; **bug: `mcpServers` stored but unused!**)* |
| **Vibe** | Yes | **No** (use `configOptions`) | `mode`, `agent`, `model`, `thinking`, `max_turns`, `max_tokens` | **Yes** | **Yes** (all 5) | `_auth/*`, `_review/*`, `_rewind/*`, `_loops/*`, `_voice/*`, `_session/retrying` |
| **Goose** | No | *(via `config`)* | *(custom)* | **No** | **No** | `_goose/unstable/{session/extensions,tools/list,resources/read,session/update,providers/authentication/device-code}`, `localInference` |
| **Copilot** | Yes | *(via `configOptions`)* | `mode`, `allow_all`, `contextTier` | *[unverified]* | *[unverified]* | **`_session/steering`**, `github.com/copilot/sessionEvent`, `approveReadOnlyShellCommands` |
| **Auggie** | No | *(via `configOptions`)* | `model`, `thought_level` | **No** | **No** | `_auggie/enhancePrompt` |

> **Key ecosystem pattern:** Only **Kimi** and **Mistral Vibe** actually invoke `terminal/*` client callbacks; **Gemini**, **Qwen**, **Kimi**, and **Vibe** invoke `fs/*`; **OpenCode**, **Cursor**, **Cline**, and **Auggie** invoke **neither**. Meanwhile **`_session/steering`** has converged identically across **Kimi Code CLI** and **GitHub Copilot CLI**!

### 2B. `session/update` & Permission Callback Matrix **[verified]**

| Agent | Notable `session/update` Extras / Quirks | `request_permission` Option IDs / Kinds | `elicitation/create` |
|---|---|---|:---:|
| **Gemini** | Emits `"[MODE_UPDATE] <mode>"` as text; no `plan`/`current_mode_update` | `proceed_once`, `proceed_always{,_and_save,_server,_tool}`, `cancel` | No |
| **OpenCode** | `compaction_update`, `compaction_summary_chunk`, `opencode/child-session` | `once`, `always`, `reject` + **structured diff previews** | Yes (`form`) |
| **Qwen** | All 11 standard + `shell_output`, `a2ui` | `proceed_once`, `proceed_always{,_project,_user}`, `cancel`, `question:<uuid>` | Yes (`form`) |
| **Kimi** | All 11 standard + `notice` | `approve_once`, `approve_always`, `reject`, `plan_*`, `q0_opt_*` | Yes (`form`) |
| **Cursor** | `subagent_spawned`, `subagent_state_update`; no `usage_update` | `allow-once`, `allow-always`, `reject-once` | No |
| **Cline** | No `plan`, `available_commands_update`, `usage_update` | `allow_once`, `allow_always`, `reject_once` | No |
| **Vibe** | All standard (no `current_mode_update`); 60s `usage_update` keepalive | `allow_once{,_outside_workspace}`, `allow_always{,_permanent,_exact,_directory_recursive}`, `reject_once` | Yes (`form`) |
| **Goose** | `_goose/unstable/session/update` (`usage_update`, `status_message`, `message_usage`, `live_voice_interaction_ended`) | *[unverified — needs auth]* | Yes (`elicitation.rs`) |
| **Copilot** | `github.com/copilot/sessionEvent` (opt-in); **prompts on read-only shell in manual mode!** | `allow_once` etc. (`_meta["github.com/copilot"].readOnly: true`) | Yes (`form`) |
| **Auggie** | `notice`, `usage_update` (incl. `cost.amount` USD!) | Numeric string `optionId: "0", "1", ...` | Yes (`form`) |
| **Pi** | `agent_settled` vs `agent_end`; `message_update`, `tool_execution_*` | No built-in prompts; `extension_ui_request` (`select`/`confirm`/`input`/`editor`) | N/A |
| **Codex** | 88 `ServerNotification`s (`turn/diff/updated`, `item/reasoning/*`, `hook/*`) | 10 `ServerRequest`s (`item/{commandExecution,fileChange,permissions}/requestApproval`, `item/tool/requestUserInput`) | `mcpServer/elicitation/request` |

### 2C. Hooks Architecture Deep Matrix **[verified]**

| Agent | Config Path & Format | Events | Types | Exit-2 Blocks? | Failure Policy | Rewrite / Mutate | `agent_id`? | CLI Injection |
|---|---|---:|---|:---:|---|---|:---:|---|
| **Codex `0.180`** | TOML `HooksToml` (10 `HookSource` layers + `trusted_hash`) | **14** | `command`, `mcp_tool`, `prompt`, `agent` | *(config)* | `onFailure: continue\|block` | `additionalContext` (disk spill > 2500 tok) | *(thread/turn)* | `--dangerously-bypass-hook-trust` |
| **Gemini `0.74`** | `settings.json` (JSON, project > user > system) | **11** | `command` (ms timeout) | Yes *(any rc≠0,1 plain text!)* | Fail-open | `tool_input`, `llm_request`/`llm_response`, `toolConfig` | **No** | None |
| **Qwen `0.34`** | `settings.json` (JSON, Claude-compat + `if` rules) | **23** | `command`, `http`, `function`, `prompt` | **Yes** | `onFailure: continue\|block` (prompt always fail-open!) | `updatedInput`, `updatedToolOutput`, `additionalContext` | **Yes** | None (`--safe-mode` disables) |
| **Kimi `2.11`** | `~/.kimi-code/config.toml` `[[hooks]]` | **20** | `command` (1..600s) | **Yes** | Fail-open | `updatedInput`, `updatedToolOutput`, `additionalContext` | **No** (`agent_name`) | None |
| **Cursor `2026.12`** | `hooks.json` (ent/team/user/proj + **Claude compat**) | **21** | `command`, `prompt` | **Yes** | Per-hook **`failClosed: true`** (default fail-open!) | `updated_input`, `additional_context`, `followup_message` | **No** (`subagent_id`) | `worker --on-session-{start,end}` |
| **Pi `1.12`** | `~/.pi/agent/extensions/*.ts` (in-process JS/TS) | **30+** | TS/JS functions | N/A | **`tool_call`/`user_bash` fail-closed**, rest fail-open | Mutates `event.input`, `systemPrompt`, `tool_result` | **No** (`parentToolCallId`) | `-e/--extension` |
| **Cline `3.0.77`** | `~/.cline/hooks/`, `.clinerules/hooks/`, `.cline/hooks/` | **9** | Script files | **No** | **Always fail-open** | `overrideInput`, `contextModification`, `cancel` | **Yes** | `--hooks-dir` *(**BUG: unread env var!**)* |
| **Vibe `3.2.9`** | `hooks.toml` (managed/proj/user + **Claude/Kimi adapters**) | **9** | `command` (60s) | **No** | Per-hook **`strict: true`** (5 turn events) | `tool_input`, `prompt`, `post_tool` replace, `additional_context` | **No** (`parent_session_id`) | None |
| **Copilot `1.0.129`** | `~/.copilot/hooks/*.json`, `.github/hooks/*.json`, **`.claude/settings.json`** | **10+** | `command` (30s) | JSON | **Timeout = allow, error = deny** | `permissionDecision: deny\|ask` | **Yes** | None |
| **Auggie `1.3.1`** | `hooks/hooks.json` + `settings.hooks` (Cursor migration) | **7** | plugin hooks | — | — | — | — | `--plugin-dir` |
| **OpenCode / Goose / `agy`** | Plugins (`opencode`), recipes/ext (`goose`), OSC 7501 (`agy`) | — | — | — | — | — | — | — |

### 2D. Session Storage & Transcript Matrix **[verified]**

| Agent | On-Disk Path | Format | ACP vs PTY Parity | Resume / Fork Flags & Pitfalls |
|---|---|---|---|---|
| **`agy`** | `~/.gemini/antigravity-cli/{conversation_summaries.db,conversations/<sid>.db,brain/<sid>/.system_generated/logs/transcript.jsonl}` | SQLite + JSONL | Shared | `-c`, `-r/--resume/--conversation`; `AgyMoveBundle` |
| **Gemini** | `~/.gemini/tmp/<projectId>/chats/session-*.jsonl` | JSONL | **Shared** | `-r/--resume`, `--session-file` (new UUID!); **no `--fork`** |
| **Codex** | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` | JSONL | Shared | `exec resume/fork`, `thread/{resume,fork}`; reject IDs starting with `-` |
| **OpenCode** | `opencode.db` (`session` table) | SQLite | **Shared** | `session {list,delete,export,import}`, `run -c/-s/--fork` |
| **Qwen** | `~/.qwen/projects/<projectDir>/chats/<sid>.jsonl` | JSONL | **Shared** | `-c`, `-r`, `--fork-session`, `--restore-ask-user-question` |
| **Kimi** | `~/.kimi-code/sessions/<scope>/<sid>/wire.jsonl` (`agents/<aid>/wire.jsonl`) | JSONL | **Shared store, ACP `list` filters `visibility="acp"`!** | `-S/--session` *(bug: hint prints invalid `kimi -r`!)*, `-c`, `kimi fork` |
| **Cursor** | `~/.cursor/acp-sessions/<sid>/store.db` vs `~/.cursor/chats/` | SQLite | **SEPARATE!** | `--resume`, `--continue`; **no `--fork`** |
| **Pi** | `~/.pi/agent/sessions/--<cwd>--/<ts>_<sid>.jsonl` | JSONL v3 tree | **Shared** | `-c`, `-r`, `--session`, `--fork` (exclusive with `-r`/`-c`) |
| **Cline** | `~/.cline/data/{tasks.db,sessions/<sid>/<sid>.messages.json}` | SQLite + JSON | **Shared** | `--id <sid>`, `cline history`; no `-c`/`-r`/`--fork` |
| **Vibe** | `~/.vibe/logs/session/<dir>/{meta.json,journal/*.jsonl}` | JSONL + JSON | **Shared** | `-c`, `--resume`, `--session-id`; fork is ACP/app-server only |
| **Goose** | SQLite (via `goose session`) | SQLite | Shared | `-r/--resume`, `--fork`, `--edit`, imports Claude/Codex/Pi `.jsonl`! |
| **Copilot** | `~/.copilot/session-state/<sid>/{events.jsonl,workspace.yaml,session.db}` | JSONL + SQLite | Shared | `-r/--resume`, `--continue`, `copilot sessions list --json` |
| **Auggie** | `~/.augment/sessions-v2/--<cwd>--/*.jsonl` | JSONL (Pi-style) | Shared | `-c`, `-r`, `--session`, `--fork`, `session list --json` |

### 2E. `protoagent` Architecture Blueprint (`AcpBackend` #928 & `CodexBackend` #927)

1. **Data-driven ACP launch descriptors:** subcommand (`acp`), flag (`--acp`), or standalone binary (`vibe-acp`, `goose-acp`), plus optional args (`--standalone` for `opencode` to avoid lingering `opencode serve --service`!).
2. **Lenient `initialize` & `session/new` deserialization:** `agentInfo` nullable (`cursor-agent`), camelCase→snake_case fallback (`agy`), `#[serde(default)]` on all capability booleans (`cline`, `auggie`, `opencode`), `configOptions` preferred over `modes`/`models` (display `name`, never URI `id` from `copilot`), generous handshake timeout (`>= 10–15s` for `vibe-acp`'s `4.2s` cold start).
3. **Auth error normalization:** map `-32000` AND Goose's `-32603` (`GOOSE_PROVIDER`) to an onboarding state showing `_meta["terminal-auth"]` / login command.
4. **Capability-gate session actions & host callbacks:** only show Resume/Fork/Delete/Add-dir when advertised in `sessionCapabilities`; decide explicitly per sandbox mode whether to advertise `fs`/`terminal` (since **Kimi** and **Vibe** invoke all 7 callbacks!).
5. **Support emerging `_session/steering`** (identical across Kimi & Copilot) and tolerate omitted `"jsonrpc": "2.0"` in `CodexAppServer` (#927).
6. **Top verified bugs to guard against in `protoagent`:**
   - **Cline `3.0.77`:** `--hooks-dir` / `CLINE_HOOKS_DIR` is unread; ACP drops `mcpServers`; one-shot CLI defaults to **yolo**.
   - **Kimi `2.11.1`:** **`--auto` > `--yolo`** (inverted!); `writeResumeHint` prints invalid `-r`; ACP `list` hides PTY sessions.
   - **Gemini `0.74.1`:** CLI `auto_edit` vs ACP `autoEdit`; plain-text rc ≠ 0/1 blocks; `"[MODE_UPDATE]"` sent as text chunk.
   - **Cursor `2026.12.23`:** `acp-sessions/` separate from `chats/`; `session/list` rejects `cursor`; `failClosed` is opt-in per hook.
   - **Pi `1.12.0`:** strict LF-only framing (`U+2028`/`U+2029`); wait for `agent_settled`, not `agent_end`; no built-in approval prompts.
   - **Codex `0.180.0`:** omits `"jsonrpc": "2.0"` on every frame.

---

## 3. Article Fact-Check (`01-cli-agent-protocols.ru.md`)

| Agent / Claim | Deep-Research Finding (`2026-12-29`) | Action |
|---|---|---|
| **Codex CLI**: "минимальный `notify`", "`codex app-server` JSON-RPC 2.0" | **MAJOR UPDATE:** `0.180.0` now ships **14 synchronous lifecycle hooks** (`preModelRequest`…`interrupt`), **4 handler types** (`command`, `mcp_tool`, `prompt`, `agent`), `onFailure`, and trust hashes (`--dangerously-bypass-hook-trust`). Plus `app-server` **omits `"jsonrpc": "2.0"`** on the wire (111 client / 88 notif / 10 server methods). | **Rewrite Codex row & §2C** |
| **Kimi Code CLI**: "`kimi acp`", "fail-open exit `0`/`2`" | PyPI `kimi-cli 1.52.0` is **deprecated**; new CLI is **`@moonshot-ai/kimi-code` `2.11.1`**. Hooks are TOML `[[hooks]]` (20 events, `exitCode === 2` blocks, fail-open otherwise). Bonus: `--auto` > `--yolo`, full `fs/*` + `terminal/*`, `_session/steering`, `kimi -r` hint bug. | **Update package & details** |
| **Cline CLI**: "`--hooks-dir <path>`" | Confirmed in `--help`, **BUT in `3.0.77` `CLINE_HOOKS_DIR` is never read anywhere in `.cline`!** Hooks are always fail-open (no exit-2), ACP drops `mcpServers`, one-shot defaults to yolo. | **Add caveat / bug note** |
| **Cursor CLI**: "native ACP", "`.cursor/hooks.json` fail-closed" | Requires `2026.12.x` (`2026.01.28` lacked `acp`). `failClosed: true` is **per-hook** (default fail-open!), auto-loads `.claude/settings.json`, `agentInfo: null`, separate `acp-sessions/` DB, zero `fs/*`/`terminal/*`. | **Update precision** |
| **OpenCode**: "`opencode serve --port 4096`", "`--standalone`" | `v2.6.7` uses Rust ACP crate; `serve` enforces ephemeral HTTP Basic auth (`opencode:<password>`), exposes **OpenAPI 3.1.0 at `/openapi.json` (174 paths)**, returns WASM SPA on unknown GETs; `--standalone` is a global flag. | **Update details** |
| **Qwen Code**: "native ACP", "`qwen serve`", "HTTP/prompt hooks + `if`" | Flag is **`qwen --acp`**. 23 Claude-compat hooks with `agent_id`. `prompt` hooks always fail open. `qwen serve` is Stage 1 experimental (`--http-bridge`) and managed HTTP hooks don't evaluate `if` yet. `fs/*` off in sandbox; zero `terminal/*`. | **Add caveats** |
| **Gemini CLI**: "`gemini --acp`", "`BeforeModel`/`BeforeToolSelection`/`BeforeTool`" | Confirmed (`0.74.1`, 11 events). Nuances: `sessionCapabilities` = `{close}` only; `auto_edit` (CLI) vs `autoEdit` (ACP); plain-text exit ≠ 0/1 blocks; zero `terminal/*`. | **Add nuances** |
| **Pi**: "`pi --mode rpc`" | Package moved from `@mariozechner/pi-coding-agent` to **`@earendil-works/pi-coding-agent` (`1.12.0`)**. Strict LF framing, wait for `agent_settled` (not `agent_end`), no built-in approval gate, fail-closed `tool_call`/`user_bash`. | **Update package & gotchas** |
| **Mistral Vibe**: "`hooks.toml` rewrite", "native ACP" | Binary is **`vibe-acp`** (`4.2s` startup), also ships **`vibe-app-server`**. Per-hook `strict: true` (no exit-2), Claude/Kimi foreign hook adapters, full `fs/*` + `terminal/*`. | **Update binary & details** |
| **Goose / Copilot / Auggie** | Goose: `goose acp` (`4ms`) + `goose-acp` (`1ms`) + `goose serve` (HTTP/WS), `-32603` error, `_goose/unstable/*`. Copilot: `_session/steering`, `github.com/copilot/sessionEvent`, URI mode IDs, `.github/hooks/*.json` + Claude compat. Auggie: built on Pi, `--mode rpc|acp|json|stream`, `_auggie/enhancePrompt`, zero `fs/*`/`terminal/*`. | **Verified + enrich** |

---

## 4. Phase 2: Authentication & Live-Run Checklist

`source /home/mike/projects/mike/protoagent-research/acp-lab/env.sh` before running commands.

| Agent | Auth Readiness | Login Command / Env Var | Live Probe |
|---|---|---|---|
| `agy` | Ready (`session/list` populated) | — | `python3 acp-lab/probe.py --phase live --agent agy` |
| `opencode` | Ready (`Z.AI Coding Plan` stored) | — | `python3 acp-lab/probe.py --phase live --agent opencode` |
| `gemini` | `session/new` OK; separate OAuth cache | `gemini` *(same Google account as `agy` works!)* or `GEMINI_API_KEY=...` | `python3 acp-lab/probe.py --phase live --agent gemini` |
| `copilot` | `session/new` OK; needs auth on prompt | `copilot login` | `python3 acp-lab/probe.py --phase live --agent copilot` |
| `codex` | Needs auth (`requiresOpenaiAuth`) | `codex login` or `OPENAI_API_KEY=...` | *(custom `app-server` live probe)* |
| `qwen` | Needs auth (`-32000`) | `qwen --auth-type=openai` or `OPENAI_API_KEY=...` | `python3 acp-lab/probe.py --phase live --agent qwen` |
| `kimi` | Needs auth (`-32000`) | `kimi login` (or `kimi acp --login --region global`) | `python3 acp-lab/probe.py --phase live --agent kimi` |
| `cursor-agent` | Needs auth (`-32000`) | `cursor-agent login` or `CURSOR_API_KEY=...` | `python3 acp-lab/probe.py --phase live --agent cursor-agent` |
| `pi` | Needs provider key | `ANTHROPIC_API_KEY=...` / `OPENAI_API_KEY=...` | *(custom `pi --mode rpc` probe)* |
| `cline` | Needs auth (`-32000`) | `cline auth` | `python3 acp-lab/probe.py --phase live --agent cline` |
| `vibe` | Needs auth (`-32000`) | `vibe` or `MISTRAL_API_KEY=...` | `python3 acp-lab/probe.py --phase live --agent vibe` |
| `goose` | Needs config (`-32603`) | `goose configure` (`GOOSE_PROVIDER`) | `python3 acp-lab/probe.py --phase live --agent goose` |
| `auggie` | Needs auth (`-32000`) | `auggie auth login` | `python3 acp-lab/probe.py --phase live --agent auggie` |
