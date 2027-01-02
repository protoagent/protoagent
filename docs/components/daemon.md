# Component: `daemon` — session supervisor

Milestone: M1 (core) / M2 (stats) / 4.5 (isolation) / M5 (health in UI)
Dependencies: tokio (network edge only: `rt-multi-thread`, `net`, `io-util`, `time`, `sync` — no `process`, `signal`, `fs`, or `full`), portable-pty, nix (signal, process, fs: waitpid, killpg), libc,
signal-hook, crossbeam-channel, alacritty_terminal (session screen), thiserror,
serde_json, anyhow; core (profiles, budgets, stats, detect, extract, store, pipeline), protocol,
sys (processes, subreaper, `peek_exited`)

## Purpose

Sole owner of agent PTY processes and sole writer of assignment files; reads
projects and assignments for clients (`projects` / `project`). Maintains the session registry,
implements the lifecycle, isolation (4.5), output streaming to subscribers, the session list
watch stream, the health API, the "waiting for user" state via agent hooks (`notify`), and the
pipelines engine (`pipelines/`, see pipeline.md) with its intake from ticket queues (`triggers.rs`).

**Important:** `tokio` runs strictly at the Unix-socket network edge (`server/`); session I/O,
`reaper`, `watchdog`, and blocking RPC workers use dedicated `std::thread` pools. Agents are
spawned via portable-pty (`sh -c <cmd>`, setsid → pgid = pid), and exits are reaped by a single
`waitpid(-1)` reaper thread; `tokio::process` and `tokio::signal` remain forbidden (`ARCH-02`).

## Data Structures

```rust
struct Session {                    // registry.rs; name = assignment id
  info: Mutex<SessionInfo>,         // status, pid, timing, agent_session_id, metrics
  child: Mutex<Option<Arc<PtyChild>>>, // pty master/writer, pid, group terminate/kill
  log: Mutex<RotatingLog>,          // log.rs: 64MB, active + 3 archives, O_APPEND
  screen: Mutex<Screen>,            // screen.rs: terminal mirror (alacritty), 1000 lines of history
  hub: Hub,                         // hub.rs: fanout to subscribers, drops lagging ones
  out_bytes, peak_mem_kb, rss_kb, pids, cpu_ms, cpu_pct, disk_*: AtomicU64, // written by watchdog
  extracted_path, stats_path,       // <workdir>/.protoagent/assignments/<id>.{extracted,stats}.json
}
struct Registry {                   // Clone, Arc inside
  sessions: Arc<Ranked<HashMap<String, Arc<Session>>, SESSIONS>>,
  exits: Arc<(Ranked<HashMap<i32, i32>, SIGNAL>, Condvar)>,  // pid → exit code, the reaper writes it
  changes: Arc<(Ranked<u64, SIGNAL>, Condvar)>,   // list generation for Watch
  persist_lock, shutdown,
}
```

Lock order: the `Registry` doc comment (registry.rs). `Manager::spawn_lock`,
`Registry::persist_lock`, `sessions`, `exits`, `changes`, the `Session` locks and
`PtyChild::done` are `lock_order::Ranked`: in a debug build taking a lock not above every
held one panics with both names (`spawn_lock` → `persist_lock` → `sessions` → `turn` →
`info` → `child` → `log` → `screen` → `feed` → `echo` → `Session` leaves → condvar leaves
`exits`/`changes`/`done`); a condvar wait (`RankedGuard::wait_timeout_while`) drops the rank
while the lock is released. In release they are a plain `Mutex`. Assignment files
(`assignments.rs`) are modified only under `Manager::assign_lock`; check-then-spawn
in create/ensure/fork is under `Manager::spawn_lock`.

## Threads

| Thread | Responsibility | Budget |
|---|---|---|
| `out-mux-<k>` (lazily-started pool, `clamp(cores, 2, 4)`) | multiplexes non-blocking PTY/pipe reads across sessions round-robin via `nix::poll::poll` + wake pipe (`reader.rs`) → log + screen + hub (under log lock) → extractor; also drains `MultiplexedPeer` inbound frames; non-blocking EOF exit wait (`PendingExit`) | 8KB read buffer, 64KB per-turn budget per session; one `Arc<[u8]>` per read, shared across subscribers |
| `mux-peer` (single, from first `multiplex = true` ACP session) | multiplexes shared ACP/RPC server OS processes keyed by `MultiplexKey` (`channel.rs`): strict LF `LineSplitter`, `"s{seq}:{id}"` JSON-RPC ID remapping, single-handshake `initialize` caching/coalescing with timeout/detach retirement & serialized `initialized`, permanent root routes + 1024-entry child LRU (warning Notice on eviction) + companion/Codex child routing, bounded unbound notification buffering, fail-closed request/notification isolation, sideband `Notice`/`Stderr` delivery, `DrainingExit` post-exit drain, `ExitsState` crash fanout, and `IDLE_SERVER_TTL` (60 s) process-group shutdown | 8KB read buffer, 64KB per-turn budget per server; 8 MiB high / 6 MiB low progress-gated backpressure (pauses with 2+ peers while a slow peer is actively draining; 1 s multi-peer / 30 s sole-peer stall eviction), 16 MiB hard per-peer cap; 128/256 KiB sideband; 256/1 MiB/30 s unbound notifications; 128 in-flight remapped IDs & server requests per peer |
| `input-mux` (single, from first input) | multiplexes queued input writes across all sessions' non-blocking PTYs / stdin pipes via `nix::poll::poll` (`input.rs`); one agent that does not read its input never stalls others | queue `MAX_QUEUED_INPUT` (4 MB) per session; `reserve_up_to` keeps upper 2 MB for control/RPC replies (`STDIN_USER_SOFT_LIMIT`); tracks `stalled_since` |
| `discover-<name>` (per session without id) | discover agent session id → sessions.json + assignment file | while running (500ms/2s/5s backoff) |
| `reaper` (single) | blocking `waitpid(-1)`; ECHILD → sleep 500ms | exit code → `exits`; leader exited → SIGTERM to group, after 1s SIGKILL; ZOMBIES=0 |
| `watchdog` (single) | RSS/pids/CPU/disk/shmem by session's own cgroup or by sid (`sys::processes`); agent tmp dir every 10s; prune `exits`; notify watchers | 1 sec tick |
| `net-tokio` (pool, `clamp(cores, 2, 4)`) | `tokio` Unix socket server (`server/event_loop.rs`) running per-connection owned reader + two-lane prioritized writer tasks (high: handshake, RPC replies, `Watch`/`WatchDelta`; normal: `Attach` frames), `CtlHub` dynamic listener updates over `tokio::sync::mpsc`, and `Watch`/`WatchDelta` driven by `Registry::subscribe_watch` (`tokio::sync::watch`) | up to `MAX_CONNS = 512` sockets |
| `rpc-fast-*` / `rpc-io-*` (bounded dual-lane pool) | executes blocking control RPCs (`fs`, `git`, `github`, `control`, etc.) and cold `Attach` preparation (`server/worker_pool.rs`), returning replies via `tokio::sync::oneshot` with cooperative cancellation for `FindFiles` / `SearchFiles` on disconnect; exposes atomic queue depth and in-flight counts for `Health::runtime` | `fast`: `clamp(cores/2, 2, 4)`, `io`: `clamp(cores, 4, 16)`, queue 256 per lane |
| `engine` (single) | sole writer of `run.json`: events (handoff, actions, session state) → `pipeline::next` → actions; pipeline.md | woken by message, registry change, or 1s tick |
| `pipeline-watch` (single) | registry changes → `engine` | — |
| `trigger-loop` (single) | polls the queues of trusted `triggers.toml` files, claims items and starts runs (`triggers.rs`, "Triggers" below) | 10 s tick; requests time out after 30 s, `git push` after 60 s |
| `summarizer` (single, from first `project {summarize}`) | session summaries one by one: `core::summary::make` (`claude -p --model claude-haiku-5-5` / `agy -p --model "Gemini 3.8 Flash (Low)"`, falling back to `conversation_summaries.db` for `agy`); does not re-queue a pending assignment or one that failed on the same transcript | queue 64; ~5 s and ~$0.003 per summary |
| signals, resume-on-start | SIGTERM/SIGINT → shutdown; restore sessions after startup | — |

Control requests on a connection are dispatched by `server/dispatch.rs`: `dispatch` passes them
sequentially to domain handlers (`sessions`, `fs`, `assignments`, `projects`, `integrations`,
`pipelines`, `moves`); a handler consumes (`ControlFlow::Break`) its own variants and returns
others (`Continue`), and an unclaimed request yields a "misplaced action" error. File requests
(`ReadFile`, `WriteFile`, `ListFiles`, `StatFile`, `CreateDir`, `RenamePath`, `DeletePath`,
`ListDirs`, `ProjectCreate`) are executed by `fs.rs` helpers. `NodeConfig` is served by
`Manager::node_config(refresh)` with a 60 s cache for `PATH` / `--version` probes via
`protoagent_sys::output_timeout` (wrapping `spawn_own`). `SetProjectSecret` is handled in
the `projects` domain handler via `core::project_config::set_project_secret` (atomic `0600` write
to `<workdir>/.env.proto`, keys validated as `[A-Z_][A-Z0-9_]*`, values never logged or returned).
`SessionPrompt` is routed to `Manager::session_prompt` (enqueuing onto the session's
`DriverMailbox`, returning `ERR_BUSY` when full). `BlobPut` and `BlobGet` are dispatched onto the
`"rpc-io"` worker pool (`is_fast_request == false`) via `Manager::blob_put` / `Manager::blob_get`,
backed by `BlobStore` (`blobs.rs`). Cross-node `MoveSession` (`moves.rs`) preserves native
`MoveBundle` export/import for `claude` and `agy` when their native store exists, and falls back to
a bounded `PortableHandoff` (`handoff.md`, `16 KiB` export / `64 KiB` import cap, raw
`ThoughtDelta` / `Item::Thinking` / `thinking` stripped) plus SHA-256-verified referenced session
`blobs/` (up to `8 MiB`, matching `MAX_LINE_BYTES`) when the source or target lacks a native store.
Fallback moves unwrap previously seeded handoff prompts monotonically (`Goal` -> `Constraints` ->
`Deliverable` -> `Changes` -> `Last Failure` -> `Blobs`) with bijective `## ` body-line escaping
so embedded Markdown headings never corrupt sections, carry prior deliverable (ahead of newer
output while it fits, dropped first on overflow), failure, and blob sections at lower priority,
apply goal/follow-up budgets (by rendered size including escape bytes) only when the full
handoff exceeds `16 KiB` (setting `truncated = true`), keep deliverable/failure/PTY tails, branch
strictly on `a.headless` (structured JSONL fail-closed for headless logs and `convo/` transcripts;
direct ANSI-stripped tail text for non-headless PTY sessions including JSON snippets and
interactive ACP profiles), omit missing blob refs before rendering `handoff.md`, run
`BlobStore::gc` on import (pinning the target session), and read `agy`/Claude native main
transcripts line-aligned from the tail while excluding subagent and sidechain records. Fallback
imports clear `agent_session_id` and seed a fresh target session prompt.
`MovePlan::handoff_fallback` uses `#[serde(default, skip_serializing_if)]` so native move wire
payloads stay unchanged.

## ACP/RPC Driver Runtime (Wave 1A & 1B)

Headless sessions whose profile defines `[acp]` (or `AgentKind::Acp`) own a single
`Box<dyn SessionDriver>` exclusively inside `OutEntry::driver` on their assigned `out-mux-<k>`
shard (`driver_runtime.rs`). This includes `CodexAppServerDriver` (`codex app-server --listen
stdio://`, `HeadlessTransport::CodexAppServer`) wired onto `SessionChannel::DedicatedPipe`, while
preserving Codex's existing PTY + `notify` fallback when `headless = false`. There is **no driver
`Mutex`**, and `lock_order.rs` stays unchanged.

- **Priority-separated `DriverMailbox`:** `shutdown` (`AtomicBool`), `pending_tick_ms`
  (`AtomicU64`), `host_replies` (cap `MAX_INFLIGHT_HOST_CALLS = 32`), and `commands`
  (cap `MAX_PENDING_COMMANDS = 16`, returning `DriverBusy` → `ERR_BUSY` when full). Drain order per
  shard wake is `shutdown` → `host_replies` → `pending_tick_ms` → `stdout` (`64 KiB` budget) →
  `commands`. Full user command bursts can never starve `HostReply`, ticks, or `Shutdown`.
- **Deadlock-free `SessionChannel::DedicatedPipe` (`channel.rs`, `input.rs`):** `out-mux-<k>`
  **never** stops polling `stdout` `POLLIN`. `InputQueue::reserve_up_to` caps non-control writes
  at `STDIN_USER_SOFT_LIMIT = 2 MiB` (returning `WouldBlock` → `ERR_BUSY`) while reserving the
  upper `2 MiB` of `MAX_QUEUED_INPUT = 4 MiB` for control/RPC replies (preserving the empty-queue
  bypass for single large frames). `MuxEntry::stalled_since` tracks `WouldBlock` duration; the
  watchdog triggers `DriverMailbox::request_shutdown()` past `STDIN_STALL_TIMEOUT_MS = 30_000`.
- **Shared `SessionChannel::MultiplexedPeer(SharedServerHandle)` (`channel.rs`):** Opt-in per
  profile via `[acp] multiplex = true` (default `false` keeps `DedicatedPipe`).
  `SharedServerPool` shares one sandboxed pipe child (spawned via `PtyChild::spawn_pipes_with_sandbox`,
  never `spawn_own`) only across sessions with an identical `MultiplexKey` (`profile`,
  `transport`, `command`, `cwd`, `read_only_workdir`, domain-separated SHA-256
  `sandbox_policy_hash` including configured `sandbox_writable`/`sandbox_env`/`ro_mounts`/`deny_paths`,
  and domain-separated SHA-256 `env_hash` excluding per-session `PROTOAGENT_SESSION`). Any
  mismatch spawns a separate OS process. Outbound JSON-RPC request IDs are remapped to
  `"s{seq}:{local_id}"` (split on the first `:` so spoofed IDs like `"s2:1"` become
  `"s1:s2:1"`) while restoring exact original numeric/string `Value` IDs on reply. The
  connection-scoped `initialize` handshake runs once per shared server (`InitCacheState`,
  default `DEFAULT_INIT_HANDSHAKE_TIMEOUT = 10 s` or profile `handshake_timeout_ms`): concurrent
  callers coalesce, warm re-attaches replay the cached `result`, duplicate
  `initialized`/`notifications/initialized` notifications are suppressed while `initialized_gate`
  and the authoritative `InitializedSendState::Sending` barrier in both pre-check and commit of
  `write_stdin` prevent concurrent `thread/start` batches from overtaking `initialized`, send
  failures notify orphaned `InFlight` waiters with `-32000`, error responses reset to
  `NotStarted`, and timeout or last-waiter detach retires the uninitialized server so retries spawn
  a fresh PID.
  Server-to-client requests fail closed with `-32000` when unroutable or over cap (`128`);
  cross-session replies, duplicate reply IDs within one batch, and outbound notifications naming
  unowned or foreign `sessionId`/`threadId` values are rejected atomically with `PermissionDenied`.
  Each peer keeps permanent root session/thread routes (cap `16`, never evicted by child churn)
  separate from its `1024`-entry child/subagent LRU (refreshed on each routed frame, emitting a
  warning `CanonicalEvent::Notice` on eviction); companion child `sessionId`/`threadId` fields
  alongside `parentSessionId`/`parentThreadId` and Codex `collabAgentToolCall` links
  (`params.item.receiverThreadIds`, `params.item.agentThreadId`, `params.item.agentsStates` keys)
  bind as child routes (transitively flushing queued unbound child frames in strict arrival-order
  FIFO and marking them detached when their parent peer detaches). The Codex bare child `threadId`
  sole-peer fallback
  applies only when no other peer has ever attached to that server (`total_peers_attached == 1`)
  and no detached open RPC is in flight.
  Malformed frames are ignored without crashing siblings; oversized lines (`> 8 MiB`) propagate
  as sideband `CanonicalEvent::Notice` warnings. Shared server stderr and per-session
  `logs/<name>.stderr` (both lazily opened with `truncate(true)` and capped at `16 MiB` across
  restarts) are written strictly off-shard on `"stderr-mux"`; `logs/mux-server-<id>.stderr` is
  removed on server retirement, while `CanonicalEvent::Stderr` fans out to attached peers and
  recent stderr is appended to crash disconnect notices (zero blocking fs I/O on `out-mux-<k>`).
  Explicit-ID notifications arriving before `session/new` or `thread/start` reply are buffered in
  a bounded unbound queue (`256` frames / `1 MiB` / `30 s` TTL) and flushed in FIFO order before
  the binding response — never leaked to a sole surviving ACP sibling. On peer detach, ambiguous
  unbound frames received before any remaining peer's earliest in-flight open RPC (or all unbound
  frames when none is open) are purged. Detached peers' late RPC responses clear
  `detached_open_wire_ids`, record their result IDs in `detached_session_ids`, and purge any
  buffered unbound frames. Per-peer inbound queues are raw `VecDeque<u8>` buffers with no
  frame-count cap: `8 MiB` high-water / `6 MiB` low-water backpressure pauses shared stdout
  `POLLIN` when sole-attached or while a multi-peer consumer is actively draining (with a `50 ms`
  initial drain grace when first crossing `8 MiB`), so large bursts complete cleanly even with
  siblings attached; a multi-peer consumer making zero drain progress for `1 s` (vs `30 s`
  sole-peer) or crossing `16 MiB` is detached alone while preserving all already-accepted frames
  before `Disconnected` so healthy siblings are never starved.
  Shared `control_drain_active` and sibling backpressure flags on `SharedServer` cause healthy
  siblings to defer non-control writes in FIFO order during large control drains rather than
  terminating with `ProtocolFatal`. On leader exit, `DrainingExit` drains buffered stdout in
  bounded turns before `finish_server_exit` (`5 s` cap enforced unconditionally to prevent
  busy-spin / `50 ms` `WouldBlock` grace). Detaching one session preserves siblings and
  auto-replies `-32000` to its unanswered server requests; when zero sessions remain, the server
  stays warm until `IDLE_SERVER_TTL = 60s` and then shuts down cleanly, terminating and
  force-killing surviving process-group / session grandchildren on both idle shutdown and
  `stop_all_servers()` (even when the leader exited cleanly on `close_input()`). Shared-process
  crashes and stdin stall terminations fan out via the unified `reaper` / `ExitsState` to every
  attached session (ending in-progress turns cleanly with `TurnErrorKind::ProtocolFatal` and
  flushing `WireRing` off-shard on non-zero exit).
- **Crash-consistent `BlobStore` (`blobs.rs`):** Stores content-addressed blobs under
  `<logs_dir>/<session>.blobs/<sha256>` via unique temp file + `sync_data` + atomic `rename`.
  Enforces strict session-name and lowercase-hex SHA-256 allowlists, `MAX_BLOB_PUT_RAW_BYTES = 2 MiB`,
  and `MAX_BLOB_GET_LIMIT = 1 MiB`. `Manager::delete` and `Store::delete` remove both the
  session's `.blobs` directory and `.wire.jsonl` dump (`paths::session_logs` / `Store::data_files`).
  Global `GLOBAL_BLOB_CAP_BYTES = 512 MiB` GC runs on both `BlobPut` and `"blob-io"` spills (taking
  the running-session set at GC time), evicting **stopped** sessions oldest-first and never
  evicting blobs pinned by running sessions.
- **Split async I/O (`fs_workers.rs`) & ordered spill barrier FIFO:** Isolates a dedicated
  single-thread `"blob-io"` worker (`bounded(64)`, off-shard SHA-256 + atomic temp+rename for
  `DriverAction::SpillBlob`, live GC, and off-shard `WireRing` flushes) from a 3-thread
  `"fs-callbacks"` pool (`bounded(64)`, per-session cap `MAX_CONCURRENT_FS_CALLS = 16`).
  `FsReadTextFile` opens files via `protoagent_sys::open_regular_nonblocking` (`O_NONBLOCK` +
  `is_file()`) so FIFOs/devices fail fast without stalling the pool; `FsWriteTextFile` preserves
  existing file permissions across temp+rename. `FsPathPolicy` enforces strict allowlist
  containment (`cwd` + `additional_directories`, `read_only_workdir` write denial, denylist for
  `~/.ssh`, `~/.aws`, `~/.protoagent`, and `Holdout::hidden()`). `DriverMailbox` isolates
  `blob_replies` (`MAX_INFLIGHT_BLOB_REPLIES = 16`) from `host_replies` so `fs-callbacks` cannot
  drop or starve blob completions. While spills are in flight, `DriverRuntime` keeps
  `SpillBarrier`, coalesced `Feed`, and `Turn` items in one ordered FIFO
  (`MAX_PENDING_SPILL_EVENTS = 256`, `MAX_PENDING_SPILL_BYTES = 4 MiB`,
  `MAX_CONCURRENT_SPILLS = 8`), releasing only the ready prefix; overflow fails & drains in order
  before processing the triggering event so zero events are lost.
- **Non-blocking `terminal/*` host callbacks (`host_callbacks.rs`):** Gated on the profile's
  `enable_terminal_callbacks` (returns JSON-RPC `-32601` when `false` without spawning). Owns a
  per-session `TerminalManager` directly inside `DriverRuntime` on `out-mux-<k>` (zero
  per-terminal threads, zero `tokio`). `terminal/create` offloads blocking path validation,
  sandbox resolution, and `Command::spawn` onto the `"fs-callbacks"` worker pool (zero blocking
  fs syscalls on `out-mux-<k>`), counting `in_flight_creates` against
  `MAX_TERMINALS_PER_SESSION = 8` and honoring cooperative cancellation on shutdown. Enforces
  `MAX_TERMINAL_OUTPUT_BYTES = 4 MiB` (UTF-8-boundary ring truncation setting `truncated: true`)
  and `MAX_TERMINAL_WAITERS_PER_SESSION = 16`. Validates `cwd` and relative command paths via
  `FsPathPolicy` (rejecting `..`, symlink escapes, and denylist paths), blocks dangerous/secret
  caller env vars (`PROTOAGENT_*`, `LD_*`, `DYLD_*`, shell/socket vars, secret names), strips
  host LLM keys and control sockets (`ctl_sock = None`), mounts `additional_directories` via
  `ro_mounts` when `read_only_workdir` is `true` (emitting `--ro-bind` on Linux and
  `(deny file-write*)` on macOS Seatbelt), and fails closed if `read_only_workdir` is set without
  an OS sandbox. Commands spawn via `protoagent_sys::sandbox::wrap_exec_command_in`
  (`SandboxedCommand`, no `sh -c` interpolation) + `setpgid(0, 0)` — never `spawn_own`, so the
  single unified `reaper` thread reaps children into `ExitsState` and wakes `out-mux-<k>` via
  `Registry::watch_exit` (zero zombies). `terminal/output` bounds its JSON-escaped string body to
  `4 MiB` via `truncate_tail_for_json` (setting `truncated: true` if control-char escaping or UTF-8
  replacement trims leading chars), omits `exitStatus` while running, and returns
  `exitStatus: { exitCode, signal }` after exit; `terminal/wait_for_exit` returns top-level
  `{ exitCode, signal }` immediately if exited or when exit/`kill`/`release`/shutdown completes
  (falling back to direct shard delivery if `host_replies` is saturated). Process-group signaling
  decides on `killpg(pgid, None)` liveness plus a `pgid_dead` latch (probed immediately on reap)
  rather than pipe state: `terminal/kill` sends `SIGTERM` to `-pgid` and arms the `250 ms`
  `SIGKILL` escalation timer only if the group is still alive (covering descendants on `/dev/null`
  without signaling stale PGIDs); `terminal/release` and session shutdown (`stop` /
  `stop_all_running` / EOF) cancel in-flight creates first, then close and drain
  `DriverMailbox::terminal_creates` under its lock (rejecting late worker pushes so
  `SpawnedTerminal::drop` kills and unwatches them outside mailbox locks), `SIGKILL` still-live
  groups, close pipes, unwatch PIDs, and resolve pending waiters.
- **Ordered stdin write retry queue (`driver_runtime.rs`, `manager/reader.rs`):** When a large
  control/RPC reply (e.g. up to 8 pipelined `4 MiB` `terminal/output` replies) hits `WouldBlock`
  on `InputQueue`, `DriverRuntime` queues writes in strict FIFO order (`pending_stdin_writes`,
  capped at `64` items / `36 MiB` to accommodate 8 full `4 MiB` outputs plus headroom), defers
  `drain_commands` and queues non-control writes behind draining control replies without killing
  healthy sessions, retries on every `out-mux-<k>` poll pass (`NVAL_RETRY_MS = 5 ms`) and wake,
  and fails the session cleanly on queue overflow or fatal non-control write errors.
- **Zero-alloc redacted `WireRing` (`driver_runtime.rs`):** Per-session `256 KiB` RAM ring buffer
  (charging per-frame heap overhead so tiny frames stay strictly bounded) that short-circuits
  frames larger than `max_bytes` before cloning, scanning, or JSON parsing. For frames within cap,
  uses a zero-allocation ASCII case-insensitive byte-window scan (`eq_ignore_ascii_case`) before
  JSON parsing for `authenticate`, `token`, `secret`, `api_key`, `apikey`, `authorization`,
  `bearer`, `cookie`, `answers`, `password`, `passwd`, `private_key`, `private key`,
  `credential`, `auth_`, `_auth`, `x-auth`, and `auth` (redacting secret keys, `{name|key, value}`
  pairs including `auth` env/header names, and string values containing secret keywords or PEM
  private keys while preserving `"method": "authenticate"` and ordinary prose like
  `"Author: Alice"`). Valid oversized lines (`> 256 KiB`) are omitted without flushing. Redacted
  JSONL frames are flushed off-shard via `"blob-io"` to `<logs_dir>/<session>.wire.jsonl` (capped
  at `2 MiB`) on parse error, `-32603`/`-32700`, non-zero crash exit (including deferred reaper
  exits via `PendingExit`), or explicit `Request::FlushWireRing` (`protoagent doctor`).
- **Hot-path single-batch commit:** Adjacent `TextDelta`/`ThoughtDelta` coalesce via
  `DeltaCoalescer`, share one `ts_ms` per burst, pass through in-shard `PermissionPolicy::evaluate`
  (allowlist-first, auto-allowing/denying without a UI round-trip), `PricingCatalog` +
  `UsageAggregator` (`max_usd`), and TDD-safe `LoopDetector`. One `session.log` lock appends
  `scratch` (`log.flush()` only on semantic boundaries: `Init`, `PermissionRequest`, `Compaction`,
  `TurnEnd`, `TurnReplace`, `FeedReset`), applies events directly via `Feed::apply_event` (zero
  double JSON parse), and broadcasts once to `Hub`. `TurnRecoveryState` is marked dirty for
  coalesced off-shard persistence in `<home>/turn_recovery.json` on `registry-persist` (zero
  `atomic_write`/`fsync` on `out-mux-<k>`). Cold `attach_feed_snapshot` uses a bounded line-aligned
  4 MiB tail for driver sessions on large logs.

Log rotation happens in `append` when a segment overflows; there is no separate tick.
`RotatingLog::rotate()` updates `<id>.log.dropped` via `paths::atomic_write_nosync` so no `fsync`
runs while holding `session.log`.

## Session Lifecycle

```
create/ensure/fork ──► build_command (launch|resume|fork + assignment args)
                       → budgets::wrap_command → PtyChild::spawn(80×24, profile+request env)
                    │
              ┌─────┴──────┐
              ▼            ▼
        reader loop    reaper: exit code (signal → -sig)
              │ EOF
              ▼
        finalize: close active `.log` FD; write run to `*.stats.json`; signal `set_done`
stop: SIGTERM(group) → 5s → SIGKILL(group) → 3s
      headless: close stdin first → 5s (CLI flushes transcript and exits with 0), then as above
```

**Headless (experimental)** — `Assignment.headless`, for agents with `AgentCaps::headless` (Claude and
`agy`). Same path, except `PtyChild::spawn_pipes`: `sh -c` in its own session (`setsid`), stdin/stdout
are pipes, stderr goes to `logs/<name>.stderr` (capped at 16 MiB, removed on delete) and
line-by-line (capped at 64 KiB per line) into output as
`{"type":"protoagent_stderr","text":…}` (`feed::stderr_line`, at line boundaries, like input echo,
buffered in the 256 KiB bounded `Session::echo`):
the feed renders it as a Notice — for instance, Claude ignores `permissions.allow` in an untrusted
directory; Claude also gets `CLAUDE_CODE_ENTRYPOINT=sdk-protoagent`. Flags from
`AgentKind::headless_interactive_args` are appended to the command (for Claude: `-p --input-format
stream-json --output-format stream-json --verbose --replay-user-messages --include-partial-messages
--permission-prompt-tool stdio`; for `agy`: `--input-format stream-json --output-format
stream-json`); the assignment's first message is sent to stdin as a single NDJSON line
(`AgentKind::headless_user_message`) rather than an argument. Output is raw NDJSON in the regular
session log; `HeadlessStreamScanner` (`reader.rs`) intercepts `init` on the fly (`conversation_id` for
`agy` / `session_id` for Claude → immediately writes `agent_session_id` to `Session` and the
assignment without waiting for discovery) as well as turn start/end events (`Event::Submit` /
`Event::TurnEnd` in `turn.rs`). `Request::Input` writes to stdin. An agent that does not echo its
own input lines (`AgentCaps::echoes_input` = false, currently `agy`) gets echo from the daemon:
`Session::queue_echo` buffers the line, and `record_output` inserts it only at a line boundary,
before the next agent output (including the initial assignment message). Control requests
(`Request::Control`) require `AgentCaps::control_requests` (Claude). Permissions: for Claude with
`--permission-prompt-tool stdio`, sessions launched in bypass mode (including
`--permission-mode bypassPermissions`) or unattended pipeline steps evaluate non-interactive
`can_use_tool` prompts through `PermissionPolicy::evaluate`: `AutoAllow` / `AutoDeny` verdicts
reply directly via `control_response` (never auto-answering `AskUserQuestion` or `ExitPlanMode`,
and falling back to `Session::asks` if the child stdin write fails or no live child is attached).
Otherwise (or on `AskHuman`), `can_use_tool` puts `request_id` into `Session::asks` and
emits `Event::Prompt` in `turn.rs` (session waits); `Request::AnswerPermission` writes the CLI reply
(`allow`/`deny`, object verbatim) to stdin as a single `control_response` and clears the wait — at
most once; the daemon rejects a cancelled (`control_cancel_request`) or already-answered prompt.
Outbound control requests to the CLI go through one path, `Request::Control` → `Manager::control`:
the daemon forwards only subtypes in `CONTROL_SUBTYPES` (each verified with a live run first),
assigns its own `request_id`, waits for a `control_response` with the same id (`Session::replies`, up
to 10 s), and returns its `response` to the client. Currently supported: `interrupt`, `initialize`
(can be sent at any time and repeatedly), `set_model`, `set_permission_mode`, `get_context_usage`,
`rewind_files`; adding a new one is one entry in the list. `interrupt`: the CLI aborts the turn
(`result` with `error_during_execution`) and cancels its own prompts, while the process and session
stay alive. Claude hooks work here too: busy/idle in `turn.rs` behave just like in PTY. One agent
conversation (`agent_session_id`) — one process: the CLI itself takes no lock and silently forks the
transcript on two `--resume` calls, so `spawn_session` rejects if that id is already running in
another session (PTY or headless). Fork (`fork_from`) with `Assignment::fork_at` adds
`--resume-session-at <uuid>` to the profile template (Claude only): conversation up to and including
that message, verified with a live run. The headless session feed (`Session::feed`,
`core::feed::Stream`) is built from the entire log on the first `Attach { feed: true }` and
subsequently fed by output under the log lock, so snapshot and subscription see the exact same
bytes; keeps the last `FEED_ITEMS` (2000) items.

```
ensure: running → as-is; stopped → start with O_APPEND (log/history are NOT erased),
        resume with the same agent session id if the agent saved it
```

Statuses: `running | stopped | failed | restarting`.

In `Session::finalize_with` (`registry.rs`), `user_stopped`, `exit_code == 0`, and interactive PTY
`SIGINT` (`!self.headless && protoagent_protocol::is_sigint_exit(exit_code)`, i.e. `-2` / `130`)
resolve to `Status::Stopped`, while headless `SIGINT` without `user_stopped` and all other
non-zero or signal exits resolve to `Status::Failed`. The raw `exit_code` is always passed
unmodified into `set_status` / `SessionInfo`, attach `Status` events, and `*.stats.json`, so
pipeline `StepKind::Run` steps (which check `exit_code` directly) still fail on `SIGINT`.
`protoagent_protocol::EXIT_UNKNOWN` (`-1`, written by `load_persisted` on daemon restart, reaper
exit-wait timeout, and peer disconnect) is reserved as an unknown-exit sentinel and is not decoded
as `-SIGHUP` (`129` still maps to `SIGHUP`).

**Halt** (`Request::Halt`, `Manager::halt`): "stop all work". `on` — file `<home>/halted` is written
under `spawn_lock`, all running sessions are stopped in parallel; while the file exists,
`spawn_session` rejects any launch (create, ensure/open, restart, resume-on-start, pipeline steps,
move). The file survives daemon restarts. `off` — the file is deleted. Clients see the flag in
`Health::halted`; toggling the flag bumps `projects_gen`.

## Daemon Startup and Shutdown

- `ensure_home` (private home) → `flock daemon.lock` (a second daemon will not start)
  → live socket = error, stale socket is removed → `sys::become_subreaper()` (Linux:
  `PR_SET_CHILD_SUBREAPER`; macOS has no subreaper — see macos.md).
- `sessions.json`: all `running` → `stopped`, screen is restored from the log tail
  (512KB); after bind — resume-on-start in a separate thread.
- `SIGTERM`/`SIGINT`: `Manager::shutdown_gracefully` latches `shutdown`, synchronously persists
  `sessions.json` (with `running` sessions for resume-on-start) and any debounced
  `turn_recovery.json` via `atomic_write_durable`, flushes live driver `WireRing`s, stops all
  running sessions in parallel, flushes every session's `RotatingLog` `BufWriter`, drains queued
  `"blob-io"` wire-ring writes, closes `ctl.sock` listeners, and removes the daemon socket.

## Isolation (see PLAN 4.5)

- Subreaper — orphaned grandchildren are reparented to the daemon and reaped by the reaper.
- Profile budgets — command wrapper (`core::budgets::wrap_command`):
  `systemd-run --user --scope` (memory+pids delegated) → `prlimit --nproc`
  → unlimited. Mode is reported in health: `budget_mode: cgroup|prlimit|none`.
- Lagging subscriber: queue > `LAG_LIMIT` (4MB) → evicted with a lag flag so `drain_attach_hub` stops
  immediately without draining stale queued frames, socket closed; client reconnects with cursor
  (Gap + tail). Producer never waits.
- Session that does not read its input (`input.rs`, `inv_deaf_session.rs`): callers reserve room and
  queue, they never write to the agent themselves. Queue full → an attached client's input is parked
  and its socket is not read until there is room (backpressure, nothing is lost; a hangup is still
  noticed); `Input`, `SessionPermission`, `Control` and the like fail at once with "the agent is not
  reading its input". A refused message leaves no trace: no turn event, a permission question stays
  open. Success means "queued": an agent that dies with input queued loses it.
  The PTY master and stdin pipes are non-blocking: reads wait in `poll` (`pty.rs` `PolledIo`) and
  writes are multiplexed on the shared `input-mux` thread (`input.rs`) via `nix::poll::poll`. A
  blocked write to a PTY is not woken on Linux when the agent dies; non-blocking `poll` ends the
  session's input entry on hangup or drop even if a process that left it still holds the other end.
- One client gets at most `ATTACH_READ_PASS` bytes and `ATTACH_FRAMES_PASS` frames of its attach
  input processed per turn of the event loop, then the others have theirs.
- Post-handshake socket writes (control replies, `Watch` updates, `Attach` tail/live frames) are
  bounded by `WRITE_TIMEOUT` (10 s) so a stalled client cannot pin connections forever; idle
  readers keep read timeouts disabled.
- Planned: OOM status via `memory.events`, `cpu.weight`, runaway detection.

## Persistence

- `sessions.json` (v1 format, frozen) and `turn_recovery.json` are written via
  `paths::atomic_write_durable` (file `fsync` + rename + parent-dir `fsync`); a corrupted file is
  moved aside to `.bad` and never overwritten.
- `Registry::persist()`, `persist_debounced()`, and `persist_now()` do not bump `projects_gen` or
  wake watchers; project-data mutations emit `projects_changed()` explicitly (`assignments.rs`
  outside `assign_lock`, `finalize_session`, `run_start`, `Engine::write_run`, and
  `delete_run_files`), while session-only lifecycle changes emit `Registry::notify()`.
  Turn start (`in_progress_turn = true`) persists immediately on `registry-persist` so `kill -9`
  mid-turn reconciles with `TurnReplace`; clean turn ends (`in_progress_turn = false`) are
  debounced (`PERSIST_DEBOUNCE_MS = 2_000`) and flush immediately on `fail_refused_write`, session
  shutdown/EOF, `Registry` drop, and daemon `SIGTERM`/`SIGINT`. `Registry` declares
  `persist_worker` before `sessions` and separates `PersistWorkerInner` from the drop handle so
  dropping the last `Registry` wakes, flushes, and joins `registry-persist` without leaking.
- Resume policy: `auto` by default; `PROTOAGENT_RESUME_ON_START=manual`
  disables it. Assignment deleted → session is not restarted.

## Waiting for User

"Waiting" is set by BEL, OSC 9/99/777, **OSC 7501** (Program Status Protocol) in agent output, and
agent hooks; it is cleared by user input, turn end, OSC 7501, and hooks. On probe `ESC ] 7501 ; ?`,
the daemon replies to the PTY with the capabilities string (`extract::OSC7501_REPLY`) and maps
`state=working|blocked|done|idle|error|clear` to `turn::Event` (`reader.rs`) — this is how `agy`
(`AGY_CLI_OSC7501=on`), Claude Code ≥ 2.1.295, and any future OSC 7501-capable agents work. The sole
owner of state is `Turn` (`turn.rs`): signals arrive as events (`Session::on_turn`), while
`SessionInfo.idle` / `idle_since` / `waiting_since` / `waiting_msg` are not stored anywhere — they
are populated by the `Turn::project` projection in every `snapshot()`. Pending prompts are keyed by
the requester: the main agent's prompt is closed by its turn end (`Stop`); a subagent's prompt
(`agent_id`) by its `SubagentStop`, `PermissionDenied`, or user reply; a teammate
(`worker_permission_prompt`) and background agent (`agent_needs_input`) only by a reply. Agent
hooks invoke `protoagent hook` (bounded to 1 MiB, lossy UTF-8, always exits `0` even on missing
socket or oversized/malformed input): the CLI forwards the hook JSON verbatim (`Request::Hook`), and
`Manager::hook` routes it through `hooks.rs` with the session's live `profile_name` hint across
`claude`, `codex` (14-event TOML hooks alongside legacy `notify`), `gemini`, `qwen`, `kimi`,
`cursor`, and `vibe` (`cline` is intentionally skipped because upstream Cline `3.0.77` ignores
`CLINE_HOOKS_DIR`). Parsing enforces strict per-agent event and `session_id` allowlists, strict profile-hint isolation
(a known profile never accepts foreign hook formats, and `cline` short-circuits to no-op),
subagent lifecycle isolation (child submit emits no signal; child stop/failure/interrupt emits
`AgentDone` without idling the main turn), unknown/extra field tolerance, secret redaction before
storing turn messages or logging (`redact_for_log`; `TurnEnd` keeps only a redacted closing question
line or `""`, and `Prompt` keeps only the redacted first line so unused reply text never enters
`Turn`, `[turn]` logs, or legacy `Notify`), and logs `follow_session_id` errors without
dropping the turn event; run `protoagent hooks config <agent>` to generate a fail-safe config
snippet for agents without CLI hook injection. For a daemon without `Hook`, the CLI delegates
`hook_fallback` to the same redacted core parser and sends legacy `Notify`.
The event log consists of `[turn]` lines in the daemon log.
The daemon puts `PROTOAGENT_SESSION=<name>` into the session's environment: `notify` and
`handoff` use it to find their session. Session screen without attach — the `screen` request
(last lines as styled text; grid size is unchanged).

## Triggers

`triggers.rs`: the `trigger-loop` thread starts with the engine and turns queue items into runs
through `Manager::run_start`. The file format is in core.md, "Triggers".

Each tick goes over the recent projects (`recent.json`, up to 20: a project that drops off the list or is
forgotten has no intake). A project is skipped while its `triggers.toml` is untrusted or
invalid, while work is halted (`Request::Halt`), or while `.protoagent/PAUSE` exists. A due
trigger is then handled in this order:

1. **Limits**, checked before the poll and again before every start. They look at all runs of the
   project, those started by hand included:
   - `max_concurrent_runs`: runs that are not `done`, `failed` or `aborted`. A run paused for the
     human holds its slot. Separately, pipeline execution enforces optional node- and
     pipeline-level `max_concurrent_agents` (in `<home>/config.toml` or pipeline TOML) on active
     local agent steps (`Running` + in-flight `OpenStep`, excluding `Done`) via a FIFO wait queue
     without throttling shell, gate, or remote steps.
   - `max_consecutive_failures`: the last settled runs that failed in a row; a run paused on a
     failed step counts, an aborted one is ignored. Replaying or deleting the failed runs, or a
     run that ends `done`, closes the breaker.
   - `daily_max_usd`: `metrics::aggregate` over the runs with activity on the current UTC day. A
     run that began earlier counts in full. A step that reports tokens but no cost is priced by
     its `model`; without a `model` it counts as 0. The limit stops new runs, not those under way.
   - `serial` (**Refinery**): no unfinished run of any pipeline the trigger names.
2. **Poll** (`TriggerSource`): GitHub issues or PRs, Linear issues, cron, or local wave packs
   (`local_waves`). The GitHub client is
   cloned out of `Manager.github` and the Linear key is read from `.env.proto`, so no lock is held
   during a request. With less than `RATE_FLOOR` of GitHub's budget left, both GitHub sources
   wait for its reset.
3. **Pick**: oldest first, skipping an item whose URL is already the `ticket` of a run of one of the
   trigger's pipelines, in any state. This survives a restart. To try an item again, replay its run,
   or delete the run and, with `claim = "branch"`, its claim branch on `origin` too: while that
   branch exists, the claim is declined. After a decline the next try is up to an hour later.
   A poll sees only the 100 oldest items of a GitHub or Linear queue.
4. **Claim** (`ClaimStrategy`), only if the pipeline parses and is trusted. `claim = "branch"`
   creates `pa/issue-<N>`, `pa/pr-<N>` or `pa/cron-<id>-<slot>` on `origin` from its default
   branch. The push has an empty `--force-with-lease`, so it only ever creates: a plain push also
   succeeds for a second claimer ("up to date"). It pushes no tags or submodules. A push that times
   out is killed with its helper processes. The run still works on its own branch, and
   nobody deletes the claim branch. An item claimed elsewhere is tried again after an hour.
5. **Start**: the task is the item's key, title, URL and body; the URL becomes `Run.ticket`.

Cron slots are in UTC. Slots missed while intake was blocked or paused become one run if the last
is under a day old; slots missed while the daemon was down are dropped.

For `local_waves`, `trigger-loop` scans queued packs (`<dir>/<slug>/queue.json`, default
`.protoagent/changes`), ignoring draft packs without `queue.json` and paused entries. It starts the
next `pending` wave (`wave-<N>.md`) per pack only after earlier waves (`>= from_wave`) have a
`done` run; a `running`, `paused`, `failed`, or `aborted` wave blocks later waves of the same pack
without blocking independent packs. The raw `wave-<N>.md` text is passed verbatim as `task.md` so
line 1 remains the PR title, and `Run.ticket` is set to `wave:<slug>/wave-<N>`. Symlinks escaping
`<dir>` and oversized files are rejected with a warning.

Why a project or trigger starts nothing is logged to the daemon log when the reason changes.
If the daemon dies between a claim and its run, or a push created the branch but timed out before
the answer came, the item stays claimed: delete its branch.

Item text comes from whoever can open an issue or PR and reaches the agent as its task. On a
public repository set `label` to one only maintainers can add; draft PRs are listed too, so a
Refinery needs it as well.

No request trusts or changes triggers. `protoagent triggers trust` and
`protoagent pipelines trust <name>` write trust records themselves and refuse to run in a protoagent
session; a step's `ctl.sock` accepts only `ClientRole::Step` requests, and a sandboxed step cannot
reach `~/.protoagent/trusted/`.

Control requests `IntakeStatus` and `IntakeAction` are dispatched on `rpc-io` (`server/dispatch.rs`,
`worker_pool.rs`) and denied on `ClientRole::Step` (`ctl.sock`) with `ERR_DENIED`:
- `Manager::intake_status` is strictly read-only: it combines `triggers::preflight` (using
  `roles::load_readonly`), live `IntakeTelemetry` written by `trigger-loop` (`last_tick_at`,
  per-trigger `last_polled_at` and `last_note`), breaker (only when `triggers.toml` parses) and UTC
  daily-spend calculations (sharing `spent_today` with `trigger-loop`), and enriched wave packs via
  `waves::resolve_waves_dir` + `waves::project_pack` + `waves::run_report_presence`, sorted by
  `(priority, enqueued_at, slug)`. When queued wave packs exist with a valid `triggers.toml` lacking
  any `local_waves` trigger, it reports `Blocked` with `triggers::no_local_waves_finding()`.
- `Manager::intake_action` serializes mutations under the leaf mutex `Manager::intake_lock` and
  supports only `PauseIntake`/`ResumeIntake` (`.protoagent/PAUSE`) and
  `PausePack`/`ResumePack`/`RemovePack` (`queue.json`, rejecting invalid slugs, symlinked pack
  directories, and non-regular or escaping paths/symlinks), scanning all deduplicated `local_waves`
  directories so unqueued drafts or per-dir resolution errors do not shadow queued packs in other
  directories, and refusing ambiguous matches across multiple directories; bumps
  `Registry::projects_changed()` on success.

## Health API

`health()` → `pid`, `budget_mode`, `sessions`, `zombies` (session leaders in
Z state), `daemon_rss_kb`, `halted`, and optional `runtime: RuntimeMetrics` (populated by
`server/dispatch.rs` from `tokio::runtime::Handle::metrics()` — `num_workers`, `num_alive_tasks`,
`global_queue_depth` — plus `worker_pool.rs` `rpc_fast_*` / `rpc_io_*` queue depth and in-flight
counts; zero `tokio_unstable` flags). Per-session metrics (`rss_kb`, `peak_kb`, `pids`,
`cpu_ms`, `cpu_pct`, `disk_*`, `shmem_kb`, `scope`, `tmp_*`, `out_bytes`) are
in `SessionInfo` of `list` / `watch` responses. Machine-wide load is the `machine` request.
Displayed in the UI.

## Tests

- Unit (in src): log (tail, cursor across rotations), screen (snapshot), registry, fs (read,
  listing, mutations, project creation), manager (`build_command`).
- Unit, `triggers/tests.rs`: the intake loop with mock sources and claims (trust, Halt, PAUSE, limits,
  Refinery), and `GitBranchClaim` against a local bare repository.
- `crates/daemon/tests/`: `e2e.rs` (lifecycle, echo, resume, attach by
  cursor), `assignments.rs`, `assignment_worktree.rs`, `projects.rs`, `roles.rs`, `watch.rs`,
  `error_codes.rs`, `attach_modes.rs`, `attach_lag.rs`, `daemon_lock.rs`, `damaged_state.rs`,
  `reaper_own_children.rs`, `waiting.rs` (notify), `screen.rs`, `machine.rs`, `github.rs`,
  `github_no_token.rs`, `node_tunnel.rs`, `pipeline.rs`, and `run_steps.rs` (pipelines),
  `throughput.rs` (ignored).
- 4.5.7 invariants: `inv_flood.rs` (1GB output → RSS within budget), `inv_slow_client.rs`,
  `inv_deaf_session.rs` (agent not reading its input), `inv_kill9.rs` (0 zombies), `inv_daemon_kill9.rs` (restart + resume),
  `inv_many_sessions.rs` (100 sessions), `inv_runaway_cpu.rs`.
  `inv_flood`, `inv_many_sessions`, and `inv_slow_client` are heavy — `#[ignore]`, excluded from
  regular `cargo test --workspace`; they are run by `scripts/ci.sh` / `scripts/ci-linux.sh` or
  `cargo test -p protoagent-daemon --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored`.
- 30-minute soak — not automated.

## Perf Budgets

| Metric | Target |
|---|---|
| keystroke → PTY write | < 1ms |
| PTY chunk → subscribers | < 5ms (`throughput.rs` measures the stream up to the client) |
| daemon RSS, 10 active sessions | < 80 MB (`inv_many_sessions.rs`, `inv_flood.rs`) |
| CPU with 3 streaming sessions | < 3% of a core (no test) |
