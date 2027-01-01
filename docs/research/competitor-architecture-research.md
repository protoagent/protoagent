# Competitor & Systems-Architecture Research

**Status:** External benchmark & industry lessons reference (2027-01-01). Companion to [`docs/research/core-architecture-plan.md`](core-architecture-plan.md).

---

## 1. Competitive Landscape (Three Architectural Camps)

### Camp A — Coding Agent Orchestrators

| Project | Stack & Architecture | Isolation & Runtime | Strength | Key Weakness / Lesson |
|---|---|---|---|---|
| **Vibe Kanban** (BloopAI) | Rust (`Tokio` + `Axum`) + local SQLite + React Web UI + built-in MCP | Git worktrees + local child processes | Local-first Kanban + MCP control for agents | **Business lesson:** survived BloopAI's corporate wind-down because local-first Rust + SQLite needs zero cloud backend |
| **Conductor** | Native macOS app + Git worktrees | Process lifecycle tied to desktop window (local + cloud) | Polished diff review UX, multi-agent neutrality | macOS-only; no persistent headless daemon or Linux fleet |
| **Superset / Paradev** | Programmable background daemon | Git worktrees / sandboxed environments | Template-driven conditional agent pipelines | Higher setup complexity |
| **Claude Squad** | Terminal-first (`tmux` wrapper CLI) | Git worktrees + `tmux` panes | Near-zero overhead, SSH-native | No structured feed, review UI, or policy/budget plane |
| **Gas Town + Beads** | *Mayor / Polecats / Refinery* + git-backed JSONL task graph (`Beads`) | Git worktrees + verification merge gates | Autonomous multi-agent factory with crash-surviving task memory | High operator complexity without automated CI/review discipline |
| **Warp + Oz** | Rust + custom GPU block-based UI + cloud **Oz** | Local UI blocks → cloud sandboxes for parallel agents | Rich UX, shared agent memory | Block DOM uses ~300+ MB base RAM; local 10-agent fan-out pushed them toward paid cloud offloading |
| **OpenHands** | Immutable event stream + `SecurityAnalyzer` + `Conversation`/`Workspace` API | Docker / remote container clusters | Clean local-to-remote abstraction and separated risk evaluation | Container startup weight vs lightweight local worktrees |
| **Codex App** | Vendor-first native desktop control center | Internal sandboxed execution spaces | Tight API-level caching/context optimizations | Single-vendor lock-in |

### Camp B — Native Rust/Zig Multiplexers & Editors

| Project | Stack & Architecture | Key Architectural Insight |
|---|---|---|
| **Zed** | Rust (235+ crates), GPUI (120 Hz), `tokio` + `smol`, author of **ACP** | Spawns a headless remote server binary over SSH (heavy compute remote, lightweight UI rendering local). ACP models the client/harness as the security gatekeeper: agents cannot mutate files or run shell commands without permission. |
| **WezTerm** (`wezterm-mux-server`) | Rust + `portable-pty`, custom binary mux over Unix / **SSH subsystem** / **mTLS** | Headless daemon survives UI crashes and macOS App Nap. Captures the user's real login-shell environment (`$SHELL -l -c`) on macOS so Finder/Spotlight launches do not lose `PATH`. |
| **Zellij** | Rust client-server IPC (Unix socket / Named Pipe) + web client as WS bridge | Same IPC protocol drives CLI, TUI, and Web UI. Early lesson: unbounded `mpsc` channels caused OOM and UI lag under heavy stdout; fixed with bounded backpressure and hybrid coalesced rendering (render on empty buffer OR ≥30 ms). |
| **Ghostty** (`libghostty`) | Zig core (stable C-ABI) + native Swift/GTK4 shells, <60 MB RAM | Dedicated read/write/render threads per terminal. Major memory breakthrough: evicting GPU rendering resources on hidden tabs dropped 20-tab GPU memory from **~380 MiB to <20 MiB** with **~0.43 ms** rebuild on focus. |

### Camp C — Reference Rust Systems & Durable Engines

- **Firezone (`connlib`) / `quinn-proto` / `str0m` (Sans-I/O):** Core protocol logic is a pure synchronous state machine `(State, Input, Instant) -> (NewState, Actions)` with zero sockets, locks, or internal clocks. Deterministic unit tests advance simulated time by hours in milliseconds; clean Control Plane vs Data Plane separation avoids cancellation-safety bugs.
- **Temporal (Durable Execution):** Models long-running, failure-prone agent workflows as replayable state machines with indefinite signal-driven `WAITING_FOR_CONFIRMATION` pauses for human-in-the-loop gates.

---

## 2. Production Failure Modes & Battle-Tested Best Practices

### Rust Sans-I/O + `tokio` + SQLite WAL

- **Keep the async edge thin:** Spending >10–100 µs without yielding on a `tokio` worker degrades tail latencies across all multiplexed clients.
- **Never trust raw unbounded `tokio::task::spawn_blocking`:** Defaults to 512 threads, lacks lane isolation, and **cannot cancel a running OS thread** when a future is dropped. Wrap blocking work in a bounded pool / explicit `Semaphore` with cooperative cancellation flags (`CancellationToken` / `AtomicBool`).
- **Observe runtime starvation:** Enable `tokio` runtime metrics (`worker_mean_poll_time`, `blocking_queue_depth`, `overflow_count`) so silent queueing shows up immediately in health telemetry.
- **SQLite WAL single-writer pattern:** Dedicate **one writer thread** (`rusqlite` + `BEGIN IMMEDIATE` + bounded MPSC channel) to serialize all writes into fast sequential `-wal` appends (zero `SQLITE_BUSY`), while concurrent read-only connections serve MVCC snapshots without blocking writers. Flat JSON wins only for minuscule human-edited configs (<10–50 KB, rare writes).

### Terminal / Multiplexer Rendering & Memory

- **Backpressure & coalesced redraws (Zellij):** Never re-render on every stdout chunk; parse in bursts and emit a redraw only when the read buffer drains or a frame deadline (e.g., ≥30 ms) elapses.
- **Lazy hidden-tab resource eviction (Ghostty):** Drop GPU surfaces and off-screen buffers for occluded/background/stopped tabs; rebuild lazily on focus in <1 ms.

### Agent Harnesses & Code Factories (Anthropic 2025–2026, Gas Town, OpenHands)

- **Lean prompts + dynamic skills (Anthropic):** Claude Code cut its baseline system prompt by **>80%**, moving procedural instructions into on-demand skills (`SKILL.md`) and dynamic tool search.
- **OS sandboxing cuts approval fatigue (Anthropic):** Filesystem + network sandboxing reduced manual permission prompts by **84%** while strengthening security.
- **Restrained subagents (2026 shift):** Avoid "Frankenprompt" role sprawl. Reserve subagents strictly for **context isolation** (noisy search/reads returning a short summary) and **parallelism**.
- **Five canonical Code Factory failure modes:**
  1. **Quiet Failure (premature done):** Never trust a worker agent's self-assessment; require an independent external verifier (tests/CI/reviewer).
  2. **Shared resource collisions across worktrees:** `git worktree` isolates *files*, not local DBs, test ports, or shared caches. Assign deterministic per-worktree resource/port slots.
  3. **Token bleed in failing loops:** Thrashing retries burn **5–10×** more tokens than successful runs; enforce hard circuit breakers (`max_usd`, `max_minutes`, `LoopDetector`).
  4. **Context decay:** Long runs forget initial constraints; reload standing specs (`AGENTS.md` / contract files) deterministically after compaction/restarts.
  5. **Verification is the bottleneck:** Code generation is cheap; high-signal automated checks and low-friction human review determine throughput.

### MCP in Production

- **Token bloat:** Keep tool schemas ruthless (5–7 tight tools), return compact summaries + URI references instead of raw logs, and conditionally inject tools only when relevant.
- **Confused Deputy & Indirect Prompt Injection:** Require HITL gates for destructive actions regardless of upstream text; mint **opaque, cryptographically random state handles** (never sequential IDs).
- **Hub-and-Spoke:** Keep MCP delegation capabilities on the coordinator/parent, not blindly exposed to every leaf worker.
- **Transport hygiene:** `stdio` is strictly local 1:1 with **zero non-protocol logging to `stdout`**; Streamable HTTP is for N:M networked access with TLS, Bearer/OAuth auth, and strict `Origin`/CORS checks.

---

## 3. `protoagent` Positioning & 5 Adopted Practices

`protoagent` occupies a clear, defensible white space: **local-first native Rust speed (Ghostty/Zed) + persistent daemon & SSH/TLS fleet (WezTerm) + vendor-neutral multi-agent/ACP control plane (Conductor/Vibe Kanban) + verified autonomous factory (Superset/Temporal/Gas Town)** — with zero Electron and zero mandatory vendor cloud.

Five concrete industry practices folded into [`core-architecture-plan.md`](core-architecture-plan.md):

1. **Ghostty-style hidden-tab GPU/`Screen` eviction:** Drop stopped `Session::screen` immediately (Phase 1) and evict occluded tab GPU `PaneBufs` in `crates/ui` with sub-ms lazy rebuild (Phase 5).
2. **Explicit single-writer WAL SQLite thread (`BEGIN IMMEDIATE` + MPSC) + concurrent RO pool:** Eliminates `SQLITE_BUSY` and prevents blocking Tokio workers or `out-mux` shards (Phase 3).
3. **WezTerm/Zed-style SSH stdio/subsystem proxy (`ssh <host> protoagent proxy`) for Protocol v3:** Carries one multiplexed binary v3 stream over SSH without juggling stale forwarded `.sock` files (Phase 4).
4. **Deterministic worktree resource slot env (`PROTOAGENT_SLOT` / `PORT_OFFSET`):** Prevents local port/DB collisions when parallel agents run tests across `pa/<name>` worktrees (Phase 1).
5. **Runtime starvation metrics & opaque MCP handles:** Expose `tokio` runtime metrics (`worker_mean_poll_time`, `blocking_queue_depth`) in `Health`; enforce cryptographically random opaque `task_id`s and zero-stdout-pollution in `protoagent mcp` (Phase 4).
