# Component: `terminal` — Embedded Terminal (iced Widget)

Milestone: M4. Most complex component — this is where the "Warp feel" lives.
Dependencies: alacritty_terminal (VT parser + grid), iced 0.14 (`shader` widget on wgpu +
canvas overlay), swash (glyph rasterization to atlas), arboard; input — xterm sequences

Code: `crates/ui/src/termw.rs` (facade), `termw/shared.rs` (`TermShared`, output feeding), `termw/widget.rs` (widget, mouse/selection/links), `termw/metrics.rs` (font and cell size),
`termw/frame.rs` (snapshot of visible cells and styled lines for a frame), `termw/gpu.rs`
(renderer; in `termw/gpu/`: `encode.rs`, atlas `atlas.rs`, shader `pipeline.rs`), `termw/boxdraw.rs` (box/block drawing), `termw/input.rs` (keys),
`termworker.rs` (pane thread).

## Purpose

Embed a real terminal (opencode/claude — full-screen TUIs with alternate
screen, mouse, truecolor) inside the application window. Requirements: 60fps under
output streams, clean redraw after reconnect, faithful input.

## Architecture: Three Data Flows

```
daemon attach-stream ──► pane worker (thread): pump → TermShared.feed (in 128KB chunks)
                         │  alacritty Processor → Term — grid mutation off the UI thread
                         ▼
                  coalescing: Msg::TermOutput at most every 8ms; hidden pane — no message
                         │
                         ▼
              iced view(): gpu::Grid (shader) draws the grid; canvas on top — input,
              Ctrl-hover link, scrollbar
```

Rendering — GPU: glyph atlas, instanced rendering of backgrounds, decorations, glyphs, and cursor;
borders, blocks, and powerline — procedural based on cell size. Implementation details, decisions, and
benchmarks — [`terminal-render.md`](terminal-render.md).

Synchronized output (DEC 2026): BSU…ESU applied atomically; without ESU — displayed after a
150ms deadline (`SyncTimer`, worker waits for it too).

## Redraw and Reconnect (Fixing Garbled Layout)

1. attach (cursor 0) → daemon sends initial `Size` (after `Gap`, if any), then the screen
   snapshot (`daemon/screen.rs`: modes, history, cells, cursor — as escape sequences) → `feed`,
   so the client grid resizes before parsing wrapped lines and relative cursor moves
2. `tail_end` → **SIGWINCH ping-pong**: resize(cols, rows-1) → 120ms → resize(cols, rows)
   → TUI redraws for the current size (deferred until the pane gains focus with matching PTY
   geometry when `TailEnd` arrives unfocused or non-owning)
3. next — live stream. Disconnect → reconnect after 1.5s with cursor (catch-up tail); `Gap`
   (fell behind / log rotated) → `TermShared` is recreated, snapshot arrives
4. agent exited → `stopped` shows quiet `Resume` button (`"Resume session (or press any key)"`
   tooltip) and typing any key resumes (`ensure` → resume); `failed` shows `Read-only` + primary
   `Restart`; session deleted → pane closes automatically

## Input

- Keyboard: iced key event → xterm sequence (`termw/input.rs`: Ctrl-letters,
  arrows, F-keys, Shift+Tab; DECCKM — `app_cursor_keys`) → `TermCmd::Input` → PTY.
  Paste — with bracketed paste if enabled by the TUI.
- Files and images (clipboard pixels, copied files, and dragged images or files outside the
  local project / on remote nodes) are copied immediately off the UI thread so the source can be
  deleted right away, and reported in status/event notices with filename and byte size: in
  headless feeds they show an in-flight `Uploading …` chip, settle into a removable attachment
  chip (inline base64 for agents with `headless_images` and supported image formats, or an owned
  copy in the session node's private paste directory), and render as attachment chips in sent
  user bubbles across live stream and log replay; in PTY panes they are saved/uploaded to the
  session node's private paste directory and the copied path is pasted (both local and remote).
  Only local non-image files already inside the session's project keep in-place `@rel/path` /
  path references.
- Mouse: if TUI enabled mouse mode — events in SGR/X10 (`mouse_report`); Shift — bypass
  and select locally. Wheel: TUI with mouse → forwarded to it; alternate screen without mouse (less/man) →
  arrow keys; otherwise — local scrollback. Fractional wheel and trackpad deltas accumulate across
  events (`scroll::ScrollAccum`) instead of rounding small steps to zero; the Settings wheel speed
  scales wheel notches directly and trackpad speed proportionally to the `10`-line baseline.
  Ctrl/Cmd + wheel zooms the focused tab or window (accumulating trackpad pixel travel).
- Mouse selection (double/triple click — word/line) is immediately copied to clipboard
  (`TermWidgetMsg::Selected`); Ctrl+Shift+C/V — copy/paste; Ctrl+click — open
  link (OSC 8 and inline URLs).
- Focus: clicking a pane makes it active; `Ctrl-Shift` and `Alt`+arrows stay with
  the application (hotkeys `app/keys.rs`), everything else goes to PTY (`Ctrl-]` too; detach via it is only
  in CLI `attach`; in the window, close pane = Ctrl+W / Ctrl+Shift+W (Cmd+W on macOS)).
- Cursor: shape per DECSCUSR, blinking — while window is focused and there was recent input.
- IME — not implemented (planned).

## Resize

- `fit` to widget area size → cols/rows by cell metrics. While focused, `term.resize` +
  `pending_pty` push the new size on the next worker cycle (no separate debounce). While
  unfocused, `fit` records `want` and keeps the grid at the PTY's size (`deferred_resize`), so
  incoming output parses accurately and `reclaim()` stays valid until focus or input. Tiny
  intermediate sizes (< 240×120) are ignored — avoids truncating history.

## Scrollback

- Local alacritty grid history: `SCROLLBACK` = 10K lines; populated from daemon
  snapshot on attach. Full history — in the daemon log (`protoagent log`); deeper
  on-demand loading (M6 cursor) — planned.

## Performance Budget

| Metric | Target |
|---|---|
| Stream parsing | 100 MB/s per core (alacritty vte — known figure) |
| Frame under output stream | < 8ms (atlas: glyph rasterized once, frame = instance re-upload) |
| Keystroke→echo latency | < 30ms visual (first chunk after idle — immediate) |
| Widget memory | < 50 MB at 200×50 + 10K scrollback |

Phase benchmarks — in `terminal-render.md` §9. Profiler: `PROTOAGENT_UI_PROF=1`.

## Tests

- Unit: keys → bytes, app-cursor and paste (`termw/input.rs`); sync output, links
  (including wrapped), selection, mouse reports, 256-palette (`termw.rs`); GPU frame —
  backgrounds/glyphs/underline/cursor (`termw/gpu/tests.rs`); boxdraw masks.
- Daemon screen snapshot → replay (`daemon/screen.rs`).
- Perf test (500MB output from a `yes`-like agent) — not automated.
- Manual M4 acceptance: opencode/claude full cycle (PLAN DoD).

## Headless Session Feed

The headless session pane (`App::shows_feed`: `Assignment.headless` and `AgentCaps::headless` — Claude
and `agy`; each has its own parsing dialect in `core::feed`, for agy — `feed/agy.rs`) renders
`views/feed.rs` instead of the grid. Bytes arrive via the same worker; `TermShared::feed` (own mutex, parsing does not hold the grid lock) builds
`core::feed::Feed` from complete lines starting with `{` via `core::feed::Stream` (same parser as in
the daemon; `reset` clears it along with the grid). While the session type is unknown, both the feed and the grid are fed;
afterwards `TermShared::feed_view` keeps only what the pane displays. Raw keystrokes do not go into such a pane
(`handle_key`): input is a bottom bar, Enter sends a single-line NDJSON message via
`TermCmd::Send`. Unlike `Input` keys, the message is not lost: the worker holds it in
`outbox` until a live attach accepts it. If the agent has exited, the message wakes the session, and after
`failed` it waits for Restart. An unreachable node or connection drop does not discard it either. Question card: Allow (`updatedInput` as is), Always (plus
CLI `permission_suggestions` unchanged, caption under buttons explains what will be saved), Deny (if the input
bar has text — "Deny, tell Claude": text is sent to Claude as denial `message`), Stop (denial with
`interrupt:true`, turn is interrupted) — all via `Request::AnswerPermission`. Edit before Allow: Edit
(`new_string`), Write (`content`), NotebookEdit (`new_source`), ExitPlanMode (`plan`). AskUserQuestion — "Claude asks" card: options as buttons (`TermScreen::picks`,
with `multiSelect` click toggles), Answer appears once an answer is selected for every question, and sends
`allow` with `updatedInput.answers` (question text → label, multiple comma-separated; shape from `sdk-tools.d.ts`). An answered or cancelled question — one quiet line.
The last 200 items are rendered (view is rebuilt every frame). When opening the pane, UI requests
`Attach { feed: true }`, and the daemon sends a headless session a single snapshot line of its feed
(`core::feed::SNAPSHOT`, last 2000 items) and an incomplete line instead of raw log;
an old daemon sends log tail up to 16 MB (`HEADLESS_TAIL`), and the feed is built from it. Clicking an answer
hides the buttons until the daemon responds (`TermScreen::answered`), failure restores them. While a turn is running or
waiting for an answer, Stop sits next to Send (`interrupt` via `Request::Control`). Above the input bar — model and permission mode (dropdowns: models from the
`initialize` response on first open, selection sends `set_model` / `set_permission_mode` via
`Request::Control`) and context usage from the last `result` (`Feed::context`).
The response is printed as it generates (`--include-partial-messages`: `text_delta` accumulates in
`Feed::partial` until the complete message; subagent streams are not shown). A sent message
is marked "queued" until the CLI echoes it back (`TermScreen::queued`; the echo arrives when the
agent picks up the message, not upon receipt).
Edit/MultiEdit diff is line-based (`core::feed::line_diff`: common prefix and suffix, middle by LCS;
unchanged lines are gray). An Edit/Write question has Edit: the proposed text (`new_string` /
`content`) can be edited in the card editor (`TermScreen::editing`) and sent in `updatedInput` instead of
the original; editing is not offered for MultiEdit.
A user message has Fork: a new session (`SessionMsg::ForkAt`, source agent, mode, and launch config)
with conversation up to and including this message (`NewAssignment::fork_at` →
`--resume-session-at`); the source continues running. And Undo files: `rewind_files` with `dry_run` reports which files
will revert (+/−), Restore reverts them to the state before the message (`TermScreen::rewind`); the conversation
is not rolled back. The daemon launches headless Claude with `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`.
A succeeded tool call is collapsed into a single line,
running and failed ones are expanded; click toggles (`TermScreen::toggled`).
