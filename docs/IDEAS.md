# Ideas Backlog

Unscheduled ideas collected for future design and evaluation. Items here are not committed roadmap
entries; before implementing any item, verify it against [`ARCHITECTURE.md`](ARCHITECTURE.md),
[`PLAN.md`](PLAN.md), and the relevant component doc.

## Source: MyXterm 0.1.5 review (December 2026)

Reference: [MyXterm 0.1.5 on linux.org.ru](https://www.linux.org.ru/news/opensource/18445470)

### Tier 1 — High ROI, low risk

1. **Linux `aarch64` headless node builds (`protoagent-node`)**
   - **Where:** `.github/workflows/release.yml`
   - **Idea:** Add `aarch64-unknown-linux-gnu` release artifacts containing only `protoagent` and
     `protoagentd` (no UI / Wayland / `xkbcommon` dependencies) for ARM64 servers (Graviton, Ampere,
     Raspberry Pi).
   - **Notes:** No Rust code changes required; cross-compile or use an `ubuntu-24.04-arm` runner.
     Also consider publishing `SHA256SUMS` alongside release artifacts if not already present.

2. **Multiline paste preview & edit in PTY**
   - **Where:** `crates/ui` (alongside `src/app/term/clipboard.rs` and `src/app/term/`)
   - **Idea:** Intercept multiline pastes (`\n`) into PTY terminals (not the headless feed composer,
     which already has a multiline input field) and show a compact preview/edit modal before sending
     to the session.
   - **Why:** Prevents accidental immediate execution of pasted commands or scripts in shell
     sessions and CLI agents. Self-contained in `crates/ui` with no `protocol` or `daemon` changes.

3. **UI scaling (100–200%)**
   - **Where:** `crates/ui` (`ui.json` via `src/persist.rs`, iced `scale_factor`)
   - **Idea:** Expose a configurable UI scale setting (100–200%) using iced's native
     `scale_factor`, persisted in `ui.json` with `#[serde(default)]` for backwards compatibility.
   - **Why:** Pure UI change; avoids OS-specific hacks (`ARCH-03`).

### Tier 2 — Larger design, high value

4. **Node environment tags (`lab` / `stg` / `prod`)**
   - **Where:** `crates/core/src/client/nodes.rs` (`Node`), `crates/ui`
   - **Idea:** Add an optional `#[serde(default, skip_serializing_if = "String::is_empty")]` (or
     enum with `#[serde(default)]`) environment/tier field to `Node` (`nodes.json` v2-compatible,
     matching existing `label` and `icon` fields).
   - **Use cases:**
     - Visual badge / tint on nodes and tabs so operators can immediately distinguish environments.
     - Safety guards on top of `trust.rs`: require explicit confirmation before spawning automated
       pipelines/agents or enabling shared input on `prod` nodes.

5. **Smarter SSH tunnel reconnect**
   - **Where:** `crates/core/src/client/tunnel.rs`
   - **Idea:** Extend the existing `Supervisor` (which already has exponential backoff,
     `ACTIVITY_FRESH_MS`, and batch-mode error classification) with:
     - Laptop sleep/wake detection (e.g., comparing `Instant` vs. `SystemTime` delta or tick gaps)
       to avoid reconnect storms immediately after resume.
     - A global and/or per-host concurrency cap on simultaneous reconnect attempts when many nodes
       disconnect at once.
     - Single-probe leader behavior on mass disconnect to avoid thundering herds.
   - **Notes:** Use pure synchronous primitives (`std::sync`), no `tokio` (`ARCH-02`).

6. **Shared input across split panes**
   - **Where:** `crates/ui` (`Workspace` / `TermWorker` / `Daemon::for_node`)
   - **Idea:** Pure UI fan-out sending input to multiple selected terminal panes simultaneously (for
     example, running the same prompt or command across several agents or nodes).
   - **Safety rails:**
     - Explicit opt-in toggle button (never implicit).
     - Clear `Receiving` / `Not receiving` indicator badge on every pane.
     - Exclude `prod` nodes (once item #4 exists) by default; require explicit confirmation to add
       them.

### Already covered / out of scope

- **Remote file conflict detection on save:** Already covered by `stat_file` (`mtime_ms`) in
  `crates/daemon/src/fs.rs` and disk-conflict handling in `crates/ui/src/app/files/editor/disk.rs`.
- **MCP SSH command-execution bridge:** Secondary for `protoagent` because we orchestrate CLI
  agents directly via `protoagent` CLI, `ctl.sock`, and pipelines rather than acting as an SSH
  proxy for external agents.
- **Legacy SSH algorithms, Telnet/COM/RDP/VNC, SFTP panel:** Outside project scope; remote nodes
  rely on system `ssh`, `~/.ssh/config`, and `protoagentd` over a unix socket.

## Source: AI coding agent orchestrators survey (December 2026)

References: Conductor (`conductor.build`), Agentastic, Superset (Paradev), Emdash, Opcode, T3 Code,
Nimbalyst/Crystal, Vibe Kanban, cmux, amux, Moshi, Composio Agent Orchestrator, Gas Town, Codex app,
Claude Desktop.

### Tier 1 — High ROI, low risk

7. **Worktree setup & teardown hooks** *(Conductor, Agentastic)*
   - **Where:** `crates/core/src/profiles.rs` (or project config), `crates/daemon/src/manager/`
   - **Idea:** Project-level `setup` and `teardown` scripts executed automatically when creating or
     removing a `--worktree` assignment (copy `.env`, link dependencies, initialize local DB, safe
     cleanup on archive/merge).
   - **Notes:** Reuse `crates/core/src/pipeline/trust.rs` so untrusted repo scripts require explicit
     confirmation.

8. **Dynamic port allocation per worktree** *(Agentastic, worktree orchestrators)*
   - **Where:** `crates/daemon/src/manager/spawn.rs`
   - **Idea:** Assign a deterministic port offset per active worktree/assignment and expose it via
     env vars (e.g., `PA_PORT_OFFSET`, `PORT`, `VITE_PORT`) so parallel agents can run dev servers
     and integration tests without `EADDRINUSE` collisions.

9. **One-click IDE handoff for a worktree** *(Superset)*
   - **Where:** `crates/ui` (session/files chrome, settings)
   - **Idea:** Action to open an assignment's working directory or worktree directly in a configured
     external editor (`code`, `cursor`, `zed`, JetBrains CLI). Self-contained in `crates/ui`.

10. **Visual attention rings & stall alerts** *(cmux, amux)*
    - **Where:** `crates/ui` (`views/terminal`, `views/rail`), `crates/daemon/src/turn.rs` +
      `watchdog.rs`
    - **Idea:** State-colored pane border/ring (waiting for input/permission, finished, error) plus
      watchdog stall/loop detection alerting when a busy session makes no progress or repeats errors.

11. **MCP server manager in Config tab** *(Opcode)*
    - **Where:** `crates/core/src/project_config.rs`, `crates/ui/src/views/project/config`
    - **Idea:** Extend the existing `Config` tab (alongside skill bundles and `.env.proto`) with a
      visual view of configured MCP servers per agent family (status, enable/disable toggle, quick
      config edit).

### Tier 2 — Larger design, high value

12. **Turn-by-turn Git checkpoints & rollback** *(Conductor)*
    - **Where:** `crates/daemon/src/turn.rs`, `crates/daemon/src/fs.rs`, `crates/ui`
      (Activity / Feed / Diff)
    - **Idea:** Automatically snapshot the working tree into private Git refs
      (`refs/protoagent/checkpoints/...`) before each agent turn so users can inspect per-turn diffs
      and roll back a single bad turn without polluting branch history.

13. **Inline local diff comments → send back to agent** *(Vibe Kanban, Conductor, Plannotator)*
    - **Where:** `crates/ui/src/components/diff`, `crates/ui/src/app/files/diff`,
      `crates/ui/src/app/term/`
    - **Idea:** Select lines in the local Git diff viewer, leave inline review comments, and send
      them as a structured feedback prompt directly into the active session (PTY or headless feed)
      before opening a PR.

14. **Token, cost & rate-limit analytics + budget guardrails** *(Opcode, amux, Moshi)*
    - **Where:** `crates/core/src/activity/`, `crates/core/src/stats.rs`,
      `crates/daemon/src/watchdog.rs`, `crates/ui`
    - **Idea:** Aggregate token usage and estimated cost from transcripts/feeds per session,
      assignment, PR, and project; surface subscription rate-limit status and optional token/cost
      stop guardrails complementing OS `cgroups`/`prlimit` budgets.

15. **Ticket-to-Agent dispatch & optional Kanban view** *(Vibe Kanban, Emdash, Nimbalyst)*
    - **Where:** `crates/core/src/github/`, `crates/core/src/linear.rs`, `crates/ui/src/views/`
    - **Idea:** Spawn a worktree assignment pre-seeded with issue context directly from a GitHub
      Issue or Linear card; optionally offer a Kanban view of assignments (`Backlog` / `Running` /
      `Waiting` / `Review` / `Done`).

16. **Scheduled automations (cron / recurring runs)** *(Codex app, Claude Desktop, Agentastic)*
    - **Where:** `crates/core/src/pipeline/`, `crates/daemon/src/pipelines.rs`,
      `crates/ui/src/views/queue/`
    - **Idea:** Cron/interval triggers for pipelines or standalone agent runs (e.g., nightly test
      triage, dependency audits) whose results land in the existing review queue.

17. **Automated CI failure & PR review reaction loop** *(Composio Agent Orchestrator)*
    - **Where:** `crates/core/src/github/`, `crates/daemon/src/pipelines.rs`
    - **Idea:** Opt-in watcher that feeds newly failed CI logs or actionable PR review comments from
      the GitHub poller back into the owning assignment's session or pipeline step.

18. **Cross-agent handoff within an assignment** *(T3 Code, Orkas)*
    - **Where:** `crates/core/src/backend/`, `crates/core/src/activity/summary.rs`,
      `crates/daemon/src/manager/`
    - **Idea:** Switch agent family mid-task (e.g., plan in Claude, implement or review in Codex) by
      generating a structured handoff summary and launching the target backend in the same worktree.

19. **Spotlight mode for worktrees** *(Conductor)*
    - **Where:** `crates/daemon/src/fs.rs`, `crates/ui`
    - **Idea:** Temporarily sync an isolated worktree's changes into the main repository checkout
      for testing legacy/heavy projects tied to a single fixed path, port, or local database, with
      clean revert afterward.

### Tier 3 — Exploratory / longer-term

20. **Web/PWA or mobile companion with push approvals** *(amux, Moshi, Conductor, T3 Code, cmux)*
    - **Where:** Thin remote client / bridge over `ctl.sock` (no daemon rewrite)
    - **Idea:** Remote monitor for long-running sessions (e.g., over Tailscale) with push
      notifications for permission prompts and turn completion, plus quick Allow/Deny and
      voice-to-prompt replies.

21. **Embedded localhost web preview** *(cmux, Vibe Kanban, Agentastic)*
    - **Where:** `crates/ui` (evaluate against native iced & binary-size constraints)
    - **Idea:** Side-by-side preview of a worktree's dev server, optionally with DOM element picking
      to attach UI context directly to an agent prompt.

### Already covered / planned

- **Inter-agent CLI & manager/worker orchestration** *(Crystl, Agentastic, Gas Town)*: Planned in
  [`components/agent-skill.md`](components/agent-skill.md) and
  [`components/orchestration.md`](components/orchestration.md).
- **Daemon-owned persistent sessions & remote SSH nodes** *(amux, Emdash, Superset)*: Already core
  to `protoagentd` and [`components/fleet.md`](components/fleet.md).
- **Structured headless feed & unified permission cards** *(Conductor, Vibe Kanban, cmux)*: Already
  implemented for Claude in `crates/core/src/feed.rs` and `crates/ui/src/views/feed/`.
- **Built-in PR viewer & Linear issue cards** *(Emdash, Conductor)*: Already implemented
  ([`components/pr-viewer.md`](components/pr-viewer.md), `crates/core/src/linear.rs`).

## Source: Ghostty Linux review (December 2026)

Reference: [Ghostty replaced every terminal I used on Linux (How-To Geek)](https://www.howtogeek.com/ghostty-replaced-every-terminal-i-used-on-linux/)
(see also [`research/ghostty-1.4-render.md`](research/ghostty-1.4-render.md) for renderer-specific
analysis).

### Tier 1 — High ROI, low risk

22. **Split pane zoom (`toggle_split_zoom`)**
    - **Where:** `crates/ui/src/workspace/`, `crates/ui/src/keys_table/action.rs`,
      `crates/ui/src/app/panes.rs`
    - **Idea:** Temporarily maximize the focused split pane to the full workspace area without
      destroying the split tree, and toggle back to the previous layout.

23. **Unfocused split dimming**
    - **Where:** `crates/ui/src/termw/gpu/pipeline.rs` (or `views/terminal.rs`),
      `crates/ui/src/persist.rs`
    - **Idea:** Optional subtle opacity/dimming on inactive split panes so the focused pane is
      obvious at a glance when 4–6 agents are split on screen.

24. **Terminal scrollback search**
    - **Where:** `crates/ui/src/termw/`, `crates/ui/src/views/terminal.rs`,
      `crates/ui/src/keys_table/action.rs`
    - **Idea:** In-pane text/regex search over `alacritty_terminal` scrollback with match
      highlights and Next/Prev navigation (currently `Action::Search` only opens the global
      palette).

25. **Configurable terminal font family and ANSI color palettes**
    - **Where:** `crates/ui/src/persist.rs`, `crates/ui/src/termw/metrics.rs`,
      `crates/ui/src/theme.rs`
    - **Idea:** Allow picking a system monospace font family (currently `term_font` only stores
      size) and built-in ANSI palette presets for the terminal area only, preserving the B4 app
      chrome.

### Tier 2 — Larger design, high value

26. **Shell integration / OSC 133 semantic prompt marks**
    - **Where:** `crates/ui/src/termw/`, `crates/daemon/src/turn.rs`
    - **Idea:** Track prompt/command/output boundaries (OSC 133) to enable jumping between commands
      in scrollback (`jump_to_prompt`), selecting a single command's output, and more accurate
      command-completion + exit-code signals in `shell` sessions.

27. **Separate user prefs/keys from ephemeral window state (`ui.json` split)**
    - **Where:** `crates/ui/src/persist.rs`, `docs/components/keys.md`
    - **Idea:** Split human-editable, dotfiles/git-friendly config (`prefs`/`keys`, with
      hot-reload) from frequently rewritten runtime UI state (window tabs, split ratios, recents)
      so manual edits are not overwritten while the UI runs.

28. **Built-in Terminal Inspector (dev/debug overlay)**
    - **Where:** `crates/ui/src/termw/` (gated behind a debug flag/action)
    - **Idea:** Live overlay inspecting VT modes (DEC/Kitty keyboard/mouse), grid metrics, escape
      sequences, and key-event encoding to speed up debugging agent TUI issues.

### Already covered / deferred

- **Core terminal stack & protocols:** GPU terminal rendering (`wgpu`), native splits/tabs/multi-window,
  Kitty keyboard protocol (`termw/input.rs`), DEC 2026 synchronized output, OSC 8/52, and
  configurable keybindings ([`components/keys.md`](components/keys.md)) are already implemented.
- **Kitty graphics protocol & `libghostty-vt` migration:** Already evaluated and deferred in
  [`research/ghostty-1.4-render.md`](research/ghostty-1.4-render.md).
- **Out of scope / low priority:** Native GTK4 UI, font ligatures (would complicate the per-cell
  glyph atlas hot path), custom decorative GLSL shaders, and Quake drop-down quick terminal.
