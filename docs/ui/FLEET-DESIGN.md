# Fleet UI Design (M6, Stages 4–6)

Mockup: `docs/ui/mockup/fleet.html` (the top bar switches states, `#name` in the URL hash does too).
Foundation — `docs/ui/SYSTEM.md` and `b4.html`: `:root`, fonts, and all component classes are copied
from `b4.html` unchanged. Transport and boundaries — `docs/components/fleet.md` (M6 plan).

## Decisions

1. **Node is the top level of the rail.** Tree `node → project → session`. Node header (NodeHeader)
   — StateMark + monospace hostname (it is an identifier) + reason on the right if the node is
   unhealthy. The local machine is a node just like any other, labeled `this machine`, to keep a single
   code path (fleet.md, "Local node"). Ctrl 1–0 numbers run across all nodes.
2. **The rail does not show machine metrics.** Per § 6, the rail owns "where am I and in what state".
   CPU/RAM/disk/load, latency, version, GitHub token source live on the node screen, reached by
   clicking the node header. In the app header, instead of `daemon · 36 MB` — `● 3 of 4 nodes`; clicking
   jumps to the worst node.
3. **Node color follows the "hue = state" rule.** `--ok` ● — connected; `--err` ◆ — only
   when I am needed (auth failed, outdated); anything transient or expected (connecting,
   reconnecting, offline) — neutral `·` `--done` and gray word. A laptop going to sleep should
   not turn red.
4. **A dead node dims only itself.** Its projects and sessions in the rail and the table on the node screen —
   `opacity .5` (same technique as `.app.offline` in B4); the node header stays high-contrast and
   says why. Sessions show `last known` instead of age. Sessions of a dead node are excluded from
   `needs_me`: their prompts cannot be answered right now, so the header counter does not lie.
5. **Where a session runs** — `gpu-box · 64 ms` pill in the terminal pane header (in place of
   CPU/RAM; remote session resources and worktree path are in the Resources tab) and an `18×18`
   node badge stacked vertically under the agent emblem in the inspector header (or in the top-right
   corner of the session summary). Both show a `"Runs on <host>"` tooltip on hover and open the
   node screen on click. PRs are labeled `via gpu-box`: the node computes them with its own token.
6. **Offline nodes & tunnel drop mid-session.** A cold-start failure parks the node in `offline`
   immediately with no background SSH polling; a drop of a live tunnel waits 3 s for one quiet
   grace retry, then parks in `offline` until the user explicitly presses `Connect` (in the node
   screen header, the pane card, or `Ctrl+P`). The rail stays a calm full-width status navigator
   (no inline `Connect` button); the node screen hides live-only controls (`Sessions allowed`,
   `Stop sessions`, `Open shell`) while offline, promotes `Connect` to its header (available on
   both `Overview` and `Agents`), and shows a compact single-row last-seen/error strip below the
   tabs. Inactive tabs belonging to offline nodes are parked behind one quiet trailing `N offline`
   chip in the tab strip (click opens the node screen) and automatically return to their positions
   once the node reconnects; `Ctrl+Tab` and closing a live tab skip parked offline tabs. If an
   offline node's tab is active, output freezes under a scrim with a calm card
   (`"<host> is offline"`, last seen + concise SSH error, `"Typing is paused until reconnected."`,
   and `Connect` / `Node details` / `Close tab`). Input into the pane is disabled meanwhile (we
   state this explicitly). After reconnect — toast
   `Back on <host> · screen restored, 2.1 MB of output skipped` (honest about `Gap`, see
   contradiction 4 in fleet.md: "screen is restored", not "gapless log").
7. **Adding a node — a dialog, not a wizard.** Single field `SSH host` + suggestions from
   `~/.ssh/config` (already added ones are disabled). The check shows 4 steps
   (`ssh`, `node-info`, protocol version, GitHub token) and stops at the first failure with
   one reason and one command. protoagent **never accepts a host key itself** (BatchMode,
   known_hosts untouched): we show the fingerprint and "Open shell: ssh host", where the user
   answers `yes` themselves. No password prompts — agent keys only.
8. **Node actions**: `Open shell` — button on the node screen, the rest in the `⋯` menu: Restart
   daemon (sessions pause and resume — daemon is crash-only), Reconnect tunnel (new
   ssh, nothing restarts on the node), Copy ssh target, Remove node. Removal is reversible
   (nothing is deleted on the node, sessions keep running), so the button is a normal primary, not a
   danger exception in `EXCEPTIONS`.
9. **New session** — single "project on node" list with filter; current project preselected; in the
   `Where` bar, live clickable nodes come first, followed after a subtle divider by unreachable
   nodes as borderless dimmed labels with a hollow ring and a hover state tooltip (no repeated
   `offline` text; error states keep the red diamond); remote nodes show CPU/RAM load to pick a free
   machine. The button names the node: `Start on build-01`.

## Node States

| State | Word | Mark | Rail | Node screen | Sessions | Action |
|---|---|---|---|---|---|---|
| connected | connected | ● `--ok` | normal | live gauges | live | — |
| connecting | connecting | · `--done` | normal, word on right | gauge skeleton | — | Cancel |
| reconnecting | reconnecting | · `--done` | dimmed | Header `Connect` + compact strip: single grace retry in N s | last known, input paused | Connect |
| offline | offline | · `--done` | dimmed | Header `Connect` + compact strip: last seen, ssh error | last known; inactive tabs parked behind `N offline` chip | Connect |
| auth failed | auth failed | ◆ `--err` | dimmed, `--err-t` word | StateBlock error: ssh output + `ssh-copy-id` | last known | Test again |
| version mismatch | outdated | ◆ `--err` | dimmed, `--err-t` word | StateBlock error: versions + update command | last known | Copy command, Test again |
| no GitHub token | — (node is healthy) | ● `--ok` | normal | StateBlock: `gh auth login` on node | live, PRs empty with reason | — |

Check states when adding: ssh config (suggestions) · testing · success · no protoagent
(install command and PATH for non-interactive ssh) · unknown host key · permission denied.

## Components

Reused unchanged: StateMark, StateWord, SessionRow (compact / standard / header),
Row, StateBlock (empty / error), Card, Button / IconButton, Kbd, Field, `.lsum` pill,
`.ov` overlay with `.foot` hints, scrim, Toast, inspector tabs, `.tbl`, rail `.pgrp/.ph`.

New (B4 tokens only, **no** new tokens):

| Component | What | Why not an existing one |
|---|---|---|
| NodeHeader (`.nh`, `.ngrp`) | node row in rail, one level above `.ph` | `.ph` has no StateMark or reason; a node is system state, not a project |
| Gauge (`.gauge`, `.bar`) | label · value 15/600 · 3px bar · caption | same bar as resources in SessionRow, extracted from `.sr.s` into a shared class |
| NodeFacts (`.facts`) | facts line under gauges | — |
| NodeGlyph (`node_glyph`) | node icon from `NODE_ICONS` (or first letter of name) before session name in tab, in `H_CTL_S` cell in pane header, in NodeHeader, and in the inspector corner badge (with hover tooltip); state word next to it when node is not live | `.where` pill with identifier took up space in tabs; emojis depend on system fonts |
| PaneHold (`.pane .hold`) | scrim inside pane + card | a global scrim would cover live panes too |
| Dialog (`.dlg`) | `.peek` frame 560 wide with header and footer | peek is bound to a session |
| Step (`.step`) | verification step row | — |
| Menu (`.menu`) | popover from Row | in B4, row menu existed only in code |

Extension of rule § 1: `--ok` is now allowed in a node's StateMark (rail, node screen, verification
steps), not just in the header. In `theme::tests::tokens_stay_in_their_owners`, this means
adding NodeHeader/Step to the owners of `OK`.

## Keyboard

No new global keys (`keys.md`: one key — one action, O is not used).
Alt ↑↓ and Ctrl 1–0 traverse across nodes; Enter on a node header opens its screen. Node commands —
in the Ctrl P palette: `Add node`, `Open shell on <node>`, `Restart daemon on <node>`,
`Reconnect <node>`, `Remove node <node>`. In dialogs: ↑↓ — select, Enter — test / start,
Tab — to agent, Esc — close.

## Questions — Resolved (verified against code 2026-11-07)

All five closed as recommended:

1. **Node level with a single local node** — hidden: rail matches B4, node level
   appears with the first remote node (`App::has_fleet`, `crates/ui/src/app/fleet.rs`;
   `views/rail.rs`).
2. **Pane input during reconnect / offline** — blocked: output freezes under scrim, calm card
   "<host> is offline … Typing is paused until reconnected" with `Connect`, `Node details`, and
   `Close tab` (`views/fleet.rs`, `views/terminal.rs`). Inactive offline tabs park behind a
   trailing `N offline` chip in the tab strip (`app/panes.rs`, `views/terminal.rs`), and the node
   screen header owns the Primary `Connect` action (`views/fleet/node.rs`).
3. **Dead node sessions and `needs_me`** — excluded (`views/rail.rs`); when a node goes down with
   waiting sessions — an event and one notification (`node_changed`, `app/fleet.rs`).
4. **Dedicated hotkey "to node" / "open shell"** — none, palette only (Nodes section,
   `app/palette.rs`).
5. **Machine metrics** — node screen has `Overview` · `Agents` tabs (`views/fleet/node.rs`).
   `Overview` always shows the compact 2-line bare telemetry strip (`telemetry_strip`): CPU/RAM/Disk
   (with 40 px inline fill bars) and Load when the node reports them, node facts (`latency`, `up`,
   `daemon`, `gh` with green check when authenticated) below, followed by the responsive `Projects`
   card grid (`Add project` in its header; cards show a settings gear when project config or
   `.env.proto` plugin tokens are present) and `Recent sessions` with a `Project` column.
   `Agents` (`views/fleet/agents.rs`, Variant C2 — client-first, added to `OK_MARK_OWNERS`) shows a
   `216px` left sidebar of CLI clients (`claude`, `agy`, `codex`, `opencode`, `shell`) with live
   installed dots and item counts, a `Refresh` button, and a right detail pane featuring the
   selected client's header card (`Open config`), a `components::seg` filter (`All · N` plus
   non-empty categories), and that client's user-level (`~`) instructions, multi-file skill bundles,
   hooks, settings, MCP servers, and `~/.protoagent/agents.d/*.toml` profiles.
