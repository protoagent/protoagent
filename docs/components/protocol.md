# Component: `protocol` — wire protocol v2

Milestone: M1 (framing+handshake+cursor), then watch, assignments, error codes / M6 (TLS, subscriptions, compression)
Dependencies: serde, serde_json, thiserror, anyhow, crossbeam-channel, libc; zstd (M6)

## Purpose

The sole communication language between daemon ↔ clients (CLI, UI). Requirements:
(1) remote-ready: framing, cursor, auth field, subscriptions; (2) cheap on the
hot path (output streaming — thousands of messages/sec per session).
`client.rs` — blocking client (`Connection`, `AttachStream`, `WatchStream`,
daemon auto-start).

## Operating mode (single)

| Transport | Framing | Used by |
|---|---|---|
| unix socket (M1) / TCP+TLS (M6) | u32-LE length-prefix + flags | all clients (Rust) |

Single codec; line-delimited v1 is not supported.

Handshake as the first frame: client sends `Hello{proto, client, auth}`, server
replies `HelloAck{proto, server}`. `proto != PROTO_VERSION` (2) → ack with
`server: "incompatible (want 2)"` and connection closes. `auth` is ignored for now (M6).

`HelloAck.caps` (optional, since #614): which of the requests named in
`protoagent_protocol::cap` this daemon knows — including `assignments`, `linear`, `hook`,
`read_file`, `write_file`, `move_read_packed`, `watch_delta`, `project_secrets`, `node_config`, `handoff_verdict`, `run_replay`, `step_start`, `acp`, `intake_status`, etc. (see `cap::ALL`). Absent (an older daemon) means "unknown": the client sends the request and falls
back on `is_unknown_request`. Present, a missing `cap` name means the daemon lacks that request:
`Connection::lacks(cap)` lets the client take its fallback without sending it. The list covers
only names defined in `cap`; it says nothing about other requests. Other `is_unknown_request`
fallbacks (e.g. `client/moves.rs`, the UI's `list_dirs`) have no name and keep
try-then-fallback. Wrapping a new request in `lacks()` requires adding its `cap` constant and its
name to `cap::ALL` first (pinned by `hello_ack_caps_wire_shape`).

## Actual messages (v2, `crates/protocol/src/{requests,types,wire}.rs`, re-exported from `lib.rs`)

Request — JSON frame `{"id": N, "action": "<snake_case>", ...params}`:

```
list | health
create  {name, profile, workdir, env}
ensure  {name, profile, workdir, session_id?, env, fork_from?}  // create-or-resume, O_APPEND log
stop | delete | artifacts {name}
read_file {path, offset, len}        // chunk of node file up to READ_CHUNK (1 MB), base64 (`FileChunk`)
write_file {path, data, expected_mtime_ms?} // atomic write of node file up to MAX_WRITE_FILE (2 MB), base64, returns `FileEntry`; on mtime mismatch — `ERR_CONFLICT`
list_files {path, offset?, limit?}   // node directory entries with metadata (`FileListing`, limit `LIST_FILES_LIMIT = 2000`)
stat_file {path}                     // metadata for one path on node (`FileEntry`, via `symlink_metadata`)
create_dir {path}                    // create directory on node
rename_path {from, to}               // rename/move (without overwriting existing `to`)
delete_path {path, recursive?}       // delete file/symlink/directory (refuses `/` and `$HOME`)
find_files {root, limit?}            // recursive project file list (`FindFilesResult`, respects `.gitignore`)
search_files {root, query, case_sensitive?, regex?, include_glob?, limit?} // substring/regex search across project (with glob filter) or inside a single large file (`SearchFilesResult`)
replace_in_files {root, query, replacement, case_sensitive?, regex?, include_glob?, paths?} // atomic replace across project (`ReplaceFilesResult`)
git_file_diff {path}                 // changed lines of file relative to `HEAD` (capped at `GIT_DIFF_MAX_LINES = 10_000`, `lines_truncated`) and bounded unified diff (`GitFileDiffResult`)
git_repo_status {root}               // repository working tree statuses (`M`/`A`/`U`/`D`/`R`) (`GitRepoStatusResult`)
git_revert_file {path}               // revert tracked file to `HEAD` (`git checkout HEAD -- <file>`)
halt {on}         // on: kills all sessions and forbids any launch until halt {on: false}; flag is in health.halted
restart {name, profile?} | signal {name, sig}
input {name, data} | resize {name, cols, rows}
assignment_new    {workdir, spec: NewAssignment, start, fork_from?}
assignment_open   {workdir, key}
assignment_update {workdir, key, patch: AssignmentPatch}
assignment_delete {workdir, key}
assignment_order  {workdir, ids}    // manual session order (`assignments/.order.json`); project lists follow it, new ones on top
projects                             // General + recent projects with assignments
project_forget {workdir}             // remove project from recents; folder and data stay
assignments {workdir}                // assignments of a single project as stored (what CLI needs)
project {workdir, open?, summarize?} // project: assignments, artifacts, stats, profiles, roles, session branches, summaries, config (`core::project_config::ProjectConfig`); open → into recents; summarize → node summarizes quiet sessions
set_project_secret {workdir, key, value?} // cap `project_secrets`: write-only atomic `0600` update or clear (`value: null`) in `<workdir>/.env.proto`; returns `Vec<IntegrationStatus>` without secret values
github {urls?, heads?: [{cwd, branch}], focused?}  // PR/issue status, computed by node with its token
github_pr {url}                      // mergeability, method, failed Actions job — fresh
github_merge {url, head_oid}         // merge with node token, only at this head (irreversible)
github_ci_log {url, lines}           // failed job and tail of its log, terminal-safe
machine                              // node machine load: Machine (gauges on card)
pipelines {workdir} | runs {workdir} // pipeline.md §6
run_start {workdir, pipeline, task, trust?, headless?}
run_action {workdir, run, verb, reason?}  // verb: approve|reject|retry|skip|pause|resume|abort
run_replay {workdir, run, step, feedback?} // run again from step index `step`; requires cap `run_replay` (pipeline.md §4.1)
run_delete {workdir, run}
intake_status {workdir}              // cap `intake_status`: live trigger-loop health + enriched wave packs (`IntakeStatus`); returns `Ok(None)` from client on older daemons
intake_action {workdir, intake_action} // cap `intake_status`: `IntakeActionKind` (`pause_intake|resume_intake|pause_pack|resume_pack|remove_pack`); never grants trust, denied on step `ctl.sock`
handoff {name, blocked?, verdict?}    // `protoagent handoff` from a step session; `verdict: {ok, findings?}` requires cap `handoff_verdict`
notify {name, kind, message?}        // agent hook: kind wait|stop|clear (daemon.md, "Waiting for user")
screen {name, lines}                 // last screen lines of session: [ScreenLine], segments {text, fg?, bold?…}
activity {workdir, key}              // assignment transcript by turns: [core::activity::Turn] | null
move_plan {workdir, key}             // move, step 1 on source node: MovePlan, changes nothing
move_export {workdir, key, to}       // step 2: stop, WIP commit of dirty worktree, package → MovePackage
move_read {token, name, off}         // ≤ MOVE_CHUNK (512 KB) bytes of package file: Vec<u8>, empty at end
move_write {token, name, off, data}  // write chunk of package file on target node
move_read_packed {token, name, off}  // ≤ MOVE_CHUNK_PACKED (2 MB) bytes of package file: deflate + base64 (pack_chunk)
move_write_packed {token, name, off, data} // move_write with data from pack_chunk (cap `move_read_packed`)
move_import {workdir, package}       // final step on target: unpack, start; new assignment
step_start {package}                 // run a pipeline step for another node: StepPackage {token, remote, head, snapshot, run}, files sent before with move_write (cap `step_start`; fleet.md)
step_poll {token}                    // StepReport {phase: working|done|failed, waiting?, reason?, verdict?, cost_usd, input, output, files?}; files → move_read
step_drop {token, discard?}          // the asking node is done: delete the step's run and worktree (discard) or only abort it
watch                                // connect → SessionsUpdate stream (legacy full-list)
watch_delta                          // connect → WatchDeltaFrame stream (cap `watch_delta`)
session_permission {name, request_id, decision} // semantic permission reply (`Allow`, `Deny`, `SelectOption`)
session_control    {name, control}              // semantic control (`SetConfigOption`, `Steer`, `Compact`, `Authenticate`, `ElicitationReply`, `ExtCommand`, ...)
session_prompt     {name, text, images?}        // cap `acp`: structured ACP/RPC prompt via `DriverMailbox` (returns `ERR_BUSY` when command queue or 2 MiB stdin soft limit is full)
blob_put           {session, mime, data_b64}    // cap `acp`: upload blob <= 2 MiB raw onto `rpc-io` (`BlobStore`), returns `BlobRef`
blob_get           {session, sha256, offset, limit} // cap `acp`: fetch blob slice <= 1 MiB on `rpc-io`, returns `BlobSlice {sha256, offset, total_bytes, eof, data_b64}`
flush_wire_ring    {name?}                      // flush live redacted `WireRing` buffer(s) off-shard via `blob-io` to `{name}.wire.jsonl` (used by `protoagent doctor`; falls back on `is_unknown_request`)
attach  {name, after_off, feed?, mode?} // connect → output stream (mode: interactive|read_only|follow; omitted when interactive)
```

Response — `{"id", "ok", "error"?, "code"?, "data"?}`. `data` for create/ensure is
`SessionInfo` (including `agent_session_id`: id assigned by the profile at
launch, e.g. `claude --session-id`, and session metrics); for `assignment_*` —
the assignment as written by the daemon; for `projects` / `project` —
`core::project::ProjectSummary` / `ProjectSnapshot` (clients do not read project files themselves);
for `github` — `core::github::View` (`viewer {login, source}`, `problem` — `{"kind":"no_token"}` /
`bad_token` / `unreachable` + `detail`, `rate`, `entries` by target key, `remotes`),
for `github_pr` — `PrDetail`, for `github_ci_log` — `CiLog {job, tail}`; for `assignments` —
`Vec<core::store::Assignment>`; for `pipelines` — pipelines with parse errors, for `runs` —
`Vec<core::pipeline::Run>`, for `run_start` — `Run` (formats — pipeline.md); for `machine` — `Machine {cpu_pct, cores, mem_used, mem_total, disk_used, disk_total, disk_path, load1, uptime_s, agents}` (bytes; `cpu_pct` 0..100 across the whole machine, average since last `machine`, on first call — over ~1 s; `disk_path` — node's PROTOAGENT_HOME; `agents` — running sessions; 0 for anything the OS does not provide); GitHub error — as text in
`error`. Tokens never travel over the protocol in either direction. `code` is a machine-readable error kind
so clients don't parse text: `ERR_NOT_FOUND = "not_found"` (session missing), `ERR_UNTRUSTED =
"untrusted"` (`run_start` of a pipeline whose commands a human hasn't confirmed: text lists the commands,
retry with `trust: true`), `ERR_CONFLICT = "conflict"` (`write_file`, if `mtime_ms` of the file on
disk changed since it was opened), and `ERR_TOO_LARGE = "too_large"` (serialized reply exceeded `MAX_FRAME`; connection stays open),
`ERR_UNSUPPORTED = "unsupported"` (recognized request not yet implemented), and `ERR_BUSY = "busy"`
(bounded driver command queue full or non-control stdin reached `STDIN_USER_SOFT_LIMIT = 2 MiB`);
on client — `DaemonError` / `is_not_found()` / `is_conflict()` / `is_too_large()` / `is_unsupported()`. Unparseable request → response with `id: 0`. `list_files`, `find_files`, and
`git_repo_status` also apply a 2 MiB estimated JSON byte budget so large listings stay below `MAX_FRAME`.
- `health` returns `Health { pid, budget_mode, sessions, zombies, daemon_rss_kb, halted, runtime? }`.
  Optional `runtime: RuntimeMetrics` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
  reports stable Tokio network-edge metrics (`num_workers`, `num_alive_tasks`, `global_queue_depth`)
  and dual-lane `worker_pool.rs` counters (`rpc_fast_queue_depth`, `rpc_fast_in_flight`,
  `rpc_io_queue_depth`, `rpc_io_in_flight`). Older daemons omit `runtime` (reads as `None`).

`ok` to `input` means "queued": the agent may not have read it, and loses it if it dies first. An
agent that is 4 MB behind gets no more: `input`, `session_permission` and `session_control` then fail
at once with "the agent is not reading its input" and leave no trace, so they can be sent again.

### Canonical ACP/RPC Event Stream (`crates/protocol/src/events.rs`)

Wave 0A adds frozen v1 canonical wire DTOs directly in `protoagent-protocol` (`ARCH-01`: zero
`protocol -> core` dependency):

- `CanonicalEnvelope { v, proto, ts_ms, scope_id?, event }` with hand-written `Serialize` /
  `Deserialize` (flat object, no `#[serde(flatten)]` / `Content` buffering, out-of-order `data`
  before `event`, `Box<RawValue>` for `Ext`, `serde::de::IgnoredAny` → `CanonicalEvent::Unknown`).
- `SessionCapabilities`, `TokenUsage` (`UsageScope::{TurnDelta, SessionCumulative}`),
  `TurnErrorKind`, `PermissionScope`, `PermissionOption`, `NormalizedConfigOption`,
  `AuthMethod`, `PlanEntry`, and `SlashCommandInfo`.
- `AgentKind::Acp`, `ACP_CAPS`, `HeadlessTransport`, `BlobRef` (`BLOB_PREVIEW_BYTES = 2 KiB`),
  and `cap::ACP = "acp"`.
- ACP-only `PermissionDecision::SelectOption` and `SessionControl::{SetConfigOption, Steer, Compact,
  Authenticate, ElicitationReply, ExtCommand}` return `Value::Null` from `to_legacy_claude()`.
- `CodexAppServerDriver` (`crates/core/src/driver/codex_rpc.rs`) emits the same canonical
  `protoagent_acp_v1` events for `codex app-server --listen stdio://`. Note the verified wire
  quirk: `codex app-server` omits `"jsonrpc": "2.0"` on all messages, so outbound frames omit it
  and inbound decoding accepts frames with or without `"jsonrpc"`.
- `PiRpcDriver` (`crates/core/src/driver/pi_rpc.rs`) emits the same canonical `protoagent_acp_v1`
  events for `pi --mode rpc`: strict LF-only framing (`U+2028`/`U+2029` preserved), `get_state`
  handshake followed by `get_available_models` and `get_commands`, `agent_settled` turn boundary
  (unless `prompt` returns `disposition: "handled"`), `has_approval_gate = false`, and
  `extension_ui_request` / `extension_ui_response` bridging with `WireRing` redaction of
  `extension_ui_response.value` and `extension_ui_request.prefill`.

### Semantic Session Control (`cap::SEMANTIC_CONTROL`)

Headless permission replies and session control commands use agent-agnostic protocol enums in
`crates/protocol/src/control.rs`:
- `PermissionDecision` (`Allow { updated_input, remember }`, `Deny { message, interrupt }`) sent via
  `Request::SessionPermission`.
- `SessionControl` (`Interrupt`, `Initialize`, `SetModel`, `SetEffort`, `SetPermissionMode`,
  `GetContextUsage`, `RewindFiles`, `FileSuggestions`, `SetMaxThinkingTokens`, `McpStatus`,
  `StopTask`) sent via `Request::SessionControl`.

The daemon translates both through the session's `HeadlessProtocol` backend (`core::backend`).
Clients calling `Connection::session_permission` / `Connection::session_control` fall back to
legacy `Request::AnswerPermission` / `Request::Control` when `HelloAck::caps` omits
`cap::SEMANTIC_CONTROL` or on `is_unknown_request`. The legacy request variants remain supported
on the daemon for older clients.

### Per-Node Agent Catalogs (`cap::AGENT_CATALOG`)

`Request::AgentCatalog { workdir, refresh }` returns `Vec<AgentCatalog>` (`crates/protocol/src/catalog.rs`):
each entry carries `kind: AgentKind`, `models: Vec<CatalogModel>` (`id`, `label`, `efforts`), and
`custom_agents: Vec<String>` discovered on that daemon's host. Daemons refresh stale (or explicitly
requested) CLI model caches through `AgentBackend::{catalog, catalog_stale, refresh_catalog}` under
a single-flight mutex with a 60 s failure cooldown when `!refresh`.
`Connection::agent_catalog` returns `Ok(None)` when `HelloAck::caps` omits `cap::AGENT_CATALOG` or
on `is_unknown_request` so the UI falls back to local discovery only for the local node (never
showing local catalogs for remote fleet nodes).

### Node Agent Config (`cap::NODE_CONFIG`)

`Request::NodeConfig { refresh }` returns `NodeAgentConfig` (`core::project_config::NodeAgentConfig`):
`home`, `clients: Vec<InstalledClient>` (binary presence in `PATH`, resolved path, cached `--version`,
config file presence, and per-client counts), and all user-level (`~`) `instructions`, `skills`,
`hooks`, and `client_configs` (including `~/.protoagent/agents.d/*.toml` profiles attributed to
their parent client family). `core::client::daemon::node_config` returns `Ok(None)` when
`HelloAck::caps` omits `cap::NODE_CONFIG` or on `is_unknown_request`, allowing the UI to display an
upgrade notice without falling back to local files for remote nodes.

Session move (fleet.md, "Session move") goes through the client: daemons do not talk to each other.
The package lives in `<home>/moves/<token>/`: `repo.bundle` (worktree branch `--not --remotes=origin`;
if absent — everything is already on origin, `head` suffices) and `convo/` (transcript and `<sid>/` directory from the
Claude folder). Files go in chunks `move_read` → `move_write`: `Vec<u8>` in JSON is up to 4 bytes per byte,
a 512 KB chunk fits within `MAX_FRAME` (4 MB), frame limit unchanged. File name and token from the
client cannot escape the package folder. An abandoned package is deleted after 24 hours. An old daemon does not know
`move_*`: the client says "update protoagent on <node>".

### Watch connection

After `watch` → ack, immediately `SessionsUpdate{sessions}` (full list, not a diff),
then on every registry change (status, session added/removed, stats
once per second); identical lists are not repeated, except a heartbeat 5s after the last write.

`SessionsUpdate.projects_gen` (optional, since #146): a counter the daemon bumps on every
assignment request, discovery write, new artifact (PTY output, or a change in a live
session's transcript artifacts, checked by the watchdog every 2 s) and session-registry change. The UI reloads
the open projects (the current one and the selected session's) only when it moves, plus a 30 s safety
reload while focused; a project that becomes open again is reloaded at once. Backward compatible: an
old client ignores the field; a new client of an old daemon sees no field and polls every 2 s.
The counter restarts with the daemon; the client compares per watch connection.

#### Incremental delta watch (`watch_delta`, `cap::WATCH_DELTA`, since #776)

New clients call `Connection::watch_best()`, which opens `Request::WatchDelta` when supported and
falls back transparently to legacy `Request::Watch` when `HelloAck::caps` omits `watch_delta` or
returns `is_unknown_request`. Legacy `Request::Watch` stays unchanged for older clients.

After `watch_delta` → ack, the server sends tagged JSON `WatchDeltaFrame` messages:

```json
// 1. Immediate initial snapshot
{"type":"snapshot","sessions":[...],"projects_gen":1,"health_rev":1,"machine_rev":1,"github_rev":1,"linear_rev":1}

// 2. Subsequent change (empty `changed`/`removed` arrays are omitted)
{"type":"delta","changed":[...],"removed":["old"],"projects_gen":2,"health_rev":2,"machine_rev":2,"github_rev":1,"linear_rev":1}

// 3. Idle keepalive sent 5 s after the last write (15 bytes instead of resending the full list)
{"type":"ping"}
```

Revision counters (`health_rev`, `machine_rev`, `github_rev`, `linear_rev`) start at `1` on daemon
start and advance only when the corresponding state changes (`health_rev` on session lifecycle or
`halt`; `machine_rev` on session lifecycle or metrics ticks; `github_rev` on cache invalidations
such as PR merges/actions; `linear_rev` on Linear state changes). Clients compute deltas once per
generation pair across watchers and fetch `Health`/`Machine`/`Github`/`Linear` only when the
matching revision moves (or targets change / fallback interval expires). On idle remote nodes
with no PR/branch targets, steady-state traffic drops to the 15-byte `{"type":"ping"}` keepalive
every 5 s.

### Attach connection

After `attach` the connection becomes dedicated:

```
server → ack {ok}
       → [Gap{dropped}]            // if cursor is stale
       → binary tail frames (≤32KB)
       → [{"type":"size","cols","rows"}]  // PTY sessions: dimensions of the snapshot/stream
       → {"type":"tail_end","offset":N}   // N = history length; client cursor
       → [{"type":"status",...}; closes if session is no longer running]
       → live: binary output frames (accumulated data coalesced, ≤~256KB), {"type":"size","cols","rows"}
         … {"type":"status","status","exit_code"}
client → binary frames = PTY input; JSON {"type":"resize","cols","rows"}
```

- `AttachMode` controls client permissions on an attach stream (default `interactive`, omitted on the
  wire so older daemons accept the request unchanged):
  - `interactive`: may send binary PTY input and JSON resize frames.
  - `read_only`: observer only (e.g. `protoagent log`); daemon ignores binary input and resize frames.
  - `follow`: follows active PTY geometry; may send binary input, daemon ignores resize frames.
- PTY size has one owner, the daemon. `Session::resize` updates the PTY (`TIOCSWINSZ`), the
  daemon's `Screen`, `last_size`, and broadcasts `size` atomically under `child` -> `screen` lock
  order so concurrent resizes never leave them out of sync. Clients adopt the initial `size`
  emitted immediately before the snapshot/tail frames (after `gap`, if any) so wrapped lines and
  relative cursor moves in the snapshot parse at the PTY's geometry, instead of unconditionally
  sending a resize on fresh attach or reconnect. Every resize (from any interactive attach stream or
  `Request::Resize`) goes to every live subscriber as `size`, in order with the output. A client's
  grid takes that size (UI `TermShared::set_pty`), never its own, so output is parsed at the width
  the program wrote it for; with several clients the last resize wins and the others show the PTY's
  grid padded, or cropped from the top so the prompt stays in view (`TermShared::crop`). Unfocused
  panes keep `dim` at the PTY's size and defer pushing `want` (`TermShared::fit` only updates
  `want` and marks `deferred_resize` while unfocused, preserving `reclaim()`) until focus or user
  input (UI `TermShared::reclaim`, CLI `attach_loop`). `TailEnd` ping-pong resizes are skipped for
  headless/exited sessions and deferred until an unfocused or non-owning pane gains focus with
  matching PTY geometry (`TermShared::pending_ping_pong`), without holding pooled connections
  across the redraw sleep. An old client skips unknown events; against an old daemon no `size`
  comes and the grid keeps its own size.

- Tail: `after_off = 0` or stale cursor → session screen snapshot (modes,
  history, cells, cursor — escape sequences); otherwise — missed
  log bytes.
- Cursor = length of saved history (including log segments deleted by rotation).
  Stale — if `after_off > total` or lag > 512KB →
  `Gap` + snapshot, client resets screen.
- Tail, offset, and subscription are taken atomically (under the log lock) — no gaps or duplicates.
- Session that does not read its input: the daemon queues up to 4 MB for it, then stops reading the
  attached client's socket until there is room. Nothing is lost, output and events keep coming, but
  resizes sent after the held input wait with it. A client must therefore never block on a write to
  this socket: `AttachStream` keeps what the daemon has not taken (`has_unsent`) and sends more on
  each `pump`. A hangup while input is held drops that input.
- Slow subscriber (queue > 4MB) is disconnected, socket closes; client
  (UI and CLI) reconnects with cursor and catches up from the log —
  the producer never waits.

## Transport

Unix socket only. `Connection::connect_to(path)` opens any daemon socket: local
(`connect()` = `connect_to(sock_path())`) or the local end of an SSH tunnel to a node
(`~/.protoagent/nodes/<id>.sock`, `core::client::tunnel`). Wire is identical; each connection is its own
SSH channel. Node version is checked before the tunnel: `protoagent node-info` prints `proto`.

## Protocol v3 Specification (Option 1 — Approved Design)

Status: approved design (#774); implemented incrementally in Phases 1–4. Protocol v2 remains
supported for backwards compatibility with older clients and remote daemons.

### 1. Design Goals & Non-Goals

- **Goals:**
  - Single persistent multiplexed connection per node (1 SSH channel or 1 TCP+TLS connection
    carrying concurrent RPCs, `WatchDelta`, and multiple `Attach` streams), retiring
    `POOL_MAX_PER_NODE = 4` on v3 nodes and eliminating OpenSSH `MaxSessions = 10` exhaustion.
  - Transparent `zstd` frame compression above a size threshold with a strict decompressed cap.
  - Pluggable client `Transport` trait and daemon `mio` static-dispatch `PeerStream`, adding
    TCP+TLS (`rustls` + SHA-256 cert fingerprint pinning / TOFU) for non-SSH nodes.
  - Mandatory Bearer token authentication and centralized ACL enforcement (`ERR_DENIED`) on every
    non-Unix transport.
  - Typed response DTOs in `protoagent-protocol::types` with an optional `schema` feature
    (`schemars`) for external SDKs.
- **Architectural constraints:**
  - Preserves the `std` + `mio` + `crossbeam-channel` stack; **no `tokio`** is added to
    `protoagent-protocol` or `protoagent-daemon`.
  - Preserves existing `snake_case` `Request` action names (zero dual-parser churn between v2 and
    v3).
- **Deferred (Phase 5):**
  - WebSocket transport (`ws://127.0.0.1` / `wss://`, binary WS messages carrying v3 frames 1:1)
    and Web UI clients are explicitly out of scope for #774 Phases 1–4 and deferred to a follow-up.

### 2. Handshake & Zero-Reconnect v2 ↔ v3 Negotiation

The **first frame on every connection is always a v2 5-byte framed `Hello` JSON message**
(`[u32 LE len][u8 flags=0][JSON]`), so older daemons never see an unknown header layout:

- **v3 client → daemon:** sends
  ```json
  {
    "proto": 2,
    "max_proto": 3,
    "client": "ui",
    "auth": "<optional on unix, required on non-unix>",
    "compress": ["zstd"],
    "initial_window": 524288
  }
  ```
  *(External v3-only SDKs may send `"proto": 3` directly; v3 daemons accept both.)*
- **v3 client → v3 daemon:** daemon sees `max_proto >= 3` (or `proto == 3`), validates auth (on
  non-Unix transports), and replies with a v2-framed `HelloAck`:
  ```json
  {
    "proto": 3,
    "server": "protoagentd/0.8.20",
    "caps": ["..."],
    "compress": "zstd",
    "max_frame": 4194304,
    "max_uncompressed_frame": 16777216,
    "initial_window": 524288,
    "max_streams": 128
  }
  ```
  **Both peers switch immediately to v3 9-byte framing on the next frame.**
- **v3 client → v2 daemon:** the older daemon ignores unknown fields (`max_proto`, `compress`,
  `initial_window`), sees `proto == 2`, and replies with `HelloAck { proto: 2, ... }`. The client
  stays in v2 mode on the same open socket — zero reconnects, zero errors in old daemon logs.
- **v2 client → v3 daemon:** daemon sees `proto == 2` without `max_proto`, replies with
  `HelloAck { proto: 2, ... }`, and serves the connection with the existing v2 state machine.

### 3. Wire Framing v3 (9-byte Header)

```text
 0               3   4   5               8
+-----------------+---+-----------------+------------------+
|   len (u32 LE)  |flg| stream_id(u32LE)| payload[len]     |
+-----------------+---+-----------------+------------------+
```

- **`len` (`u32 LE`):** byte length of `payload` on the wire (after compression). Hard limit
  `<= MAX_FRAME` (4 MiB).
- **`flags` (`u8`):**
  - `bit 0` (`0x01`) — `FLAG_BINARY`: raw bytes payload (PTY I/O, binary chunks); otherwise UTF-8
    JSON.
  - `bit 1` (`0x02`) — `FLAG_COMPRESSED`: payload is compressed with `zstd`. Applied only when the
    uncompressed payload is `>= 4 KiB` (`COMPRESS_THRESHOLD`) **and** the compressed output is
    strictly smaller than the input. Receivers MUST enforce a streaming decompression cap of
    `MAX_UNCOMPRESSED_FRAME = 16 MiB` to prevent decompression-bomb DoS.
  - `bit 2` (`0x04`) — `FLAG_FIN`: half-closes / closes `stream_id` cleanly without closing the
    underlying connection.
  - `bit 3` (`0x08`) — `FLAG_CONTROL`: connection-level control frame. MUST use `stream_id == 0`
    and MUST NOT set `FLAG_BINARY`.
  - `bits 4..7`: reserved, MUST be `0`. Any non-zero reserved bit is a protocol error.
- **`stream_id` (`u32 LE`):**
  - `0`: connection-level control channel.
  - Odd (`1, 3, 5, ...`): client-initiated streams (monotonic `u32`; daemon emits `go_away` with
    `code: "stream_exhausted"` before `u32::MAX` wraps).
  - Even (`2, 4, 6, ...`): reserved for future server-initiated streams.

### 4. Connection Control Frames (`stream_id == 0`, `FLAG_CONTROL`, JSON)

- `{"type":"ping","seq":N}` / `{"type":"pong","seq":N}` — connection-level keepalive and active
  liveness / half-open TCP detection (replaces per-`WatchDelta` heartbeat timers on v3 connections):
  clients emit `ping` after `PING_INTERVAL` (`5 s`) of silence and tear down the transport via
  `Transport::shutdown()` if no inbound frame or `pong` arrives within `PING_TIMEOUT` (`15 s`);
  daemons reply immediately on the high-priority lane and evict silent connections after `3 * PING_TIMEOUT`.
- `{"type":"window_update","stream_id":S,"increment":N}` — replenishes per-stream flow-control
  send credit for stream `S`.
- `{"type":"rst_stream","stream_id":S,"code":"cancelled"|"slow_consumer"|"protocol_error"|"denied","message"?: "..."}`
  — cancels or aborts a single stream without affecting sibling streams or the connection.
- `{"type":"go_away","last_stream_id":S,"code":"shutdown"|"protocol_error"|"stream_exhausted","message"?: "..."}`
  — graceful connection drain; client stops opening new streams `> S` and reconnects.

### 5. Stream Lifecycles & Anti-HoL Scheduling (Daemon `mio` Event Loop)

In `crates/daemon/src/server/event_loop.rs`, v3 connections use `ConnState::MuxV3` with a table of
`stream_id -> MuxStream`:

- **Unary RPC (`stream_id = S`):**
  - Client sends a `Request` JSON frame with `FLAG_FIN` on odd `S` (the JSON `id` field is optional
    on v3 since `stream_id` correlates requests and responses).
  - Daemon replies with `Response` JSON + `FLAG_FIN` on `S`.
  - If the client cancels (timeout, UI tab switch), it sends `rst_stream(S, "cancelled")`, and the
    daemon flips the corresponding `WorkerPool` job's `cancel: Arc<AtomicBool>`.
- **`WatchDelta` (`stream_id = S`):**
  - Client sends `Request::WatchDelta` with `FLAG_FIN`.
  - Daemon replies with `Response { ok: true }` on `S`, then streams `WatchDeltaFrame` updates on
    `S` until `rst_stream(S)` or disconnect.
- **`Attach` (`stream_id = S`, full-duplex):**
  - Client sends `Request::Attach { name, after_off, feed, mode }` without `FLAG_FIN`.
  - Daemon replies with `Response { ok: true }`, optional `Gap`, tail binary frames, optional
    `Size`, `TailEnd`, then live binary / `Size` / `Status` (carrying `FLAG_FIN` when the session
    exits).
  - Client sends binary PTY input and JSON `{"type":"resize","cols","rows"}` on `S`.
  - Clean detach uses `FLAG_FIN` or `rst_stream(S)` while the connection and all other streams
    continue uninterrupted.

To prevent head-of-line (HoL) blocking when a noisy PTY floods output:

1. **2-lane outbound scheduler on `ConnState::MuxV3`:**
   - **High-priority lane:** `stream_id == 0` control frames, RPC `Response` frames, `WatchDelta`
     frames, and `Attach` JSON control events (`Gap`, `Size`, `TailEnd`, `Status`).
   - **Normal-priority lane (round-robin across active `Attach` streams):** binary PTY data frames
     sliced to at most `32 KiB` per scheduling turn.
2. **Per-stream flow control & isolated lag drop:**
   - Each `Attach` stream starts with `initial_window` (`512 KiB`) send credit.
   - The client emits `window_update` whenever it consumes `>= 50%` (`256 KiB`) of the window.
   - If stream `S`'s credit hits `0` and its `HubRx` overflows, the daemon **never closes the
     socket** — it sends `rst_stream(S, "slow_consumer")` only for stream `S`. The client re-attaches
     on a new `stream_id` with its cursor (`Gap` + snapshot) while RPCs and sibling terminals are
     unaffected.
3. **Per-connection bounds:**
   - `MAX_CONCURRENT_STREAMS = 128` active streams per connection.
   - `MAX_IN_FLIGHT_RPCS = 32` concurrent `WorkerPool` RPCs per connection.

### 6. `MuxClient` & Single-Connection-Per-Node UI

- New cloneable `MuxClient` (`crates/protocol/src/mux.rs`) backed by 1 reader thread and 1 writer
  thread connected via `crossbeam-channel` (no `tokio`).
- Runs an active `Ping`/`Pong` liveness watchdog in the writer thread (`5 s` idle probe, `15 s`
  timeout) that calls `Transport::shutdown()` on half-open/silent links so the reader thread
  unblocks deterministically and all pending RPC/Watch/Attach waiters fail fast for reconnect.
- Multiplexes concurrent `call()`, `watch_delta()`, and any number of `attach()` handles over a
  single socket / single SSH channel per node.
- Transparently falls back to legacy v2 mode when `HelloAck.proto == 2`.
- Retires `POOL_MAX_PER_NODE = 4` in `crates/ui/src/daemon.rs` for v3 nodes.

### 7. `Transport` Abstraction, TCP+TLS (`rustls`), and Auth/ACL (`ERR_DENIED`)

- **Client (`crates/protocol`):** `Transport` trait abstracting byte-stream I/O, reader/writer
  splitting, timeouts, `shutdown()` (to wake a blocked reader on drop or liveness timeout), and
  `is_local_unix() -> bool`:
  - `UnixTransport(UnixStream)` (default, zero extra deps).
  - `TcpTlsTransport` using `rustls` with SHA-256 certificate fingerprint pinning / TOFU (no
    system CA requirement for self-signed fleet nodes), bounded connect + TLS handshake timeouts,
    and `TcpStream::shutdown(Shutdown::Both)`.
  - Loopback / in-memory test transport for unit/integration tests without SSH or socket files.
- **Daemon (`mio`):** static-dispatch `ListenerKind` / `PeerStream` enum (`Unix`, `TcpTls`) to keep
  zero-overhead `mio::event::Source` registration, plus optional `--listen-tls <addr>` with cert and
  fingerprint reported by `protoagent node-info`.
- **Security invariants:**
  - **Unix socket (`0700` dir / `0600` sock):** local OS UID trust, `Hello.auth` optional.
  - **Non-Unix transports:** TLS is **mandatory** off-loopback (plaintext TCP is allowed only on
    `127.0.0.1` / `::1`, e.g. for local testing). `Hello.auth` Bearer token is **mandatory** and
    compared in constant time (`subtle`) against `~/.protoagent/auth.token` (mode `0600`, never
    logged). Missing or invalid auth returns `ERR_DENIED` (`"denied"`) and closes the connection.
  - **Centralized ACL / token scopes (`full`, `read_only`, `project:<path>`):** enforced in
    `crates/daemon/src/server/dispatch.rs` before mutating requests (`write_file`, `delete_path`,
    `create_dir`, `rename_path`, `replace_in_files`, `git_revert_file`, `create`, `ensure`,
    `stop`, `delete`, `halt`, `restart`, `signal`, `input`, `github_merge`, `github_pr_action`,
    `run_start`, `run_action`, `run_delete`, etc.). Denied requests return
    `Response { ok: false, code: Some(ERR_DENIED), error: ... }` without dropping the connection.

### 8. Typed Response DTOs & Optional JSON Schema Export

- Move remaining wire response types (`ProjectSummary`, `ProjectSnapshot`, `Assignment`,
  `github::View`, `PrDetail`, `CiLog`, `pipeline::Run`, `activity::Turn`, `MovePlan`,
  `MovePackage`) into `protoagent-protocol::types` without adding any dependency from
  `protoagent-protocol` to `protoagent-core`.
- Add optional Cargo feature `schema` (`schemars`) on `protoagent-protocol` so external clients and
  SDK generators can emit JSON Schema for `Request`, `Response`, `WatchDeltaFrame`, `AttachEvent`,
  and response DTOs.

### 9. Phased Implementation Roadmap

| Phase | Scope | Primary Crates |
|---|---|---|
| **1** | v3 9-byte codec, `zstd` + decompression cap, control frames, `Hello`/`HelloAck` negotiation, `Transport` trait + `UnixTransport` | `crates/protocol` |
| **2** | `ConnState::MuxV3` in `mio` event loop, 2-lane priority scheduler, per-stream flow control & `slow_consumer`, `RstStream` RPC cancellation, v2↔v3 compat tests | `crates/daemon` |
| **3** | `MuxClient` (1 reader + 1 writer thread, v2 fallback) and UI fleet migration to 1 multiplexed connection per node | `crates/protocol`, `crates/ui` |
| **4** | `TcpTlsTransport` (`rustls` + cert pinning), `--listen-tls`, Auth/ACL (`ERR_DENIED`, `subtle`), typed Response DTOs + optional `schema` feature | `crates/protocol`, `crates/daemon`, `crates/core` |
| **5** *(deferred)* | WebSocket transport (`ws://127.0.0.1` / `wss://`, binary WS frames carrying v3 frames 1:1) for Web UI / IDE extensions | future follow-up |

## Per-session Control Socket (`ctl.sock`) and `ERR_DENIED`

Pipeline step sessions receive a dedicated socket path in `PROTOAGENT_CTL`
(`<home>/ctl/<session>.sock`, dir `0700`, socket `0600`), registered dynamically on the daemon's
`tokio` Unix socket server over a bounded `tokio::sync::mpsc` channel with FIFO overflow
(`crates/daemon/src/server/ctl.rs`). On `ctl.sock` (`ClientRole::Step`), only `handoff`,
`notify`, and `hook` for that session's own name are accepted; every other request (including
`watch`, `watch_delta`, `attach`, `run_action`, `run_start`, `github_merge`, and foreign `handoff`)
returns `ERR_DENIED` (`protoagent_protocol::is_denied`). Over the main daemon socket
(`ClientRole::Human`), `handoff` targeting a step session is likewise rejected with `ERR_DENIED`.

## Framing v2

```
[u32 LE len][u8 flags][payload]
flags bit0: payload is raw bytes (PTY output/input), otherwise JSON
```
- Frame limit: 4 MB (`MAX_FRAME`). When a daemon control reply exceeds `MAX_FRAME`, the daemon
  answers with `ERR_TOO_LARGE` (`"too_large"`) carrying the same `id` and keeps the connection open;
  otherwise exceeding the frame limit is an error and drops the connection.
- A frame is written in a single `write`. Raw bytes in frames, no base64.

## Tests

- `crates/protocol/tests/protocol_tests.rs`: framing roundtrip, size limit,
  flatten request parsing, cursor param serialization, status strings,
  foreign session markers in env; doctests in `lib.rs`.
- `crates/daemon/tests/`: `e2e.rs` (attach over real socket — tail_end{offset},
  status, reconnect by cursor without duplicates), `error_codes.rs` (`not_found`),
  `watch.rs`, `projects.rs` (reading `projects` / `project`), `waiting.rs` (`notify`), `screen.rs`,
`pipeline.rs` and `run_steps.rs` (pipeline requests, `untrusted`), `node_tunnel.rs` (same wire over tunnel), `machine.rs` (`machine`), `github.rs` (branches and GitHub by node, fake GitHub and git), `github_no_token.rs` (`no_token`), `attach_modes.rs`, `attach_lag.rs`, `inv_slow_client.rs` (Gap + tail).
