# UI mockups

Open in a browser; each file is self-contained (Google Fonts only).

- `b2.html` — a past stage (variant B2, approved before B4): project → sessions tree rail with
  through-going hotkeys, five session states, cross-project attention queue, peek-and-reply,
  PR stack summary (10 / 47 PRs), reviewer sessions, roles tab with an editor, launch settings.
- `b4.html` — **the strict system, implemented** in `crates/ui` (after the second audit): every value is a token,
  hue means state only, one SessionRow (compact / standard / header) and one Row, one attention
  set (needs_me) behind the header, rail badges, queue, Ctrl ⇧ J/K and peek, Today home,
  StateBlock for empty / loading / error, keymap-rendered hints and a `?` sheet. Rules:
  `docs/ui/SYSTEM.md`. The strip switches screens, overlays and system states.
- `fleet.html` — fleet (M6) on B4, implemented: node → project → session rail, node screen with
  machine gauges, add-node dialog over ssh, a remote session and a dropped tunnel, node actions,
  new session on a node. Decisions and open questions: `docs/ui/FLEET-DESIGN.md`.
- `pipeline.html` — pipeline run graph on B4, implemented (`docs/components/pipeline.md`): steps in
  one row (agent `C`, run `$`, gate `?`), loop-backs as arcs below, the current step leads (raised,
  static running bar; the frame takes the hue only when it needs me), one panel for what the step
  needs, history beside it. Strip: running loop, gate, paused after failures, done, the pipeline
  preview on the Pipelines tab, a run as one row in the sessions table. No motion: the graph
  redraws only when the run changes (`SYSTEM.md` § 9).
- `b3.html` — a past stage: B2 after the UX audit of 2026-10-28: text never dimmer than 4.5:1
  (`--fg-3` #8b8d98, 12px floor), state = colour + shape (wait ◯, ready ■, error ◆), neutral
  selection and focus, error inspector with last output and Restart, actions on every PR
  state and on the PR screen, errors in the header, Ctrl ⇧ J everywhere, one PR vocabulary,
  no inspector on the terminal / PR screens, CPU as share of the machine, number + unit
  memory limit.
- `current.html` — calque of the UI as of 2026-10-27, for comparison.
- `research.html` — survey of 15 agent-supervision products and the design-system choice
  (Radix slate + status scales, Geist + JetBrains Mono).
