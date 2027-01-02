# protoagent Design System (B4)

Reference: `docs/ui/mockup/b4.html`; built on the same foundation — `fleet.html` (nodes, `docs/ui/FLEET-DESIGN.md`) and `pipeline.html` (run graph). The rules below are mandatory for both the mockup and `crates/ui` (tokens map 1:1 into `theme.rs`). A value outside the tokens is a bug, not a style.

Origin: two UX audits on 2026-10-28 (B2 → B3 → B4). Systemic items S-1…S-9 from the follow-up audit are closed by these rules.

## 1. Color: Hue Means State Only

| Token | Meaning | Where Allowed |
|---|---|---|
| `--run` / `-t` / `-b` | agent is running | StateMark, StateWord, terminal progress bar |
| `--wait` / `-t` / `-b` | agent is asking me | StateMark, StateWord, terminal pane border (`wait_ring`: not question lines — that is the agent's TUI); bold `-t` — CPU / RAM above the configured threshold (default 25% / 1 GB) in the pane header and second rail line |
| `--ready` / `-t` / `-b` | agent finished, has a PR | StateMark, StateWord |
| `--err` / `-t` / `-b` | agent or system crashed | StateMark, StateWord, StateBlock error, daemon banner; bold `-t` — CPU / RAM above 2× the configured threshold in the pane header and second rail line |
| `--done` | session finished | StateMark |
| `--ok` | system healthy (daemon) | StateMark in header |
| `--pos` / `--neg` | diff lines | `+N` / `−N` only; muted so they do not read as state |

Everything else is neutral: selection (`--raised` + 2px `--fg` bar; in the rail — 3px left pill, border, and group badge, see § 3), focus (`--fg`), "unread", links, star, subagents, CPU (bar brighter than `--fg` only above 50% of machine capacity), launch settings risk (⚠ + `--decor` border). Branded-color exceptions are site icons in link rows (see Row in § 4) and agent emblems (`AGENT_CLAUDE` `#e08463`, `AGENT_AGY` `#9b8cfa`, `AGENT_OPENCODE` `#5ec4b6`, with a soft `11%` background; `shell` and `generic` use neutral `--fg-2`).

### 1a. Exception: PRs Look Like GitHub

PRs are read every day on github.com, so inside PR components (`.gh*`, stack bar `.pb-*`; "changes requested" in the bar uses an outlined segment since iced has no hatching), GitHub's palette, octicons, and wording are used — they do not need to be relearned (Jakob's Law). Outside these components, `--gh-*` tokens must not be used.

| Token | Meaning |
|---|---|
| `--gh-open` #3fb950 | open PR (`git-pull-request` icon), CI passed ✓, Approved |
| `--gh-merged` #ab7df8 | merged (`git-merge` icon) |
| `--gh-draft` #9198a1 | draft, Review required in the stack bar |
| `--gh-closed` #f85149 | CI failed ✗, Changes requested |
| `--gh-pending` #d29922 | CI running ●, New commits after review |
| `--gh-link` #4493f8 | PR title on hover |

PR row (like a GitHub list item): state icon · title 600 and CI icon · `#97 opened 20m ago by mikeshukshin · Changes requested` · right side has comments, reviewer avatars (circles with initials, no network images), and our action (Merge / Review / Send log / Open). List — `--r-m` border with dividers; PR screen — `"N Open / N Merged"` header. In a narrow inspector, the author is omitted and review status comes first.

PR Viewer (`views/pr_viewer/*`): solid `GH_*` state pill, branch pills (`base ← head`), 5-block diffstat bar, underline tabs with octicons and count pills (`Overview · Commits · Checks · Files · Status`), an Overview status/merge banner, framed cards with `OVERLAY` header bars, and a collapsible right sidebar (`Reviewers`, `Checks & Merge`, `Labels`, `Participants`) toggled by a quiet `ICON_PANEL_R` button in the tab bar. PR Viewer avatars are fetched asynchronously by the UI (`core::favicon::github_avatar`), cached in `~/.protoagent/avatars/`, circular-masked, and fall back to initials circles while loading, offline, or in snapshots.

**Verification:** in `crates/ui/src` this is enforced by `theme::tests::tokens_stay_in_their_owners`: state colors only in StateMark / StateWord / StateBlock / banner, `GH_*` only in PR components, `DIFF_*` and `SYN_*` only in `views/feed/*`, the shared diff and Markdown components, and (`SYN_*`) `views/prompt.rs`. Justified exceptions (irreversible action button, selection, and link in terminal) live in its `EXCEPTIONS` list.

### 1b. Exception: Headless Feed (diff, code and command highlighting)

Inside the headless feed (`views/feed/*`), code, Bash commands, `/slash` commands, `@file` mentions, and diff lines use a restrained syntax palette `SYN_*` (`SYN_KW`, `SYN_FN`, `SYN_STR`, `SYN_NUM`, `SYN_TYPE`, `SYN_COMMENT`, `SYN_OP`, `SYN_CMD_BG`, `SYN_FILE_BG`) and diff background tints `DIFF_*` (`DIFF_POS_BG`, `DIFF_POS_GUTTER`, `DIFF_POS_WORD`, `DIFF_NEG_BG`, `DIFF_NEG_GUTTER`, `DIFF_NEG_WORD`, `DIFF_HUNK_BG`). The send button and user-turn marker in the feed use the warm `AGENT_CLAUDE` accent. The `/command` and `@file` tokens look the same in the Pipelines task composer: its editor uses the feed's highlighter, and the completion popover both share (`views/prompt.rs`) uses `SYN_KW` and `SYN_FN`. Outside `views/feed/*`, `views/prompt.rs`, and the shared diff and Markdown components, `DIFF_*` and `SYN_*` tokens are forbidden.

Across rendered Markdown surfaces (Headless Feed, PR Viewer, and Files Preview), links use desaturated slate `MD_LINK` (`#8eaec9`) with soft resting underline `MD_LINK_UNDERLINE` (`rgba(142,174,201,0.42)`, full `MD_LINK` on hover in `SelectableRich`), inline code uses borderless `MD_CODE_BG` (`rgba(255,255,255,0.055)`) with `MD_CODE_FG` (`--fg-2`), and feed text selection uses `SELECTION_BG` (`rgba(142,174,201,0.22)`).

### 1c. Exception: Agent Config Entity Pills (`Config`, `Roles`, `Pipelines`, Role Drawer)

Inside project agent-configuration views (`views/project/config.rs`, `views/project.rs` role rows, `views/run.rs` pipeline entity rows, `modal/launch.rs` role drawer pickers), entity pills (`components::entity_pill` / `entity_pill_btn`) reuse soft `13%` fills from the existing `EXT_*` palette (`EXT_DOC` skills and instructions, `EXT_SHELL` hooks and scripts, `EXT_CODE` commands, subagents, and roles, `EXT_DATA` model, MCP servers, and scoped badges), `POS` for configured `.env.proto` integration status badges, and `ERR_B` / `ERR_T` (via `components::broken_pill`) solely for missing/broken entity references.

## 2. Typography

| Token | Size / Line | Purpose |
|---|---|---|
| `--t-cap` | 11 / 14 | subtitle under the name in session header (state, age, "why") |
| `--t-meta` | 13 / 17 | second line, labels, key hints |
| `--t-body` | 14 / 18 | body text, list titles |
| `--t-title` | 16 / 21 | card title |
| `--t-head` | 18 / 23 | name in session header (inspector, peek, terminal pane) |
| `--t-page` | 20 / 26 | screen title |

- Weights: 400 and 600. No others.
- Embedded `Geist` faces (`FONTS_SANS`): 400 Regular (`SANS`), 600 SemiBold (`SANS_SEMI`), 400 Italic (`SANS_ITALIC`), and 600 SemiBold Italic (`SANS_SEMI_ITALIC`). Prose emphasis and preview tab titles stay in `Geist`; `MONO_ITALIC` is reserved strictly for code comments.
- Text colors: `--fg` (#edeef0), `--fg-2` (#b0b4ba), `--fg-3` (#8b8d98, ≥4.8:1 on all surfaces). `--decor` and `--line*` are never text.
- Monospace font only for identifiers: paths, branches, commands, `#numbers`, hashes, key hints. States, counters, and times use sans with `tabular-nums`. Inline Markdown code uses regular `JetBrains Mono` at `0.90×` (`INLINE_CODE_SCALE`, never weight 700) in a borderless translucent pill (`MD_CODE_BG`, `MD_CODE_FG`).
- Section labels: `--t-meta` 600 `--fg-3`, sentence/normal case (no tracked all-caps).

## 3. Space and Shape

- 4px grid: `--s1` 4 · `--s2` 8 · `--s3` 12 · `--s4` 16 · `--s5` 24.
- Heights: compact row 34, standard 52, Row 44; header 48 (`H_HEADER`; macOS unified header 44, `H_HEADER_MACOS`, with `MACOS_TRAFFIC_LIGHTS_W` 88); controls 28, small 24.
- Icons (`theme.rs`): StateMark `MARK` 14 (terminal pane header `MARK_HEAD` 28, 2× `MARK`); octicons in rows `ICON_XS` 12 (inline badges) / `ICON_S` 16 / `ICON_M` 18, PR and issue state glyph `ICON_L` 20, link or file row badge `BADGE` 26 (site icon inside it — `ICON_S`), header icon-button glyph `ICON_BTN` 16 in a 28 box (`H_CTL`), below header `ICON_BTN_S` 14 in a 24 box (`H_CTL_S`), chevron ▼ ▶ in rail node and project headers `ICON_CHEV` 9. All chrome UI icons share a `1.75` stroke on a `24×24` grid.
- Icon buttons: SVG glyph only (`icon_btn` in header, `icon_btn_s` below), quiet style — no border or background, background on hover only. Text characters (+ ⋯ ☆ ×) are never buttons: they sit on the text baseline and mismatch in size. Panel toggles are also quiet: whether a panel is open is visible from the panel itself.
- Default widths: rail 300, inspector 310 (draggable, width persisted).
- Radii: `--r-s` 4 (kbd, agent glyph) · `--r-m` 6 (buttons, inputs, rows) · `--r-l` 10 (cards, overlays) · `--r-pill` (filters).
- Surfaces: `--depth` (`#0c0c0e`; window frame: header and rail), `--canvas` (`#131315`; work slab — center and inspector on the same plane, `--r-l`, `--line-2` border, `--s2` margin on right and bottom; divided inside by translucent `--line` `rgba(255,255,255,0.06)`), `--raised` (`#1b1b1e`; cards, selected row), `--overlay` (`#252529`; popovers, overlays, with shadow), `--line-2` (`rgba(255,255,255,0.105)`), `--decor` (`rgba(255,255,255,0.22)`), secondary button background `BTN_BG` (`rgba(255,255,255,0.035)`). Hover is translucent `--hover`, not a new elevation level. Dragged tab drop zone — `DROP` (`rgba(255,255,255,0.10)`, `--fg-3` border). Selected segmented-control item — `PICKED` (`rgba(255,255,255,0.10)`, `--decor` border).
- Rail: sits on `--depth`; each project is a `--canvas` card with `--line` border (`--r-l`), project title `--t-title`, `needs_me` badge right-aligned. Session rows have 4px spacing. Focused/selected row — 3px `--fg` left pill (6px vertical inset), `--fg-3` border, `600` title, filled `--fg` group badge (`--canvas` numeral) when 2+ groups exist, and its tag color or `--overlay` background when untagged. Other currently shown panes (splits and auxiliary OS windows) — 3px `--fg-3` left pill, `--decor` border, lifted `--overlay` / `--fg-3` group badge, and tag color or `--raised` background when untagged. Hidden background tabs show no pill or border and a transparent `--line-2` group badge. Session colour tags tint rail rows (`theme::tag_tint`, 16% over `CANVAS`), terminal tabs (`theme::tab_tag_bg`, opaque 16% over `CANVAS` inactive / 24% over `TERM_BG` active), and terminal pane headers (`theme::tab_head_bg`, opaque 7% `TAB_HEAD_TINT` over `CANVAS`/`OVERLAY` plus a 3px left accent bar in the tag colour).

## 4. Components

**StateMark** — color + shape + micro-symbol in a translucent outlined badge (`14px` SVG): running circle with `▶`, waiting circle with `?`, ready rounded square with `✓`, error diamond with `!`, done muted circle with `✓`, stopped muted square with `▪`, ok green circle with dot. All static (§ 9). The ◆ shape is used nowhere else.

**StateWord** — state label in the state color, 12/600. The only colored text.

**SessionRow** — one function, four variants. Slots in truncation order:
1 StateMark · 2 title (ellipsis) · 3 StateWord + age · 4 "why" — single token (agent's question, current action, `PR #47 review required`, `Killed by SIGKILL`, `Exited with code 1`) · 5 secondary (agent, branch, subagents) · 6 Ctrl number · 7 actions.

| Variant | Where | Slots |
|---|---|---|
| compact | rail | 1, 2, badges (role `person`; loop: `ICON_XS` `sync` in `--fg-3` + `T_CAP` `600` `--fg-2` interval with `SP_XS` gap when known, else `ICON_S` `sync` in `--fg-2`), age (waiting/error only), agent emblem (right, before Ctrl number), 6. Second line under title (`--t-meta`, toggle in settings, default on): `↳ N agents` — running subagents only; CPU / RAM — only above configured threshold, bold `-t`. Nothing to say — single line |
| standard | sessions table, Today | all; in table, action follows state: Answer / Restart / Review + terminal; for quiet `done` sessions with no age or "why", second line is omitted; empty CPU bar `< 0.5%` is not drawn |
| queue | queue | queue row |
| header | inspector (while session has no summary), peek, terminal pane | 1, 2 (`--t-head`), 3, 4 (`--t-cap`); always two lines, fixed height (`44px` inspector/peek; `48px` terminal pane with `MARK_HEAD` 28px mark, compact neutral `project` and clickable remote `node` chips in the subtitle, optional `· <SIG>` in `--t-cap` `--fg-3` after age when stopped by a known signal — omitted on `exit 0` — and optional session tag 3px left accent bar + `TAB_HEAD_TINT` 7% fill). Right side of terminal pane: when `stopped`, quiet `Resume` (`Kind::Normal`) button with hover tooltip (`"Resume session (or press any key)"`); when `failed`, `Read-only` (`--t-meta`, `--fg-3`) + primary `Restart` (`Kind::Primary`); `reconnecting…` / `connecting…` when not live; plus ✕ (Close) and 🗑 (Delete…) buttons, rest in `⋯`; CPU and RAM are in the inspector's Resources tab |

**Session summary** — replaces header in the inspector when present: `--t-meta` `--fg-2` wrapped text, up to 4 lines (`SUMMARY_LINES`), `--s3` / `--s4` padding. Does not repeat title or state: the selected table row and rail show those. If no summary exists or it is disabled in settings — header as usual.

**PrRow** — GitHub-style PR (see § 1a): one function for inspector, PR screen, Today, and peek. Default click opens the PR in the browser; modified click (`Alt+Click` on Linux/Windows, `Option+Click` on macOS, configurable in `Settings → General` to `Alt/Option` or `Ctrl`) opens it in the built-in PR viewer. Right-click opens a context menu (`OVERLAY`, `LINE_2` border, `R_L`, `228px` wide): `14px` icons in `FG_2`, `T_META`, items `Open in browser`, `Open here` (right-aligned modifier hint `T_CAP` `MONO` `FG_3`), divider, `Copy link`.

**Row** — everything else that is not a session (roles, history, links): glyph · title / subtitle · action. Subtitle truncates from the end; leading tokens are never truncated.
Links and files in Artifacts: borderless `BADGE` tile (`--overlay`, `--r-m`) · title parsed from URL or path (`Commit 5278ea8`, `Issue #8569`, words from slug; files use monospace filename) · origin (host, `owner/repo`, folder: `scratchpad/…`, worktree name, path relative to project or `~`). The tile holds the site icon (fetched directly from the site by UI, cached in `~/.protoagent/favicons/`), or the host's first letter when absent; files show extension with a soft category tint (`EXT_*`, `12%` background). Dark silhouettes on transparent backgrounds (GitHub octocat) sit on a softened light tile `FAVICON_LIGHT` (`#b4b9c4`) so they stay legible without a glaring white square. Linear issues draw native status SVG icons (`backlog` dashed, `todo` ring, `started` yellow half-circle, `completed` purple `✓`, `canceled` `×`), monospace ID + sans status, and compact counters. The `Activity` tab uses uniform `13px` SVG icons and static micro-bars (`Total time` breakdown, cache share in `Cost`, `+`/`−` ratio in `Changed files`). Role: ★ and agent glyph on left; if live — state and `→`, otherwise last run and `▶`.

**StateBlock** — `empty | loading | error`: reason line, single action. Empty — solid `--line-2` border (iced has no dashed borders). Error — `--err-b` tint, unwrapped monospace output tail. Loading — static skeleton. Used for: no PRs, no sessions, empty search, GitHub loading / unavailable, crashed session.

**Banner** — system error above content (daemon not running). A state chosen by the
user rather than a failure (all work halted) uses `banner_quiet`: untinted, `--raised`
with `--line` border, Primary action.

**QuickLaunch** (`views/project.rs` `newbar`, `views/rail.rs` project header `+`) — inside a project, launching needs only the client choice: `28×28` (`H_CTL`) square icon-only tiles (`components::agent_icon_btn`, `CANVAS` surface, `LINE` border, `R_S` radius; hover `HOVER` / `DECOR`) for **available** agents on that node only, each with a hover tooltip (`OVERLAY`, `LINE_2`, `R_M`) showing the client name, plus a quiet `ICON_GEAR` button (tooltip `"Launch settings"`) on the right. Clicking a tile starts a session immediately with the saved launch defaults (`SessionMsg::NewAdhoc`). In the rail, `+` toggles a compact `OVERLAY` strip directly under the project header (`Esc` or starting/opening settings closes it).

**NewSession** (`views/fleet/new_session.rs`, Ctrl N) — two-step dialog. Step 1 (`820px` wide): omni-filter input, `Where` bar with live clickable node chips first, followed (when both groups exist) by a `1px` `--line-2` divider and borderless dimmed offline labels using a hollow ring (`MARK_OFFLINE`, preserving the red `◆!` diamond for error states) with a hover tooltip (`"<host> · <state>"`), and active node `CPU · RAM` right-aligned (`--t-meta`, `--fg-3`), and one unified `--raised` split container (`--r-l`, `--line` border, `388px` min height) divided by a `1px` `--line` vertical rule. Left pane: `Projects` header with count and up to 6 project rows (`1`–`6` key badge, measured ellipsis truncation via `components::fit` on title and monospace path, offline node status on the right when down); selected row uses `--overlay` with `--line-2` border (`--r-m`) and a `3px` inset `--fg` left pill (§ 3). Right pane: `Agent` chips (available first, unavailable dimmed), `Model` / `Effort` segmented controls, `Options` toggle chips, `Context` prompt input with quick attach chips, and `More settings ›` pinned to the bottom. Enter launches, Tab moves to step 2. Step 2 (`560px` wide): project (`‹` back), `agent_card` cards (emblem above name, equal width, selected — `--overlay` with `--fg-3` border; order claude, agy, codex, opencode, shell), below them agent settings as segmented controls `seg` (`--canvas` track with `--line` border, selected item `PICKED`); active row label under arrows is `--fg`, others `--fg-3`. ↑↓ — row, ←→ — value, Esc — back.

**Projects** (`views/fleet/projects.rs`, Ctrl ⇧ N) — two-step project management dialog. Step 1 (`560px` wide): filter, scrollable project list (`max_height` 320; with fleet — `name on host`, pin star, monospace path, session counters, trash icon for projects without live agents), below list — `Open folder…` (native OS dialog via `rfd` / `zenity`) and `+ Add project ›` (Tab). Step 2 (`680px` wide): `‹ All projects`, two-column Explorer with `Nodes` (when fleet is present) + `Places` (`Home (~)`) sidebar (`164px`, `--raised`) on the left, and unified local+remote folder browser (`290px` list) on the right with monospace path bar, `Up`, inline `+ New folder` bar (creates a folder via `std::fs::create_dir_all` locally or `Request::CreateDir` remotely without `git init`), and neutral folder badges (`Added` in `PICKED` + `--line-2` for projects already added on the node, `protoagent` in `--raised` + `--line-2` for folders containing `.protoagent/project.json`), Esc — back. The `Add project` button on a node screen (local or remote) opens step 2 with that node preselected.

**PipelineGraph** (`components/pipeline.rs`, `pipeline_view.rs`, mockup `pipeline.html`) — run graph: `168×82` step cards (`NODE_W = 168`, `NODE_H = 82`, `NODE_GAP = 24`), one column each; a `parallel` group shares a column inside a 1px dashed `--line-2` frame with a `--fg-3` label (node glyph — agent emblem `ag()`, shell `>_` for `Run`, SVG gate `ICON_GATE` for `Gate`). Completed steps sit on `--raised` (`--line-2` border; `--overlay` + `--decor` on hover, `--overlay` + `--fg` when selected); pending steps stay on `--canvas` (`--line`); `--wait` / `--err` border only on a step waiting for me or failing. Status lines (`line2`) truncate cleanly with `fit`. Loop-back `on_fail` arcs hang beneath the row (`ARC_FIRST_DROP = 24`, `ARC_LANE_GAP = 28`, `ARC_BOTTOM_PAD = 20`) with `CANVAS`-filled rounded pill labels so stacked labels never collide. Redraws only when the run changes (§ 9). Project tabs `Roles`, `Pipelines`, and the `History` card inside `Sessions`, as well as `Settings → Keyboard shortcuts`, group lists in borderless `--raised` cards (`--r-l`) with `--line` dividers; `Roles` and `Pipelines` do not show the session inspector (§ 6). In the rail, finished/aborted/failed pipeline runs collapse out of the session list into one compact `--raised` pill (`N finished run(s) · Clear` + `ICON_TRASH`). On the run screen, the graph sits inside a framed `--raised` card with a compact header bar (`Pipeline graph · N steps · M returns`) over a recessed `--canvas` well (square top corners under the divider, `--r-l` bottom corners). The breadcrumb shows `Pipelines / <pipeline>`, and the header offers `+ New run` (and `Run again` on finished runs when `task.md` exists) opening an inline `New run` composer drawer (`task::composer`) directly below the header, alongside `Delete run…`. Both active and finished runs share a unified status/decision strip below the graph (`Running` / `Waiting at <step>` / `Paused` / `Failed` / `Run finished` with contextual primary actions; on finished runs `Generate summary` downgrades to `Normal` when inspecting a step so `Open terminal` stays the sole `Primary` button) and one full-width `--raised` workspace card: active runs show `Now | Step (when selected) | Docs (N) | History (N)`, finished runs show `Summary | Step | Retro | Docs (N) | History (N)`. `Summary` arranges clickable `Completed steps` and `Failure & retries` side by side; clicking any step node, summary row, or history row selects that step and switches to `Step` (non-duplicated spend/turns/verdict facts, matching `handoff-<step>.md` chip, responsive `w::split_bar` toolbar that keeps metadata left and actions flush-right on one row when they fit and wraps actions onto a second row before overflowing the card, with a `Feed | Raw` toggle defaulting to the live scrollable `HeadlessFeed` preview for headless steps or terminal tail for PTY steps and `Raw` mode, and actions). Clicking any `doc_chip` or file in `Docs` opens a two-pane inline document preview (`220px` list + recessed `--canvas` well with `Open externally`) via async local/remote `read_file` without leaving the window.

**HeadlessFeed** (`views/feed/*`) — headless session feed (`claude`, `agy`, `acp`): centered reading column (`820px`) on `--canvas` with a static right-edge tick minimap (`ScrollMinimap`, `20px` wide `canvas` stacked over a hidden scrollbar: `LINE_2` ticks for items, wider `FG_3` ticks for user turns, `FG` tick at current viewport position; click jumps via `RelativeOffset`, strictly static per § 9). User turns — compact right-aligned borderless `--overlay` bubbles sized to content (`max_width` 560, `R_L`, `/command` and `@file` highlighting) with quiet `Fork · Undo` links beneath and `SP5` spacing before each new turn (`SP2` within a turn); queued messages use the same compact borderless bubble. Assistant responses — cached GFM Markdown (`pulldown-cmark`) with real tables, shared syntax highlighting via `syntect` + `two-face` (150+ languages) and Bash highlighting, Copy button, and read-only `Select` toggle (`text_editor` for mouse text selection); `Thought` — collapsible row; interrupts `[Request interrupted by user]` — quiet divider; `TurnEnd` — compact turn footer with cost and file-change chips (`name +N −M`). Focus View collapses consecutive runs of 2+ tool calls (with interleaved `Thought` traces) into a borderless live timeline: while running, it shows a quiet header (`Working · N steps · breakdown` and `done/total`), a static `2px` progress bar (`FG_3` over `LINE_2`, event-driven with no animations per § 9), and a `2px` `LINE_2` vertical-rule ticker of the previous completed step and current active step (suppressing the duplicate `Preparing <tool>…` phase line); once settled, it auto-collapses to a single borderless line (`▸ N steps`, muted `12px` tool-category icons, error count if any, and `+N −M` diff totals). Clicking expands all individual steps inline on the `2px` `LINE_2` rail; collapsed read-only tool calls (`Read`, `Grep`, `Glob`) stay borderless, while `Bash`, `Edit`/`Write` diffs, `Agent` subagent cards, and errors keep framed `RAISED` cards. `Agent`/`Task` aggregate subagent steps (`parent_tool_use_id`) inside the parent card; when any subagent exists in the feed, a docked `RAISED` status card (`LINE_2` border, `R_M`, centered to `read_width()`) sits above the composer showing summary counts (`N running · N failed · N stopped · N done`) with rows for running and current-turn failed subagents (`StateMark`, title, latest `↳ <tool>` step in `MONO` `FG_3`, step count, and `ICON_STOP` while running), click-to-expand on the header to reveal completed, stopped, and earlier-turn failed subagents, and a scrollable height cap past 4 visible rows; while a turn streams before text arrives, one static phase line is shown at the bottom (`Thinking · 1.2k tokens`, `Preparing Edit…`, no animations per § 9). Permission questions (`Allow?`, `AskUserQuestion`) and `ExitPlanMode` render as calm `RAISED` cards (`LINE_2` border, `R_L`) with a `3px` inset `WAIT` accent bar on the left (`Approve & accept edits` / `Approve (manual)` / `Edit plan` / `Keep planning`). ACP cards (`views/feed/acp_cards.rs`) use the same calm grammar: `Plan` sits borderless on a `2px` `LINE_2` rail; dynamic `Permission` (with neutral `⚠` + `DECOR` `PermissionScope` risk badge for wide grants), `Elicitation`, and `AuthRequired` are `RAISED` cards with a `3px` `WAIT` bar; `Loop guard` is a `RAISED` strip with a `DECOR` bar/border; `Compaction` renders as a centered rule divider (`Context compacted · before → after`); and a single rounded `RAISED` usage pill (tokens, cache hit ratio, cost) docks above the composer when reported. Dedicated declarative `ExtCardRenderer` cards (`views/feed/ext.rs`) render `qwen/a2ui` (structured card with action buttons), `vibe/review` (compact review findings summary card), and `_auggie/enhancePrompt` (enhanced prompt preview with Apply / Dismiss) using only neutral tokens, dispatching actions through `SessionControl::ExtCommand` and falling back to `FallbackExtCard` for unknown or malformed payloads. Edits (`Edit`, `MultiEdit`, `Write`, and preview in `Allow Edit?`) share a unified diff card: header with file, `+N −M`, open-in-editor button (`ICON_EXTERNAL`), `Unified | Split` toggle and Copy, dual gutter `old | new` (with real line numbers from `structuredPatch`), `DIFF_*` line tints, and inline word-diff over `syntect` highlighting. At the bottom — multiline composer (`--raised`, `--decor` border, `SCRIM` shadow) with live `/command` and `@file` highlighting (locally and remotely via `file_suggestions` falling back to `list_files`), floating autocomplete popover (`--overlay`), attached PNG image chips, inline bar (permission mode `Shift+Tab`, model, `effort`, `/`, `@`, context mini-bar, Stop `■` on `Esc`, Send `↑` in `AGENT_CLAUDE`).

## 5. Attention

One definition, read by everything:

```
needs_me = waiting ∪ error ∪ (ready and unviewed)
         ∪ runs: at gate → waiting, paused → error
order    = waiting > error > ready, within group — longest waiting first
```

Code: `model::needs_me` (`crates/ui/src/model.rs`), per-node aggregation — `views/rail.rs`.

- A run does not duplicate a session: if its current step's session is already in the set, that session is the item.
- Sessions on an unreachable node are excluded: their question cannot be answered right now
  (`FLEET-DESIGN.md`, decision 4).
- Limitation: runs arrive with the loaded project's snapshot, so a gate in a project not open
  in this window is not counted. Planned fix — `NeedItem` from the daemon across all projects
  (`docs/components/orchestration.md` §7.1).

- Header: neutral button containing `◯3 waiting ◆1 error ■1 ready`. No key hints in header or rail footer: they live in the `?` cheatsheet.
- Project badge in rail: `needs_me` count + shape of the most urgent state.
- Queue (overlay) and Today: full `needs_me` list.
- Ctrl ⇧ J / K: next / previous item in `needs_me`, opens peek.
- Peek shows what is needed to respond: waiting — question and options, error — output tail and Restart, ready — PR with actions. Viewing a ready session removes it from the set.
- Run peek — current step panel, same as on the run screen: gate — Approve / Reject and handoff, paused — Resume; Enter opens the run screen.
- Done never enters the set.

## 6. Single Owner per Fact

| Place | Owns | Does Not Show |
|---|---|---|
| Rail | where I am, state | PRs, roles, subagents |
| Today (home) | everything waiting for me across all projects; PRs for me; projects (grouped by node with fleet) | duplicate rail, empty inspector (until a session is selected) |
| Sessions table | project overview, "why", resources, `All \| Active \| History` typographic sub-tabs (with pill count badges and `2px` `--fg` underline over `--line`, leaving the right side open for search), and closed/found conversations in a `--raised` `History` card | PR details |
| Inspector | artifacts of the selected session | — ; visible only on Sessions tab, in terminal via Ctrl I |
| PR screen | working with the session's PRs | inspector |
| Pipelines tab | sidebar of project pipelines (`side_row`: picked — `--raised` + `--line-2`), `Delete…`, launch, Step Inspector, run list with `All \| Active \| Finished` filter, `Clear finished…` and per-run trash icon, entity cross-links | — |
| Config tab (`:config:<path>`) | workspace tool tab (per-project state; opened from Project's `Config` tab): project-scoped agent instructions, skill bundles, hooks, settings/MCP/profiles, write-only `.env.proto` integrations, `Node config (~) →` link | inspector (hidden when main window shows only Settings/Config) |
| Settings tab (`:settings`) | workspace tool tab (ephemeral, no rail pseudo-tab, closed via tab `×` or `Esc`): General, Appearance, Terminal & Feed, Editor, Keyboard shortcuts, About | inspector (hidden when main window shows only Settings/Config) |
| Run screen | framed graph card (`Pipeline graph` over `--canvas` well), inline `+ New run` / `Run again` composer drawer, unified live/finished status strip, and full-width workspace card (`Now \| Step \| Docs \| History` active, `Summary \| Step \| Retro \| Docs \| History` finished) with two-pane inline `Docs` preview and header `Delete run…` | inspector |
| Node screen | machine: status, compact telemetry and facts, its projects (with active/history counts and disk usage), recent sessions | — |
| Queue | attention | — |

## 7. Vocabulary

All labels come from one table (`SESSION`, `PR`, `PR_ACT` in mockup; `label()` on enums in code).

- Session: running · waiting · ready · error · done · stopped.
- PR (GitHub wording): Draft · CI failing · Changes requested · Review required · Approved · Merged.
- Actions: Answer · Review · Merge · Send log · Open · Restart · Fork.
- Reviewer: reviewed · viewed · re-review.
- Terminal tabs and headers name the session identically to the rail.

## 8. Keyboard

One `KEYS` table renders all hints and the `?` cheatsheet. One key — one action;
an action may have multiple keys. Below is the `linux` preset; keys are configurable, and macOS
has its own preset (`components/keys.md`).

| Group | Keys |
|---|---|
| Navigation | Alt ↑↓ — sessions; Ctrl 1–9 — by number; Ctrl ⇧ J / K — needs_me; Ctrl ⇧ Q — queue; Ctrl ⇧ P — session PRs |
| Selected session | Space — peek; Enter — its terminal; Ctrl I — inspector; Esc |
| Peek | 1 2 3 — answer; Enter — send |
| PR | M — merge; R — review; L — send CI log; Enter — open |
| App | Ctrl T — new terminal in current project; Ctrl N — new session (agent and settings); Ctrl ⇧ N — projects (open, pick folder, or create); Ctrl P — search; Ctrl Enter — run the pipeline with the typed task (Pipelines tab); ? — cheatsheet |
| Window | Ctrl = / − / 0 (or Ctrl wheel) — zoom active tab (terminal / feed / editor / PR viewer) or window; Ctrl ⇧ = / − / 0 — zoom window |

Space and Enter for the selected session only work on the screen: inside peek and on a PR row, focus captures
them (Enter — send / open PR).

The letter O is not used: in a monospace font it reads like 0.

## 9. Motion

**No continuous animations.** In iced (`iced_wgpu` 0.14) there is no dirty-region tracking:
any redraw repaints the entire window (tree walk, primitive upload, full frame). Measured in the
B4 gallery at 144 Hz: per-frame pulse via message — ~29% of a core, redrawing a single
canvas at 15 Hz — ~1.8%, static — 0. Therefore:

- waiting — static ring ◯; running in terminal pane — static 2 px `--run` line;
  loading — static skeleton;
- transitions — only in response to user action (hover, press, overlay open),
  on specific properties, ease-out, ≤ 300 ms; in iced — single frame without intermediates;
- press: `scale(.97)` in mockup, background change in iced;
- nothing on screen requests a redraw on a timer; clocks and "2m ago" update together with
  data from the daemon, not on their own tick.
