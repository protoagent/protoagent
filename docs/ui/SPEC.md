# protoagent UI — Specification and Screens

Version: 1.3 (2026-11-07: verified against code)
Basis: `docs/PLAN.md` §3.9 (Warp+ dashboard), `docs/components/ui.md`, `fleet.md`.
Look and rules: `docs/ui/SYSTEM.md` (B4 design system), mockups `docs/ui/mockup/b4.html`,
`fleet.html`, `pipeline.html` (`docs/ui/mockup/README.md`).

Decisions (2026-10-24, discussion):
- Scope: full §3.9 vision **without fleet**; fleet (M6) is only a reserved slot
  in the shell (the "Nodes" section in the rail). (Implemented later: fleet, see 4.8.)
- Mockup format: HTML prototype as a spec artifact (the product itself uses zero HTML).
  (The initial prototype was replaced by the B4 mockups in `docs/ui/mockup/`.)
- Terminal area v1: **one terminal per screen**, return to table; splits are in the backlog.
  (Implemented later: tabs × splits via `pane_grid`, see 4.3.)
- Must-have v1: command palette, artifacts (chips), resources/budgets, global summary on Home.

Decisions v1.1 (2026-10-24, prototype iteration):
- **UI language is English** (both in the mockups and in the product). Russian is for internal documentation only.
- **Creation = straight to terminal.** There is no "New task" button anymore: press
  "New terminal" → pick an agent → terminal opens → type the prompt directly in the agent's TUI.
- **Two session kinds**: role-based (assignment — a named wrapper, as in PLAN §3.2)
  and **ad-hoc** — without a role, for arbitrary queries; the name is generated automatically
  (`<agent>-xxxx`: `claude-xxxx`, `shell-xxxx`), and a role can be assigned later ("Pin as role").
- **Default General project**: always exists, not bound to a project directory
  (workdir `~`), holds "out-of-project" ad-hoc sessions.

---

## 1. Design Principles

| Principle | UI Implication |
|---|---|
| Zero HTML/DOM | iced/wgpu, GPU rendering, 60 fps on output stream |
| Keyboard-first | every action is keyboard-accessible; `Ctrl+P` palette is the primary navigation |
| Zero entry ceremony | a question starts with a terminal; name/role are optional and added later |
| Failure is an event, not a crash | failed/oom-killed/runaway — badge + single recovery button |
| Empty states teach | every screen hints at the next step |
| Tokens, not hardcoding | `theme.rs` palette (background `#050505`, green `#b4fa72`, red `#ff8272`, blue `#19aad8`), compact/comfortable densities, JetBrains Mono font (bundled) |
| Isolation (§4.5) | UI process is disposable; sessions live in the daemon; lossless reconnect |

## 2. Session Model (v1.1)

| | Assignment (role) | Ad-hoc session |
|---|---|---|
| Name | user-provided, unique per directory | auto `<agent>-xxxx`: `claude-xxxx`, `shell-xxxx`, renamed on pin |
| Storage | `<project>/.protoagent/assignments/<id>.json` | same schema; `adhoc: true` marker |
| Project | bound to project directory | usually General (`~`), can also be in a project |
| When created | deliberate task | "just ask", formalized retroactively |
| Pin | — | "Pin as role" → name + role, session id preserved |

- **General** is the default pseudo-project: always exists, first card
  (star + `default` badge), path `~`; assignments live in `~/.protoagent/assignments/`
  (same assignments schema — reuse the entire mechanism without exceptions).
- Opening any session = idempotent `ensure` (resume with the same session id).

## 3. Shell

```
┌────────────────────────────────────────────────────────────────────┐
│ header: p protoagent · [⌕ Search] · ◯2 waiting ◆1 error · [+ New session] · ↻ · ⚙ · daemon
├────────┬──────────────────────────────────────────────┬────────────┤
│ rail   │ center: Today | Project | Terminal | Run |   │ inspector  │
│ (nodes)│         PR | Node                            │ artifacts  │
│projects│                                              │ resources  │
│sessions│                                              │ activity   │
└────────┴──────────────────────────────────────────────┴────────────┘
```

Screens — `Screen` in `crates/ui/src/main.rs`.

- **Header** (`views/header.rs`): logo (click → Today); search/palette field (`Ctrl+P`); attention counter
  `◯ N waiting ◆ N error ■ N ready` (needs-me, `SYSTEM.md` §5), click → queue;
  `+ New session` (agent, terminal opens immediately); `↻` — restart UI; `⚙` — settings;
  daemon status (`Start` if stopped; `Restart (sessions resume)` on an older build).
  Clicking the daemon status (with fleet — clicking "N of M nodes") opens the halt popover: how many sessions
  are running and `Stop all sessions`, and when all nodes are stopped — "All sessions stopped" and
  `Resume work` (the command goes to all reachable nodes). Halt is a per-node mode: with fleet, the
  popover lists a block per node after `Open nodes` in rail order — name,
  `Sessions allowed` / `Sessions blocked` badge, its own `Stop` / `Resume` button, and a line
  `N running · 10 claude · 2 shell` (`App::node_load`); an unreachable node shows `unreachable` with no
  button. Header status is `N of M nodes · K stopped` or `· all stopped`. While all are stopped,
  status is `□ daemon · all stopped`, `+ New session` is hidden, banner `All sessions stopped ·
  Resume work`; while some are stopped — banner `Sessions blocked on <node>` with `Resume work`
  for that node only.
- **Rail** (collapsible): project → sessions tree with StateMark, project badge is the
  needs-me count. Settings → "Hide projects without sessions in the rail" hides empty projects
  (the open project and pinned ones stay). With fleet, the top level is nodes (`docs/ui/FLEET-DESIGN.md`); without remote nodes
  there is no node level.
- **Inspector** on the right: context of the selected session; visible on the Sessions tab, toggled in terminal via `Ctrl+I`.
- Rail and inspector widths are mouse-resizable; window layout is saved to `~/.protoagent/ui.json`.
- No status bar: hotkeys are in the `?` cheatsheet and settings.
- Daemon unavailable: banner "Daemon is not running — [Start daemon]" above content.

## 4. Screens

### 4.1 Today (Home)
Replaced Launchpad (`docs/ui/REDESIGN.md`, decision 3), `views/home.rs`.
- **Needs you** — needs-me across all projects: sessions and runs (gate, pause).
- **Pull requests for you** — PRs of sessions waiting on me (CI failing first).
- **Projects** — General (★ `default`, workdir `~`) and projects: state counters, `Open`;
  trash icon (on a project with no live sessions, not General) — "Remove project?" modal: the project leaves
  the node's recents, folder and data stay intact; `Add project` (and `+` in rail, and `Ctrl ⇧ N` / `Cmd ⇧ N`) — two-step `Projects` dialog (project list + `Open folder…` via system folder picker + new folder creation step with optional `git init`). A folder without `.protoagent/` → initialization modal.
- Empty states: "No sessions yet" / "All clear".

### 4.2 Project
Header: breadcrumb, name, path. Tabs (`ProjectTab`): **Sessions · Roles · Pipelines · Config · History**.
- **Sessions**: launch bar (agent + launch options: model, effort, claude permissions,
  per-session git worktree, RAM limit, extra args — `LaunchOpts`, `persist.rs`) → `Start` →
  session created and opened, prompt typed in TUI. Table is SessionRow standard
  (`SYSTEM.md` §4): state, "why", CPU · RAM, state actions + `⋯` (Pin, Stop,
  Restart, delete with confirmation). A pipeline run is a run row with the current step's session
  indented below it. Below the table — Recent (agent conversations without an assignment →
  `Open` / `Fork`), `All history` goes to the History tab.
- **Roles**: project roles, `+ New role`, role editor (launch options, skill/command/agent token
  pills, and project hook `--settings` toggles). Role rows display clickable R2 category-tinted
  entity pills (skills, hooks, model, effort, worktree) and red missing-reference diagnostics.
- **Pipelines** (`views/run.rs`): master-detail. Sidebar (250px, own scroll): `+ New`, search, and a
  row per pipeline — name, step count, mark of its last run, or `invalid TOML` with the error mark.
  Detail: `Edit TOML`, clickable entity cross-links for resolved roles/skills/hooks, the task composer,
  the graph, list of runs, commands, and a `Project entities` card linking to `Config` and
  individual files; `+ New` shows the Create panel there. A click on a step opens the Step
  Inspector: client, model (free text and catalog chips), timeout, on fail, verdict, sandbox,
  parallel group, and join; `Save` writes the changed fields into the TOML, `Revert` drops them.
  A file changed on disk since the step was picked is not overwritten: the error says to pick it again.
  Empty — "No pipelines yet" beside the sidebar.
  Task composer (`views/run/task.rs`, `app/runs/task.rs`): a full-width `--raised` card with a
  multiline editor, 2 lines (48px) at rest, growing with the text to 10 lines and scrolling after
  that. `/skill` and `@file` are highlighted as in the feed and open the same popover
  (`views/prompt.rs`; ↑ ↓, Tab / Enter — pick, Esc — close), which floats over the graph: `/` lists
  the project's skills and commands plus the user's `.claude/` ones, `@` the project's files, asked
  from its node on each new mention. Toolbar: `/ Skills` and `@ Files` type the character at the
  cursor, `From file…` opens the system file picker (in `.protoagent/changes/` when it exists) and
  loads a UTF-8 file of this machine up to 256 KB; text already typed stays, the file goes in at the
  cursor, a blank line apart from text on the same line. `Run` or Ctrl Enter (`start_run`) starts when the task is not blank; plain Enter is a new line.
- **Config** (`views/project/config.rs`, `app/config.rs`): clicking the `Config` tab in the Project
  bar (or `Open Config` in Pipelines) opens a per-project `:config:<path>` `Workspace` tool tab
  with independent state (`App::configs`). 2-column layout with a `204px` category sidebar
  (`Instructions`, `Skills & Commands`, `Hooks`, `Settings & MCP`, `Integrations`) and
  project-scoped entries only, with a `Node config (~) →` footer link jumping to the node screen's
  `Agents` tab (where installed CLI clients and user-level `~` configs live). Skills expand inline
  as multi-file bundles (`SKILL.md`, `scripts/*`, `references/*`, assets) with per-file `Open`
  (`EditorMsg::OpenOn`, hides the Explorer sidebar, opens Markdown in `Preview` with a `frontmatter`
  metadata card, an `Edit` button switching to `Source` with immediate focus, and a `← Config`
  return button in the tab strip), `Open folder` (`FilesMsg::OpenAt`, shows the Explorer sidebar),
  template creation (`Request::WriteFile`, opens editable), and a `Run` button launching a session
  on the default agent in the current project with the linked role/skill attached. `Integrations`
  lists Linear and custom `.env.proto` keys with write-only masked `Set` / `Rotate` / `Clear` via
  `Request::SetProjectSecret`.
- **History**: closed sessions and agent conversations in the folder → `Open` (resume) / `Fork`; trash icon (`ICON_TRASH`) with confirmation (for a closed session — same as Delete session; for a conversation — deletes it from agent storage: Claude transcript, opencode archive; live conversations have no button).
- Live: statuses pushed by daemon; files (assignments, artifacts) — polled.
- Budget: `Set limits` → inspector Resources → proposal modal → project profile
  (`agents.d/budget-<agent>.toml`).
- runaway: inline "Kill / Continue" prompt — planned (no runaway detection yet).

### 4.3 Run (pipeline run screen)
Mockup `docs/ui/mockup/pipeline.html`, code `views/run.rs`, `components/pipeline.rs`,
`pipeline_view.rs`, `app/runs.rs`.
- Opens inline inside the project's `Pipelines` tab (`RunsUi::open_run`), keeping the project
  header and tab strip visible above the run screen without opening a separate workspace tab.
- Breadcrumb `Pipelines / <pipeline>`, run metadata with the spend (`$1.23 of $5.00`), `Pause` /
  `Abort`.
- Graph: one column per step (agent, command, gate); the members of a `parallel` group are stacked in
  a dashed frame `parallel: <group>` where the edges fork and join; back-edges as arcs below the
  tallest column, current step highlighted; a finished step shows its time and cost; state-colored border only when the step is waiting on me. No animation (`SYSTEM.md` §9).
- Current step panel: gate — `Approve` / `Reject…` and handoff; failed step — `Retry` /
  `Skip` / `Open terminal` and output tail; paused — `Resume`; terminal state — "Run finished / aborted /
  failed". Alongside — step history.
- A picked step of a run that is paused or over: `Replay from here`.
- Merged findings: filter chips, `Dismiss`, `path:line` opens the file at that line in the run's
  worktree, `Fix selected` replays the run from the fixing step with the shown findings as feedback;
  disabled, with the reason, while the run cannot replay.
- The same block opens as a card from the queue (run peek).

### 4.4 Terminal (embedded; tab groups, like VS Code editor groups)
- The window is split into groups (`pane_grid`), each with its own tab strip; one session is in one
  tab. Shown tab — terminal background and top line (bright in the active group); a session's colour
  tag tints its tab across main, split, and detached group windows (16% over `CANVAS` when inactive,
  matching the rail; 24% over `TERM_BG` when active, keeping the 2px top accent line and bright text;
  `pane_head` stays neutral; tool tabs stay untinted). ✕ on each
  tab (and middle mouse button) — close tab = detach, agent keeps running; last tab closes the group.
  Layout is restored on startup, including remote node tabs (node is stored in `ui.json`);
  legacy `ui.json` (one tab per session) merges into the first tab's group.
- Clicking a session (rail, table) — preview, like in VS Code: temporary tab in the active group with
  muted italic name, replaced by the next click. The tab stays open when typed into, on
  double-click (on tab or rail row), on drag, and on explicit open (palette,
  row menu → Open). Right-click on tab: Keep open, Close others, Close all, and colour tag picker
  for session tabs.
- An open session is marked in the rail with its group number (ordered left-to-right, top-to-bottom);
  currently shown sessions are highlighted regardless of colour tag (focused pane with a `--fg` left pill,
  `--fg-3` border, semibold title, and filled group number; other shown panes with a `--fg-3` left pill,
  `--decor` border, and lifted group number; hidden background tabs with a muted outlined group number).
- Dragging a tab inside its strip reorders tabs in real time as the cursor crosses neighbor
  midpoints (variable-width hysteresis prevents oscillation; the dragged tab lifts visually).
  Dragging a tab over another group's strip (or dragging a rail row onto a strip) splices a live
  preview tab so neighbors shift aside before drop, without prematurely closing a single-tab source
  group. Dragging near the edges of an overflowing strip auto-scrolls it smoothly. Pressing `Escape`
  cancels a tab drag and restores its original position and preview state.
- Groups have square corners, tab strip starts at the group edge. Tab names shrink so the strip
  fits; when even narrow tabs don't fit, the strip scrolls smoothly per pixel (wheel tick — 40 px,
  touchpad — native delta), keeping the active tab visible; edge overlays show hidden counts
  `‹N` / `N›` (click → adjacent hidden tab).
- While dragging a session outside a tab strip (e.g. over pane drop zones), a pill under the cursor
  shows its state and name.
- Layout (palette, Layout section): presets "single group", "2 / 3 columns", "2 rows", "grid
  2×2" rearrange groups without touching terminals (excess groups merge into the last one, missing ones
  pull tabs from the fullest group); "even group sizes"; "Focus group N"; "Move tab to group N / a
  new group" — also in the tab context menu.
- Any input into a pane (keystrokes, paste, draft, and strip replies) keeps its preview tab open.
- A group can be moved to a separate OS window: "Move group to a new window" in the tab menu and
  palette. Such a window holds only its own groups (tabs, splits, intra-window drag, layout
  commands); window title — name of the shown session. Window focus routes keys to its group. A window
  whose last tab is closed closes itself; closing the window returns its tabs to the main window
  (agents keep running). Group numbers in the rail span across all windows. Dragging tabs between
  windows is not supported (iced). On restart, group windows reopen with their groups.
- A collapsed project in the rail shows in its header the group numbers where its sessions are open.
- An inactive tab whose session is waiting for the user has a top line in the waiting color (taking
  priority over the session's colour tag); the hidden tab counter uses the same color if any hidden
  tab is waiting.
- Explicit session open — tab in the active group; side-by-side — drag-and-drop onto a group edge, or ⇧+click: new group on the right (a session from another group moves there with its
  terminal). Group tabs cycle with `Ctrl+Tab`; a single group can hold sessions from different nodes.
- A tab (or session from the rail) can be dropped onto a group: center — as a tab in it, edge —
  new group on that side; the drop target is highlighted. A group left with no
  tabs closes; dropping outside zones cancels.
- Pane header — SessionRow header (`SYSTEM.md` §4), connection status
  (`reconnecting…`, etc.), `⋯` menu: Pin as role (ad-hoc only), Restart (resume),
  Copy session id, splits, Close pane. Remote session — node pill; tunnel drop —
  overlay card on top of frozen output, input paused.
- Widget: alacritty_terminal grid, GPU rendering (`docs/components/terminal-render.md`),
  truecolor, 10K scrollback, mouse selection, mouse in TUI (SGR), Ctrl+click on links;
  input → PTY; resize → PTY.
- Reconnect (§3.5 PLAN): ensure → screen snapshot from daemon → `tail_end` → SIGWINCH ping-pong.
  A crashed session does not restart on terminal open: only explicit Restart.

### 4.5 Inspector (right panel)
Header — selected session (SessionRow header). When a session has a summary (`core::summary`:
one or two sentences from Claude Haiku over the Activity feed), it replaces the header, up to 4 lines
(`SYSTEM.md` §4). Summaries are generated by the node daemon for quiet sessions in open projects while
"Session summaries" is enabled in settings (default on, ~$0.003 per summary). Tabs:
- **Artifacts**: PRs (GitHub-style rows, `SYSTEM.md` §1a), Linear issues, links, and files
  as rows with site icon or extension (`SYSTEM.md` § 4, Row); filter by kind; click →
  `protoagent_sys::open_url` (Linux/macOS).
- **Resources**: CPU, RAM (process tree RSS), processes, totals, limits, and `Set limits…`.
  oom counter and approaching-limit indicator — planned.
- **Activity** (`views/inspector/activity.rs`): agent transcript (`core::activity`,
  `activity` request to node daemon, polled on tick while the tab is open). Currently renders everything
  the transcript provides; what to keep will be decided by the owner after dogfooding. Top to bottom:
  - "While you were away" — latest Claude `system/away_summary` (with line wrapping);
  - "Total time" — sum of turns (`system/turn_duration`), broken down into commands, waiting on me,
    model and tool time (`cost-state`; model time sums parallel calls and may
    exceed total), messages sent while the agent was busy (`queue-operation`);
  - "Cost" — cost and tokens (input with cache share, output), per model; current context
    (last call input) and model; permission mode (`⚠` for `bypassPermissions`);
  - "Asked, failed, shipped" — questions to me with answer and wait time, failed commands, user stops
    (Esc), guardrail rejections (`permissionDecision: reject`), PRs from `gh` and `pr-link`;
  - "Changed N files" — `+N −N`, including edits via Bash (`bashEditDiff`; more than 10 files
    in one command is a branch switch or merge, skipped);
  - "Subagents" — from their own transcripts and `.meta.json`: description, type, files, commands,
    duration or `running`;
  - "Skills and sources" — invoked skills and WebFetch pages;
  - "Turns" — turns, newest first: prompt (`›` human, `/` command, `⟲` background task),
    time, duration and output tokens, edits, questions, PRs, subagents, longest
    command (≥ 10 s), the rest as counters, first line of response. File reads are not shown
    individually. Failed command — neutral ✗ and 600 (color is reserved for states, `SYSTEM.md` §1).
- Crashed session: error block with output tail and Restart.

### 4.6 Session PRs (`Ctrl+Shift+P`)
`views/prs.rs`: header "N Open / N Merged", search, PR rows; actions Merge (with
confirmation) / Review / Send log / Open (`REDESIGN.md`, decision 1).

### 4.7 Queue and peek
Queue (`Ctrl+Shift+Q`, click on header counter) — needs-me list (`views/queue.rs`);
`Ctrl+Shift+J/K` — next / previous item with peek. Session peek: question and options /
tail and Restart / PR. Run peek: current step panel (4.3), `Enter` — Run screen.

### 4.8 Node (fleet, M6)
`views/fleet/node.rs`, `docs/ui/FLEET-DESIGN.md`: node screen — state, `Sessions allowed` /
`Sessions blocked` badge and `Stop sessions` / `Resume work` button for this node, facts (sessions by
agent, latency, version, token), gauges if the node reports them, its projects and sessions; add / remove node
and new session on node dialogs.

### 4.9 Command Palette (`Ctrl+P`)
- Action list `Item {section, label, msg}`, search — substring match in label/section.
- Sections (`app/palette.rs`): Attention (first if there are crashed sessions), Screens,
  Sessions, Earlier (agent conversations without an assignment → adopt), Actions, Nodes (with fleet), View.
- Controls: arrows/Enter/Esc.

### 4.10 Modals and Settings
Modals: Pin as role, delete confirmation, project initialization, budget proposal,
launch options, session move.
- **Move to…** (session `⋯`, when there is more than one node; node selection via chips and project via list, `docs/components/fleet.md`): paragraph explaining
  what moves (conversation; worktree branch, dirty state via WIP commit; without a worktree, code stays on the
  node), local clone field — found by `origin` or empty, Move disabled without a path and plan.
  After Move, the dialog shows steps Stop and pack → Copy (MB) → Start here; Hide closes it,
  the move continues in the background. Done — new session opens here, original moves to History;
  error — inline line in dialog (if closed — in event log). Settings (`⚙`, `Ctrl+,`) opens as a
  `:settings` `Workspace` tool tab (ephemeral across restarts, closed via tab `×` or `Esc`) with
  General pages (UI scale, terminal font, density, confirm before deleting a session, desktop
  notifications, session summaries, headless pipeline steps (experimental, off by default,
  `components/pipeline.md` §3.5), etc.) and Keyboard shortcuts.

### 4.11 Keys
Source of truth — `crates/ui/src/keys_table.rs` (linux and macOS presets, customizable);
groups — `SYSTEM.md` §8, implementation — `docs/components/keys.md`.

### 4.12 Attention: Planned
Planned, not implemented — `docs/components/orchestration.md` §7:
- needs-me as a `NeedItem` object from the daemon across all projects on the node (currently runs are visible
  only for loaded projects) — §7.1;
- notifications for run gates and pauses (currently only for session transitions), ordering,
  and gate timeout — §7.2;
- "while you were away" screen (`protoagent report`) — §7.3;
- the palette's Attention section does not see run gates and pauses (only crashed sessions).

## 5. Flows

- **A. Just ask** (primary): `Ctrl+T` (or `+ New session`) →
  terminal open → type query in TUI → response. Zero forms.
- **B. Question became a task**: ad-hoc session → `Pin as role` → name →
  becomes a role-assignment in `assignments/`, session id preserved; role with session
  settings appears on the Roles tab.
- **B2. Role**: Roles tab → `+ New role` (launch options prefilled from current) →
  Save & start. Re-starting opens the role's live session. Each project has its own role search.
- **C. Return**: Today / rail → click session → attach to live session with full history.
- **D. Waiting on me**: header counter / `Ctrl+Shift+J` → peek → answer, Restart, or PR action;
  run gate → Approve / Reject.
- **E. Pipeline**: Pipelines → task → `Run` → Run screen; gate and pause arrive in needs-me.
- **F. Agent failure**: error → error block + "Restart (resume)". oom-killed — planned.
- **G. Runaway** (planned): inline "Kill / Continue" prompt.
- **H. UI crash**: sessions don't notice; reopening = attach.

## 6. Non-Goals v1
Code editor, web/mobile client, assignment templates.
(Implemented later, previously listed here: desktop notifications — `crates/ui/src/notify.rs`;
per-session git worktree — `worktree` launch option.)

## 7. UI Acceptance Criteria (extends PLAN M3/M4)
1. Full PLAN §8 cycle without console (in the new model: `Ctrl+T` → question → answer).
2. Ctrl+P finds any action in ≤3 keystrokes.
3. PR link from agent appears in inspector and table row in ≤5 s (poll loop).
4. (planned: daemon does not report oom-killed yet) oom-killed → one button → session resumes with the same agent session id.
5. Limit proposal applies in one click and lands in the project profile.
6. Daemon drop/restart in terminal → "Start daemon" banner → recovery without losing history.
7. Ad-hoc session pins into a role-assignment without losing session id or history.
