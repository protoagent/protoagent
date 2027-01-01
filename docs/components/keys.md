# Component: Configurable Keybindings

Related: `docs/ui/SYSTEM.md` §8 (key table), `components/macos.md` stage 4 (Cmd hotkeys).

Status: stages 1–4 done (#102, #103, #386) — action table, `linux`/`macos` presets,
`keys` in `ui.json`, editor in Settings → Keyboard shortcuts.

## Purpose

App keybindings are configured in config and Settings rather than hardcoded. OS presets
(Linux — Ctrl, macOS — Cmd) with user overrides on top of the preset.

## Decisions (2026-10-31)

| # | Question | Decision |
|---|---|---|
| K1 | Where to store | **`ui.json`**, `keys` field, alongside other settings |
| K2 | Families (↑/↓, 1–0, pane arrows, tabs) | **Split**: directions are separate actions (`session_next`/`session_prev`, `focus_left`/…); for digits, only the modifier is configurable |
| K3 | Multiple keys per action | **Yes, a list.** SYSTEM.md §8: "one key — one action" instead of "one action — one key" |
| K4 | Binding steals Ctrl+C/D/R/… from agent | **Warn** in the editor. Without Ctrl, Alt, or Cmd in terminal, a binding never fires |

## Model

- **`Action`** — a single table for all actions (46). The enum, `ALL` order, and config id are
  declared by one `actions!` macro, so an action cannot be omitted from `ALL` or lack an
  id. `Keymap` stores bindings in an array indexed by `Action as usize`: editing replaces the
  entry without duplicating or losing it. Covers table B4, former `HOTKEYS`, and the digit
  modifier. Each action has: config id (`snake_case`, stable), group, label,
  contexts (`Terminal`, `Screen`, `Queue`, `Peek`, `Pr`) — explicit rather than inferred from the label.
  `Queue` is separate from `Screen`: the overlay captures pane and tab keys, but not B4 keys.
- **`Chord`** = `{ctrl, alt, shift, cmd, key}`, `key` is a named key or character; for
  "modifier + digit", `key = Digit`. Config string form: `"Ctrl+Shift+J"`,
  `"Cmd+T"`, `"Alt+Up"`, `"Ctrl+Digit"`. Parsing and formatting are a single pair of functions with
  a roundtrip test.
- **Label** is built from `Chord` per OS: `⌘ ⇧ T` on macOS, `Ctrl ⇧ T` on Linux. Tooltips, `?`, and
  Settings print it; `key_of` returns `String`.
- **Matching**: a character typed with Shift (`?`) does not require Shift in the chord — same as before.
  Letter comparison is case-insensitive.
- **Layout.** Bindings are written in Latin and work under any keyboard layout: if a key press yields
  a non-Latin character (e.g., Russian layout), the US key at the same physical position is also
  checked (`keys_table::latin_key`). Ctrl passes through to the terminal the same way: Ctrl+С
  (Cyrillic `С`) sends `^C`, as in xterm and VTE. Latin layouts (Dvorak) keep their own letters;
  plain Cyrillic text input is unchanged.
- **Modifier-only actions** (link click, wheel, digit highlights) store a `Chord` with no key.

## Presets

- `linux` — current keys 1:1. First PR does not change behavior.
- `macos` — transformation of `linux`: for app keys Ctrl is replaced with Cmd, and Ctrl goes entirely
  to the agent. Mac-specific keys (`mac_own`): `⌘D` / `⌘⇧D` — splits, `⌘W` — close pane,
  `⌘⇧W` — close session (`close_session`), `⌘⌥←→↑↓` — pane focus
  (Option+arrows remain word jumps in the shell), `⌘⇧]` / `⌘⇧[` and Ctrl Tab — tabs,
  `⌘C` / `⌘V`. `⌘`-click on links. `logo()` is not encoded to the agent (`termw/input.rs:24,53`).
- Default preset follows `target_os`; another can be chosen via `keys.preset` in `ui.json` (selected in Settings).

## Config in `ui.json`

```json
"keys": {
  "preset": "macos",
  "bind": { "new_terminal": ["Cmd+T"], "session_prev": ["Alt+Up", "Ctrl+K"] }
}
```

- Chord: modifiers (`Ctrl`, `Alt`, `Shift`, `Cmd`) and key joined with `+`. Key is a letter,
  symbol, `Digit`, or a name from `NAMED`: `Up`, `Down`, `Left`, `Right`, `Space`, `Enter`, `Esc`,
  `Tab`, `PageUp`, `PageDown`, `Home`, `End`, `Delete` (`⌦` on Mac), `Insert`, `F1`…`F12`.
  Backspace clears a binding during capture, so it cannot be bound itself.
- `mouse` — link click and wheel step modifiers without a key (`"Alt"`, `"Ctrl+Shift"`);
  empty → preset (Ctrl on Linux, Cmd on macOS). Unparseable value or empty set →
  warning, preset stays; Shift → warning (taken by "Shift drag").
- Empty `preset` → by OS. `bind` — overrides only: an action in `bind` completely replaces the
  preset's keys; `[]` — unbound action.
- Unknown preset, action, or unparseable chord — entry is skipped, the action keeps its
  preset key, Settings (and stderr) shows a warning. UI does not crash.
- Overrides are applied together, then conflicts are checked (`Keymap::conflicts`): swapping
  two actions' keys works. An override that takes another action's chord falls back to the preset;
  between two overrides claiming the same chord, the lower one in the table yields.
- `keys` is stored as written (`KeysConfig`); UI preserves it unchanged.
- UI rewrites `ui.json` on any state change: manual edits while UI is running will be lost.
  There is no need to edit by hand — use the editor; if editing by hand, do so with the UI closed.

## Checks (Runtime and Tests)

- **Conflict** — the same chord on two actions in a shared context; checked by `Keymap::conflicts`
  using matching rules (a digit covers `Digit`, Shift is ignored on symbols; layout-dependent pairs
  like `/` and `?` are not caught). The editor rejects it and
  names the occupying action; from config — the preset wins, with a warning in Settings.
  Test: no preset has conflicts (formerly `no_key_does_two_things_in_one_context`).
- **Terminal**: a chord without Ctrl, Alt, or Cmd in `Terminal` context never fires (letters go to the agent).
- **Agent control keys** (`Ctrl+C/D/R/Z/L/A/E/U/W`, Ctrl+arrows) in `Terminal` context
  — warning "agent will not receive Ctrl+R" (K4).
- Letter O is unused (SYSTEM.md §8) — checked on presets; editor warns.

## Settings (`views/settings.rs` `shortcuts`, `app/keys.rs` `KeysMsg`)

- At top — preset ("This OS" / "Linux" / "macOS") and "Reset all" (clears `bind`),
  "Link click / wheel modifier" row (Preset / Ctrl / Alt / Cmd, `KeysMsg::Mouse`), and
  config warnings underneath.
- All `ALL` actions grouped by `Group` in table order; each has a button per chord, "+"
  and "Reset" if the action is in `bind`. Below — reference rows not in the table (link
  click, `OTHER_KEYS`).
- Clicking a chord (or "+") starts capture (`App::rebinding`): Esc — cancel, Backspace —
  remove this chord. Capture runs at the top of `handle_key`, so app shortcuts and Settings Esc
  do not fire during capture. Capture ends on leaving Settings or losing window focus.
  Key press → `Chord::from_press` (bare modifier — keep waiting; key not in
  `NAMED`, e.g., Backspace — rejected). For digit actions (`takes_digit`), only the
  modifier changes.
- The new chord list is checked for conflicts (`Keymap::conflicts`, only pairs involving this
  action); on conflict — rejected with a line under the action and a "Take over" button, state
  unchanged. "Take over" (`KeysMsg::TakeOver`) strips the conflicting chord from all overlapping
  actions (keeping their other chords) and applies the rejected one; all-or-nothing, validated on a
  candidate. The line names what was removed: "Ctrl B removed from «…»". Any other `KeysMsg` or
  leaving the page clears the pending chord. Otherwise `bind` is updated as a diff against the
  preset (matching preset chords removes the entry), `App::keys` is rebuilt from config, and
  `Keymap::warnings` (K4, "won't fire in terminal", letter O) appear as a line under the action.
  `ui.json` is written by normal save.
- Limitation: on macOS some system shortcuts (`⌘Q`, `⌘H`, `⌘Tab`, `⌘Space`) never reach iced
  and cannot be captured.

## Stages (One Stage — One PR)

| # | What | Behavior |
|---|---|---|
| 1 ✅ #102 | `Action` + `Chord` (parse, format), single table replacing `KEYS`/`HOTKEYS`, `linux` preset, explicit contexts, `Keymap` in `App`; digit highlights and palette close driven by action keys | unchanged, except `?`: Alt ↑ and Alt ↓ are two rows, reply in peek — `1–0`. Ctrl-click / Ctrl-wheel modifier and PR screen arrows/Esc remain in code for now |
| 2 ✅ #103 | `macos` preset default on macOS, per-OS labels (`⌃⌥⇧⌘` in Apple order, `Glyphs`); `Keymap::reserved` — app modifiers in terminal (Cmd everywhere, Ctrl ⇧ on Linux) are not forwarded to the agent even unbound; link and wheel modifier — `Keymap::mouse` | macOS: Cmd keys (part of stage 4 of `macos.md`) |
| 3 ✅ #103 | `ui.json` → `keys`: loading (`Keymap::from_config`), `bind` on top of preset, conflicts, warnings | keys from config |
| 4 ✅ #386 | Editor in Settings: capture, conflicts, warnings, reset, preset | configurable from UI |
