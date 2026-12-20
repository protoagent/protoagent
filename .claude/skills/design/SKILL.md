---
name: design
description: Interactive UI design work on protoagent - take a complaint or an idea about the interface, reproduce it on the snapshot fixture, render variants side by side, let the owner pick, check the pick live, then land it in code, tokens and the design system with re-recorded baselines. Run it from the Designer role.
---

# UI design

Work as `/rust-engineer`, follow CLAUDE.md and `docs/ui/SYSTEM.md` (the design system: it is
binding for code, its tokens live in `crates/ui/src/theme.rs` one to one). Talk to the owner in
Russian. The owner decides how it looks: you propose, render and recommend. You never pick for them.

## Tools

- **Snapshots** render the real `App::view()` headless on tiny-skia, without a daemon, a window or a GPU,
  in about 1 s after a build:
  `cargo test -p protoagent-ui --bin protoagent-ui snapshots` → the current render is always in
  `target/ui-snapshots/<name>-tiny-skia.png`, the baseline in `crates/ui/tests/snapshots/`.
  Tests: module `snapshots` at the end of `crates/ui/src/main.rs`.
- **Fixture** `crates/ui/tests/fixtures/live.json`: the real daemon's answers, fed through the
  app's own handlers, with "now" pinned. Re-record from the live daemon:
  `cargo test -p protoagent-ui --bin protoagent-ui record_live -- --ignored`. UI-only state
  (colour tags `tab_colors`, selection, open overlays, prefs) is set in the test itself.
- **Sheets**: `python3 -I .claude/skills/design/scripts/sheet.py OUT.png A=a.png B=b.png
  --crop x0,y0,x1,y1 [--cols N]`. Renders are 2x, so crop in physical pixels. Open a sheet for the owner
  with `xdg-open` in the background, and Read it yourself too.
- **Whole-UI scale** (Settings → Interface size) is a smaller logical viewport: `(1440.0 / s, 900.0 / s)`
  in `check`. The terminal font scales with it.

## Flow

1. **Intake.** Restate the problem in one line and find the code that draws it (views, components,
   tokens). Read the matching `SYSTEM.md` section. A request against a SYSTEM.md rule: say which rule,
   and that the doc changes too. If no task is given, ask in Russian what to improve; offer to start
   from fresh snapshots of every screen in `target/ui-snapshots/`.
2. **Worktree** from a fresh `origin/main` (other sessions edit the main checkout). One branch per
   design topic.
3. **Reproduce.** Make a snapshot show the problem on real data. Add a test when no screen shows it
   (e.g. `rail_tags`: tagged neighbours with the selection among them). Look at it and say what is wrong.
4. **Variants.** Make the knob a token or a `const` (no scattered literals), then render 2–4 variants
   plus the current one. For each, copy `target/ui-snapshots/*.png` to `scratchpad/<topic>/<V>/`.
   Build a sheet, crop it to the area in question, open it.
   Answer with a table (variant · what changes · what you saw), name the trade-offs (truncation, lost space,
   other screens), and give **your recommendation and why**. Wait for the pick. Combinations are fine.
5. **Live check** when the owner asks, or before a PR for anything spacing- or size-related:
   `cargo build --release -p protoagent-ui` in the worktree, start `target/release/protoagent-ui`
   detached. Warn the owner first: both windows share `~/.protoagent/ui.json` (widths, scale, tags), and a saved
   panel width overrides a new default.
6. **Land it.** Keep only the chosen variant: drop the switches, keep the tokens. New sizes and colours go
   in `theme.rs`, and SYSTEM.md (and SPEC.md where it shows the screen) gets the same values.
   Re-record the baselines (delete `crates/ui/tests/snapshots/*.png`, rerun), **look at every changed
   PNG**, and check that unrelated ones did not change (`git status`).
   Then run the CI gates: `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `env -u CLAUDE_CODE_SESSION_ID cargo test --workspace`.
7. **PR**: what changed and why, how it was chosen (variants, live check), what is not covered.
   Merge only when the owner says so. Before merging, resolve PNG conflicts as CLAUDE.md "UI snapshots" says.
   After the merge, remove the worktree with its `target` and the scratchpad renders.

## Design-system work

- A refactor that turns literals into tokens keeps the old values first. The snapshots must stay
  byte-identical (that proves the refactor), and only then do the values change.
- One hue means one state (SYSTEM.md §1). Selection, focus and structure are neutral: borders, `RAISED`,
  `OVERLAY`, and the `FG` ramp. Surfaces step `CANVAS` → `RAISED` → `OVERLAY`. Something selected on a
  `RAISED` card goes one step up.
- Key hints are gone from the header, the rail and the PR screen. The keys live in `?`.
  Do not add new ones.

## Limits

- Not covered by snapshots: the terminal (wgpu shader), the History tab (local files), pipeline runs
  (none in the fixture unless one was running when it was recorded), narrow windows, macOS. Say so in the PR.
- The comparison is exact and machine-independent: tiny-skia, bundled fonts that carry every UI
  symbol (`scripts/ui-fonts.sh`, guarded by `ui_glyphs_are_embedded`), and tests pin HOME, the host
  name and the Linux key preset. A diff on another machine is a real change: find what leaks.
- zsh: `set -- $v` does not split words, so pass variant values as separate arguments.
  `pkill -f <pattern>` matches your own shell when the pattern is in the command line, so kill by pid.
