# Third-party GUIs over coding-agent CLIs (state as of 2026-11)

Scope note: 12 tool calls total. GitHub MCP was down, so repo sources came via WebFetch. Crystal/Conductor/Sculptor/Vibe Kanban internals and the Cline/Roo/Aider UIs were **not** verified from source. See Gaps.

## Zed + ACP and the Claude adapter: is ACP worth adopting as the internal model?

### Takeaway
ACP is a small JSON-RPC 2.0 vocabulary (session/new, session/load, session/prompt, session/cancel, session/update, session/request_permission). Its tool-call model has first-class `diff` content, and that model maps almost 1:1 onto a feed UI. The official Claude adapter (now `agentclientprotocol/claude-agent-acp`) is mature, but ACP v2 is still "Preview, not frozen." Copy ACP's *shapes* into the internal model. Don't route through the adapter or depend on the wire protocol yet.

### Cited Findings
- Methods: `initialize` (version and capability negotiation), `session/new`, optional `session/load` (gated by the `loadSession` capability), `session/prompt` (the turn ends when the response returns with a stop reason), `session/cancel` (a notification), and `session/request_permission` (agent→client). `session/update` notifications carry message/thought chunks, tool calls and their updates, plans, available commands, mode changes, notices, compactions and subagent sessions. The agent typically runs as a subprocess of the client — [ACP overview](https://agentclientprotocol.com/protocol/overview)
- `tool_call` has: `toolCallId`, `title`, `name?`, `kind`, `status` (default `pending`), `content[]`, `locations[]`, `rawInput`, `rawOutput`. A `tool_call_update` sends only the changed fields, and any `content` it sends replaces the whole array — [ACP tool calls](https://agentclientprotocol.com/protocol/tool-calls)
- ToolKind values: read, edit, delete, move, search, execute, think, fetch, switch_mode, other. Status values: pending, in_progress, completed, failed — [ACP tool calls](https://agentclientprotocol.com/protocol/tool-calls)
- Diff content is `{type:"diff", path (absolute), oldText|null (null = new file), newText}`. It carries the full old and new text, not a patch. Other content types are `content`, `terminal{terminalId}` and `session{sessionId}` (subagents) — [ACP tool calls](https://agentclientprotocol.com/protocol/tool-calls)
- Permission requests carry `options[{optionId, name, kind}]`, where kind is one of allow_once, allow_always, reject_once or reject_always. The kind is only a UI hint, and the agent stores and scopes the "always" decisions. The response is `selected{optionId}` or `cancelled`. The client MUST answer `cancelled` when the turn is cancelled — [ACP tool calls](https://agentclientprotocol.com/protocol/tool-calls)
- Adapter status: the adapter lives at `agentclientprotocol/claude-agent-acp` (npm `@agentclientprotocol/claude-agent-acp`), with about 2.8k stars and about 100 open issues. "ACP v2 surface is in Preview… not frozen yet." v2 has `session/resume` with replay and `session/fork`; v1 uses `session/load`. Steering works only on v1. File changes are sent through a negotiated "AIR diff patch" extension, and there is a separate permission extension. On v2, stdio MCP commands must be absolute paths (otherwise error -32602). When `CLAUDE_CODE_EXECUTABLE` points at a CLI, MCP env/headers leak onto the command line — [claude-agent-acp README](https://github.com/zed-industries/claude-code-acp) (redirects to the new org)
- Zed issue #41011 shows the adapter launching the CLI with a permission-prompt-tool flag and crashing at startup — [zed#41011](https://github.com/zed-industries/zed/issues/41011) (excerpt only)
- A Cursor forum report says ACP permission rejections are not reported back to the client — [Cursor forum](https://forum.cursor.com/t/acp-permission-rejection-not-reported-to-client/153825/3)

### Inferences
- For protoagent, a `FeedItem` enum modeled on ACP (message chunk / thought / tool_call{kind, status, content: Diff|Text|Terminal}) plus a `PermissionRequest{options}` gives a ready vocabulary. It also leaves room to host ACP agents later (Gemini, Codex adapters) without a redesign.
- The adapter adds a Node runtime, a fast-moving v2 surface and an extra process. A daemon that already owns the PTY lifecycle is simpler if it speaks Claude stream-json directly and maps it to ACP-like structs.
- ACP diffs are full old/new texts, so the UI computes the hunks itself (e.g. with the `similar` crate). Huge files mean huge messages.

### Gaps
- I did not read the claude-agent-acp issue tracker directly (GitHub MCP was down). Specific known bugs around resume, permission timeouts and interrupts are unverified.
- The format of the "AIR diff patch" extension was not found.

## opcode (formerly Claudia): how it drives Claude

### Takeaway
opcode spawns `claude -p` once per prompt with `--output-format stream-json --verbose --dangerously-skip-permissions`. It forwards raw stdout lines to the frontend as Tauri events and gets the session ID from `system/init`. Cancel kills the process. There is no permission UI at all: it skips permissions entirely.

### Cited Findings
- New run args: `-p <prompt> --model <m> --output-format stream-json --verbose --dangerously-skip-permissions`. Continue prepends `-c`; resume uses `--resume <session_id>` — [opcode claude.rs](https://raw.githubusercontent.com/winfunc/opcode/main/src-tauri/src/commands/claude.rs)
- A tokio task reads stdout line by line. It parses each line as JSON only to catch the first `system`/`init` (session_id), appends the line to a process registry and emits `claude-output:<session_id>` plus a generic `claude-output`. Stderr goes to `claude-error`. On exit it sleeps 100 ms, then emits `claude-complete` — [opcode claude.rs](https://raw.githubusercontent.com/winfunc/opcode/main/src-tauri/src/commands/claude.rs)
- Cancel tries three things in turn: a registry kill, then `child.kill()`, then `kill -KILL <pid>`. It then emits `claude-cancelled` and `claude-complete(false)` — same source

### Inferences
- Process-per-turn with `--resume` is the simplest correct design: crash-only, because state lives in Claude's JSONL transcript. It matches protoagent's daemon philosophy. The cost is a cold start for every prompt, and an interrupt becomes a kill (any partial tool work is lost).
- Do not copy `--dangerously-skip-permissions`. Use `--permission-prompt-tool stdio` with control requests instead (next section).

### Gaps
- The last 10k chars of claude.rs were not read. I did not check how opcode's frontend renders diffs (likely from Edit/Write tool_use input).

## Claude Code's own headless surface (what a wrapper speaks)

### Takeaway
Use the bidirectional mode, `--input-format stream-json --output-format stream-json --verbose` (add `--include-partial-messages` for token deltas). Permissions then arrive as `control_request` with `subtype: can_use_tool` when `--permission-prompt-tool stdio` is set. This is what the Agent SDKs, and therefore the ACP adapter, use under the hood.

### Cited Findings
- `canUseTool` fires whenever Claude Code would show a permission prompt. settings.json rules are evaluated first — [SDK permissions](https://docs.claude.com/en/api/agent-sdk/permissions)
- The SDK also routes AskUserQuestion clarifying questions through the same user-input path — [Agent SDK user input](https://code.claude.com/docs/en/agent-sdk/user-input)
- In Python, `can_use_tool` needs streaming mode and a PreToolUse hook returning `{"continue_": True}`, "otherwise the stream closes before the permission callback can be invoked" — [Agent SDK user input](https://code.claude.com/docs/en/agent-sdk/user-input); a regression report with the log line "Handling control request subtype: can_use_tool" — [claude-agent-sdk-python#227](https://github.com/anthropics/claude-agent-sdk-python/issues/227)
- Third-party Rust typing of the control protocol (`--permission-prompt-tool stdio`, control requests tagged by `subtype`) — [claude-codes control.rs](https://docs.rs/claude-codes/2.1.142/src/claude_codes/io/control.rs.html)
- With `--include-partial-messages`, streamed text arrives as `stream_event` lines carrying deltas — [cap-rs stream_json.rs](https://docs.rs/crate/cap-rs/0.0.1/source/src/driver/stream_json.rs), citing [headless docs](https://code.claude.com/docs/en/headless)
- Wrapper crates skip unparseable lines with a debug log rather than failing — [claude-wrapper streaming.rs](https://docs.rs/crate/claude-wrapper/0.11.0/source/src/streaming.rs)

### Inferences
- Existing crates (`claude-codes`, `claude-wrapper`) are a reference for the serde types. `claude-codes` versions track CLI versions (2.1.x), which is a sign the schema drifts with CLI releases. Make every enum `#[serde(other)]`-tolerant.

### Gaps
- I found no official spec for the `control_response` shape or for `interrupt` as a control request.

## Crystal, Conductor, claude-squad, Sculptor, Vibe Kanban: PTY vs stream-json

### Takeaway
Only partially verified. claude-squad is PTY/tmux-based, i.e. it embeds the real TUI. Crystal is deprecated and renamed Nimbalyst. Conductor is closed-source. Vibe Kanban lost its company backing in April 2026 and is now community-run. I could not confirm from source which of them use stream-json.

### Cited Findings
- claude-squad: tmux + git worktrees, needs an interactive tmux session, AGPL-3.0 — [zenn comparison](https://zenn.dev/maedana/articles/claude-code-multi-session-tools-comparison?locale=en), [CodeAgentSwarm](https://www.codeagentswarm.com/en/guides/claude-squad-vs-codeagentswarm)
- Crystal: the `stravu/crystal` repo says it is now Nimbalyst, a visual editor over Claude Code/Codex output; the desktop Crystal app is listed as deprecated — [Nimbalyst blog](https://nimbalyst.com/blog/best-agent-management-tools-2026/)
- Conductor: macOS-only, worktrees, multi-agent (Claude/Codex/Cursor/OpenCode), not open source — [agentsroom](https://agentsroom.dev/blog/best-multi-agent-coding-tools)
- Vibe Kanban: Apache-2.0; its cloud plans ended with an April 10, 2026 shutdown and it is now community-run (secondary source, treat with care) — [CodeAgentSwarm](https://www.codeagentswarm.com/en/guides/vibe-kanban-vs-codeagentswarm), [mindstudio](https://www.mindstudio.ai/blog/vibe-kanban-vs-paperclip-vs-claude-code-dispatch-2)

### Inferences
- The field splits in two. TUI tools (claude-squad, tmux-like) keep full CLI fidelity but cannot render structured diffs. GUI tools parse the JSON stream. protoagent having both modes per session is the uncommon combination. The key risk is two writers to one transcript (see pitfalls).

### Gaps
- Sculptor: no data found. From memory (unverified, possibly stale): Crystal used stream-json, and Vibe Kanban's Claude executor uses stream-json plus the control protocol for approvals.

## OpenAI Codex CLI and Gemini CLI

### Takeaway
Codex has two levels. `codex exec --json` is a one-way JSONL event stream. `codex app-server` is a full bidirectional JSON-RPC server (thread/turn/item model, approval requests, resume, fork) that the Codex VS Code extension and others build on; it is Codex's analogue of ACP. Gemini CLI has `--output-format stream-json` (JSONL), and its ACP support is unverified here.

### Cited Findings
- `codex exec --json` events: `thread.started`, `turn.started`, `turn.completed`, `turn.failed`, `item.started`/`item.completed`, `error`. Item types: agent message, reasoning, command execution, file change, MCP tool call, web search, plan update. Resume with `codex exec resume --last|<ID> "<prompt>"`. Exec runs in a read-only sandbox by default. "`--full-auto` is no longer supported"; use `--sandbox workspace-write` or `--approve-for-me` — [Codex non-interactive](https://learn.chatgpt.com/docs/non-interactive-mode)
- app-server: transports are stdio, in-process, WebSocket and remote-control. Methods include `initialize`, `thread/start|resume|fork|read|list|search|archive|delete|revert`, `turn/start`, `review/start`. `thread/rollback` was removed in favour of `thread/revert`. Approvals use `item/commandExecution/requestApproval` with an `approvalId`; responses are accept, decline or cancel. "Pending prompts replay when a capable client reconnects; if no capable connection exists, the command is rejected." Live notifications and history return the same `ThreadItem` (startedAtMs/completedAtMs). An unused thread may not survive a restart — [app-server README](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md)
- Gemini headless: `--output-format stream-json` produces JSONL with an `init` event (session id, model) — [Gemini headless](https://geminicli.com/docs/cli/headless.md). Third-party parsers list the event types init, message, tool_use, tool_result, error and result, and skip non-JSON banner lines — [gate4agent gemini.rs](https://docs.rs/crate/gate4agent/0.2.26/source/src/pipe/cli/gemini.rs)

### Inferences
- Codex app-server design lessons worth copying: (1) the same item type for live events and for history, which gives one renderer for replay and live; (2) pending approvals persisted and replayed on UI reconnect, which fits protoagent's daemon/UI split exactly; (3) items carry timestamps.

### Gaps
- I did not see the app-server's file-change/diff item shape or its interrupt method name in the README.
- I could not confirm Gemini's ACP flag (historically `--experimental-acp`, possibly stale).

## Cline / Roo / Aider (own agent loop)

### Takeaway
Not researched within budget.

### Cited Findings
- None.

### Inferences
- From prior knowledge (unverified): Cline and Roo show proposed edits in the VS Code diff editor and ask approve/reject per tool step, and Aider prints unified diffs and auto-commits to git. The lesson is that a git commit per turn gives a cheap undo.

### Gaps
- No sources were fetched.

## Common pitfalls

### Takeaway
The recurring issues are schema drift, a stream that dies under the permission callback, non-JSON noise on stdout, kill-based interrupts, and approvals lost on disconnect.

### Cited Findings
- A stream closing before the permission callback fires (needs a keep-alive hook) — [Agent SDK user input](https://code.claude.com/docs/en/agent-sdk/user-input)
- An SDK update broke the can_use_tool example — [claude-agent-sdk-python#227](https://github.com/anthropics/claude-agent-sdk-python/issues/227)
- Non-JSON banner lines on stdout, which must be skipped — [gate4agent](https://docs.rs/crate/gate4agent/0.2.26/source/src/pipe/cli/gemini.rs); unparseable lines skipped with a log — [claude-wrapper](https://docs.rs/crate/claude-wrapper/0.11.0/source/src/streaming.rs)
- Interrupt as SIGKILL with a fallback chain — [opcode](https://raw.githubusercontent.com/winfunc/opcode/main/src-tauri/src/commands/claude.rs)
- Cancel must resolve pending permission requests as `cancelled` — [ACP](https://agentclientprotocol.com/protocol/tool-calls)
- Pending approvals replayed on reconnect, otherwise rejected — [Codex app-server](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md)
- After a session resume, already-allowed MCP tools get re-prompted (Claude Code cloud sessions) — [claudeissues #74103](https://claudeissues.com/issue/74103-bug-cloud-session-resume-after-mcp-disconnect-re-prompts-for-mcp-tools-already-a) (aggregator site)
- A Remote Control approval was dropped and the agent wedged indefinitely — [claudeissues #54922](https://claudeissues.com/issue/54922-bug-remote-control-session-approval-dropped-agent-wedges-indefinitely) (aggregator)

### Inferences
- Huge lines: one tool_result or Write input can be megabytes. Read with an unbounded `BufRead::read_line`, not a fixed-size buffer, and truncate for display only.
- Partial messages: render deltas into a scratch item, then replace it with the final `assistant` message. Never append both.
- Permission timeouts: the daemon holds the pending request, persisted, until the UI answers. An absent UI should not auto-deny silently (the Codex model).
- Mixing TUI and headless on one session ID: only one process may own a session at a time. Switching modes means stopping one and starting the other with `--resume`. Two concurrent writers to the same transcript JSONL is a likely corruption risk (inference, unverified).
- Cost/usage: the final `result` message carries cost and usage in Claude stream-json, and `turn.completed` carries usage in Codex. Read it from there rather than estimating (field names not verified here).

### Gaps
- I found no hard data on transcript corruption from concurrent `--resume`, or on the exact shape of the Claude `result` usage fields.
