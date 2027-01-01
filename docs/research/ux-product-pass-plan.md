# UI & UX Unified Roadmap: B5 Visual Craft, UX Polish & Curated Themes

**Status:** Saved roadmap (not yet started for Stages 1–3) — `ux-product-pass` Wave 1 merged in PR [#974](https://github.com/protoagent/protoagent/pull/974); Waves 2–5 pending.  
**Updated:** 2027-01-01 (consolidated from 2026-12-30 `ux-product-pass` plan)  
**Origin:** 2026-12-30 `/product audit` (`J1`, `J6`) + 4 `/product brief` -> `/design` handoffs (`Run`, `PR Viewer`, `Headless Feed`, `Today`), unified with the 2027-01-01 `/product` visual craft & theming evaluation (**Variant B**: AAA default first + curated runtime themes, rejecting a freeform UI style builder).

---

## References & Local Pack

- **Completed prerequisite PRs:**
  - `ux-product-pass` Wave 1: [#974](https://github.com/protoagent/protoagent/pull/974) (`fix/ux-wave-1-today-pr-inspector`, commit `31e58c04`) — `C1`–`C4`
  - Shell baselines to build on (do not blindly revert): [#958](https://github.com/protoagent/protoagent/pull/958) (`pane_head` redesign with 28px mark, origin chips, and tag accent), [#976](https://github.com/protoagent/protoagent/pull/976) (unified macOS titlebar & icon-only header brand), [#978](https://github.com/protoagent/protoagent/pull/978) (unified macOS header aligned with traffic lights & double-click zoom)
- **Local `/epic-spec` pack (gitignored per `ARCH-05`):** `.protoagent/changes/ux-product-pass/` (`spec.md`, `contract.json`, `wave-1.md`..`wave-5.md`)
- **Binding UI/architecture docs:** [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md), [`docs/ui/SPEC.md`](../ui/SPEC.md), [`docs/ui/SYSTEM.md`](../ui/SYSTEM.md), [`docs/components/ui.md`](../components/ui.md), [`docs/IDEAS.md`](../IDEAS.md)

---

## Strategic Thesis & Scope Discipline

`protoagent` currently feels utilitarian compared to AAA developer tools (Linear, Zed, Raycast) because of accumulated visual noise (nested `LINE_2` wireframe borders, harsh `#edeef0` primary buttons, ubiquitous rail truncation) and redundant shell chrome — not because users lack a custom color-picker UI. Adding a freeform style builder on top of the current B4 layout would push design work onto the user while paying a heavy refactor and contrast-maintenance tax across `83` files (`396` `theme::` references in `crates/ui/src/`). The minimal, high-leverage sequence is to first land **B5 visual craft and shell cleanup** as an AAA default (Stage 1), then layer the pending behavioral fixes from **`ux-product-pass` Waves 2–5** directly on top of B5 (Stage 2), and finally introduce a **runtime `Palette` with 4–6 curated themes plus terminal font/ANSI presets** once `Settings` stabilizes (Stage 3). Serializing these three stages avoids parallel merge conflicts and repeated re-recording of ~90 UI snapshot PNGs.

### Non-Goals

- No in-app freeform CSS/theme builder or per-slot color-picker UI (optional user TOML themes are deferred to a demand-gated Stage 4).
- No `crates/daemon`, `crates/protocol` (v2/v3 wire), or `crates/sys` changes (`ARCH-01..03`).
- No continuous/timer-driven animations (`SYSTEM.md` §9; `iced_wgpu` lacks dirty-region tracking).
- No IDE editor sprawl, decorative drop shadows/glows that break hue-as-state discipline (`SYSTEM.md` §1), or automatic PR merging.
- No changes to `core::pipeline::next` real-run deadline math (`next.rs:1414-1420`).

---

## Master Roadmap Overview

| Stage | Status | Owner / Route | Est. PRs | Scope |
|---|---|---|---|---|
| **Done** | Merged | — | — | `ux-product-pass` Wave 1 (`#974`), `pane_head` redesign (`#958`), unified macOS header (`#976`, `#978`), `/wave-run` skill (`#985`) |
| **Stage 1** | Pending | `/design` -> implementation PRs | 1–2 PRs | **B5 Visual Language & Shell Cleanup**: tonal surface ladder, fewer wireframe borders, calm primary buttons, decluttered rail & wider titles, unfocused split dimming (`IDEAS.md` #23), lighter `tab strip + pane_head` hierarchy preserving `project`/`node` chips, `Today` & `Project` deduplication |
| **Stage 2** | Pending | `ux-product-pass` Waves 2–5 (`feature-wave` / `/rust-engineer`) | 4 PRs | **Behavioral & Flow Polish** layered directly on B5: Run gate dedup & live-run safety (Wave 2), Headless Feed Edit diff dedup (Wave 3), safer `Perm::AcceptEdits` defaults & unified `Add project` / PR Viewer click (Wave 4), stall warnings, Studio polish & doc sync (Wave 5) |
| **Stage 3** | Pending | `/epic-spec` -> implementation PRs | 2–3 PRs | **Curated Runtime Themes & Terminal Typography/Palettes**: migrate `crates/ui/src/theme.rs` from `pub const` (83 files / 396 refs) to a runtime `Palette` preserving `tokens_stay_in_their_owners`; ship 4–6 contrast-verified presets (incl. Light + `System` auto-switch) in `Settings -> Appearance`; add terminal font family & ANSI 0–15 presets in `Settings -> Terminal & Feed` (`IDEAS.md` #25) |
| **Stage 4** *(Deferred)* | Demand-gated | `/epic-spec` | 1 PR | Optional user-supplied `~/.protoagent/themes/*.toml` loader (Zed/Ghostty model) only if real user demand appears after Stage 3 |

---

## Stage 1 — B5 Visual Language & Shell Cleanup (`/design` Handoff Brief)

- **Journey & screens:** Core shell (90% daily screen time) — `Today`, `Project -> Sessions`, `Rail`, `Header`, `Terminal Split`, `Headless Feed` action cards.
- **Evidence inspected:**
  - `crates/ui/tests/snapshots/home-tiny-skia.png`
  - `crates/ui/tests/snapshots/project-tiny-skia.png`
  - `crates/ui/tests/snapshots/terminal-split-tiny-skia.png`
  - `crates/ui/tests/snapshots/feed-pane-tiny-skia.png`
  - `crates/ui/tests/snapshots/settings-appearance-tiny-skia.png`
  - `crates/ui/tests/snapshots/pr-viewer-overview-tiny-skia.png` *(positive baseline — stronger craft than the shell)*
  - `crates/ui/tests/snapshots/feed-focus-plan-tiny-skia.png` *(positive baseline — cleaner hierarchy and air)*
  - `crates/ui/tests/snapshots/files-browser-split-tiny-skia.png`
- **Not covered by snapshots (check live before closing Stage 1):** live `wgpu` terminal text rendering, native macOS unified header with traffic lights, hover/focus feel, narrow windows, and cold onboarding.

### 6 Concrete Visual & Shell Targets

1. **Surface ladder instead of box-in-box wireframe borders** (`home`, `project`, `settings-appearance`): replace nested `1px` `LINE_2` (`white 10.5%`) card outlines on neutral gray with a calibrated tonal surface ladder and ultra-subtle hairline dividers (`~5–7%`), relying on spacing and luminance lift rather than heavy bounding boxes.
2. **Calm primary button hierarchy** (`home`, `pr-viewer-overview`, `feed-pane`): replace glaring solid `#edeef0` white button blocks (`+ New session`, `All 171`, adjacent `nextest` + `Answer` in `Claude asks`) with refined, lower-glare primary/selected treatments (e.g., subtle top highlight or controlled surface contrast) so real attention signals (`1 error`, `1 ready`, `waiting`) win visual priority.
3. **Rail legibility & quiet default agent badges** (`home`, `project`, `terminal-split`): remove enclosing borders around project cards in the rail to reclaim `16–20px` of horizontal title width (reducing chronic truncation of long session names), and quieten repetitive orange Claude emblem squares when sessions share the default agent.
4. **Split focus clarity & lighter `tab strip + pane_head` hierarchy** (`terminal-split`): preserve the useful `project` and clickable `node` chips and 3px tag accent bar landed in PR `#958`, while visually lightening the combined `~85px` double header (clarifying tab `×` vs pane `×`) and adding subtle unfocused split dimming (`IDEAS.md` #23) so the focused pane reads immediately.
5. **`Today` & `Files` navigation deduplication** (`home`, `files-browser-split`, `project`): evaluate removing or demoting the right-hand `Projects` block on `Today` that duplicates the rail, keeping `Today` focused on attention & PRs; consolidate the redundant `Workspace -> Files` rail item alongside the project-level `Files` entry.
6. **`Project -> Sessions` tier-2 work context** (`project`): demote the default `CPU · RAM` column full of idle `0.0% · 346 MB` values (keep CPU/RAM when above warning thresholds and inside `Resources`), replacing that space with tier-2 operator context (latest outcome, diff `+N −M`, linked PR, or pending question).

### Exploration Format & Constraints

- **Side-by-side 3-direction exploration in `/design`:** render 3 distinct aesthetic directions on real snapshot fixtures for `Today`, `Project`, `Terminal Split`, and `Feed` (e.g., *ultra-clean graphite with tonal depth*, *warm restrained contrast*, *borderless airy minimalism*) so the owner picks the B5 direction visually before broad code changes.
- **Must preserve:**
  - `SYSTEM.md` §1: hue means state only (except documented PR `GH_*`, Feed `SYN_*`/`DIFF_*`, and agent emblem exceptions).
  - `SYSTEM.md` §9: zero continuous/timer-driven animations; hover/press/selection remain instant single-frame updates.
  - Existing PR `#958` `pane_head` utility (`project`/`node` chips, tag accent) and PR `#976`/`#978` macOS unified header compatibility.
- **Acceptance criteria:**
  - Normal, empty, error, multi-split, and narrow-window states stay scannable in `<2s` for `waiting`/`error`/`ready`.
  - All changed PNG baselines in `crates/ui/tests/snapshots/` are re-recorded and visually inspected.
  - Live `wgpu` terminal and macOS chrome verified manually.
  - `docs/ui/SYSTEM.md` updated to B5 rules in the landing PR(s).

---

## Stage 2 — `ux-product-pass` Waves 2–5 (Behavioral & Flow Polish)

Layer Waves 2–5 directly on top of the merged B5 visual foundation so no behavioral PR needs re-baselining against B4 and B5 separately.

### Clarified Decisions (Locked)

1. **Pack structure:** Single 5-wave plan `ux-product-pass` (5 independent PR-sized waves; Wave 1 merged).
2. **`Perm::default()` (`J1-01`):** Switch default from `Perm::Bypass` to `Perm::AcceptEdits` for new `ui.json` files. Backwards-compatible serde stays intact (`"bypass": true` and `"perm": "bypass"` still deserialize as `Perm::Bypass`). `Bypass` stays 1 click away with an explicit risk hint.
3. **PR click & `View` defaults (`J1-08`, `J1-05`):** Plain click on a PR opens the built-in PR Viewer; modifier (`Alt`/`Ctrl+Click`) opens the external browser (keep `pr_viewer_mod` in `ui.json`). Default `View` for `claude` stays `Terminal`, with an explicit `Terminal | Feed` control on step 1 of `New session`.
4. **Run gate decision bar (`Brief 1` / `J6-01`):** Single `Approve [Enter]` / `Reject…` bar lives in `status_strip` (always reachable on `Now`, `Docs`, and `History`). `Panel::Gate` when `!card` shows `Not verified`, matched handoff (`pv::gate_handoff` with labeled fallback to latest `handoff-*`), and `Open <step> terminal`. `Queue` peek (`card == true`) retains its own action buttons.
5. **Today inline recovery (`Brief 4`):** Inline `Restart` on `Today` (`Needs you`) restarts in place and keeps the user on `Today`.

### Architecture, Constraints & Known Pitfalls

- **Crates:** `crates/ui` primarily; optional unit test in `crates/core` verifying `self.hold()` on gate entry. Zero changes in `crates/daemon`, `crates/protocol`, or `crates/sys` (`ARCH-01..03`).
- **Frozen `ui.json` (`crates/ui/src/persist.rs`):** Never remove or rename serialized fields (`ARCHITECTURE.md` §2.2). When changing defaults in Wave 4, update pinned tests (`persist_tests.rs:219` `read("{}")`, `persist_tests.rs:275` `pr_viewer_mod`), `skip_serializing_if`, and `modal/launch.rs:412` fallback (`_ => Perm::AcceptEdits`).
- **Design system (`docs/ui/SYSTEM.md`):** All colors and sizes live in `crates/ui/src/theme.rs` (guarded by `theme::tests::tokens_stay_in_their_owners`, located in `protoagent_ui_lib` — run with `cargo test -p protoagent-ui --lib tokens_stay_in_their_owners`). No new key hints in header/rail/PR chrome; no per-second ticking timers (`SYSTEM.md` §9).
- **UI snapshots:** Waves touching rendered UI delete stale baselines in `crates/ui/tests/snapshots/*.png`, rerun `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-ui --bin protoagent-ui snapshots`, and inspect every changed PNG before committing.
- **Fixture note (`run-gate-unverified`):** `core/src/pipeline/next.rs:1087-1091` already calls `self.hold()` on gate entry in real engine runs; `144h 36m of 4h` in `run-gate-unverified-tiny-skia.png` came from `held_since` being omitted in `crates/ui/src/main_tests/snapshots/remote.rs:686-690`. Keep the UI fallback defensive AND fix the snapshot fixtures.
- **Runner note (macOS Bash 3.2):** `scripts/run-epic-stack.sh` line 45 uses `mapfile -t`, which fails on macOS `/bin/bash` 3.2.57 (Bash 4+ required). Run waves individually with `protoagent run feature-wave --task-file ...` or via a portable loop until `run-epic-stack.sh` is updated.

### Wave 1 — `fix(ui): fix fleet PR routing, Today recovery actions, and empty PR Inspector` (Merged: PR #974)

- **Status:** Merged in [#974](https://github.com/protoagent/protoagent/pull/974) (`31e58c04`).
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

## Stage 3 — Curated Runtime Themes & Terminal Fonts/ANSI (`/epic-spec` Intake Brief)

Start only after Stage 1 (B5) and Stage 2 Wave 4 (`Settings` settled) are merged.

- **Plain-prose thesis:** Once the default B5 interface is genuinely refined, power users still spend 6–8 hours a day next to their editor and terminal and benefit from matching light/dark polarity and monospace preferences. Refactoring `crates/ui/src/theme.rs` into a compact runtime `Palette` (instead of a freeform style builder) unlocks 4–6 contrast-verified presets plus terminal font family and ANSI 0–15 palettes with bounded maintenance cost.
- **Scope:**
  - **Runtime `Palette` refactor:** migrate `crates/ui/src/theme.rs` from `pub const` colors (`83` files / `396` `theme::` call sites in `crates/ui/src/`) to a runtime palette accessor/struct passed or read cleanly per frame, keeping `theme::tests::tokens_stay_in_their_owners` intact.
  - **Curated UI themes (`Settings -> Appearance`):** ship 4–6 hand-tuned, contrast-checked presets (e.g., B5 default *Graphite*, *Warm Noir*, *Midnight*, *Paper Light*) plus `System` auto-switch following OS appearance.
  - **Terminal font family & ANSI 0–15 presets (`Settings -> Terminal & Feed`, `IDEAS.md` #25):** allow picking a system monospace font family (currently `term_font` stores size only) and built-in ANSI 0–15 terminal palettes independently of the app chrome.
  - **Frozen `ui.json` compatibility:** add new preference fields as optional with `#[serde(default)]` (`ARCHITECTURE.md` §2.2); older `ui.json` files default cleanly to the B5 dark preset.
- **Non-goals:**
  - No in-app color picker or freeform CSS/token editor.
  - No per-project/per-node theme overrides in Stage 3.
  - No font ligatures (deferred per `docs/IDEAS.md` due to per-cell glyph atlas complexity).
  - User-supplied `~/.protoagent/themes/*.toml` files remain deferred to **Stage 4** (only if real user demand arises).
- **Affected surfaces:** `crates/ui` only (`theme.rs`, `persist.rs`, `views/settings.rs`, `termw/metrics.rs`, `components/`, `views/`, snapshot fixtures).
- **UX acceptance criteria:**
  - Switching theme or ANSI preset updates all open windows instantly without restarting sessions or daemon.
  - `FG_3` and state tokens (`_T` variants) meet readable contrast on every curated preset (both Dark and Light), verified via automated contrast unit tests in `theme.rs`.
  - `theme::tests::tokens_stay_in_their_owners` and `views_have_no_colour_or_text_size_literals` pass with zero regressions.
  - Dedicated Light-mode and alternate-theme snapshot tests recorded and inspected alongside default B5 baselines.
  - Missing/uninstalled configured terminal font family falls back cleanly to embedded `JetBrains Mono` with an honest inline hint in `Settings`.

---

## Red-Team / Risk Register

1. **Painting over layout clutter (wrong ordering):** Running Stage 3 before Stage 1 would spend 1–2 weeks migrating `83` files in `theme.rs` while leaving nested borders, truncated rail titles, and noisy `0.0% · 346 MB` rows intact — the app would still feel unfinished. *Mitigation:* enforce strict order `Stage 1 -> Stage 2 -> Stage 3`.
2. **Eroding 2-second air-traffic-control clarity (`SYSTEM.md` §1):** Pursuing visual polish via decorative tints, colorful buttons, or unchecked Light/Dark presets blurs the instant distinction between `waiting`, `error`, and `ready` across 10–15 concurrent sessions. *Mitigation:* keep hue strictly tied to state and enforce automated contrast + ownership tests across every preset.
3. **Chasing web/macOS effects that fight `iced_wgpu`:** Competitors on native AppKit/GPUI rely on vibrancy blur, 120Hz micro-animations, and subpixel smoothing. `iced_wgpu` 0.14 has no dirty-region tracking (`SYSTEM.md` §9), so timer-driven effects burn CPU and look jittery. *Mitigation:* spend craft effort where `iced` excels — proportions, whitespace, typography, tonal depth, crisp SVG icons, and clean geometry.

---

## Docs to Update on Close-out

- `docs/ui/SYSTEM.md` (B5 surface ladder, button hierarchy, rail & `pane_head` rules in Stage 1; `Var::Queue` inline action rule and `Run` gate `status_strip` ownership in Stage 2; runtime `Palette` & curated preset contract in Stage 3)
- `docs/ui/SPEC.md` (`headless_steps: true` default, 4 project tabs with `History` inside `Sessions`, unified `Config` model, `Today` inline recovery, PR Viewer plain-click default, `Perm::AcceptEdits` default, Appearance theme & Terminal font/ANSI settings)
- `docs/components/ui.md` (`show_inspector` rule including `k.is_pr()`, PR click modifier behavior, runtime `Palette` ownership)
- `docs/IDEAS.md` (mark `#23` unfocused split dimming done after Stage 1 and `#25` terminal font/ANSI presets done after Stage 3)

## How to Execute Later

- **Stage 1:** Invoke `/design` with the Stage 1 brief above to generate 3 side-by-side visual directions on snapshot fixtures, pick one, then land B5 tokens, primitives, shell updates, and re-recorded snapshots.
- **Stage 2 (`ux-product-pass` Waves 2–5):** run one wave at a time via `/wave-run` or `feature-wave`:
  ```sh
  protoagent run feature-wave --headless --task-file .protoagent/changes/ux-product-pass/wave-2.md
  ```
  (Pass `--trust` only after confirming pipeline scripts.) Or execute via `/rust-engineer` in a fresh `git worktree` from `origin/main`, re-recording and inspecting changed PNG baselines, running each wave's `verify` commands plus `./scripts/arch-check.sh`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
- **Stage 3:** Invoke `/epic-spec curated-themes` using the Stage 3 intake brief above.
- **Close-out:** after Stage 2 Wave 5 merges, delete `.protoagent/changes/ux-product-pass/` so `docs/` remains the single source of truth.
