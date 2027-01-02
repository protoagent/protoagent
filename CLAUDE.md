# protoagent

## Orientation

Start with `docs/INDEX.md` (map of crates, modules and docs) and `docs/ARCHITECTURE.md`
(mandatory development rules). Read further docs only as the task needs them.

- `./scripts/arch-check.sh` enforces `ARCH-01`..`ARCH-06`, including the `ARCH-06` file-size ratchet (`<= 1000` lines for new non-test `.rs` files; existing oversized files frozen at exact ceilings in `FILE_SIZE_MAX_LINES`). Workspace Clippy lints (`[workspace.lints.clippy]`) and `crates/{daemon,ui}/clippy.toml` enforce `unsafe` docs, lock-across-`.await`, `dbg_macro`/`todo`/`print_stdout`, UI daemon connections, and the `protoagent-daemon` ban on raw `std::process::Command::{new, output, status}` (use `protoagent_sys::OwnCommand` / `spawn_own` / `output` or `SandboxedCommand::to_command`). All run in `./scripts/ci.sh`.
- For multi-PR or cross-crate epics, use `/epic-spec`; active packs stay local in gitignored `.protoagent/changes/<slug>/` and are folded into `docs/` on close-out.
- When writing or reviewing Rust code, work as `/rust-engineer` (`.claude/skills/rust-engineer/SKILL.md`); where project rules differ (`tokio` allowed only in `crates/ui` and at the `crates/daemon` network edge without `process`/`signal`/`fs`/`full`, `await_holding_lock = "deny"`, `await_holding_invalid_type = "deny"`, `lock().unwrap()` stays), `docs/ARCHITECTURE.md` and this file win.

## Language

- Code, comments, documentation, commit messages, PR titles, and PR descriptions: **English only**.

## Releases

- A release bumps the **patch** number (`0.2.0` → `0.2.1`) in the root `Cargo.toml`; minor and
  major only when the owner says so. Use `/release` (`.claude/skills/release/SKILL.md`): update
  `Cargo.toml`, `Cargo.lock`, and `CHANGELOG.md` in a release PR, then after merge push an
  annotated `git tag -a vX.Y.Z` on `main` (`.github/workflows/release.yml` checks it against
  `Cargo.toml`, builds artifacts, publishes release notes, and updates Homebrew and the website).
  Builds between tags report `X.Y.Z+<commits>.g<hash>`.

## Panics

- `lock().unwrap()` (and `RwLock`/`Condvar` waits) stay: a poisoned mutex means a thread already
  panicked mid-update — a bug. The daemon is crash-only (state on disk, sessions resume), so
  failing loudly is the intended outcome.
- Any other `unwrap()` in non-test code: use `?`, a default, or `expect("why it cannot fail")`.
- Every `unsafe` block has a `// SAFETY:` comment; prefer std / `nix` where they cover the call.

## Engineering lessons

Learned by the issue-loop role; each one cost a review round.

- **Tests.** Before changing a shape, grep the tests that pin it (e.g. `sheet_lists_the_b4_groups`
  is a design decision). Read how the code reports a thing before asserting it. `git commit` in
  tests needs `user.name`/`user.email` and `commit.gpgsign=false`. wgpu tests skip without an
  adapter: run with `--nocapture` and check there is no "skipped" line. A regression test calls
  the code that had the bug (a private fn: a unit test in its module), not only a new helper;
  revert the fix line and see it fail.
- **Protocol.** A new request is a variant + wire-shape test + server arm + client fn, with a
  fallback to the old request on `is_unknown_request` (remote daemons lag).
- **Refactors.** Keep the original comparisons verbatim when extracting a helper (raw vs canonical
  path). After moving or removing a pub item or a file, `git grep` the whole tree: crates, docs
  *and* `scripts/` (`ui-shots.sh` reads home files); for a CLI command or request, grep its name
  as a string too (`cli/tests` run it by name). When merging
  wrappers, keep any with a different wire shape; merged loops keep their early exit on error.
  A new field on a widely built struct: `S { f, ..S::new(..) }` at the one site that sets it.
  Moving code between files: check file-based audits (ui `theme.rs` `tokens_stay_in_their_owners`).
  Moving work out of a lock: list everything the lock serialized, not just its stated purpose
  (#371: two creates raced on one branch name), and keep it — e.g. reserve the name.
- **Editing.** Edit rustfmt'd code on exact text, not with one-line `sed`. Insert a new item above
  its neighbour's *doc comment*, not above its `fn` line. Comments state only checked facts —
  no invented "why"; verify wording an issue proposes, too.
- **Polls and caches.** Before slowing a poll, grep the integration tests for timing asserts on
  that path. Key mtime caches on `(mtime, size)`; cache the parsed inputs, not a result that
  also depends on time. Bound a cache by idle time, not by a count below one pass's working set
  (a snapshot asks for every session at once: a smaller cap reparses them all each time).
- **UI snapshots.** `cargo test -p protoagent-ui --bin protoagent-ui snapshots` renders real screens
  from `crates/ui/tests/fixtures/live.json`; a visual change re-records the PNGs in
  `crates/ui/tests/snapshots/` (delete them, rerun) and you look at them before committing. Two UI
  PRs in flight always conflict on these PNGs: merge `origin/main`, delete the conflicted baselines,
  re-record, look at the result, commit the merge. Never pick "ours" or "theirs" for a PNG.
- **State.** A derived status (busy / idle / waiting) has one owner model fed by events, and the
  wire struct is its projection: `daemon/src/turn.rs`, filled in `snapshot()`. A stored copy or a
  setter per signal drifts. #479→#482 was a chain of regressions, and `pipelines.rs` reading
  `info.idle` directly broke `pipeline_e2e`. Before changing one, grep every writer and every
  reader, including direct `info.lock()` reads. Check hook fields in the Claude binary, not by
  guess: `Notification` has no `agent_id`. A reset that changes a field fires edge-triggered UI
  (`ui/src/notify.rs`).
- **Messages.** Reusing a message for a new meaning: check its handler in every phase; prefer a
  new variant. Send on the edge (a change), not on the level (a flag still set); a thread that
  ends on a failed send then needs another exit (`tx.is_closed()`) while it sends nothing.
