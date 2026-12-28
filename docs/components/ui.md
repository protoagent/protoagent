# Component: `ui` — Native Dashboard (iced)

Milestone: M3 (dashboard) / M4 (terminal) / M6 (fleet-rail, planned)
Dependencies: iced 0.14 (wgpu, canvas, advanced, tokio), alacritty_terminal, swash
(terminal glyph rasterization), arboard (clipboard), rfd (folder dialog on macOS), crossbeam-channel,
tokio, core, protocol, sys (links, notifications); folder dialog on Linux — `zenity`

## Purpose

**Pipeline Studio models (`pipeline-parallel-studio`):** pure helpers in `crates/ui/src/pipeline_studio.rs`
provide creation presets (`QuickFix`, `FullShip`, `ParallelAuditAndFix`, `Blank`), step entity pills
(`Client`, `Model`, `Role`, `Skill`, `Broken`), step edits written back into the TOML (`StepDraft`,
`apply_draft`), and merged parallel-audit findings with consensus filtering, triage, and the step that
fixes them (`fix_target`). `pipeline_view::NodeView` carries optional `parallel`, `model`,
`verdict_label`, `stale`, `sandbox`, and `cost` metadata rendered compactly in
`components/pipeline.rs`; `pipeline_view::layout` places the nodes, stacking a `parallel` group in one
column. The inspector's draft and its preflight diagnostics live in `RunsUi`, filled when a step is
picked or saved, never in `view()`.

Warp-level native window: no DOM, GPU rendering, keyboard-first. One process
per window (isolation 4.5.1) — a UI crash does not affect sessions.

UI fetches projects, assignments, artifacts, profiles, and roles from the daemon (`projects` / `project`), not
from files; reloads them when `projects_gen` advances in the watch stream (protocol.md), see
fleet.md, stage 2. Each node (`nodes.json`) has its own `NodeView` in `App.nodes` and its own daemon over an
SSH tunnel; a node failure dims only its cards.
Session branches and GitHub status are also computed by the daemon using its own `git` and token: branches in
`project`, PRs/issues via a `github` request once per Tick (`app/gh.rs`), Merge and CI log via `github_pr` /
`github_merge` / `github_ci_log` (`app/prs.rs`); see fleet.md, stage 3. UI has no GitHub client of its own and
no file fallbacks (removed in stage 4): when the daemon is unreachable, views keep the last response
and show "daemon unreachable".

## Layout

```
┌───────────────────────────────────────────────────────────┐
│ header: logo · palette (Ctrl+P) · [+ Terminal] · [Add project] · ↻ UI · ⚙ · ● daemon │
├──────────┬────────────────────────────────┬───────────────┤
│ rail     │ center:                         │ inspector:    │
│ nodes    │  home: project cards            │  artifacts    │
│ projects │  project: session table +       │  resources    │
│ sessions │    agent conversation history   │  activity     │
│          │  terminals: tabs × splits       │               │
└──────────┴────────────────────────────────┴───────────────┘
```

- Screens: `Screen { Home, Project(ProjectKey), Terminal, Prs(ProjectKey, SessionKey),
  Node(NodeId), Run(ProjectKey, run_id) }`; project tabs —
  `ProjectTab { Sessions, Roles, Pipelines, History }` (clicking `Config` opens the
  `:config:<path>` workspace tool tab; `Settings` opens the `:settings` workspace tool tab);
  terminal tabs and panes — in
  `Workspace` (`workspace.rs`, `pane_grid`): one session in at most one pane;
  closing a pane = detach, agent keeps running in the daemon.
- Rail and inspector collapse (Ctrl+B / Ctrl+I), width is mouse-draggable; sessions in the
  rail can be reordered by dragging.
- Window state (screen, tabs, layout, widths, order, density, scale) —
  `~/.protoagent/ui.json`, restored at startup (ensure for every tab).
- Themes via tokens (`theme.rs`): dark palette, compact/comfortable densities,
  UI scale (default 1.15, in settings).

## Model (iced Elm Architecture)

`main.rs`: `Screen`, `Msg`, `App`, `update`/`view`/`subscription`. `App::handle`
dispatches `Msg` to domain handlers in `app/*.rs`: `daemon` (Tick, session list,
daemon start/restart), `view` (panels, density, inspector tabs), `keys` (input: action keys
from `keys_table`, the rest goes to terminal), `nav` (Home/project/folder), `sessions`
(creation, conversation adopt/fork, stop/restart/pin/delete, budget), `term`
(output/input/copy), `panes` (tabs, splits, focus), `palette`, `modal`, `window`
(clipboard, URL, UI restart, screenshots), `gh` (GitHub status from node, `Gh`), `prs` (PR
screen, `PrsUi`), `roles` (roles tab, editor, R2 entity pills, and hook `--settings` toggles), `config` (`App::configs: HashMap<ProjectKey, ConfigUi>` / `ConfigMsg` in `app/config.rs`, per-project `:config:<path>` workspace tool tab rendered by `views/project/config.rs::panel`: 5-category sidebar, expandable multi-file skill bundles, `Open folder`, template creation, write-only `.env.proto` integrations, `SessionMsg::RunEntity` launch on the default agent, and a `Node config (~) →` footer link to the node's `Agents` tab; shared row builders in `views/config_rows.rs`), `runs` (Pipelines tab, entity pills/card, and run screen, `RunsUi`), `fleet` (nodes: polling, node screen with `Overview` · `Agents` tabs where `Agents` uses Variant C2 client-first sidebar + `components::seg` filter via `views/fleet/agents.rs` and `Request::NodeConfig`, add — with Name field — and remove dialogs,
`FleetUi`), `layout`, `drag` (rail drag-and-drop), `subscription`, `ui_state` (`ui.json`).
Queue and peek — `handle_queue` in `views/queue.rs`.

Grouped state slices — own struct and own `Msg`:

| State | Message | Handler |
|---|---|---|
| `App.prefs: persist::Prefs` (settings, top-level keys of `ui.json`) | `Msg::Pref(PrefMsg)` | `Prefs::update` — sees only `Prefs`; `App::update` writes `ui.json` right after |
| `App.drag: RailDrag` (rail drag and hover; project order — `project_order`; session order is held by the node (`assignment_order`), `App::order` is a copy until its response) | `Msg::Drag(DragMsg)` | `App::handle_drag` (`app/drag.rs`) |

Similarly grouped: `Layout`, `PrsUi`, `RolesUi`, `QueueUi`, `RunsUi`, `FleetUi`; nodes and
projects are addressed via typed keys `NodeId` / `ProjectKey` / `SessionKey` (`ids.rs`), and UI communicates
with any node's daemon only through `daemon.rs` (`Daemon::for_node`).

Pipelines: project Pipelines tab (sidebar and detail pane, each with its own scroll; task composer
`views/run/task.rs` + `app/runs/task.rs`, its `/` and `@` completion shared with the feed composer in
`views/prompt.rs`; Step Inspector), run screen (step graph, step panel, spend, findings, approve/reject/replay/… actions; `pipeline_view.rs`, `views/run.rs`, `components/pipeline.rs`); `untrusted`
response on start — command confirmation dialog. Model and requests — pipeline.md.

Notifications (`notify.rs`): session exited/failed, finished a turn, or started waiting for the user
(`waiting_since` from daemon); sent via `protoagent_sys::notify`.

- IO — via `Task::perform` and worker threads; only ready `Msg` values enter the UI thread.
  No blocking calls in update/view.
- Session list is pushed by the daemon (`watch` stream, reconnect after 1.5s). Tick — every 2s when focused and
  every 30s when unfocused (adaptive subscription timer): GitHub, inspector tail, peek; projects (`data::load_home`) — on `projects_gen`
  bump, plus a fallback reload every 15 ticks when focused (`app/daemon.rs`);
  a reachable daemon without `projects_gen` — every Tick; an unreachable node is not polled (its watch
  sends the generation on reconnect), and the watch stream emits "node unreachable" once per failure.
- Each open terminal has its own worker thread (`termworker.rs`): attach, output parsing
  off the UI thread, input/resize to PTY, reconnect by cursor (see terminal.md). Worker is a `Phase`
  state machine: `Attach` → `Stream` → (`Backoff` → `Attach`) / `Exited` (waits for key) /
  `Gone` (session deleted — pane closes) / `Done` (subscription closed); each phase
  returns the next, `worker_loop` dispatches them.
- Daemon on an older build: `core::client::daemon::connect_fresh`; restart — via header button.

## Command Palette

- List `Item {section, label, msg}` is built from state (`app/palette.rs`).
- Search — substring match in label or section (fuzzy — not implemented).
- Sections: Nodes, Attention (failed/oom — first, restart), Screens, Actions (new terminal,
  add project, sync, copy id, pin, restart daemon), Sessions, Earlier (agent conversations
  in folder without assignment → adopt), View.

## Folder Dialog and Links

Linux: `zenity --file-selection --directory` in `spawn_blocking` — does not block UI. Missing
zenity — error in events. macOS: NSOpenPanel via `rfd` (macos.md). Links —
`protoagent_sys::open_url` (`xdg-open` / `open`).

## Style/Font

- Bundled JetBrains Mono Regular/Bold/Italic (include_bytes), also the default font.
- Color/spacing tokens — `theme.rs`.
- Empty states and status dots — as in the prototype.

## Performance

- Terminal is rendered by its own GPU widget (see terminal-render.md); a hidden pane does not
  wake the UI.
- Project data — via `projects_gen` (see above); statuses — via daemon push.
- Profiler: `PROTOAGENT_UI_PROF=1`; input trace: `PROTOAGENT_UI_DEBUG=1`;
  window screenshot: `PROTOAGENT_UI_SHOT` (writes PPM), pre-shot state — `PROTOAGENT_UI_SHOT_DO`
  (list in `app/window.rs`).
- Screenshot regression: `scripts/ui-shots.sh [--out DIR] [--compare PREV_DIR]` — fixture
  (two projects, fake agent sessions `[detect] kind = "none"`) in a temporary
  `PROTOAGENT_HOME`, ~15 screens as PNG (`ui-shots/` by default, untracked); `--compare`
  prints which screens differ and by how many pixels (mask: "daemon · N MB" in the top
  bar), exit code 1 on diffs. On Linux the window renders inside a private
  `gnome-shell --headless` (requires `gnome-shell`, `dbus-run-session`), leaving the desktop untouched;
  on macOS — in the current session. Requires `python3`.

## Tests

- Unit (`main.rs`): palette, toggles and tabs, Home/Project/Terminal navigation, modals,
  Apply budget to project layer; hotkey table (`app/keys.rs`); tab layout
  (`workspace.rs`); ui.json (`data.rs`).
- Terminal: input, sync output, selection, mouse, atlas, boxdraw (`termw*`).
- A large unit-test module lives next to its file as `<name>_tests.rs`
  (`#[cfg(test)] #[path = "<name>_tests.rs"] mod tests;`), as `workspace_tests.rs` does.
  `main.rs` tests: `main_tests.rs` + `main_tests/` (`tests` — handlers, `view_bench`, `snapshots` +
  `snapshots/` by screen: `terminal`, `screens`, `files`, `remote`).
- `tests/pure_modules.rs`: modules whose doc promises "no iced" (`model`, `pipeline_view`,
  `files_model`, `views/adapt`), do not use iced; add any new such module to the `PURE` list.
- Manual M3 acceptance: full cycle without console (see PLAN).
