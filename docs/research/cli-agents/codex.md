# Dossier: OpenAI Codex CLI (`@openai/codex` `0.180.0`)

Deep schema/source-verified technical dossier (2026-12-29). Back to [master matrix](../acp-cli-matrix.md).

Markers: **[verified]** (observed live or read from generated JSON schemas / `openai/codex` source) · **[unverified — needs auth]** (requires login for live turns).

## 1. Version & Distribution Audit **[verified]**
- **Installed in `acp-lab`:** `0.180.0` (npm `@openai/codex`)
- **Latest stable:** `0.180.0` — GitHub `openai/codex` `rust-v0.180.0` (`2026-12-23`)
- **Prerelease channels:** `alpha` = `0.181.0-alpha.34`
- **Runtime / startup latency:** Rust native binary wrapped by npm · `385 ms` to `initialize` response · zero stdout noise

## 2. Protocol Surface & Wire Spec **[verified]**
- **NO native ACP.** Primary structured protocol is **`codex app-server`** (stateful JSON-RPC-like NDJSON over `--listen stdio://` default, `unix://`, `unix://PATH`, `ws://IP:PORT`, `off`; WebSocket auth via `--ws-auth capability-token|signed-bearer-token`).
- **CRITICAL wire quirk — omits `"jsonrpc": "2.0"`:** verified both live (`has_jsonrpc_field: false`) and in `schemas/codex/JSONRPCMessage.json` (`"jsonrpc"` appears in **zero** `JSONRPC*.json` schemas!). Strict JSON-RPC 2.0 parsers asserting `frame.jsonrpc == "2.0"` will fail.
- **Schema export:** `codex app-server generate-json-schema --out <DIR>` emits full v1 + v2 schemas (**111 `ClientRequest`**, **88 `ServerNotification`**, **10 `ServerRequest`** methods).
- **`initialize` response:** `{"id":1,"result":{"userAgent":"...","codexHome":"/home/mike/.codex","platformFamily":"unix","platformOs":"linux"}}`. Client then sends `initialized` notification.
- **Key `ClientRequest` methods:**
  - Threads: `thread/{start,resume,fork,revert,read,list,loaded/list,compact/start,archive,unarchive,delete,unsubscribe,shellCommand,name/set,metadata/update,goal/{get,set,clear},items/list,turns/list,inject_items,attachment/{add,list,remove},approveGuardianDeniedAction}`
  - Turns: `turn/{start,steer,interrupt}` (`turn/steer` enforces `expectedTurnId` precondition!)
  - Models / account / config: `model/list`, `account/{read,login/{start,cancel},logout,rateLimits/read,usage/read}`, `config/{read,value/write,batchWrite}`, `command/exec{,/resize,/write,/terminate}`, `skills/config/write`
- **`v2/ThreadForkParams`:** supports `lastTurnId` (inclusive fork point). `v2/TurnStartParams` accepts `input` (`text`, `image` by `url`/`fileId`), `effort`, `model`, `outputSchema`, `sandboxPolicy`, `approvalPolicy`, `approvalsReviewer` (`"user"|"auto_review"`).

## 3. Streaming Updates, Permissions & Host Callbacks **[verified]**
- **`ServerNotification.json` (88 methods):**
  - Turn & hooks (6): `turn/{started,completed,diff/updated,plan/updated}`, `hook/{started,completed}`
  - Items & deltas (12): `item/{started,completed}`, `item/agentMessage/delta`, `item/plan/delta`, `item/commandExecution/{outputDelta,terminalInteraction}`, `item/fileChange/{outputDelta,patchUpdated}`, `item/mcpToolCall/progress`, `item/reasoning/{summaryTextDelta,summaryPartAdded,textDelta}`
  - Thread lifecycle (16): `thread/{started,status/changed,readState/changed,archived,deleted,unarchived,closed,reverted,name/updated,section/changed,attachment/updated,goal/{updated,cleared},prediction/updated,queue/changed,settings/updated}`
  - Auto-review & approvals (4): `item/autoApprovalReview/{started,completed}`, `autoApprovalReview/strictReviewRequired`, `serverRequest/resolved`
  - Usage / compaction / fs / MCP (15+): `thread/{tokenUsage/updated,compacted}`, `fs/changed`, `skills/changed`, `mcpServer/*`, `account/*`, `model/*`, `remoteControl/status/changed`, `command/exec/outputDelta`, `process/{outputDelta,exited}`
  - Realtime audio (11) & Windows (2)
- **`ServerRequest.json` (10 agent → client methods):**
  - `item/commandExecution/requestApproval` → `decision`: `"accept" | "acceptForSession" | {acceptWithExecpolicyAmendment} | {applyNetworkPolicyAmendment} | "decline" | "cancel"` (`kind: "command"|"writeStdin"|"humanCommand"`)
  - `item/fileChange/requestApproval` → `decision`: `"accept" | "acceptForSession" | "decline" | "cancel"`
  - `item/permissions/requestApproval` → `{permissions: {fileSystem?, network?}, scope: "turn"|"session", strictAutoReview?}`
  - `item/tool/requestUserInput` *(EXPERIMENTAL)* → `{answers: {questionId: {answers: string[]}}}` (`isBlocking`, `options`, `isSecret`, `isOther`)
  - `item/tool/call`, `mcpServer/elicitation/request`, `account/chatgptAuthTokens/refresh`, `attestation/generate`, plus legacy v1 `applyPatchApproval`, `execCommandApproval`.
- **Host callbacks:** No ACP `fs/*` / `terminal/*`; uses native `ServerRequest` approvals and server-side execution (`command/exec*`, `fs/changed`). Live turn streaming: **[unverified — needs auth]**.

## 4. Hooks & Lifecycle Signals **[verified]**
- **MAJOR UPDATE in `0.180.0`:** Codex is **no longer** just legacy `notify`! `openai/codex` (`codex-rs/hooks/`, `codex-rs/config/src/hook_config.rs`, `HookEventName.ts`, `HookHandlerType.ts`) ships a **full 14-event synchronous hook engine**!
- **Config sources (`HookSource`):** `system`, `user`, `project`, `mdm`, `sessionFlags`, `plugin`, `cloudRequirements`, `cloudManagedConfig`, `legacyManagedConfigFile`, `legacyManagedConfigMdm` (TOML `HooksToml` with `state.<id>.{enabled, trusted_hash, trusted_content_hash}`).
- **Trust status (`HookTrustStatus`):** `"managed" | "untrusted" | "trusted" | "modified"`. CLI flag: `--dangerously-bypass-hook-trust`.
- **Complete event list (14, `HookEventName.ts`):** `preModelRequest`, `postModelRequest`, `preToolUse`, `permissionRequest`, `postToolUse`, `preCompact`, `postCompact`, `sessionStart`, `sessionEnd`, `userPromptSubmit`, `subagentStart`, `subagentStop`, `stop`, `interrupt`.
- **Handler types (4, `HookHandlerType.ts`):** `"command"` (`command`, `commandWindows`, `timeoutSec`, `async`, `statusMessage`, `onFailure`, `includeWorkspaceRoots`, `additionalContextLimit`), **`"mcp_tool"`** (`server`, `tool`, `input`, `additionalContextLimit` capped at 10,000 tokens), `"prompt"`, `"agent"`.
- **Failure policy (`ConfiguredHookFailurePolicy`):** `"continue" | "block"` (`onFailure`).
- **Output / execution:** `HookExecutionMode`: `"sync" | "async"`; `HookScope`: `"thread" | "turn"`; `HookOutputEntryKind`: `"warning" | "stop" | "feedback" | "context" | "error"`. `additionalContext` spills to disk past `additionalContextLimit` (default `2500` tokens; `0` disables spilling for command hooks).
- **Legacy `notify` callback (still supported & used by `protoagent` today):** `-c notify=[bin,"hook"]` emitting `{"type":"agent-turn-complete","thread-id":"...","last-assistant-message":"..."}`.

## 5. Session Storage, Transcripts & Resume/Fork **[verified]**
- **Path:** `<codexHome>/sessions/YYYY/MM/DD/rollout-*.jsonl` (`codexHome` defaults to `~/.codex`).
- **Format:** **JSONL** (`session_meta`, `response_item`, `event_msg`, `token_count`; tool calls include `apply_patch`, `shell`/`exec_command`/`shell_command`, `write_stdin`, MCP calls).
- **Current `protoagent` baseline (`crates/core/src/detect/codex.rs`):** depth-≤4 scan with `(mtime_ns, size)` cached `RolloutMeta` (`id`, `cwd`, `canon_cwd`, `is_subagent`, `title`, `turns`).
- **Resume / fork:** `codex exec resume`, `codex exec fork`, and `app-server` `thread/resume` + `thread/fork` (`lastTurnId`). **Pitfall:** `validate_session_id` must reject IDs starting with `-`.

## 6. Secondary / Alternative Protocols **[verified]**
- `codex exec --json` (one-shot CI NDJSON, supports `resume`, `fork`, `review`, `--approvals-reviewer user|auto_review`, `--subagents`).
- `codex remote-control` (experimental app-server daemon) and `codex exec-server` (experimental standalone exec service).

## 7. `protoagent` Integration Blueprint (`CodexBackend` #927)
| `AgentCaps` Field | Current Baseline (`CODEX_CAPS`) | With `app-server` (#927) |
|---|---|---|
| `prompt_arg` | `Trailing` | `Trailing` (PTY) / `turn/start` (app-server) |
| `permissions` | `--sandbox workspace-write`, `--ask-for-approval on-request`, `--dangerously-bypass-approvals-and-sandbox` | + interactive `ServerRequest` approvals |
| `supports_model` / `effort` | `true` / `true` (`-c model_reasoning_effort=`) | `true` / `true` (rejects `xhigh`/`max` in current `accepts_effort`) |
| `headless` | `false` | **`true`** via `CodexAppServer` (`HeadlessProtocol`) |
| `supports_fork_at` | `false` | **`true`** (`thread/fork` with `lastTurnId`) |
| `has_transcript` | `true` (`rollout-*.jsonl`) | `true` |

- **Implementation gotchas for #927:**
  1. **Do NOT require `"jsonrpc": "2.0"`** in the `app-server` NDJSON decoder.
  2. Map `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/requestUserInput` → `HeadlessEvent::Ask` / `Turn::Event::Prompt(Asker::Main, ...)`, and `serverRequest/resolved` → dismiss/cancel card.
  3. Map `turn/started` → `Submit`, `turn/completed` → `TurnEnd`, `turn/diff/updated` → live diff view, `item/reasoning/*` → thinking blocks, `hook/started|completed` → hook status indicator.
  4. Keep legacy `notify` + PTY fallback, and consider upgrading `HookAdapter` to support Codex's 14-event hooks (`trusted_hash` / `--dangerously-bypass-hook-trust`).
