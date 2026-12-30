# UX & Product Polish (`ux-product-pass`) — 5-Wave Implementation Plan

**Status:** Approved plan — Wave 1 opened in PR [#974](https://github.com/protoagent/protoagent/pull/974); Waves 2–5 ready for deferred execution.  
**Created:** 2026-12-30  
**Origin:** `/product audit` (`J1: First-Run & Onboarding`, `J6: Pipelines, Roles & Project Config`) and 4 `/product brief` -> `/design` handoff briefs (`Run`, `PR Viewer`, `Headless Feed`, `Today`).

---

## References & Local Pack

- **Related PRs:**
  - Wave 1: [#974](https://github.com/protoagent/protoagent/pull/974) (`fix/ux-wave-1-today-pr-inspector`, commit `31e58c04`) — `C1`–`C4`
- **Local `/epic-spec` pack (gitignored per `ARCH-05`):** `.protoagent/changes/ux-product-pass/` (`spec.md`, `contract.json`, `wave-1.md`..`wave-5.md`)
- **Binding UI/architecture docs:** [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md), [`docs/ui/SPEC.md`](../ui/SPEC.md), [`docs/ui/SYSTEM.md`](../ui/SYSTEM.md), [`docs/components/ui.md`](../components/ui.md)

---

## Clarified Decisions (Locked)

1. **Pack structure:** Single 5-wave plan `ux-product-pass` (5 independent PR-sized waves).
2. **`Perm::default()` (`J1-01`):** Switch default from `Perm::Bypass` to `Perm::AcceptEdits` for new `ui.json` files. Backwards-compatible serde stays intact (`"bypass": true` and `"perm": "bypass"` still deserialize as `Perm::Bypass`). `Bypass` stays 1 click away with an explicit risk hint.
3. **PR click & `View` defaults (`J1-08`, `J1-05`):** Plain click on a PR opens the built-in PR Viewer; modifier (`Alt`/`Ctrl+Click`) opens the external browser (keep `pr_viewer_mod` in `ui.json`). Default `View` for `claude` stays `Terminal`, with an explicit `Terminal | Feed` control on step 1 of `New session`.
4. **Run gate decision bar (`Brief 1` / `J6-01`):** Single `Approve [Enter]` / `Reject…` bar lives in `status_strip` (always reachable on `Now`, `Docs`, and `History`). `Panel::Gate` when `!card` shows `Not verified`, matched handoff (`pv::gate_handoff` with labeled fallback to latest `handoff-*`), and `Open <step> terminal`. `Queue` peek (`card == true`) retains its own action buttons.
5. **Today inline recovery (`Brief 4`):** Inline `Restart` on `Today` (`Needs you`) restarts in place and keeps the user on `Today`.

---

## Architecture, Constraints & Known Pitfalls

- **Crates:** `crates/ui` primarily; optional unit test in `crates/core` verifying `self.hold()` on gate entry. Zero changes in `crates/daemon`, `crates/protocol`, or `crates/sys` (`ARCH-01..03`).
- **Frozen `ui.json` (`crates/ui/src/persist.rs`):** Never remove or rename serialized fields (`ARCHITECTURE.md` §2.2). When changing defaults in Wave 4, update pinned tests (`persist_tests.rs:219` `read("{}")`, `persist_tests.rs:275` `pr_viewer_mod`), `skip_serializing_if`, and `modal/launch.rs:412` fallback (`_ => Perm::AcceptEdits`).
- **Design system (`docs/ui/SYSTEM.md`):** All colors and sizes live in `crates/ui/src/theme.rs` (guarded by `theme::tests::tokens_stay_in_their_owners`, located in `protoagent_ui_lib` — run with `cargo test -p protoagent-ui --lib tokens_stay_in_their_owners`). No new key hints in header/rail/PR chrome; no per-second ticking timers (`SYSTEM.md` §9).
- **UI snapshots:** Waves touching rendered UI delete stale baselines in `crates/ui/tests/snapshots/*.png`, rerun `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`, and inspect every changed PNG before committing.
- **Fixture note (`run-gate-unverified`):** `core/src/pipeline/next.rs:1087-1091` already calls `self.hold()` on gate entry in real engine runs; `144h 36m of 4h` in `run-gate-unverified-tiny-skia.png` came from `held_since` being omitted in `crates/ui/src/main_tests/snapshots/remote.rs:686-690`. Keep the UI fallback defensive AND fix the snapshot fixtures.
- **Runner note (macOS Bash 3.2):** `scripts/run-epic-stack.sh` line 45 uses `mapfile -t`, which fails on macOS `/bin/bash` 3.2.57 (Bash 4+ required). Run waves individually with `protoagent run feature-wave --task-file ...` or via a portable loop until `run-epic-stack.sh` is updated.
- **Non-goals:** No protocol v2/v3 wire changes, no daemon changes, no IDE editor expansion, no changes to `core::pipeline::next` real-run deadline math (`next.rs:1414-1420`), and no automatic PR merging.

---

## Wave-by-Wave Implementation Blueprint

### Wave 1 — `fix(ui): fix fleet PR routing, Today recovery actions, and empty PR Inspector` (Opened: PR #974)

- **Status:** Opened in [#974](https://github.com/protoagent/protoagent/pull/974) (`31e58c04`).
- **Changes:**
  - `J1-03` (`C1`): Carry owning `NodeId` and `workdir` through `for_me()` in `crates/ui/src/views/home.rs`.
  - `J1-02` (`C2`): Contextual inline CTA (`New session` / `Add project`) on empty `Today` (`No sessions yet`).
  - `Brief 4` (`C3`): Contextual right-aligned action in `Var::Queue` (`crates/ui/src/components/session_row.rs`), `SessionMsg::Restart` in place for `Error` on `Today` and `Queue` (`crates/ui/src/views/queue.rs` replaces dead `Msg::Noop`).
  - `Brief 2` (`C4`): Add `k.is_pr()` to `is_wide_tab` in `show_inspector` (`crates/ui/src/views/mod.rs`), preserving Inspector visibility when split beside a session pane.
- **Criteria:**
  - `C1`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui home`
  - `C2`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C3`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C4`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui inspector_hidden`

### Wave 2 — `fix(ui): consolidate Run gate actions, protect live runs, and open TOML in built-in editor`

- **Status:** Pending
- **Changes:**
  - `Brief 1` / `J6-01` (`C5`, `C6`):
    - Keep a single `Approve [Enter]` / `Reject…` bar in `status_strip` (`crates/ui/src/views/run/workspace.rs:155-184`), always reachable on `Now`, `Docs`, and `History`.
    - Remove duplicate `Approve` / `Reject…` buttons from `Panel::Gate` when `!card` (`crates/ui/src/views/run.rs:682-732`), preserving `Queue` peek buttons when `card == true` (`crates/ui/src/views/queue.rs:413`).
    - Unify handoff resolution to match `pv::gate_handoff` with a clearly labeled fallback to latest `handoff-*` when missing.
    - Add defensive `StepState::Gate { since }` hold fallback in `crates/ui/src/pipeline_view.rs:488-496` when `run.held_since` is empty.
    - Populate `held_since` / `run.now` in `run_gate_unverified` / `aborted_feature_wave` fixtures (`crates/ui/src/main_tests/snapshots/remote.rs:686-690`).
    - Add a unit test in `crates/core/src/pipeline/` verifying `self.hold()` is called on gate entry.
  - `J6-03` (`C7`): Remove `Kind::Danger` `Delete run…` from live (`Running`/`Waiting`/`Paused`) run headers (`crates/ui/src/views/run.rs:181`); show only on finished runs or inside an overflow menu.
  - `J6-05` (`C8`): Route `Edit TOML` (`crates/ui/src/views/run.rs:861-870`) to built-in `EditorMsg::OpenOn` (with `← Pipelines` return) instead of `WindowMsg::OpenUrl`, and display the parse error summary for `invalid TOML`.
  - `J6-04` (`C9`): Surface a compact failed-step error tail plus `Retry`/`Skip` actions on `Failed` runs (`run-findings`).
  - `J6-11` (`C9`): Remove the redundant `Run steps` card under `Runs` on the `Pipelines` tab.
- **Criteria:**
  - `C5`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C6`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui pipeline && env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-core --lib pipeline`
  - `C7`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C8`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui`
  - `C9`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`

### Wave 3 — `fix(ui): deduplicate Headless Feed Edit diff with pending permission cards`

- **Status:** Pending
- **Changes:**
  - `Brief 3` (`C10`): Pair pending `Item::Permission` with `Item::Tool` via existing `Feed::index.perm_tool_idx` (`crates/ui/src/views/feed/mod.rs:228-231`, `730-779`, `1172-1275`; `crates/ui/src/views/feed/permission.rs:88-98`). Collapse paired `Item::Tool` to a 1-line header while pending so only `Allow Edit?` shows the diff, preserving `toggled` identity, inline `Edit` mode, and post-`Allow` settled expansion.
  - `Brief 3` (`C11`): Omit misleading 1-based line numbers on pending `Edit` previews lacking `structuredPatch` (`crates/ui/src/views/feed/diff.rs:74-86`, `218-262`); keep line 1 numbering for `Write`. Add a matched-`tool_use_id` snapshot test in `crates/ui/src/main_tests/snapshots/terminal.rs`.
- **Criteria:**
  - `C10`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C11`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui feed`

### Wave 4 — `feat(ui): safer launch defaults, clearer New session controls, and unified Add project`

- **Status:** Pending
- **Changes:**
  - `J1-01` (`C12`): Change `Perm::default()` to `Perm::AcceptEdits` (`crates/ui/src/persist.rs:598-615`, `crates/ui/src/modal/launch.rs:412`, `crates/ui/src/persist_tests.rs:219`); keep backwards-compatible deserialization for `"bypass": true`/`false` and `"perm": "bypass"`. Keep `Bypass` 1 click away with a clear risk hint.
  - `J1-05` / `J1-09` (`C13`): Replace the cyclic `Permissions` chip and ambiguous single `Terminal` toggle in `crates/ui/src/views/fleet/new_session.rs:319-348` with explicit selectors (`Terminal | Feed` on step 1, discoverable `Sandbox`, compact `Model` picker without ragged multi-line wrapping).
  - `J1-04` (`C14`): Unify `Add project` (`projects-tiny-skia`, `projects-create-tiny-skia`): system folder picker locally, remote folder browser on fleet nodes, explicit warning/init hint on directories without `.git` or `.protoagent/`.
  - `J1-07` / `J1-08` (`C15`): Make plain click open the built-in PR Viewer and modifier click open the external browser (`crates/ui/src/app/prs.rs:161-195`, `crates/ui/src/views/settings.rs:164`, `crates/ui/src/persist.rs:494-500`, `crates/ui/src/persist_tests.rs:275`), keeping `ui.json` compatibility. Add an explanatory sublabel on `Settings -> Desktop notifications` noting experimental `waiting` misfires.
- **Criteria:**
  - `C12`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui persist`
  - `C13`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C14`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C15`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui persist && env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`

### Wave 5 — `feat(ui): add pipeline stall warnings, Studio polish, and sync UI specs`

- **Status:** Pending
- **Changes:**
  - `J6-02` (`C16`): Show an explicit over-budget/stall warning when active `elapsed > max_minutes` (excluding human-gate held time) and display a compact inline stdout/stderr tail for running steps in `Now`.
  - `J6-07` / `J6-08` (`C17`): In Step Inspector (`crates/ui/src/pipeline_studio.rs`, `crates/ui/src/views/run.rs`), document `Join` group scope, disable `Save` when there is no diff, and warn if saving pauses an active run for re-trust. In `Roles`, warn before `Play` on roles with `missing` refs and link broken pills to `Config` creation/editing.
  - `J6-10` / `J1-10` (`C18`): Middle-truncate project paths (`…/cancore/meta`), show `+N ›` overflow indicator on 6+ step pipeline graphs, and strengthen the `Projects` modal backdrop scrim.
  - `J6-06` / `J1-06` (`C19` — Close-out): Unify the `Config` tab model and `tab_count` vs sidebar `Integrations` count (`crates/ui/src/views/project.rs:66-110`, `crates/ui/src/views/project/config.rs:34-49`). Update all `docs_targets` below and run full CI checks.
- **Criteria:**
  - `C16`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C17`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui pipeline_studio && env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C18`: `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --lib tokens_stay_in_their_owners && env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`
  - `C19`: `./scripts/arch-check.sh && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && env -u CLAUDE_CODE_SESSION_ID cargo test --workspace`

---

## Docs to Update on Close-out

- `docs/ui/SPEC.md` (`headless_steps: true` default, 4 project tabs with `History` inside `Sessions`, unified `Config` model, `Today` inline recovery, PR Viewer plain-click default, `Perm::AcceptEdits` default)
- `docs/ui/SYSTEM.md` (`Var::Queue` inline action rule and `Run` gate `status_strip` ownership)
- `docs/components/ui.md` (`show_inspector` rule including `k.is_pr()` and PR click modifier behavior)

---

## How to Execute Waves 2–5 Later

- **Via `feature-wave` pipeline (one wave at a time):**
  ```sh
  protoagent run feature-wave --headless --task-file .protoagent/changes/ux-product-pass/wave-2.md
  ```
  (Pass `--trust` only after confirming the pipeline scripts.)
- **Via `/rust-engineer` directly:** open a fresh `git worktree` from `origin/main` (after merging prior wave or stacked on it), implement the wave's bullets above, re-record and inspect changed PNG baselines, run the wave's `verify` commands + `./scripts/arch-check.sh` + `cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` + `cargo test --workspace`, and open a PR.
- **Close-out:** after Wave 5 merges, delete `.protoagent/changes/ux-product-pass/` so `docs/` remains the single source of truth.
