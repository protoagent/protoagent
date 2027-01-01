# Component: macOS Port

Milestone: M7 · Status: port complete (stages 0–5: PR #66, #67, #75 and subsequent); stage 6 is
open — soft memory limit; manual UI acceptance on Mac is up to the user.
Dependencies: libc (Apple functions `proc_*`, `sysctl`, `waitid` — all present in libc 0.2.191),
rfd (folder dialog)

## Purpose

Build and run the daemon, CLI, and UI on macOS without scattering `#[cfg(target_os)]` across the
codebase: all OS-dependent code lives in a single crate, while the remaining crates are
platform-independent. Isolation contracts (PLAN 4.5) that macOS cannot fulfill degrade explicitly
and are documented, rather than silently failing.

## What Differs on macOS

### Degrades Gracefully

- `core/src/budgets.rs` — mode is detected at runtime: no `/sys/fs/cgroup`,
  `systemd-run`, `prlimit` → `BudgetMode::None`. No macOS-specific code needed.
- `stats::own_scope`, `stats::cgroup_usage` — read `/proc`/`/sys/fs/cgroup`, return
  `None` on macOS (`own_scope` immediately, without attempting to open `/proc`); the caller falls
  back to the "by sid" branch.
- `stats::claude_tmp_dir` — `std::env::temp_dir()`, which on macOS is `$TMPDIR`
  (`/var/folders/…/T/`); matches Claude's temp dir only if Claude also uses
  `os.tmpdir()` — verify.

### Works As-Is

Unix socket (`~/.protoagent/daemon.sock` and test `$TMPDIR/pa-*/daemon.sock` ≈ 80 bytes
< 104), `File::try_lock` (flock), `killpg`, `setsid` in portable-pty, `process_group(0)`,
`localtime_r`, `sysconf(_SC_CLK_TCK/_SC_PAGESIZE)`, arboard, wgpu (Metal), fonts
(embedded in the binary), Claude hooks (`claude_hooks()` looks for `protoagent` next to the exe —
in `.app` that is `Contents/MacOS/`).

## Architecture

### Crate `crates/sys` (`protoagent-sys`)

All OS-dependent process, syscall, and session-sandbox code: `src/linux.rs`, `src/macos.rs`,
`src/sandbox.rs`, `src/lib.rs` re-exports the active platform module.

- **`sandbox.rs` (`SandboxPolicy`, `sanitize_env`, `wrap_shell_command`, `macos_seatbelt_profile`):**
  - Linux requires `bubblewrap` (`bwrap`); if missing, `wrap_shell_command` returns an explicit
    `NotFound` error (no silent unsandboxed fallback). Masks `protoagent_home`, `~/.protoagent`,
    `~/.ssh`, `~/.config/gh`, and cloud credential dirs with `--tmpfs`, then re-binds only
    `ctl_sock`, `workdir`, `run_dir`, cache dirs, and read-only git common dir.
  - macOS wraps with `/usr/bin/sandbox-exec` using `(allow default)` so Claude Code login in
    Keychain stays usable, while denying `protoagent_home`, `~/.protoagent/gh-token` (separate
    `0600` file for trusted unsandboxed steps), `~/.ssh`, `~/.config/gh`, and cloud credential dirs,
    and re-allowing `ctl_sock`, `workdir`, `run_dir`, and caches.
  - Holdout directories (`pipeline.md` §3.6) come after all other rules. `deny_paths`: `--tmpfs` on
    Linux, `deny file-read* file-write*` on macOS. `ro_mounts`: `--ro-bind` on Linux,
    `allow file-read*` and `deny file-write*` on macOS. For both, macOS adds
    `deny file-write-unlink` on every parent, since Seatbelt matches paths and a renamed parent
    would take the content out of the rules. A missing directory is a `NotFound` error.
  - Environment passes through a secret-free allowlist (`GH_TOKEN`, `GITHUB_TOKEN`,
    `SSH_AUTH_SOCK`, and cloud keys are stripped). `#[cfg(target_os)]` outside `sys` appears only in UI (Wayland
`application_id` in `main.rs`, `rfd` and the folder dialog, keys/font) and one test
`core_tests.rs`. A separate crate rather than a `core` module because `protocol` also needs it, and
`protocol` sits below `core` in the dependency graph (`protocol` ← `core` ← `daemon`/`cli`/`ui`). No
trait — each build has a single implementation, free functions with identical signatures.
No new dependencies: everything is in `libc`.

`sys` sits **below** all crates, so it does not know their types (`BudgetMode`, `Budgets`,
`Usage` live in `core`) and does not call `core::budgets::shell_quote`. Hence the rule:
`sys` returns only OS facts; policy stays in `core`.

```rust
pub struct ProcInfo {
    pub pid: i32, pub ppid: i32, pub sid: i32, pub zombie: bool, pub comm: String,
    pub rss_kb: u64, pub cpu_ms: u64, pub disk_read: u64, pub disk_write: u64,
}
// shared (lib.rs)
pub fn processes() -> Vec<ProcInfo>                // single pass: stats, detect, health
pub fn session_members(sid: i32) -> Vec<i32>       // sid-sweep on stop and leader exit
pub fn peek_exited() -> std::io::Result<Option<i32>> // waitid(P_ALL, WEXITED|WNOWAIT), without reaping
pub fn uid() -> u32;  pub fn cores() -> u32;  pub fn disk_usage(path) -> (u64, u64)
pub fn hostname() -> Option<String>;  pub fn local_hms(unix_secs: i64) -> (i32, i32, i32)
pub fn send_sigterm(pid: i32) -> bool
pub fn rename_noreplace(from, to) -> io::Result<()> // AlreadyExists if `to` exists; fallback check+rename on EINVAL/ENOSYS/ENOTSUP
// per-OS (linux.rs / macos.rs)
pub const HAS_PROCFS: bool                         // Linux: true, macOS: false
pub fn pids() -> Vec<i32>
pub fn proc_info(pid: i32) -> Option<ProcInfo>
pub fn started(pid: i32) -> Option<(u64, String)>  // start time and comm: detect cache key
pub fn live_sid(pid: i32) -> Option<i32>
pub fn args(pid: i32) -> Option<Vec<String>>
pub fn env(pid: i32) -> Option<Vec<String>>
pub fn exe_path(pid: i32) -> Option<PathBuf>       // host_of by `.app` in path
pub fn become_subreaper() -> std::io::Result<bool> // macOS: Ok(false)
pub fn open_ssh_terminal(host: &str) -> std::io::Result<()> // terminal / Terminal.app
pub fn open_url(url: &str) -> std::io::Result<()>  // xdg-open / open
pub fn notify(summary: &str)                       // notify-send / osascript
pub fn cpu_ticks() -> Option<(u64, u64)>; pub fn memory() -> (u64, u64);
pub fn load1() -> f32; pub fn uptime_s() -> u64    // `machine` request
```

What is NOT in `sys`:
- **budgets** (`budget_mode`, `wrap_command`) — stay in `core::budgets`, as they already
  degrade at runtime;
- **cgroup accounting** (`scope_usage`) — stays in `core::stats` (`own_scope` /
  `cgroup_usage`), returning `None` on macOS without `cfg`.

`core::stats`, `core::detect`, `protocol::client`, `daemon::registry`,
`daemon::server`, `daemon::manager` (reaper), and `ui` (links, notifications) get
processes and syscalls exclusively from `sys`.

macOS implementation:
- pid list — `proc_listallpids`;
- ppid, state (zombie — `pbi_status == SZOMB`), comm — `proc_pidinfo(PROC_PIDTBSDINFO)`
  (`pbi_comm` 16 bytes; full name — `pbi_name` or `proc_pidpath`); sid — `getsid(pid)`;
- RSS, CPU, disk, peak — `proc_pid_rusage(RUSAGE_INFO_V4)` (`ri_resident_size`,
  `ri_user_time + ri_system_time` — **in mach ticks**, converted via
  `mach_timebase_info`, on Apple Silicon 1 tick ≠ 1 ns; `ri_diskio_bytes*`,
  `ri_lifetime_max_phys_footprint`);
- argv and environment — `sysctl([CTL_KERN, KERN_PROCARGS2, pid])`: buffer has
  `argc:i32`, exe path, zero-padding, `argc` argv strings, then env (only own-user processes
  — sufficient for detect). The parser is a pure function with a unit test on a captured buffer
  (test also runs on Linux);
- `peek_exited` — `libc::waitid(P_ALL, 0, &mut info, WEXITED | WNOWAIT)` with `// SAFETY:`.

`processes()` on macOS is costlier than the Linux walk only in syscall count (2–3 per pid), with no
file reads. Watchdog calls it once per second — benchmark on 500+ processes.

### Stale Daemon: Binary Identity Instead of `/proc/pid/exe`

At startup, the daemon writes `dev:inode` of its own binary alongside the pid in `daemon.pid`
(`std::os::unix::fs::MetadataExt` — no `sys` needed). The client compares against the current
`protoagentd` next to itself: `install` replaces the file → new inode → stale. Identical on
both OSes; `protocol` no longer reads `/proc` for stale detection. The old `daemon.pid` format
(pid only) is read as "version unknown" → previous Linux behavior.

Zombie check in `daemon_pid()` — via `sys::proc_info(pid).map(|p| !p.zombie)`.

Caveat: does `cargo build` on macOS overwrite the binary in place or via rename — the inode
should change (verify; if not, also compare `mtime`).

### Isolation (PLAN 4.5) on macOS

- **Subreaper (4.5.4).** None. Orphaned grandchildren are reparented to launchd — zombies do not
  accumulate (launchd reaps them), but the daemon cannot see them. Compensation: on stop and on
  leader exit, in addition to `killpg`, scan `processes()` and send SIGTERM → SIGKILL to everything
  with `sid == leader`. Descendants that changed sid (`setsid`, double fork — MCP servers,
  docker) are not tracked — known ceiling, recorded in PLAN 4.5.4.
- **Reaper.** Without subreaper, `waitid(P_ALL)` sees only direct children (`sh -c` leaders) —
  which is enough: leader exit signals session termination. Logic with `OWN` and
  `WNOWAIT` is unchanged; only the call changes (`sys::peek_exited`).
- **Budgets (4.5.2).** No kernel memory or pids limits → mode `none` (runtime detection);
  per-sid accounting remains. Stage 6 is open: soft limit in watchdog — `rss > memory_max` →
  SIGTERM, after 1 second SIGKILL to group, status `oom-killed`. Also useful on Linux without systemd.
- **health.** Zombies and daemon RSS — via `sys::proc_info`.

### UI

- **Hotkeys** — `macos` preset for configurable keys (keys.md): app keys on Cmd, Ctrl
  goes entirely to the agent, Cmd-C/V and Cmd-click on links; `logo()` is not encoded to the agent.
- **Option as Meta** — setting in Settings, enabled by default (`Prefs::option_as_meta`; when off,
  Option types the character without ESC).
- **Quit.** `ui.json` is written on Tick (2 s while focused), on focus loss, and on exit via
  `close_requests` / RestartUi / snapshot (#313). Whether Cmd-Q from the app menu reaches
  `close_requests` (`exit_on_close_request: false`) has not been verified: if not, changes from the
  last ≤2 s are lost — verify manually.
- **Folder picker** — NSOpenPanel via `rfd` (`AsyncFileDialog`), macOS only; on Linux —
  `zenity`.
- **Links and notifications** — `sys::open_url` (`open`), `sys::notify` (`osascript`).
- **`application_id`** — only under `cfg(target_os = "linux")`.
- **Unified header & titlebar** — `H_HEADER_MACOS = 44` (8px above and below `28px` controls) with `MACOS_TRAFFIC_LIGHTS_W = 88`. On main-window open, `sys::configure_macos_titlebar` attaches an empty `NSToolbar` with `NSWindowToolbarStyle::UnifiedCompact` and `NSTitlebarSeparatorStyle::None` so native traffic lights sit vertically centered across resizes and fullscreen transitions. Double-clicking the header drag spacer invokes `iced::window::toggle_maximize` (AppKit `window.zoom(None)`) via a 400 ms press-pair check in `WindowMsg::Drag` (avoiding `MouseArea`'s `on_press`-before-`on_double_click` drag interference).
- **Present mode** — `no_vsync` by default (`ICED_PRESENT_MODE`), on Metal this is Immediate;
  check visually for tearing.
- **Environment from Finder.** An app launched from Finder/Dock inherits launchd's environment:
  stripped PATH, no `LANG` and no keys from `.zshrc`. On UI startup, a single `$SHELL -lic 'env -0'`
  (`ui/src/shell_env.rs`: 10 s timeout — on timeout or no output, `~/.local/bin`,
  `/opt/homebrew/bin`, `/usr/local/bin` are appended to PATH; output between markers) imports PATH,
  LANG/LC_*, and missing variables — before the first `spawn_daemon` (the daemon inherits the
  environment). Linux does the same for a start from a desktop launcher.
- **`host_of`:** Terminal, iTerm2, Ghostty, Warp, VS Code, Cursor, Zed — identified by `.app` in the
  ancestor binary path (`sys::exe_path`), rather than `comm` (truncated to 16 bytes).
- Retina (scale 2.0) and Metal — checklist from `terminal-render.md`.

### Filesystem

- `/tmp` → `/private/tmp`, `/var` → `/private/var`: `canonicalize` yields `/private/…`, whereas
  `temp_dir()` does not.
  Path comparisons and project keys must use canonical form on both sides;
  tests comparing `temp_dir()` with `canonicalize` output should canonicalize the home/temp root
  (as already done in `assignment_worktree.rs:32`).
- APFS is case-insensitive by default: `~/Projects/App` and `~/projects/app` are
  the same directory but produce different keys. Canonicalization does not normalize case — accept
  as a known limitation.
- `opencode_db_path()` — `~/.local/share/opencode` (opencode uses xdg-basedir on
  macOS too); verified against installed opencode 2026-11-02.

### Packaging

`protoagent.app`: `Contents/Info.plist` (`CFBundleIdentifier`, `CFBundleExecutable =
protoagent-ui`, `NSHighResolutionCapable`, `LSMinimumSystemVersion`),
`Contents/Resources/protoagent.icns` (from svg: `rsvg-convert` → `iconutil`), three binaries
in `Contents/MacOS/` (`spawn_daemon` and `claude_hooks` look for siblings next to the exe — works
with this layout). Ad-hoc `codesign --force --deep --sign -` (required on Apple Silicon; the linker
adds an ad-hoc signature automatically, but re-sign after copying into the bundle).
`scripts/install-macos.sh` builds the bundle into `~/Applications`. No launchd agent needed:
the daemon starts on demand. Standalone upgrades (`crates/core/src/update.rs` and
`scripts/install-release.sh`) swap `Contents/` inside an existing `protoagent.app` directory so
the bundle keeps its inode (preventing stale macOS Dock bookmarks and duplicate Dock icons) while
replaced binaries still get new inodes for stale-daemon detection.

Claude hooks bake the absolute path to `protoagent` into session arguments: moving `.app`
breaks hooks for live sessions until restart (same as changing `PREFIX` on Linux).

### Tests

Tests read processes through `sys`; `inv_kill9.rs` on macOS checks the same behavior without subreaper
(orphans go to launchd); the cgroup test in `core_tests.rs` is Linux-only. Unit tests in `sys::macos`
run only on Mac. `cargo check --target aarch64-apple-darwin` does not work on Linux:
`libsqlite3-sys` (bundled) compiles C and requires the Apple SDK.

## Acceptance

- `cargo test --workspace` green on `ubuntu-latest` and `macos-latest`.
- On macOS: window from `.app` launched via Finder; launching claude and opencode,
  attach/detach, daemon restart with resume, rebuild → daemon marked stale,
  `kill -9` on agent → session `failed`, zombies = 0, orphans with the same sid killed, session
  CPU/RSS non-zero, external Claude sessions from Terminal/iTerm2 visible with the right host.
- Hotkeys: Cmd-* → app, Ctrl-C and Option-B reach the agent.
- On Linux behavior is unchanged (4.5.7 invariant tests).

## Open Questions

- Apple Silicon only or x86_64 as well (universal binary)? Proposal: arm64 only,
  x86_64 on demand.
- Developer ID signing and notarization needed, or is ad-hoc enough for local
  builds? Proposal: ad-hoc until binary distribution begins.
- Soft memory limit (stage 6) — implement it, or is accounting alone enough on macOS?
