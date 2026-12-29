# Implementation Plan: Integrating All 13 CLI Agents into `protoagent` via ACP & Unified Headless RPC

> **Status:** Systems-engineering + AI-engineering + Product architecture sign-off (`2026-12-29`) — ready for Wave 0–5 execution.

Detailed, crate-by-crate engineering plan for connecting all 13 researched coding CLI agents (**11 native ACP** + **`codex app-server`** + **`pi --mode rpc`**) into `protoagent`, tracked by [protoagent#928](https://github.com/protoagent/protoagent/issues/928) (`AcpBackend`) and [protoagent#927](https://github.com/protoagent/protoagent/issues/927) (`CodexAppServer`).

Empirical ground truth comes from [`acp-cli-matrix.md`](acp-cli-matrix.md) and the 13 per-agent dossiers under [`cli-agents/`](cli-agents/) (verified `2026-12-29`). All design choices obey [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md) and Rust 2021 / MSRV 1.89 invariants:
- **Sync `core` (no `tokio`), `std::thread + mio` daemon (no `tokio`)** — `tokio` stays strictly in `crates/ui` (`ARCH-02`).
- **OS boundary isolation** — `#[cfg(target_os)]` stays strictly in `crates/sys` (`ARCH-03`).
- **Single-writer persistence & crash-only recovery** — daemon owns session state; UI/CLI remain thin socket views.
- **Bounded queues, unchanged `lock_order.rs`, zero zombies** (single process-wide `reaper` thread + `ExitsState`).
- **Frozen v1 formats & backwards-compatible v2 wire additions** (optional serde fields + `HelloAck::caps` feature flag + flat `CanonicalEnvelope` with `IgnoredAny` → `CanonicalEvent::Unknown`).
- **Explicit error handling** — `thiserror` for matched error enums (`DriverError`), `anyhow::Result` with `.context(...)` in daemon/CLI; `lock().unwrap()` stays for crash-only mutexes, zero other non-test `unwrap()`.

---

## 1. Executive Summary & Architectural Thesis

### Why ACP Cannot Reuse `stream-json` Passthrough

Today's headless pipeline (`crates/core/src/feed.rs` + `crates/daemon/src/manager/reader.rs`) treats stdout as a **stateless, append-only NDJSON log** echoed straight into `RotatingLog` and `Hub`, while `input-mux` writes raw user lines to stdin. That works for Claude Code and `agy --output-format stream-json`, but breaks for ACP for four structural reasons:

1. **Stateful handshake:** `initialize` → `session/new` (or `session/load` / `session/resume`) must run and correlate JSON-RPC `id`s before any user prompt can be sent.
2. **Turn boundaries live in RPC replies, not notifications:** `session/prompt` completes via its matching JSON-RPC response (`stopReason`, `usage`), not a standalone `result` line.
3. **Bidirectional agent → client requests:** `session/request_permission`, `elicitation/create`, `fs/{read,write}_text_file`, and `terminal/*` carry an agent-assigned JSON-RPC `id` that the daemon must answer on stdin.
4. **Wide vendor variation across 11 native ACP CLIs:** three launch shapes, nullable `agentInfo`, camelCase+snake_case duplicates, three incompatible `session/new` option schemas, `-32603` auth errors, sparse capability objects, URI mode IDs, and custom `sessionUpdate` / vendor RPC methods.

### Core Design: Single-Owner Shard Actor, Zero-Reparse Hot Path, & Crash-Consistent Blobs

```text
   server ("rpc-io" for BlobGet/BlobPut) / watchdog / FsWorkerPool / ExitsState
                         │  DriverMailbox (AtomicBool shutdown, AtomicU64 tick,
                         │  host_replies[32], commands[16]) + wake pipe
                         ▼
  ┌────────────────────────────────────────────────────────────────────────────────────────┐
  │ out-mux-<k> shard thread (SINGLE OWNER of SessionDriver — NO driver Mutex, strict FIFO)│
  │   ALWAYS drains stdout POLLIN (never paused on stdin congestion -> zero pipe deadlock) │
  │                                                                                        │
  │   SessionChannel          core (Sans-I/O, 0 I/O/locks)         Single-Batch Commit     │
  │  ┌────────────────┐      ┌─────────────────────────────┐      ┌──────────────────────┐ │
  │  │ DedicatedPipe  │◄────►│ trait SessionDriver         │      │ DeltaCoalescer       │ │
  │  │  (input.rs     │bytes │  • AcpDriver (Init->V1|V2)  │Vec   │ scratch: Vec<u8>     │ │
  │  │   4 MiB queue; │      │  • CodexAppServerDriver     │Act   │ lock(LOG) ONCE:      │ │
  │  │   2 MiB soft   │      │  • PiRpcDriver              ├─────►│  • log.append(batch) │ │
  │  │   user limit,  │      │  • driver/common.rs:        │      │  • Feed::apply_event │ │
  │  │   2 MiB RPC    │      │    LineSplitter (8 MiB,     │      │  • hub.broadcast     │ │
  │  │   reserve) OR  │      │    DiscardUntilNewline,     │      │  • flush on boundary │ │
  │  │ MultiplexedPeer│      │    shrink_to 16 KiB),       │      └──────────────────────┘ │
  │  └───────┬────────┘      │    TurnFingerprinter (128b),│                               │
  │          │               │    BlobSpillPolicy (256 KiB)│      Async Host & Blob I/O    │
  │          ▼               └─────────────────────────────┘      ┌──────────────────────┐ │
  │   ┌──────────────┐                                            │ blob-io (1 thread)   │ │
  │   │ WireRing     │  256 KiB raw RAM; zero-alloc ASCII         │  • SHA-256 + atomic  │ │
  │   │ (redacted)   │  byte scan; optional 2 MiB wire.jsonl      │    BlobStore persist │ │
  │   └──────────────┘                                            │ fs-callbacks (2..3)  │ │
  │                                                               │  • HostCall::Fs*     │ │
  └───────────────────────────────────────────────────────────────┴──────────────────────┘
```

1. **Single-owner shard actor with priority-separated `DriverMailbox` (zero driver lock, strict FIFO):**
   `SessionDriver` lives in `crates/core/src/driver/` as a pure synchronous state machine (zero I/O, zero `Mutex`, deterministic `now_ms: u64`) and is **owned exclusively** by its assigned `out-mux-<k>` shard thread (`ShardSession::driver: Option<Box<dyn SessionDriver>>`). `crates/daemon/src/lock_order.rs` stays completely **untouched** (`SPAWN=1..ECHO=10, LEAF=11, SIGNAL=12`). External callers interact through a priority-separated `DriverMailbox` (`shutdown: AtomicBool`, `pending_tick_ms: AtomicU64`, `host_replies` capped at `32`, `commands` capped at `16`) and wake the shard pipe — so `HostReply` and `Shutdown` can **never** be starved or dropped by user command bursts.
2. **Flat two-layer `CanonicalEnvelope` (`protoagent_acp_v1`) with manual `Deserialize`, `scope_id`, & `Box<RawValue>`:**
   - Wire format: `{"v":1,"proto":"acp","event":"<kind>","data":{...}}` plus optional `"scope_id":"<subagent_id>"` (omitted when `None`) for nested subagent routing from Wave 0.
   - Manual `Deserialize` (~30 LOC) avoids `serde_json`'s internal `Content` buffering completely: `Ext` captures `"data"` directly as `Box<RawValue>` (zero `Value` tree allocation), and unknown `"event"` tags skip `"data"` via `serde::de::IgnoredAny` → `CanonicalEvent::Unknown`.
   - Core semantic layer includes typed `SessionCapabilities`, `TurnReplace`, `FeedReset`, and all core stream events.
3. **Feature detection + unconditional defensive normalization (minimal TOML `[acp]`):**
   `AcpDriver` applies defensive normalization **unconditionally** (`Option<AgentInfo>`, camelCase+snake_case aliases, omitting `"cursor": null`, `configOptions`-first fallback, omitted booleans defaulting to `false`, URI prefix stripping, `"[MODE_UPDATE] "` handling, `PermissionOptionKind` matching) and selects `AcpProtocolState::V1` vs `V2` **internally after parsing `initialize`**. TOML `[acp]` holds only pre-spawn/unnegotiable facts (`binary`, `args`, `transport`, `handshake_timeout_ms`, `bypass_args`, `non_bypass_args`, `auth_matchers`, `auth_hint`, `steering_method`, `client_meta`, `enable_fs_callbacks`, `enable_terminal_callbacks`).
4. **Full data completeness & deadlock-free backpressure (`input.rs` 4 MiB reserve + crash-consistent `BlobStore` + `LineSplitter` recovery):**
   - **Never stop draining `stdout`:** `out-mux-<k>` always polls `POLLIN` on every session's `stdout`. On `crates/daemon/src/input.rs` (`MAX_QUEUED_INPUT = 4 << 20` = `4 MiB`), user prompts/commands stop with `ERR_BUSY` at `2 MiB` so the upper `2 MiB` stays strictly reserved for RPC replies (`HostCallResult`, `request_permission`, `session/cancel`). If a wedged agent stops reading `stdin` past `STDIN_STALL_TIMEOUT_MS` (`30_000 ms`), the session fails cleanly instead of deadlocking.
   - **Durable-before-emit `BlobStore`:** Payloads `> 256 KiB` move to `FsWorkerPool` for **off-shard SHA-256 hashing** and atomic temp+rename into `<logs_dir>/<session>.blobs/<sha256>`. Only that session holds its pending `EmitFeed` event in FIFO order until `HostReply::BlobPersisted` arrives — **zero dangling `BlobRef`s on `SIGKILL`**, zero millisecond hashing stalls on `out-mux-<k>`. Remote UI clients upload/download blobs symmetrically via `Request::BlobPut` (`<= 2 MiB` raw) and `Request::BlobGet` (`<= 1 MiB`), both executed on the existing `"rpc-io"` pool (`crates/daemon/src/server/worker_pool.rs`). Global `512 MiB` GC evicts **stopped** sessions oldest-first and never evicts blobs pinned by running sessions.
   - **`LineSplitter` hardening:** recovers from `> 8 MiB` lines via `DiscardUntilNewline` and calls `buf.shrink_to(16 * 1024)` after any frame `> 64 KiB`.
5. **Hot-path performance (`DeltaCoalescer` + single-batch commit + zero-reparse `Feed::apply_event` + case-insensitive `WireRing`):**
   Adjacent `TextDelta` / `ThoughtDelta` merge within each `OUT_READ_BUDGET = 64 KiB` read burst; one reusable `scratch: Vec<u8>` buffer does a single `log.append`, direct in-memory `Feed::apply_event(&ev)` (eliminating double JSON parsing inside the daemon!), and one `hub.broadcast_output`. `WireRing` stores raw bytes (`256 KiB` RAM) with an ASCII case-insensitive scan (`authenticate`, `token`, `secret`, `api_key`, `apikey`, `authorization`, `bearer`, `cookie`) before incurring JSON redaction.
6. **Defense-in-depth security, async `FsWorkerPool`, unified subreaper, partial-turn-safe `LoadReconciler`, & conformance suite:**
   - `crates/sys/src/sandbox.rs` (`SandboxPolicy`: `bwrap`/Seatbelt, `read_only_workdir`, env allowlist, rlimits) is the **only hard security boundary** across all 13 agents.
   - **All** `HostCall::Fs*` and `BlobStore` hashing/writes run asynchronously on `FsWorkerPool` (`2..=4` `std::thread`s + `crossbeam_channel::bounded(64)`); **never** block `out-mux-<k>` on filesystem I/O or large SHA-256 hashes.
   - `HostCall::TerminalCreate` **must NOT** use `protoagent_sys::spawn_own` (skipped by `watchdog.rs`'s `wait_if_own(pid)`). Spawn via `SandboxedCommand` + `setpgid(0, 0)` + non-blocking pipe on `out-mux-<k>` (`4 MiB` ring × `8` per session) and reap via the existing process-wide `reaper` → `ExitsState` → `DriverMailbox::host_replies`.
   - `LoadReconciler` persists `TurnRecoveryState` (`base_turn_idx`, 32 × 128-bit `turn_fingerprints`, `in_progress_turn`) in session metadata (O(1) startup load, immune to `.log.3` rotation) and emits `CanonicalEvent::TurnReplace { turn_idx }` when recovering a partial turn after `SIGKILL`.
   - Offline golden conformance suite (`crates/core/tests/driver_conformance.rs`, `< 5 ms`) + periodic live drift probe (`acp-lab/probe.py --phase handshake --diff-baseline`).
7. **Pure-`core` AI-Engineering & Agentic Control Plane (zero extra locks, threads, or `tokio`; `< 5 µs` hot-path overhead):**
   - `CanonicalEnvelope::ts_ms: u64` + structured `TokenUsage` (`cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`) + `PricingCatalog` make `max_usd` (`orchestration.md` B4/B5), TTFT, and prompt-cache hit-ratio tracking work across all 13 agents.
   - `CanonicalEvent::Compaction` + `SessionControl::Compact` + 80% window handoff trigger manage long-context degradation.
   - `PermissionScope` + pure `PermissionPolicy` (reusing `crates/core/src/activity::read_only`) unify safe auto-approvals and wide-scope warnings across all 13 agents.
   - `TurnErrorKind` taxonomy + bounded semantic `LoopDetector` circuit breaker handle rate limits, context overflows, and tool-thrashing loops deterministically.
   - `ModelIntent`/`EffortTier` aliases, `drops_mcp_servers` fail-fast preflight, and cross-agent `PortableHandoff` (stripping raw `ThoughtDelta`) let pipelines orchestrate any pair of agents safely.

### 13-Agent Classification Matrix (Product Support Tiers)

| Support Tier | Agents | Count | Transport | Rollout Wave | Notes |
|---|---|---:|---|---|---|
| **First-Class Supported** *(alongside existing `claude`)* | `agy`, `opencode`, `gemini`, `kimi`, `cursor` | 5 | `AcpDriver` | Wave 2A | Full UI/pipeline parity, `preflight.rs` version/auth/MCP checks, smoke-tested per release |
| **First-Class Supported** — Non-ACP Stateful RPC | `codex` (`codex app-server`) | 1 | `CodexAppServerDriver` (or external `codex-acp` via `[acp]`) | Wave 2B (`DedicatedPipe`) → Wave 4 (`MultiplexedPeer`) | Flagship #927 — moved ahead of Generic ACP! Omits `"jsonrpc": "2.0"`, 111/88/10 v2 schema, 14 hooks |
| **Generic / Community ACP Profiles** | `cline`, `vibe`, `goose`/`goose-acp`, `copilot`, `auggie`, `qwen` | 6 | `AcpDriver` | Wave 3 | TOML `[acp]` out-of-the-box; no per-release SLA for upstream CLI bugs (`qwen` easily promoted if demand warrants) |
| **Generic / Community** — Minimalist RPC | `pi` (`pi --mode rpc`) | 1 | `PiRpcDriver` (or external `pi-acp` via `[acp]`) | Wave 4 (optional) | Tiny JSONL state machine (`189 ms`), strict LF framing, `agent_settled` |

---

## 2. Per-Agent Integration Cards (All 13 Agents)

Defensive normalization runs unconditionally inside `AcpDriver` for every agent. Each card separates what is handled automatically from its minimal **TOML `[acp]`** pre-spawn config.

### Tier A — First-Wave Native ACP

#### 1. `agy` (`1.6.5` — [`cli-agents/agy.md`](cli-agents/agy.md))
- **Profile & Transport:** Add `[acp]` (`args = ["acp"]`) to `AGY_TOML`, keeping `AgentKind::Agy`, `DetectKind::Agy`, `AgyMoveBundle`, `conversation_summaries.db`, `agy-models.json` catalog, and `osc7501_turns = true`. Add explicit switch (`headless_transport = "acp"` vs `"stream-json"` rollback flag).
- **TOML `[acp]`:** Minimal (`args = ["acp"]`).
- **Auto-normalized:** camelCase/snake_case capability aliases (`loadSession`/`load_session`, `sessionCapabilities`/`session_capabilities`, `mcpCapabilities`/`mcp_capabilities`); prefers `configOptions` (`model`, `thought_level`, `mode`) over redundant `modes`+`models`.
- **Resume / Replay:** Prefer `session/resume` (advertised in `sessionCapabilities`); fall back to `session/load` with `LoadReconciler`.
- **PTY Fallback:** Unchanged (`agy` + OSC 7501, no hooks).
- **Win over `stream-json`:** Interactive permission cards, clean `session/cancel`, and live model/effort/mode switching without restart.

#### 2. `opencode` (`v2.6.7` — [`cli-agents/opencode.md`](cli-agents/opencode.md))
- **Profile & Transport:** Add `[acp]` (`args = ["acp"]`, verify `--standalone` behavior — see Risk Matrix §6) to `OPENCODE_TOML`, keeping `AgentKind::Opencode` and `DetectKind::Sqlite` (`opencode.db`). `sandbox_writable = [".local/share/opencode", ".config/opencode"]`.
- **TOML `[acp]`:** `args = ["acp"]`, `client_meta = { "opencode/child-session-updates": true }` (and opt into `elicitation.form`, `session.compaction`).
- **Auto-normalized:** `configOptions`-only (`model`, `thought_level`, `mode` — no top-level `modes`/`models`); omitted `promptCapabilities.audio` defaults to `false`; child session updates route via `CanonicalEnvelope::scope_id`.
- **Resume / Replay:** `session/resume` → fallback `session/load` (`LoadReconciler`). Structured diff previews on `request_permission` flow directly into `Item::Permission.patch` (spilling to `BlobRef` if `> 256 KiB`).
- **PTY Fallback:** Existing `opencode` TUI + SQLite `opencode.db` (`hooks() -> None`).
- **Avoid:** Do **not** integrate `opencode serve` HTTP/Basic-auth daemon; native `opencode acp` (`503 ms`) avoids dual-daemon lifecycle.

#### 3. `gemini` (`0.74.1` — [`cli-agents/gemini.md`](cli-agents/gemini.md))
- **Profile & Transport:** Built-in `GEMINI_TOML` (`family = "acp"`, `launch = "gemini"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".gemini"]`, `sandbox_env = ["GEMINI_API_KEY"]`).
- **TOML `[acp]`:** `args = ["--acp"]`; `enable_fs_callbacks = false` (Wave 2) → `true` (Wave 3, async `FsWorkerPool`).
- **Auto-normalized:** reads `modes` (`autoEdit` camelCase — CLI uses `auto_edit` snake_case) + `models` when `configOptions` is absent; converts `"[MODE_UPDATE] <mode>"` text chunks into `CanonicalEvent::ConfigUpdate`; UI disables Resume/Fork/List/Delete automatically via `SessionCapabilities` (`sessionCapabilities` = `{close}` only).
- **Host Callbacks:** Calls `fs/read_text_file` & `fs/write_text_file` (never `terminal/*`) when advertised, guarded to `root` excl. `~/.gemini`.
- **Resume / Replay:** `session/load` with `LoadReconciler` (no `session/resume`, no `session/fork`).
- **PTY Fallback:** Optional Wave 5 `GeminiHookAdapter` (`.gemini/settings.json`, 11 events incl. `BeforeModel`/`BeforeToolSelection`/`BeforeTool`; plain-text exit ≠ `0`/`1` denies and `agent_id` is absent).

#### 4. `qwen` (`0.34.0` — [`cli-agents/qwen.md`](cli-agents/qwen.md))
- **Profile & Transport:** Built-in `QWEN_TOML` (`family = "acp"`, `launch = "qwen"`, `[acp] args = ["--acp"]` — **flag, NOT subcommand**, `sandbox_writable = [".qwen"]`, `sandbox_env = ["OPENAI_API_KEY", "DASHSCOPE_API_KEY"]`).
- **TOML `[acp]`:** `args = ["--acp"]`, optional `client_meta = { "qwen.structuredQuestions": true }`.
- **Auto-normalized:** `shell_output` appends to active tool output (spilling to `BlobRef` if `> 256 KiB`); `a2ui` preserved verbatim as `CanonicalEvent::Ext { namespace: "qwen", kind: "a2ui", payload: Box<RawValue> }` (rendered via `FallbackExtCard` until a dedicated `ExtCardRenderer` lands; interactive replies flow back via `SessionControl::ExtCommand`); maps `configOptions.reasoning_effort` + `workflow_mode`; pre-auth `-32000` with `data.authMethods` (`_meta.type = "terminal"`, `args = ["--auth-type=openai"]`) surfaces `AuthRequired`.
- **Host Callbacks:** Calls `fs/*` (disabled automatically inside Qwen sandbox); never calls `terminal/*`.
- **Resume / Replay:** `session/resume` → fallback `session/load` (`LoadReconciler`).
- **PTY Fallback:** Optional Wave 5 `QwenHookAdapter` — 23 **Claude-compatible** events **with `agent_id`**, reusing `daemon/src/hooks.rs`. Avoid `qwen serve` (Stage 1 experimental).

#### 5. `kimi` (`2.11.1` — [`cli-agents/kimi.md`](cli-agents/kimi.md))
- **Profile & Transport:** Built-in `KIMI_TOML` (`family = "acp"`, `launch = "kimi"`, `[acp] args = ["acp"]`, `sandbox_writable = [".kimi-code"]`, `sandbox_env = ["MOONSHOT_API_KEY", "KIMI_API_KEY"]`). **Never reference deprecated PyPI `kimi-cli 1.52.0`.**
- **TOML `[acp]`:**
  - `args = ["acp"]`
  - **CRITICAL permission inversion:** `bypass_args = ["--auto"]` ("Never Ask"), **NOT** `--yolo` ("Ask When Needed")!
  - `steering_method = "_session/steering"` (mid-turn user input).
  - `enable_fs_callbacks = false` / `enable_terminal_callbacks = false` (Wave 2) → `true` (Wave 3, async `FsWorkerPool` + unified reaper).
- **Behavioral notes:** `session/list` filters by `visibility: "acp"` (PTY sessions hidden from ACP list). Never parse/use `kimi -r` from stdout hints (`writeResumeHint` bug in `2.11.1`; real CLI flag is `-S`).
- **Host Callbacks:** **Invokes ALL 7 callbacks (`fs/*` AND `terminal/*`)** when advertised!
- **Resume / Replay:** `session/resume` → `session/load` (`session/fork` supported, ignores `mcpServers`/`additionalDirectories`).
- **PTY Fallback:** Optional Wave 5 TOML `[[hooks]]` (`~/.kimi-code/config.toml`, 20 events, `exitCode === 2` blocks, fail-open otherwise, `agent_name` only).

### Tier B — Second-Wave Native ACP

#### 6. `cursor` (`2026.12.23-045d656` — [`cli-agents/cursor.md`](cli-agents/cursor.md))
- **Profile & Transport:** Built-in `CURSOR_TOML` (`family = "acp"`, `launch = "cursor-agent"`, `[acp] args = ["acp"]`, `sandbox_writable = [".cursor"]`, `sandbox_env = ["CURSOR_API_KEY"]`). Requires `>= 2026.12.x` (`2026.01.28` lacks `acp`).
- **TOML `[acp]`:** `args = ["acp"]`, `client_meta` opt-in for `subagents = {}`.
- **Auto-normalized:** `agentInfo: null` accepted via `Option<AgentInfo>`; `"cursor": null` never serialized in `session/list`; `subagent_spawned`/`subagent_state_update` populate `CanonicalEvent::SubagentScope` and route nested events via `CanonicalEnvelope::scope_id`; unknown vendor `cursor/*` outbound requests answered with `-32601` and recorded in `WireRing`.
- **Host Callbacks:** None (`fs/*` and `terminal/*` never called).
- **Resume / Replay:** `session/load` only — **CRITICAL:** `acp-sessions/<id>/store.db` is **separate** from PTY `chats/`! No `session/fork`.
- **PTY Fallback:** Optional Wave 5 `CursorHookAdapter` (`.cursor/hooks.json`, 21 events, per-hook `failClosed: true` default fail-open; Cursor also auto-loads `.claude/settings.json`).

#### 7. `cline` (`3.0.77` — [`cli-agents/cline.md`](cli-agents/cline.md))
- **Profile & Transport:** Built-in `CLINE_TOML` (`family = "acp"`, `launch = "cline"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".cline"]`).
- **TOML `[acp]`:** `args = ["--acp"]`, `non_bypass_args = ["--auto-approve", "false"]` (one-shot CLI defaults to **yolo** — always pass `--auto-approve false` unless bypass is explicitly requested).
- **Behavioral notes:** Minimalist ACP set (`sessionCapabilities` & `mcpCapabilities` absent); emit `CanonicalEvent::Notice` when `mcpServers` are configured because **`3.0.77` silently drops `mcpServers` in `session/new`**; no `plan`, `available_commands_update`, or `usage_update`; `set_config_option` exposes `"provider"`, `"organization"`, `"model"`, `"mode"`, `"auto_approve"`. **Do NOT pass `--hooks-dir`** (`CLINE_HOOKS_DIR` is unread in `3.0.77`).
- **Host Callbacks:** None.
- **Resume / Replay:** `session/load` (`resourceNotFound` if empty); no `session/list`/`fork`/`resume`/`close`/`delete`.

#### 8. `vibe` (`3.2.9` — [`cli-agents/vibe.md`](cli-agents/vibe.md))
- **Profile & Transport:** Built-in `VIBE_TOML` (`family = "acp"`, **`launch = "vibe-acp"`** — dedicated binary, NOT `vibe --acp`, `sandbox_writable = [".vibe"]`, `sandbox_env = ["MISTRAL_API_KEY"]`).
- **TOML `[acp]`:** `handshake_timeout_ms = 15_000` (`4.2s` Python cold start!), `enable_fs_callbacks = false` / `enable_terminal_callbacks = false` (Wave 2) → `true` (Wave 3). Future Wave 4 candidate for `MultiplexedPeer` via `vibe-app-server --multiplex`.
- **Auto-normalized:** prefers `session/set_config_option` (`configId = "model"`) when `configOptions` exposes `category == "model"`; skips SSE MCP servers cleanly with a `Notice` (`ConfigurationError`); maps `_session/retrying` to `Notice` / `Ext { namespace: "vibe", kind: "retrying", .. }`.
- **Host Callbacks:** **Invokes ALL 7 callbacks (`fs/*` AND `terminal/*`)** when advertised!
- **Resume / Replay:** Full `session/{resume,load,fork,list,close,delete}`.
- **PTY Fallback:** Optional Wave 5 `VibeHookAdapter` (`hooks.toml`, 9 events, per-hook `strict: true` — no exit-2 convention, supports prompt/tool/response rewrites and Claude/Kimi plugin adapters).

#### 9. `goose` / `goose-acp` (`1.64.0` — [`cli-agents/goose.md`](cli-agents/goose.md))
- **Profile & Transport:** Built-in `GOOSE_TOML` (`family = "acp"`, `launch = "goose-acp"` — `1 ms` Rust binary — fallback `goose acp` `4 ms` if `localInference` / `--enable-scheduler` needed; `sandbox_writable = [".config/goose"]`).
- **TOML `[acp]`:** `auth_matchers = [{ code = -32603, contains = "GOOSE_PROVIDER" }]` + `auth_hint = "goose configure"`.
- **Auto-normalized:** `_goose/unstable/session/update` (`usage_update`, `status_message`) maps into `Usage` / `Notice` or `Ext { namespace: "goose", .. }`.
- **Host Callbacks:** None verified (`agent_requests.rs`).
- **Resume / Replay:** `session/load` (`sessionCapabilities`: `list`, `delete`, `close`; `fork` lives in CLI `goose session --fork`).

#### 10. `copilot` (`1.0.129` — [`cli-agents/copilot.md`](cli-agents/copilot.md))
- **Profile & Transport:** Built-in `COPILOT_TOML` (`family = "acp"`, `launch = "copilot"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".copilot"]`).
- **TOML `[acp]`:** `args = ["--acp"]`, `steering_method = "_session/steering"` (identical to Kimi), `client_meta` subscribing to `_meta["github.com/copilot"].events = ["assistant.turn_start", "assistant.idle", "session.idle"]`. Only set `approveReadOnlyShellCommands` when the user explicitly selects auto/accept-edits, never in manual Ask mode.
- **Auto-normalized:** strips URI prefix on `modes` / `configOptions.mode` display labels (`https://agentclientprotocol.com/protocol/session-modes#agent` → `"Agent"`, preserving exact raw URI as wire `value`).
- **Resume / Replay:** `session/load` (`sessionCapabilities`: `close`, `list`).
- **PTY Fallback:** Optional Wave 5 hooks (`.github/hooks/*.json` / `~/.copilot/hooks/*.json` / `.claude/settings.json` compat; asymmetric policy: timeout = allow, error = deny).

#### 11. `auggie` (`1.3.1` — [`cli-agents/auggie.md`](cli-agents/auggie.md))
- **Profile & Transport:** Built-in `AUGGIE_TOML` (`family = "acp"`, `launch = "auggie"`, `[acp] args = ["--acp"]`, `sandbox_writable = [".augment"]`).
- **TOML `[acp]`:** `args = ["--acp"]`.
- **Auto-normalized:** sparse `promptCapabilities` (`{"image": true}` — omitted `audio`/`embeddedContext` default to `false`); `optionId` in `request_permission` is numeric string `"0"`, `"1"`, … (matched strictly by `kind`); no `session/fork` or `session/set_mode`; maps `usage_update.cost.amount` (USD) for pipeline `max_usd`. Optional `_auggie/enhancePrompt` composer action works via `SessionControl::ExtCommand`.
- **Host Callbacks:** None.
- **Resume / Replay:** `session/resume` → `session/load` (`close`, `list`, `resume`, `additionalDirectories`).

### Tier C — Non-ACP Stateful RPC

#### 12. `codex` (`0.180.0` — [`cli-agents/codex.md`](cli-agents/codex.md), Issue #927)
- **Primary Transport (Wave 2B on `DedicatedPipe` → Wave 4 `MultiplexedPeer`):** **`CodexAppServerDriver`** (`codex app-server --listen stdio://`), emitting canonical `protoagent_acp_v1`. Promoted ahead of Generic ACP profiles so all 4 product flagships (`claude`, `codex`, `opencode`, `agy` + `gemini`) ship first.
  - **MUST tolerate missing `"jsonrpc": "2.0"`** on every inbound frame (`schemas/codex/JSONRPCMessage.json` omits it completely).
  - Mapping: `initialize` → `initialized` → `thread/start|resume|fork` (`lastTurnId`); `turn/start` → `turn/started` (`Submit`) → `turn/completed` (`TurnEnd`); `turn/steer` (`expectedTurnId`) / `turn/interrupt`; `item/agentMessage/delta` → `TextDelta`; `item/reasoning/*Delta` → `ThoughtDelta`; `turn/diff/updated` → inline patch (or `BlobRef`); `turn/plan/updated` → `Plan`; `thread/tokenUsage/updated` → `Usage`; `item/{commandExecution,fileChange,permissions}/requestApproval` → `PermissionRequest`; `item/tool/requestUserInput` → `ElicitationRequest`; `serverRequest/resolved` → `PermissionResolved`; nested subagent threads populate `CanonicalEnvelope::scope_id`.
- **Zero-code fallback:** External `codex-acp` adapter works via TOML `[acp]`.
- **Hooks upgrade (Wave 5):** Optional 14-event TOML hooks (`command`, `mcp_tool`, `prompt`, `agent`, `onFailure`, `trusted_hash` / `--dangerously-bypass-hook-trust`).

### Tier D — Non-ACP Minimalist RPC

#### 13. `pi` (`1.12.0` — [`cli-agents/pi.md`](cli-agents/pi.md))
- **Primary Transport (Wave 4, optional):** **`PiRpcDriver`** (`pi --mode rpc`, ~200–250 LOC), emitting canonical `protoagent_acp_v1`.
  - **Package:** `@earendil-works/pi-coding-agent` (NOT `@mariozechner/pi-coding-agent`).
  - **Strict LF-only framing** (`b'\n'`, never `U+2028`/`U+2029`).
  - Wait for **`agent_settled`** (NOT `agent_end`) for `TurnEnd`; check `prompt` reply `data.disposition == "handled"`.
  - Map `extension_ui_request` (`select`, `confirm`, `input`, `editor`) → `ElicitationRequest` (`extension_ui_response` on reply); `notify`/`setStatus` → `Notice`.
  - **Note:** Pi has **no built-in tool approval gate** (`SessionCapabilities::has_approval_gate = false` unless an extension adds one).
- **Zero-code fallback:** External `pi-acp` shim works via TOML `[acp]`.

---

## 3. Target Architecture & Crate-by-Crate Changes

### 3.1 `crates/protocol`

1. **`crates/protocol/src/agent.rs`:**
   - Add `AgentKind::Acp` (`config_client_name` → `"acp"`, exhaustive matches across workspace).
   - Define `ACP_CAPS` (`headless: true`, `control_requests: true`, `echoes_input: false`, `has_transcript: false`, `movable: false`, `supports_model: true`, `supports_effort: true`, `default_bypass: false`).
   - Add `HeadlessTransport` (`StreamJson`, `Acp`, `CodexAppServer`, `PiRpc`).
2. **`crates/protocol/src/control.rs`:** (backwards-compatible serde additions)
   - Add `PermissionScope` (`Once`, `CommandPrefix`, `ToolKindSession`, `WorkspacePersistent`, `UnknownWide`) on `PermissionOption` so UI and `PermissionPolicy` distinguish session-prefix grants from persistent wildcard grants.
   - Extend `PermissionDecision` with `SelectOption { option_id: String }`.
   - Extend `SessionControl` with:
     - `SetConfigOption { config_id: String, value: serde_json::Value }`
     - `Steer { text: String }`
     - `Compact`
     - `Authenticate { method_id: String }`
     - `ElicitationReply { request_id: String, action: String, content: Option<serde_json::Value> }`
     - **`ExtCommand { namespace: String, kind: String, payload: Box<serde_json::value::RawValue> }`** (bidirectional action path from interactive `ExtCardRenderer` widgets back to `SessionDriver`).
3. **`crates/protocol/src/types.rs` & `requests.rs`:**
   - Add `cap::ACP = "acp"` to `cap::ALL`.
   - Add `BlobRef`:
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
     pub struct BlobRef {
         /// Lowercase hex SHA-256 content identifier.
         pub sha256: String,
         pub mime: String,
         pub bytes: u64,
         /// UTF-8-safe truncated inline preview (never exceeds `BLOB_PREVIEW_BYTES`).
         pub preview: String,
     }
     ```
   - Add `Request::SessionPrompt { name: String, text: String, #[serde(default)] images: Vec<BlobRef> }` (keeping legacy `Write` for raw PTY / `stream-json`).
   - Add symmetric blob transfer requests (gated by `cap::ACP` with `is_unknown_request` fallback for older remote daemons, per `ARCHITECTURE.md` §2.3):
     - **`Request::BlobPut { session: String, mime: String, data_b64: String }`** — raw payload `<= 2 MiB` so base64 stays safely under `MAX_FRAME = 4 MiB` (`crates/protocol/src/wire.rs`); returns `BlobRef`. Enables remote UI clients (`Daemon::for_node` over SSH) to attach images to `SessionPrompt`.
     - **`Request::BlobGet { session: String, sha256: String, offset: u64, limit: u32 }`** — `limit <= 1_048_576`; returns chunk bytes so large tool outputs, diffs, and media stay well under `MAX_FRAME = 4 MiB`.
     - **Protocol v3 upgrade path (`#810`):** both `BlobGet` and `BlobPut` preserve the same logical contract on v2 (chunked RPC, Wave 1B) and transparently upgrade on Protocol v3 to binary streams (`FLAG_BINARY | FLAG_COMPRESSED | FLAG_FIN` on the low-priority lane — zero base64 overhead, `zstd` compression, zero HoL blocking against `high_tx`).
   - Add wire-shape tests for all three new requests.
4. **`crates/protocol/src/events.rs` *(new — shared wire DTOs for Protocol v3, SDKs, & Plugins)*:**
   - Houses the frozen v1 canonical wire DTOs (`CanonicalEnvelope`, `CanonicalEvent`, `SessionCapabilities`, `TokenUsage`, `UsageScope`, `TurnErrorKind`, `PermissionScope`, plus hand-written zero-buffering `Deserialize`/`Serialize` with `Box<RawValue>` and `IgnoredAny` → `CanonicalEvent::Unknown`) directly in **`crates/protocol`**, obeying `ARCH-01` (zero `protocol → core` dependency).
   - Enables Protocol v3 Phase 4 (`#812` optional `schemars` feature), external SDKs, Web UI (Phase 5), and out-of-process Plugins to consume one single typed contract alongside `daemon` and `ui`.

### 3.2 `crates/core` (Pure Synchronous, Zero `tokio`)

#### `crates/core/src/driver/common.rs` *(new — shared protocol primitives)*

Reused identically by `AcpDriver`, `CodexAppServerDriver`, and `PiRpcDriver`:
- **`LineSplitter`:** splits strictly on `b'\n'` (never `U+2028`/`U+2029`), preserves split UTF-8 across chunk boundaries, enforces `MAX_LINE_BYTES = 8 * 1024 * 1024`. On overflow, enters explicit **`DiscardUntilNewline`** state (emits `CanonicalEvent::Notice`, drops bytes until the next `b'\n'`, never poisons subsequent frames). After processing any frame `> 64 KiB`, calls `buf.shrink_to(16 * 1024)` so idle sessions never pin 8 MiB heap capacity.
- **`RpcCorrelationTable<T>`:** bounded (`MAX_INFLIGHT_RPC = 64`), maps outbound JSON-RPC `id` → pending request metadata with deterministic `now_ms: u64` timeout scanning.
- **`DeltaCoalescer`:** within a single `OUT_READ_BUDGET = 64 KiB` shard burst, merges adjacent `TextDelta` (or adjacent `ThoughtDelta`) sharing the same `(scope_id, message_id)` before serialization (3–5× reduction in JSON lines, `Hub` broadcasts, and UI redraws).
- **`TurnFingerprinter`:** produces 128-bit **turn-level fingerprints** (`[u8; 16]`, truncated SHA-256 of `(turn_idx, role, normalized_text, sorted_tool_call_ids)`). Uses `sha2` (already in `Cargo.lock`; promote to `[workspace.dependencies]` — zero new transitive crates).
- **`BlobSpillPolicy`:** enforces `BLOB_INLINE_LIMIT = 256 * 1024` and builds UTF-8-safe previews (`BLOB_PREVIEW_BYTES = 2 * 1024`). Instead of hashing on `out-mux-<k>`, emits `DriverAction::SpillBlob { spill_id, mime, preview, bytes }` so `FsWorkerPool` computes SHA-256 and persists atomically off-shard.

#### `crates/core/src/driver/mod.rs` & `crates/core/src/driver/acp.rs` *(new — Sans-I/O driver trait & handshake-time v1/v2 transition)*

```rust
//! Sans-I/O headless session driver trait, factory, and actions (zero I/O, zero locks, zero tokio).

use crate::acp::{AcpProfileCfg, TurnRecoveryState};
use crate::feed::acp::CanonicalEvent;
use protoagent_protocol::agent::HeadlessTransport;
use thiserror::Error;

pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PENDING_PROMPTS: usize = 4;
pub const MAX_INFLIGHT_RPC: usize = 64;
pub const MAX_TURN_FINGERPRINTS: usize = 32;

#[derive(Debug, Clone, Default)]
pub struct StartContext {
    pub cwd: std::path::PathBuf,
    pub resume_id: Option<String>,
    /// O(1) persisted turn-level recovery state (~512 B for 32 turns), immune to `.log.3` rotation.
    pub recovery: TurnRecoveryState,
    pub local_epoch: u64,
    pub bypass: bool,
    pub read_only_workdir: bool,
    pub now_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostCallId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpillId(pub u64);

#[derive(Debug, Error)]
pub enum DriverError {
    #[error("wire line exceeded {MAX_LINE_BYTES} bytes (discarding until LF)")]
    LineTooLong,
    #[error("invalid JSON-RPC frame: {reason}")]
    MalformedFrame { reason: String },
    #[error("handshake timed out after {timeout_ms} ms")]
    HandshakeTimeout { timeout_ms: u64 },
    #[error("authentication required: {message}")]
    AuthRequired { message: String },
    #[error("pending prompt queue full (cap {MAX_PENDING_PROMPTS})")]
    PromptQueueFull,
    #[error("protocol error {code}: {message}")]
    Rpc { code: i64, message: String },
}

pub enum HostReply {
    Fs { id: HostCallId, res: HostCallResult },
    Terminal { id: HostCallId, res: HostCallResult },
    /// Returned by `FsWorkerPool` after off-shard SHA-256 hashing + atomic disk persistence.
    BlobPersisted { spill_id: SpillId, blob: protoagent_protocol::BlobRef },
    BlobFailed { spill_id: SpillId, reason: String },
}

pub enum DriverAction {
    WriteStdin { bytes: Vec<u8>, is_control_reply: bool },
    EmitFeed { scope_id: Option<String>, event: CanonicalEvent },
    /// Spills raw bytes to `FsWorkerPool`; pending `EmitFeed` referencing `spill_id` waits
    /// until `HostReply::BlobPersisted` so no dangling `BlobRef` ever hits `RotatingLog`.
    SpillBlob { spill_id: SpillId, mime: String, preview: String, bytes: Vec<u8> },
    Turn(TurnSignal),
    SessionId(String),
    HostCall { id: HostCallId, req: HostCall },
    CloseStdin,
}

pub trait SessionDriver: Send {
    fn on_start(&mut self, ctx: &StartContext, out: &mut Vec<DriverAction>);
    fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>);
    fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>);
    fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>);
    fn on_host_reply(&mut self, reply: HostReply, out: &mut Vec<DriverAction>);
    fn on_shutdown(&mut self, out: &mut Vec<DriverAction>);
}

/// Handshake-time version dispatch lives INSIDE `AcpDriver`, not at spawn time:
/// the real `protocolVersion` is only known after the agent answers `initialize`.
pub enum AcpProtocolState {
    Initializing(InitHandshakeState),
    V1(V1State),
    #[allow(dead_code)]
    V2(V2State), // activated automatically when `initialize` negotiates protocolVersion == 2
}

/// Central driver constructor selecting the protocol family from `HeadlessTransport`.
pub fn create_driver(transport: HeadlessTransport, cfg: &AcpProfileCfg) -> Box<dyn SessionDriver> {
    match transport {
        HeadlessTransport::Acp => Box::new(acp::AcpDriver::new(cfg.clone())),
        HeadlessTransport::CodexAppServer => Box::new(codex_rpc::CodexAppServerDriver::new(cfg.clone())),
        HeadlessTransport::PiRpc => Box::new(pi_rpc::PiRpcDriver::new(cfg.clone())),
        HeadlessTransport::StreamJson => unreachable!("stream-json uses legacy passthrough"),
    }
}
```

#### `crates/core/src/feed/acp.rs` *(new — pure feed consumer over `protoagent_protocol::events` DTOs)*

> **DTO ownership (`ARCH-01`):** `CanonicalEnvelope`, `CanonicalEvent`, `SessionCapabilities`, `TokenUsage`, `UsageScope`, `TurnErrorKind`, and `PermissionScope` are defined in **`crates/protocol/src/events.rs`** (so Protocol v3 `#812` `schemars`, SDKs, and out-of-process Plugins consume them with zero `protocol → core` dependency). `crates/core/src/feed/acp.rs` imports those DTOs and owns the pure synchronous feed consumer (`Feed::apply_event`, `Feed::apply`, `Feed::apply_for`, and Core graduation read-shims). Type shapes shown below document that wire contract:

Wire format (flat, zero `serde_json` `Content` buffering):
```json
{"v":1,"proto":"acp","ts_ms":1735480000000,"event":"tool_update","data":{"id":"t1","status":"completed"}}
{"v":1,"proto":"acp","ts_ms":1735480000120,"scope_id":"sub-2","event":"text_delta","data":{"text":"hi"}}
{"v":1,"proto":"acp","ts_ms":1735480000250,"event":"ext","data":{"namespace":"qwen","kind":"a2ui","payload":{"...":1}}}
```

```rust
//! Flat canonical v1 event stream shared across ACP, Codex App Server, and Pi RPC drivers.
//!
//! Uses a hand-written `Deserialize` / `Serialize` (~30 LOC) rather than `serde(flatten)` +
//! `serde(tag = "event")` so `Box<RawValue>` stays truly zero-allocation and unknown events
//! skip `"data"` with `serde::de::IgnoredAny` without buffering into `serde::__private::Content`.

use protoagent_protocol::BlobRef;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// Typed capability snapshot emitted in `CanonicalEvent::Init`.
/// UI gates every control strictly on these booleans — never on `AgentKind` or profile names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCapabilities {
    #[serde(default)]
    pub can_steer: bool,
    #[serde(default)]
    pub can_fork: bool,
    #[serde(default)]
    pub can_resume: bool,
    #[serde(default)]
    pub can_list: bool,
    #[serde(default)]
    pub can_set_model: bool,
    #[serde(default)]
    pub can_set_mode: bool,
    #[serde(default)]
    pub can_set_effort: bool,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub supports_audio: bool,
    #[serde(default)]
    pub supports_elicitation: bool,
    #[serde(default)]
    pub supports_subagents: bool,
    #[serde(default)]
    pub has_approval_gate: bool,
    #[serde(default)]
    pub can_compact: bool,
}

#[derive(Debug, Clone)]
pub struct CanonicalEnvelope {
    pub v: u8,
    pub proto: String,
    /// Unix epoch milliseconds stamped once per emitted burst (`0` for older logs).
    /// Powers TTFT, tool latency, approval-wait time, and cross-agent eval benchmarks.
    pub ts_ms: u64,
    /// Optional subagent scope ID (`None` for root session; omitted on wire when `None`).
    /// Routes nested OpenCode / Cursor / Codex events, permissions, and collapsible branches.
    pub scope_id: Option<String>,
    pub event: CanonicalEvent,
}

#[derive(Debug, Clone)]
pub enum CanonicalEvent {
    // --- Layer 1: Core semantic events ---
    Init {
        agent_name: String,
        agent_version: Option<String>,
        session_id: String,
        capabilities: SessionCapabilities,
        config_options: Vec<NormalizedConfigOption>,
        auth_methods: Vec<AuthMethod>,
    },
    AuthRequired {
        message: String,
        auth_methods: Vec<AuthMethod>,
        terminal_cmd: Option<String>,
    },
    User {
        text: String,
        attachments: Vec<BlobRef>,
    },
    TextDelta {
        text: String,
        message_id: Option<String>,
    },
    ThoughtDelta {
        text: String,
        message_id: Option<String>,
    },
    ToolCall {
        id: String,
        title: String,
        kind: String,
        input: serde_json::Value,
        locations: Vec<String>,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
    },
    ToolUpdate {
        id: String,
        status: Option<String>,
        output: Option<String>,
        output_blob: Option<BlobRef>,
        is_error: bool,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    PermissionRequest {
        request_id: String,
        tool_call_id: String,
        title: String,
        kind: String,
        input: serde_json::Value,
        patch: Option<String>,
        patch_blob: Option<BlobRef>,
        options: Vec<PermissionOption>,
    },
    PermissionResolved {
        request_id: String,
        outcome: String,
    },
    ElicitationRequest {
        request_id: String,
        message: String,
        schema: serde_json::Value,
    },
    SubagentScope {
        subagent_id: String,
        state: String,
        summary: Option<String>,
    },
    ConfigUpdate {
        config_options: Vec<NormalizedConfigOption>,
    },
    CommandsUpdate {
        commands: Vec<SlashCommandInfo>,
    },
    Usage(TokenUsage),
    Compaction {
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        summary: Option<String>,
    },
    Notice {
        severity: String,
        message: String,
    },
    /// Replaces a partial in-progress turn truncated by `SIGKILL` before replaying it cleanly.
    TurnReplace {
        turn_idx: u64,
    },
    FeedReset {
        epoch: u64,
        source: String,
    },
    TurnEnd {
        stop_reason: String,
        error: Option<String>,
        error_kind: Option<TurnErrorKind>,
        usage: Option<TokenUsage>,
    },
    Stderr {
        text: String,
    },

    // --- Layer 2: Lossless extension envelope (zero Value tree allocation!) ---
    Ext {
        namespace: String,
        kind: String,
        payload: Box<RawValue>,
    },

    // --- Forward-compatibility catch-all (payload skipped via `serde::de::IgnoredAny`) ---
    Unknown,
}
```

- **Manual `Deserialize` (~30 LOC):** iterates map keys (`"v"`, `"proto"`, `"scope_id"`, `"event"`, `"data"`). If `"event"` arrives before `"data"`, deserializes `"data"` directly into the matching variant struct (or captures `Box<RawValue>` for `"ext"`, or discards with `serde::de::IgnoredAny` → `CanonicalEvent::Unknown`). If `"data"` arrives before `"event"`, stages `"data"` once as `Box<RawValue>` and parses it after seeing `"event"`. No `#[serde(tag = ...)]`, no internal `Content` enum, works identically on both `serde_json::from_str` and streaming readers.
- **Zero-reparse daemon fast path:** `feed::acp::apply_event(feed: &mut Feed, scope_id: Option<&str>, ev: &CanonicalEvent)` updates `Session::feed` directly in memory. `feed::acp::apply(feed: &mut Feed, line: &str)` deserializes and delegates to `apply_event` solely for cold `RotatingLog` replay.
- **Mixed-transport `.log` replay (`Feed::apply_for` in `crates/core/src/feed.rs`):** `AgentKind::Agy` and `AgentKind::Opencode` can switch between legacy `stream-json` and `protoagent_acp_v1` inside the same `RotatingLog`. `Feed::apply_for(kind, line)` checks each line for `"proto":"acp"` and dispatches to `feed::acp::apply` when present (falling back to legacy parsing otherwise), so mixed-transport log segments replay cleanly without errors.
- **Core extension contract:** `apply_event` handles both graduated Core variants and their historical `Ext { namespace, kind, payload }` wire forms forever.
- Extend `Item` in `crates/core/src/feed.rs` with `#[serde(default)] options: Vec<PermissionOption>` on `Item::Permission`, plus `Item::Plan`, `Item::Elicitation`, and `Item::AuthRequired` (all backwards-compatible with existing snapshots).

#### `crates/core/src/acp.rs` *(new — minimal `AcpProfileCfg`, unconditional normalizers, partial-turn-safe `LoadReconciler`)*

```rust
//! Minimal pre-spawn ACP profile config, unconditional defensive normalizers,
//! and turn-level `session/load` replay reconciliation.

use protoagent_protocol::agent::HeadlessTransport;
use serde::{Deserialize, Serialize};

pub const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;

/// Compact (~512 B) recovery anchor persisted in session metadata (O(1) load,
/// immune to `.log.3` rotation).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnRecoveryState {
    #[serde(default)]
    pub base_turn_idx: u64,
    #[serde(default)]
    pub turn_fingerprints: Vec<[u8; 16]>,
    /// True if the last persisted event was not `TurnEnd` (e.g., daemon `SIGKILL` mid-turn).
    #[serde(default)]
    pub in_progress_turn: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcpAuthMatcher {
    pub code: i64,
    #[serde(default)]
    pub contains: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpProfileCfg {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub binary: Option<String>,
    #[serde(default = "default_acp_transport")]
    pub transport: HeadlessTransport,
    #[serde(default = "default_handshake_timeout_ms")]
    pub handshake_timeout_ms: u64,
    #[serde(default)]
    pub bypass_args: Vec<String>,
    #[serde(default)]
    pub non_bypass_args: Vec<String>,
    #[serde(default)]
    pub auth_matchers: Vec<AcpAuthMatcher>,
    #[serde(default)]
    pub auth_hint: Option<String>,
    #[serde(default)]
    pub steering_method: Option<String>,
    #[serde(default)]
    pub client_meta: Option<serde_json::Value>,
    #[serde(default)]
    pub enable_fs_callbacks: bool,
    #[serde(default)]
    pub enable_terminal_callbacks: bool,
    /// Maps portable pipeline `ModelIntent` / `EffortTier` values to agent-specific
    /// `configId` / option values.
    #[serde(default)]
    pub intents: ModelIntentMap,
    /// True for CLIs that silently drop `mcpServers` in `session/new` (e.g. Cline `3.0.77`),
    /// letting pipelines fail fast before burning the first token.
    #[serde(default)]
    pub drops_mcp_servers: bool,
}
```

- **Unconditional defensive normalizers:**
  1. `Option<AgentInfo>` always accepted (Cursor `agentInfo: null`).
  2. CamelCase + snake_case serde aliases (`load_session`, `session_capabilities`, `mcp_capabilities`, etc.).
  3. Never serialize `"cursor": null` in `session/list`.
  4. Always prefer `session/set_config_option` when `configOptions` exposes `category == "model"` (fall back to `session/set_model`).
  5. Omitted capability booleans default to `false`.
  6. Parse `"[MODE_UPDATE] <mode>"` text chunks into `ConfigUpdate`.
  7. Strip known URI prefixes (`https://agentclientprotocol.com/protocol/session-modes#`) for display `label` while keeping exact raw wire `id`/`value`.
  8. Match `PermissionDecision::Allow` / `Deny` strictly by `PermissionOptionKind` (handles Auggie's numeric `"0"`/`"1"` IDs).
  9. Tolerate missing `"jsonrpc": "2.0"` in `CodexAppServerDriver`.
- **Partial-turn-safe `LoadReconciler`:**
  - Loads `TurnRecoveryState` in O(1) from session metadata (never scans 64 MiB `.log` files; survives `.log.3` rotation).
  - Coalesces replayed `session/load` chunks into semantic turn units and computes a 128-bit `TurnFingerprinter` anchor (`[u8; 16]`) per completed turn.
  - **Prefix `[base..k]` matches and `in_progress_turn == false`:** emits **only** turns `[k+1..]`.
  - **Prefix `[base..k]` matches and `in_progress_turn == true` (`SIGKILL` mid-turn):** emits `CanonicalEvent::TurnReplace { turn_idx: k + 1 }` before streaming the recovered turn `[k+1..]` — **zero duplicated half-turns**.
  - **Diverges or empty local state (fresh-node resume):** increments `epoch`, emits `CanonicalEvent::FeedReset { epoch, source: "session/load".into() }`, and streams directly without buffering thousands of events in RAM.

#### `crates/core/src/profiles.rs` & `crates/core/src/backend/acp.rs`
- Add optional `#[serde(default, skip_serializing_if = "Option::is_none")] pub acp: Option<AcpProfileCfg>` to `Profile` (v1 frozen-format compliant).
- Add built-in TOML profiles for `gemini`, `qwen`, `kimi`, `cursor`, `cline`, `vibe`, `goose`, `copilot`, `auggie` (and later `pi`), plus `[acp]` sections on `AGY_TOML` and `OPENCODE_TOML`.
- `AcpBackend` implements `AgentBackend` + `AcpHeadless`; `AgyBackend`/`OpencodeBackend` keep their existing `ConversationStore`, `TranscriptAdapter`, `MoveBundle`, and `catalog`.

### 3.3 `crates/daemon` (Pure `std::thread + mio`, Zero `tokio`)

#### Single-Owner Shard Actor & Priority-Separated `DriverMailbox` (`crates/daemon/src/manager/reader.rs` & `driver_runtime.rs`)

- **`crates/daemon/src/lock_order.rs` stays UNCHANGED** (`SPAWN=1 .. ECHO=10, LEAF=11, SIGNAL=12`).
- Each `SessionDriver` is owned directly by its `out-mux-<k>` shard thread (`ShardSession::driver: Option<Box<dyn SessionDriver>>`). Zero `Mutex` on the driver, zero lock contention, strict causal FIFO ordering.
- External callers interact via priority-separated `DriverMailbox` (so user bursts can **never** drop `HostReply` or `Shutdown`):
  ```rust
  pub const MAX_INFLIGHT_HOST_CALLS: usize = 32; // 16 fs + 8 terminal + 8 blob spills
  pub const MAX_PENDING_COMMANDS: usize = 16;

  pub struct DriverMailbox {
      /// Coalesced highest-priority signal; 0 queue slots, never dropped.
      pub shutdown: AtomicBool,
      /// Coalesced latest monotonic timestamp (0 = none pending); 0 queue slots, never dropped.
      pub pending_tick_ms: AtomicU64,
      /// Bounded to `MAX_INFLIGHT_HOST_CALLS`; cannot overflow from normal driver activity.
      pub host_replies: Ranked<VecDeque<HostReply>, { lock_order::LEAF }>,
      /// Bounded to `MAX_PENDING_COMMANDS`; the only queue that returns `ERR_BUSY` when full.
      pub commands: Ranked<VecDeque<DriverCommand>, { lock_order::LEAF }>,
  }
  ```
  and poke the owning `out-mux-<k>` shard's existing `wake_tx` pipe.
- **Drain priority per shard wake:** (1) `shutdown`, (2) `host_replies`, (3) `pending_tick_ms`, (4) `stdout` `read()` up to `OUT_READ_BUDGET = 64 KiB` (always polled!), (5) `commands`.
- **Hot-path single-batch execution (`driver_runtime.rs`):**
  1. If any `DriverAction::SpillBlob { spill_id, .. }` was emitted, dispatch raw `Vec<u8>` to the dedicated **`blob-io`** thread (isolated from potentially slow `fs-callbacks`!) and hold **only that session's** subsequent `EmitFeed` events in a bounded, `DeltaCoalescer`-backed per-session pending FIFO (`MAX_PENDING_SPILL_EVENTS = 256`, `4 MiB` RAM cap, max `8` concurrent spills per session) until `HostReply::BlobPersisted { spill_id, blob }` arrives (sibling sessions on the shard continue at full speed; zero dangling `BlobRef`s on `SIGKILL`; zero SHA-256 CPU stalls on `out-mux-<k>`). On `HostReply::BlobFailed { spill_id, reason }` (e.g., `ENOSPC`), immediately release the held event using its inline `preview`, emit `CanonicalEvent::Notice` (`"blob persistence failed: {reason}"`), and drain the pending FIFO so the session never stalls.
  2. Pass ready `EmitFeed` events through `DeltaCoalescer` (merges adjacent `TextDelta` / `ThoughtDelta` with matching `(scope_id, message_id)`).
  3. Stamp `ts_ms` once per burst and run the in-shard AI guards (`PermissionPolicy::evaluate` auto-answering `AutoAllow` / `AutoDeny` with zero UI round-trip, `PricingCatalog::estimate_usd` updating `max_usd` spend, and `LoopDetector::observe` triggering soft `Steer` or hard `session/cancel`).
  4. Serialize the burst's coalesced `CanonicalEnvelope`s into one reusable `scratch: Vec<u8>` buffer.
  5. Lock `session.log` **once**:
     - `log.append(&scratch)` (buffered `log.flush()` `write(2)` to page cache only on semantic boundaries: `Init`, `PermissionRequest`, `Compaction`, `TurnEnd`, `TurnReplace`, `FeedReset`). **CRITICAL — NEVER call `protoagent_core::paths::atomic_write` (`f.sync_all()`, 5–100 ms) inside `out-mux-<k>` or under `session.log` lock!** Mark `TurnRecoveryState` (and optional feed snapshot checkpoint) dirty for the daemon's existing coalesced **`registry-persist`** background thread (`0 µs` fsync latency on the shard).
     - Call `feed::acp::apply_event(&mut feed, scope_id.as_deref(), &ev)` directly in memory (**zero double JSON parsing**).
     - Call `hub.broadcast_output(&scratch)` **once** (preserving atomic tail+subscribe consistency with `attach_stream`).
     - Drop `session.log`.
  6. Execute non-log side-effects (`WriteStdin` via `SessionChannel`, `Turn` → `Session::on_turn`, `SessionId` → `assignments.rs`, `HostCall::Fs*` → `fs-callbacks` pool, `HostCall::Terminal*` → `SandboxedCommand`, `CloseStdin`).
  7. In `pipelines.rs`: enforce per-node **`max_concurrent_agents`** RSS/concurrency governor (preventing OOM when parallel Node.js/Python CLIs at `150–350 MiB` RSS stack up on 16 GB hosts), run pre-flight `required_mcp_transports` check (failing fast when `drops_mcp_servers == true` or capability is missing), dispatch `TurnErrorKind` reactions (backoff retry on `RateLimit`, fallback profile on `ProviderOverloaded`, compact/handoff on `ContextOverflow`, human gate on `Auth`), enforce `max_usd` from `TokenUsage`, and build `PortableHandoff` for cross-agent `context = "handoff:<step>"` or unsupported `fork:<step>`.
- **Fast cold `attach_feed_snapshot`:** Cold attach on long `.log` files (`40+ MiB`) reads only from bounded **`HEADLESS_TAIL`** (`2–4 MiB` / latest `Init` or `FeedReset`) or restores an optional feed snapshot checkpoint persisted off-shard on `TurnEnd` via **`registry-persist`** (`< 5 ms` cold attach vs `200–500 ms` full segment scan).

#### Concrete Performance & Memory Budgets (Per Session)

| Budget / Limit | Value | Purpose |
|---|---|---|
| `out-mux-<k>` processing budget | `< 100 µs` p99 per `64 KiB` burst | Zero `fsync`, zero SHA-256, zero `fs/*` on shard |
| `TurnRecoveryState` persist | `0 µs` on shard | Coalesced off-shard onto existing `registry-persist` thread |
| `BlobStore` spill (`1 MiB`) | `< 2 ms` p99 | Dedicated `blob-io` thread isolated from `fs-callbacks` |
| Protocol v3 fan-out (`UI` + `3` plugins) | `< 300 µs` p99 | Compress-once `Arc<[u8]>`, reused `ZSTD_CCtx`, `event_mask` |
| `crates/ui` live stream (`4` visible panes) | `<= 60 Hz` (`< 4 ms`/frame) | `16 ms` coalescing tick, active-item markdown cache, hidden tabs sleep |
| Cold `attach_feed_snapshot` (`40 MiB` `.log`) | `< 50 ms` (`HEADLESS_TAIL`) / `< 5 ms` (checkpoint) | No full 40 MiB segment scan on open |
| `MAX_LINE_BYTES` + shrink threshold | `8 MiB` cap, `shrink_to(16 KiB)` after `> 64 KiB` | Prevents poisoning (`DiscardUntilNewline`) & heap pinning |
| `DriverMailbox` | `shutdown`/`tick` atomic, `host_replies[32]`, `commands[16]` | `HostReply` & `Shutdown` can never be dropped |
| `input-mux` (`crates/daemon/src/input.rs`) | `MAX_QUEUED_INPUT = 4 MiB` (`2 MiB` user soft cap, `2 MiB` RPC reserve), `STDIN_STALL_TIMEOUT_MS = 30_000` | Zero POSIX pipe deadlock; **`stdout` `POLLIN` is NEVER stopped** |
| `BLOB_INLINE_LIMIT` / `BlobStore` | `256 KiB` inline / `512 MiB` GC (stopped sessions only) | Keeps every frame below `Hub::LAG_LIMIT` (`4 MiB`) and `MAX_FRAME` (`4 MiB`) |
| `SpillBlob` pending FIFO | `MAX_PENDING_SPILL_EVENTS = 256` / `4 MiB` RAM (max `8` concurrent) | Coalesced per session; `BlobFailed` unblocks with `preview` + `Notice` |
| `WireRing` | `256 KiB` raw RAM / `2 MiB` redacted disk | Zero-alloc `eq_ignore_ascii_case` byte scan on raw bytes |
| `HostTerminal` | `4 MiB` ring × `8` concurrent per session | Zero per-terminal threads; lazy allocation (`0 B` if unused) |

#### `SessionChannel` Aligned with `input.rs` & Hardened `MultiplexedPeer` (`crates/daemon/src/channel.rs`)

```rust
pub const STDIN_USER_SOFT_LIMIT: usize = 2 << 20; // 50% of input.rs MAX_QUEUED_INPUT (4 MiB)
pub const STDIN_STALL_TIMEOUT_MS: u64 = 30_000;

/// Transport abstraction between `out-mux-<k>` and the backing OS process.
pub enum SessionChannel {
    /// 1:1 dedicated child pipe/PTY backed by `crates/daemon/src/input.rs` (`MAX_QUEUED_INPUT = 4 MiB`).
    DedicatedPipe(Arc<PtyChild>),
    /// 1:N logical session multiplexed over a shared server process (Wave 4+).
    MultiplexedPeer(SharedServerHandle),
}

/// Pool key preventing cross-sandbox or cross-env sharing of a multiplexed OS process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MultiplexKey {
    pub profile: String,
    pub cwd: PathBuf,
    pub read_only_workdir: bool,
    pub sandbox_policy_hash: [u8; 32],
    pub env_hash: [u8; 32],
}
```

- **Deadlock-free backpressure (CRITICAL invariant):**
  - `out-mux-<k>` **NEVER** stops polling `POLLIN` on a session's `stdout`. Stopping `stdout` reads while a single-threaded CLI (Node.js/Python/sync Rust) is blocked inside `write(stdout)` would deadlock both processes forever.
  - Because `crates/daemon/src/input.rs` caps each session at `MAX_QUEUED_INPUT = 4 << 20` (`4 MiB`), add a 5-line atomic **`InputQueue::reserve_up_to(&self, len: usize, cap: usize)`** helper (called with `STDIN_USER_SOFT_LIMIT = 2 << 20` when `is_control_reply == false`, and `MAX_QUEUED_INPUT = 4 << 20` when `is_control_reply == true` — preserving `input.rs`'s existing empty-queue bypass for single `> 4 MiB` `HostReply` frames!) plus **`stalled_since: Option<Instant>`** on `MuxEntry`. Above `2 MiB`, new user `SessionPrompt` / `SessionControl` commands immediately fail with `ERR_BUSY`, reserving the upper `2 MiB` strictly for control/RPC replies (`HostReply`, `request_permission`, `session/cancel`).
  - If even the reserved `2 MiB` stays full (agent completely wedged and not reading `stdin`) past `STDIN_STALL_TIMEOUT_MS = 30_000` (tracked via `MuxEntry::stalled_since`), `watchdog` triggers `DriverMailbox::shutdown`, emitting `Notice` and reaping the wedged process cleanly.
- **`MultiplexedPeer` hard invariants (Wave 4):**
  - Only sessions sharing the exact `MultiplexKey` share an OS process.
  - `SharedServerHandle` prefixes outbound JSON-RPC IDs (`"s{session_seq}:{local_id}"`) and strips the prefix on inbound replies to prevent ID collisions across N sessions.
  - Process crash fans out exit status via `ExitsState` to all N logical sessions (`Disconnected` / restartable).
  - Idle shared servers shut down cleanly after `IDLE_SERVER_TTL = 60s`.

#### `WireRing` Fast Path (Zero-Alloc Case-Insensitive Auth Scan)
- Per-session bounded `VecDeque<RawWireFrame>` (`256 KiB` total raw bytes in RAM).
- Runs a **zero-allocation ASCII case-insensitive byte-window scan** (`eq_ignore_ascii_case`, `< 1 µs` per `8 KiB` chunk — **never** `String::to_ascii_lowercase()`) for `"authenticate"`, `"token"`, `"secret"`, `"api_key"`, `"apikey"`, `"authorization"`, `"bearer"`, and `"cookie"` **before** JSON parsing: ordinary frames never allocate `serde_json::Value`. Matching frames are redacted prior to insertion.
- Flushes to `{name}.wire.jsonl` (capped at `2 MiB`) on parse error, unexpected `-32603`, crash exit, or `protoagent doctor`.

#### Split Async I/O: Dedicated `blob-io` + `fs-callbacks` Pool (`crates/daemon/src/fs_workers.rs`) & Crash-Consistent `BlobStore` (`crates/daemon/src/blobs.rs`)
- **`blob-io` (1 dedicated `std::thread`, local SSD only):** exclusively executes off-shard SHA-256 hashing + atomic temp+rename writes for `DriverAction::SpillBlob` (`< 2 ms` p99), returning `HostReply::BlobPersisted` / `BlobFailed` via `DriverMailbox::host_replies`. Isolated from `fs-callbacks` so slow NFS/FUSE repo reads never stall UI `EmitFeed` commits.
- **`fs-callbacks` (`2..=3` `std::thread` workers, `crossbeam_channel::bounded(64)`):** exclusively executes agent `HostCall::FsRead` / `HostCall::FsWrite` (canonical-path containment to `cwd` + `additionalDirectories`, `read_only_workdir` write denial, denylist for `~/.ssh`, `~/.aws`, `~/.protoagent`), returning `HostReply::Fs`. **Zero blocking fs syscalls and zero multi-MB SHA-256 hashing on `out-mux-<k>`.**
- **`BlobStore`:**
  - Per-session directory `<logs_dir>/<session>.blobs/<sha256>` (deleted automatically on session delete/prune).
  - Global `512 MiB` disk cap evicts **stopped** sessions oldest-first and **never** evicts blobs pinned by a running session.
  - Both `Request::BlobGet` and `Request::BlobPut` are dispatched onto the daemon's **existing `"rpc-io"` worker pool** (`crates/daemon/src/server/worker_pool.rs`), never blocking the `mio` server event loop.

#### Defense-in-Depth Security & Unified Subreaper (`crates/daemon/src/host_callbacks.rs`, Wave 3)
- **Hard security boundary:** `crates/sys/src/sandbox.rs` (`SandboxPolicy`: `bwrap`/Seatbelt, `read_only_workdir`, env allowlist, rlimits) is the **only hard security boundary** across all 13 agents. ACP `request_permission` and `host_callbacks.rs` are strictly the UX/audit/policy layer inside the sandbox.
- **`terminal/{create,output,wait_for_exit,kill,release}` — Unified Subreaper (NO `spawn_own`!):**
  - **CRITICAL — Do NOT use `protoagent_sys::spawn_own` for `HostCall::TerminalCreate`:** `crates/daemon/src/manager/watchdog.rs` explicitly checks `protoagent_sys::wait_if_own(pid)` and skips reaping `spawn_own` children so synchronous callers (`git_diff`, `summary`, `triggers`) can wait on them.
  - Spawn via `protoagent_sys::sandbox::SandboxedCommand` with session `SandboxPolicy` + `setpgid(0, 0)` (max 8 concurrent terminals per session, 4 MiB output ring buffer per terminal).
  - Register the terminal's non-blocking stdout/stderr pipe on `out-mux-<k>` (zero per-terminal reader threads).
  - Let the existing single process-wide `reaper` thread (`watchdog.rs`) reap exits into `ExitsState` (`lock_order::SIGNAL`) and enqueue `HostReply::Terminal` into `DriverMailbox::host_replies`. Zero zombies, zero `out-mux` blocking, zero `tokio`.

### 3.4 `crates/ui` & `crates/cli`

- **`crates/ui/src/app/term/feed_strategy.rs`:** Add `AcpFeedStrategy` (selected for `HeadlessTransport::Acp | CodexAppServer | PiRpc`). Reads `SessionCapabilities` from `Init` + `config_options` + `commands_update`; handles `TurnReplace` and `FeedReset`; groups nested events by `scope_id`; fetches full payloads lazily via `Request::BlobGet`; uploads image attachments via `Request::BlobPut`. **Frame-paced rendering:** coalesces inbound `TextDelta`/`ThoughtDelta` on a **`16 ms` (`<= 60 Hz`)** tick (`< 4 ms`/frame across 4 visible panes), skips layout/markdown parsing on hidden tabs (bumping `items_rev` only, lazy rebuild on focus), and re-parses markdown incrementally on **only the active trailing message item**.
- **`crates/ui/src/views/feed/ext.rs` *(new)*:** Static `ExtCardRenderer` registry (see §3.5) with `FallbackExtCard` for unknown `(namespace, kind)` pairs and outbound `SessionControl::ExtCommand` dispatch.
- **`crates/ui/src/views/feed/permission.rs` & `items.rs`:** Render dynamic `options: Vec<PermissionOption>` buttons (`allow_once` Primary, `allow_always` Normal with explicit **`PermissionScope`** risk badge on `ToolKindSession`/`WorkspacePersistent`/`UnknownWide`, `reject_*` subtle/danger), `Item::Elicitation`, `Item::AuthRequired`, `Item::Plan`, `CanonicalEvent::Compaction` divider, `LoopDetector` warning banner, and a header token / `cache_hit_ratio` / estimated-`cost_usd` pill using existing `theme.rs` tokens (`docs/ui/SYSTEM.md`).
- **`crates/ui/src/modal/launch.rs`:** Group installed vs missing ACP profiles via `NodeConfig` binary discovery, showing First-Class profiles first and Generic / Community ACP profiles folded below.
- **Fleet-wide `NeedItem` Inbox (`O4`) & Human Takeover (`crates/ui/src/app/`):** Route `PermissionRequest`, `ElicitationRequest`, `AuthRequired`, `LoopAborted`, and `BudgetExceeded` into the fleet-wide `NeedItem` attention inbox (`docs/research/code-factory.md` §2.2), and support **Human Takeover** on headless pipeline steps (attaching directly to the live `feed_pane` or opening in terminal).
- **Preflight integration (`crates/core/src/pipeline/preflight.rs` + `crates/ui/src/app/runs.rs`):** Extend existing `check_pipeline` / `PreflightIssue` (zero parallel preflight system) with binary presence, minimum CLI version (e.g., `cursor-agent >= 2026.12`), basic auth/env readiness, and `required_mcp_transports` / `drops_mcp_servers` checks so Launch Modal and Pipeline Studio display `Ready` / `Login needed` / `Outdated CLI` / `Not installed` before spawn.
- **Cross-node `MoveSession` via `PortableHandoff` (`crates/daemon/src/moves.rs`):** Keep `MoveBundle` for native DBs (`ClaudeMoveBundle`, `AgyMoveBundle`), and fall back to **`PortableHandoff` + session `blobs/`** for agents without portable local stores (e.g., Cursor's `acp-sessions/`), unlocking cross-node moves across Mac ↔ remote Linux SSH nodes for all 13 agents.
- **`crates/cli/src/main.rs`:** Support `protoagent new -a <profile> --headless`, `protoagent prompt <session> <text>`, and `protoagent doctor` (dumping redacted `WireRing` diagnostics).

### 3.5 Extensibility Architecture (Scaling Beyond 13 Agents & ACP v1)

Four concrete Rust contracts prevent architectural decay as new agents, ACP v2, multimodal streams, and subagent trees arrive:

1. **Bidirectional Three-Tier Extension Ladder (`TOML` → `Ext` + `ExtCardRenderer` + `ExtCommand` → Core Graduation):**
   - **Tier 0 (Zero Rust):** Any new ACP Registry CLI requires only a TOML file in `~/.protoagent/agents.d/` (`[acp]`).
   - **Tier 1 (Bidirectional `Ext`):** Agent → UI payloads travel as `CanonicalEvent::Ext { namespace, kind, payload: Box<RawValue> }` (zero `Value` tree allocation thanks to flat `CanonicalEnvelope`). UI → Agent actions travel symmetrically back via `SessionControl::ExtCommand { namespace, kind, payload: Box<RawValue> }` → `DriverCommand::ExtCommand` → `SessionDriver`. In `crates/ui/src/views/feed/ext.rs`:
     ```rust
     //! Bidirectional pluggable UI card renderers for `CanonicalEvent::Ext` events.

     use serde_json::value::RawValue;

     pub trait ExtCardRenderer: Send + Sync {
         fn namespace(&self) -> &'static str;
         fn kind(&self) -> &'static str;
         fn render<'a>(&self, payload: &'a RawValue, theme: &Theme) -> Element<'a, Message>;
     }

     /// Static registry checked before falling back to `FallbackExtCard`.
     pub const EXT_RENDERERS: &[&dyn ExtCardRenderer] = &[
         // e.g. &QwenA2uiRenderer, &VibeReviewRenderer
     ];
     ```
   - **Tier 2 (Core Graduation Contract):** When ≥ 2 agents converge on the same semantics (like `_session/steering` across Kimi and Copilot), the concept graduates to a Layer 1 Core variant, and `feed::acp::apply_event` matches **both** the new Core variant and the historical `Ext { namespace, kind, payload }` variant forever.

2. **Handshake-Time Protocol Evolution (`AcpProtocolState`) & Shared Primitives (`driver/common.rs`):**
   - `create_driver(transport, cfg)` constructs the protocol family (`AcpDriver`, `CodexAppServerDriver`, `PiRpcDriver`) without needing to guess ACP `protocolVersion` before spawn. `AcpDriver` transitions internally from `AcpProtocolState::Initializing` to `V1(V1State)` or `V2(V2State)` after parsing `initialize`.
   - Shared `LineSplitter`, `RpcCorrelationTable<T>`, `DeltaCoalescer`, `TurnFingerprinter`, and `BlobSpillPolicy` in `driver/common.rs` reduce any future RPC protocol adapter to ~150–250 LOC of pure mapping.

3. **Capability-Driven UI (`SessionCapabilities`) & First-Class Subagent Routing (`scope_id`):**
   - **Hard UI invariant:** `crates/ui` gates every toolbar action, attachment picker, and approval banner strictly on `SessionCapabilities` and `config_options` — **never** on `AgentKind` or profile name strings.
   - `CanonicalEnvelope::scope_id: Option<String>` (zero wire overhead when `None`) routes nested subagent streams (OpenCode, Cursor, Codex) so subagent tool calls, permissions, and collapsible branches work natively without format changes.

4. **Symmetric Out-of-Band Binary / Multimodal Transport (`BlobRef` + `BlobStore` + `BlobPut`/`BlobGet`):**
   - Both inbound agent payloads (`> 256 KiB` spilled via `FsWorkerPool`) and outbound remote UI attachments (`Request::BlobPut`, `<= 2 MiB` raw on `"rpc-io"`) share one content-addressed, pinned, LRU-bounded store — ready for future screenshots, audio chunks, A2UI assets, and MCP binary resources without touching NDJSON framing or `Hub::LAG_LIMIT`.

### 3.6 AI-Engineering & Agentic Control Plane (`crates/core`)

Six pure synchronous `crates/core` primitives close the LLM-semantics gap on top of the untouched systems layer (zero new workspace crates, zero locks, zero threads, zero `tokio`):

1. **Prompt-Cache & Cost Econometrics (`crates/core/src/pricing.rs`):**
   ```rust
   #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
   pub enum UsageScope {
       #[default]
       TurnDelta,
       SessionCumulative,
   }

   #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
   pub struct TokenUsage {
       /// Strictly excludes `cache_read_tokens` and `cache_write_tokens`.
       /// OpenAI/Codex and Gemini drivers subtract `cached_tokens` during normalization
       /// so cached prompt tokens are never double-counted.
       #[serde(default)] pub uncached_input_tokens: u64,
       #[serde(default)] pub output_tokens: u64,
       #[serde(default)] pub cache_read_tokens: u64,
       #[serde(default)] pub cache_write_tokens: u64,
       #[serde(default)] pub reasoning_tokens: u64,
       #[serde(default)] pub scope: UsageScope,
       #[serde(default)] pub context_used: Option<u64>,
       #[serde(default)] pub context_window: Option<u64>,
       #[serde(default)] pub cost_usd: Option<f64>,
       /// True when `cost_usd` was estimated by `PricingCatalog` instead of reported by the CLI.
       #[serde(default)] pub cost_estimated: bool,
   }

   impl TokenUsage {
       pub fn cache_hit_ratio(&self) -> Option<f64> {
           let denom = self.uncached_input_tokens + self.cache_read_tokens + self.cache_write_tokens;
           (denom > 0).then(|| self.cache_read_tokens as f64 / denom as f64)
       }
       pub fn context_fill_ratio(&self) -> Option<f64> {
           Some(self.context_used? as f64 / self.context_window?.max(1) as f64)
       }
   }
   ```
   `PricingCatalog::estimate_usd(model, &usage)` (built-in rate table + optional `~/.protoagent/pricing.toml` override) makes `max_usd` (`docs/components/orchestration.md` B4/B5) work across all 13 agents — not just `auggie`. `max_usd` aggregation **must** honor `UsageScope` (replacing the running total on `SessionCumulative` and summing on `TurnDelta`, preventing quadratic overcounting on `codex`/`auggie`). Combined with `CanonicalEnvelope::ts_ms`, it powers TTFT, tool latency, approval-wait time, and prompt-cache invalidation alerts.

2. **Context-Window Lifecycle (`Compaction` & 80% Handoff Trigger):**
   - `CanonicalEvent::Compaction { before_tokens, after_tokens, summary }` records every auto- or manual compaction (e.g., `opencode` `session.compaction`, `codex`, `kimi`) so users and orchestrators spot lost invariants immediately.
   - `SessionControl::Compact` (gated by `SessionCapabilities::can_compact`) triggers manual compaction.
   - When `context_fill_ratio() > 0.80`, pipelines prefer a fresh `PortableHandoff` over letting the model degrade at 95% window fill.

3. **Semantic `PermissionScope` & Pure `PermissionPolicy` (`crates/core/src/policy.rs`):**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
   pub enum PermissionScope {
       Once,
       CommandPrefix,
       ToolKindSession,
       WorkspacePersistent,
       UnknownWide,
   }

   #[derive(Debug, Clone, PartialEq, Eq)]
   pub enum PolicyVerdict {
       AutoAllow { option_id: String },
       AutoDeny { reason: &'static str },
       AskHuman,
   }
   ```
   `PermissionPolicy::evaluate(req, options, ctx)` is strictly **allowlist-first (default `AskHuman`)**:
   - `AutoAllow` applies **only** to cleanly parsed read-only commands without subshells or interpreter pipes (reusing `crates/core/src/activity::read_only(cmd)`) and explicitly allowed paths inside `cwd`.
   - Opaque or unparsed inputs (e.g., `"Run command"` with no structured command/path) **always** return `AskHuman`.
   - Denylist patterns (`git push --force`, `rm -rf`, `curl | sh`) strictly upgrade `AskHuman` → `AutoDeny` for unattended pipelines.
   - `max_auto_scope` never auto-selects `WorkspacePersistent` or `UnknownWide`.
   Implements `orchestration.md` §7 (*"only risky actions go to human"*) uniformly across all 13 agents.

4. **`TurnErrorKind` Taxonomy & Semantic `LoopDetector` (`crates/core/src/driver/guard.rs`):**
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
   #[serde(tag = "kind", rename_all = "snake_case")]
   pub enum TurnErrorKind {
       Auth,
       RateLimit { retry_after_ms: Option<u64> },
       ProviderOverloaded,
       ContextOverflow,
       ToolFailure,
       LoopAborted,
       BudgetExceeded,
       Cancelled,
       ProtocolFatal,
   }
   ```
   - **Deterministic pipeline reactions:** `RateLimit` → backoff retry; `ProviderOverloaded` → fallback profile; `ContextOverflow` → `Compact` or `PortableHandoff`; `Auth` / `BudgetExceeded` → pause for human; `LoopAborted` → escalate with trace.
   - **`LoopDetector` (TDD-safe):** bounded 16-call sliding window tracking `(tool_kind, normalized_input_hash_64, error_output_hash_64)` (where `error_output_hash_64` hashes the first 512 normalized bytes of the error output) plus `tool_calls_in_turn`. Any successful `Edit`/`Write` between runs resets the identical-failure counter so healthy TDD cycles (`cargo test` → edit → `cargo test` with new errors) never trip falsely. Soft threshold (`3` identical failing calls with the same error hash) emits `Notice` + auto-`Steer` when `SessionCapabilities::can_steer == true` (degrading cleanly to `Notice` in UI or `session/cancel` + recovery prompt in pipelines when `can_steer == false`). Hard cap (`4` identical failures or `150` tool calls/turn, configurable per pipeline step) emits `session/cancel` + `TurnEnd { error_kind: Some(TurnErrorKind::LoopAborted) }`.

5. **Portable `ModelIntent`/`EffortTier`, MCP Fail-Fast, & Deliverable Extraction:**
   - `ModelIntent` (`Fast` | `Balanced` | `Deep`) and `EffortTier` (`Low` | `Medium` | `High` | `Max`) resolve via `AcpProfileCfg::intents`, so pipelines swap Codex ↔ Gemini ↔ OpenCode ↔ Kimi without vendor-specific `configId` strings.
   - **MCP fail-fast preflight:** before sending the first prompt, pipelines check `required_mcp_transports` against negotiated `mcp_capabilities` and `AcpProfileCfg::drops_mcp_servers` (e.g., Cline `3.0.77`), preventing silent tool-drop hallucinations.
   - **Deliverable extraction:** pure helper separates interim tool chatter from the final deliverable (assistant text produced after the last tool call), feeding existing `crates/core/src/pipeline/verdict.rs` and `Finding` clustering rather than creating a parallel output format.

6. **Cross-Agent `PortableHandoff` (`crates/core/src/handoff.rs` — extends existing `{handoff}` & `moves.rs`):**
   - Pure `build_handoff(events: &[CanonicalEnvelope], opts: &HandoffOpts) -> PortableHandoff` enforces **`HandoffOpts::max_bytes`** (default `16 KiB` / `~4k` tokens) with deterministic priority truncation: (1) task goal + constraints, (2) final deliverable, (3) modified file list + `git diff --stat`, (4) last failing test snippet, (5) `BlobRef` pointers for large diffs — while **stripping raw `ThoughtDelta` reasoning** (obeying `orchestration.md` P4).
   - Pairs chat events with optional workspace `git status --short` / `git diff --stat` ground truth (reusing `crates/daemon/src/git_diff.rs`) so shell-modified files (`cargo fmt`, codegen, `mv`) are never missed.
   - Directly extends existing `{handoff}` (`A1`/`A2`) in `crates/daemon/src/pipelines.rs` (zero duplicate handoff plumbing), satisfies `O11` (`context = "fork/handoff:<step>"`) across **any** pair of the 13 agents (e.g., Codex → Gemini), and unlocks cross-node `MoveSession` fallback in `crates/daemon/src/moves.rs`.

**Direct Closure of `docs/research/code-factory.md` §2.2 Phase B Items:**
- **`B4` (cost & `runs --stats`) / `B5` (`max_usd`):** closed by `TokenUsage` + `PricingCatalog` (fixing `cost_usd == 0.0` on `agy` and `codex`).
- **`B6` (no-progress stop):** closed by TDD-safe `LoopDetector`.
- **`P4` (independent review) / `O11` (`fork`/`handoff`):** closed by `PortableHandoff` (stripping `ThoughtDelta`).
- **`O4` (fleet-wide attention inbox):** wired directly from `PermissionRequest`, `ElicitationRequest`, `AuthRequired`, `LoopAborted`, and `BudgetExceeded`.

### 3.7 Conformance & Drift Verification Harness

1. **Offline Golden Conformance Suite (every PR, `< 5 ms`, zero subprocesses):**
   - Sanitized real CLI captures checked into `crates/core/tests/fixtures/acp/*.json` (all 13 agents).
   - `crates/core/tests/driver_conformance.rs` verifies:
     - Flat `CanonicalEnvelope` manual `Deserialize` / `Serialize` (including `ts_ms`, out-of-order `"data"` before `"event"`, `scope_id`, zero-allocation `Box<RawValue>` `Ext`, and `IgnoredAny` → `Unknown`).
     - Split-UTF-8 boundaries, strict-LF (`U+2028`/`U+2029`), `LineSplitter` `DiscardUntilNewline` recovery, and `shrink_to(16 KiB)` after an `> 8 MiB` line.
     - `DeltaCoalescer` grouping by `(scope_id, message_id)` & `TurnFingerprinter` `LoadReconciler` (chunking mismatch, repeated `"end_turn"`, `in_progress_turn == true` emitting `TurnReplace`, divergence emitting `FeedReset`).
     - `BlobSpillPolicy` spillover at `> 256 KiB` with UTF-8-safe previews & durable-before-emit ordering until `HostReply::BlobPersisted`.
     - `AcpDriver` `Initializing → V1 | V2` transition, `ExtCommand` round-trip, `cancel` + `permission_request` race, slow `4.5s` Vibe handshake tick, Goose `-32603` auth matcher, Auggie numeric `optionId` matching.
     - **AI-engineering plane tests:** `TokenUsage` (`uncached_input_tokens` OpenAI/Gemini subtraction, `cache_hit_ratio` incl. `cache_write_tokens`, `UsageScope` `TurnDelta` vs `SessionCumulative`) + `PricingCatalog`, `PermissionPolicy` (allowlist-first default `AskHuman`, `read_only` auto-allow, opaque-input `AskHuman`, denylist → `AutoDeny`, `max_auto_scope`), `LoopDetector` (TDD edit reset & distinct `error_output_hash_64`, `can_steer == false` degradation, hard abort at 4 identical errors / 150 calls), `TurnErrorKind` classification, `drops_mcp_servers` fail-fast, and `PortableHandoff` (`max_bytes` priority truncation, `git_diff.rs` ground truth, raw `ThoughtDelta` stripped).
2. **Periodic Live Drift Probe (manual / scheduled outside PR CI):**
   - `acp-lab/probe.py --phase handshake --diff-baseline` compares live CLI capabilities, flags, latencies, and auth error codes against checked-in baseline expectations.

---

## 4. Handling Non-ACP Agents (`codex app-server` & `pi --mode rpc`)

| Aspect | `CodexAppServerDriver` (`codex` #927) | `PiRpcDriver` (`pi`) |
|---|---|---|
| **Spawn command** | `codex app-server --listen stdio://` | `pi --mode rpc` |
| **Channel mode** | `DedicatedPipe` → `MultiplexedPeer` (`MultiplexKey` isolated) | `DedicatedPipe` |
| **Framing quirk** | NDJSON **without `"jsonrpc": "2.0"`** | Strict LF-only JSONL (`U+2028`/`U+2029` safe) |
| **Session open** | `initialize` → `initialized` → `thread/start\|resume\|fork` | `get_state` + `get_available_models` + `get_commands` |
| **Turn start / end** | `turn/start` → `turn/completed` | `prompt` (check `disposition != "handled"`) → **`agent_settled`** (NOT `agent_end`) |
| **Mid-turn steer / stop** | `turn/steer` (`expectedTurnId`) / `turn/interrupt` | `steer` / `abort` |
| **Approvals / UI** | `item/{commandExecution,fileChange,permissions}/requestApproval`, `item/tool/requestUserInput` | No built-in approval gate (`has_approval_gate = false`); `extension_ui_request` |
| **Output stream** | Emits flat canonical **`protoagent_acp_v1`** | Emits flat canonical **`protoagent_acp_v1`** |
| **LOC estimate** | ~450–600 LOC (`crates/core/src/driver/codex_rpc.rs`) | ~200–250 LOC (`crates/core/src/driver/pi_rpc.rs`) |
| **External ACP fallback** | `codex-acp` via TOML `[acp]` profile | `pi-acp` via TOML `[acp]` profile |

---

## 5. Phased Implementation Roadmap (Waves 0–5)

> **Prioritization note:** Wave 1 is split into a thin vertical slice (**Wave 1A**) and a non-blocking follow-up (**Wave 1B**) to reach live agents in 1–2 weeks. **`CodexAppServerDriver` (#927) is promoted to Wave 2B** (on `DedicatedPipe`) ahead of Generic ACP profiles and `MultiplexedPeer`. Wave 4–5 must **not** block shipping the 6 First-Class flagships (`claude`, `codex`, `agy`, `opencode`, `gemini`, `kimi`/`cursor`).

| Wave | Scope | Key Files | Verification & Exit Criteria |
|---|---|---|---|
| **Wave 0** — Frozen Wire Contract, AI-Core Primitives & Sans-I/O `core` | `AgentKind::Acp`, `HeadlessTransport`, `cap::ACP`, `BlobRef`, `Request::SessionPrompt`, `Request::BlobPut`, `Request::BlobGet`, `PermissionScope`, `PermissionDecision::SelectOption`, `SessionControl` variants (incl. `Compact`, `ExtCommand`); promote `sha2` to `[workspace.dependencies]`; `crates/protocol/src/events.rs` (flat `CanonicalEnvelope` w/ manual `Deserialize`, `ts_ms`, `scope_id`, `Box<RawValue>`, `IgnoredAny` → `Unknown`, `TurnReplace`, `Compaction`, `SessionCapabilities` incl. `can_compact`, `TokenUsage`, `UsageScope`, `TurnErrorKind`); `driver/common.rs` (`LineSplitter` + `DiscardUntilNewline` + `shrink_to`, `RpcCorrelationTable`, `DeltaCoalescer`, `TurnFingerprinter`, `BlobSpillPolicy`); `AcpProtocolState` (`Initializing → V1 \| V2`), `create_driver(transport, cfg)`, `DriverError` (`thiserror`); `TurnRecoveryState`; minimal `AcpProfileCfg` (incl. `intents`, `drops_mcp_servers`); **AI-core:** `pricing.rs` (`PricingCatalog` — `B4`/`B5`), `policy.rs` (`PermissionPolicy`, `PolicyVerdict`), `driver/guard.rs` (`LoopDetector` — `B6`), `handoff.rs` (`PortableHandoff` — `P4`/`O11`); `Feed::apply_event` + mixed-transport `"proto":"acp"` dispatch in `Feed::apply_for` | `Cargo.toml`, `crates/protocol/src/{agent,control,types,requests,events}.rs`, `crates/core/src/{acp.rs,pricing.rs,policy.rs,handoff.rs,driver/{mod,common,acp,guard}.rs,profiles.rs,feed.rs,feed/acp.rs,backend/{acp,mod}.rs}`, `crates/core/tests/{fixtures/acp/*.json,driver_conformance.rs}` | `driver_conformance.rs` passes offline in `< 5 ms` across all 13 sanitized captures + `ts_ms` + out-of-order manual `Deserialize` / `IgnoredAny` + `scope_id` + `DiscardUntilNewline`/`shrink_to` + `DeltaCoalescer` + `TurnRecoveryState` partial-turn `TurnReplace` + `BlobSpillPolicy` + `AcpProtocolState` + mixed `stream-json`/`acp` replay + `PricingCatalog` / `PermissionPolicy` / `LoopDetector` / `TurnErrorKind` / `PortableHandoff` |
| **Wave 1A** — Thin Vertical Slice (Daemon Core to Live Agents) | **No `lock_order.rs` edit!** Single-owner `ShardSession::driver`, priority-separated `DriverMailbox` (`shutdown`/`tick` atomic, `host_replies[32]`, `commands[16]`), `driver_runtime.rs` (`DeltaCoalescer`, `ts_ms` stamp, in-shard `PermissionPolicy` + `PricingCatalog` `max_usd` + `LoopDetector`, buffered `log.flush()` + coalesced `TurnRecoveryState` on **`registry-persist`** — **zero `fsync` on shard**, `HEADLESS_TAIL` / checkpoint fast cold attach, direct `Feed::apply_event`), `SessionChannel::DedicatedPipe` aligned with `input.rs` (`InputQueue::reserve_up_to`, `MuxEntry::stalled_since`, `4 MiB` cap, `2 MiB` user soft limit, `2 MiB` RPC reserve, `STDIN_STALL_TIMEOUT_MS = 30s`, **never stop `stdout` `POLLIN`**) | `crates/daemon/src/{input.rs,channel.rs,driver_runtime.rs,registry.rs,manager/{spawn,reader,mod,watchdog}.rs,server/dispatch.rs}`, `crates/cli/src/main.rs` | Synthetic mock-ACP E2E proving strict FIFO, `HostReply`/`Shutdown` never starved by full `commands[16]`, deadlock-free `stdin` reserve (`reserve_up_to`) + `stalled_since` timeout under simultaneous `stdout`+`stdin` flood, `PermissionPolicy` auto-allow, `LoopDetector` cancel, `max_usd` stop, zero `atomic_write`/`fsync` on `out-mux-<k>`, fast cold `attach_feed_snapshot`, and `inv_*.rs` |
| **Wave 1B** — Out-of-Band Blobs, Split Async I/O & Wire Diagnostics *(non-blocking PR)* | `BlobStore` (`<logs_dir>/<session>.blobs/`, active-session pin, `512 MiB` stopped-only GC) + `BlobGet`/`BlobPut` on `"rpc-io"`, dedicated **`blob-io`** thread (off-shard SHA-256 + temp+rename) isolated from `2..=3` **`fs-callbacks`** threads (`bounded(64)`), bounded coalesced pending FIFO (`MAX_PENDING_SPILL_EVENTS = 256` / `4 MiB`) for `SpillBlob` with `BlobFailed` unblock, zero-alloc `eq_ignore_ascii_case` redacted `WireRing` (`256 KiB` RAM / `2 MiB` disk) + `protoagent doctor` | `crates/daemon/src/{blobs.rs,fs_workers.rs,driver_runtime.rs,server/worker_pool.rs}`, `crates/cli/src/main.rs` | `BlobPut`+`BlobGet` on `"rpc-io"`, zero dangling `BlobRef` on kill-9, `BlobFailed` (`ENOSPC`) FIFO unblock, `blob-io` unaffected by slow `fs-callbacks` read, zero-alloc `WireRing` redaction, and `inv_*.rs` |
| **Wave 2A** — UI Feed, `NeedItem` Inbox, Human Takeover, `preflight.rs` + **First-Class ACP (`agy`, `opencode`, `gemini`, `kimi`, `cursor`)** | `AcpFeedStrategy` (strictly `SessionCapabilities`-driven, zero `match agent_kind`, **`16 ms` `<= 60 Hz` coalescing**, hidden-tab sleep, active-item incremental markdown), `scope_id` grouping, `TurnReplace` & `FeedReset` handling, lazy `BlobGet` expansion & `BlobPut` attachments, `FallbackExtCard`, dynamic permission buttons with `PermissionScope` risk badges, `Compaction` divider, `LoopDetector` banner, header token / `cache_hit_ratio` / estimated-`cost_usd` pill, `Item::Plan`/`Elicitation`/`AuthRequired`, **`NeedItem` Inbox (`O4`)**, **Human Takeover**, **`preflight.rs`** (binary/version/auth/MCP checks); enable **`agy`**, **`opencode`**, **`gemini`**, **`kimi`**, **`cursor`** (`enable_fs`/`enable_terminal = false`) | `crates/core/src/pipeline/preflight.rs`, `crates/ui/src/app/{runs.rs,term/feed_strategy.rs}`, `crates/ui/src/views/feed/{ext,permission,items,init}.rs`, `crates/ui/src/modal/launch.rs`, `crates/cli/src/main.rs` | `scripts/ui-shots.sh` before/after snapshots for Plan/Auth/dynamic-permission/`PermissionScope`/`Compaction`/cost-cache pill/`FallbackExtCard`/`BlobRef`/subagent scope/`NeedItem`; `preflight.rs` tests (`Outdated CLI` for `cursor-agent 2026.01.28`, `Login needed`); Phase 2 live smoke tests via `acp-lab` |
| **Wave 2B** — Flagship **#927 `CodexAppServerDriver`** (`DedicatedPipe`) | Sans-I/O `CodexAppServerDriver` (omitted `"jsonrpc"`, v2 schema, `thread/fork`, `turn/steer`, live diffs, approvals, subagent `scope_id`, `uncached_input_tokens` subtraction) on `DedicatedPipe` — completes all 4 core product pillars (`claude`, `codex`, `opencode`, `agy` + `gemini`) ahead of Generic ACP! | `crates/core/src/driver/codex_rpc.rs`, `crates/core/src/backend/codex.rs` | Golden-frame tests from `schemas/codex/` + live smoke test after `codex login` |
| **Wave 3** — Defense-in-Depth `host_callbacks`, AI Pipelines, `MoveSession` + **Generic ACP Profiles** | Wire `HostCall::Fs*` onto **`fs-callbacks`** (`cwd` + `additionalDirectories`, `read_only_workdir` write denial), **non-blocking `terminal/*` via `SandboxedCommand` + `setpgid(0, 0)` + `out-mux-<k>` + unified `reaper`/`ExitsState` (NOT `spawn_own`!)** (`4 MiB` × `8`), `elicitation/create`; extend `pipelines.rs` (per-node **`max_concurrent_agents`** RSS governor, `required_mcp_transports` fail-fast, `ModelIntent`/`EffortTier`, `TurnErrorKind` retry/fallback, 80% compaction/handoff, `{handoff}`/`PortableHandoff`), `verdict.rs` deliverables, and `moves.rs` cross-node `PortableHandoff` fallback; enable Generic ACP profiles **`cline`**, **`vibe`**, **`goose`/`goose-acp`**, **`copilot`**, **`auggie`**, **`qwen`** | `crates/daemon/src/{host_callbacks.rs,pipelines.rs,moves.rs}`, `crates/core/src/{pipeline/verdict.rs,profiles.rs}` | Sandbox-escape unit tests (`..`, symlink escape, `read_only_workdir` denial), async `fs-callbacks` non-blocking proof, async terminal + zombie test (`inv_*`), pipeline E2E (MCP fail-fast on Cline, `RateLimit` retry, `LoopAborted` escalation, `max_usd` cap, `max_concurrent_agents` throttle, cross-agent `PortableHandoff`), cross-node `MoveSession` fallback test |
| **Wave 4** — `MultiplexedPeer`, Optional **`PiRpcDriver`** & Rich `ExtCardRenderer`s | `SessionChannel::MultiplexedPeer(SharedServerHandle)` keyed by `MultiplexKey`, JSON-RPC ID remapping (`"s{seq}:{id}"`), crash fanout via `ExitsState`, `IDLE_SERVER_TTL = 60s`; optional Sans-I/O `PiRpcDriver` (`agent_settled`, strict LF, `extension_ui_request`); dedicated `ExtCardRenderer` widgets (`qwen/a2ui`, `vibe/review`, `_auggie/enhancePrompt` via `ExtCommand`) | `crates/daemon/src/channel.rs`, `crates/core/src/driver/pi_rpc.rs`, `crates/ui/src/views/feed/ext.rs` | Multiplexed 2-session test sharing 1 PID + separate-PID test for mismatched `read_only_workdir`; ID-collision & shared-crash fanout tests; mock `pi --mode rpc` tests; `ExtCommand` round-trip test |
| **Wave 5** — PTY Hooks & Store Parity *(optional)* | `HookAdapter` implementations for Gemini (11), Qwen (23 Claude-compat w/ `agent_id`), Kimi (20 TOML), Cursor (21), Vibe (9 `hooks.toml`), Codex (14 TOML); `ConversationStore` / `MoveBundle` additions where demand warrants | `crates/core/src/backend/*.rs`, `crates/daemon/src/hooks.rs` | Per-agent hook fixture tests; skip Cline `--hooks-dir` until upstream fixes `CLINE_HOOKS_DIR` |

### Mandatory Validation Gate (Per Wave PR)

```bash
./scripts/arch-check.sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace
env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli
env -u CLAUDE_CODE_SESSION_ID ./scripts/ci.sh
```

---

## 6. Risk Matrix & Architectural Invariant Checklist

| Risk / Edge Case | Impact | Mitigation |
|---|---|---|
| **Async runtime creep (`tokio` in `core`/`daemon`)** | Breaks `ARCH-02` & `waitpid(-1)` reaper | Single-owner `out-mux-<k>` shards + `FsWorkerPool` + existing `"rpc-io"` pool (`std::thread` + `crossbeam_channel`); verified by `./scripts/arch-check.sh` |
| **`serde_json` `flatten` + `RawValue` breakage** | Compile/runtime failure or hidden DOM buffering | Flat `CanonicalEnvelope` (`"event"` + `"data"` + optional `"scope_id"`) with hand-written `Deserialize` (~30 LOC) and `serde::de::IgnoredAny` → `CanonicalEvent::Unknown` |
| **FIFO reordering / starved `HostReply` or `Shutdown`** | Out-of-order frames, hung RPC, or unkillable session | `SessionDriver` owned exclusively by `out-mux-<k>` (no Mutex; `lock_order.rs` untouched); priority-separated `DriverMailbox` (`shutdown`/`tick` atomic, `host_replies[32]`, `commands[16]`) |
| **Shard starvation from `fsync`, blocking `fs/*`, or SHA-256** | `atomic_write` (`5–100 ms`), NFS read, or 8 MiB hash freezes sibling sessions | **Never call `atomic_write`/`sync_all` on `out-mux-<k>`** (`TurnRecoveryState` coalesced via `registry-persist`); split dedicated **`blob-io`** thread (off-shard SHA-256 + local SSD spill) from `2..=3` **`fs-callbacks`** threads; `BlobGet`/`BlobPut` + `zstd` compression run on `"rpc-io"` |
| **CLI runtime RSS explosion (`150–350 MiB` per agent)** | 10 parallel Node.js/Python CLIs OOM a 16 GB host | Per-node **`max_concurrent_agents`** governor in `pipelines/engine.rs` + `StepCache` + Wave 4 `MultiplexedPeer` |
| **POSIX full-duplex pipe deadlock** | Single-threaded CLI blocks in `write(stdout)` while waiting on `stdin` | **Never stop polling `stdout` `POLLIN`**; align with `input.rs` `MAX_QUEUED_INPUT = 4 MiB` (`2 MiB` user soft cap returning `ERR_BUSY`, `2 MiB` reserved for RPC replies); fail wedged session after `STDIN_STALL_TIMEOUT_MS = 30_000` |
| **Dangling `BlobRef` / active-session GC eviction** | Broken links after `SIGKILL` or live UI 404s | Durable-before-emit (hold only that session's pending `EmitFeed` until `HostReply::BlobPersisted`); per-session `<logs_dir>/<session>.blobs/` pinned while running; global `512 MiB` cap evicts stopped sessions oldest-first |
| **`Hub::LAG_LIMIT` (4 MiB) eviction / `LineSplitter` RSS pinning** | Drops all UI clients on large diff; pins 8 MiB heap per idle session | `BlobRef` spillover at `256 KiB` (`BlobGet <= 1 MiB`, `BlobPut <= 2 MiB` raw under `MAX_FRAME = 4 MiB`); `LineSplitter` uses `DiscardUntilNewline` on `> 8 MiB` and `shrink_to(16 KiB)` after `> 64 KiB` |
| **Double JSON parsing / event storm on hot path** | High CPU & UI redraw churn on streaming tokens | `DeltaCoalescer` merges bursts per `(scope_id, message_id)`; one `scratch: Vec<u8>` commit; direct in-memory `Feed::apply_event(&ev)` inside `session.log` lock |
| **Mid-turn `SIGKILL` / chunking mismatch on `session/load`** | Duplicated half-turns or false `FeedReset` | O(1) persisted `TurnRecoveryState` (32 × 128-bit `turn_fingerprints`, `base_turn_idx`, `in_progress_turn`) emits `TurnReplace { turn_idx }` on partial-turn recovery and survives `.log.3` rotation |
| **Host terminal zombies or `out-mux` stalls** | Leaked PIDs or frozen neighbors | **Never use `protoagent_sys::spawn_own`** (skipped by `watchdog.rs` `wait_if_own`); spawn via `SandboxedCommand` + `setpgid(0, 0)`, register pipe on `out-mux-<k>` (`4 MiB` × `8`), reap via single `reaper` → `ExitsState` → `DriverMailbox::host_replies` |
| **Cross-sandbox leakage / ID collision in `MultiplexedPeer`** | Shared process breaks `read_only_workdir` or mixes replies | Pool key `MultiplexKey` includes `(profile, cwd, read_only_workdir, sandbox_policy_hash, env_hash)`; IDs remapped `"s{seq}:{id}"`; shared crash fans out to all N sessions; `IDLE_SERVER_TTL = 60s` |
| **Security illusion across mixed-callback agents** | Agents bypass ACP `fs/*`/`terminal/*` policy | `crates/sys/src/sandbox.rs` (`SandboxPolicy`, `read_only_workdir`, env allowlist, rlimits) is the **only hard security boundary**; ACP callbacks & `request_permission` are UX/audit/policy only |
| **Orphan background daemon (`opencode serve --service`)** | Escapes session budgets & subreaper | Investigate/pass `--standalone` on `opencode acp` in Wave 2 live testing; document exact behavior if `acp` subcommand ignores it |
| **Upstream protocol drift & blind wire debugging** | Silent parse failures or lost vendor extensions | `CanonicalEvent::Ext` (`Box<RawValue>`) + `SessionControl::ExtCommand` + `IgnoredAny` → `Unknown` + `AcpProtocolState` (`Initializing → V1 \| V2`); case-insensitive redacted `WireRing` (`256 KiB` RAM / `2 MiB` disk); `driver_conformance.rs` + `probe.py --diff-baseline` |
| **Upstream CLI bugs & auth secret leakage** | Security inversion or leaked keys | Kimi `--auto` > `--yolo` & broken `kimi -r`; Cline unread `CLINE_HOOKS_DIR`, dropped `mcpServers`, yolo default (`non_bypass_args`); Codex omitted `"jsonrpc"`; Cursor `agentInfo: null`, separate `acp-sessions/`, no cursor param; Gemini `auto_edit`/`autoEdit` & `"[MODE_UPDATE]"`; Goose `-32603` auth matcher; Pi `U+2028`/`U+2029` & `agent_settled`; case-insensitive redaction before `WireRing` |
| **Prompt-cache invalidation / broken `max_usd`** | 5–10× cost blowup; pipelines ignore budget cap | `CanonicalEnvelope::ts_ms` + structured `TokenUsage` (`cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`) + `PricingCatalog::estimate_usd` (`cost_estimated: true` when CLI omits USD) |
| **Semantic tool-thrashing loops** | Live process burns entire token budget on failing command | TDD-safe `LoopDetector` circuit breaker (16-call window keyed by `(tool_kind, input_hash, error_output_hash_64)`, reset on successful `Edit`/`Write`): soft auto-`Steer` (or `Notice` when `can_steer == false`) at 3 identical errors, hard `session/cancel` + `TurnErrorKind::LoopAborted` at 4 identical errors or 150 tool calls/turn |
| **Overly broad `allow_always` scopes** | One click grants persistent wildcard shell execution | Typed `PermissionScope` risk badges in UI + pure `PermissionPolicy` (`read_only`, denylist, `max_auto_scope` never auto-selecting `WorkspacePersistent`) |
| **Silent MCP drop hallucinations & cross-agent `fork` asymmetry** | Model invents missing tool data; `fork:<step>` fails across agents | `AcpProfileCfg::drops_mcp_servers` + pre-flight MCP transport check (fail fast before token 1); `PortableHandoff` (strips `ThoughtDelta`) enables any-to-any handoffs and fallback for `fork:<step>` |

---

## 7. Ecosystem Alignment: Code Factory, Protocol v3 (#774), & Out-of-Process Plugins

`CanonicalEnvelope` (`crates/protocol/src/events.rs`) acts as the **single shared event bus** uniting agent adapters with `protoagent`'s three other strategic pillars — eliminating parallel protocols, duplicate DTOs, and plugin-runtime bloat.

### 7.1 Protocol v3 (`#774` / `#809–#812`) Synergies

- **One typed schema crate (`ARCH-01`):** Placing `CanonicalEnvelope`, `CanonicalEvent`, `SessionCapabilities`, `TokenUsage`, `UsageScope`, `TurnErrorKind`, and `PermissionScope` in `crates/protocol/src/events.rs` lets Protocol v3 Phase 4 (`#812`, optional `schemars` feature) publish one authoritative JSON Schema for `protoagent-ui`, external SDKs, future WebSocket/Web UI clients (Phase 5), and out-of-process Plugins with zero `protocol → core` dependency.
- **Anti-HoL priority, compress-once `zstd`, & `event_mask`:** Compact `CanonicalEnvelope` events (`<= 256 KiB` inline via `BlobRef`) ride Protocol v3's high-priority `high_tx` lane ahead of binary PTY chunks (`<= 32 KiB`). Shared broadcasts (`WatchDelta`, `Hub` bursts `>= 4 KiB`) are **compressed once** into `Arc<[u8]>` via a thread-local reusable `zstd::bulk::Compressor` (zero per-frame `ZSTD_CCtx` allocation), `BlobGet` chunks (`<= 1 MiB`) compress off-loop on `"rpc-io"`, and subscribers pass a server-side **`event_mask: u32`** (`TEXT | TOOL | PERMISSION | USAGE | LIFECYCLE | EXT`) so `NeedItem` bots and billing/audit plugins skip `TextDelta` floods (95–99% wire/CPU reduction).
- **Seamless binary blob upgrade:** `Request::BlobGet` and `Request::BlobPut` ship in Wave 1B as chunked v2 RPCs (`data_b64` under `MAX_FRAME = 4 MiB`) and transparently upgrade on Protocol v3 (`#810`) to binary streams (`FLAG_BINARY | FLAG_COMPRESSED | FLAG_FIN` on the low-priority lane) — zero base64 overhead, `zstd` compression, and zero HoL blocking against `high_tx`.

### 7.2 Code Factory (`code-factory.md`, `FACTORY.md`, `orchestration.md`) Synergies

- **Heterogeneous Creator-Verifier Split:** First-Class `claude` + `codex` (#927) + `agy` + `opencode` + `gemini` + `kimi` + `cursor` let one factory run write with one model family and fan out parallel `read_only_workdir` reviewers from distinct families into `verdict.rs` + `Finding` clustering → serial `Refinery`.
- **In-place Human Takeover:** Because live headless steps stay attached to `SessionDriver` in `feed_pane`, taking over a step sends `SessionPrompt` or `Steer` directly to the running session with zero process restart (keeping PTY `--resume` as a fallback).
- **Safe 24/7 autonomous operation:** `triggers.toml` + `Refinery` become safe for unattended runs thanks to `PricingCatalog` (`daily_max_usd` / `B4`–`B5`), TDD-safe `LoopDetector` (`B6`), allowlist-first `PermissionPolicy` (`orchestration.md` §7), and deterministic `TurnErrorKind` reactions (`RateLimit` backoff, `ProviderOverloaded` fallback, `ContextOverflow` compact/handoff).
- **Proof-of-Work & Distributed Fleet (`node = "..."`):** `ts_ms`, `TokenUsage` (`cache_hit_ratio`, `cost_usd`), `TurnErrorKind`, and `verdict.rs` deliverables feed uniform Proof-of-Work PR reports across all 13 agents, while `Protocol v3` + `PortableHandoff` + `BlobStore` carry worktrees, diffs, and context cleanly across Mac ↔ remote Linux SSH nodes (`moves.rs`).

### 7.3 Out-of-Process Plugin Architecture (Zero `dlopen`, Zero WASM, Zero Electron)

No separate plugin runtime is needed: **`Protocol v3 + crates/protocol/src/events.rs (schemars) + ClientRole::Plugin + Ext/ExtCommand`** already forms a secure, language-agnostic plugin platform that works uniformly across all 13+ agents:

| Plugin Tier | Integration Mechanism | Isolation & Safety | Example Use Cases |
|---|---|---|---|
| **1. Agent Plugins (Zero-Code)** | TOML file in `~/.protoagent/agents.d/` (`[acp]`) or external ACP shim | `SandboxPolicy` + `PermissionPolicy` | Any ACP Registry CLI or internal company agent in ~10 lines of TOML |
| **2. Event & Automation Plugins** | Out-of-process **Protocol v3** clients (`UnixTransport` / `TcpTlsTransport`) with scoped **`ClientRole::Plugin`** token ACL (`ERR_DENIED` blocks `Trust`, `GithubMerge`, raw shell) | Separate OS process in any language (Python / TS / Go / Rust via `#812` `schemars`); crash never harms `protoagentd` | Slack/Telegram `NeedItem` approval bots, OTel/Langfuse trajectory & eval exporters, Jira/Sentry/PagerDuty triggers, custom spend dashboards |
| **3. Policy & Verifier Plugins** | `trust.rs`-audited step scripts (`verdict.rs`) + optional fail-closed external hook for `PermissionPolicy` | SHA-snapshot in `trust.rs`; timeout/error = deny | Corporate compliance gates, secret scanners, hidden holdout tests (`B8`), custom PR checks |
| **4. Declarative UI Surface Plugins** | Fixed declarative widget schema over `CanonicalEvent::Ext` (cards, tables, checklists, key-value metrics, action buttons → `SessionControl::ExtCommand`) | Zero foreign code inside `protoagent-ui`; native 60 FPS `iced`/`wgpu` + `docs/ui/SYSTEM.md` tokens | A2UI / MCP-App cards, custom review summaries, inline model benchmark panels |

### 7.4 Master Ecosystem Rollout Order (4 Compounding Stages)

1. **Stage 1 — Core Agents & AI Guardrails:** Wave 0 (`crates/protocol/src/events.rs` + AI-core primitives) → Wave 1A (thin single-owner daemon slice) → Wave 2A/2B (`agy`, `opencode`, `gemini`, `kimi`, `cursor` + **`codex` #927** + `NeedItem` + Human Takeover + `preflight.rs`).
2. **Stage 2 — Autonomous Factory & Fleet Portability:** Wave 1B (`BlobStore`, `FsWorkerPool`, `WireRing`) + Wave 3 (`host_callbacks`, AI Pipelines, `MoveSession` fallback, Generic ACP profiles) + Code Factory P1/P2 (`Diff Viewer`, `Refinery`, `triggers.toml`, `StepCache`).
3. **Stage 3 — Protocol v3 (`#809–#812`):** `MuxV3`, `zstd`, `TcpTlsTransport`, **`ClientRole::Plugin`** ACL, `schemars` JSON Schema generation, and binary `BlobGet`/`BlobPut` streaming.
4. **Stage 4 — Plugin Ecosystem:** Publish JSON Schemas from `crates/protocol`, ship thin Python/TS SDKs plus two reference plugins (OTel/eval exporter + `NeedItem` chat bot), and add declarative `Ext` UI cards.
