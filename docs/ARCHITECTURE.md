# protoagent Development Rules

Summary of mandatory rules. Sources — `PLAN.md` §2, §4, §4.5, §5 and component docs;
if there is a discrepancy, the component doc is authoritative and this file must be updated.
Map of code and docs — [`INDEX.md`](INDEX.md).

## 1. Process and Crate Boundaries

1. **Daemon + thin clients.** Session lifecycle, PTY, assignment files, pipeline engine,
   GitHub polling — only in the daemon. UI and CLI are views over a socket; they can be killed at any time.
2. **One writer per file.** Assignment files are written only by the daemon (`assignments.rs`, under
   `Manager::assign_lock`); `run.json` — only by the `engine` thread. Clients send requests and do not read
   assignment files directly.
3. **All OS-specific code — in `crates/sys`.** `#[cfg(target_os)]` outside `sys` is forbidden (exceptions —
   minor UI items listed in `components/macos.md`). What macOS does not support degrades explicitly and
   in a documented way, never silently.
4. **`core` is a synchronous library without tokio**: runs in the daemon, CLI, and UI, and is tested synchronously.
   Pure logic is separated from IO (e.g., `pipeline/next.rs`: no IO and no clock).
5. **Narrow `tokio` network-edge rule in the daemon.** `tokio` is permitted only in `crates/ui` and
   narrowly at the `crates/daemon` network/transport edge (`server/`) with features excluding `process`,
   `signal`, `fs`, and `full` (enforced per-package by `ARCH-02` in `scripts/arch-check.sh`).
   `crates/{sys,protocol,core,cli}` remain strictly zero-`tokio`. `tokio::process` conflicts with the
   dedicated `waitpid(-1)` subreaper thread, `tokio::signal` conflicts with the dedicated `signal-hook`
   thread, and blocking disk/git/SQLite/PTY work stays on dedicated `std::thread` pools and
   `worker_pool.rs` (not Tokio workers). `[workspace.lints.clippy]` sets `await_holding_lock = "deny"`
   and `await_holding_invalid_type = "deny"`, paired with `crates/daemon/clippy.toml`
   (`await-holding-invalid-types` for
   `protoagent_daemon::lock_order::{RankedGuard, RankedReadGuard, RankedWriteGuard}` and
   `protoagent_daemon::registry::ScreenGuard`), so neither `std::sync` nor
   `lock_order::Ranked`/`RankedRwLock` guards (nor `ScreenGuard`) can be held across `.await`.
6. **UI talks to the daemon only via `crates/ui/src/daemon.rs`** (`Daemon::for_node`); to the daemon
   client — via `core::client`.
7. **Zero HTML** in the product. HTML is only for mockups in `docs/ui/mockup/`.

## 2. Data and Protocol

1. **Project directory is the source of truth** (`<project>/.protoagent/`); there is no global assignment
   index.
2. **v1 formats are frozen** (`PLAN.md` §5): never remove or rename fields; additions must be
   optional fields with serde defaults. No migrations.
3. **Protocol v2**: frame `[u32 LE len][u8 flags][payload]`. Transport may change, wire format does not.
   Changes are backwards-compatible additions; a new request is an `enum Request` variant + description in
   `components/protocol.md`.
4. **Idempotent resume**: opening an assignment always results in "running with the same agent
   session id". `ensure` restarts without losing the log.

## 3. Isolation and Resilience (`PLAN.md` §4.5)

1. Failure of one session affects neither other sessions, nor the daemon, nor the UI.
2. **No unbounded queues.** Ring buffer per session, log rotation, subscriber queue
   bounded by volume; the producer never waits, and a lagging client receives `gap` and re-reads the tail.
   An `unbounded()` channel is allowed only if its volume is bounded otherwise — by a byte counter
   (`hub.rs`, `LAG_LIMIT`) or because the producer is user actions (terminal commands in the UI).
3. **Zero zombies.** The daemon is a subreaper with a single reaper thread; no "spawn and forget".
   Short-lived children (git, gh, etc.) go through `protoagent_sys::OwnCommand` (`spawn_own` /
   `output`), and session/terminal children go through
   `protoagent_sys::sandbox::SandboxedCommand::to_command`. `crates/daemon/clippy.toml`
   (`disallowed-methods`) mechanically forbids raw `std::process::Command::{new, output, status}`
   in `protoagent-daemon` so nothing races the `waitpid(-1)` reaper. Stop: SIGTERM to group →
   timeout → SIGKILL → wait.
4. **Crash-only.** State on disk, sessions recover via resume. Any process crashing is a
   normal operation, not an emergency.
5. Lock order — doc comment on `Registry`; check-then-spawn — under `Manager::spawn_lock`.
6. Invariants 4.5.7 are enforced by `crates/daemon/tests/inv_*.rs`; they must never be broken.

## 4. UI

1. **No blocking IO on the UI thread.** IO goes through `Task::perform` and worker threads; `update`/
   `view` only receive ready `Msg`s. Each terminal has its own worker (`termworker.rs`).
2. State group = its own struct + its own `Msg` + its own handler (`Prefs`/`PrefMsg`,
   `RailDrag`/`DragMsg`, …). Nodes and projects are addressed using types from `ids.rs`, not strings.
3. **Design system `docs/ui/SYSTEM.md` is mandatory for code.** Any color outside `theme.rs` tokens is
   a bug. Hue means only state; this is enforced by the test
   `theme::tests::tokens_stay_in_their_owners`.
4. Screens are composed from `components/`; do not create one-off widgets.
5. Text is single-line by default (`t()`, `fit` for long text) — iced rules in `ui/REDESIGN.md`.
6. Keybindings come only from `keys_table.rs`, never hardcoded.
7. Irreversible actions (merge, etc.) require an explicit user action with confirmation.
8. Verify visual changes with `scripts/ui-shots.sh` before/after.

## 5. Code

1. `lock().unwrap()` (and `RwLock`/`Condvar`) stay: a poisoned mutex is a bug, and the daemon is
   crash-only. Any other `unwrap()` outside tests — use `?`, a default value, or
   `expect("why it cannot fail")`.
2. Every `unsafe` block needs a `// SAFETY:` comment; if std or `nix` covers it, use those.
3. Errors: `thiserror` when the caller distinguishes variants (protocol, daemon error codes);
   otherwise `anyhow::Result` with `.context(...)` — that is how `core` is structured.
4. New dependencies — only when unavoidable; check workspace dependencies first.
5. Code, comments, documentation (`docs/`), commit messages, PR titles, and PR descriptions: **English only**.
6. Every module begins with a `//!` doc comment: what it contains and who owns it (`INDEX.md` is built from these).
7. **File-size cap (`ARCH-06`).** Non-test Rust source files (`crates/*/src/**/*.rs`,
   `crates/*/build.rs`, `crates/*/examples/**/*.rs`, excluding `tests/`, `main_tests/`,
   `tests.rs`, and `*_tests.rs`) are capped at `<= 1000` lines by `scripts/arch-check.sh`;
   existing oversized files are frozen at their ratcheted ceilings in `FILE_SIZE_MAX_LINES` and
   may only shrink.
8. **Workspace Clippy lints.** `[workspace.lints.clippy]` in root `Cargo.toml` enforces
   `undocumented_unsafe_blocks`, `missing_safety_doc`, `await_holding_lock`,
   `await_holding_invalid_type`, `dbg_macro`, `todo`, and `print_stdout` as `deny`, and
   `large_futures`, `redundant_clone`, and `inefficient_to_string` as `warn` (denied in CI via
   `-D warnings`). Add targeted `#[allow(clippy::print_stdout)]` only for intentional user
   output in `crates/cli` and `examples/`; library crates and `protoagent mcp` stay stdout-clean.

## 6. Process

1. Before PR: `./scripts/ci.sh` (fmt, `arch-check` covering `ARCH-01`..`ARCH-06`, build, clippy
   `--all-targets -D warnings`, tests, build without `sqlite`, heavy invariants). In GitHub
   Actions (`.github/workflows/ci.yml`), the same `fmt` / `clippy --all-targets` / `test` / build
   without `sqlite` run on `ubuntu-latest` and `macos-latest`. Dependency hygiene
   (`cargo machete --with-metadata` and `cargo deny check`) runs weekly and on manual dispatch in
   `.github/workflows/deps-audit.yml` (kept off PR CI so new RustSec advisories do not break
   unrelated PRs).
2. Branch per task: `fix/issue-N-…`, `docs/…`, `refactor/…`, `test/…`; merge via PR into `main`.
3. Changed behavior — update the relevant doc in `docs/` in the same PR; added a module or
   doc — update `INDEX.md`.
4. Bug fix — include a regression test wherever possible.
5. Parallel agent sessions share one checkout: create a branch in `git worktree`,
   stage files by explicit paths, never `git add -A`.
