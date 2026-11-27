# Claude Code CLI headless / stream-json protocol (verified on 2.1.332)

Sources used. All of them are local; no web docs were fetched:
- [help] = `/home/mike/.local/share/claude/versions/2.1.332 --help` (binary that `~/.local/bin/claude` points to; `claude` in the shell is an alias `systemd-run --user --scope --quiet taskset -c 0-9 claude`)
- [strings] = `strings` of that ELF binary (a bundled JS runtime)
- [run1] = `samples/raw.jsonl` (driver `samples/drive.py`): new session, 2 turns, allow Write and allow Bash
- [run2] = `samples/raw2.jsonl` (driver `samples/drive2.py`): `--resume`, set_permission_mode, unknown request, deny, interrupt
- [transcript] = `~/.claude/projects/-tmp-claude-1000--home-mike-projects-mike-protoagent-…-proto-test/5a58ada8-….jsonl`
The `samples/` directory is next to this file. Lines that start with `>> ` in raw*.jsonl are what we sent on stdin. All other lines are raw stdout.

## 1. Flags: which exist and which must go together

### Takeaway
A long-lived interactive session is
`claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio [--include-partial-messages] [--replay-user-messages] [--resume <id> | --session-id <uuid>]`.
Every flag on that line exists in 2.1.332. `--permission-prompt-tool` is hidden from `--help` but works.

### Cited Findings
- `--input-format` / `--output-format`: "only works with --print". The choices are text|stream-json and text|json|stream-json. — [help]
- `--include-partial-messages`: "only works with --print and --output-format=stream-json". — [help]
- `--replay-user-messages`: "only works with --input-format=stream-json and --output-format=stream-json". In [run1] each stdin user message came back with `"isReplay":true` plus `uuid` and `timestamp`. — [help], [run1]
- `--verbose` was passed in both runs. I did not test stream-json output without it. Older docs say it is required for `-p` + stream-json. — [run1]; gap below
- `--permission-prompt-tool` does not appear in `--help`, but the binary contains the strings `permission-prompt-tool <tool>`, `permission-prompt-tool=stdio` and "permission-prompt-tool) must be an MCP tool". With the value `stdio`, permission questions arrive as `control_request` `can_use_tool` on stdout. — [strings], [run1]
- New flag not in older docs: `--permission-prompts host|none` (default host). `none` auto-denies anything that would prompt. — [help]
- `--permission-mode` choices: acceptEdits, auto, bypassPermissions, manual, dontAsk, plan. "manual" and "auto" are new compared with older docs (default/acceptEdits/bypassPermissions/plan). init reported `"permissionMode":"default"`, and `set_permission_mode` accepted `"default"`. — [help], [run1], [run2]
- `-r/--resume [id|name]`, `-c/--continue`, `--session-id <uuid>`, `--fork-session` ("use with --resume or --continue"), `--no-session-persistence` (print only). — [help]
- `--append-system-prompt`, `--system-prompt`, `--mcp-config <configs...>`, `--strict-mcp-config`, `--settings`, `--setting-sources`, `--tools`, `--allowedTools/--disallowedTools`, `--model`, `--fallback-model`, `--effort`, `--max-budget-usd`, `--json-schema`, `--add-dir`, `--agents`, `--bare`, `--safe-mode`. — [help]
- Other stream-json-only extras: `--include-hook-events`, `--forward-subagent-text` (subagent text with `parent_tool_use_id` set), `--prompt-suggestions` (emits `prompt_suggestion` after each turn). — [help]
- `--system-prompt-snapshot on` (the default) records the system prompt on the first request and reuses it on resume, "even when a later launch passes different text". So `--append-system-prompt` changes on resume are ignored until compaction. — [help]
- `-p` skips the workspace trust dialog. Settings files that fail validation are silently ignored. — [help]
- `--model haiku` resolved to `claude-haiku-5-5`. — [run1]

### Inferences
- `--resume` worked in stream-json mode: [run2] reused session_id `5a58ada8…`, and the model remembered hello.txt from [run1].
- User hooks and plugins still load (SessionStart hooks fired in [run1]). For a clean, reproducible client, think about `--bare` or `--setting-sources`. I did not test this.

### Gaps
- Not tested: whether stream-json output fails without `--verbose`; `--continue`; `--fork-session`; `--mcp-config`; `--append-system-prompt`.

## 2. Output event schema

### Takeaway
stdout is one JSON object per line, with no envelope. Discriminate on `type`, then `subtype` (for system/result) or `event.type` (for stream_event). Nearly every message has `session_id` and `uuid`. Clients must ignore unknown types and fields: the binary emits many more than older docs list.

### Cited Findings
Sequence seen in [run1] for one turn: `system/hook_started`, `system/hook_response` (SessionStart hooks), `control_response` (for our initialize), `system/init`, `system/status {"status":"requesting"}`, the replayed `user` (isReplay), `system/thinking_tokens`, `stream_event`s, `assistant` (one per content block), `rate_limit_event`, `control_request can_use_tool`, the `user` tool_result, more `assistant`, then `result`. **`system/init` is re-emitted at the start of every turn**, not only once. — [run1]

- **system/init** keys: `type, subtype, uuid, session_id, cwd, original_cwd, model, permissionMode, tools[], mcp_servers[], slash_commands[], terminal_slash_commands[], skills, plugins, agents, apiKeySource, claude_code_version, output_style, capabilities[] (e.g. "interrupt_receipt_v1","msg_lifecycle_v1",…), memory_paths{auto}, additional_directories, messaging_socket_path, fast_mode_state, sandbox_enabled, view_mode, …`. — [run1]
- **assistant**: `{"type":"assistant","message":{<Anthropic Message: model,id,role,content[...],stop_reason,usage{...}>},"parent_tool_use_id":null,"session_id":…,"uuid":…}`. Each content block comes as a separate assistant line with the same `message.id`: first `[{"type":"thinking","thinking":"","signature":"…"}]`, then `[{"type":"tool_use","id":"toolu_…","name":"Write","input":{…},"caller":{"type":"direct"}}]`. In `-p` the thinking text was empty (signature only). — [run1]
- **user (tool_result)**: `{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_…","type":"tool_result","content":"File created successfully…","is_error"?:bool}]},"parent_tool_use_id":null,"tool_use_result":{…tool-specific structured result, e.g. Write: type,filePath,content,structuredPatch,originalFile; Bash: stdout,stderr,interrupted…},"tool_result_meta":[{"id":…,"permission_decision":{"decision":"accept","source":"user_temporary"}}],"timestamp":…}`. On deny: `is_error:true`, `content` = our deny message, `tool_use_result:"Error: <msg>"`, and meta `non_execution_kind:"permission-rule"`, `decision:"reject","source":"user_reject"`. — [run1], [run2]
- **user (interrupt marker)**: `content:[{"type":"text","text":"[Request interrupted by user]"}]`. — [run2]
- **stream_event** (only with `--include-partial-messages`): `{"type":"stream_event","event":{<raw Anthropic SSE event>},"session_id","parent_tool_use_id","uuid","api_message_id", "thinking_display"?:"updates"}`. Event types seen: message_start, content_block_start (text / thinking / tool_use), content_block_delta (text_delta, thinking_delta with `estimated_tokens`, signature_delta, input_json_delta), content_block_stop, message_delta (stop_reason, usage), message_stop. — [run1]
- **result**: `{"type":"result","subtype":"success"|"error_during_execution"|…,"is_error","result":<final text or null>,"stop_reason","terminal_reason":"completed"|"aborted_streaming"|…,"num_turns","duration_ms","duration_api_ms","ttft_ms","total_cost_usd","usage{…}","modelUsage{model:{inputTokens,outputTokens,cacheRead…,costUSD,contextWindow,…}}","model_usage_since_last_result{…}","permission_denials":[{tool_name,tool_use_id,tool_input}],"result_index","queued_turn_count","session_id","uuid",…}`. After an interrupt: `subtype:"error_during_execution", is_error:true, terminal_reason:"aborted_streaming", result:null`. Field order is not stable (`type` is not first), so parse by key. — [run1], [run2]
- **rate_limit_event**: `{"rate_limit_info":{"status":"allowed","resetsAt":<unix>,"rateLimitType":"seven_day","utilization"(in unifiedWindows),"overageStatus",…}}`. — [run1]
- **system subtypes** seen: init, status, thinking_tokens, hook_started, hook_response. In [strings] I also found compact_boundary, api_retry, informational, notification, model_fallback, session_state_changed, session_title_changed, task_updated, task_summary, background_tasks_changed, turn_duration, permission_denied. Other top-level `type` strings in [strings]: keep_alive, tool_progress, auth_status, prompt_suggestion, control_cancel_request, update_environment_variables. — [run1], [strings]

### Input schema
- User message (works with nothing else): `{"type":"user","message":{"role":"user","content":"text" | [content blocks]}}`. `parent_tool_use_id` and `session_id` are optional; [run2] sent neither. — [run1], [run2]
- You can send a new user message while a turn runs. It gets queued (`queued_turn_count` / `still_queued` fields). — [run2]

### Inferences
- `total_cost_usd` grows over the life of the process (0.00566, then 0.00681 in [run1]). For per-turn deltas use `model_usage_since_last_result`.
- When stdin closes after an error result, the process exits with code 1 ([run2] exit 1). When the last result was success, the exit code is 0 ([run1]).

### Gaps
- I did not observe compact_boundary, api_retry, tool_progress, keep_alive or hook_callback payloads. I know only their names.

## 3. Control protocol

### Takeaway
The protocol is bidirectional. A `control_request {request_id, request:{subtype,…}}` gets a `control_response {response:{subtype:"success"|"error", request_id, response|error}}`. The CLI sends `can_use_tool` (with `--permission-prompt-tool stdio`), and the client sends `initialize`, `interrupt`, `set_permission_mode` and others. Unknown subtypes get a structured error, so feature detection is safe.

### Cited Findings
- Client → CLI initialize: `{"type":"control_request","request_id":"init1","request":{"subtype":"initialize"}}`. The reply carries `commands[]`, `agents`, `models`, `account`, `current_permission_mode`, `claude_code_version`, `capabilities`, `pid`, `output_style`, `session_state`, …. The SDK can also put `hooks`/`sdkMcpServers` here. I did not test that. — [run1]
- CLI → client permission request: `{"type":"control_request","request_id":"<uuid>","request":{"subtype":"can_use_tool","tool_name":"Write","display_name":"Write","input":{…},"description":"hello.txt","permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}],"tool_use_id":"toolu_…"}}`. For Bash the suggestions were `{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"<cmd>"}],…}`. — [run1]
- Allow reply (verified): `{"type":"control_response","response":{"subtype":"success","request_id":"<same>","response":{"behavior":"allow","updatedInput":{…}}}}`. To "always allow", add `"updatedPermissions":[<one of permission_suggestions>]`. I did not test that. — [run1]
- Deny reply (verified): `…"response":{"behavior":"deny","message":"User declined this file.","interrupt":false}`. The model sees `message` as an error tool_result. — [run2]
- The CLI echoes our control_response back on stdout. — [run1]
- interrupt: `{"request":{"subtype":"interrupt"}}` → `{"subtype":"success","request_id":"int1","response":{"still_queued":[]}}`. The turn then ends with the interrupt user marker and an error result. — [run2]
- set_permission_mode: `{"subtype":"set_permission_mode","mode":"default"}` → `response:{"mode":"default"}`. — [run2]
- Unknown subtype → `{"subtype":"error","request_id":"bogus","error":"Unsupported control request subtype: no_such_thing","error_code":"unsupported_request"}`. — [run2]
- Other subtypes found in [strings]: set_model, set_max_thinking_tokens, hook_callback, mcp_message, get_context_usage, get_settings, list_models, stop_task, reload_plugins, rename_session, end_session, cancel_async_message, apply_flag_settings, and `control_cancel_request` (the CLI withdraws a pending can_use_tool). — [strings]

### Inferences
- The client must answer every `can_use_tool`, or the turn blocks. It must also handle `control_cancel_request` by dropping the matching pending prompt from the UI.

### Gaps
- Not tested: exact shapes of set_model, hook_callback, mcp_message and control_cancel_request; `updatedPermissions`.

## 4. PTY vs pipes

### Takeaway
Use plain pipes. stream-json mode ran fully over `subprocess.PIPE` with no TTY.

### Cited Findings
- `-p` / non-TTY stdout switches to non-interactive mode, and the trust dialog is skipped. — [help]
- Both runs used pipes only and worked end to end. — [run1], [run2]

### Inferences
- A PTY adds echo, `\r\n` translation and line-length concerns, and it could make Claude Code start its TUI. It brings no benefit for JSONL. This is an inference; I did not run with a PTY.
- Keep stderr separate (it was empty in both runs). Lines can be big (the init response was more than 10 KB because of the commands list), so use an unbounded line reader.

## 5. Transcripts and rebuilding the feed

### Takeaway
Claude writes `~/.claude/projects/<cwd with / and . replaced by ->/<session_id>.jsonl`. `--resume <id>` restores the conversation. The file has user/assistant records you can replay into a feed, but it also has many internal record types.

### Cited Findings
- The path for cwd `/tmp/claude-1000/-home-…/proto-test` was `~/.claude/projects/-tmp-claude-1000--home-mike-…-scratchpad-proto-test/5a58ada8-….jsonl`. — [transcript]
- Record type counts: attachment 20, assistant 6, user 4, system 2, data-flow-records 5, api-request-blob 5, api-request 4, session-owner 4, queue-operation 4, atis-latch 4, last-prompt 4, tools-used 2, derived-from 1, api-request-shape 1, cost-state 1. — [transcript]
- user/assistant records have `uuid, parentUuid, sessionId, timestamp, message, cwd, gitBranch, isSidechain, permissionMode, promptId, version, entrypoint, …`. This is a different shape from the stdout events (camelCase `sessionId`, a parentUuid chain). — [transcript]
- `claude purge [path]` deletes a project's transcripts. — [help]

### Inferences
- To rebuild the feed after a restart: read the transcript, keep only `user`/`assistant` records (skip `isSidechain` ones for the main thread), order them by the parentUuid chain, then continue live with `--resume <id>`. The simpler and more robust option is to persist your own copy of the stdout events.

### Gaps
- The internal record types are undocumented and may change between versions.
- Whether a resumed process re-emits earlier history on stdout: in [run2] it did not, as far as I saw.

## Verification round 2

CLI 2.1.332, `--model haiku`, base command `-p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio`. Driver: `samples/r2/drv.py <scenario> <cwd> <out.jsonl> [extra args]`; all raw output in `samples/r2/` (lines starting `>> ` are what we sent). Total cost about $0.06.

### 1. Without `--verbose` — verified
Exits 1 before any output. stderr: `Error: When using --print, --output-format=stream-json requires --verbose`. `--verbose` is mandatory. — `r2/noverbose.err`

### 2. `updatedPermissions` ("always allow") — verified
- Request for `touch t1.txt` came with three suggestions: `{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"touch t1.txt"}],"behavior":"allow","destination":"localSettings"}`, `{"type":"addDirectories","directories":["<cwd>"],"destination":"session"}`, `{"type":"setMode","mode":"acceptEdits","destination":"session"}`. — `r2/perm.jsonl`
- Reply: `{"behavior":"allow","updatedInput":{…},"updatedPermissions":[<suggestions as given>]}`. Accepted.
- The second identical Bash call in the same session got **no** second `can_use_tool` (1 prompt, 2 tool runs). Same result when sending only the `addRules` item; then `permissionMode` stayed `default`, so the rule, not the mode, skipped the prompt. — `r2/perm_rules_only.jsonl`
- `destination:"localSettings"` **writes the file**: `<cwd>/.claude/settings.local.json` = `{"permissions":{"allow":["Bash(touch t1.txt)"]}}`. `session` items write nothing. With `setMode` sent, later stdout messages show `permissionMode:"acceptEdits"`.
- Echo `echo one` triggered no `can_use_tool` at all (read-only commands are auto-allowed).
- Not tested: `userSettings`/`projectSettings` destinations, and whether a new process honours the local rule (it should; it is a normal settings file).

### 3. `control_cancel_request` — verified
Left a Write `can_use_tool` unanswered, sent `interrupt` 1 s later. Order on stdout — `r2/cancel.jsonl`:
1. `{"type":"control_cancel_request","request_id":"<id of the pending can_use_tool>"}` — top-level type, only `request_id`, no `request`/reason.
2. `control_response` for the interrupt: `{"still_queued":[]}`.
3. user `tool_result` (`is_error`) "The user doesn't want to proceed with this tool use…", then user text `[Request interrupted by user for tool use]`.
4. `result` `subtype:"error_during_execution"`, `is_error:true`, `stop_reason:"tool_use"`. File not written. Exit code 1 after stdin close.
- So the pending request is treated as denied; the client must drop the prompt. Not tested: a late answer to a cancelled request id, and other triggers of cancel (e.g. hook decided first).

### 4. Client → CLI control subtypes and `set_model` — partly verified
- `set_model` verified — `r2/perm.jsonl`:
  - `{"subtype":"set_model","model":"sonnet"}` → `{"subtype":"success","response":{"model":"claude-sonnet-5-5"}}` (alias resolved).
  - bad id → `{"subtype":"error","error":"Model 'no-such-model-x' not found","error_code":"not_found","model":"claude-sonnet-5-5"}` (current model kept and reported).
  - Next turn ran on the model set last (`claude-haiku-5-5`).
  - The binary documents more `set_model` error codes: invalid_request, catalog_unknown, restricted_by_org, unavailable_for_account, not_offered, blocked_by_hook, check_failed, check_unreachable, rate_limit, auth_failed, internal_error, …
- Subtype names in the binary (`strings | grep 'subtype:"…"'`, this list mixes request subtypes with system-event subtypes; only those marked * were sent by us): initialize*, interrupt*, set_permission_mode*, set_model*, set_max_thinking_tokens, apply_flag_settings, update_settings, get_settings, get_context_usage, get_session_cost, get_usage, get_status, list_models, list_permission_rules, get_hooks_listing, get_plan, get_task_output, get_workspace_diff, read_file, file_suggestions, export_conversation, generate_session_title, rename_session, end_session, stop_task, cancel_async_message, side_question, rewind_files, set_cwd, reload_plugins, reload_skills, reload_output_styles, mcp_message, mcp_status, mcp_toggle, mcp_reconnect, mcp_set_servers, mcp_authenticate, mcp_clear_auth, mcp_read_resource, hook_callback, elicitation, remote_control, set_proactivity_level, set_prompt_suggestions_paused, submit_feedback, claude_authenticate, plus many `ui_*` / chrome / bridge ones. An embedded doc says error replies may carry `error_code` (`unsupported_request`, `unavailable_on_connection`, …); treat unknown codes as absent.
- Not tested: shapes of every subtype except the four above.

### 5. Two processes `--resume` on one session — verified
Two concurrent `--resume <id>` processes, one message each ("alpha", "bravo"). — `r2/conc_a.jsonl`, `r2/conc_b.jsonl`, `r2/transcript_after_concurrent.jsonl`
- No lock, no refusal, no warning: both ran, both exit 0, both report the same `session_id`.
- Both appended to the same `<id>.jsonl`. Records interleave (bravo user, then alpha user, then the two assistants), but every line is valid JSON — no torn lines at this size.
- It **forks**: both user records have the same `parentUuid` (the old leaf), so the file holds two branches.
- A third `--resume` followed only the last-written branch: asked to list the words, it answered only "alpha" (`r2/conc_third.jsonl`). The other branch silently drops out of context.
- Takeaway: the client must own the "one process per session" rule itself.

### 6. Hooks / settings isolation — verified
Project `.claude/settings.json` with a SessionStart command hook (appends to a file) and `allow: ["Bash(touch p4.txt)"]`; user settings have plugins with their own SessionStart hooks. Prompt: run `touch p4.txt`. — `r2/hooks_*.jsonl`

| flags | project hook ran | `hook_started` events | auth / turn |
|---|---|---|---|
| (default) | yes | 3 | OK |
| `--setting-sources project` | yes | 1 | OK, no user plugins/MCP in init |
| `--setting-sources user` | no | 2 | OK |
| `--setting-sources ''` | no | 0 | OK |
| `--bare` | no | 0 | **fails**: result `"Not logged in · Please run /login"`, cost 0 |

- `--setting-sources` does not affect OAuth login (apiKeySource `none`, subscription auth works). `--setting-sources ''` is the clean "no hooks, no plugins" mode that keeps auth.
- `--bare` reads only `ANTHROPIC_API_KEY` or `apiKeyHelper` via `--settings` (per `--help`); with OAuth only, it cannot run.
- Odd: in every mode a `can_use_tool` still came for `touch p4.txt`, even with the project allow rule loaded (project hook did run). Cause unknown; maybe project allow rules need the trust dialog that `-p` skips. Not investigated.

### Still unknown
- Late or duplicate answers to a cancelled `can_use_tool`.
- Shapes of hook_callback, mcp_message, elicitation and the other untested subtypes.
- Why the project `settings.json` allow rule did not skip the prompt.
- Larger concurrent writes (torn lines possible beyond pipe-atomic size?).
