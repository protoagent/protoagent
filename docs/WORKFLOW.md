# Development Workflow

Practical guide to choosing the right track, tools, mechanical checks, and doc hygiene in
`protoagent`. Read [`INDEX.md`](INDEX.md) for the codebase map, [`ARCHITECTURE.md`](ARCHITECTURE.md)
for mandatory rules, and [`../CLAUDE.md`](../CLAUDE.md) for engineering lessons.

## 1. Choosing a Track

| Task Type | Track / Tool | `/epic-spec`? | Who Merges |
|---|---|---|---|
| Bug fix, small issue, local refactor | **Track A** — GitHub Issue / `Issue Loop` or direct worktree PR | No | `PR Merger` or human |
| Cross-crate feature, new subsystem, wire-protocol change, multi-PR epic | **Track B** — `/epic-spec` (`Clarify -> spec.md + contract.json -> Analyze -> Waves -> Close-out`) | Yes | `PR Merger` (per wave) or human |
| UI improvement, visual defect, new screen | **Track C** — `Designer` role / `/design` + snapshot baselines | Only for multi-PR UI epics | `PR Merger` (after PNG check) or human |
| Product strategy, UX audit, feature evaluation, backlog prioritization | `Product` role / `/product` (hands off to `/design`, `/epic-spec`, or Track A) | Feeds into `/epic-spec` when needed | Human (product docs / `.claude/skills/`) |
| PR verification and merging | **Track D** — `PR Merger` role (`/pr-merger`) | No | Human only for `.claude/skills/`, `.protoagent/hooks/`, `scripts/arch-check.sh`, `crates/{daemon,ui}/clippy.toml`, `skill/*-lessons` |

## 2. Track Details

### Track A — Bugs & Small Issues

Zero extra ceremony — no change pack, no `contract.json`.

- **Autonomous (`Issue Loop` role):** runs `/loop 15m /issue-loop` (`.claude/skills/issue-loop/SKILL.md`), claims the oldest free issue with `(issue-loop)`, works in a fresh `git worktree` from `origin/main`, implements the smallest complete fix with a regression test, runs local CI gates, opens a PR with `Closes #N`, cleans up the worktree and its `CARGO_TARGET_DIR`, and logs lessons on `skill/issue-loop-lessons`.
- **Interactive:** branch from `origin/main` in a worktree (`fix/issue-N-…`, `refactor/…`, `docs/…`), read the relevant `docs/components/*.md`, write a minimal fix plus a regression test (revert the fix line once to confirm it fails), run checks (§4), and open a PR.

### Track B — Epics & Large Features (`/epic-spec`)

Use `.claude/skills/epic-spec/SKILL.md` for work spanning multiple PRs, crates, or protocol
changes. Temporary state never enters git:

```sh
COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
PACK_DIR="$COMMON_ROOT/.protoagent/changes/<slug>"
```

`.protoagent/changes/` is gitignored (`.protoagent/.gitignore`) and enforced untracked by `ARCH-05`.
Every parallel `git worktree` sees the same pack, containing **2 core files** (`spec.md` <= 150 lines, `contract.json`) plus generated wave task files (`wave-<N>.md`) for pipeline runs.

Lifecycle:
1. **Clarify** — Read relevant `docs/components/*.md`, `docs/ARCHITECTURE.md`, and code; ask 3–5 concrete questions with recommended defaults.
2. **Draft** — Write `$PACK_DIR/spec.md` (Goal/Non-goals, Clarified Decisions, Architecture & Boundaries, Docs to Update, Waves) and `$PACK_DIR/contract.json` (`criteria` with exact `verify` commands and `passes: false`).
3. **Analyze** — Cross-check the draft against `ARCHITECTURE.md` and `CLAUDE.md`; get owner sign-off before coding. Once approved, generate `$PACK_DIR/wave-<N>.md` and offer to launch it via `/wave-run <slug> <N>` (wraps `protoagent run feature-wave --task-file "$PACK_DIR/wave-<N>.md"`).
4. **Execute by Waves** — Default: launch `$PACK_DIR/wave-<N>.md` via `/wave-run <slug> <N>` (monitored execution of `.protoagent/pipelines/feature-wave.toml`: `implement -> gate -> parallel audit (claude + agy) -> approve -> pr`, followed by a systemic retro that opens separated `/rust-engineer`-audited fix PRs; see [`PIPELINES.md`](PIPELINES.md)). To prepare multiple waves sequentially as stacked Draft PRs without merging, use `/wave-run stack <slug>`, `./scripts/run-epic-stack.sh <slug>`, or enqueue the pack with `protoagent queue add <slug>` so a trusted `local_waves` trigger runs it in the background (uses `.protoagent/pipelines/feature-wave-draft.toml`). One wave per worktree/PR in a fresh context (prevents context rot). Do not rewrite or drop approved `description`/`verify` fields without owner approval — only flip `passes: true` with real `evidence` after running `verify`. Run `./scripts/ci.sh` and include the closed criteria table in the PR body.
5. **Close-out** — When all criteria pass, update every file in `docs_targets` (`docs/components/*.md`, `docs/INDEX.md`) in the final PR and delete `$PACK_DIR`. `docs/` stays the single source of truth.

### Track C — UI & Design

- Run the `Designer` role or `/design <what to improve>` (`.claude/skills/design/SKILL.md`).
- Reproduce on `crates/ui/tests/fixtures/live.json`, render variants side by side on sheets, and let the owner choose.
- Keep colors and sizes strictly in `crates/ui/src/theme.rs` matching [`ui/SYSTEM.md`](ui/SYSTEM.md) (guarded by `theme::tests::tokens_stay_in_their_owners`).
- Verify live changes with `scripts/ui-shots.sh --out /tmp/a` (`--compare /tmp/a`).
- Re-record PNG baselines by deleting stale/changed files in `crates/ui/tests/snapshots/` and rerunning `cargo test -p protoagent-ui --bin protoagent-ui snapshots` (without deleting, the test only compares against existing baselines), then inspect every changed PNG before committing. Never resolve PNG merge conflicts with `ours`/`theirs`.

### Track D — PR Review & Merging

- The `PR Merger` role runs `/loop 15m /pr-merger` (`.claude/skills/pr-merger/SKILL.md`): merges each open PR onto a fresh `origin/main` in a worktree, runs local `arch-check` + `fmt` + `clippy` (incl. `core --no-default-features`) + `cargo test` + `cargo test -p protoagent-cli`, performs a **two-pass review** (Pass 1: spec/scope & docs; Pass 2: `protoagent` invariants, `unsafe` soundness & lessons), and either merges or comments with concrete `file:line` findings.
- **Human merge required** for PRs touching `.claude/skills/`, `.protoagent/hooks/`, `scripts/arch-check.sh`, `crates/{daemon,ui}/clippy.toml`, or `skill/*-lessons` (roles must not approve their own instructions or weaken guardrails).

## 3. Tools & Roles Inventory

### Roles (`.protoagent/roles.json`)
- **`Issue Loop`** — autonomous GitHub issue solver (`/loop 15m /issue-loop`, reflection Stop hook).
- **`PR Merger`** — autonomous local PR verifier and merger (`/loop 15m /pr-merger`, reflection Stop hook).
- **`Designer`** — interactive UI design workflow (`/design`).
- **`Product`** — interactive product strategy, UX audit, and feature prioritization workflow (`/product`).
- **`Release`** — automated end-to-end release preparation and publication workflow (`/release`; `--draft` pauses before merge/tag).

### Skills (`.claude/skills/`)
- **`/epic-spec`** — local change-pack planning and wave execution for multi-PR / cross-crate epics.
- **`/wave-run`** — launch a pipeline wave (or stacked epic via `run-epic-stack.sh`), monitor execution every 3–5 minutes, and run a systemic post-run retro that immediately opens separated fix PRs (engine, gates, pipelines, rules/skills) with a `/rust-engineer` two-pass audit.
- **`/issue-loop`** — single pass of the autonomous issue solver.
- **`/pr-merger`** — single pass of the local PR verifier and merger (two-pass review).
- **`/doc-gardener`** — periodic doc-drift audit verifying `docs/INDEX.md` and `docs/components/*.md` against the codebase and opening one small sync PR when needed.
- **`/release`** — prepare, verify, merge, tag, and publish a release end-to-end: collect `CHANGELOG.md` since the last tag, bump version (patch by default or as specified), open and merge the release PR, tag the exact merge commit, monitor `release.yml`, publish GitHub Release notes, and verify/update the website. Pass `--draft` to pause for manual review before merging and tagging.
- **`/rust-engineer`** — default role for writing and reviewing Rust code across `issue-loop`, `pr-merger`, `design`, `epic-spec`, and `CLAUDE.md`. Where generic guidance differs from project rules (`tokio` only in `crates/ui` and narrowly at the `crates/daemon` network edge without `process`/`signal`/`fs`/`full`, `await_holding_lock = "deny"`, `await_holding_invalid_type = "deny"`, `lock().unwrap()` stays), `ARCHITECTURE.md` and `CLAUDE.md` win.
- **`/design`** — snapshot-driven UI design iteration.
- **`/product`** — product success & end-to-end UX expert (audits on UI snapshots/CLI/docs, competitive benchmarking, feature triage, and handoffs to `/design`, `/epic-spec`, and `/rust-engineer`).

### Hooks (`.protoagent/hooks/`)
- **`reflect.py`** (`reflect.json`) — Stop hook for loop roles requiring a `Reflection:` line before ending a pass.

## 4. Mechanical Guardrails & Commands

Architectural invariants from [`ARCHITECTURE.md`](ARCHITECTURE.md) are enforced on two levels:

### Level 1 — Fast Gate (`./scripts/arch-check.sh`, ~0.7 s, no Rust build)
- **`ARCH-01`** — crate dependency direction (`sys <- protocol <- core <- {daemon, cli, ui}`) via `cargo metadata --locked`.
- **`ARCH-02`** — zero direct or transitive `tokio` in `sys`/`protocol`/`core`/`cli`; `protoagent-daemon` allows `tokio` only without `process`/`signal`/`fs`/`full` features (per-package check); `protoagent-ui` unrestricted.
- **`ARCH-03`** — `target_os` restricted to `crates/sys` (Cargo `target` expressions + Rust `src/`, `build.rs`, `examples/`), with a per-file count ratchet for documented UI exceptions.
- **`ARCH-04`** — every `docs/**/*.md` registered by exact relative path in [`INDEX.md`](INDEX.md).
- **`ARCH-05`** — no temporary change packs tracked under `.protoagent/changes` or `docs/changes`.
- **`ARCH-06`** — per-file line-count ratchet for non-test Rust source files (`crates/*/src/**/*.rs`, `crates/*/build.rs`, `crates/*/examples/**/*.rs`, excluding `tests/`, `main_tests/`, `tests.rs`, `*_tests.rs`): new files are capped at `<= 1000` lines, and existing oversized files are frozen at exact ceilings in `FILE_SIZE_MAX_LINES` so they can only shrink.

### Level 2 — Compiler & Clippy (AST / MIR)
- **`[workspace.lints.clippy]`** in root `Cargo.toml` (inherited by all 6 crates): `undocumented_unsafe_blocks = "deny"`, `missing_safety_doc = "deny"`, `await_holding_lock = "deny"`, `await_holding_invalid_type = "deny"`, `dbg_macro = "deny"`, `todo = "deny"`, `print_stdout = "deny"`, plus `large_futures = "warn"`, `redundant_clone = "warn"`, and `inefficient_to_string = "warn"` (denied in CI via `-D warnings`). Targeted `#[allow(clippy::print_stdout)]` is limited to intentional user output in `crates/cli` and `examples/`; library crates and `protoagent mcp` stay stdout-clean.
- **`crates/daemon/clippy.toml`**: `await-holding-invalid-types` blocks holding `protoagent_daemon::lock_order::{RankedGuard, RankedReadGuard, RankedWriteGuard}` and `protoagent_daemon::registry::ScreenGuard` across `.await` (`await_holding_lock` alone matches only `std::sync` guards, and `await_holding_invalid_type` does not recurse into wrapper struct fields, so new guard wrappers must be listed here); `disallowed-methods` forbids raw `std::process::Command::{new, output, status}` so short-lived children use `protoagent_sys::OwnCommand` (`spawn_own` / `output`) and session/terminal children use `protoagent_sys::sandbox::SandboxedCommand::to_command`.
- **`crates/ui/clippy.toml`**: `disallowed-methods` blocks direct `Connection::connect*`, `connect_or_spawn`, `protoagent_core::client::daemon::connect_fresh`, and `UnixStream::connect` outside `crates/ui/src/daemon.rs` (immune to import aliases).
- **Invariant tests:** `crates/daemon/tests/inv_*.rs`, `theme::tests::tokens_stay_in_their_owners`, debug `lock_order.rs`.
- **Scheduled dependency hygiene (`.github/workflows/deps-audit.yml`):** runs weekly (Monday 06:00 UTC) and on manual `workflow_dispatch` with two independent jobs — `cargo machete --with-metadata` (unused dependencies) and `cargo deny check` (RustSec advisories, licenses, bans, sources via `deny.toml`). Kept off `pull_request` CI so new RustSec advisories do not break unrelated PRs without code changes.

### Common Commands

```sh
./scripts/arch-check.sh                                                # 6 arch checks (~0.7 s)
cargo fmt --all --check                                                # formatting
cargo clippy --workspace --all-targets -- -D warnings                  # lints + unsafe + UI daemon guard
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings  # no-sqlite check
cargo test -p protoagent-cli                                           # cli tests (no-sqlite build)
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace                   # quick test run
env -u CLAUDE_CODE_SESSION_ID cargo nextest run --workspace            # faster test run (add --doc via cargo test)
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace --doc             # doctests (not run by cargo-nextest)
./scripts/ci.sh                                                        # full local CI (auto-uses nextest if installed, falls back to cargo test)
./scripts/ci-linux.sh                                                  # Linux CI in Docker (from macOS)
scripts/ui-shots.sh --out /tmp/a                                       # screen captures (--compare /tmp/a)
cargo machete --with-metadata                                          # unused deps (also weekly in deps-audit.yml)
cargo deny check                                                       # licenses & advisories (network; weekly in deps-audit.yml)
```

### Build & Test Speedups (Optional Local Tools)

None of these tools are required to build or test `protoagent`; hosts lacking them keep working
with default `cargo test` and the system linker.

- **`cargo-nextest` (parallel per-process test runner):**
  - Install locally with `cargo install cargo-nextest --locked` (or a prebuilt binary from its
    releases). GitHub Actions installs it via `taiki-e/install-action@nextest`.
  - Run locally with `env -u CLAUDE_CODE_SESSION_ID cargo nextest run --workspace`, followed by
    `env -u CLAUDE_CODE_SESSION_ID cargo test --workspace --doc` because `cargo-nextest` does not
    execute Rust doctests (`crates/protocol`, `crates/core`, and `crates/ui` carry doctests;
    `crates/cli` has no `[lib]` target, so do not run `--doc` on it).
  - [`.config/nextest.toml`](../.config/nextest.toml) runs `inv_runaway_cpu` exclusively (so its
    `available_parallelism()` busy loops neither starve nor get starved by concurrent tests) and
    serializes `cli` in the `default` profile when `PROTOAGENT_TEST_SKIP_DAEMON_BUILD` is unset
    (preventing concurrent `daemon_bin()` rebuilds of `target/debug/protoagentd`). Under
    `--profile ci` (`retries = 0`), `.github/workflows/ci.yml` and `./scripts/ci.sh` set
    `PROTOAGENT_TEST_SKIP_DAEMON_BUILD=1` after building the workspace so `cli` tests run in
    parallel without rebuilding `protoagentd`.
  - `./scripts/ci.sh` detects `cargo nextest --version` automatically and runs
    `cargo nextest run --profile ci` for the workspace and `protoagent-cli` plus
    `cargo test --workspace --doc`, falling back cleanly to `cargo test` when `cargo-nextest` is
    absent.
  - Heavy invariants (`inv_flood`, `inv_many_sessions`, `inv_slow_client`) intentionally stay on
    `cargo test -- --ignored` so each binary runs sequentially without competing for CPU or RSS.

- **`mold` (fast linker, Linux only):**
  - Tracked [`.cargo/config.toml`](../.cargo/config.toml) keeps `mold` commented out because Cargo
    config cannot conditionally check whether a binary exists; uncommenting it would break fresh
    Linux hosts lacking `mold`. macOS keeps Apple's default linker (`ld_prime`).
  - In GitHub Actions (`ubuntu-latest`), `.github/workflows/ci.yml` installs `mold` on a
    best-effort basis (`sudo apt-get install -y mold || true`), verifies
    `cc -fuse-ld=mold` succeeds on a temporary file, and exports
    `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` /
    `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS` via `$GITHUB_ENV`.
  - Locally on Linux, configure `~/.cargo/config.toml` rather than the repo file so every worktree
    and `./scripts/ci.sh` share one consistent `RUSTFLAGS` target cache without invalidating
    compiled dependencies:
    ```toml
    [target.x86_64-unknown-linux-gnu]
    # linker = "clang" # Only needed on older distros with GCC < 12.1
    rustflags = ["-C", "link-arg=-fuse-ld=mold"]

    [target.aarch64-unknown-linux-gnu]
    # linker = "clang" # Only needed on older distros with GCC < 12.1
    rustflags = ["-C", "link-arg=-fuse-ld=mold"]
    ```

- **`sccache` (shared compilation cache across parallel worktrees and CI):**
  - Install `sccache` (e.g. distro package, Homebrew, or `cargo install sccache --locked`) and add
    the following to `~/.cargo/config.toml` (or export `RUSTC_WRAPPER=sccache` and
    `CARGO_INCREMENTAL=0`):
    ```toml
    [build]
    rustc-wrapper = "sccache"
    incremental = false
    ```
  - Disabling incremental compilation (`incremental = false`, `[profile.dev] incremental = false`, or
    `CARGO_INCREMENTAL=0`) is required because `sccache` cannot cache Rust's incremental session
    directories; `.github/workflows/ci.yml` sets `CARGO_INCREMENTAL: "0"` to avoid bloated
    dependency-graph caches alongside `Swatinem/rust-cache@v2`. Do not put `CARGO_INCREMENTAL`
    under `[env]` in Cargo config — `[env]` only applies to child processes, not Cargo itself.
  - Tune cache size with `SCCACHE_CACHE_SIZE` (e.g. `20G`) and inspect hit rates with
    `sccache --show-stats`.

## 5. Documentation Hierarchy & Everyday Rules

1. [`../CLAUDE.md`](../CLAUDE.md) — entry point, language/release/panic rules, engineering lessons.
2. [`INDEX.md`](INDEX.md) — map of crates, modules, commands, and docs (checked by `ARCH-04`).
3. [`ARCHITECTURE.md`](ARCHITECTURE.md) — mandatory boundaries and development rules.
4. `components/*.md` and [`ui/SYSTEM.md`](ui/SYSTEM.md) — authoritative spec, updated in the same PR as behavior changes.
5. [`PLAN.md`](PLAN.md) and [`FACTORY.md`](FACTORY.md) — vision, frozen v1 formats, and factory plan.
6. `research/*.md` — investigations and audits (not binding until promoted into `PLAN.md`/`FACTORY.md`/`components/*.md`).

Everyday habits:
- **English only** in code, comments, docs, commits, PR titles, and PR descriptions.
- **Parallel sessions use `git worktree`**; stage files by explicit paths (never `git add -A`); delete each worktree and its `CARGO_TARGET_DIR` (~14 GB) when finished.
- **Tests inside Claude Code** run with `env -u CLAUDE_CODE_SESSION_ID`; wgpu tests run with `--nocapture` (verify no `"skipped"` line).
