# Core Architecture & Strengthening Plan

**Status:** Approved Architectural Direction (v2 — post `/rust-engineer` & `/product` review, 2027-01-01). Ready to decompose into implementation epics/PRs.
**Created:** 2027-01-01

## References

- Development rules: [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md)
- Product vision: [`docs/PLAN.md`](../PLAN.md)
- Factory roadmap: [`docs/FACTORY.md`](../FACTORY.md)
- Prior audit: [`docs/research/scalability-and-extensibility-audit.md`](scalability-and-extensibility-audit.md)
- Protocol v3 design: [`docs/research/protocol-v3-feature-plan.md`](protocol-v3-feature-plan.md) *(Note: supersedes Option 1's `mio`-based daemon server — `mio` is retired immediately in Phase 1A in favor of `tokio` strictly at the daemon network/transport edge)*
- ACP / 13-agent integration plan: [`docs/research/acp-integration-plan.md`](acp-integration-plan.md)
- Remote node delegation draft: [`docs/research/remote-node-delegation.md`](remote-node-delegation.md) *(Note: superseded on sandbox routing — MCP talks strictly to `PROTOAGENT_CTL`, never directly to `nodes.json`/SSH)*
- Competitor & systems-architecture research: [`docs/research/competitor-architecture-research.md`](competitor-architecture-research.md) *(external benchmarks: Zed, WezTerm, Zellij, Ghostty, Vibe Kanban, Warp/Oz, Firezone, Temporal, Anthropic, MCP)*
- Fleet & remote steps: [`docs/components/fleet.md`](../components/fleet.md)
- Agent skill & authoring boundary: [`docs/components/agent-skill.md`](../components/agent-skill.md)

---

## 1. Locked Architectural Decisions

1. **`tokio` strictly at the daemon network/transport edge (retire `mio` immediately in Phase 1A — Option B):**
   - Stop extending the hand-rolled `mio` event loop and remove it right away so the repo lives on one target stack with zero wasted `mio` maintenance.
   - Keep `crates/{sys,protocol,core,cli}` 100% synchronous with **zero `tokio`**.
   - Replace `mio` `server/event_loop.rs` and delete dead `server.rs` immediately in **Phase 1A** with a clean `tokio` network edge (`rt-multi-thread`, `net`, `io-util`, `time`, `sync` ONLY — explicitly forbidding `process`, `signal`, `fs`, and `full` in per-package `ARCH-02`, plus `clippy::await_holding_lock = "deny"`), structured with owned reader + prioritized writer tasks so Protocol v3 mux layers cleanly on top in Phase 4 without touching `mio` again.
   - Keep forwarding blocking RPCs into the existing bounded dual-lane `worker_pool.rs` (`rpc-fast` / `rpc-io`, never raw unbounded `tokio::task::spawn_blocking`).
   - Do **not** move `SessionDriver` shards, the `reaper` (`waitpid(-1)`), `fs_workers`, or macOS PTY `nix::poll` adapters onto Tokio worker threads.

2. **WAL SQLite for high-churn runtime state & derived indexes:**
   - Keep human-edited and git-tracked configuration (`project.json`, `agents.d/*.toml`, `pipelines/*.toml`, `roles.json`, assignment definitions) in `<project>/.protoagent/` TOML/JSON.
   - Move high-churn runtime state and derived indexes (`sessions`, `turn_recovery`, `stats`, session/artifact metadata cache) into WAL-mode SQLite using the bundled `rusqlite` already linked into `protoagentd` (`crates/core/Cargo.toml:26`).

3. **Freeze embedded IDE/editor sprawl:**
   - Freeze `crates/ui` `files/editor` + `LspHub` (~11.9k LOC) and the 13 editor `Request` variants (`crates/protocol/src/requests.rs`) at their current state.
   - Keep read-only diffs/file preview, lightweight config/TOML editing, and external IDE handoff; focus engineering on the defensible moat (multi-agent control plane, attention triage, and autonomous code factory pipelines).

4. **Sequencing (clean `tokio` edge first, domain & data model BEFORE Protocol v3):**
   - Phase 1 (`tokio` server + drop `mio` & dead `server.rs` + hot-path fixes) → Phase 2 (`StreamJsonDriver → CanonicalEnvelope` + split `driver_runtime.rs` + core Wave 3) → Phase 3 (WAL SQLite + 3-tier Read-Model) → Phase 4 (Protocol v3 mux + `crates/client` + Fleet MCP MVP) → Phase 5 (Thin `crates/ui` + global daemon memory budgets + Full MCP & horizontal expansion).

5. **Opt-in, daemon-bridged Cross-Node Fleet MCP (zero sandbox bypass, 1:1 CLI parity):**
   - Sandboxed agents never touch `~/.ssh`, `nodes.json`, `nodes/*.sock`, or remote credentials (`crates/sys/src/sandbox.rs` masks them by design).
   - `protoagent mcp` (sync stdio in `crates/cli`, plus optional Streamable HTTP on the Phase 4 `tokio` edge) speaks strictly to `PROTOAGENT_CTL` (`ctl.sock`); local `protoagentd` enforces a daemon-persisted `DelegatePolicy` and routes over existing fleet tunnels (`~/.protoagent/nodes/<node>.sock` / Protocol v3 `MuxClient`).
   - Strict opt-in and zero token tax: auto-wired into `mcpServers` / `--mcp-config` only when remote nodes exist in `nodes.json` and the role opts in.
   - Always paired 1:1 with CLI commands (`protoagent nodes|delegate|status|send|stop`) over the same daemon RPCs because some CLIs (`cline 3.0.77`, `kimi` fork) drop or ignore `mcpServers`.

---

## 2. Verified Current Baseline & Bottlenecks (`main` `bbdc1b0f` + PR #995)

Strict acyclic crate graph (`sys` ← `protocol` ← `core` ← `{daemon, cli, ui}`), ~195.7k LOC total:

| Crate | Binary | Approximate LOC | Notes |
|---|---|---:|---|
| `crates/sys` | — | ~2.4k | OS isolation, sandbox, process info |
| `crates/protocol` | — | ~7.6k | Wire framing, DTOs, blocking client (`client.rs`, 2,170 LOC) |
| `crates/core` | — | ~50.0k | Sync Sans-I/O domain logic; bundles `rusqlite` |
| `crates/daemon` | `protoagentd` | ~29.8k | Session supervisor, `mio` server, pipelines |
| `crates/cli` | `protoagent` | ~1.7k | Thin terminal client |
| `crates/ui` | `protoagent-ui` | ~104.2k | ~53% of workspace; includes ~11.9k LOC editor/LSP |

### Already Shipped on `main` (Do Not Duplicate)

- `CodexAppServerDriver` (PR #995).
- ACP Wave 2A (PR #989).
- `WatchDelta` / `WatchRevisions` (`6e6c6ccf`).
- 30 s unfocused tick backoff (`crates/ui/src/app/subscription.rs:225`, `TICK_FOCUSED = 2s`, `TICK_UNFOCUSED = 30s`).
- Legacy blocking server functions in `crates/daemon/src/server.rs:186+` are dead production code (only referenced by 6 unit tests; `run()` calls `event_loop::serve_listener`).

### Architectural Strengths Worth Preserving

- **Sans-I/O `core`:** `SessionDriver`, `Feed`, `PermissionPolicy`, `PricingCatalog`, `LoopDetector`, `PortableHandoff`, and `pipeline/next` are pure synchronous state machines.
- **Single-owner driver actor:** `SessionDriver` runs with zero driver `Mutex` on its shard thread.
- **Compile-time ranked lock ordering:** `lock_order::Ranked` enforces total lock ordering in debug builds.
- **Isolation & resilience:** `SandboxPolicy`, durable-before-emit `BlobStore`, zero-copy `Hub` (`Arc<[u8]>`), bounded dual-lane `worker_pool.rs`, zero-zombie `reaper` (`waitpid(-1)`), and `crates/daemon/tests/inv_*.rs`.

### Verified Hot-Path, Wire & Scaling Bottlenecks

- **`fsync` under `session.log` lock on `out-mux-<k>`:** `crates/daemon/src/log.rs:149` → `crates/core/src/paths.rs:166` (`sync_all()`) stalls every sibling session on the shard. Combined with the hard 4-shard ceiling (`crates/daemon/src/manager/reader.rs:34`, `clamp(cores, 2, 4)`), one rotation can stall ~25% of all sessions.
- **O(N) pretty-JSON `fsync` on every turn boundary:** `driver_runtime.rs:1195,1824` → `registry.rs:791-827,1040` rewrites all sessions with `to_vec_pretty` + `atomic_write` (`fsync`) and writes `turn_recovery.json` (`fsync`), calling `projects_changed()` and waking all watch clients and `pipeline-watch`.
- **Double/triple JSON parsing & 8-pass secret scan:** `driver_runtime.rs:83,371,972,1266` (8-pass `windows()` scan + `IgnoredAny` parse + `to_string` re-serialization), `core/src/driver/acp.rs:257`, `core/src/feed.rs:1576-1607` (ACP parsed twice), and `protocol/src/wire.rs:182-186` (`WireRequest::from_slice` parses twice).
- **Idle CPU wakeups & per-`poll()` allocations:**
  - `server/event_loop.rs:538`: hardcoded 50 ms `poll_timeout` (20 Hz idle wakeup despite `LoopWaker`).
  - `manager/reader.rs:619` and `input.rs:409`: allocate fresh `Vec<PollFd>` on every `poll()` call; `OutMuxShard::run` locks leaf mailbox mutexes on idle entries every wake.
  - `watchdog.rs:298`: sends `request_tick` every 1 s per headless session even when idle.
  - `watchdog.rs:210,240`: `sync_channel(1)` with `try_send` silently drops slow `dir_size`/worktree walks under load, starving tail sessions.
  - `watchdog.rs:359` → `crates/sys/src/macos.rs`: per-second full `proc_listallpids` + `proc_pid_rusage` walk on macOS.
  - `core/src/detect/agy.rs:705`: opens a fresh SQLite connection per query (unlike cached RO connections in `opencode.rs:30`).
  - `core/src/project.rs:798,959`: global transcript caches have no entry or byte LRU cap (idle eviction only after 3,600 s).
  - `manager/spawn.rs:481` & `driver_runtime.rs:2033`: transient OS-thread-per-event spawns (`discover-{name}`, `assign-sid`).
  - `server.rs:125`: `SIGTERM` handler calls `std::process::exit(0)` without flushing `RotatingLog` `BufWriter`s or `WireRing`s.
- **Wire bloat & memory hazards:**
  - `Request::Input` (`requests.rs:254`) and `MoveRead` encode raw bytes as JSON integer arrays (3–4× bloat); `BlobPut` embeds base64 inside JSON.
  - `server/event_loop.rs:171,187`: `Arc::from(Vec<u8>)` reallocates and `memcpy`s every outgoing frame (up to 4 MiB).
  - `hub.rs:128`: `Size` / `Status` events charge `bytes = 0` against `LAG_LIMIT`, leaving non-output queue growth unbounded.
  - No global aggregate memory budget across sessions (`InputQueue` + `pending_spill` + `WireRing` + `Feed` + `HeadlessStreamScanner` + `Hub` multiply linearly with N).
- **Dual headless pipelines & monolithic `ProjectSnapshot`:**
  - Claude/Agy legacy `stream-json` (`HeadlessProtocol` + `core/src/feed.rs` 2,567 LOC + `ui/src/app/term/feed_strategy.rs` 681 LOC) coexists with `SessionDriver → CanonicalEnvelope`.
  - Monolithic `ProjectSnapshot` (`core/src/project.rs:304-365`) mixes live state, project structure, and heavy analytics/git/SQLite walks in one payload, risking `MAX_FRAME = 4 MiB`.

---

## 3. Target Core Architecture, 4 Contracts & Guardrails

```text
┌─────────────────────────────────────────────────────────────────────────┐
│ Thin Clients:  protoagent-ui (iced+wgpu, lazy GPU eviction) │ cli │ Web │
│                • Agent subprocess → protoagent mcp (stdio, 0 stdout log)│
└───────────────────────────────┬───────────────────────────────┬─────────┘
                                │                               │
┌───────────────────────────────▼─────────┐   ┌─────────────────▼─────────┐
│ crates/client — MuxClient (1 conn/node) │   │ PROTOAGENT_CTL (ctl.sock) │
│ • reactive state, reconnect, sleep/wake │   │ ClientRole::Delegator     │
└───────────────────────────────┬─────────┘   └─────────────────┬─────────┘
                                │  Protocol v3 (pure schema,    │
                                │  mux, zstd, binary frames,    │
                                │  Unix/SSH-proxy/TLS/WS)       │
┌───────────────────────────────▼───────────────────────────────▼─────────┐
│ protoagentd (crates/daemon)                                             │
│                                                                         │
│  ┌──────────────────────┐   ┌────────────────────────────────────────┐  │
│  │ server/ (tokio edge) │──▶│ dual-lane worker_pool.rs               │  │
│  │ Unix/SSH-proxy/TLS/WS│   │ (rpc-fast / rpc-io, bounded queues)    │  │
│  │ + runtime metrics    │   └────────────────────────────────────────┘  │
│  │ + v2 compat roll     │                                               │
│  └──────────┬───────────┘   ┌────────────────────────────────────────┐  │
│             │               │ session/ (dedicated single-owner)      │  │
│  ┌──────────▼───────────┐   │ • Sharded SessionDriver actors         │  │
│  │ state/ (3-tier)      │   │ • Thin PTY / macOS nix::poll adapter   │  │
│  │ • WAL SQLite:        │   │ • Lazy Screen eviction when stopped    │  │
│  │   single-writer thr  │   │ • PROTOAGENT_SLOT worktree isolation   │  │
│  │   + RO reader pool   │   │ • BlobStore + RotatingLog + Hub        │  │
│  │ • .protoagent/ config│   │ • Control plane (Policy/Pricing/Loop)  │  │
│  │ • Read-model deltas  │   └───────────────────┬────────────────────┘  │
│  └──────────────────────┘                       │                       │
│                                                 │                       │
│  ┌──────────────────────────────────────────────▼────────────────────┐  │
│  │ orchestrator/ + OS reaper thread (waitpid(-1), zero zombies)      │  │
│  │ pipelines engine, triggers, GH/Linear, DelegatePolicy router      │  │
│  └───────────────────────────────────────────────────────────────────┘  │
└───────────────────────────────┬─────────────────────────────────────────┘
                                │  pure synchronous calls (Sans-I/O)
┌───────────────────────────────▼─────────────────────────────────────────┐
│ crates/core (sync, NO tokio)                                            │
│ • SessionDriver (unified: Claude, Agy, ACP, Codex, Pi) → CanonicalEnv   │
│ • Feed::apply_event • PermissionPolicy • Pricing • LoopDetector         │
│ • pipeline/next (pure FSM) • AgentBackend • Store / Config              │
└───────────────────────────────┬─────────────────────────────────────────┘
┌───────────────────────────────▼─────────────────────────────────────────┐
│ crates/sys — sandbox, subreaper/waitpid, PTY/macOS quirks, process info │
└─────────────────────────────────────────────────────────────────────────┘
```

### The 4 Core Contracts

1. **Agent Contract (bottom):** `AgentBackend` + `SessionDriver` → `CanonicalEnvelope` + `SandboxPolicy`. Every agent family implements only this layer.
2. **Runtime & State Contract (middle):** `protoagentd` (`tokio` network edge, dual-lane `worker_pool.rs`, dedicated single-owner session shards, thin PTY/macOS `nix::poll` adapter, `BlobStore`, WAL SQLite runtime state + `.protoagent/` config, and 3-tier revisioned Read-Model).
3. **Orchestration Contract (brain):** `pipeline/next` + `engine`, `PermissionPolicy`, `PricingCatalog`, `LoopDetector`, `PortableHandoff`, and `Triggers`. Operates identically over any agent fulfilling Contract 1.
4. **Client & Extension Contract (top):** Pure `crates/protocol` v3 wire schema + `crates/client` (`MuxClient`, 1 connection/node, `zstd`, binary frames, Unix/TLS/WS). Desktop UI, CLI, Web UI, IDE plugins, bots, and external SDKs connect exclusively here.

### Strict `tokio` & Locking Guardrails

- **`crates/sys`, `crates/protocol`, `crates/core`, `crates/cli`:** strictly NO `tokio` (enforced by `scripts/arch-check.sh` `ARCH-02`).
- **`crates/daemon`:** `tokio` allowed strictly for the daemon network/transport edge (`server/`, introduced in Phase 1A and extended with Protocol v3 mux/TLS/WS in Phase 4) with `rt-multi-thread`, `net`, `io-util`, `time`, `sync` ONLY. Per-package `ARCH-02` inspection of `cargo metadata` **forbids `process`, `signal`, `fs`, and `full`**.
- **`[workspace.lints.clippy]`:** add `await_holding_lock = "deny"` so `std::sync::Mutex` / `lock_order::Ranked` guards are never held across `.await`.
- **No sync blocking on Tokio workers:** never run `fsync`, SQLite queries, `git` subprocesses, HTTP (`ureq`), or heavy `session.log`/`sessions` lock contention on Tokio worker threads — route blocking RPCs into dual-lane `worker_pool.rs` (bounded queues, never raw unbounded `spawn_blocking`).
- **`Hub` backpressure:** retain byte-accurate `LAG_LIMIT` eviction + `AttachEvent::Gap` (never swap for count-bounded `tokio::sync::broadcast`).
- **OS isolation:** the dedicated `reaper` thread (`waitpid(-1)`) and macOS PTY `nix::poll` adapter remain isolated from Tokio / `kqueue`.

### Cross-Node Fleet MCP Contract (Opt-in Extension of Contract 4)

- **Trust & routing path:**
  `Agent` → `protoagent mcp` (line-delimited JSON-RPC 2.0 over stdio in `crates/cli`, zero `tokio`; optional Streamable HTTP on the Phase 4 `tokio` edge) → `PROTOAGENT_CTL` (`ctl.sock`, `ClientRole::Delegator`) → `local protoagentd` (`DelegatePolicy` + `DelegationMeta`) → existing tunnel / `MuxClient` → `remote protoagentd` (defense-in-depth `sandbox = true`, budget/depth enforcement). Local `protoagentd` never spawns `ssh`; missing tunnels report `"tunnel_disconnected"` explicitly.
- **Minimal tool & resource surface (5 MVP tools → 7 full + 3 read-only Resource URIs):**
  - **MVP (5 tools, ~500–850 tokens):**
    1. `list_nodes()` — allowed nodes, honest state (`online` / `tunnel_disconnected` / `offline`), OS/arch, CPU/RAM/disk, `env` tag, optional `gpu`, matched projects by repo `origin`, and caller's remaining `depth`/`budget`/`children`.
    2. `delegate_task({ node, project, prompt, kind?, role?, agent?, worktree?, sync_mode?, max_usd?, max_minutes?, idempotency_key?, wait_sec? })` — spawns a headless remote task (linked via `parent`), optional bounded `wait_sec`.
    3. `session_status({ node, session_id, wait_sec?, include_diff_summary? })` — compact state, `waiting_reason?`, `cost_usd`, elapsed time, summary tail, optional bounded long-poll (`wait_sec <= 60s`), emitting MCP `notifications/progress` when `_meta.progressToken` is set.
    4. `send_message({ node, session_id, text })` — origin-tagged follow-up to a live delegated agent task; enforces `idle && !waiting`.
    5. `stop_session({ node, session_id })` — cancels/stops only the caller's own spawned child task.
  - **Full Fleet MCP (+2 tools & 3 read-only Resource URIs):**
    6. `run_remote_cmd({ node, project, cmd, ref?, timeout_sec? })` — zero-LLM remote build/test/GPU execution reusing `StepStart` / `FleetBundleTransport`.
    7. `read_artifact({ node, session_id, path, tail_lines? })` — lineage-scoped, regular files / `BlobStore` only, capped (`<= 200 lines` / `<= 16 KiB` default, `<= 1 MiB` hard ceiling).
    - **Read-only Resource URI templates:** `protoagent://nodes`, `protoagent://tasks/{task_id}/log?offset=&limit=`, and `protoagent://tasks/{task_id}/artifact/{sha256}?offset=&limit=` (backed by `BlobStore`, lineage-verified).
- **Security, trust & UX guardrails:**
  - Default-deny `DelegatePolicy` persisted in `$PROTOAGENT_HOME` (unreadable/unwritable by sandboxed agents): `allowed_nodes = []` by default; accepts logical IDs only (no raw `env`, CLI `args`, `workdir`, or arbitrary `FsRead`/`FsWrite`).
  - **Opaque `task_id`s & strict stdio hygiene:** mint cryptographically random opaque `task_id` handles (never sequential IDs, preventing handle guessing), and forbid any non-protocol logging to `stdout` in `protoagent mcp` (all diagnostics go strictly to `stderr`).
  - Flat depth cap `max_depth = 1`, atomic per-`root_id` live/total child caps, mandatory `max_usd` and `max_minutes` bounded by parent remaining budget, and `idempotency_key` deduplication.
  - `holdout_dir` steps are never delegated across nodes (`fleet.md` D8); `prod`-tagged nodes require explicit human `NeedItem` confirmation.
  - Fleet-wide `NeedItem` approval routing (`O4`) brings remote permission prompts into the user's inbox with **zero** parent-agent self-approval (`O2`).
  - Every delegated task creates a visible `Assignment` with `parent: Option<SessionRef>` (`O6`), combined parent+child cost rollup, and 1-click cascade halt.

---

## 4. Final 5-Phase Execution Roadmap

### Phase 1 — Retire `mio` (`tokio` Daemon Server), Dead-Code Cleanup & Hot-Path Speed

#### Phase 1A — Retire `mio` & Dead `server.rs` (Immediate Clean Stack)

- Update [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md) §1.5, `scripts/arch-check.sh` (`ARCH-02` per-package feature ban on `process`, `signal`, `fs`, and `full`), and `[workspace.lints.clippy]` (`await_holding_lock = "deny"`).
- Delete legacy dead blocking server code in `crates/daemon/src/server.rs` (~1k LOC; migrate its 6 unit tests to the new server tests).
- Replace `mio` `server/event_loop.rs` (1,572 LOC) and `watch-notifier` with the `tokio`-based Unix socket server (wire v2 compatible, owned reader + prioritized writer tasks ready for v3 mux, forwarding blocking RPCs into dual-lane `worker_pool.rs`, and removing the `mio` dependency from `crates/daemon/Cargo.toml`).
- Expose `tokio` runtime starvation metrics (`worker_mean_poll_time`, `blocking_queue_depth`, `overflow_count`) in `Health` so worker queueing is visible immediately.
- Verify all `inv_*.rs` invariants and workspace tests pass.

#### Phase 1B — Hot-Path Speed, Memory & Worktree Scaling Fixes

- Eliminate `fsync` inside `RotatingLog::rotate()` under `session.log` (`log.rs:149` → `paths.rs:166`).
- Decouple `Registry::persist()` from `projects_changed()` (`registry.rs:1040`) and debounce turn-end persistence (`driver_runtime.rs:1195,1824`).
- Reuse `Vec<PollFd>` buffers in `OutMuxShard::run` (`reader.rs:619`) and `InputMux::run` (`input.rs:409`); guard shard mailbox drains behind an atomic dirty bit.
- Raise `shard_count()` above 4 (`reader.rs:34`, e.g., `clamp(cores, 2, 16)`).
- Gate `watchdog.rs:298` `request_tick` on active/armed drivers; replace `sync_channel(1)` drops (`watchdog.rs:210,240`) with coalesced dirty sets.
- Add entry/byte LRU caps to global transcript caches (`project.rs:798,959`).
- Cache read-only SQLite connections in `agy.rs:705` (matching `opencode.rs:30`).
- Replace per-event OS thread spawns (`spawn.rs:481` `discover-{name}`, `driver_runtime.rs:2033` `assign-sid`) with small bounded pools.
- Fix `SIGTERM` shutdown (`server.rs:125`) to flush `RotatingLog` `BufWriter`s and crash `WireRing`s before exit; add parent-dir `fsync` where critical crash durability is required.
- Drop stopped `Session::screen` buffers lazily on session stop (rebuilt from log tail on re-attach) to reclaim grid RSS immediately (Ghostty lesson).
- Inject deterministic per-worktree resource slot env vars (`PROTOAGENT_SLOT` / `PORT_OFFSET`) on `pa/<name>` worktree launches so parallel tests/dev servers do not collide on ports or local DBs (Gas Town lesson).
- Land smart SSH sleep/wake reconnect (`IDEAS.md` #5).

### Phase 2 — Unify Headless Agents (`StreamJsonDriver → CanonicalEnvelope`), Split `driver_runtime.rs` & Core Wave 3

- Wrap Claude and Agy `stream-json` in a synchronous `StreamJsonDriver: SessionDriver` running on the existing dedicated single-owner shard actor.
- Split `crates/daemon/src/driver_runtime.rs` (3,316 LOC) into focused modules: `wire_ring.rs`, `spill_fifo.rs`, `guard_plane.rs`, and `runner.rs`.
- Box `CanonicalEvent` inside `DriverAction` (`driver/mod.rs:124`) to shrink action vecs.
- Eliminate double/triple JSON parsing (`driver_runtime.rs:371`, `acp.rs:257`, `feed.rs:1576-1607`) and replace the 8-pass secret scan (`driver_runtime.rs:83`) with a single prefiltered pass.
- Remove the legacy parallel `stream-json` path (`HeadlessProtocol`, `HeadlessStreamScanner`, `core/src/feed.rs` dialect branches, and `ui/src/app/term/feed_strategy.rs`).
- Align with [`acp-integration-plan.md`](acp-integration-plan.md) **Wave 3 (core half)**: land `host_callbacks` (`fs/*`, non-blocking `terminal/*` via `SandboxedCommand` + `reaper`, `elicitation/create`) and AI pipeline controls (`max_concurrent_agents` governor, `TurnErrorKind` retry/fallback, `PortableHandoff` in `moves.rs`) onto the freshly split `driver_runtime`. *(The 6 Generic/Community ACP profiles — `cline`, `vibe`, `goose`, `copilot`, `auggie`, `qwen` — remain deferred for on-demand horizontal expansion.)*

### Phase 3 — WAL SQLite Runtime Store & 3-Tier Revisioned Read-Model

- Move high-churn runtime state (`sessions`, `turn_recovery`, `stats`, and session/artifact metadata indexes) into WAL-mode SQLite via the bundled `rusqlite` already linked into `protoagentd`, using a **dedicated single-writer thread** (`BEGIN IMMEDIATE` + bounded MPSC channel, zero `SQLITE_BUSY`) paired with a **concurrent read-only connection pool** for MVCC snapshot reads.
- Add a durable `delegations` table (`task_id`, `root_id`, `parent_ref`, `depth`, `node`, `idempotency_key`, `spend_usd`, `deadline_ts`, `state`, `blob_refs`) and `parent: Option<SessionRef>` (`O6`) for restart-safe fork/cost caps and audit logging.
- Extend `Machine` metadata with `os`, `arch`, `env` tag, and optional `gpu` capability for capacity-aware node selection.
- Keep human-edited and git-tracked config (`project.json`, `agents.d/*.toml`, `pipelines/*.toml`, `roles.json`, assignment definitions) in `<project>/.protoagent/` TOML/JSON.
- Split monolithic `ProjectSnapshot` (`core/src/project.rs`) into three tiers:
  1. **Live state:** session statuses, turns, attention alerts, and fleet-wide `NeedItem` (`O4`) approval routing (delta-pushed).
  2. **Project structure:** assignments, roles, pipelines, config (cached in-daemon, invalidated on daemon writes).
  3. **Heavy analytics:** disk/storage bytes, summaries, git branches (computed lazily/in background without blocking project open).

### Phase 4 — Protocol v3 Mux, `crates/client` & Cross-Node Fleet MCP MVP

#### Phase 4a — Protocol v3 Mux & `crates/client` (on the Phase 1A `tokio` Server)

- Layer Protocol v3 multiplexed framing (`stream_id`, `zstd`, `ControlFrame` `Ping`/`Pong`/`WindowUpdate`/`RstStream`/`GoAway`, byte-bounded per-stream queues) onto the existing Phase 1A `tokio` server (with `ARCH-02`, `await_holding_lock = "deny"`, `mio` removal, and runtime metrics already landed), keeping dual-lane `worker_pool.rs` for blocking RPCs.
- Define typed v3 Response DTOs cleanly over `CanonicalEnvelope` and the 3-tier Read-Model (no legacy v2 baggage).
- Move `Request::Input`, `BlobPut`, and `MoveRead` to binary frames (eliminating JSON integer arrays and base64-in-JSON), fix `WireRequest::from_slice` double parse (`wire.rs:182-186`), and adopt `bytes::Bytes` to eliminate `Arc::from(Vec<u8>)` copies.
- Preserve Protocol v2 fallback on the same socket during fleet rolling upgrades.
- Extract `crates/client` (`MuxClient` + reactive client state), moving blocking `crates/protocol/src/client.rs` out so `crates/protocol` stays pure wire schema.
- Evaluate/support an SSH stdio/subsystem proxy (`ssh <host> protoagent proxy`) carrying one multiplexed v3 stream directly (WezTerm/Zed lesson), simplifying sleep/wake recovery and eliminating stale forwarded `.sock` files.
- Layer `tokio-rustls` TLS + Bearer Auth/ACL and WebSocket support onto the `tokio` edge as remote/web demand pulls them.

#### Phase 4b — Cross-Node Fleet MCP MVP (after v3 mux lands)

- Extend `ClientRole` on `ctl.sock` with `ClientRole::Delegator` backed by a daemon-persisted `DelegatePolicy` in `$PROTOAGENT_HOME`, adding ~6 scoped delegation RPCs.
- Ship `protoagent mcp` (sync stdio in `crates/cli`, **opaque cryptographically random `task_id`s**, zero non-protocol logs to `stdout`) and 1:1 CLI commands (`nodes`, `delegate`, `status`, `send`, `stop`) sharing one helper module; wire `mcpServers` in `AcpDriver` (replacing hardcoded `[]` at `crates/core/src/driver/acp.rs:490,512,527`) and `--mcp-config` for Claude strictly when remote nodes exist and the role opts in; surface `drops_mcp_servers` warnings in `preflight.rs`.
- Route delegation over Phase 4's `MuxClient` (1 conn/node, binary frames for git bundles/blobs, push `notifications/progress`, `RstStream` cancel); optionally expose the exact same handler over Streamable HTTP on the Phase 4 `tokio` edge for `http`-only ACP clients.

### Phase 5 — Thin `crates/ui`, Global Daemon Memory Budgets, Full Fleet MCP & Horizontal Expansion

- Migrate `crates/ui/src/daemon.rs` to `MuxClient` (1 persistent connection per node) and delta subscriptions, retiring `POOL_MAX_PER_NODE = 4` and remaining polling overhead.
- Add global aggregate memory budgets across sessions (`pending_spill`, `InputQueue`, `Feed` LRU eviction, bounded `Hub` non-output queue) so 500 concurrent sessions cannot OOM the daemon.
- Implement **Ghostty-style hidden-tab GPU `PaneBufs` eviction** in `crates/ui` (dropping VRAM/RAM allocations for occluded/background tabs and rebuilding lazily in <1 ms on focus).
- Complete **Full Cross-Node Fleet MCP** (only once MVP proves usage): add `run_remote_cmd` (zero-LLM remote compute/GPU/CI reusing `StepStart` / `FleetBundleTransport`), bounded `read_artifact`, and read-only `protoagent://` resource URIs backed by `BlobStore`.
- Add UI parent↔child lineage badges, combined parent+child cost rollup, and 1-click "Stop with children" cascade halt; reconcile [`docs/research/remote-node-delegation.md`](remote-node-delegation.md) with the sandboxed `ctl.sock` boundary.
- Expand horizontally on top of the stabilized core: flagship agent parity, `FACTORY.md` Phase B (`B1`/`B10`, `B2`, `B9`), Web/mobile companion, SDKs, and plugins.

---

## 5. Explicitly Cut, Frozen, or Deferred

| Item | Disposition | Rationale |
|---|---|---|
| Moving `driver_runtime`, `reaper`, `fs_workers`, or macOS PTYs onto Tokio workers | **CUT** | Sync/OS/blocking workloads where `fsync`-on-worker, `kqueue` PTY quirks, and `lock_order` hazards outweigh minimal LOC savings. |
| Replacing dual-lane `worker_pool.rs` with raw `tokio::task::spawn_blocking` | **CUT** | Destroys `rpc-fast` / `rpc-io` lane isolation and loses bounded queue rejection (`RPC_QUEUE_CAP = 256`). |
| `crates/ui` `files/editor` + `LspHub` + 13 editor `Request` variants | **FROZEN** | Keep current read-only diffs/file preview, lightweight config/TOML editing, and external IDE handoff; zero new IDE features. |
| `schemars` external publication, out-of-process plugin ABI, long-tail community ACP profiles beyond flagship agents | **DEFERRED** | Wait until concrete external/user demand pulls each item, and after Phases 2–3 lock the canonical schema. |
| Excluded from Cross-Node MCP: authoring CRUD (`pipeline`/`role`/`docs`), arbitrary SSH shell proxy, autonomous `move_session`, separate `wait_session` tool, recursive depth > 1, agent self-approval (`O2`), and always-on `mcpServers` injection when `nodes.json` has no remote nodes | **CUT** | `agent-skill.md` §2 stays authoritative for authoring; raw SSH proxy violates sandbox/trust boundaries; `move_session` stays human-only; `wait_session` folds into `wait_sec`; depth `1` + `O2` prevent fork/spend bombs and silent approvals; zero token tax for solo setups. |
