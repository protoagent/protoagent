# Ghostty 1.4 Renderer: What Changed and What Applies to Us

Date: 2026-10-31. Comparison baseline: `crates/ui/src/termw/gpu.rs` at `ca96c22`
(iced 0.14, wgpu 27, alacritty_terminal 0.26). Paths and line numbers below are as of that commit; after
#620 `termw/gpu.rs` was split: `Grid::draw`, `build_frame`, `cursor` remained in `termw/gpu.rs`,
instance encoding — `termw/gpu/encode.rs`, atlas — `termw/gpu/atlas.rs`, shader and
pipeline — `termw/gpu/pipeline.rs`.

> **Status:** Recommendations #1 (moving `build_frame` out of the `TermShared` lock, zero-alloc
> `Run`, and `prof` metrics) and #6 (`terminal-render.md` §8 libghostty timeline) were implemented
> on 2026-10-31; see `docs/components/terminal-render.md` §9 for before/after benchmarks.

**Release exists:** Ghostty 1.4.0 shipped on 2026-10-27
([release notes](https://ghostty.org/docs/install/release-notes/1-4-0), tag `v1.4.0`,
milestone 1.4.0: 1299 closed issues). Ghostty numbers below are taken from these notes and PRs.
Estimates of gains, effort, and risk for us are **my estimates**, not facts from the sources.

## Conclusion

The main takeaway for us is not the new OpenGL renderer (it solves a GTK problem we do not have), but
reducing per-frame lock hold time. Our `build_frame` on a fully colored 286×63 screen holds
`TermShared` for 3.8 ms (p50) at an 8 ms frame interval, which is 9× more expensive than plain text.
Some of the other 1.4 ideas are already implemented in our codebase.

## What Changed in Ghostty 1.4

| Change | Why | Numbers from Source | Source |
|---|---|---|---|
| Linux: EGL rendering on its own thread, frame handed to GTK as DMABUF; `GtkGLArea` removed | `GtkGLArea` context lives on the main thread and forced GL calls to stay there; interacted poorly with triple buffering | no numbers; claimed "should greatly reduce tearing". Without DMABUF export — copy through CPU | [notes](https://ghostty.org/docs/install/release-notes/1-4-0), [#14052](https://github.com/ghostty-org/ghostty/pull/14052) |
| EGL display obtained from GTK when possible | otherwise a different GPU could be selected, yielding incompatible DMABUF modifiers | no numbers | [#14636](https://github.com/ghostty-org/ghostty/pull/14636) |
| Native fractional scale in GTK | 1:1 texture with device pixels; text and box-drawing are sharp at 125%/150% | no numbers | [#14269](https://github.com/ghostty-org/ghostty/pull/14269) |
| `RenderState.update`: `beginUpdate`/`endUpdate` phases, page-chunk traversal, masked vector compares | data is collected under lock and processed without it; lock stalls the I/O thread during colored scroll | 120×80, M4 Max: clean 202→19 ns; 1 dirty row 290→54 ns; full styled 9.3→2.4 µs (total 8.0); 250×150 styled 49.9→9.4 µs (total 31.6); plain 1.9→1.9 µs | [#13227](https://github.com/ghostty-org/ghostty/pull/13227) |
| Glyph and codepoint cache keys — packed `u64`; nerd-font constraints table | cheap comparison and hashing on the hot path | `renderGlyph` 22%→1.8% of profile, but fps 766→774 (~1%); `CodepointKey` fps 749→772 (3%); `getConstraint` ~16%→0.7%, fps flat | [#14300](https://github.com/ghostty-org/ghostty/pull/14300), [#14301](https://github.com/ghostty-org/ghostty/pull/14301), [#14420](https://github.com/ghostty-org/ghostty/pull/14420) |
| No link-buffer allocations without active links | buffers grew with viewport and were built on frame update | no numbers | [#13258](https://github.com/ghostty-org/ghostty/pull/13258) |
| macOS: display link parks when idle; unfocused surfaces draw on vsync instead of every write | unfocused did a Metal submit on every PTY wakeup; PR notes that AI agent UIs love animations | link start/stop 103–121 µs per frame vs 29–35 µs when running continuously | [#14035](https://github.com/ghostty-org/ghostty/pull/14035), [#14068](https://github.com/ghostty-org/ghostty/pull/14068) |
| Hidden surfaces release GPU resources (macOS); hidden GTK tabs do not render | resources were held for the entire lifetime of the surface | 1 visible + 20 hidden, Metal: 384.6→18.3 MiB; restore 0.43 ms average | [#14017](https://github.com/ghostty-org/ghostty/pull/14017), [#12760](https://github.com/ghostty-org/ghostty/pull/12760) |
| Metal buffer growth without extra allocation | bug: double multiplication by `sizeOf` | no numbers | [#13490](https://github.com/ghostty-org/ghostty/pull/13490) |
| Idle scrollback compression | resident history memory | −70…90% on typical text; default limit 10→50 MB | [notes](https://ghostty.org/docs/install/release-notes/1-4-0) |
| Kitty graphics: animation, relative placements, SIMD parsing | 100% of spec | ~16× faster parsing 64 MiB, x86_64 Linux | [notes](https://ghostty.org/docs/install/release-notes/1-4-0) |
| I/O and parser (not renderer, but affects the thread) | | ASCII 128→725 MB/s in parser bench; `cat` 150 MB on macOS 1.5 s→566 ms | [notes](https://ghostty.org/docs/install/release-notes/1-4-0) |

The author of #13227 writes that they do not expect a noticeable difference for users: that path was
already fast. Our case is different, see below.

## Our Renderer Today

- `Grid::draw` on the UI thread holds `shared.lock()` for the entire `build_frame` (`gpu.rs:50`); the worker
  feeds the terminal under the same lock in 64 KiB chunks (`termworker.rs`), waking the UI at most every 8 ms.
- Every new `gen` rebuilds the frame and re-uploads all instances (`write_buffer`);
  `Term::damage()` is unused, even though alacritty_terminal 0.26 provides it.
- `build_lines` constructs a `Run` with text for each span of the same style.
- Glyphs: `HashMap<(char, Style), _>` with the default hasher, one lookup per glyph in `prepare`.
- `ICED_PRESENT_MODE=no_vsync`: per the comment in `main.rs`, wgpu picks Immediate, then Mailbox,
  then Fifo.
- Hidden panes already skip drawing, `trim` frees their buffers; the atlas is shared, 4 MB.

### Benchmark (2026-10-31)

Headless, without GPU, daemon, or UI: temporary `#[ignore]` test, not committed to the repo. Release,
i9-11900KF. `feed` — 64 MB through `TermShared::feed`, `build_frame` — 2000 runs on a pre-populated
grid; this is time under lock. Machine idleness was not enforced, so p99 is noisy.

| Screen | feed, MB/s | `build_frame` p50 / p99 | glyphs | instances, KB |
|---|---|---|---|---|
| plain 286×63 | 52 | 0.43 / 3.8 ms | 17 670 | 897 |
| Cyrillic 286×63 | 79 | 0.38 / 4.1 ms | 17 670 | 897 |
| colored, color change on every glyph, 286×63 | 96 | **3.8 / 10.9 ms** | 8 804 | 447 |
| same colored, 120×80 | 84 | **1.8 / 6.3 ms** | 4 661 | 236 |

`cursor()` — ~40 ns. `Cell` is 24 bytes, so a full scrollback of 10 000 lines × 286 columns ≈
69 MB. Colored `feed` is higher in MB/s because the bytes there are mostly escape sequences.
The colored scenario is intentionally worst-case; real agent output is milder. The plain and Cyrillic rows
for 120×80 were lost when the output was truncated. `prepare` and lock wait time were not measured here.

**Ghostty's numbers and ours are not directly comparable:** their `RenderState.update` is just a snapshot on a different
machine; our `build_frame` also builds `Run`s and instances. The overall takeaway is the same: we do the entire
frame build under lock.

## Applicability of Ideas

| Idea | Applicable | Expected Gain | Effort | Risk |
|---|---|---|---|---|
| Frame assembly outside lock (`begin/endUpdate`) and zero allocations per run | yes, direct analogue | lock on colored screen — from 3.8 ms roughly down to fractions of a ms; worker waits less; UI thread benefits only from dropping allocations | 0.5–1 day | low: `build_frame` is test-covered; needs a cell snapshot, cf. `terminal-render.md` §8 |
| Fast glyph lookup (array for ASCII/Cyrillic instead of `HashMap`) | yes | unknown: `prepare` wasn't measured; in Ghostty the profile changed a lot, fps by 1–3% | 0.5 day | low; profile `prepare` first via `PROTOAGENT_UI_PROF` |
| Partial update via `Term::damage()` | yes, conditionally | on typing — one line instead of 897 KB; on scroll no gain, entire screen is dirty | 1–2 days | medium: stale lines on screen. `terminal-render.md` §3 deferred this until measured |
| vsync instead of Immediate; frame cap on unfocused panes | partially | already have 8 ms coalescing and redraw-on-change. vsync will bring back the input latency it was removed for | 0.5 day for experiment | medium: `key→frame` regression |
| Custom render thread, DMABUF | no | present is owned by iced; we don't have the `GtkGLArea` problem | large | high: bypassing iced |
| Triple buffering | no separate work | determined by wgpu swapchain and driver | — | — |
| Fractional scale | already exists | `Geo` snaps positions to screen pixels, box-drawing uses exact cell bounds; visually verify at 125%/150% | — | — |
| Freeing resources of hidden panes | already exists | `trim`, shared atlas | — | — |
| Buffer growth | no bug | `Buf::write` counts in bytes | — | — |
| Scrollback compression | no | that's VT engine storage; we have ≤ ~69 MB per pane | engine fork | high |
| Kitty graphics | not now | requires a different VT engine | large | see libghostty |
| libghostty-vt | too early | API is still WIP, no tag; release notes expect it by Ghostty 1.5 (planned: March 2027) | — | **`terminal-render.md` §8 is outdated**: it expects a stable release starting with 1.4 |

## Recommendation

1. **Do:** capture `prepare` and lock wait in `prof`, then move frame assembly out of the lock and
   eliminate `Run` allocations. The only idea confirmed by our benchmark.
2. **Do after measuring:** array for common glyphs, if `prepare` turns out to be a noticeable share.
3. **Defer:** `damage` updates; needed only if uploading 897 KB shows up in `prepare`.
4. **Verify manually:** actual present mode and tearing on Wayland, sharpness at 125%/150%.
5. **Do not do:** render thread, DMABUF, scrollback compression, Kitty graphics, migrating to libghostty.
6. **Update doc:** libghostty timeline in `terminal-render.md` §8.
