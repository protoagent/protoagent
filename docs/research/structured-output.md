# Research: Structured Agent Output Instead of / Alongside PTY (2026-11-11)

Origin: the question "what if output is not a terminal, but JSON, and we render it ourselves." Verified on
Claude Code 2.1.310 and opencode 2.2.5 (macOS). Marked **[verified]** — observed in a live run;
**[hypothesis]** — needs verification. Related to open question 2 in `components/orchestration.md` §11.

Currently the agent lives in the daemon's PTY and the UI renders its terminal (`components/terminal.md`). Below are three ways
to get the same conversation in structured form.

## 1. Transcript JSONL Alongside PTY

Claude writes the conversation to `~/.claude/projects/<cwd>/<session>.jsonl` (subagents go to
`<session>/subagents/*.jsonl`). The PTY stays; the transcript is read from the side.

- `user` / `assistant` records carry `message.content` — Messages API blocks (`text`, `tool_use`,
  `tool_result`), plus `timestamp`, `cwd`, `uuid`/`parentUuid`, `isSidechain`, `gitBranch`. **[verified]**
- There are many internal types around them: `attachment`, `api-request`, `api-request-blob`,
  `api-request-shape`, `cost-state`, `queue-operation`, `last-prompt`, `atis-latch`,
  `system/stop_hook_summary`. Filter them out; the format is not stabilized across versions. **[verified]**
- Incremental reading already exists in code: `core/src/extract.rs` (`Transcript::update` — offset,
  inode change, trailing line without `\n`; block parsing in `Scan::lines`). A structured feed is built on the same
  mechanics. `transcript_path` also arrives in hooks (`research/agent-signals.md`).

Pros: nothing lost from TUI, reversible, works for already-live sessions.
Cons: read-only (input and permissions still happen in the terminal); Claude-only.
Cost: block parser → events in core + panel in UI (via `/design`).

## 2. `claude -p --output-format stream-json` (headless)

Launch without TUI, NDJSON on stdout. Requires `--verbose`.

```sh
echo "Run 'echo hi' with Bash, then reply 'done'." \
  | claude -p --output-format stream-json --verbose --max-turns 3 --allowedTools=Bash
```

- Live run stream: `system/hook_started`, `system/hook_response` (user hooks),
  `system/init`, `assistant` (`tool_use` Bash), `user` (`tool_result`), `assistant` (`text`),
  `rate_limit_event`, `result/success`. **[verified]**
- `init`: `session_id`, `cwd`, `model`, `tools`, `slash_commands`, `agents`, `skills`,
  `mcp_servers`, `permissionMode`, `claude_code_version`. **[verified]**
- `result`: `total_cost_usd`, `num_turns`, `usage`, `modelUsage`, `duration_ms`, `stop_reason`,
  `permission_denials`, `is_error`, `session_id`. **[verified]**
- `message.content` has the same shape as in transcript: one block parser for both channels. **[verified]**
- The session also writes the regular transcript (`~/.claude/projects/-private-tmp-sj/<id>.jsonl` for cwd
  `/tmp/sj`). **[verified]**
- Gotcha: `--allowedTools` is variadic and consumes the positional prompt — write `--allowedTools=Bash`
  or pass the prompt via stdin. **[verified]**
- Other flags from `--help`: `--output-format json` (single object at the end), `--input-format stream-json`
  (multi-turn session via stdin), `--include-partial-messages` (token-level streaming),
  `--replay-user-messages`, `--json-schema` (structured response), `--permission-prompts host|none`
  (`host` — prompt goes to SDK host or `--permission-prompt-tool`, `none` — deny), `--resume`.
  Multi-turn mode and host-handled permissions have not been tested. **[hypothesis]**
- Claude Agent SDK (TS/Python) is a wrapper over this same protocol; control messages
  (interrupt, permission callback) are worse documented than the event stream. No Rust SDK exists. **[hypothesis]**

### Interactivity and Context

- No Claude UI: no slash commands, no pickers, no plan mode, no terminal permission prompts.
  Permissions are set upfront via flags (`--permission-mode`, `--allowedTools`) or a custom
  handler (`--permission-prompt-tool`, `--permission-prompts host`). No terminal attach.
- You can send input mid-session: with `--input-format stream-json` the process stays alive, and messages go
  as JSON lines to stdin. The input field, permissions, and cancellation are then handled by the client. **[hypothesis]**
- Context itself does not change: in one long-lived process the conversation accumulates as usual (with
  auto-compaction); separate calls with `--resume <id>` continue the same conversation; only calling
  `-p` without `--resume` starts from a clean slate.

### How to Read and Extract Artifacts

- **Transcript is the primary source.** A headless session writes the regular `<session>.jsonl`
  **[verified]**, so `extract::Transcript::update` (PR, issue, links, files) and
  `activity::read` (turns, cost, subagents) work unchanged; only the assignment's
  `agent_session_id` is needed.
- **stdout provides live signals.** `system/init` immediately gives `session_id` (new-file detection in
  `detect.rs` is not needed); `result` means step finished: `subtype`, `is_error`, `total_cost_usd`,
  `num_turns`, `permission_denials`, `stop_reason` — a ready-made "step completed / failed" signal for the engine
  without hooks or screen scraping. `assistant`/`user` carry the same `message.content` blocks.
- Whether `user` events from the stream contain `toolUseResult` fields (`structuredPatch`, `gitOperation`,
  `bashEditDiff`), like in transcript, was not checked. **[hypothesis]** Does not affect the plan: we take artifacts
  and the feed from transcript.
- In the daemon: a second launch mode alongside PTY (`manager/reader.rs` currently maintains the log, screen
  mirror, and broadcast) — a piped process with NDJSON parsing from stdout. The step has no screen mirror; in the
  UI, the Activity tab replaces the terminal.

Where to apply: non-interactive pipeline steps — a step receives a task, runs autonomously, and hands off
a result. Currently an agent step is a full daemon session (`daemon/src/pipelines.rs`);
a headless step is a new step kind in the engine, `run.json`, and the run UI.

## 3. ACP (Agent Client Protocol, Zed)

Zed's protocol so an editor talks to any agent uniformly: JSON-RPC 2.0 over stdio, where the client
(for us — UI or daemon) spawns the agent as a child process. Deferred; we planned to revisit this
section later.

### Messages

Per specification; only `initialize` was tested. **[hypothesis]** for the rest.

- `initialize` — protocol version and capabilities of both sides;
- `session/new`, `session/load` — new session or resume; `list`, `fork`, `close` — as
  extensions (`sessionCapabilities`), varying by agent;
- `session/prompt` — user message; `session/cancel` — stop the current turn;
- `session/update` — stream from the agent: text chunks, plan, tool calls with kind (read,
  edit, command), files, diff, and status;
- `session/request_permission` — agent asks for permission, client replies with the selected
  option;
- callbacks to the client if declared: `fs/read_text_file`, `fs/write_text_file`,
  `terminal/*` — agent reads, edits, and runs commands through the client rather than directly.

### Who Supports It

| Agent | How | Status |
|---|---|---|
| agy | built-in, `agy acp` | **[verified via `--help`]** (`agy 1.5.30`) |
| opencode | built-in, `opencode acp` | **[verified]** — `initialize` response below |
| Claude Code | adapter `claude-code-acp` (Node, over Agent SDK) | **[hypothesis]**, unnecessary: native `stream-json` exists |
| Gemini CLI | built-in | **[hypothesis]** |
| Codex | `codex exec --json`, `codex app-server` (custom JSON-RPC) | **[hypothesis]**, not installed |

opencode 2.2.5 response to `initialize` (`protocolVersion: 1`): `loadSession`, `promptCapabilities`
(image, embeddedContext), `mcpCapabilities.http`, `sessionCapabilities` — `list`, `resume`,
`fork`, `close`, `delete`, `additionalDirectories`; `authMethods` — `opencode auth login`.

```sh
echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}}' \
  | opencode acp
```

opencode also has its own channels: `opencode run --format json`, `opencode serve` (HTTP API).
**[verified via `--help`]**

### How It Differs from Approach 2

ACP is designed for interactive work (that is how Zed's agent panel works): sending messages mid-run,
answering permission prompts, cancelling a turn; context lives in the session and resumes
via `session/load`. However, the UI is entirely custom: input, permission buttons, diff and plan rendering,
cancellation. There is no native Claude UI — some things the adapter forwards, others it does not.

### Pros

- One renderer for both claude and opencode (Activity is currently Claude-only: it reads Claude's transcript).
- Artifacts directly from the protocol: tool calls are already structured (kind, files, diff), without
  guessing from commands as in `extract.rs`.
- Permission buttons in the UI rather than via terminal or bypass mode.
- Files and commands routed through the client: the daemon sees every edit and command and can apply
  its own sandbox to them.

### Cons

- Entirely custom UI — the largest scope of the three approaches.
- Claude via adapter: extra Node process, dependency on Agent SDK, new Claude features
  arrive in the adapter with a delay. Whether such a session writes the regular transcript was not checked
  **[hypothesis]**; if it does, Activity and Artifacts work as-is.
- No terminal attach, same as Approach 2.
- Young protocol: version 1, part of the capabilities are extensions (`_meta`,
  `sessionCapabilities`), differing across agents.

### When to Revisit (Post-v0.8.2 Backlog)

The native headless feed (`views/feed/*`: GFM Markdown, `syntect` diffs, Focus View, Plan Mode,
Split diff, composer with `/` and `@`, interactive permissions, and headless pipeline steps) is already
built for Claude and `agy` (`v0.8.2`, PR #674–#680). ACP becomes a third transport in the
daemon alongside PTY and `stream-json`, reusing the same `feed_pane` UI:

- **For `agy` (`agy acp`):** closes the limitations of `agy --output-format stream-json` —
  interactive permission buttons (`session/request_permission`), clean `session/cancel`,
  switching mode and model without restarting.
- **For `opencode` (`opencode acp`) and new agents:** connects them to the same native
  `feed_pane` feed and permission buttons without a separate NDJSON parser per CLI.

What will be needed when revisiting:
1. JSON-RPC 2.0 transport over `PtyChild::spawn_pipes` in `daemon/src/manager/` (`initialize` →
   `session/new` / `session/load`, `session/prompt`, `session/cancel`, responses to
   `session/request_permission`).
2. Mapping `session/update` into existing `core::feed::Feed` / `Item` (as `core/src/feed/agy.rs`
   currently does).
3. Support in `AgentCaps` (`acp: bool`) and transport selection when starting a headless session.

## What We Lose Without PTY (Approaches 2 and 3)

- Native TUI: slash commands, pickers, plan mode, `/resume` menu, `!` commands.
- Terminal attach from CLI to a session (the daemon's "live session" model).
- Stability: stream-json and transcript are not public stable APIs; fields change.

## Recommendation and Status

1. Transcript feed alongside PTY — **done**: Inspector Activity tab
   (`core/src/activity.rs`, `activity` request, `ui/SPEC.md` §4.5).
2. Interactive headless (`stream-json`) and headless pipeline steps — **done** for Claude and
   `agy` (`v0.8.2`, `views/feed/*`, `components/pipeline.md` §3.5).
3. **ACP (`agy acp`, `opencode acp`) — deferred to backlog**: revisit when interactive
   permissions / on-the-fly model switching for `agy` or a native feed for `opencode` are needed
   (details in §3).
