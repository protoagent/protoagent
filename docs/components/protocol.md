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
`read_file`, `write_file`, `move_read_packed`, `watch_delta`, etc. (see `cap::ALL`). Absent (an older daemon) means "unknown": the client sends the request and falls
back on `is_unknown_request`. Present, a missing `cap` name means the daemon lacks that request:
`Connection::lacks(cap)` lets the client take its fallback without sending it. The list covers
only names defined in `cap`; it says nothing about other requests. Other `is_unknown_request`
fallbacks (e.g. `client/moves.rs`, the UI's `list_dirs`) have no name and keep
try-then-fallback. Wrapping a new request in `lacks()` requires adding its `cap` constant and its
name to `cap::ALL` first (pinned by `hello_ack_caps_wire_shape`).

## Actual messages (v2, `crates/protocol/src/lib.rs`)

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
project {workdir, open?, summarize?} // project: assignments, artifacts, stats, profiles, roles, session branches, summaries; open → into recents; summarize → node summarizes quiet sessions
github {urls?, heads?: [{cwd, branch}], focused?}  // PR/issue status, computed by node with its token
github_pr {url}                      // mergeability, method, failed Actions job — fresh
github_merge {url, head_oid}         // merge with node token, only at this head (irreversible)
github_ci_log {url, lines}           // failed job and tail of its log, terminal-safe
machine                              // node machine load: Machine (gauges on card)
pipelines {workdir} | runs {workdir} // pipeline.md §6
run_start {workdir, pipeline, task, trust?, headless?}
run_action {workdir, run, verb, reason?}  // verb: approve|reject|retry|skip|pause|resume|abort
run_delete {workdir, run}
handoff {name, blocked?}             // `protoagent handoff` from a step session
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
watch                                // connect → SessionsUpdate stream (legacy full-list)
watch_delta                          // connect → WatchDeltaFrame stream (cap `watch_delta`)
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
disk changed since it was opened), and `ERR_TOO_LARGE = "too_large"` (serialized reply exceeded
`MAX_FRAME`; connection stays open); on client — `DaemonError` / `is_not_found()` / `is_conflict()` /
`is_too_large()`. Unparseable request → response with `id: 0`. `list_files`, `find_files`, and
`git_repo_status` also apply a 2 MiB estimated JSON byte budget so large listings stay below `MAX_FRAME`.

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
  emitted immediately before `tail_end` instead of unconditionally sending a resize on fresh attach
  or reconnect. Every resize (from any interactive attach stream or `Request::Resize`) goes to
  every live subscriber as `size`, in order with the output. A client's grid takes that size (UI
  `TermShared::set_pty`), never its own, so output is parsed at the width the program wrote it for;
  with several clients the last resize wins and the others show the PTY's grid padded, or cropped
  from the top so the prompt stays in view (`TermShared::crop`). Unfocused panes do not push layout
  resizes (`TermShared::fit` only queues `pending_pty` while focused), and a client whose own size
  is not on the PTY sends it again when the user types into it (UI `TermShared::reclaim`, CLI
  `attach_loop`) or its focused window gains focus. `TailEnd` ping-pong resizes are skipped for
  headless sessions and unfocused or non-owning panes, and do not hold pooled connections across
  the redraw sleep. An old client skips unknown events; against an old daemon no `size` comes and
  the grid keeps its own size.

- Tail: `after_off = 0` or stale cursor → session screen snapshot (modes,
  history, cells, cursor — escape sequences); otherwise — missed
  log bytes.
- Cursor = length of saved history (including log segments deleted by rotation).
  Stale — if `after_off > total` or lag > 512KB →
  `Gap` + snapshot, client resets screen.
- Tail, offset, and subscription are taken atomically (under the log lock) — no gaps or duplicates.
- Slow subscriber (queue > 4MB) is disconnected, socket closes; client
  (UI and CLI) reconnects with cursor and catches up from the log —
  the producer never waits.

## Transport

Unix socket only. `Connection::connect_to(path)` opens any daemon socket: local
(`connect()` = `connect_to(sock_path())`) or the local end of an SSH tunnel to a node
(`~/.protoagent/nodes/<id>.sock`, `core::client::tunnel`). Wire is identical; each connection is its own
SSH channel. Node version is checked before the tunnel: `protoagent node-info` prints `proto`.

## Planned (M6), not in code

```rust
// target, not fact:
enum Event { Stats{..}, Artifact{..}, TopicEvent{topic, payload} }
Request::Subscribe{ topics }, Request::Ping, Cursor = (file_gen, byte_off)
// error codes beyond not_found/untrusted: already_exists, not_running, budget_exceeded, daemon_busy
// denied: constant ERR_DENIED exists, daemon does not send it yet
```

- flags bit1: zstd payload compression; batching ≤16KB/≤30ms; heartbeat on attach.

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
