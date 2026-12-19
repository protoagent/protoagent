# Research: Per-Client Extensibility, Scalability, and Performance Audit (2026-12-19)

Origin: full-workspace Rust engineering audit examining per-agent-client extensibility, protocol and frontend-client extensibility, multi-client scalability, and runtime performance across every crate.

Basis: code audit of `main` (`f00d5f3`) across crates `core`, `protocol`, `daemon`, `sys`, `cli`, and `ui`; cross-checked against [`../ARCHITECTURE.md`](../ARCHITECTURE.md), [`../PLAN.md`](../PLAN.md), [`../components/protocol.md`](../components/protocol.md), [`../components/daemon.md`](../components/daemon.md), [`../components/core.md`](../components/core.md), [`../components/cli.md`](../components/cli.md), [`../components/ui.md`](../components/ui.md), [`../components/fleet.md`](../components/fleet.md), and [`../components/terminal.md`](../components/terminal.md).

Status: **audit and prioritized remediation proposals** (no code changes yet — see sequenced roadmap in §6).

---

## 1. Executive Summary & Active P0/P1 Bugs

### 1.1 Architectural Strengths

The workspace already has strong engineering foundations to build on:

- **Strict crate boundaries** (`sys` ← `protocol` ← `core` ← `{daemon, cli, ui}`) with OS-specific code isolated to `crates/sys` and `core` kept synchronous without `tokio`.
- **Compile-time ranked deadlock detection in debug builds**: `Ranked<T, R>` in `crates/daemon/src/lock_order.rs` verifies total lock ordering across `SPAWN(1) < PERSIST(2) < SESSIONS(3) < TURN(4) < INFO(5) < CHILD(6) < LOG(7) < SCREEN(8) < FEED(9) < ECHO(10) < LEAF(11) < SIGNAL(12)` and releases ranks across `Condvar` waits.
- **Zero-copy hub fan-out & vectored framing**: `Hub::broadcast_output` (`crates/daemon/src/hub.rs`) shares a single `Arc<[u8]>` across subscribers (zero allocation when unattached), `write_frame` (`crates/protocol/src/lib.rs:1549-1575`) uses `IoSlice` + `write_vectored`, and `stream_live` batches queued PTY reads up to `256 KiB` (`crates/daemon/src/server.rs`).
- **Generation-cached watch updates & coalesced persistence**: `Manager::watch_update` (`crates/daemon/src/manager/mod.rs:177-191`) serializes `SessionsUpdate` once per generation for all watchers; `Registry::persist()` coalesces bursts onto a lazy `registry-persist` thread (`crates/daemon/src/registry.rs`).
- **Good extensibility precedents**: `ClientStorage` ZSTs behind `&'static dyn ClientStorage` (`crates/core/src/storage.rs`) and `FeedStrategy` (`crates/ui/src/app/term/feed_strategy.rs`).
- **Bounded pipeline pools & GPU caching**: pipelines multiplex on `engine` + `STEP_WORKERS = 4` + `CLEANUP_WORKERS = 2`; `termw/gpu` caches `PaneBufs` per `(gen, bounds, scale, font_size)` + `atlas_epoch` with an ASCII fast-path table and deferred atlas clears.
- **Sound `unsafe` discipline**: all `unsafe` blocks in `crates/sys` and `crates/daemon/src/pty.rs:124` carry `// SAFETY:` comments.

### 1.2 Consolidated Active Bugs, DoS Hazards, and Resource Leaks

| # | Sev | Defect | Exact Location(s) |
|---|---|---|---|
| 1 | **P0** | **Idle-attach thread & `ConnSlot` leak**: when a client disconnects from a quiet session, `spawn_input` sees EOF and exits without unsubscribing `sub_id` or waking `stream_live` (blocked in `rx.recv()`). 512 idle detaches exhaust `MAX_CONNS = 512` and block all new clients. | `crates/daemon/src/server.rs:424-436, 484-541` |
| 2 | **P0** | **No post-handshake socket write timeouts**: a stalled client or full SSH window pins `watch_stream`, `stream_live` (+ `input_thread`), or `serve_with_timeout` indefinitely. Even after `Hub` drops a subscriber at `LAG_LIMIT = 4 MiB`, `stream_live` drains all queued `<= 4 MiB` into the slow socket before disconnecting. | `crates/daemon/src/server.rs:221-223, 355-372, 515-541`; `crates/daemon/src/hub.rs:28-43, 76` |
| 3 | **P0** | **Silent connection drop on `FrameError::TooLarge` (`> 4 MiB`)**: `write_json` fails on oversized payloads (notably uncapped `GitFileDiff::lines`, `FindFiles` up to 20k paths, `GitRepoStatus` up to 10k paths, large `ProjectSnapshot`) and `serve_with_timeout` drops the socket without an error frame. | `crates/protocol/src/lib.rs:36, 1553-1556`; `crates/daemon/src/server.rs:269-271`; `crates/daemon/src/fs.rs:384-1046` |
| 4 | **P0** | **Permanent FD leak per historical session (`RotatingLog::file`)**: `Session::finalize()` never closes the active `.log` file handle. Every session that ever ran holds an open FD until `Request::Delete` or daemon restart. | `crates/daemon/src/log.rs:8`; `crates/daemon/src/registry.rs:351` |
| 5 | **P0** | **Orphaned `.stats.json.tmp.*` files (12 observed in `.protoagent/assignments/`)**: `session.finalize(code)` calls `c.set_done()` *before* `stats::append_run()`, unblocking `m.stop()`, after which the signal handler immediately calls `std::process::exit(0)` mid-`atomic_write`/`sync_all`. `paths::atomic_write` also never deletes `.tmp.*` on write/sync/rename failure. | `crates/daemon/src/manager/reader.rs:345-367`; `crates/daemon/src/server.rs:101-110`; `crates/core/src/paths.rs:150-169` |
| 6 | **P0** | **Subreaper vs `Command::output()` race in `fs.rs`**: `Command::new("git")...output()` calls bypass `protoagent_sys::spawn_own` / `output`. The blocking `reaper` thread (`waitid(WNOWAIT)`) can steal and reap those children before `wait_with_output()`, causing spurious `ECHILD` errors and polluting `Registry::exits`. | `crates/daemon/src/fs.rs:333, 393, 922, 932, 943, 965, 1018, 1035, 1091, 1100`; `crates/daemon/src/manager/watchdog.rs:15-69` |
| 7 | **P0** | **Blocking PTY write under `Session::child` lock**: `Osc7501::Query` calls `child.write(OSC7501_REPLY)` while holding `session.child.lock()`. If the child stops draining its PTY, `CHILD` stalls indefinitely, blocking `reaper`, `health`, `watchdog`, `stop`, and `finalize`. | `crates/daemon/src/manager/reader.rs:312-316` |
| 8 | **P0** | **Panic-on-pressure `.expect()` calls**: `try_clone().expect("try_clone")` and thread spawn `.expect(...)` panic on `EMFILE` / `EAGAIN` instead of dropping one connection gracefully. | `crates/daemon/src/server.rs:185-186, 490-491, 554, 577`; `crates/daemon/src/registry.rs:514` |
| 9 | **P1** | **Unbounded `stderr` line & `echo` buffers + leaked `<name>.stderr`**: `read_until(b'\n', &mut line)` has no length cap, `Session::echo` grows unbounded while stdout is silent, and `Manager::delete` never removes `<name>.stderr`. | `crates/daemon/src/pty.rs:139-143`; `crates/daemon/src/manager/spawn.rs:96`; `crates/daemon/src/manager/mod.rs:356-366` |
| 10 | **P1** | **`load_persisted()` resets `headless = false`**: after a daemon restart, restored stopped headless sessions lose `headless = true` (created via `Session::new(...)` without reading `assignment.headless`), so attaching replays NDJSON through VT100 `Screen`. | `crates/daemon/src/manager/mod.rs:120-133` |
| 11 | **P1** | **`protoagent log` exits on first `AttachEvent`**: `stream.pump()` returns `Some(ev)` for `TailEnd`, `Size`, and `Gap`, not only `Status`, so `protoagent log` exits right after the initial tail instead of following live output. | `crates/cli/src/main.rs:993`; `crates/protocol/src/client.rs:956` |
| 12 | **P1** | **`Manager::session_write` omits `queue_echo`**: unlike `spawn_input` (`server.rs:502`), RPC `Request::Input` (e.g. PR Viewer "Send to agent") skips `s.queue_echo(data)`, dropping user prompts from the feed for agents with `!echoes_input` (`Agy`). | `crates/daemon/src/manager/mod.rs:368-375` |
| 13 | **P1** | **Pipeline `Action::Input` breaks headless retries**: `exec_input` writes raw text + `b"\r"` instead of `s.kind.headless_user_message(&text)` on headless sessions, sending invalid non-NDJSON stdin on `go_back`. | `crates/daemon/src/pipelines/engine.rs:382-397` |
| 14 | **P1** | **Codex extensibility bugs**: `watchdog.rs` `_ =>` arm polls nonexistent Claude paths for Codex; `activity::read_for` `_ =>` parses Codex rollouts as Claude (0 turns → empty Activity & failing `summary::make`); `project::transcript_path_for` fallback drops Codex; `CODEX_THREAD_ID` is not stripped in `is_foreign_session_var`; `cli::hook_fallback` emits invalid `"done"` instead of `NotifyKind::Stop`. | `crates/daemon/src/manager/watchdog.rs:162-198`; `crates/core/src/activity/mod.rs:235-240`; `crates/core/src/project.rs:703-721`; `crates/protocol/src/lib.rs:1605-1635`; `crates/cli/src/main.rs:370-372` |
| 15 | **P0** | **Multi-window UI visibility bug**: `App::sync_visible` and `DaemonMsg::Tick` gate auxiliary OS windows on `Win::Main`'s `self.screen == Screen::Terminal`. Switching the main window to `Home`/`Project`/`Settings` halts terminal redraws and LSP/Files polling in all auxiliary OS windows. | `crates/ui/src/main.rs:552-565`; `crates/ui/src/app/daemon.rs:189` |
| 16 | **P1** | **Poller `busy = true` panic wedge**: neither `github::poll` nor `linear::poll` clears `busy` with a RAII `Drop` guard; a panic during HTTP/connect wedges the poller permanently without poisoning its mutex. `github::client()` also ignores `busy`, permitting duplicate concurrent `connect()` calls. | `crates/core/src/github/poller.rs:117, 153, 198`; `crates/core/src/linear.rs:139` |
| 17 | **P1** | **LSP server process leak**: `LspHub` spawns one child process (`rust-analyzer`, `tsserver`, `pyright`) per `(workspace_root, server_key)` and never stops idle servers on tab close, `WindowMsg::Close`, or `WindowMsg::RestartUi`. `shutdown_all()` runs only when toggling `prefs.editor.lsp_enabled` off. | `crates/ui/src/app/files/lsp.rs:63-169`; `crates/ui/src/app/files/editor/tabs.rs:76-86`; `crates/ui/src/app/files/editor/edit.rs:276`; `crates/ui/src/app/window.rs:314-346` |
| 18 | **P1** | **`Connection::attach_with(&mut self)` FD leak & API footgun**: borrows `&mut self` instead of consuming `self` (unlike `watch(mut self)`), clones `UnixStream` twice (leaving a 3rd open fd inside `Connection`), ignores thread spawn errors (`.spawn().ok()`), and uses `crossbeam_channel::unbounded()` on the client. | `crates/protocol/src/client.rs:842-894` |

---

## 2. Per-Agent-Client Extensibility (`core`, `daemon`, `protocol`, `cli`, `ui`)

### 2.1 Identity & Capability Modeling Flaws

1. **`AgentKind::for_profile` vs `AgentKind::from_name` divergence** (`crates/core/src/agent.rs:212-236`):
   - `Profile` (`crates/core/src/profiles.rs:10-29`) has no `family` / `kind` field.
   - `AgentKind::from_name(&str)` matches name prefixes (`"claude"`, `"agy"`, `"codex"`, `"opencode"`), while `AgentKind::for_profile(&Profile)` matches `profile.detect.kind`.
   - A custom profile `~/.protoagent/agents.d/work.toml` with `name = "work"` and `[detect] kind = "file-glob"` resolves as `AgentKind::Claude` in `spawn.rs:273` (`build_command`), yet resolves as `AgentKind::Generic` in `store.rs:88` (`cmd_suffix`), `assignments.rs:19` (`assignment_new`), `pipeline/next.rs:449`, `cli/main.rs:843`, `registry.rs:28`, and the UI (`crates/ui/src/persist.rs:647`). Prompts are dropped, headless mode is rejected, and wrong flags/chips appear.
2. **`DetectKind` conflates storage mechanism with agent identity** (`crates/core/src/profiles.rs:34-43`):
   - `enum DetectKind { Sqlite, FileGlob, Agy, Codex, None }` secretly maps `FileGlob` to Claude JSONL and `Sqlite` to OpenCode SQLite while naming `Agy` and `Codex` directly. A second SQLite- or JSONL-backed agent forces a new variant even when storage mechanics overlap.
3. **Dead/stale capability items**:
   - `AgentKind::headless_pipeline_args` (`crates/core/src/agent.rs:294-301`) and `pipeline::next::HEADLESS_ARGS` (`crates/core/src/pipeline/next.rs:24`) are exported but unused; headless pipeline steps go through `spec.headless = true` (`pipeline/next.rs:459`) → `headless_interactive_args` (`spawn.rs:317`).

### 2.2 Where Agent-Specific Behavior Leaks Out

| Dimension | Location(s) | Exact Leakage Pattern |
|---|---|---|
| **CLI flags & hook templates** | `crates/core/src/profiles.rs:240-313` | `fill()` hardcodes `{hooks}` → `claude_hooks()` (`--settings ...`) and `{codex_hooks}` → `codex_hooks()` (`-c notify=...`). |
| **CLI suffix & model/effort overrides** | `crates/core/src/store.rs:80-130` | `Assignment::cmd_suffix` hardcodes `flag == "-i"` → `"-p"` swap when `--output-format` is present (Agy) and strips `--effort` for `AgentKind::Agy`. |
| **Launch opts parsing/building** | `crates/ui/src/persist.rs:652-812` | `LaunchOpts` carries agent-specific fields (`no_settings`, `orchestrator_planner`, `orchestrator_executor`) and hardcodes `--setting-sources ""` (`is_claude`), `--settings '{"orchestrator":...}'` (`Agy`), `-c model_reasoning_effort=` (`Codex`), and model prefix checks (`gemini-`, `gpt-`, `claude-`, `opus`/`sonnet`/`haiku`/`fable`). |
| **Fork & session-id validation** | `crates/daemon/src/manager/spawn.rs:274-295` | Hardcodes `kind != Codex || !session_id.starts_with('-')` and `for_profile == Claude` for `--resume-session-at`. |
| **Environment variables** | `crates/daemon/src/manager/spawn.rs:78-87`; `crates/protocol/src/lib.rs:1605-1635`; `crates/core/src/detect/agy.rs:151-157`; `crates/core/src/detect/live.rs:80-90`; `crates/core/src/paths.rs:64-147` | Spawn injects `CLAUDE_CODE_ENTRYPOINT` & `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING` only for Claude; `is_foreign_session_var` omits `CODEX_THREAD_ID`; `strip_agy_env` strips `ANTIGRAVITY_*`; `live.rs` inspects `CLAUDE_CODE_SESSION_ID=`, `ANTIGRAVITY_CONVERSATION_ID=`, `CODEX_THREAD_ID=`. |
| **Process-table sniffing** | `crates/core/src/detect/live.rs:61-78` | Hardcodes binary names `"claude" \| "opencode" \| "agy"` with flag lists and `"codex"` with subcommand `resume <id>`. |
| **Hooks & turn state** | `crates/daemon/src/hooks.rs:1-106`; `crates/cli/src/main.rs:363-387`; `crates/daemon/src/registry.rs:25-31` | `hooks::parse`/`session_id` try Claude JSON then Codex JSON; `cli::hook_fallback` duplicates hook parsing; `registry::reports_turns` checks `cmd.contains("protoagent hook")` or `caps.osc7501_turns`. |
| **Headless stream-json dialect** | `crates/core/src/agent.rs:270-346`; `crates/core/src/feed.rs:248-489`; `crates/core/src/feed/agy.rs:1-257`; `crates/daemon/src/manager/reader.rs:83-147`; `crates/core/src/pipeline/run.rs:146-184` | Dialect sniffed via `ev["event"].is_string()` (Agy) vs `ev["type"]` (Claude) instead of `session.kind`. `CONTROL_SUBTYPES` (`manager/mod.rs:22-34`), `Answer` (`feed.rs:107-125`), and `control()` (`feed.rs:186-213`) are 100% Claude schema. |
| **Transcript formats** | `crates/core/src/extract.rs:943-1556`; `crates/core/src/activity/mod.rs:235-248`; `crates/core/src/stats.rs:195-227`; `crates/core/src/summary.rs:155-285` | `TranscriptFormat` enum (`Claude`, `Agy`, `Codex`); `activity::read_for` has `Agy` and `_ => Claude`; `LoopScan::of` scans for Claude `CronCreate`/`ScheduleWakeup` and Agy `schedule`/`manage_task`; `summary::make` shells out to `claude -p`/`agy -p` with hardcoded model strings. |
| **Watchdog live polling** | `crates/daemon/src/manager/watchdog.rs:146-184` | `match kind` handles `Agy` and `_ =>` (hardcoded Claude transcript, `claude_subagents_dir`, `TranscriptFormat::Claude`). |
| **Cross-node Move** | `crates/daemon/src/moves.rs:34-41, 250-275, 315-417` | `ConvoSource` (`Claude`, `Agy`), `movable_only` checks both `caps.movable` and `matches!(profile.detect.kind, FileGlob \| Agy)`, plus 4 separate `match profile.detect.kind` arms. |
| **Project slash commands** | `crates/core/src/project.rs:514-529` | `scan_claude_context` hardcodes `.claude`, `.agent`, `~/.claude`, `~/.gemini/antigravity-cli`. |
| **UI tool names, copy, catalogs** | `crates/core/src/feed.rs:795-821`; `crates/ui/src/views/feed/{tool,explore,permission,composer,items}.rs`; `crates/ui/src/modal/launch.rs:210-275, 475`; `crates/ui/src/app/term.rs:172-186`; `crates/ui/src/app/launch.rs:6-35`; `crates/ui/src/main.rs:345-372`; `crates/ui/src/app/view.rs:105-106`; `crates/ui/src/app/roles.rs:124-125` | Tool allowlists hardcoded across 5 files; copy says `"Claude asks"` / `"Deny, tell Claude"`; `items.rs:265` always uses `theme::AGENT_CLAUDE`; `app/term.rs:176` checks `== AgentKind::Agy` for clipboard images; `agy_models` & `agy_custom_agents` are top-level fields and **run locally on the UI host** (wrong data for remote fleet nodes!). |

### 2.3 Feature Gap Matrix Across Built-In Agents

| Feature | Claude | Agy | Codex | OpenCode |
|---|---|---|---|---|
| Headless `stream-json` | Full (`control_requests`, permissions, images) | Partial (no `control_requests`, permissions, or images) | Missing (`headless: false`) | Missing (`headless: false`) |
| Hooks / turn detection | Full (`--settings` hooks) | Native OSC 7501 | Partial (`notify` turn-end + OSC 9) | Missing (bell/OSC only) |
| Activity & Summaries | Full | Full | **Broken** (`read_for` falls back to Claude) | Missing (`has_transcript: false`) |
| Watchdog live artifacts | Full | Full | **Broken** (falls into Claude arm) | Missing |
| Fork | Full (`--fork-session` + `--resume-session-at`) | Missing (`fork = ""`) | Missing (`fork = ""`) | Missing (`fork = ""`) |
| Cross-node Move | Full (`ConvoSource::Claude`) | Full (`ConvoSource::Agy`) | Missing (`movable: false`) | Missing (`movable: false`) |

### 2.4 Touchpoint Inventory for Adding a New Agent Client

Adding a new first-class agent (e.g., Gemini CLI, Aider, Cursor CLI, or an ACP/JSON-RPC agent) currently touches **~32 files across all 5 crates**:

- **`crates/core` (14 files):** `agent.rs`, `profiles.rs`, `paths.rs`, `detect/mod.rs` + `detect/<agent>.rs`, `detect/live.rs`, `store.rs`, `activity/mod.rs` + `activity/<agent>.rs`, `extract.rs`, `feed.rs` + `feed/<agent>.rs`, `storage.rs`, `stats.rs`, `summary.rs`, `project.rs`, `pipeline/run.rs` (and `pipeline/next.rs`).
- **`crates/daemon` (7 files):** `hooks.rs`, `manager/spawn.rs`, `manager/reader.rs`, `manager/mod.rs`, `manager/watchdog.rs`, `moves.rs`, `registry.rs`.
- **`crates/protocol` & `crates/cli` (2 files):** `protocol/src/lib.rs` (`is_foreign_session_var`), `cli/src/main.rs` (`hook_fallback`).
- **`crates/ui` (11+ files):** `persist.rs`, `modal/launch.rs`, `theme.rs`, `components/primitives.rs`, `views/inspector/resources.rs`, `app/fleet/state.rs`, `app/palette.rs`, `app/launch.rs` (+ `main.rs`, `app/view.rs`, `app/roles.rs`), `app/term.rs`, `app/term/feed_strategy.rs`, `views/feed/{tool,explore,permission,composer}.rs`.

### 2.5 Target Rust Architecture

Generalize the existing ZST trait-object pattern from `crates/core/src/storage.rs` into a single exhaustive backend facade in `crates/core`:

```rust
pub trait AgentBackend: Sync {
    fn kind(&self) -> AgentKind;
    fn caps(&self) -> &'static AgentCaps;
    fn cli(&self) -> &'static dyn CliAdapter;
    fn store(&self) -> Option<&'static dyn ConversationStore> { None }
    fn transcript(&self) -> Option<&'static dyn TranscriptAdapter> { None }
    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> { None }
    fn hooks(&self) -> Option<&'static dyn HookAdapter> { None }
}

pub fn backend(kind: AgentKind) -> &'static dyn AgentBackend {
    match kind {
        AgentKind::Claude => &CLAUDE_BACKEND,
        AgentKind::Agy => &AGY_BACKEND,
        AgentKind::Codex => &CODEX_BACKEND,
        AgentKind::Opencode => &OPENCODE_BACKEND,
        AgentKind::Generic => &GENERIC_BACKEND,
    }
}
```

Key design decisions:
- **Zero-allocation static dispatch** via exhaustive `match AgentKind` (compile-time exhaustiveness across all crates; eliminate `_ =>` catch-all arms on `AgentKind`). No `dlopen`/WASM plugin complexity unless out-of-tree binary plugins are later required.
- **Explicit `family: Option<AgentKind>` in `Profile` TOML** and resolved `agent_kind` (plus capability flags) on `SessionInfo`, eliminating `from_name` vs `for_profile` drift.
- **Typed sub-state enums**: replace stringly-typed `Marker::kind: String` (`detect/mod.rs:30-37`) with `enum Marker { Claude { .. }, Agy { .. }, Codex { .. }, Sqlite { .. }, None }`, and replace 3 simultaneous `CommandTracker` fields on `FileScan` (`extract.rs:1234-1250`) with `enum FormatScanState { Claude(..), Agy(..), Codex(..) }`.
- **Move `ConvoSource` behind `ConversationStore::move_bundle`** so `daemon/src/moves.rs` knows nothing about agent file layouts.
- **Normalize `ToolKind`** (`Read | Search | Edit | Write | Shell | Subagent | Ask | Plan | Fetch | Other`) inside `HeadlessProtocol::parse_line` so `crates/ui/src/views/feed/*` never matches raw tool names.
- **Replace raw Claude JSON in `protocol`** (`Request::Control`, `Request::AnswerPermission`) with semantic `SessionControl` and `PermissionDecision` enums translated per agent by the daemon.
- **Serve model catalogs and custom agents from the daemon** (`Request::AgentCatalog` or inside `ProjectSnapshot`) and store `HashMap<AgentKind, AgentCatalog>` in UI so remote fleet nodes report their own catalogs.
- **Add missing `AgentCaps` flags**: `headless_images`, `supports_fork_at`, `supports_no_settings`, `supports_sub_roles`, `effort_requires_model`.

### 2.6 Agent-Specific Performance Findings

1. **Double full `~/.codex/sessions` recursive walk per `ProjectSnapshot`** (`crates/core/src/project.rs:530-563` → `crates/core/src/detect/codex.rs:437-467, 531-595`): `project::titles()` and `project::turns()` pass *all* assignments regardless of `a.agent` to *every* profile. Unmatched Claude/Agy IDs keep `wanted` non-empty in Codex, triggering two full recursive directory walks (bypassing `id_path_cache()`) on every snapshot — even for projects with zero Codex sessions.
2. **`agy::probe` full-table scan + JSON decode + `fs::canonicalize()` per row** (`crates/core/src/detect/agy.rs:606-699, 797-817`): every 500 ms during discovery, opens a fresh SQLite connection, scans all rows of `conversation_summaries`, parses `workspace_uris` JSON, and runs `fs::canonicalize()` per non-exact URI. `agy::list_sessions` (`L689`) also reads full `transcript.jsonl` files synchronously on cache miss.
3. **Double JSON parse + per-line `String` allocation on headless stdout** (`crates/daemon/src/manager/reader.rs:169, 230-251`; `crates/core/src/feed.rs:249, 736`): every NDJSON line is parsed twice (once inside `session.log` lock for `Feed::apply`, once outside for `parse_headless_line`). `reader.rs:169` allocates `.into_owned()` even for valid UTF-8, and `feed.rs:736` calls `format!(r#"{{"type":"{SNAPSHOT}""#)` on every chunk instead of a `const &[u8]`.
4. **Full-file re-reads in `Activity` and `LoopScan`** (`crates/core/src/project.rs:835`; `crates/core/src/activity/mod.rs:277`; `crates/core/src/activity/agy.rs:163`; `crates/daemon/src/manager/watchdog.rs:212`; `crates/core/src/stats.rs:195`): neither is incremental, and neither pre-filters lines before `serde_json::from_str::<Value>`.
5. **`Transcript::update` clones full state & re-reads all subagents** (`crates/core/src/extract.rs:943-951, 1699-1715`): deep-clones `Scan` (artifacts + repos cache) and all 3 `CommandTracker`s on every append; re-reads every Claude subagent `.jsonl` from byte 0 on every main-transcript append; Claude `Scan::lines` lacks a fast pre-filter (unlike Codex).
6. **O(N²) reverse scans inside `Feed::apply` / `feed::agy::step`** (`crates/core/src/feed.rs:502, 524, 549, 571`; `crates/core/src/feed/agy.rs:241`): resolving tool results, substeps, permissions, and step updates linearly scans up to 4,000 items. Fix with a `#[serde(skip)]` `HashMap<String, usize>` index adjusted on `keep_last` drain.
7. **Regex recompilation per session & O(N log N) cap sort in `Extractor`** (`crates/core/src/extract.rs:251-277, 365-393`): recompiles built-in `TODO|FIXME` regexes on every session start instead of reusing a `OnceLock`; lacks a fast substring pre-check when only default patterns are active; linearly deduplicates and sorts all 500 artifacts whenever `len > MAX_ARTIFACTS`.
8. **`live_sessions()` parent-chain walk & broad `env(pid)` reads** (`crates/core/src/detect/live.rs:9-113`): `IdCache` nicely caches `(pid, start_time, comm)` → IDs, but `host_of` still walks up to 24 ancestors per matched PID every 2 s, and `session_ids` reads `env(pid)` for every new process on the machine.

---

## 3. Wire Protocol, Frontend-Client Extensibility & Multi-Client Scalability (`protocol`, `core/client`, `daemon/server`, `cli`, `ui`)

### 3.1 Framing & Oversized Payloads (`crates/protocol/src/lib.rs:32-36, 1549-1595`)

- Wire format: `[u32 LE len][u8 flags][payload]` with only bit 0 (`FLAG_BINARY = 0x01`) used. Bits 1–7 are unused (no compression, stream ID, or chunking bit).
- `write_frame` avoids payload copies via `write_vectored`, though `flush()` is redundant on `UnixStream`.
- `read_frame` reads an **unbuffered `UnixStream`** — **2 `read()` syscalls and 1 heap allocation per frame**, even for 1-byte keystrokes.
- `MAX_FRAME = 4 MiB` (`lib.rs:36`) has no graceful overflow handling: `serve_with_timeout` drops the connection silently on `FrameError::TooLarge`. High-risk responses:
  - `GitFileDiff` (`crates/daemon/src/fs.rs:956-983`): caps `unified` at 128 KiB, **but `lines: Vec<GitLineChange>` is completely uncapped** (150k modified lines ≈ 5.4 MiB).
  - `FindFiles` (`fs.rs:394`): up to 20,000 paths (can exceed 4 MiB with long paths).
  - `ListFiles` (`lib.rs:1663`, `fs.rs:107`): up to 2,000 `FileEntry` structs (300–500 B each).
  - `GitRepoStatus` (`fs.rs:994`): up to 10,000 absolute paths.
  - `ProjectSnapshot` (`crates/core/src/project.rs:64-110`): grows with assignments, artifacts, runs, pipelines, summaries, commands.

### 3.2 Handshake, Capabilities & Schema

- `PROTO_VERSION: u16 = 2` closes on any mismatch; no minor version or feature negotiation.
- `HelloAck::caps` (`lib.rs:53-98`) covers only **8 capabilities** (`assignments`, `linear`, `hook`, `read_file`, `write_file`, `move_read_packed`, `pr_viewer`, `pr_actions`) out of **74 `Request` variants**; all other features fall back to string-matching `d.message.contains("unknown variant")` (`is_unknown_request`, `lib.rs:1505-1508`). `cap::PR_VIEWER` also omits `GithubPrImageDiff` in its doc comment.
- `Connection::handshake` (`client.rs:229`) hardcodes `client: format!("cli/{}", crate::VERSION)` for all callers (including Desktop UI); the daemon ignores `hello.client` and `Hello::auth`, and `ERR_DENIED` (`lib.rs:1483`) is never emitted.
- `Request::Attach` reply (`server.rs:242-248`) leaves `resp.id = 0` instead of echoing `req_id`.
- `Response::data: Option<serde_json::Value>` (`lib.rs:1357-1367`) breaks standalone schema discovery for non-Rust clients (Web/TS/Python SDKs), because many response structs live in `protoagent-core`.

### 3.3 Quadruple Serde / DOM Overhead

1. **Client send** (`crates/protocol/src/client.rs:248-255`): `Request` → `serde_json::Value` → `Vec<u8>`.
2. **Server receive** (`lib.rs:1609-1613`): `WireRequest` uses `#[serde(flatten)]`, forcing `serde_json` to buffer into `serde::__private::de::Content` before deserializing `Request`.
3. **Server reply** (`crates/daemon/src/server.rs:344-350`): `json_ok` converts `T` → `serde_json::Value` with **`.unwrap_or_default()`** (silently turning serialization errors into `ok: true, data: null`!), then `write_json` serializes `Value` → `Vec<u8>`.
4. **Client receive** (`client.rs:257-292`): `Vec<u8>` → `serde_json::Value` → `T`.
- Amplified for `WriteFile` (2.7 MiB base64), `MoveWrite` / `Request::Input` (JSON integer arrays ≈ 3.5–4× overhead; `MoveReadPacked`/`MoveWritePacked` fixed this for moves using deflate+base64).
- `Connection::read_file` (`client.rs:422-437`) loops until `bytes.is_empty()` instead of `offset >= chunk.size`, adding an unnecessary trailing empty-chunk RTT.

### 3.4 Multi-Client Attach Semantics

- **Good**: passive `AttachEvent::Size` adoption prevents infinite resize loops; `Session::asks` (`registry.rs:95`) + `Manager::answer_permission` (`manager/mod.rs:348-370`) enforce atomic at-most-once permission resolution across clients (though sibling clients get no explicit "permission resolved" event).
- **Missing / broken**:
  1. **No `AttachMode`** (`Interactive` / `ReadOnly` / `Follow` / `Exclusive`). Every client can write and resize.
  2. **No initial `AttachEvent::Size`** before `TailEnd` (`server.rs:399-423`): observers do not know what dimensions the snapshot was rendered at.
  3. **Non-atomic `Session::resize`** (`registry.rs:212-220`): releases `screen.lock()` before taking `child.lock()`, running `TIOCSWINSZ`, and broadcasting `HubEvent::Size` — concurrent resizes can interleave in different orders and permanently desynchronize daemon `Screen`, kernel PTY, and clients.
  4. **Attach/reconnect hijacks geometry**: UI (`termworker.rs:334`) and CLI (`cli/src/main.rs:948, 1069`) send `send_resize` unconditionally on attach/reconnect; `TermShared::fit` (`shared.rs:195-212`) sets `pending_pty` even when unfocused.
  5. **Disruptive `TailEnd` SIGWINCH ping-pong** (`crates/ui/src/app/term.rs:235-256`): every `TailEnd` spawns a task that holds a pooled connection for `120 ms` while sending `Resize(c, r-1)` → sleep → `Resize(c, r)` (workaround for `alacritty_terminal` not exposing DECSTBM, `screen.rs:175`). Fires on every reconnect, disturbs all other clients, and even hits headless sessions.
  6. **Input interleaving**: `PtyChild::write` serializes per `write_all`, so concurrent multi-chunk writes/pastes from two clients can interleave mid-escape or mid-UTF-8/NDJSON line.
  7. **Watch heartbeat wastes bandwidth**: `watch_stream` (`server.rs:355-372`) resends the entire serialized `SessionsUpdate` every 5 s solely to detect dead clients via `EPIPE`.

### 3.5 Remote Fleet / SSH Tunnel Scaling (`core/src/client/tunnel.rs`, `nodes.rs`, `ui/src/daemon.rs`)

- **Health-check handshake churn**: every `5 s` (`HEALTH_TICKS = 25 * 200ms`, `tunnel.rs:44, 356-364, 426-435`), every tunnel supervisor (and every process in `follow_shared`) opens a brand-new SSH channel + daemon `conn` thread + `Hello`/`HelloAck` handshake, despite the UI already holding a live `Watch` stream with 5 s heartbeats.
- **Double SSH handshake on reconnect**: runs `ssh -- <host> ... protoagent node-info` (`nodes.rs:241-244`) before spawning `ssh -N`. `nodes::upload` (`nodes.rs:212-238`) and `Daemon::restart` (`ui/src/daemon.rs:215-235`) also spawn standalone `ssh` processes outside the tunnel.
- **Blocking shutdown**: `drop_tunnels()` (`ui/src/daemon.rs:76-80`) sequentially calls `Tunnel::drop` → `t.join()`, which can stall 10–50 s with 5 remote nodes.
- **Chatty 2 s `Tick` amplification per remote node**:
  - `fleet::poll` (`app/fleet.rs:112-128`): 2 sequential RPCs (`Health`, `Machine`) to *every* connected remote node every 2 s even when `Screen::Node` is closed (unlike `local`).
  - `gh_poll_node` + `linear_poll_node` (`app/gh.rs:177-249`): sends full `urls` and `heads` lists every 2 s even for offline nodes (does not check `self.node_live(node)`).
  - `reload_due()` (`app/daemon.rs:151-158`): if *any single* reachable node runs an old daemon without `projects_gen`, it reloads *all* nodes every 2 s.
  - Files tab (`app/daemon.rs:193-201`): sends `GitRepoStatus` + `StatFile` every 2 s.
- **Connection pool saturation & missing RPC timeouts**: `POOL_MAX_PER_NODE = 4` (`ui/src/daemon.rs:20`) overflows during concurrent tick tasks (causing unpooled SSH channel churn), and `Connection::connect_to_within` clears `read_timeout`/`write_timeout` after `HelloAck` (`client.rs:219-245`), so one hung remote call pins UI tasks (`busy = true`) forever.

### 3.6 Direction for Transport Decoupling & Protocol v3

- Introduce a `Transport` abstraction (Unix / TCP+TLS / WebSocket) and move daemon socket I/O to a non-blocking event loop (`mio` or `tokio` strictly for sockets, keeping `core` sync and `waitpid(-1)` reaper isolated), running heavy `fs`/`git` work on a bounded blocking pool with disconnect cancellation.
- Add **connection multiplexing** (`stream_id: u32` + `FLAG_COMPRESSED` + `FLAG_FINAL` in the frame header) so one persistent channel per node/SSH tunnel carries concurrent RPCs, delta `Watch` streams (including `Health`/`Machine`/`Github` revisions), and multiple `Attach` streams.
- Split the 74-variant `Request` enum into namespaced domains (`session.*`, `project.*`, `fs.*`, `git.*`, `integration.*`, `pipeline.*`, `move.*`) with typed response structs in `protoagent-protocol`.
- Enforce real auth/ACL (`Hello::auth` + `ERR_DENIED`) before exposing any non-Unix-socket transport.

---

## 4. Daemon Scalability, Concurrency, Locking, I/O & Performance (`daemon`, `core`, `sys`)

### 4.1 Thread Inventory & Scaling Matrix

- **Fixed / lazy daemon threads (6 at boot, up to 13 active):** `main` accept loop, `reaper` (process-wide `Once`), `watchdog`, signal handler, `pipeline-watch`, `engine`, lazy `registry-persist`, lazy `summarizer`, `engine-step-{0..3}`, `engine-clean-{0..1}`.
- **Per running session:** `out-<name>` (1), `stderr-<pid>` (1, headless only), transient `discover-<name>` (1, up to 600 s for non-preassigned profiles/forks).
- **Per client connection:** `conn` (capped at `MAX_CONNS = 512`), plus `in-<name>` (1 per active attach, **not counted in `MAX_CONNS`** → up to **1,024** client threads).
- **Bursts:** `reaper` (`watchdog.rs:61`) spawns 1 detached thread per exiting leader just to `sleep(1s); child.kill()`; `halt(true)` and signal shutdown (`manager/mod.rs:321`, `server.rs:101`) spawn 1 thread per running session in `std::thread::scope`.

| Metric (N running sessions, C attached clients) | N=10, C=5 | N=50, C=20 | N=200, C=50 | N=500, C=100 |
|---|---|---|---|---|
| **Threads** (PTY / Headless) | 28–38 | 103–153 | 313–513 | **713–1,213** (+500 on halt/shutdown) |
| **Virtual stack memory** (8 MiB/thread Linux default) | 0.2–0.3 GiB | 0.8–1.2 GiB | 2.5–4.1 GiB | **5.7–9.7 GiB** |
| **FDs (live only)** (4 PTY / 5 headless + 3/attach) | 55–65 | 260–310 | **950–1,150** (hits Linux `1024`) | **2,300–2,800** (+1 leaked FD/stopped) |
| **`Screen` grid RSS** (PTY, 1000-line history) | 30–70 MiB | 150–350 MiB | **0.6–1.4 GiB** | **1.5–3.5 GiB** (retained after stop) |
| **Watchdog 1 s `/proc` + cgroup opens** | ~130/s | ~650/s | ~2,600/s | **~6,500/s** |
| **Watchdog 60 s `dir_size(worktree)` stall** | 0.5–5 s | 5–50 s | **Minutes** | **Catastrophic freeze** |
| **Halt / shutdown `/proc` scans** (`session_members`) | 10–20 | 50–100 | 200–400 concurrent | **500–1,000 concurrent** |

On macOS (`RLIMIT_NOFILE = 256`), `EMFILE` hits at **~40–50 running sessions** (or ~200 historical stopped sessions due to leaked `RotatingLog::file`), triggering `.expect()` panics at `server.rs:185, 554`.

### 4.2 Lock Architecture & Contention Inventory

| Lock | Location | Type / Rank | Key Contention / Blocking Issues |
|---|---|---|---|
| `Manager::spawn_lock` | `manager/mod.rs:45` | `Ranked<Mutex, SPAWN(1)>` | Held across disk TOML/JSON reads, `session_exists`, **`live_sessions()` full process scan (`spawn.rs:47`)**, SQLite `snapshot()`, fork/exec, `child.write(first_input)`, and `persist_now()` (`fsync`). `resume_on_start` does N sequential `persist_now()` = O(N²). |
| `Registry::sessions` | `registry.rs:417` | `Ranked<Mutex, SESSIONS(3)>` | Plain `Mutex` despite ~99% reads; no `pid -> Arc<Session>` index (reaper scans all sessions locking `child`). |
| `Manager::watch_cache` | `manager/mod.rs:55` | Unranked `Mutex` | Held across `self.list()` + full `serde_json::to_vec` of all N `SessionInfo`s. |
| `Session::log` | `registry.rs:41` | `Ranked<Mutex, LOG(7)>` | Hot path on every 8 KiB read (unbuffered write + sync rotation + `Screen::feed` / `Feed::apply` + `hub.broadcast_output`). Stalled by `feed_snapshot` (**up to 256 MiB** read + parse + clone + JSON serialize under lock), `HEADLESS_TAIL` (16 MiB), `screen_locked` (512 KiB), `scan_history` (16 MiB), `exec_write_feedback` (256 KiB). |
| `Session::child` | `registry.rs:51` | `Ranked<Mutex, CHILD(6)>` | Held across blocking `child.write(OSC7501_REPLY)` at `reader.rs:312-316`. |
| `Manager::assign_lock` | `manager/mod.rs:48` | Unranked `Mutex<HashSet>` | Global across all projects; held across `store.save()` (`fsync`) and repeated `store.list()` calls inside `name_taken()`. Also calls `reg.projects_changed()` → `SIGNAL` while held (`spawn.rs:249`, `reader.rs:274`, `manager/mod.rs:479`), contradicting `Registry`'s leaf doc comment (`registry.rs:394`). |
| `protoagent_sys::OWN` | `crates/sys/src/lib.rs:64` | Unranked `Mutex<BTreeSet>` | Held across `cmd.spawn()` (`fork`+`exec`), serializing all short-lived child spawns daemon-wide and contending with `reaper`. |
| `Manager::github` / `linear` | `manager/mod.rs:50-51` | Unranked `Mutex` | Holds lock during `load_cache`/`save_cache` (`fsync`) and `project_key` disk reads; `busy` lacks RAII `Drop` guard. |
| `detect::live::scan_live` `CACHE` | `core/src/detect/live.rs:27` | Unranked `Mutex` | Held across full OS process-table scan; concurrent misses serialize without coalescing. |
| `pipeline::run::list` `CACHE` | `core/src/pipeline/run.rs:241` | Unranked `Mutex` | Held across `read_dir`, `metadata`, `read_to_string`, and JSON parse; never evicts deleted projects. |
| `roles::WRITE` | `core/src/roles.rs:58` | Unranked `Mutex<()>` | Global across all projects; held across `load` + `atomic_write` (`fsync`). |

### 4.3 PTY & Headless Hot Path

- **Unbuffered `write(2)` per chunk** (`crates/daemon/src/log.rs:81`): `RotatingLog::file` lacks `BufWriter`. `rotate()` (`log.rs:88-111`) runs synchronously under `session.log` and writes `.log.dropped` non-atomically (a crash mid-write truncates it to 0, moving cursors backwards).
- **Double NDJSON parse & unshrunk 64 MiB buffers** (`reader.rs:146, 173, 251`; `feed.rs:736`): `HeadlessStreamScanner::buf` and `feed::Stream::line` call `.clear()` without shrinking after large lines; `session.feed` remains `Some` and keeps parsing under `session.log` forever even when `hub.subscribers() == 0`.
- **`Turn::apply` allocates two `SessionInfo::default()` structs per event** (`crates/daemon/src/turn.rs:84-93`) — fired 50–100×/s on headless `stream_event` deltas.
- **`Screen` overhead** (`crates/daemon/src/screen.rs:111-162, 168-259`): `styled_tail` calls `trailing(l)` twice per row; `snapshot()` starts with `String::from("\x1b[0m")` without `with_capacity`; `Screen::new(80, 24)` is allocated even for headless/stopped sessions and never released on stop.
- **Zero-byte Hub events** (`hub.rs:76`): `Size` and `Status` bypass `LAG_LIMIT` on the unbounded channel.

### 4.4 Storage, Snapshots & Subprocesses

- **Orphaned `.stats.json.tmp.*` root cause**: 12 leftover files were verified on disk in `.protoagent/assignments/` (3 empty, 9 holding valid unrenamed JSON, grouped by daemon PID/seq). Caused by `c.set_done()` firing before `stats::append_run()` (`reader.rs:348-367`) while signal shutdown immediately executes `std::process::exit(0)` (`server.rs:101-110`). `paths::atomic_write` (`paths.rs:150-169`) also leaves `.tmp.*` on errors and calls `fsync` even on derived caches.
- **`Request::Project` I/O storm** (`crates/core/src/project.rs:248-353`, `dispatch.rs:206-210`):
  - `summarize: true` runs `summary_jobs()` and `snapshot()`, reading project/assignments/profiles twice.
  - `collect_storage()` is uncached in `snapshot()` (unlike `summaries()`'s 30 s `cached_client_storage_bytes`).
  - `titles()` and `turns()` fan out across all profiles (causing double `~/.codex/sessions` walks).
  - `store.list()` (`store.rs:268`) sorts in O(A²) via `order.iter().position(...)`.
  - `collect_extras`, `data_bytes` (10 stats/assignment), `summaries`, `step_results` (256 KiB tail seek/parse per step log), `profiles::load_all`, `roles::load`, `pipeline::list`, and `scan_claude_context` are all uncached per snapshot.
- **`fs.rs` & `moves.rs` inefficiencies**:
  - 9 `Command::new("git")` calls in `fs.rs` bypass `spawn_own`.
  - `fs.rs:git_file_diff` spawns 4 sequential `git` processes per file; `git_diff.rs:local_pr_file_diff` spawns 3 (`cat-file -e` ×2 + `diff`).
  - `fs.rs:find_files` (`:415`) stats up to 20,000 files; `fs.rs:list_files` (`:111`) calls `to_lowercase()` inside `sort_by`; `fs.rs:glob_match_single` (`:559-580`) allocates a DP `Vec<Vec<bool>>` per file per glob.
  - `moves.rs:move_write` (`:163-167`) recursively walks the entire move package directory on every chunk.

### 4.5 Background Subsystems & `crates/sys`

- **Single-threaded `watchdog`** (`watchdog.rs:76-286`):
  - 60 s `dir_size(&worktree)` walks `target/` / `node_modules/` inline, stalling the loop and inflating `cpu_pct = Δcpu_ms / 10` (hardcoded 1 s tick).
  - `cached_scope` (`watchdog.rs:301-314`) caches only `Some`, re-reading `/proc` every second for non-cgroup sessions.
  - `artifacts_changed` (`watchdog.rs:336-349`) calls `serde_json::to_string(&arts)` every 2 s per session just to hash it.
  - `sub_agy_jobs` opens SQLite `conversation_summaries.db` fresh every 2 s per running Agy session.
  - `exits.clear()` (`watchdog.rs:197-199`) clears the entire map at `> 4096` entries, risking dropping an exit code a reader is waiting on.
- **`reaper`** (`watchdog.rs:15-69`): `static REGISTRIES` never removes dropped registries; `ECHILD` sleeps 500 ms; spawns one detached thread per exiting leader.
- **`pipelines`** (`pipelines/mod.rs:242`, `engine.rs:110, 119-142, 374, 399-428`): wakes and ticks on every `Registry::changes` bump (not just 1 s timer); `exec_write_feedback` reads 256 KiB under `session.log` and `fsync`s inline on the Engine thread; `recover()` calls `assignment_open` synchronously; cleanup overflow spawns unbounded detached threads.
- **`summarizer`** (`summarizer.rs:25`): `State::failed` never evicts deleted sessions.
- **`github/query.rs:212` & `poller.rs:146`**: O(K²) `Vec::contains` deduplication.
- **`crates/sys`**: double `/proc/<pid>/stat` / `bsd_info` reads in `stats::usage_by_session` (`stats.rs:76-88`); double `sysctl(KERN_PROCARGS2)` on macOS in `live.rs:64, 88`; `parse_stat` (`linux.rs:70`) allocates `Vec<&str>` per process; `spawn_detached` (`sys/lib.rs:173`) spawns a thread per desktop helper; `hooks.rs` parses hook JSON twice (`session_id` then `parse`).
- **Minor `unsafe` hardening**: `linux.rs:58` (`1000 / sysconf(_SC_CLK_TCK)` yields 0 if `> 1000`), `linux.rs:79` (signed `i64` cast & unchecked multiply), `sys/lib.rs:139` (unchecked `f_blocks * frsize`), `macos.rs:279` (`host_stats<T>` unconstrained `mem::zeroed()`).

### 4.6 Unbounded Daemon/Core Memory & Caches

`RotatingLog::file` FD leak, stopped `Session::screen` (~7 MiB each), unattached `Session::feed`, unshrunk 64 MiB `HeadlessStreamScanner::buf` / `feed::Stream::line`, `Summarizer::state.failed`, `pipeline::run::list` `CACHE`, `watchdog::REGISTRIES`, and global caches in `project.rs`, `claude.rs`, `codex.rs` (only evict idle > 1 h on new inserts, no entry/byte cap).

---

## 5. UI Scalability, Memory & GPU Rendering Performance (`crates/ui`)

### 5.1 Per-Frame O(S²) / O(P²) Hot Paths

- **`ProjectState::info_of` linear scan called O(S) times per frame → O(S²)** (`crates/ui/src/data.rs:163-165`): `needs_me` runs 3 times per frame (`views/header.rs:155`, `views/rail.rs:236` per project, `views/home.rs:29`); `views/home.rs:217-226, 267-278` scans `dot_status`/`info_of` 5× per assignment. At 150 sessions / 50 projects, that is ~1,500–2,000 linear scans (~250k+ string comparisons) per frame.
- **`App::rail_cards()`, `rail_order()`, `ordered()`** (`main.rs:473-479`, `data.rs:514-537`): up to 3 full sorts per frame using `.position(...)` inside sort comparators (O(P² + S²)).
- **`open_group()`** (`views/rail.rs:442-451`): walks all OS windows/panes and allocates `all_panes()` for every rail row and folded-project mark.
- **Per-frame `SessionView` / `PrView` cloning** (`views/adapt.rs:26-66, 128-174`) and `own_pr` → `session_prs` → `pr_class` O(A × P) rescanning (`app/gh.rs:124-151`).
- **`view_bench.rs` gap** (`crates/ui/src/main_tests/view_bench.rs`): benchmarks only 1 project with empty `daemon_status`, empty `gh.cache`, no `Feed`, no diffs, no fleet, and no auxiliary windows.

### 5.2 Headless Feed (`views/feed/`): Severe Per-Frame Cost

- **`syntect` runs every frame for every visible code block and diff** (`views/feed/markdown.rs:254-272`, `views/feed/diff.rs:250-255`, `components/markdown/highlight.rs:88-122`): `FeedBuf::md` caches only unhighlighted AST; `code_spans(lang, line)` instantiates a fresh **`HighlightLines::new()` per single line** of every diff (also losing cross-line syntax state).
- **`imara-diff` Histogram + `copy_text` computed even for collapsed cards** (`views/feed/tool.rs:29-55`, `views/feed/diff.rs:28-38, 179-243`), and `mark_word_diffs` is called twice redundantly (`diff.rs:84` and `diff.rs:36`).
- **`feed.partial` re-parses and re-highlights on every redraw** (`views/feed/mod.rs:108-109`, up to 120 Hz with `FRAME = 8ms` + `no_vsync`).
- **`feed.lock()` held across the entire widget-tree build** (`views/feed/mod.rs:105-171`), blocking `termworker` from appending NDJSON chunks.
- **Synchronous `Path::is_file()` syscall inside `view()`** (`views/feed/tool.rs:133-135`) + uncached `image::Handle::from_path` (`tool.rs:191`) per frame.
- **Other per-frame allocations**: `app.composer_defaults(a)` (`views/terminal.rs:747-750`, rebuilds cartesian product of models × efforts), `draft_editor.text()` (`composer.rs:667`, `permission.rs:197`), `raw.to_string()` / `result.to_string()` closures (`views/feed/mod.rs:256`, `tool.rs:229`), uncached `permission.rs:89-99` markdown/diff parsing.
- **Unbounded `FeedBuf::md` & `items`**: `FeedBuf::md` never evicts indices `< all.len() - DRAWN (200)`.

### 5.3 Huge Diffs & Large Markdown Documents

- **Files Editor Diff Overlay lacks virtualization & precomputed spans** (`views/files_editor/body.rs:455-466`): unlike PR Viewer (`PrecomputedDiff` + viewport windowing), renders all rows and invokes `syntect` per line every frame.
- **Markdown Split Preview parses synchronously on UI thread on every `CodeMsg`** (including cursor moves and clicks, allocating `content()` twice!) with no debounce (`app/files/editor/edit.rs:173-239`, `editor.rs:265-282`).
- **`view_markdown`** (`components/markdown/render.rs:15-55`): renders all blocks into a single unvirtualized `Column`; `scroll_fraction_for_line` (`components/markdown.rs:208-246`) allocates `cum_y: Vec<f32>` on every scroll event.
- **PR Viewer**: properly virtualizes diffs, though `PrecomputedDiff::new` (`components/diff.rs:64-95`) still constructs `HighlightLines::new()` per line and `views/pr_viewer/files.rs:36-74` counts unresolved threads in O(F × T) per frame.

### 5.4 Multi-Window & GPU Terminal (`termworker.rs`, `termw/*`)

- **Critical multi-window bug**: `sync_visible` (`main.rs:552-565`) and `DaemonMsg::Tick` (`app/daemon.rs:189`) gate `ws.shown()` on `Win::Main`'s `self.screen == Screen::Terminal`, halting redraws and LSP/Files polling in auxiliary OS windows when main switches screens.
- **Mixed-DPI GPU atlas thrashing** (`termw/gpu/atlas.rs:64-73`, `encode.rs:141`): a single `Atlas` is shared across OS windows; two monitors with different scale factors (`1.0×` vs `2.0×`) clear and re-rasterize every glyph (double `±embolden` swash pass!) on *every frame*.
- **Background tab cross-parsing** (`termw/shared.rs:451-453`, `workspace.rs:124`): restored background tabs keep `feed_view == None` until first rendered, so PTY output runs through `FeedBuf` JSON parsing and headless NDJSON runs through VT100 `alacritty_terminal`.
- **1 thread + 1 socket + 1 `Term` per open tab** (including hidden tabs); `Worker::running()` (`termworker.rs:537-547`) bypasses the pool and fetches full `list()` every 30 s per exited tab.
- **Minor hot-path waste**: `is_software_backend()` calls `std::env::var("ICED_BACKEND")` on every draw (`termw/widget.rs:384-409`); `tab_strip()` text-width cache (`components/text.rs:58-114`) clears completely at 4096 entries (thrashing on resize drags); `encode.rs:60-124` allocates fresh `Vec<u8>`s on dirty frames; `REDRAW` clears on unrelated mouse/modifier events (`main.rs:501`); `Fleet::sync()` (`fs::metadata`), `App::save_ui()` (`fsync`), and `agy_custom_agents()` run synchronously on the UI thread.

### 5.5 UI Memory & Process Leaks

- **`LspHub` server leak & 2 s latency** (`app/files/lsp.rs:63-169`, `app/daemon.rs:195`): LSP child processes never stop on tab close or app exit/restart; async LSP replies sit unread for up to 2 s waiting for `DaemonMsg::Tick`.
- **Unbounded maps**: `App::states` (never evicted, even on `NavMsg::Forget`), `App::activity` (never cleaned on close/delete/node removal), `App::favicons` (RGBA `image::Handle`s), `NodeView::gh.cache` / `linear.entries` / `gh.remotes`, `PrViewerUi::open` (leaked on `PaneMsg::CloseOthers` / `CloseGroup` at `app/panes.rs:124-135, 206-208`), and unbounded `PrTabState::diffs` / `job_logs`.

---

## 6. Prioritized Remediation Roadmap

### P0 — Stability, Leaks, Active Bugs & Immediate Wins
1. **Daemon connection/FD/crash fixes:** unsubscribe `sub_id` on `spawn_input` EOF (`server.rs:484-541`); add post-handshake write timeouts and immediate lag drop; return `too_large` error frame instead of dropping on `MAX_FRAME` and cap `GitFileDiff::lines`; replace `.expect()` in `server.rs:185, 554, 577` with graceful errors; close `RotatingLog::file` in `Session::finalize()`; move `stats::append_run()` before `c.set_done()` and clean `.tmp.*` on error in `paths::atomic_write`; route all 9 `git` calls in `fs.rs` through `protoagent_sys::output`; drop `session.child` lock before `child.write(OSC7501_REPLY)`; add RAII `Drop` guards for `busy` in `github/poller.rs` and `linear.rs`; cap `stderr`/`echo` buffers and remove `<name>.stderr` in `Manager::delete`.
2. **Agent & CLI bugfixes:** fix Codex branches in `watchdog.rs`, `activity::read_for`, `project::transcript_path_for`; add `CODEX_THREAD_ID` to `is_foreign_session_var`; fix `exec_input` for headless retries; add `queue_echo` to `Manager::session_write`; restore `headless` in `load_persisted`; fix `protoagent log` (`cli/src/main.rs:993`) and `cli::hook_fallback`; consume `self` in `Connection::attach_with`.
3. **Immediate perf wins:** group `project::titles()`/`turns()` by agent profile (eliminates double `~/.codex/sessions` walk); cache `collect_storage()` in `project::snapshot()`; index `NodeView::sessions` in a `HashMap` and compute `rail_cards()`/`needs_me()` once per frame; fix `sync_visible` and `Tick` for auxiliary OS windows; cache `syntect` & `PrecomputedDiff` in `FeedBuf` (skip collapsed cards, remove `Path::is_file()` from `view()`); switch Files Diff Overlay to `PrecomputedDiff` + virtualization; debounce `MdDoc::parse` off the UI thread on content-mutating events only.

### P1 — Per-Agent Extensibility & Scaling to 200+ Sessions / Fleet
1. **Unified agent architecture:** add `Profile::family: Option<AgentKind>` and expose resolved `agent_kind` on `SessionInfo`; consolidate per-agent code behind static `&'static dyn AgentBackend` sub-traits (`CliAdapter`, `ConversationStore` + `MoveBundle`, `TranscriptAdapter`, `HeadlessProtocol`, `HookAdapter`) with zero `_ =>` catch-alls; type `Marker` and `FormatScanState` as enums; normalize `ToolKind` in `core::feed`; replace raw Claude JSON in `Request::Control` / `AnswerPermission` with semantic protocol enums; serve `AgentCatalog` from the daemon.
2. **Daemon hot path & background loops:** build `feed_snapshot` and read `RotatingLog` tails outside `session.log.lock()`; buffer `RotatingLog` writes and make `.log.dropped` atomic; unify headless JSON parsing to a single pass and shrink > 256 KiB line buffers; release stopped `Screen` and unattached `Feed`; split `watchdog` fast 1 s metrics (using real `elapsed` for `cpu_pct`) from slow `dir_size` / incremental `LoopScan` / `Activity` jobs; cache negative `own_scope` and hash `Artifact` without JSON serialization; convert `Registry::sessions` to `RwLock` + `pid` index; scope `assign_lock` per project; eliminate `serde_json::Value` double-serde on RPCs.
3. **UI, LSP & Fleet polish:** stop idle LSP servers on last-tab close and exit/restart; pump `LspEvent` via async subscription instead of 2 s `Tick`; key GPU `Atlas` by quantized scale factor (fix mixed-DPI thrashing); cache `is_software_backend()` in `OnceLock`; cap/evict `states`, `activity`, `favicons`, `gh.cache`, `linear.entries`, and clean `pr_viewer.open` on `CloseOthers`/`CloseGroup`; gate `fleet::poll` on `Screen::Node`, scope `reload_due` per node, skip offline nodes in `gh_poll_node`, add `AttachMode` + initial `AttachEvent::Size`, and remove the 120 ms `TailEnd` SIGWINCH ping-pong for passive/headless attaches.

### P2 — Long-Term Scaling (500+ Sessions, Web/IDE/SDK Frontends, WAN Fleet)
1. **Protocol v3**: multiplexed `stream_id: u32`, compression flag, typed response structs in `protoagent-protocol`, pluggable `Transport` (Unix / TCP+TLS / WebSocket), and real auth/ACL (`Hello::auth` + `ERR_DENIED`).
2. **Non-blocking daemon network I/O**: move socket serving onto `mio`/`tokio` (keeping `core` synchronous and `waitpid(-1)` isolated) with cancellable `fs`/`git` worker pools; replace per-exit `thread::spawn` in `reaper` with a single delayed-kill timer queue and batch `session_members` into one `/proc` pass on `halt`/shutdown.
3. **Delta `Watch` streams**: push incremental session deltas plus `Health`/`Machine`/`Github` revisions over the existing Watch stream instead of 2 s polling per remote node.

### Verification Criteria
- Daemon stability/isolation: `./scripts/ci.sh` (includes `fmt`, `clippy -D warnings`, workspace tests, build without `sqlite`, and `crates/daemon/tests/inv_*.rs`).
- Regression tests for each fixed bug (idle-attach unsubscribe, `MAX_FRAME` error response, `stats.json` flush on `SIGTERM`, `fs.rs` git under subreaper, Codex `activity`/`watchdog`, `protoagent log`, multi-window `sync_visible`).
- Performance baselines: expand `crates/ui/src/main_tests/view_bench.rs` to cover multi-project rails, populated `daemon_status`, PR caches, headless `Feed` items, and diffs; verify no mixed-DPI atlas clears or leftover `.stats.json.tmp.*` files.
