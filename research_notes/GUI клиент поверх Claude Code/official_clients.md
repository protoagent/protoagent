# Official Claude Code clients: Agent SDKs (Python, TypeScript) and the VS Code extension

Sources used: the locally installed TS SDK bundle `@anthropic-ai/claude-agent-sdk@0.3.169` (`~/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs`, `sdk.d.ts`), the local CLI `claude 2.1.332`, the Python SDK source on GitHub (main, fetched 2026-11-27), and the VS Code docs page. The VS Code extension is **not installed locally** (no `~/.vscode*/extensions/anthropic.claude-code-*`), so its bundle was not grepped.

## How the SDKs spawn the CLI and run the protocol

### Takeaway
Both SDKs spawn `claude --output-format stream-json --verbose --input-format stream-json` plus option flags. Both set `CLAUDE_CODE_ENTRYPOINT` (`sdk-ts` / `sdk-py`) and speak NDJSON over stdin/stdout. A `control_request`/`control_response` channel, keyed by `request_id`, carries initialize, interrupt, mode changes, permission prompts and hook callbacks. These are multiplexed with the ordinary message stream.

### Cited Findings
- TS base args are `["--output-format","stream-json","--verbose","--input-format","stream-json"]`. Options add `--thinking adaptive|disabled` / `--max-thinking-tokens`, `--effort`, `--max-turns`, `--max-budget-usd`, `--model`, `--agent`, `--betas`, `--json-schema`, `--fallback-model`, `--include-hook-events`, `--include-partial-messages`, `--add-dir`, `--plugin-dir`, `--fork-session`, `--resume-session-at <uuid>`, `--continue`, `--resume <id>`, `--allowedTools`, `--disallowedTools` and `--debug-file`. Extra settings are passed as `--<key> <val>` — [local sdk.mjs 0.3.169](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- TS env: `CLAUDE_CODE_ENTRYPOINT="sdk-ts"` unless already set, `CLAUDE_AGENT_SDK_VERSION="0.3.169"`, and `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING="true"` when checkpointing is enabled. `NODE_OPTIONS` is deleted. `DEBUG=1` is set only if `DEBUG_CLAUDE_AGENT_SDK` is set; otherwise `DEBUG` is removed — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- Python: base cmd `[cli, "--output-format","stream-json","--verbose"]`, with `--input-format stream-json` always appended. Env `CLAUDE_CODE_ENTRYPOINT="sdk-py"`, which `options.env` can override. `MINIMUM_CLAUDE_CODE_VERSION = "2.0.0"` is checked on the init message and only warns when the version is too old — [subprocess_cli.py](https://raw.githubusercontent.com/anthropics/claude-agent-sdk-python/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py)
- Large lines (Python): `_DEFAULT_MAX_BUFFER_SIZE = 1024*1024`. Chunks are buffered until a newline, then split into lines. Lines not starting with `{` are skipped and malformed JSON raises. The limit applies to complete and partial lines — [subprocess_cli.py](https://raw.githubusercontent.com/anthropics/claude-agent-sdk-python/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py)
- Stderr (Python) is piped only when the caller registers a stderr callback. Callback exceptions are logged and do not stop line processing — [subprocess_cli.py](https://raw.githubusercontent.com/anthropics/claude-agent-sdk-python/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py)
- Shutdown (Python): close stdin, then wait up to 5 s ("The subprocess needs time to flush its session file after receiving EOF on stdin"), then SIGTERM, then SIGKILL. A non-zero exit raises `ProcessError("Command failed with exit code N")`, and later writes then fail — [subprocess_cli.py](https://raw.githubusercontent.com/anthropics/claude-agent-sdk-python/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py)
- Shutdown (TS): an `exit` handler SIGTERMs every child that is still alive (on Windows it ends stdin instead). Errors read "Claude Code process exited with code N" / "terminated by signal S". Writes made before spawn completes are queued in `pendingWrites` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- Read loop (TS):
  - `control_response` is routed to `pendingControlResponses[response.request_id]`.
  - `control_request` goes to a handler.
  - `control_cancel_request` aborts the in-flight handler's AbortController by `request_id`.
  - `keep_alive` and `transcript_mirror` are consumed.
  - Everything else is yielded as an SDK message.

  Outgoing requests use `request_id = Math.random().toString(36).substring(2,15)`. Replies are `{"type":"control_response","response":{"subtype":"success"|"error","request_id","response"|"error"}}` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- The initialize handshake is `{subtype:"initialize", hooks:{Event:[{matcher, hookCallbackIds:["hook_0",...], timeout}]}, sdkMcpServers, jsonSchema, systemPrompt, appendSystemPrompt, planModeInstructions, ..., supportedDialogKinds}` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- Other control subtypes sent by the SDK: `interrupt`, `set_permission_mode {mode}`, `set_model`, `set_max_thinking_tokens`, `apply_flag_settings`, `get_settings`, `rewind_files {user_message_id, dry_run}`, `cancel_async_message {message_uuid}`, `seed_read_state {path, mtime}`, `message_rated`. Subtypes received from the CLI: `can_use_tool`, `hook_callback {callback_id,input,tool_use_id}`, `mcp_message {server_name,...}`, `request_user_dialog` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)

### Inferences
- A Rust daemon can reproduce the SDK exactly:
  - spawn with the base flags and env `CLAUDE_CODE_ENTRYPOINT=sdk-<name>`;
  - send `initialize` first;
  - keep a `HashMap<request_id, oneshot>`;
  - answer CLI-originated requests with success or error, never dropping one;
  - close stdin and give the process about 5 s before SIGTERM, so the session JSONL is flushed (crash-only resume depends on that).
- A per-line cap of about 1 MB is too small for big tool results/images in practice (Python makes it configurable). A daemon should use a larger or unbounded line buffer.

### Gaps
- The Python SDK's `query.py` control loop was not read line by line. Its subtypes are assumed to match TS (same CLI), but this was not verified.
- The TS SDK in 0.3.x may also use the bundled native binary (`extractFromBunfs`). The exact binary-resolution order was not traced.

## canUseTool, hooks and permission modes

### Takeaway
`canUseTool` is implemented as `--permission-prompt-tool stdio`. The CLI then sends `can_use_tool` control requests, and the client answers with a `PermissionResult`. Hooks are registered by callback ID in `initialize` and invoked through `hook_callback`. The mode is a CLI flag/setting, changeable live through `set_permission_mode`.

### Cited Findings
- When `canUseTool` is set, TS pushes `--permission-prompt-tool stdio`. It throws if it is combined with `permissionPromptToolName`, which instead passes an MCP tool name — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- A `can_use_tool` request carries `tool_name`, `input`, `permission_suggestions`, `blocked_path`, `decision_reason`, `title`, `display_name`, `description`, `tool_use_id` and `agent_id`. The handler gets an AbortSignal that is cancelled by `control_cancel_request` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- `PermissionResult` = `{behavior:'allow', updatedInput?, updatedPermissions?: PermissionUpdate[], toolUseID?}` | `{behavior:'deny', message, interrupt?, toolUseID?}` — [local sdk.d.ts](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.d.ts)
- `PermissionMode = 'default' | 'acceptEdits' | 'bypassPermissions' | 'plan' | 'dontAsk' | 'auto'` (in 0.3.169, `dontAsk` and `auto` exist in addition to the four classic modes) — [local sdk.d.ts](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.d.ts)
- A `PermissionRequest` hook can return the same allow/deny decision shape — [local sdk.d.ts](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.d.ts)

### Inferences
- The GUI permission prompt maps one-to-one to a `can_use_tool` request:
  - "Allow once" = allow;
  - "Always allow" = allow plus `updatedPermissions` echoed back from `permission_suggestions`;
  - "Deny, tell Claude instead" = deny with a message;
  - "Stop" = deny with `interrupt:true`.
- Allow with `updatedInput` is how VS Code's "edit the proposed content before accepting" can work.

### Gaps
- The `PermissionUpdate` variants were not enumerated here (see `sdk.d.ts`).

## VS Code extension

### Takeaway
It is a graphical webview panel that bundles its own CLI. Edits are shown as a native side-by-side diff with accept/reject (per hunk since v2.1.275). It has a mode picker, plan mode as a commentable Markdown document, hover-to-rewind/fork, and a history browser. Whether it drives the CLI through the SDK/stream-json could not be confirmed from the bundle.

### Cited Findings
- "The extension bundles its own copy of the CLI for the chat panel". `claudeProcessWrapper` gives the executable used to launch the Claude process. Sessions started by `claude -p` or the Agent SDK appear in its session list — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- Manual mode: "a side-by-side comparison of the original and proposed changes, then asks for permission. You can accept, reject, or tell Claude what to do instead". You can edit the proposal before accepting, and Claude is told about the edit.
  - Per-change Accept/Reject needs v2.1.275+.
  - Diffs over 100 changes open without per-change buttons.
  - There are "Accept/Reject Change at Cursor" commands.

  — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- Modes in the UI are Auto (classifier), Manual (=`default`), Plan and Edit automatically. Bypass appears only with `allowDangerouslySkipPermissions`. The `initialPermissionMode` setting is read from user settings only — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- Plan mode: "describes what it will do and waits for approval". The plan opens as a Markdown doc with inline comments. `/plan` exists since v2.1.280, and plan mode is restored on resume — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- Rewind (hover on a message) offers "Fork conversation from here", "Rewind code to here" (keeps history) and "Fork conversation and rewind code". There is also a `/fork` command — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- History: a searchable list with Local and Web tabs, AI-generated titles, rename/archive, and auto-archive after 14 days idle. After a reload, a conversation reopens if it was active within the last 10 minutes. Opening a session that is live in another process shows an "Open here anyway" notice — [VS Code docs](https://code.claude.com/docs/en/vs-code)
- Feed UX:
  - "Focus view" collapses tool calls, results and thinking into expandable rows.
  - A context indicator appears past `contextUsageThreshold` (default 50%).
  - Queued messages show "Message queued.".
  - The agent map shows subagents and background tasks.
  - `escapeStopsClaude` lets Esc interrupt mid-turn.

  — [VS Code docs](https://code.claude.com/docs/en/vs-code)

### Inferences
- Patterns to copy for the headless feed:
  - collapsible tool rows by default;
  - Edit/Write diffs gated by the permission prompt, shown before the edit is applied (this comes from `can_use_tool` input, not from a post-hoc result);
  - per-message rewind/fork actions;
  - a stop button wired to `interrupt`;
  - a queued-message indicator.

### Gaps
- The extension bundle could not be inspected (not installed). It is unconfirmed whether it uses `@anthropic-ai/claude-agent-sdk`, how it renders MultiEdit, and how partial streaming is displayed (the docs say only that screen readers announce a reply once, when it is complete).

## Session resume/fork and history reload

### Takeaway
Resume is `--resume <id>` or `--continue`. A fork is `--fork-session`, optionally truncated with `--resume-session-at <message uuid>`. File rewind is the `rewind_files` control request, which needs checkpointing enabled. History for the UI is rebuilt from the transcript JSONL by following `parentUuid` links.

### Cited Findings
- Flags: `--continue`, `--resume <id>`, `--fork-session`, `--resume-session-at <uuid>` — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)
- `rewindFiles(userMessageId, {dryRun})` sends `rewind_files`. It "Requires file checkpointing to be enabled via the `enableFileCheckpointing` option" (env `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`) and returns canRewind, an error and change stats — [local sdk.d.ts](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.d.ts)
- `getSessionMessages(sessionId, {dir, limit, offset, includeSystemMessages})` "Parses the transcript, builds the conversation chain via parentUuid links, and returns user/assistant messages in chronological order". The SDK also exports `listSessions`, `getSessionInfo`, `forkSession`, `renameSession`, `tagSession`, `deleteSession`, `listSubagents` and `getSubagentMessages` — [local sdk.d.ts / sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.d.ts)
- `--include-partial-messages` (option `includePartialMessages`) enables partial stream events — [local sdk.mjs](file:///home/mike/.npm/_npx/e5076a3e94cfa48e/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs)

### Inferences
- To reload a headless session into the feed, follow the `parentUuid` chain in the JSONL; do not read the lines linearly, because rewinds and forks create branches. VS Code's "Rewind code to here" maps to `rewind_files` with the user message UUID, and "Fork from here" maps to `--resume <id> --fork-session --resume-session-at <uuid>`.

### Gaps
- It was not checked whether `rewind_files` works without `--enable-file-checkpointing` for sessions not started by the SDK.

## VS Code extension bundle (verified)

Source: Marketplace `latest/vspackage` (gzip -> VSIX), downloaded 2026-11-27, read with grep only.
Version **2.1.332** (`extension/package.json`); the bundled Agent SDK reports
`CLAUDE_AGENT_SDK_VERSION="0.3.332"`. Marketplace served the **win32-x64** build
(`resources/native-binary/claude.exe`); per-platform VSIXs exist. Files: `extension/extension.js`
(host, 3.3 MB minified), `extension/webview/index.js` (React webview, 1.8 MB).

**Transport: the Agent SDK, bundled in `extension.js`, spawning the native CLI.**
- Binary lookup: `resources/native-binary/{claude,claude.exe}` (`asAbsolutePath(join("resources","native-binary",n))`).
- SDK argv: `["--output-format","stream-json","--verbose","--input-format","stream-json"]`, plus
  `--permission-prompt-tool=stdio` when `canUseTool` is set, `--include-partial-messages`,
  `--include-hook-events`, `--resume`, `--continue`, `--add-dir`, `--thinking=adaptive|disabled`, `--fallback-model`.
- Env: the extension preset contains `CLAUDE_CODE_ENTRYPOINT:"claude-vscode"` (with
  `MCP_CONNECTION_NONBLOCKING:"true"`, `CLAUDE_CODE_HOST_READS_NO_BASH_EDIT_DIFF:"1"`,
  `CLAUDE_CODE_EAGER_FLUSH:"1"`, `CLAUDE_CODE_EMIT_STARTUP_TIMING:"1"`); the SDK only falls back to
  `"sdk-ts"` `if(!u.CLAUDE_CODE_ENTRYPOINT)`.

**Control protocol.**
- `can_use_tool` -> `this.canUseTool(tool_name, input, {signal, suggestions: permission_suggestions, ...})`,
  the host forwards to the webview as `{type:"tool_permission_request", toolName, inputs, suggestions}`
  and gets back `tool_permission_response`.
- Webview result shapes: allow = `{behavior:"allow", updatedInput, updatedPermissions[, approvalSurface:"host_dialog"]}`,
  deny = `{behavior:"deny", message, interrupt}`.
- `updatedPermissions` = the CLI's `permission_suggestions` passed back (`addRules` with
  `rules:[{toolName, ruleContent}]`, `setMode` with `mode`). "Yes, save" re-sends them with a `destination`;
  if any `addRules` exists, `setMode` suggestions are dropped. The host filters them: `setMode` must be in
  the allowed mode list, bypass needs `allowDangerouslySkipPermissions`, and `addRules` become `[]` under
  `allowManagedPermissionRulesOnly`. Labels: "Yes" / "No", plan mode: "Yes, and auto-accept" /
  "Yes, and use auto mode" / "No, keep planning"; durations "for this session" / "for N days".
- `interrupt`: `{subtype:"interrupt", cancel_queued?:true}`, answers `still_queued` / `cancelled`.
- `set_permission_mode`: `{subtype:"set_permission_mode", mode, answers_bypass_switch_back}`, modes
  `default, acceptEdits, auto, plan, ...`.
- Other subtypes seen (~80): `initialize, set_model, set_max_thinking_tokens, rewind_files, get_context_usage,
  mcp_status/mcp_toggle/mcp_reconnect/mcp_set_servers, stop_task, get_task_output, rename_session,
  generate_session_title, side_question, reload_plugins/skills, get_settings/update_settings,
  list_permission_rules, export_conversation, request_user_dialog`, `ui_*` (remote UI), cloud-session calls.

**Diffs: native `vscode.diff` on a virtual document.**
- Providers: `registerFileSystemProvider` (two schemes) + `registerTextDocumentContentProvider`.
  The proposed content goes in via `n.createFile(o,s)`, then
  `executeCommand("vscode.diff", left, proposedUri, title, {preserveFocus:true, viewColumn})`.
- Outcome = race: tab closed -> `DIFF_REJECTED`; accept action -> `FILE_SAVED` with the edited buffer
  (`h.current()`); with `files.autoSave=off`, saving the doc -> `FILE_SAVED`. A dead session aborts it and closes the tab.
- The user's edits flow back as **updatedInput**: the webview maps tool -> editable field
  `{Write:"content", Edit:"new_string", NotebookEdit:"new_source", ExitPlanMode:"plan"}` (`tB`) and
  rewrites `updatedInput` through `KB(field, updatedInput, original inputs)` before `tool_permission_response`.
  The diff button only shows for Edit/Write with `file_path` (and not in `IS_FULL_EDITOR`). No MultiEdit
  path appears in that map.

**Webview / history.**
- Partial messages: the webview reducer handles `stream_event` deltas (`content_block_start/delta`,
  `thinking_delta` with `estimated_tokens`) into `currentMessage`. Not checked: whether every session passes `includePartialMessages`.
- History: reads `~/.claude/projects` (`CLAUDE_CONFIG_DIR` or `~/.claude`, + `"projects"`) and scans
  `*.jsonl` for a matching `cwd` / `relocatedCwd`, i.e. the CLI's own transcript files; resume goes through `--resume`.
- Tool-call collapse: not identified in the minified webview (a grep for `collapsed` only finds React internals).
