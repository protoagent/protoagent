# Protocol v3 (Option 1) — Feature Implementation Plan

**Status:** Approved design, not yet implemented (separate execution scope).
**Created:** 2026-12-20

## References

- **Parent issue:** [#774](https://github.com/protoagent/protoagent/issues/774) — `[P2] protocol/core/daemon: design & implement Protocol v3`
- **Normative wire specification:** [`docs/components/protocol.md`](../components/protocol.md) ("Protocol v3 Specification (Option 1 — Approved Design)", merged via PR [#808](https://github.com/protoagent/protoagent/pull/808))
- **Phased implementation issues:**
  - Phase 1: [#809](https://github.com/protoagent/protoagent/issues/809) — v3 codec, `zstd`, control frames, v2↔v3 negotiation, `Transport` trait
  - Phase 2: [#810](https://github.com/protoagent/protoagent/issues/810) — `ConnState::MuxV3` in daemon `mio` event loop
  - Phase 3: [#811](https://github.com/protoagent/protoagent/issues/811) — `MuxClient` and UI fleet migration to 1 connection per node
  - Phase 4: [#812](https://github.com/protoagent/protoagent/issues/812) — TCP+TLS (`rustls` + cert pinning), Auth/ACL (`ERR_DENIED`), typed Response DTOs + optional `schema` feature
- **Origin audit:** [`docs/research/scalability-and-extensibility-audit.md`](scalability-and-extensibility-audit.md) (§3.6, §6)

---

## Approved Scope & Decisions

- **Architecture (Option 1):** Native Protocol v3 built on `std` + `mio` + `crossbeam-channel` (**no `tokio`** added to `protoagent-protocol` or `protoagent-daemon`).
- **Zero-reconnect negotiation:** Every connection starts with a v2 5-byte framed `Hello`. v3 clients send `Hello { proto: 2, max_proto: Some(3), ... }`; v3 daemons reply with v2-framed `HelloAck { proto: 3, ... }` and both peers switch to 9-byte v3 framing on the next frame. Older v2 daemons ignore `max_proto`, reply `proto: 2`, and stay in v2 on the same socket.
- **Compression:** `zstd` (`FLAG_COMPRESSED`, `bit 1`) applied only when payload `>= 4 KiB` **and** compressed output is strictly smaller than the input. Receivers enforce a `16 MiB` streaming decompression cap.
- **Request names:** Keep existing `snake_case` `Request` action names (zero dual-parser churn between v2 and v3).
- **Multiplexing & anti-HoL:** 2-lane outbound scheduler (high-priority control/RPC/`WatchDelta`/`Attach` JSON events over round-robin `Attach` binary chunks `<= 32 KiB`) + per-stream credit flow control (`512 KiB` initial window) with isolated `RstStream("slow_consumer")`.
- **Half-open TCP & liveness detection:** Host sleep or network drops leave established TCP sockets half-open with no OS `EOF`. Every layer enforces bounded liveness: `Transport::shutdown()` unblocks stalled readers; `MuxClient` runs an active `Ping`/`Pong` watchdog (`5 s` interval, `15 s` timeout); daemon `ConnState::MuxV3` answers `Ping` immediately on `high_tx` and evicts silent dead peers; `TcpTlsTransport` bounds connect + TLS handshake; and SSH `nodes::ssh()` / `nodes::probe()` enforce `ServerAliveInterval`/`ServerAliveCountMax`, wall-clock timeout, and `Cmd::Retry`/`Cmd::Stop` cancellation.
- **Transport & Security:** Pluggable client `Transport` trait, daemon `mio` static-dispatch `PeerStream`, TCP+TLS (`rustls` + SHA-256 cert fingerprint pinning / TOFU), mandatory Bearer token (`subtle`, `~/.protoagent/auth.token` mode `0600`), centralized ACL (`ERR_DENIED`), plaintext TCP forbidden off-loopback.
- **Typed DTOs & Schema:** Move remaining response DTOs into `protoagent-protocol::types` (no `protocol → core` dependency) with an optional `schema` feature (`schemars`).
- **Explicitly deferred (Phase 5):** WebSocket transport (`ws://127.0.0.1` / `wss://`) and Web UI clients are out of scope for `#774` Phases 1–4.

### Small Decisions to Confirm When Starting Each Phase

1. **Phase 1 (`#809`) — `zstd` crate choice:** Confirm using standard `zstd` (`libzstd` / `zstd-sys`, BSD-3-Clause / MIT — matches `deny.toml`, compiles quickly via `cc` already in `Cargo.lock`).
2. **Phase 3 (`#811`) — CLI client:** Confirm keeping the simple blocking `Connection` in `crates/cli` for short-lived commands (`protoagent list`, etc.) while `MuxClient` serves long-lived clients (`protoagent-ui` and future SDKs).
3. **Phase 4 (`#812`) — TLS certificates:** Confirm default auto-generated self-signed Ed25519 cert + SHA-256 fingerprint pinning (TOFU, SSH-style), optionally adding `--tls-cert` / `--tls-key` overrides for custom CA / Let's Encrypt deployments.

---

## Detailed Implementation Blueprint

### Phase 1 (`#809`) — Wire Codec v3, `zstd`, `ControlFrame`, Negotiation, and `Transport`

**Crates touched:** `crates/protocol/` only (zero daemon or UI changes).

#### Files to add / edit
- `crates/protocol/Cargo.toml` — add `zstd` dependency (verify license against `deny.toml`).
- `crates/protocol/src/v3.rs` *(new)*:
  - Constants:
    - `PROTO_VERSION_V3: u16 = 3`
    - `HEADER_LEN_V3: usize = 9`
    - `FLAG_BINARY: u8 = 0b0000_0001`
    - `FLAG_COMPRESSED: u8 = 0b0000_0010`
    - `FLAG_FIN: u8 = 0b0000_0100`
    - `FLAG_CONTROL: u8 = 0b0000_1000`
    - `FLAGS_KNOWN_V3: u8 = FLAG_BINARY | FLAG_COMPRESSED | FLAG_FIN | FLAG_CONTROL`
    - `COMPRESS_THRESHOLD: usize = 4 * 1024`
    - `MAX_UNCOMPRESSED_FRAME: usize = 16 * 1024 * 1024`
    - `DEFAULT_INITIAL_WINDOW: u32 = 512 * 1024`
    - `DEFAULT_MAX_STREAMS: u32 = 128`
    - `PING_INTERVAL: Duration = Duration::from_secs(5)`
    - `PING_TIMEOUT: Duration = Duration::from_secs(15)`
  - 9-byte header layout: `[u32 LE len][u8 flags][u32 LE stream_id][payload[len]]`.
  - Header validation:
    - Reject any unknown reserved bits (`flags & !FLAGS_KNOWN_V3 != 0`).
    - Reject `FLAG_CONTROL` with `stream_id != 0` or `FLAG_BINARY` set.
    - Reject wire `len > MAX_FRAME` (4 MiB).
  - Dual decode/encode APIs:
    - **Blocking:** `read_v3_frame_into(&mut impl Read, &mut Vec<u8>)` and `write_v3_frame(&mut impl Write, ...)` (using `write_vectored` so header + payload go in one syscall without extra copies).
    - **Incremental (for `mio`):** `try_decode_v3_frame(&mut Vec<u8>) -> Result<Option<V3Frame>>` returning `Ok(None)` on partial reads.
  - **`zstd` compression & zip-bomb guard:**
    - Compress outgoing payloads at low level (1–3) for hot-path latency only when `payload.len() >= COMPRESS_THRESHOLD` **and** compressed bytes are strictly smaller than original.
    - Decompress incoming `FLAG_COMPRESSED` payloads via streaming `zstd::stream::Decoder::new(...).take((MAX_UNCOMPRESSED_FRAME + 1) as u64)` — never `zstd::decode_all` — failing immediately with `FrameError::TooLarge` if decompressed size exceeds `16 MiB`.
  - `ControlFrame` enum (`#[serde(tag = "type", rename_all = "snake_case")]`, always `stream_id == 0`, `FLAG_CONTROL`):
    - `Ping { seq: u64 }`
    - `Pong { seq: u64 }`
    - `WindowUpdate { stream_id: u32, increment: u32 }`
    - `RstStream { stream_id: u32, code: StreamResetCode, message: Option<String> }` (`cancelled`, `slow_consumer`, `protocol_error`, `denied`)
    - `GoAway { last_stream_id: u32, code: GoAwayCode, message: Option<String> }` (`shutdown`, `protocol_error`, `stream_exhausted`)
- `crates/protocol/src/lib.rs`:
  - Extend `Hello` with `#[serde(default, skip_serializing_if = "Option::is_none")]`:
    - `max_proto: Option<u16>`
    - `compress: Option<Vec<String>>`
    - `initial_window: Option<u32>`
  - Extend `HelloAck` with `#[serde(default, skip_serializing_if = "Option::is_none")]`:
    - `compress: Option<String>`
    - `max_frame: Option<u32>`
    - `max_uncompressed_frame: Option<u32>`
    - `initial_window: Option<u32>`
    - `max_streams: Option<u32>`
  - Add `negotiate_proto(hello: &Hello) -> u16` (returns `3` when `max_proto >= 3` or `proto == 3`, else `2`).
  - Make `WireRequest::id` optional (`#[serde(default)]`) so v3 RPCs can omit redundant JSON `id`.
- `crates/protocol/src/transport.rs` *(new)*:
  ```rust
  pub trait Transport: Send + 'static {
      fn split(self: Box<Self>) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)>;
      fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()>;
      fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()>;
      /// Half-closes / aborts both directions so a blocked reader thread wakes up
      /// deterministically on `MuxClient` drop or liveness timeout (half-open TCP).
      fn shutdown(&self) -> io::Result<()>;
      fn is_local_unix(&self) -> bool;
  }
  ```
  - Default implementation: `UnixTransport(std::os::unix::net::UnixStream)` (`try_clone()` for `split`, `shutdown(Shutdown::Both)` for `shutdown`, `is_local_unix() == true`).
  - Loopback / in-memory test transport helper under `#[cfg(test)]` (or `test-util` feature) for Phases 2–4 (including a "blackhole / silent peer" mode to simulate half-open TCP).

#### Test matrix (`crates/protocol/tests/protocol_v3_tests.rs`)
- 9-byte frame roundtrip for binary, JSON, `FLAG_FIN`, `FLAG_CONTROL`, and partial-read incremental decoding.
- Rejection of reserved flag bits, `FLAG_CONTROL` with non-zero `stream_id` or `FLAG_BINARY`, and `len > MAX_FRAME`.
- `zstd` activates only at `>= 4 KiB` and only when smaller; incompressible bytes stay uncompressed.
- Decompression-bomb test: highly compressed payload expanding past `16 MiB` rejected without OOM.
- `Hello` / `HelloAck` backwards compatibility and `negotiate_proto` truth table (`2` vs `3`).
- `ControlFrame` JSON wire-shape roundtrip.
- `UnixTransport` split reader/writer roundtrip.

---

### Phase 2 (`#810`) — Multiplexed Server in Daemon `mio` Event Loop

**Crates touched:** `crates/daemon/`.
**Compatibility:** Existing `ConnState::{Control, Watch, WatchDelta, Attach}` branches remain untouched for v2 clients.

#### Files to edit
- `crates/daemon/src/server/event_loop.rs`
- `crates/daemon/src/server/worker_pool.rs`

#### Core state design
```rust
struct MuxV3State {
    compress_zstd: bool,
    initial_window: u32,
    last_client_stream_id: u32,
    streams: HashMap<u32, MuxStream>,
    in_flight_rpcs: usize,
    high_tx: VecDeque<Vec<u8>>, // control frames, RPC responses, WatchDelta, Attach JSON events
    attach_rr: VecDeque<u32>,   // round-robin queue of active Attach stream IDs
    last_rx: Instant,
    go_away_sent: bool,
}

enum MuxStream {
    Rpc {
        cancel: Arc<AtomicBool>,
    },
    WatchDelta {
        last: Arc<WatchSnapshot>,
        last_written: Instant,
    },
    Attach {
        session: Arc<Session>,
        sub_id: u64,
        rx: HubRx,
        mode: AttachMode,
        send_credit: u32, // starts at initial_window (512 KiB)
        pending_tail: VecDeque<Vec<u8>>,
        close_after_tail: bool,
    },
}
```

#### Key behaviors
- **Negotiation:** First frame stays v2 5-byte `Hello` / `HelloAck`. When `negotiate_proto(&hello) == 3`, reply with v2-framed `HelloAck { proto: 3, ... }` and transition to `ConnState::MuxV3`.
- **Stream IDs & limits:** Enforce odd client-initiated `stream_id`s (monotonic; emit `GoAway { code: StreamExhausted }` before `u32::MAX` wraps). Cap at `MAX_CONCURRENT_STREAMS = 128` and `MAX_IN_FLIGHT_RPCS = 32`.
- **`WorkerPool` routing:** Add `stream_id: u32` to `RpcJob` / `RpcResult` (`0` for v2) so responses route to the exact `stream_id` and decrement `in_flight_rpcs`.
- **Cooperative RPC cancel:** `RstStream { stream_id, code: Cancelled }` sets `cancel.store(true, Release)`, removes the stream from `streams`, and discards any late worker result.
- **Liveness & half-open peer eviction:**
  - Reply to `ControlFrame::Ping { seq }` immediately by enqueueing `ControlFrame::Pong { seq }` on `high_tx`.
  - Update `last_rx` on every received frame; if a connection goes completely silent past `3 * PING_TIMEOUT` (e.g., `45 s`) with no inbound frames or pongs, close it and clean up its `Attach` subscriptions so half-open clients after sleep/network drop do not leak daemon state.
- **2-lane outbound scheduler (anti-HoL):**
  - Drain `high_tx` first whenever the socket is `WRITABLE` (`stream_id == 0` control frames, RPC responses, `WatchDelta`, `AttachEvent::{Gap, Size, TailEnd, Status}`).
  - Only when `high_tx` is empty, pop one stream from `attach_rr`, dequeue `<= 32 KiB` of binary PTY output (if `send_credit > 0`), decrement `send_credit`, and push `stream_id` back to the tail of `attach_rr`.
- **Per-stream flow control & isolated lag drop:**
  - When `send_credit == 0`, stop polling that stream's `HubRx`.
  - When `WindowUpdate { stream_id, increment }` arrives, apply `checked_add` (cap to prevent overflow), re-enqueue `stream_id` in `attach_rr`, and arm `Interest::WRITABLE`.
  - If `HubRx` overflows (`Lagged`), emit `RstStream { stream_id, code: SlowConsumer }` **only for that stream** and remove it from `streams` — the connection and sibling streams remain healthy.

#### Test matrix (`crates/daemon/tests/protocol_v3.rs`)
- Concurrent RPCs (`Health`, `List`, `ReadFile`) + `WatchDelta` + multiple `Attach` streams over 1 connection.
- Slow consumer: one `Attach` stops sending `WindowUpdate` while flooded → receives `RstStream(S, "slow_consumer")` while RPCs and a second `Attach` keep running.
- RPC cancel: long `SearchFiles` cancelled via `RstStream(S, "cancelled")` terminates promptly and leaves the connection healthy.
- Legacy v2 client connects to v3 daemon and runs RPC + `WatchDelta` + `Attach` unchanged.
- Compression: large `ReadFile` / `List` replies carry `FLAG_COMPRESSED` and decode identically.
- Stream limits (`MAX_IN_FLIGHT_RPCS`) and invalid control frames handled cleanly without crashing.

---

### Phase 3 (`#811`) — `MuxClient`, Liveness Watchdog, SSH Probe Hardening, and UI Single-Connection-Per-Node

**Crates touched:** `crates/protocol/`, `crates/core/`, `crates/ui/`.

#### Files to add / edit
- `crates/protocol/src/mux.rs` *(new)*:
  - Cloneable `MuxClient` backed by `Arc<MuxInner>` with **1 reader thread + 1 writer thread** on `crossbeam-channel` (**no `tokio`**).
  - `next_stream: AtomicU32` (starts at `1`, step `+2`).
  - `tx: crossbeam_channel::Sender<OutboundFrame>` for writer thread.
  - `last_rx_ms: AtomicU64` updated by the reader thread on every valid frame (including `Pong`).
  - `streams: Mutex<HashMap<u32, StreamSink>>`:
    - `StreamSink::Rpc(Sender<Result<Response>>)` — bounded(1)
    - `StreamSink::WatchDelta(Sender<WatchDeltaFrame>)` — bounded(64)
    - `StreamSink::Attach(Sender<AttachChunk>)` — bounded(128)
  - Reader thread handles `stream_id == 0` (`Ping` → immediate `Pong` on `tx`, `Pong` → updates `last_rx_ms`, `RstStream` → drop sink, `GoAway` → mark draining) and dispatches stream frames.
  - **Active `Ping` / `Pong` liveness watchdog (half-open TCP detection):**
    - Writer thread uses `rx.recv_timeout(PING_INTERVAL)` (e.g., `5 s`) instead of an unbounded blocking `recv()`.
    - When `now - last_rx_ms >= PING_INTERVAL`, writer emits `ControlFrame::Ping { seq }` (monotonic `seq`).
    - When `now - last_rx_ms >= PING_TIMEOUT` (e.g., `15 s`) with no inbound frame or `Pong`, writer treats the link as half-open/dead, calls `Transport::shutdown()` (deterministically unblocking the reader thread without leaking it), marks the client closed, and drains `streams` with an I/O timeout error so callers / UI trigger reconnect immediately.
  - Automatic `WindowUpdate`: `MuxAttachStream` tracks consumed bytes and sends `WindowUpdate` whenever `>= initial_window / 2` (`256 KiB`) is consumed.
  - Clean `Drop`: dropping `MuxAttachStream`, `MuxWatchStream`, or a timed-out/cancelled RPC handle sends `RstStream(S, Cancelled)` and removes the sink. Dropping the last `Arc<MuxInner>` closes `tx` and calls `Transport::shutdown()` so both threads exit cleanly.
  - Disconnect handling: on EOF/error/liveness timeout, clear `streams` so every waiting RPC returns `Err` and every stream handle sees EOF immediately.
  - Transparent v2 fallback when `HelloAck.proto == 2`.
- `crates/core/src/client/nodes.rs` & `crates/core/src/client/tunnel.rs` *(SSH half-open hang fix — can also land independently ahead of `#811`)*:
  - Add `-o ServerAliveInterval=5 -o ServerAliveCountMax=3` to `nodes::ssh()` (currently only set on `ssh -N` in `tunnel.rs`), covering `probe()`, `upload()`, and remote daemon restarts (`crates/ui/src/daemon.rs` should also share this helper or flags).
  - Replace the unbounded blocking `ssh().output()` in `nodes::probe()` with a bounded, cancellable child wait (wall-clock deadline + polling `Cmd::Retry` / `Cmd::Stop` in `Supervisor::attempt()`), calling `kill` + `wait` on timeout or cancellation so a half-open `ssh ... protoagent node-info` after host sleep can never wedge `tunnel-<id>` or leave zombie processes.
- `crates/ui/src/daemon.rs`:
  - Add `static MUX: Mutex<BTreeMap<NodeId, Arc<MuxClient>>>` alongside existing `POOL` (`POOL_MAX_PER_NODE = 4`).
  - Route v3 nodes through the shared `Arc<MuxClient>` (1 socket / 1 SSH channel per node).
  - Keep `POOL` / `Connection` strictly as fallback for legacy v2 remote daemons (`!mux.is_v3()`).
  - Remove `MUX` entry in `clear_pool(node)` on daemon restart or tunnel drop.
- `crates/ui/src/termworker.rs`:
  - Attach through `MuxClient::attach(...)` on v3 nodes while keeping existing reconnect-by-cursor and `TermCmd` semantics.

#### Test matrix (`crates/protocol/tests/mux_client.rs`, `crates/daemon/tests/node_tunnel.rs`)
- Multi-threaded concurrent RPCs + `WatchDelta` + multiple `Attach` handles share 1 connection.
- Cancelled/dropped RPC emits `RstStream` without disturbing siblings.
- `WindowUpdate` replenishment streams `> 4 * initial_window` bytes without stalling.
- Seamless fallback when connecting to a mock v2 daemon.
- Server disconnect wakes all waiters cleanly with no hung threads.
- **Half-open / silent peer test:** blackhole transport stops replying (without closing the socket) → `MuxClient` sends `Ping`, hits `PING_TIMEOUT`, calls `Transport::shutdown()`, wakes all blocked RPC/Watch/Attach waiters with `Err`/EOF, and joins reader + writer threads cleanly.
- **Stalled `node-info` probe test:** fake `ssh` that hangs on `node-info` times out cleanly and is immediately killed/reaped on `Cmd::Retry` / `Cmd::Stop`.

---

### Phase 4 (`#812`) — TCP+TLS (`rustls`), Auth/ACL (`ERR_DENIED`), Typed DTOs + `schema`

**Crates touched:** `crates/protocol/`, `crates/daemon/`, `crates/core/`.
**Out of scope:** WebSocket transport and Web UI clients (Phase 5).

#### 4.1. TCP+TLS with SHA-256 cert fingerprint pinning (`rustls`)
- Reuse `rustls` (already in `Cargo.lock` via `ureq`); add cert generation crate (e.g. `rcgen`) only after checking `deny.toml`.
- **Client (`crates/protocol/src/transport.rs`):** `TcpTlsTransport` with custom constant-time SHA-256 `ServerCertVerifier` (TOFU / pinned fingerprint, no system CA requirement), `is_local_unix() -> false`:
  - Enforce a strict connect + TLS handshake timeout (`TcpStream::connect_timeout` + bounded read/write timeout during `complete_io`, cleared after handshake) so a dead/blackholed peer can never hang connection setup.
  - Implement `Transport::shutdown()` via `TcpStream::shutdown(Shutdown::Both)` so `MuxClient`'s `Ping`/`Pong` watchdog recovers deterministically from half-open TCP after host sleep or Wi-Fi roaming (without needing OS-specific `#[cfg(target_os)]` TCP keepalive tuning outside `crates/sys`).
- **Daemon (`crates/daemon/src/server/event_loop.rs`):** replace bare `MioListener` / `MioStream` with static-dispatch enums `ListenerKind` / `PeerStream` (`Unix`, `TcpTls`):
  - `PeerStream::TcpTls { tcp: mio::net::TcpStream, tls: Box<rustls::ServerConnection> }` drives `read_tls` / `process_new_packets` / `write_tls` non-blockingly inside `mio::Poll`.
- Add optional `--listen-tls <addr>` flag/config on `protoagentd`:
  - Auto-generates self-signed Ed25519 cert + key in `~/.protoagent/tls/` (`0600` key perms); optionally allow `--tls-cert` / `--tls-key` overrides.
  - Expose `tls_addr` and `tls_fingerprint` in `protoagent node-info`.
- **Security invariant:** reject binding plaintext TCP on any non-loopback address (only `127.0.0.1` / `::1` permitted without TLS).

#### 4.2. Bearer Auth & Centralized ACL (`ERR_DENIED`)
- Store/auto-generate 32-byte random token (base64url) in `~/.protoagent/auth.token` (mode `0600`). **Never log tokens.**
- Validate `Hello.auth` (`Bearer <token>`) using `subtle::ConstantTimeEq` (already in `Cargo.lock`) on every non-Unix connection; keep `Hello.auth` optional on Unix sockets (`0700` dir / `0600` sock).
- Missing/invalid token on non-Unix transport returns `ERR_DENIED` (`"denied"`) and closes.
- Define `PeerScope` (`Full`, `ReadOnly`, `Project(PathBuf)`) and enforce `check_acl(scope: &PeerScope, req: &Request) -> Result<(), &'static str>` centrally in `crates/daemon/src/server/dispatch.rs` **before** dispatching into `HANDLERS`:
  - Denied requests return `Response { id, ok: false, code: Some(ERR_DENIED), error: ... }` **without** dropping the connection.
  - `ReadOnly` allows read-only RPCs (`List`, `Health`, `Machine`, `Projects`, `Project`, `Assignments`, `ReadFile`, `ListFiles`, `StatFile`, `FindFiles`, `SearchFiles`, `GitFileDiff`, `GitRepoStatus`, `Screen`, `Activity`, `Github`, `GithubPr`, `GithubCiLog`, `AgentCatalog`, `WatchDelta`, `Attach { mode: ReadOnly }`).
  - `Project(root)` additionally verifies `workdir`/`path`/`root` resolves inside `root`.

#### 4.3. Typed Response DTOs & Optional `schema` Feature
- Move pure serializable wire DTOs into `crates/protocol/src/types/` (no `protocol → core` dependency):
  - `ProjectSummary`, `ProjectSnapshot`, `Assignment`, `github::View`, `PrDetail`, `CiLog`, `pipeline::Run`, `activity::Turn`, `MovePlan`, `MovePackage`.
- Re-export them from `protoagent-core` for zero churn across internal callers.
- Add optional Cargo feature `schema` (`schemars`) with `#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]` on `Request`, `Response`, `WatchDeltaFrame`, `AttachEvent`, `ControlFrame`, and response DTOs.

#### Test matrix
- Unauthenticated or wrong-token non-Unix connection receives `ERR_DENIED` and closes.
- `read_only` token allows reads and returns `ERR_DENIED` on mutations while keeping the socket open.
- `project:<path>` token allows scoped project and denies other paths.
- Non-loopback plaintext TCP bind is rejected at startup.
- `TcpTlsTransport` accepts matching SHA-256 fingerprint and rejects mismatched fingerprint.
- `TcpTlsTransport` enforces connect/handshake timeout against a silent TCP listener and recovers from half-open silence via `MuxClient` `Ping`/`Pong` + `Transport::shutdown()`.
- End-to-end multiplexed v3 session (`RPC + WatchDelta + Attach`) over `TcpTlsTransport` with Bearer auth.
- `cargo test -p protoagent-protocol --features schema` emits valid JSON Schema without depending on `protoagent-core`.

---

### Phase 5 (Deferred) — WebSocket & Web UI

Out of scope until a Web UI / browser / IDE extension is planned. v3 frames map 1:1 onto binary WebSocket messages (`ws://127.0.0.1` / `wss://`), reusing the exact same framing, compression, multiplexing, and auth/ACL layers with zero double-serialization.

---

## Engineering Pitfalls & Invariants Checklist

- **Zip-bomb OOM:** Always decompress with a streaming `.take(MAX_UNCOMPRESSED_FRAME + 1)` cap; never `zstd::decode_all`.
- **Head-of-line blocking:** Always drain `high_tx` before slicing `<= 32 KiB` round-robin chunks from `attach_rr`.
- **`WindowUpdate` overflow:** Use `checked_add` and cap credit to avoid wraparound.
- **`rustls` inside `mio`:** Handle `wants_write()`, partial TLS writes, and `WouldBlock` cleanly on every event tick without busy-spinning.
- **Half-open TCP after sleep / network drop:** Never rely on OS `EOF` or TCP `ConnectTimeout` alone. `nodes::ssh()` must carry `ServerAliveInterval`/`ServerAliveCountMax`, `nodes::probe()` must have a wall-clock timeout and `Cmd::Retry`/`Cmd::Stop` cancellation (with `kill` + `wait`, no zombies), `MuxClient` must drive active `Ping`/`Pong` liveness timeouts and unblock its reader via `Transport::shutdown()`, and `TcpTlsTransport` must bound connect + TLS handshake.
- **macOS `SO_RCVTIMEO` / `SO_SNDTIMEO`:** Never call `set_*_timeout` after peer close (`EINVAL` on macOS; see PR `#807`).
- **Daemon reaper `ECHILD` in tests:** Route any test `git` / subprocess helpers executed after `Manager::start_background_tasks()` through `protoagent_sys::output(...)` (see PR `#807`).
- **Crate dependency direction:** Keep `sys ← protocol ← core ← {daemon, cli, ui}` strictly acyclic.
- **License policy:** Run `cargo deny check` whenever adding `zstd`, `rcgen`, or `schemars`.

---

## Verification Commands

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace
cargo test -p protoagent-protocol --features schema   # Phase 4
cargo deny check                                     # When adding new crates (needs network)
```
