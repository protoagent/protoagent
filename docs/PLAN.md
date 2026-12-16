# protoagent — Project Plan

Document version: 1.6 (2026-11-07)
v1.6 status: M0–M6 completed, DoD (§8) achieved. M7 (macOS): implemented in code, manual
UI acceptance on Mac not passed yet. M8 (pipelines) merged 2026-11-05…06 (tracker #180). Next — factory
(M9, plan: `FACTORY.md` v0.3, phases A → B).
v1.6 changes: §1 — Linux and macOS, pipelines, factory enters the vision; 3.11 (pipelines);
§3 and §4 verified against code (claude session id, assignment fields, screen snapshot, CLI, crate
layout, framing, no tokio in daemon); M6 closed; M8, M9; backlog and risks.
Retired documents (REPORT, AUDIT, AUDIT-CODE, REFACTOR, ui/TASK, CORE,
components/refactor.md, ui/prototype.html, ui/AUDIT.md with `ui/audit/` — open findings are in
issues #337–#341) deleted — they remain in git history.
v1.3 decision: added 3.9 (Warp+-level dashboard), 3.10 (fleet: server and
remote nodes), 4.7 (protocol v2: remote-ready); milestone M6; the protocol
is designed remote-ready from M1 (framing, cursors, auth field).
v1.2 decision: added agent profiles (3.4a) and artifact extraction (3.4b).
Decision: development entirely in **Rust**. The Go reference has been removed from the working tree
and preserved in git history (f8b7913); the primary source of truth for behavior is this document.
v1.1: added section 4.5 "Failure and Resource Isolation" (anti-Warp requirements:
a failure of one session affects neither other sessions, nor the UI, nor the daemon; zero zombies).

---

## 1. Vision

A native Warp-level application for Linux and macOS for agentic development:

- Dashboard window: recent projects, project cards, assignments table.
- "Open Project" button → **system** folder picker dialog.
- A project folder is marked with `.protoagent/` (settings + description) —
  "open folder → see its sessions".
- Assignment = a named wrapper over a real agent session
  (opencode / Claude Code) with a persisted session id.
- An agent session opens **in an embedded terminal** inside the app window;
  alternatively — in an external OS terminal window.
- Leave a session → return → see live state and full output history.
- Sessions survive closing the app: a background daemon keeps them alive.
- Pipelines: "agent / command / human decision" steps advance automatically, a human intervenes where
  needed; each step is a live session (3.11, `components/pipeline.md`).
- Code factory: ticket → verified PR → auto-merge, without a human where checks decide
  on their own (decision 2026-11-07; plan — `FACTORY.md` v0.3).

What we do NOT do: a web interface inside a native window, Electron/Tauri, HTML rendering.

---

## 2. Architectural Principles

1. **Daemon + thin clients.** All lifecycle logic lives in the background daemon,
   communicating over a unix socket (JSON lines). The UI is a replaceable shell.
2. **The folder is the source of truth.** Assignments live in `<project>/.protoagent/assignments/`.
   The global index `~/.protoagent/index.json` is a derived registry (rebuildable).
3. **Data formats are frozen (v1)** — compatibility with the Go version without migrations.
4. **Zero HTML** in the native UI.
5. **Idempotent resume**: opening an assignment always brings the agent session into the
   "running with the same agent session id" state, deterministically.

---

## 3. Functional Specification

### 3.1. Projects

| Feature | Behavior |
|---|---|
| Project marker | `<dir>/.protoagent/project.json`: `{name, description}` |
| Initialization | CLI `init` or a UI dialog if the folder lacks a marker (name prefilled with folder name) |
| Recents | `~/.protoagent/recent.json`, up to 20 entries, sorted by `last_opened`, deduplicated by path |
| Folder picker | system dialog: zenity (already works) / rfd→xdg-portal in Rust |

### 3.2. Assignments

| Feature | Behavior |
|---|---|
| Storage | `<dir>/.protoagent/assignments/<id>.json`, id = 8 hex |
| Fields | id, name, agent (claude\|opencode), agent_session_id, workdir, status, created_at, updated_at, last_opened_at; optional: adhoc, args, prompt, worktree, branch, mem_max, role, run, title (`core/src/store.rs`) |
| Names | unique within a folder |
| Creation | claude: id is assigned upfront by the daemon (`--session-id <uuid>`); others: agent store snapshot → launch → discovery in daemon (up to 10 min) → record |
| Resume | if the agent died: relaunch with `claude --resume <id>` / `opencode --session <id>` |
| Manual binding | `set-id`, `id` (output for scripts) |
| Stop / delete | stop = SIGTERM to process group; delete = JSON + log + daemon session |

### 3.2a. Roles

A role is a saved project session template — configuration, not an assignment.

| Feature | Behavior |
|---|---|
| Storage | `<dir>/.protoagent/roles.json`, written by the window (like `project.json`), not the daemon; a corrupted file is moved to `roles.json.bad` |
| Fields | id, name, agent, prompt, args, worktree, mem_max, star, last_run_at |
| Launch | assignment with `role = <id>`, settings are copied into it; taken name → `Name (2)` |
| Single live session | `AssignmentNew` with a role when a live (running/restarting) session for that role exists returns it instead of creating a new one; checked in the daemon |
| Settings | `args` uses the same flags as launch settings: permissions, model, effort, extra args; a new role takes them from current launch settings |
| Prompt | initial message for claude only; other agents start without it |
| Pin | an ad-hoc session receives a role with its own settings, preserving the session id |

### 3.3. Agent Session ID Auto-Detection

| Agent | Snapshot before launch | Detecting a new one |
|---|---|---|
| claude | — | not needed: id is assigned upfront (`claude --session-id <uuid>`, daemon) |
| opencode | `MAX(time_created)` from `~/.local/share/opencode/opencode.db` (sqlite, read-only) | `session` row with `time_created` > snapshot |

Path overrides: `CLAUDE_CONFIG_DIR`, `XDG_DATA_HOME`.

### 3.4. Daemon and Lifecycle

- Daemon session: name = assignment id. States: running / stopped / failed / restarting.
- PTY (setsid), SIGTERM to group → 5s → SIGKILL → 3s.
- Logs: `logs/<id>.log` + rotation (64 MB × 3 segments). On attach, the client receives a
  session screen snapshot (modes, history, cells; `daemon/src/screen.rs`), then `tail_end` and live.
- All operations are exposed over the protocol (`components/protocol.md`) — CI and scripts work without UI.

### 3.4a. Agent Profiles (Flexible Process Configuration)

Agents are **data, not code**. A profile describes how to launch, resume,
detect session id, and what resources are allowed. Built-in profiles `claude` and
`opencode` are simply bundled TOML files with the same behavior as Go v1.

Configuration layers (overriding bottom-up):
1. built-in profiles (binary)
2. `~/.protoagent/agents.d/*.toml` — user/override profiles
3. `<project>/.protoagent/agents.d/*.toml` — project profiles (e.g., different models/flags)

```toml
# ~/.protoagent/agents.d/opencode.toml
name        = "opencode"
description = "OpenCode TUI"
launch      = "opencode"                          # launch template
resume      = "opencode --session {session_id}"   # {session_id}, {workdir}
env         = { OPENCODE_CONFIG = "~/.opencode/config.json" }
shell       = "sh -c"                             # launch wrapper

[detect]                                          # how to find session id
kind        = "sqlite"                            # sqlite | file-glob | none
db          = "~/.local/share/opencode/opencode.db"
query_new   = "SELECT id FROM session WHERE directory = :dir AND time_created > :t"

[budgets]                                         # see 4.5.2, overrides defaults
memory_max  = "none"                              # "none" = unlimited (observation mode)
pids_max    = 1024                                # still cap fork bombs

[extract]                                         # see 3.4b; inherits built-ins
patterns    = [
  { regex = 'https://\S+\.sentry\.io/\S+', label = "sentry" },
]
```

- An assignment references a profile by name (`agent = "opencode"`); an assignment
  may have targeted env overrides (without replacing the profile).
- **New agent = new TOML**, with no code changes; the UI shows profiles
  in a dropdown when creating an assignment.
- Process management: start/stop/restart/group signals, switching profile on
  restart (`restart --profile`), budgets from the profile applied at launch.

### 3.4b. Artifact Extraction from Output

The session output stream is parsed on the fly (a tap in the daemon, in parallel with the log and
fanout subscribers — **never blocks the terminal pipeline**):

```
PTY → ring/log/fanout (raw, ANSI preserved)
   └→ tap: ANSI-strip → line buffer → regex set → artifacts
```

- Built-in extractors: URL; GitHub PR / issue classification; TODO lines
  (`TODO|FIXME` with file context) — as bundled regexes.
- Custom patterns — from the agent/project profile (see 3.4a `[extract]`).
- Storage: `<dir>/.protoagent/assignments/<id>.extracted.json`, entries
  `{kind, text, url, first_seen, last_seen, count}`, deduplicated by normalized
  url/text, cap of 500 entries (LRU by last_seen).
- Dashboard: "Artifacts" column/panel on an assignment — chips `[PR #123] [issue #45]
  [link]`, click → `sys::open_url` from UI (`xdg-open` / `open`). Updated via the normal
  `state` poll loop.
- Extraction can be disabled globally/per-project (privacy: everything is local,
  nothing sent externally).

### 3.5. Embedded Terminal (UI)

- Engine: `alacritty_terminal` (VT parser + grid), rendered via iced.
- Connection: ensure running → screen snapshot from daemon → `tail_end` →
  `term.reset()` + SIGWINCH ping-pong (rows-1 → rows) → TUI redraws
  for the current size.
- Input → PTY; window resize → PTY size; terminal focused after connect.
- Header statuses: connected / session exited (code) / disconnected.

### 3.6. External Terminal

- Emulator auto-detection: `$TERMINAL` → gnome-terminal, konsole, xfce4-terminal,
  tilix, alacritty, kitty, wezterm, x-terminal-emulator, xterm (+ appropriate flags).
- Spawn `<emu> … protoagent attach <name> --workdir <dir>` (setsid, do not wait).
- `attach`: ensures running → interactive (raw stdin, SIGWINCH) → on exit
  "press Enter to close".
- No emulator found → clear error message.

### 3.7. CLI

Full list of commands and flags — `components/cli.md` (source — `crates/cli/src/main.rs`).
In addition to Go-version commands (`init/new/open/attach/ls/rm/set-id/id/sync/daemon`): `log`, `signal`,
`notify` (agent hooks), `pipelines`, `run`, `runs`, `handoff` (pipelines, 3.11),
`node add/rm/rename/ls/info` (fleet, 3.10), `daemon --restart`, global flag `--node`.
The window is a separate binary `protoagent-ui`; there is no `gui` command.

### 3.8. Security and Resilience

- The agent launch command is constructed only from the agent type + session id
  (no arbitrary commands from JSON files).
- Paths are validated (abs, exists, is a directory).
- Index: flock + atomic write via tmp+rename.
- The daemon survives client crashes; clients survive daemon crashes
  (auto-start, reconnect).
- Key invariants are covered by integration tests with fake agents
  (`crates/daemon/tests/`, `crates/cli/tests/`).

---

### 3.9. Warp+-Level Dashboard (UI/UX)

Reference — Warp; target bar — "no worse, better in places":

| Element | Decision |
|---|---|
| Rendering | GPU (iced/wgpu), 60fps on output stream, zero DOM |
| Font | JetBrains Mono Nerd (bundled), ligatures, truecolor |
| Layout shell | left rail (nodes/projects/assignments), center — grid of sessions/terminals, right inspector (artifacts, resources, logs) |
| Command palette | Ctrl+P: all actions (new assignment, open, stop, jump to session/project/node) — keyboard-first |
| Agent output blocks | structured blocks (thought/tool/file/PR-chip) — 3.4b artifacts embedded in stream |
| Densities/themes | compact/comfortable; dark by default; themes — tokens, not hardcoded |
| Responsiveness | all IO off the UI thread, batched updates with a frame budget (see 4.5) |
| Empty states | every screen hints at the next step (as in web-shell) |

Non-goals for v1: code editing, editor tabs — we remain
a session manager.

### 3.10. Fleet: Server and Remote Nodes

Model: **protoagentd is a server** on each machine (node); UI/CLI are clients.
Node = a machine running a daemon; the local node is always present.

**Decision 2026-10-31:** transport is an SSH tunnel to the node's unix socket, not TLS. Adding a node is
its ssh host; revocation is removing the key from `authorized_keys`; git and GitHub are handled by the node with its own keys.
The table rows and requirements below regarding TLS, pairing, and ACL are backlog for nodes without SSH; the current
plan is `components/fleet.md`, "M6 Plan".

| Capability | Behavior |
|---|---|
| Adding a node | pairing: on the node `protoagent pair` displays a one-time token (+ TLS certificate fingerprint); UI connects to `host:port`, token is consumed, node is saved in `~/.protoagent/nodes.json` |
| Transport | TLS (mTLS after pairing) over TCP; by default the daemon listens on localhost only — remote only by explicit command; recommended path — tailnet/VPN |
| Node resources | node CPU/RAM/disks stream to UI; agents run **on the node** (PTY there too), cgroup budgets enforced by its kernel (4.5) |
| Projects on nodes | node exports its projects (folders with `.protoagent`) — dashboard aggregates them |
| Subscriptions | client subscribes to node topics: `sessions`, `status`, `artifacts`, `stats` — event bus; the same topics feed future web/mobile/hooks |
| Offboard | revoke token pair, local teardown: `protoagent unpair` |

Security (critical — this is RCE infrastructure):
- TLS only over the network; plaintext transport does not exist for TCP
- pairing token is one-time with TTL; after pairing — client certificate
- per-node ACL: whitelist of profiles/projects allowed to remote clients
- audit log of remote client actions on the node

### 3.11. Pipelines

A pipeline is a project TOML `.protoagent/pipelines/<name>.toml`: steps `agent` (role or agent),
`run` (command via `sh -c`), `gate` (human decision); `on_fail` to an earlier step,
`max_attempts`, `timeout`, `max_minutes` per run. Each `agent`/`run` step is a regular assignment and
session: visible in the terminal, with budgets, reaper, and resume working.

- Transition state machine — pure `core::pipeline::next`; run `run.json`
  (`.protoagent/runs/<run>/run.json`) is written by a single engine thread in the daemon
  (`daemon/src/pipelines.rs`); a run survives `kill -9` of the daemon.
- Pipeline commands execute only after confirming trust for the TOML
  (`core::pipeline::trust`).
- CLI: `pipelines`, `run <pipeline> "<task>"`, `run approve|reject|retry|skip|pause|resume|abort|rm`,
  `runs`, `handoff` (from a step). UI: Pipelines tab, run screen, runs in needs-me.

Design and tasks — `components/pipeline.md`. Plans built on top of the engine:
`components/verification.md` (tree fingerprint, `requires`, verdict),
`components/orchestration.md` (supervisor, human attention, A5 = per-session `ctl.sock` +
OS sandbox, §6.1), `FACTORY.md` (factory: `issue` + `pr-merge` pipelines).

## 4. Target Architecture (Rust)

```
protoagent/ (Cargo workspace at repository root)
└── crates/
    ├── protocol   # wire-protocol types (serde), framing, synchronous client
    ├── daemon     # std::thread + portable-pty: sessions, PTY, server, pipeline engine
    ├── core       # assignment store, index, project, profiles, detect, extraction, pipeline, github
    ├── cli        # clap: commands from 3.7
    ├── sys        # all OS-specific code: /proc and proc_*, subreaper, open_url, notify
    └── ui         # iced: dashboard + embedded terminal (alacritty_terminal);
                   # fonts — crates/ui/assets/fonts
```

### Dependencies (Key Crates)

| Concern | Crate |
|---|---|
| Async runtime | none in daemon: `std::thread` only (`components/daemon.md`); tokio — UI only |
| PTY | portable-pty |
| VT parser/terminal logic | alacritty_terminal (UI and screen snapshot in daemon) |
| UI | iced (wgpu) |
| Text/fonts | custom GPU terminal renderer (`components/terminal-render.md`), bundled JetBrains Mono |
| System folder dialog | macOS: rfd (NSOpenPanel); Linux: zenity |
| SQLite (opencode db, read-only) | rusqlite (bundled) |
| JSON, enum errors | serde, thiserror/anyhow |
| Agent profiles (TOML) | toml + serde, layer merge |
| Extraction: ANSI-strip | custom state machine (`core::extract::strip_ansi`) + regex |
| Budgets, subreaper | `systemd-run --user --scope` / `prlimit` (`core/src/budgets.rs`); syscalls — nix/libc via `sys` |

### Wire Protocol

Frame `[u32 LE len][u8 flags][payload]` over a unix socket in the daemon home; requests — `enum Request`
in `crates/protocol/src/lib.rs`. Format, actions, and attach — `components/protocol.md`.

Additions over Go v1: `ensure` (create-or-restart **without losing the log**; in Go,
restarting a stopped session did delete+create and wiped output history —
a known limitation of the removed reference), `tail_end`, chunked tail.
Decision 2026-10-23: no Go clients exist → **dual protocol mode cancelled**,
the server speaks v2 framing only (see components/protocol).

### 4.7. Protocol v2: Remote-Ready from Day One

Principle: **transport and topology change, the wire format does not**. Therefore from M1
the protocol is designed for fleet, even though fleet turns on later (M6):

- **Framing**: length-prefix (u32 LE) instead of "line = message" —
  safe for binary chunks and compression; over the local unix socket — the same
  framing (Go compatibility via an adapter in M1).
- **Cursor on attach**: `attach {id, after_offset}` — server streams the log from
  offset; WAN reconnect without losing a chunk and without a full re-tail.
- **auth field** in handshake (localhost: ignored; fleet: token/certificate).
- **Subscriptions**: `subscribe {topics: [sessions, stats, artifacts]}` → events with
  topic tags; one multiplexed connection per node instead of conn-per-attach.
- **Compression**: zstd chunks for the output stream (negotiated in handshake), batching
  ≤16KB/≤30ms — WAN-friendly.
- Versioning: handshake `{proto: 2, client: "ui/1.0"}` → server replies with
  its capabilities; backward-compatible additions.

---

## 4.5. Failure and Resource Isolation (Anti-Warp Requirements)

Reference issues: in Warp, a single tab failure freezes the entire app (requiring
a full restart) and zombie processes accumulate. Our rule: **a failure of any
session affects neither other sessions, nor the daemon, nor the UI — and is a
recoverable event, not an outage.**

### 4.5.1. Process Isolation Hierarchy

```
UI process (window; one process per window)   ← disposable: crash = view loss only
   ↕ unix socket, heartbeat
Supervisor daemon (minimal RSS, everything bounded)
   ├── session A cgroup ← agent A (setsid, separate process group)
   ├── session B cgroup ← agent B
   └── session C cgroup ← agent C
```

- UI and sessions are **separate processes**: an agent leak/freeze physically cannot reach the
  dashboard or other sessions.
- UI performs no blocking IO on the render thread; output parsing runs per frame
  with a time budget (≤8ms/frame), remainder stays in a bounded queue.

### 4.5.2. Kernel Budgets: cgroups v2

Each session runs in its own cgroup. **Accounting always** (a cgroup is
created even without limits — otherwise there is nothing to measure), **enforcement is optional**:

| Parameter | Default value | Meaning |
|---|---|---|
| `memory.max` | `"none"` (not written) | kernel OOM-killer kills only this agent; `"none"` = unlimited |
| `memory.high` | unset | throttling before killing |
| `pids.max` | 512 | fork-bomb protection; disableable |
| `cpu.weight` | 100 | CPU runaway does not starve neighbors |

**Observation mode (for tuning limits).** A profile/assignment with
`memory_max = "none"` runs without limits, but the daemon continuously
reads `memory.current`/`memory.peak`/`pids.current` and writes peaks
to the assignment's `*.stats.json` (per run). The dashboard shows a badge
"unlimited · peak 812 MB" and a suggestion: "observed peak 812 MB — suggest
memory.high 1G / memory.max 1.2G?" — one-click apply (writes the budget
into the project profile).

- *(Not implemented: statuses are currently running / stopped / failed / restarting.)*
  Daemon reads `memory.events.oom_kill` → session status `oom-killed` →
  UI offers "Restart" → **resume** brings the agent back (session id is alive
  in agent storage). Under system-wide memory pressure OOM will still trigger without
  `memory.max` — only the whole system will suffer instead of one session; therefore
  "none" is recommended deliberately and temporarily.
- Mechanism: `systemd-run --user --scope -p MemoryMax=…` when systemd is available;
  otherwise direct write to `/sys/fs/cgroup` (requires user-slice delegation).
  Fallback without cgroups: prlimit (RLIMIT_NPROC/AS) on child + daemon-side cap.
- cgroup metrics (`memory.current`, `memory.events`) — in health-API and UI.

### 4.5.3. Bounded Queues — Not a Single Unbounded One

| Stream | Policy |
|---|---|
| PTY → session buffer | 16 MB ring-buffer (configurable) per session; overwrites oldest |
| buffer → log file | append + size rotation (default 64 MB × 3 files) |
| buffer → subscribers | non-blocking delivery; subscriber queue bounded by bytes (4 MB), not event count — PTY emits ~116 B chunks, and 1024 events were ~3 ms of stream; a lagging client is detached, receives `gap`, and re-reads tail; producer never waits |
| UI render | batch parsing with frame budget; bounded queue, overflow = coalescing |
| daemon: total RSS | budget across all ring buffers; LRU eviction of inactive session history |

Runaway detection: sustained stream >N MB/s for longer than T seconds → session marked
`runaway`, optionally SIGSTOP + prompt user ("kill / continue").
Degradation instead of death.

### 4.5.4. Zero Zombies — Supervisor Contract

- Daemon is the direct parent of every agent; a single reaper thread (subreaper + `waitpid(-1)`,
  `daemon/src/manager/watchdog.rs`) reaps both agents and their grandchildren; no
  "spawn and forget".
- `prctl(PR_SET_CHILD_SUBREAPER)` on the daemon: agent grandchildren (shells, builds,
  dev servers) reparent **to the daemon**, not to init → the daemon tracks them,
  reaps them, and cleans up via `killpg` when the session ends.
- On session stop: SIGTERM to group → timeout → SIGKILL to group → wait for all.
- Health-API exposes zombie count and number of "ward" processes; invariant
  "after kill -9 of agent, zombies = 0" — automated test.

### 4.5.5. Crash-Only: Any Crash Is Normal Operation

- Daemon crash: clients detect it (socket/heartbeat), auto-start the daemon,
  daemon restores the picture from `sessions.json` and via the
  `resume-on-start` **policy** restarts agents using resume commands.
- UI crash: sessions do not notice; reopening = attach to the live session.
- Agent crash: failed status (oom-killed — not implemented, 4.5.2) + a single Restart (resume) button.
- Only in-flight input is lost — logical conversation state is always in
  agent storage (claude/opencode persist sessions themselves).

### 4.5.6. Observability

Health-API: per session — RSS (cgroup `memory.current`), oom counter, output
rate, ring occupancy, process/zombie count in group; globally — daemon RSS,
client count. The dashboard shows limit-proximity indicators
before safeguards trigger.

### 4.5.7. Invariant Tests (Mandatory, CI)

1. Agent outputs 1 GB in seconds → daemon RSS within budget, log
   rotates, second session stays responsive, UI stays alive.
2. Slow subscriber → producer does not grow, client gets proper `gap` + tail.
3. `kill -9` agent → zombies = 0, group clean, status failed, resume works.
4. `kill -9` daemon → clients auto-start it; sessions restored per policy.
5. 100 simultaneous streaming sessions → daemon RSS stable (no growth with
   output volume).
6. CPU runaway (cpu.weight) → other sessions remain responsive.

---

## 5. Data Formats (Frozen, v1)

```jsonc
// <dir>/.protoagent/assignments/<id>.json
{"id":"4f835c97","name":"UI","agent":"opencode","agent_session_id":"…",
 "workdir":"/home/mike/projects/mike/protoagent","status":"running",
 "created_at":"2026-10-23T17:06:41+02:00","updated_at":"…","last_opened_at":"…"}

// ~/.protoagent/index.json
{"version":1,"updated_at":"…","assignments":[ /* IndexEntry: + file, workdir */ ]}

// <dir>/.protoagent/project.json
{"name":"protoagent","description":"…"}

// ~/.protoagent/recent.json
{"projects":[{"path":"…","name":"…","description":"…","last_opened":"…"}]}

// ~/.protoagent/sessions.json — array of SessionInfo (Go daemon compatibility)
```

---

## 6. Work Plan (Milestones)

### M0 — Platform Verification (0.5 days) ✅ COMPLETED (2026-10-23)
- [x] iced 0.13.1 spike: build WITHOUT sudo — **3m18s, succeeded**; runtime on
      DISPLAY=:0 — window opened, wgpu adapter initialized, stderr clean
      (runtime: libvulkan/libEGL via dlopen, hypothesis confirmed).
- [x] `git init` (branch main), .gitignore, `scripts/ci.sh`
      (go build/vet/test + cargo fmt/clippy/build/test) — all green.
- [x] Workspace skeleton: crates/{protocol,daemon,core,cli,ui} — stubs.
**Gate passed: egui fallback and dev packages are NOT needed. UI track unblocked.**

### M1 — Daemon + Protocol + CLI (2–4 days) ✅ implemented
- [x] protocol: types, serde; v2 framing + auth field + cursored attach
      (TLS transport — in M6, see 4.7). Dual mode with v1-line **cancelled**
      (no Go clients exist, decision 2026-10-23).
- [x] daemon: session manager, portable-pty, ensure, tail chunks, graceful shutdown
      (no ping/heartbeat; disconnect is detected via socket error).
- [x] Isolation per 4.5: cgroup budgets (or fallback), reaper+subreaper, bounded queues, health-API.
- [x] CLI: init/new/open/attach/ls/rm/set-id/id/sync (+ log, signal; attach with cursor reconnect).
- [x] **Acceptance:** "Rust-CLI ↔ Rust-daemon" integration tests with a fake
      agent (start/echo/input/resize/stop).
      Actual: `daemon/tests/e2e.rs` — Manager + real socket and `Connection`
      (echo/input/resize/stop/ensure, tail_end, status, cursor reconnect);
      the CLI binary itself is not executed in tests.
- [x] ~~Cross-reading `sessions.json`/assignments written by Go and Rust daemons~~
      cancelled: Go removed; new fields are optional only (serde default).
- [x] **Acceptance 4.5:** invariant tests 1, 3 in `cargo test` (2026-10-26):
      `crates/daemon/tests/inv_flood.rs` — 1 GB in ~12 s (release; 256 MB in debug),
      daemon memory does not grow, log rotates, neighboring session responds in ~25 ms;
      `crates/daemon/tests/inv_kill9.rs` — `kill -9` of an agent with children ignoring
      SIGHUP: status failed, group clean, zombies 0, resume works. Test caught a bug:
      children kept PTY open and the session stayed running forever — now on
      leader exit the group receives SIGTERM, and SIGKILL after one second.

### M2 — Core: assignments, profiles, agents, index, extraction (3–4 days) ✅ implemented (in M1 pass)
- [x] Stores (folder + index + recents + project.json), flock+rename.
- [x] Agent profiles: built-in claude/opencode as TOML, agents.d layers,
      budgets from profile; profile selection on assignment creation. Project layer
      does not override commands of known profiles — only budgets/extract.
- [x] Session id detection: claude — id assigned upfront (`--session-id`),
      opencode — rusqlite read-only detector.
- [x] Tap extraction: ANSI-strip → regexes → *.extracted.json (+ in state API).
- [x] Resource accounting: peak RSS (VmHWM) and output volume in *.stats.json per
      run (pids.current/cgroup memory.peak — not yet).
- [x] Resume determinism; acceptance: same scenarios as Go + a custom
      agent profile launches with no code changes (e2e: `probe` profile).

### M3 — UI: dashboard (2–3 days) ✅ implemented (iced)
- [x] iced window: recent projects (cards), system folder dialog,
      project initialization, project screen (table, live-poll statuses),
      creation/confirmation forms.
- [x] External terminal spawn.
- [x] "Artifacts" panel: PR/issue/link chips, click → `sys::open_url` (from UI, not daemon).
- [x] Budget badge in table: "peak N MB 💡" → modal proposing a limit from peak
      → Apply writes project `agents.d/budget-<agent>.toml` (takes effect from next
      launch). Displaying the current limit in the badge — not yet.
- [x] Acceptance: full loop "open folder → create assignment → open in window"
      without console; PR link emitted by the agent appears on the dashboard — manual
      run 2026-10-26 (claude), no issues found.

### M4 — Embedded Terminal (3–5 days) ✅ alacritty_terminal + GPU renderer (`components/terminal-render.md`)
- [x] Terminal widget: alacritty_terminal + iced rendering (glyph grid,
      truecolor, cursor, scrollback).
- [x] Reconnect: tail chunks → tail_end{offset} → SIGWINCH ping-pong; reconnect by
      cursor without duplicates; stale cursor → gap → screen reset + full tail.
- [x] Input/resize/focus; agent exit handling ("press any key to resume").
- [x] Acceptance: opencode and claude work fully inside the window; exit/return
      preserves state; layout breakage does not reproduce — manual run 2026-10-26.
      Found a bug: after reopening UI, opencode ignored scroll wheel and clicks —
      it enables terminal modes (alt screen, mouse, bracketed paste) once at
      startup, while UI only replays the 512 KB log tail. Daemon now tracks the session screen
      (`crates/daemon/src/screen.rs`) and sends its snapshot with modes on attach; test `attach_modes.rs`.

### M5 — Polish and Packaging (1–2 days) ✅ completed (2026-10-26)
- [x] JetBrains Mono font embedded in binary (`crates/ui/assets/fonts`), dark theme.
- [x] `.desktop` file and icon (`packaging/`), `scripts/install.sh`, "Installation" section in README;
      window with Wayland app_id `protoagent`; daemon health (RSS, zombies) in window header.
- [x] ~~Freeze Go version~~ — Go removed from tree, preserved in git history (f8b7913).
- [x] **Acceptance 4.5:** invariant tests 2, 4, 5, 6 in `cargo test` (2026-10-26):
      `crates/daemon/tests/inv_slow_client.rs` — client stopped reading attach under flood:
      producer does not stall (48 MB in debug, 128 MB in release), daemon memory +4 MB, client
      detached with EOF; reattach with old cursor → `gap` + screen snapshot + `tail_end` + live;
      `crates/daemon/tests/inv_daemon_kill9.rs` — real `protoagentd`: `kill -9`,
      agent dies with PTY, new daemon brings session up via resume-on-start in ~50 ms
      (binary launched directly: `spawn_daemon` looks for it next to client exe);
      `crates/daemon/tests/inv_many_sessions.rs` — 100 sessions × 4 MB (debug; 16 MB release),
      RSS does not grow after warmup (219 → 220 MB);
      `crates/daemon/tests/inv_runaway_cpu.rs` — busy loop per CPU, echo neighbor responds
      in ~2–4 ms (tests responsiveness, not cgroup `cpu.weight` — CI lacks it).

### M6 — Fleet: Remote Nodes over SSH ✅ completed
Decision 2026-10-31: transport is an SSH tunnel to the node daemon's unix socket; git and GitHub for remote
projects are handled by the node with its own keys. Details, phases, and acceptance — `components/fleet.md`,
"M6 Plan". Refactoring before phase 5 is done (document deleted, history in git).
- [x] Phase 1: `core::nodes` (`nodes.json`), plan.
- [x] Phase 2: reading assignments, projects, profiles over protocol (#112).
- [x] Phase 3: git and GitHub over protocol, using node token (#113).
- [x] Phase 4: tunnel — `protoagent node add/rm/ls`, ssh to node, `Connection` by path, `--node`
      (#114, polish #116); later — node name and `node rename` (#325).
- [x] Phase 5: UI — nodes rail, node screen, single-card degradation (#185,
      `crates/ui/src/views/fleet.rs`, node screen — `views/fleet/node.rs`); refactoring A1–A3 done beforehand.
- [x] Phase 6: machine stats — backend (`machine`, `protoagent node info`, #115) and gauges
      on the node screen (#185).
- [x] ~~Cursor-attach~~ already exists (`after_off`).
- Backlog: TLS + pairing for nodes without SSH, ACL/audit, zstd, multiplexed subscriptions.

### M7 — macOS Port
Plan and phases — `components/macos.md`.
- [x] Crate `sys`: all OS-specific code (`/proc`, cgroup, subreaper) in one place.
- [x] Stale daemon detection via binary `dev:inode` instead of `/proc/pid/exe`.
- [x] `sys::macos` (`proc_*`, `KERN_PROCARGS2`), `macos-latest` job in `.github/workflows/ci.yml`
      (GitHub CI disabled; checks — `scripts/ci.sh` on Mac).
- [x] UI: Cmd hotkeys, native folder picker, `open`, PATH from login shell.
- [x] `.app` bundle and install script.
- [ ] Acceptance: `cargo test` green on Linux and macOS; on macOS without subreaper and
      cgroup — sid-sweep on stop, budgets in `none` mode (degradation described in 4.5).
      Phases 0–5 of `macos.md` are implemented in code; manual acceptance on Mac not yet passed (live
      keystrokes, window from Finder, present mode). GitHub CI is not running — Linux CI steps
      locally: `scripts/ci-linux.sh` (Docker).

### M8 — Pipelines ✅ merged (2026-11-05…06, tracker #180)
Plan and design — `components/pipeline.md`, specification — 3.11.
- [x] TOML `.protoagent/pipelines/<name>.toml`: steps `agent` / `run` / `gate`, `on_fail`,
      `max_attempts`, `timeout`, `max_minutes`; TOML command trust.
- [x] Engine: pure state machine `core::pipeline::next`, engine thread in daemon
      (`daemon/src/pipelines.rs`), run `run.json` + `runs.json` in daemon home; `handoff` from step.
- [x] CLI `pipelines` / `run` / `runs` / `handoff`; UI: Pipelines tab, graph, run screen,
      runs in needs-me.
- [x] Acceptance: e2e and `kill -9` daemon mid-run (`crates/daemon/tests/pipeline.rs`,
      `run_steps.rs`).

### M9 — Factory (Plan)
Plan — `FACTORY.md` v0.3. Phase A — finish pipelines: gaps G1–G19, A5 = per-session `ctl.sock` +
OS sandbox (`components/orchestration.md` §6.1), verification primitives P1–P3 (tree fingerprint,
`requires`, verdict — `components/verification.md`). Phase B — factory: `issue` (ticket → PR)
and `pr-merge` (check and merge; auto-merge is a v1 goal) pipelines, cost tracking. Supervisor and
human attention — `components/orchestration.md`.

### Backlog (Post-M5)
- Web dashboard over the same protocol (TCP + token), mobile view.
- Node↔node relay (fleet aggregator behind NAT), p2p (libp2p/tailnet-onion).
- Notifications: desktop done (`sys::notify`, hook `protoagent notify`); phone — not yet.
- Assignment queue with prompts, assignment templates — partial: roles (3.2a), `run --task-file` (3.11).
- ~~Git worktree per assignment~~ — done (`protoagent new --worktree`, `worktree` field).
- ~~Multi-agent workflows~~ — pipelines (M8).
- Summary artifacts: ask the agent itself to summarize "what was done" at the end of a
  session (structured output) → to dashboard.
- Smart link classification by domain (Linear/Jira/Sentry), filters and search
  over artifacts.
- Process presets: "frontend-dev", "db-migrations" — profiles with pre-launch hooks
  (spin up DB) and healthcheck.
- Budget auto-tuning: auto-suggest memory.high/max from peak distribution
  over N runs (p95 + headroom), "who eats the most" report.

---

## 7. Risks

| Risk | Mitigation |
|---|---|
| Buggy beta crates | pin versions, minimal dependencies in daemon/protocol |
| Index data loss | index is rebuildable, flock+rename, folder is source of truth |
| Fleet = RCE infrastructure | SSH tunnel to node unix socket, trust = `authorized_keys`, socket in home dir 0700; TLS, pairing, ACL, audit log — backlog for nodes without SSH |
| Agent approves itself / impersonates a step (FACTORY G10) | A5: per-session `ctl.sock` with role-scoped request set + OS sandbox (`components/orchestration.md` §6.1) — planned |
| WAN output streaming | cursor-attach + zstd + batching; update-rate degradation instead of disconnect |

## 8. Definition of Done ✅ achieved (2026-10-26)

App = M1+M2+M3+M4 completed, acceptances green, and:
cold start on a clean machine (`protoagent-ui`) → pick folder → create
assignment → work with agent in embedded terminal → close app →
relaunch → return to the live session with history. All without a single line of HTML.
