# Plan: bringing design B4 into the app (2026-10-28) — completed

Reference — `docs/ui/mockup/b4.html`, rules — `docs/ui/SYSTEM.md` (mandatory for code as well).

**Status (2026-11-07):** completed. Stages 1–19 merged (phases: 1 — tokens, model, PRs via
GraphQL, peek backend, keys; 2 — gallery `crates/ui/examples/b4` and component library;
3 — rail, header, Today, project, inspector, terminal; 4 — PR screen, queue and peek, `?`;
5 — launch settings and roles; 6 — cleanup), audit 2026-10-31 (PR #98; open findings — issues #337–#341). Current screen
descriptions — `docs/ui/SPEC.md`. Stage descriptions were removed (preserved in git history); below is what
remains in force: measurements, iced rules from the gallery, and decisions made.

## Risks

- GitHub API rate limit: a batched query ≈ 1 point out of 5000/h, but searching by `headRefName` for each
  session increases cost — watch `rateLimit.cost` in the response and pause when the
  remaining quota is low.
- A token from `gh auth token` / git credentials may lack access to an organization (SSO) —
  such PRs are shown as "no access" rather than a failure of all GitHub integration.
- Pulse (measured in gallery #68, 144 Hz monitor): sending a message to the app on every frame — ~29%
  of a core (`view`, layout measuring ~40 lines of text, redrawing the entire window); a mark that
  requests its own redraw at 15 Hz (canvas `request_redraw_at`, without messaging the app) —
  ~1.8%; without animation — 0. Decision: static (`SYSTEM.md` § 9). Any redraw in iced covers
  the entire window (`iced_wgpu` does not track damaged regions), so nothing requests
  redraws on a timer.
- Software renderer instead of GPU (measured: gallery with `ICED_BACKEND=tiny-skia`, already built into
  iced by default): static — 0% for both; 15 Hz mark redraw — 26% vs 2% on wgpu,
  per frame — 89% vs 13%. Damaged-region tracking in tiny-skia does not save it:
  CPU rasterization and copying the window buffer are more expensive than GPU. Memory, though: RSS 39 MB vs
  219 MB. They cannot be mixed in one window — a window has one renderer, and the terminal is drawn
  with a wgpu shader (`termw/gpu/pipeline.rs`). We stay on wgpu and save power by keeping frames static.
- `fit` measures a string with binary search on every layout: ~0.9 ms per frame on the B4 screen; caching by
  `(text, width, size, font)` — 0.02 ms. Needed in the main app as well.
- `svg` feature (measured): UI binary 26.6 → 28.9 MB (+9%).
- Present mode: defaults to `no_vsync` (`PRESENT_MODE` in `main.rs`): wgpu picks Immediate, then
  Mailbox, then Fifo — whatever the surface supports. Explicit `mailbox` fails on startup where it is unavailable
  (X11). Immediate may tear, but the window only redraws on changes.

## What the gallery showed (#68)

Rules for stages 6–8, without which screens break at narrow widths:
- **Single-line text by default**: `t()` sets `Wrapping::None`; long text goes through the
  measuring `fit` (already in `views/mod.rs`). iced wraps by default, causing lines
  to spill onto two lines with the inspector next to the terminal and in auditor mode.
- **Buttons**: iced does not vertically center button content — wrap it in a full-height container inside.
- **Tab underline** matching the label width — `stack![label, line]`.
- There are no dashed lines or hatching in iced: StateBlock uses a solid border, "changes requested" in the stack
  bar uses an outlined segment (recorded in `SYSTEM.md` §1a, §4).
- Ellipsis works on a single line of text; a line made of several colored spans (PR metadata)
  truncates without "…" — either use a single color or a custom widget.
- Merging from the app is irreversible — only with confirmation, and only when GraphQL returned
  `mergeable: MERGEABLE`.

## Decisions (2026-10-30)

No open questions remain.

1. **PR actions.** Merge — from the app: GraphQL mutation `mergePullRequest`, only after
   in-window confirmation and only when `mergeable: MERGEABLE`. Method — first allowed in
   repository settings: `mergeCommitAllowed` → `squashMergeAllowed` → `rebaseMergeAllowed`
   (MERGE → SQUASH → REBASE). Review (R) and Open (Enter) open the PR in the browser. Send log (L) —
   feeds the tail of the failed job log (REST jobs logs) as input to the agent session. GitHub in v1 is read-only
   except for these two explicit actions; token scopes — `github.md` §9. Stage 14.
2. **Avatars** — initials, no network images. Stage 8.
3. **Today replaces Home completely**; project cards move into the third block of Today,
   "Projects". Stage 10.
4. **Ctrl T is split** ("one key — one action"): Ctrl T always opens a new terminal in the
   current project; Enter on a selected session (rail, table) opens its terminal. Stage 5,
   `keys_table.rs`.
5. **idle is shown as Done** (as in #70) — stays as is.
