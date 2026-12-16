# Research: Agent Signals — Warp `cli-agent` Protocol and Claude Code Hooks (2026-10-28)

Origin: investigation of the bug "two identical sessions, one waiting, one running" (PR #61). Verified on
Claude Code 2.1.311 and the `claude-code-warp` 2.4.0 plugin (`~/.claude/plugins/cache/claude-code-warp`).
Marked **[verified]** — observed in code/logs/live session; **[hypothesis]** — needs verification.

## 1. How the Warp Plugin Works

The plugin is a standard set of Claude Code hooks (`hooks/hooks.json`) + bash scripts using `jq`.
Claude has no custom integration for Warp: everything Warp sees goes through hooks. **[verified]**

| Claude Hook | Matcher | `warp://cli-agent` Event | Fields Beyond Common |
|---|---|---|---|
| `SessionStart` | `startup\|resume` | `session_start` | `plugin_version` |
| `UserPromptSubmit` | — | `prompt_submit` | — |
| `PostToolUse` | — | `tool_complete` | `tool_name` |
| `PermissionRequest` | — | `permission_request` | `summary` ("Wants to run Bash: cargo test"), `tool_name`, `tool_input` |
| `Notification` | `idle_prompt\|agent_needs_input` | `idle_prompt` / … | `message` |
| `Stop` | — | `stop` | `query` (last prompt), `response` (≤200 chars), `transcript_path`, `background_task_count`, `session_cron_count` |
| `StopFailure` | — | `stop_failure` | API error |

Common fields: `{v, agent:"claude", event, session_id, cwd, project}`.

**Delivery** — OSC 777 to the terminal: `ESC ] 777 ; notify ; warp://cli-agent ; {json} BEL`.
- Claude ≥ 2.1.141: the hook prints `{"terminalSequence": "<OSC>"}` to stdout, and Claude outputs the
  sequence to its terminal itself (only notification/title OSCs are allowed: 0, 1, 2, 9, 99, 777).
- Older versions — the script writes directly to `/dev/tty`.

**Activation** — via environment variables only, without checking the terminal:
`WARP_CLI_AGENT_PROTOCOL_VERSION` (protocol version; the plugin takes `min(own, Warp)`) and
`WARP_CLIENT_VERSION` (filters out broken Warp builds). The legacy branch checks `TERM_PROGRAM=WarpTerminal`.

**What Warp builds from this**: system notifications ("task done: prompt → response", "waiting for input",
"asking for permission") and the tab status indicator (Running / Blocked / Done).

### Why It Broke Us

A daemon launched from Warp passed `TERM_PROGRAM` and `WARP_*` to agents → the plugin activated inside
our terminal → every event (≈300 per session, 180 of them `tool_complete`) arrived as OSC 777,
and `OscNotify` treated any OSC 777 as "agent is waiting". Fixed in PR #61: the parent terminal's
environment is not passed to agents, and `warp://` is not a notification. **[verified]**

## 2. What Claude Hooks Expose Overall (2.1.311)

This is broader than what Warp and our current setup (`Stop`, `UserPromptSubmit`, `Notification`) use. **[verified against schemas in the binary]**

- **Events**: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionRequest`,
  `PermissionDenied`, `Notification`, `UserPromptSubmit`, `SessionStart`, `SessionEnd`, `Stop`,
  `StopFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `TaskCreated`,
  `TaskCompleted`, `TeammateIdle`, `CwdChanged`, `FileChanged`, …
- **`Notification` types** (matcher): `permission_prompt`, `worker_permission_prompt`, `idle_prompt`,
  `elicitation_dialog`, `elicitation_url_dialog`, `agent_needs_input`, `agent_completed`,
  `auth_success`, `push_notification`, `quota_auto_resume_*`, …
- **`Stop` / `SubagentStop`**: `last_assistant_message`, `background_tasks` (background work in flight),
  `session_crons` (CronCreate / ScheduleWakeup / `/loop` that will wake the session later).
  The schema explicitly states: this distinguishes "session finished" from "session paused pending background work".
- **`SessionStart`**: `source` = `startup|resume|clear|compact|fork`, `model`, `session_title`,
  `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`.
- **`PermissionRequest`**: `tool_name`, `tool_input`, `permission_suggestions`. The hook response can
  **decide on behalf of the user**: `{"hookSpecificOutput": {"hookEventName": "PermissionRequest",
  "decision": {"behavior": "allow"|"deny", "message"?, "updatedInput"?}}}`.
- **`PostToolUse`**: `tool_name`, `tool_input`, `tool_response`, `duration_ms`.
- **`StopFailure`**: `error`, `error_details` — turn aborted with an error (API, rate limit), process is still alive.
- **`SubagentStart/Stop`**: `agent_id`, `agent_type`, `agent_transcript_path`.

## 3. How We Could Use This

From cheapest to most expensive. Everywhere — our own hooks via `--settings` (`{hooks}` in the profile) and
`protoagent notify` to the daemon socket, rather than OSC over the terminal: direct channel, no `jq`, no plugins.

### 3.1 Accurate Status Transitions — S, high value
Currently, waiting is cleared by any keypress — a heuristic.
- `PostToolUse` / `PermissionDenied` after `permission_prompt` → permission granted/denied →
  running again. This is how Warp does it (Blocked → Running on `tool_complete`).
- `StopFailure` → new "turn error" state (red dot, error text) while the process is alive.
- `SessionEnd` → agent exited cleanly (rather than crashing).

### 3.2 "Paused" Instead of "Waiting" — S
`Stop` with non-empty `background_tasks` / `session_crons` = the agent will wake up on its own. Show
"paused · 2 bg" in slate blue rather than yellow waiting: you do not need to go there.

### 3.3 Text for the Attention Queue and Peek (Phase C) — S–M
Instead of screen scraping:
- `PermissionRequest` → "Wants to run **Bash**: `cargo test --workspace`" directly in the card;
- `Stop` → last prompt and response (`last_assistant_message` already arrives in `waiting_msg`).

### 3.4 Approval from UI — L, strongest feature
Blocking `PermissionRequest` hook: `protoagent notify` waits for the daemon's response (the user clicked
Allow / Deny in the attention queue) and prints `decision`. No need to open the session at all.
Risks: hook timeout (what to answer if the UI is closed — nothing, let Claude prompt in the terminal);
race with answering in the terminal itself; security — only the local user may approve.
**[hypothesis]**: Claude's behavior when the hook gives no decision — needs verification.

### 3.5 Subagents Without File Polling — S
`SubagentStart` / `SubagentStop` instead of counting `subagents/agent-*.jsonl` by mtime (Phase A, #53):
exact `active/total`, subagent type, no 10-second window.

### 3.6 Current Action on the Rail's Second Line — S
`PreToolUse` → "Bash: cargo test", "Edit: rail.rs". Shows what the agent is doing without opening the terminal.

### 3.7 Reliable Session ID Binding — S
`SessionStart` provides `session_id` + `source`. After `/clear` or `compact`, Claude's id changes —
currently we catch this via files; the hook will tell us immediately.

### 3.8 Warp Protocol as a Universal Adapter — M, **[hypothesis]**
Warp promotes `cli-agent` as a common protocol (the `agent` field). If other CLI agents
(opencode, codex, gemini) have similar integrations, the daemon can set
`WARP_CLI_AGENT_PROTOCOL_VERSION=1` + `WARP_CLIENT_VERSION` on the agent and parse `warp://cli-agent` JSON
from output — statuses for agents without our hooks (opencode currently has none at all).
Downsides: depends on an installed plugin and `jq`; spoofing the Warp environment might enable
other Warp behavior in the agent; the protocol version is theirs, not ours. First check who else emits it.

### 3.9 Minor: Tab Title via `terminalSequence`
Our hook can return OSC 2 — Claude will output the title (e.g., the session topic) to its terminal.

## 4. Proposal

1. Right after PR #61 — 3.1 + 3.2 + 3.5 in one PR: new hooks in `claude_hooks()`, new
   `NotifyKind` (`ToolDone`, `Failure`, `Subagent{start,stop}`), `SessionInfo` fields.
2. 3.3 + 3.6 — together with Phase C (attention queue, peek).
3. 3.4 — separate design after Phase C.
4. 3.8 — verification only: which agents emit `warp://cli-agent`.
