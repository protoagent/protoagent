# Plan: GPU rendering for the embedded terminal (canvas → shader)

Version: 1.4 (2026-10-26) · Status: done (phases −1…4, 6, 7; IME and two benchmarks not done); phase 5 — on demand; Metal — M7
Basis: `docs/components/terminal.md`, code `crates/ui/src/termw.rs`.
Replaces the "Key Decision" section in `terminal.md` (rasterizing to an `image` texture was never
implemented; actual rendering is canvas).

---

## 1. Why

### How it worked before the plan (canvas, `termw.rs`)

- Grid — `iced::widget::canvas` (`views.rs:1211`), `canvas::Program` for `TerminalWidget`.
- `build_lines` groups characters into `Run`s (consecutive identical style), `row_hash` — row hash,
  each row has its own `canvas::Cache`: unchanged — not redrawn.
- Changed row: `draw_row` → `fill_rectangle` (backgrounds, underlines) + `draw_text` →
  `frame.fill_text` (cosmic-text shapes, iced builds geometry).
- ASCII — single `fill_text` with `Shaping::Basic`; **each non-ASCII character — a separate
  `fill_text` with `Shaping::Advanced`** (fallback font for ⏺ ✻ ⎿ has a different width).
- Cursor, Ctrl-hover link, scrollbar — separate layer (`draw_overlay`, `draw_cursor`).
- Profiler: `PROTOAGENT_UI_PROF=1` → `fps / max_gap / feed / build / draw / rows / key→frame`.

### Where this is expensive

| Scenario | Why |
|---|---|
| Output stream with screen scrolling | shifting by a line changes **all** rows → all hashes differ → re-shape the entire screen |
| History scrolling (wheel) | same: each step is a full screen |
| Russian text | every letter is a separate call with Advanced shaping |
| Multiple visible panes | everything multiplies by the number of panes |
| Visual effects (undercurl, smooth scroll, cursor animation) | in canvas — path tessellation on CPU, expensive and awkward |

### What a shader provides

- A glyph is rasterized **once** and lives in an atlas texture.
- Frame = array of instances "position, color, uv in atlas" → 2–3 draw calls for the whole screen.
- Shift/scroll = re-uploading the array (hundreds of KB), no shaping. Cyrillic = ASCII.
- Effects — in the fragment shader at the cell level.
- This is how Alacritty, WezTerm, Ghostty, and Zed draw. On macOS — Metal via wgpu.

### Non-goals

- Replacing the VT engine (`alacritty_terminal` stays; see §8 — boundary for libghostty-vt).
- Touching the dashboard: only the terminal widget.
- Output blocks / rewriting agent content (level 3–4).

---

## 2. Gate: pre-work benchmark (phase 0)

Done only if the benchmark shows a problem **or** visual work begins
(we will not implement effects from §6 on canvas).

**Scenarios** (Linux, release build, `PROTOAGENT_UI_PROF=1`, 1920×1080 window, one pane
and two side-by-side panes):

1. Stream: Claude Code generates a long response (screen scrolls).
2. Scroll: wheel over 10K lines of history, up and down for 10 seconds.
3. Cyrillic: `cat` a file with Russian text across the full screen, then scroll.
4. Input: typing in an agent TUI — `key→frame avg/max`.
5. Synthetic: `yes "$(printf '%.0s─' {1..200})"` for 5 seconds (box-drawing across the full screen).

**Record** in the §9 table: `fps`, `max_gap`, `frame avg/p95`, `build ms/s`, `draw ms/s`, `rows/s`, `key→frame`.

> **Important:** `build`/`draw` do not include text layout — `fill_text` only records the
> command, cosmic-text shapes in `prepare` of the iced renderer. Therefore the threshold is
> measured on `frame` — the interval between adjacent frames with new content (under a
> continuous stream this is the full frame time). The lower bound of `frame` is 8 ms: the
> worker wakes the UI no more often.

**Threshold:** `frame p95` > 8 ms in any scenario, `max_gap` > 33 ms, or
`key→frame avg` > 16 ms → proceed. Otherwise — defer until visual work.

**Harness** (how phase 0 was run): `bench` profile (`launch = "bash --norc"`) in
`~/.protoagent/agents.d/`, project and session `bench`, input —
`cargo run --release -p protoagent-protocol --example term_input -- <session> '<command>\n'`;
agent stream — replaying a 2 MB Claude log at 250 KB/s.

**Fixtures for repeatability:** daemon log (`~/.protoagent/logs/<id>.log`) is
raw PTY bytes. Take 2–3 real sessions (claude, opencode, Russian text) and put
trimmed copies into `crates/ui/tests/fixtures/` — the phase 2 bench uses the same ones.

---

## 3. Architecture

```
TermShared (Arc<Mutex>) ── gen ──┐
                                 ▼
  shader::Program::draw()  ──►  build_frame(): grid → FrameData (CPU, under lock, ~1 ms)
     (on gen change; otherwise    │   bgs:    Vec<Rect{x,y,w,h,rgba}>      (merged per row)
      returns the same Arc)       │   glyphs: Vec<GlyphRef{key, x,y, rgba, flags}>
                                  │   decor:  Vec<Decor{x,y,w, style, rgba}>  (underline/strike/curl)
                                  │   cursor: CursorInst (separate: blinking doesn't touch the rest)
                                  ▼
  Primitive { pane_id, gen, Arc<FrameData>, cursor, viewport }
                                  │
         prepare(device, queue, storage, bounds, viewport)
                                  │   Storage: Pipeline (one per window)
                                  │            GlyphAtlas (one per window, shared across panes)
                                  │            PaneBuffers[pane_id] (pane instance buffers)
                                  │   gen changed → key → uv (miss: rasterize + write_texture)
                                  │               → write_buffer instances
                                  ▼
         render(encoder, storage, target, clip) → bg-pass → glyph-pass → decor/cursor
                                  │
  canvas overlay on top (stack!): hover-link, scrollbar — as before, rarely changes
```

### Decisions

| Question | Decision | Why |
|---|---|---|
| Widget | `iced::widget::shader` (`shader::Program` + `shader::Primitive`) | standard iced path for custom wgpu code |
| Input | `shader::Program::update` — port logic from `canvas::Program::update` almost as-is | signatures are close |
| Glyph rasterization | `cosmic_text::SwashCache` via `iced::advanced::graphics::text` (cosmic-text 0.12 already in tree) | same `font_system()` as iced: JetBrains Mono already loaded, font fallback for free |
| Atlas | `etagere` 0.2 (already in tree via iced), single 2048² RGBA8 texture, "colored glyph" flag in instance | one format for masks and emoji |
| Atlas overflow | clear and re-rasterize visible | later: grow texture — if we hit the limit |
| Glyph key | `(font_id, glyph_id, size_px_x10, bold/italic)` | monospace grid — no subpixel x-offset needed |
| Instance upload | entire pane array when `gen` changes | 200×60 cells × ~32 B ≈ 400 KB — cheaper than computing a delta; dirty-rows — only if benchmarks show it |
| Backgrounds | rectangles merged per row (like current `Run`) | an order of magnitude fewer instances than "per cell" |
| Cursor and blinking | uniform / separate instance | blinking does not rebuild the frame |
| Cell metrics | from font (advance `M`, ascent/descent) × `scale_factor`, not `FONT_SIZE * 0.6` | accurate width at any DPI and font |
| Pixel grid | cell positions rounded to physical pixels | no "jitter" or seams between cells |
| Gamma | blending in linear space; if it diverges from iced text — alpha contrast tuning | text shouldn't look thinner/bolder than the rest of the UI |
| Hidden panes | `visible == false` → `draw` not called at all (as before) | already done in `perf/hidden-panes` |
| Rollback | `PROTOAGENT_TERM_RENDER=canvas` — old path stays until phase 7 | side-by-side comparison and emergency exit |

### Code layout

```
crates/ui/src/termw.rs          — module facade, re-exports
crates/ui/src/termw/shared.rs   — TermShared
crates/ui/src/termw/widget.rs   — widget: input, mouse, links
crates/ui/src/termw/metrics.rs  — font size and cell geometry
crates/ui/src/termw/frame.rs    — Snapshot/Run: grid → styled runs, colors (pure logic; build_frame in gpu.rs)
crates/ui/src/termw/gpu.rs      — Program, build_frame, cursor; in `gpu/`: `encode.rs` (Primitive,
                                  PaneBufs), `atlas.rs` (Atlas: raster, packing, uv), `pipeline.rs`
                                  (Pipeline, shader `const SHADER`, WGSL), `tests.rs`
crates/ui/src/termw/boxdraw.rs  — procedural box-drawing / blocks (phase 4)
```

`build_frame` knows nothing about wgpu, `gpu.rs` knows nothing about alacritty — this is
the boundary for a future engine replacement (§8).

---

## 4. Phases

Estimates are working days for one developer.

### Phase −1. iced 0.13 → 0.14 (resolve before phase 1) — 1–2 days

The `shader::Primitive` API changed in 0.14 (pipeline preparation/storage). We don't want
to write the shader path twice.
- [x] upgrade iced, fix breaking changes (`Widget::update(&Event)`, Oklch theme,
      Shrink priority over Fill)
- [x] check current `shader` API and update §3 of this document
- [x] reactive redraw in 0.14
- [ ] IME — not done (backlog)

If 0.14 slips — write against 0.13 and budget 1 day for porting.

### Phase 0. Benchmark — 0.5 day
See §2. Result — filled §9 table and "proceed / defer" decision.

### Phase 1. Spike: backgrounds via shader — 1–2 days (**gate**)
- [x] `shader::Program` for terminal behind `PROTOAGENT_TERM_RENDER=gpu` flag
- [x] pipeline: single instanced draw of rectangles, uniform with viewport size
- [x] draw only cell backgrounds (colors from `color_of`) — verify grid alignment
- [x] **verify layering**: Ctrl+P palette, modals, iced popups render **above** the
      terminal; clipping on pane resize and in the inspector
- [x] verify on Linux (Vulkan, GL)
- [ ] macOS (Metal) — in M7, `components/macos.md`
- [x] port `update`/`mouse_interaction` from canvas — input, mouse, selection work

Gate: layering and clipping are correct. If not — investigate with iced (issue / workaround
via a separate layer) before proceeding.

### Phase 2. Atlas and text — parity with canvas — 3–4 days
- [x] `GlyphAtlas`: swash rasterization directly (mask and color; `SwashCache` lacks emboldening),
      custom shelf-packing, `write_texture` only for new glyphs
- [ ] warm-up of ASCII + Cyrillic at startup — not done: glyphs are rasterized on first
      appearance
- [x] `build_frame`: from `renderable_content()` — backgrounds (merged), glyphs, selection
      (`blend` with `SELECTION`), inverse, dim, hidden, bold/italic → corresponding font
- [x] fallback: character without a glyph in JetBrains Mono → single-char shaping via
      cosmic-text (Advanced) once → fallback font glyph key into cache
- [x] wide characters (`WIDE_CHAR`) — span two cells; glyph wider than cell (⏺ from fallback
      font) — center and scale down to cell height without shifting neighbors
- [x] DPI: `viewport.scale_factor()`, rasterization in physical pixels, scale change →
      atlas reset
- [ ] CPU-only bench (not done; frame stays near the 8 ms lower bound, §9): `build_frame` on phase 0 fixtures (full 200×60 screen) < 1 ms
- [x] visual screenshot comparison canvas vs gpu on fixtures — by eye, per §7 checklist

### Phase 3. Cursor, overlay, parity polish — 1–2 days
- [x] cursor: block / beam / underline / hollow (unfocused), character under block cursor
      in background color; blinking without rebuilding the frame
- [x] underline and strikethrough — decor instances
- [x] overlay: hover-link and scrollbar — canvas on top via `stack!` (`draw_overlay` code
      unchanged)
- [x] pane resize, font/size change, switching panes Ctrl+1…0
- [x] `prof`: add `prepare ms`, `instances`, `atlas misses`

**Here the gpu path becomes the default path**, canvas stays behind the flag.

### Phase 4. Procedural box-drawing and blocks — 1–2 days
Claude Code draws frames `╭─╮│╰╯`, `⎿`, blocks `█▀▄`. When `CELL_H` > glyph height,
vertical lines from the font break and adjacent cells show seams.
- [x] `boxdraw.rs`: U+2500–257F (lines, rounded corners, double), U+2580–259F (blocks,
      shades), powerline U+E0B0–E0B3 — rasterized into atlas at cell size
- [x] test: pixels at adjacent cell boundaries align (no gap)

### Phase 5. Visual features — one at a time, 0.5–1 day each
Enabled as needed; each in its own PR.
- [ ] underline styles: double / curl / dotted / dashed + color (`underline_color`)
- [ ] minimum contrast (like Ghostty): fg is adjusted if too close to bg
- [ ] smooth scrolling: fractional y-offset in uniform, rows load incrementally
- [ ] cursor animation (movement / fading blink)
- [ ] agent glyph replacement (⏺ ✻ ✔ → custom icons) — table in `theme.rs`
- [ ] ligatures (JetBrains Mono `->`, `=>`): whole-line shaping when line changes,
      mapping clusters to cells; off by default
- [ ] background effects (gradient, dimming inactive pane) — uniform

### Phase 6. Multiple panes and resources — 1 day
- [x] shared atlas and pipeline, `PaneBuffers` per `pane_id`; closed pane — buffers
      freed (swept by frame generation)
- [x] benchmark: 4 panes streaming — §2 scenarios, §9 table
- [x] atlas and buffer memory — in `prof`

### Phase 7. Cleanup — 0.5 day
- [x] remove canvas path (`draw_row`, `draw_text`, canvas cursor, row caches) and
      `PROTOAGENT_TERM_RENDER` flag — done right after phase 6, without the two-week soak,
      per user decision; frame rows are now built by `frame.rs` (`Snapshot` → `Run`)
- [x] update `terminal.md`, `README.md` (M4 status), `PLAN.md`

**Total:** core (phases −1…4, 6–7) — 9–15 days; phase 5 — on demand.

---

## 5. Risks

| Risk | Likelihood | Mitigation |
|---|---|---|
| Shader widget layering/clipping in iced (modals behind terminal, overflowing pane) | medium | gate in phase 1; workaround via separate layer/`stack!` |
| `shader` API changes between 0.13/0.14/0.15 | high | phase −1; `gpu.rs` is isolated |
| Text looks different from the rest of the UI (gamma, hinting) | medium | linear blending, contrast tuning; screenshot comparison |
| Fallback font metrics break the grid | medium | glyph is fitted into the cell, positions come from the grid, not advance |
| Fractional DPI on Linux (1.25, 1.5) — blurriness, gaps | medium | rounding to physical pixels, procedural box-drawing |
| Old GPUs / wgpu GL backend | low | only instanced quads and one texture — minimal requirements; fallback to canvas |
| Color emoji | low | RGBA atlas with flag; monochrome fallback if issues arise |
| Input regressions when porting `update` | medium | input logic unchanged, only event type; manual §7 checklist |

---

## 6. Relation to other plans

- **iced 0.14** — phase −1 of this plan.
- **macOS port** — phases 1 and 2 are verified on Metal; Retina (scale 2.0) is the main
  DPI case on Mac.
- **Attention model** — pane ring/highlight is easier to implement directly in the shader.

---

## 7. Acceptance

Functional (manual, on claude and opencode; Linux — passed, gpu path is the only one; macOS — M7):
- [x] output matches canvas path on fixtures: colors, bold/italic/dim/inverse,
      selection, wide characters, ⏺ ✻ ⎿, gapless borders
- [x] cursor in all shapes, blinking, focused/unfocused
- [x] mouse selection and copy, Ctrl+click on links, scroll wheel in TUI and history
- [x] resize, pane switching, palette and modals above terminal
- [x] reconnect with log tail (tail_end → reset) renders correctly

Performance (§2 scenarios, comparison with baseline in §9):
- [ ] full 200×60 screen shift: build + prepare < 2 ms — not measured separately
- [x] Cyrillic screen costs the same as ASCII (±20%)
- [x] output stream: 60 fps, `max_gap` < 20 ms
- [ ] `key→frame` avg < 10 ms, max < 20 ms — not measured for gpu
- [ ] 4 panes streaming: 60 fps — benchmark below was recorded by the profiler counting each pane
      as a frame (#380); re-measure

---

## 8. Engine boundary (for future libghostty-vt)

Only `Snapshot::capture` in `termw/frame.rs` reads the `alacritty_terminal` grid for a frame (plus
`cursor()` in `gpu.rs`). `build_frame` operates on a cell snapshot: character, fg, bg, flags, selection.
Switching to libghostty-vt = a new snapshot implementation; the atlas, shaders, and the rest of `gpu.rs` stay unchanged.
Snapshot colors currently use alacritty types (`VtColor`, `Flags`): those types will have to be replaced along with it.
Switch triggers: stable release, agents output images, kitty clipboard is needed; alacritty
remains the fallback backend. Timeline (checked 2026-10-31): Ghostty 1.4 has no stable libghostty-vt,
API is in progress, release notes target it for 1.5 (planned: March 2027), see
`docs/research/ghostty-1.4-render.md`.

---

## 9. Benchmarks

Phase 0: 2026-10-26, Linux (GNOME, Wayland, Vulkan), release, `mailbox`, single
**286×63** cell pane, `PROTOAGENT_UI_PROF=1`. "Our CPU" — `build+draw` per frame; the rest of the
frame time is the iced renderer (text layout).

| Scenario | Path | fps | max_gap | frame avg / p95 | our CPU, ms/frame | rows/s | key→frame avg/max |
|---|---|---|---|---|---|---|---|
| Stream (Claude log, 250 KB/s) | canvas | 59–100 | 21–45 ms | 11–18 / **20–36 ms** | ~0.4 | 940–2140 | — |
| History scroll (wheel) | canvas | 30–35 | 157–253 ms | 16–25 / 21–31 ms | ~0.3 | 630–910 | — |
| Cyrillic (`cat` of Russian docs) | canvas | 34–43 | 53–65 ms | 24–30 / **51–56 ms** | ~0.6 | 1450–1640 | — |
| ASCII (`seq`, ~10 MB/s) | canvas | ~17 | — | 28–30 / 36–45 ms | ~0.4 | 820–880 | — |
| Shell input | canvas | — | — | — | — | — | **4–6 / 8–22 ms** |
| Box-drawing `yes` | canvas | 125 | 10–17 ms | 8 / 8.5 ms | ~0.4 | ~125 | — |
| 2 panes, stream | canvas | not measured: split starts a new agent session; per-pane cost adds up | | | | | |
| *(same rows for gpu after phase 3)* | gpu | | | | | | |

**Decision: proceed.** Agent stream, scrolling, and Cyrillic have `frame p95` 20–56 ms and
`max_gap` up to 65 ms against an 8/33 ms threshold. Our code per frame is < 1 ms: all time is in iced
text layout, which is exactly what the GPU path eliminates. Input (4–6 ms) passes the threshold.

Benchmark notes:
- `yes` with identical lines is a poor stress test: after scrolling, row hashes match,
  so ~1 row/frame is redrawn. Phase 6 needs a variant with distinct lines.
- Cyrillic is the worst case due to `fill_text` with `Advanced` for every non-ASCII character.
  Merging characters present in the primary font into a single `Basic` run is a cheap fix
  prior to the GPU path.
- Found and fixed a daemon bug: a lagging attach client (detached by hub) did not receive EOF
  and the terminal froze forever (`crates/daemon/tests/attach_lag.rs`).
- At ~10 MB/s (`seq`), the daemon cannot keep up with output: the UI detaches and reconnects
  every ~1.5 s (visible from `[restore]`) — causing jumps on screen. Attach throughput is a
  separate task.

### Phase 2: canvas vs gpu (2026-10-26)

Same harness, both paths back-to-back with the same window — **93×46** pane (default window;
automated fullscreen run didn't work). `frame` is the interval between adjacent frames with new
content; lower bound is 8 ms (the worker wakes the UI no more often).

| Scenario | canvas fps | canvas frame avg / p95 | gpu fps | gpu frame avg / p95 |
|---|---|---|---|---|
| Stream (Claude log, 250 KB/s) | 95 | 10.6 / 15.3 ms | 101 | **10.0 / 10.2 ms** |
| Cyrillic | 69 | 14.6 / 29.0 ms | 124 | **8.1 / 9.3 ms** |
| ASCII (`seq`) | 32 | 11.5 / 21.5 ms | 114 | **8.2 / 10.6 ms** |
| Box-drawing (distinct lines) | 121 | 8.2 / 10.6 ms | 120 | **8.4 / 9.2 ms** |

The GPU path keeps frame time near the lower bound in all scenarios; canvas degrades with text
volume (on a 93×120 pane, Cyrillic on canvas is p95 60 ms, on gpu — 9.4 ms).

### Phase 6: four panes (2026-10-26)

2×2 layout, each pane 40×22, streaming in all four simultaneously. Back then, the profiler
counted each pane's draw as a frame: `fps` is inflated by the number of panes, `max_gap` was measured between
panes of the same frame (underestimated). Since #380, a frame is one window draw; the table needs to be re-measured.

| Scenario | canvas p95 / max_gap | gpu p95 / max_gap |
|---|---|---|
| Stream (Claude log, 250 KB/s ×4) | 13.3 / 31 ms | **8.5 / 12 ms** |
| Cyrillic | 32.8 / 54 ms | **10.3 / 18.5 ms** |
| ASCII (`seq`) | 40.9 ms | **8.9 ms** |

Resources: ~400 glyphs in the atlas, buffers for four panes — 865 KB. Atlas was shrunk from 2048²
(16 MB, 2% used) to 1024² (4 MB); a frame that overflows it doubles the texture (up to
4096², 64 MB, or device limit) instead of clearing every frame (#306); at the maximum,
overflow clears the atlas and excess glyphs in the frame are skipped (#212). Pane buffers
live while the pane is drawn: `trim` after each frame frees hidden and closed ones.

### Frame outside lock (2026-10-31)

`Grid::draw` under the lock only copies visible cells into `Snapshot` (buffer is reused); `Frame`
is built without the lock and without `String`/`Vec` per `Run`. Equivalence with the previous build is checked by
`snapshot_frame_matches_direct_build`.

How it was measured: `frame_lock_bench`, `#[ignore]` test in `gpu/tests.rs`, same code before and after, command in its
comment. Release, i9-11900KF, RTX 4070 SUPER, headless wgpu device without window or present;
`prepare` is a real call, `queue.submit` is empty. Three runs before and three after, the second is in the table;
p50 spread between runs is up to ~10%, p99 is noisier. The machine was not idle (load 2–6).
Parser: 64 KiB chunks with a 200 µs pause (instead of reading a socket), one frame every 8 ms. Numbers — p50 / p99, ms.

| Screen | hold before | hold after | total `draw` before | total `draw` after | worker wait p99 before → after | feed, MB/s before → after |
|---|---|---|---|---|---|---|
| plain 286×63 | 0.38 / 0.84 | 0.10 / 0.38 | 0.57 / 1.65 | 0.49 / 1.55 | 0.42 → 0.05 | 67 → 69 |
| Cyrillic 286×63 | 0.40 / 0.92 | 0.09 / 0.39 | 0.53 / 1.24 | 0.40 / 1.23 | 0.40 → 0.03 | 95 → 97 |
| colored 286×63 | 2.05 / 4.49 | 0.09 / 0.36 | 2.12 / 4.50 | 0.56 / 1.15 | 2.66 → 0.03 | 96 → 118 |
| colored 120×80 | 1.11 / 2.56 | 0.05 / 0.23 | 1.19 / 2.69 | 0.31 / 0.81 | 1.59 → 0.001 | 103 → 115 |

Without parser or pause: colored 286×63 `draw` 1.73 / 3.98 → 0.42 / 0.86, plain 0.30 / 0.58 → 0.25 / 0.64.
`prepare` did not change: ~1.0 ms on 286×63, ~0.5 ms on 120×80, so a glyph array and `damage` are
not justified by this measurement. The UI thread's lock wait (p50 ≤ 0.13 ms) barely changed: it
is governed by chunk `feed`.

### Replay without UI starvation (2026-10-31)

If the worker immediately reacquires the lock (no pause, as when replaying a large log), `std::sync::Mutex`
is unfair: the UI waited 65–1400 ms (p50) and up to 2.2 s (p99), 4–8 frames in 4 s, load ~10.
`termw::feed_chunks` now sleeps 1 µs (in practice — around the kernel's timer slack) after each chunk.
`yield_now` is not meant for this: the UI sleeps on a futex and doesn't wake up in time. Chunk size was increased from 64 to
128 KiB: at 64 KiB the sleep cost was 20–37% of feed.

`frame_lock_bench`, `relock` mode (without yielding, also in 128 KiB chunks) and `feed_chunks`, one run
at load 22–28 (other sessions), so `relock` starves less here than in the baseline run.

| Screen | `lock wait` p99 relock → feed_chunks, ms | feed relock → feed_chunks, MB/s |
|---|---|---|
| plain 286×63 | 52 → 12 | 32.4 → 28.0 |
| Cyrillic 286×63 | 71 → 7 | 48.6 → 42.8 |
| colored 286×63 | 300 → 9 | 75.2 → 67.0 |
| colored 120×80 | 113 → 6 | 83.3 → 74.3 |

Starvation is a timing effect; under load a regular test cannot distinguish it; verification is this bench.

### Damage tracking: re-measurement (2026-11-07)

Question from #230: rebuild and upload only changed rows (`term.damage()`)? `frame_lock_bench`
on `main`, release, Linux, i9-11900KF, RTX 4070 SUPER, headless wgpu, load ~1.4. p50 / p99, ms.
Mac table is below.

| Screen | frame build | `prepare` (encode + upload) | total `draw`, `gap` parser |
|---|---|---|---|
| colored 286×63, no parser | 0.38 / 0.45 | 0.93 / 1.05 | — |
| colored 286×63, `gap` | 0.39 / 0.50 | 0.96 / 1.10 | 0.41 / 0.98 |
| Cyrillic 286×63, `gap` | 0.21 / 0.35 | 0.99 / 1.36 | 0.37 / 0.86 |
| colored 120×80, no parser | 0.20 / 0.26 | 0.50 / 0.58 | — |

Same bench on Mac (2026-11-29): `main`, release, Apple M1 (8 cores, Metal), headless wgpu,
load 3–6 (build running), second of two runs.

| Screen | frame build | `prepare` (encode + upload) | total `draw`, `gap` parser |
|---|---|---|---|
| colored 286×63, no parser | 0.33 / 0.36 | 0.47 / 0.52 | — |
| colored 286×63, `gap` | 0.38 / 0.41 | 0.58 / 0.66 | 0.61 / 1.06 |
| Cyrillic 286×63, `gap` | 0.26 / 0.29 | 1.05 / 2.03 | 0.39 / 0.88 |
| colored 120×80, no parser | 0.18 / 0.20 | 0.26 / 0.30 | — |

On M1, a full rebuild and upload is cheaper than on i9 + RTX (~0.9 ms vs ~1.4 ms); the conclusion
below does not change. Also there: `relock` starves worse than on Linux (UI waits for lock 1.2–4.3 s), while
`feed_chunks` keeps `draw` p99 < 1 ms; its `lock wait` p50 ~0.5 ms — a 1 µs sleep on macOS
lasts about half a millisecond, without dropping feed (185–246 MB/s).

A full rebuild and upload of the largest pane is ~1.4 ms per frame (17% of a frame at 120 Hz), with no
impact on the worker (`worker wait` p99 ≤ 0.04 ms). The main frame stream — an agent printing output —
scrolls the screen, and scrolling in `alacritty_terminal` produces full damage: partial upload would not
save anything there. The gain would be on key echo, where a single 1.4 ms frame is unnoticeable. Cursor
blinking does not rebuild the frame at all: the cursor is a separate pane buffer with its own key (`gpu/encode.rs`,
`cursor_drawn`), so damage wouldn't help it either. TUIs that redraw the screen in place on the
alternate screen (opencode) produce partial damage — benchmark below. Decision: do not implement damage
tracking. Revisit if profiling of a real pane shows `prepare` > 4 ms (half a
frame at 120 Hz) or 4K / multiple large panes hit an upload bottleneck.

Open (#317):
- [x] same `frame_lock_bench` on Mac (Metal), with hardware in the table header;
- [x] alternate screen with in-place redraw (opencode): fraction of rows in damage per frame and
      `prepare` under full rebuild — below, on Linux and Mac (Apple M1, Metal).

#### Alternate screen, in-place redraw (2026-12-13)

`alt_screen_damage_bench` (`gpu/tests.rs`, `#[ignore]`), release, Linux, AMD Ryzen 9 9950X3D
(16 cores / 32 threads), its integrated Radeon iGPU (RADV RAPHAEL_MENDOCINO, Vulkan), headless
wgpu, load average 2–30 (other jobs on the machine), five runs. A 286×63 pane on the
alternate screen with a full message area (rows 2–61), 2000 TUI frames per scenario. The input
is synthetic — a model of how a TUI writes, not a recording of opencode:

- `status` — only the spinner / status line is rewritten (the TUI waits on the model);
- `diff` — streaming text; a diff renderer rewrites by CUP every row whose text changed, so
  when the text moves up a row every row of the area is rewritten, without a scroll;
- `decstbm` — the same text, scrolled with a scroll region and a newline at its bottom.

Damage is read from `term.damage()` after each frame and reset; it was the same in every run.

| Scenario | damaged lines / frame (p50 / p99 / max) | full damage |
|---|---|---|
| `status` | 1 / 1 / 3 | 0 of 2000 |
| `diff` | 1 / 60 / 60 | 0 of 2000 |
| `decstbm` | 1 / 1 / 2 | 34 of 2000 (each scroll) |

The full rebuild of the pane on every frame, all scenarios and runs: `draw` p50 0.14–0.30 ms,
p99 0.15–0.44 ms; `prepare` (encode + upload) p50 0.39–0.70 ms, p99 0.42–0.94 ms. The spread
follows the machine's load, not the scenario.

Same bench on Mac (2026-12-23): `main`, release, Apple M1 (Metal), headless wgpu, three runs.
Damage counts were identical. Across all scenarios and runs: `draw` p50 0.23–0.24 ms, p99
0.24–0.31 ms; `prepare` (encode + upload) p50 0.43–0.44 ms, p99 0.46–0.61 ms (total at most
~0.9 ms at p99, ~11% of a frame at 120 Hz).

So the alt-screen case is the one where damage tracking would apply: most frames damage 1 of
63 lines, and only a frame that moves the text damages the whole area (60 lines by `diff`, full
damage by `decstbm`). The full rebuild + upload costs at most ~1.4 ms at p99 (`draw` +
`prepare`, 17% of a frame at 120 Hz) on this machine, under the 4 ms threshold above, so the
decision stands.

Both Linux and Mac (Apple M1, Metal) measurements are now recorded (#317) and confirm the
decision not to implement damage tracking. A recording of a real opencode session can replace
the synthetic streams if this is ever revisited.
