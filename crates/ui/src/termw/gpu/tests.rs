use super::super::frame::{blend, color_of, SELECTION};
use super::super::{cell_h, cell_w};
use super::*;

fn snapshot_frame(s: &TermShared, size: Size) -> Frame {
    let mut snap = Snapshot::default();
    snap.capture(s, s.rows().min((size.height / s.cell_h()) as usize + 1));
    build_frame(&snap, size, s.cell_w(), s.cell_h())
}

/// The frame builder as it was under the lock: cells straight from the grid, runs with
/// their own text. Kept as the reference for `snapshot_frame_matches_direct_build`.
fn direct_frame(s: &TermShared, size: Size) -> Frame {
    struct OldRun {
        col: usize,
        len: usize,
        text: String,
        fg: Color,
        bg: Color,
        bold: bool,
        italic: bool,
        underline: bool,
        strike: bool,
        cols: Vec<usize>,
    }
    let rows = s.rows().min((size.height / cell_h()) as usize + 1);
    let rc = s.term().expect("term allocated").renderable_content();
    let display_offset = rc.display_offset as i32;
    let sel = rc.selection;
    let mut lines: Vec<Vec<OldRun>> = (0..rows).map(|_| Vec::new()).collect();
    for indexed in rc.display_iter {
        let point = indexed.point;
        let vrow = point.line.0 + display_offset;
        if vrow < 0 || vrow as usize >= rows {
            continue;
        }
        let runs = &mut lines[vrow as usize];
        let col = point.column.0;
        let cell = indexed.cell;
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            if let Some(run) = runs.last_mut() {
                if run.col + run.len == col {
                    run.len += 1;
                }
            }
            continue;
        }
        let (mut fg, mut bg) = (
            color_of(&cell.fg, true, cell.flags.contains(Flags::DIM)),
            color_of(&cell.bg, false, false),
        );
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if sel.is_some_and(|r| r.contains(point)) {
            bg = blend(bg, SELECTION);
        }
        let c = if cell.flags.contains(Flags::HIDDEN) {
            ' '
        } else {
            cell.c
        };
        let (bold, italic) = (
            cell.flags.contains(Flags::BOLD),
            cell.flags.contains(Flags::ITALIC),
        );
        let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);
        let strike = cell.flags.contains(Flags::STRIKEOUT);
        match runs.last_mut() {
            Some(r)
                if r.fg == fg
                    && r.bg == bg
                    && r.bold == bold
                    && r.italic == italic
                    && r.underline == underline
                    && r.strike == strike
                    && r.col + r.len == col =>
            {
                r.text.push(c);
                r.cols.push(col);
                r.len += 1;
            }
            _ => runs.push(OldRun {
                col,
                len: 1,
                text: c.to_string(),
                fg,
                bg,
                bold,
                italic,
                underline,
                strike,
                cols: vec![col],
            }),
        }
    }
    let mut f = Frame::default();
    f.rects.push(Rect {
        x: 0.0,
        y: 0.0,
        w: size.width,
        h: size.height,
        color: BG,
    });
    for (row, runs) in lines.iter().enumerate() {
        let y = PAD_Y + row as f32 * cell_h();
        for run in runs {
            let x = PAD_X + run.col as f32 * cell_w();
            let w = run.len as f32 * cell_w();
            if run.bg != BG {
                f.rects.push(Rect {
                    x,
                    y,
                    w,
                    h: cell_h(),
                    color: run.bg,
                });
            }
            for (on, dy) in [
                (run.underline, cell_h() - 3.0),
                (run.strike, cell_h() / 2.0),
            ] {
                if on {
                    f.rects.push(Rect {
                        x,
                        y: y + dy,
                        w,
                        h: 1.0,
                        color: run.fg,
                    });
                }
            }
            for (c, &col) in run.text.chars().zip(&run.cols) {
                if c != ' ' {
                    f.glyphs.push(Glyph {
                        c,
                        style: match (run.bold, run.italic) {
                            (true, _) => Style::Bold,
                            (false, true) => Style::Italic,
                            _ => Style::Regular,
                        },
                        x: PAD_X + col as f32 * cell_w(),
                        y,
                        color: run.fg,
                    });
                }
            }
        }
    }
    f
}

#[test]
fn snapshot_frame_matches_direct_build() {
    let mut s = TermShared::new(40, 8);
    for i in 0..30 {
        s.feed(format!("history {i}\r\n").as_bytes());
    }
    s.feed(
        "plain \x1b[31mred\x1b[0m \x1b[48;5;22mbg\x1b[0m \x1b[38;2;1;2;3mrgb\x1b[0m\r\n".as_bytes(),
    );
    s.feed(
        "\x1b[1mb\x1b[3mbi\x1b[0m\x1b[3mi\x1b[0m \x1b[4mu\x1b[0m \x1b[9ms\x1b[0m\r\n".as_bytes(),
    );
    s.feed("\x1b[7minv\x1b[0m \x1b[2mdim\x1b[0m \x1b[8mhid\x1b[0m\r\n".as_bytes());
    s.feed("\x1b[41m日本語\x1b[0m a🙂b \x1b[32m日\x1b[33mx\x1b[0m\r\n".as_bytes());
    s.feed(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ \xe2\x94\x80\r\n");
    // a wide char that does not fit wraps and leaves a leading spacer
    s.feed(format!("{}日\r\n", "w".repeat(39)).as_bytes());
    let size = Size::new(400.0, 200.0);
    let same = |s: &TermShared, size: Size, what: &str| {
        assert_eq!(
            format!("{:?}", snapshot_frame(s, size)),
            format!("{:?}", direct_frame(s, size)),
            "{what}"
        );
    };
    same(&s, size, "colours, styles, wide chars, hyperlink");
    same(&s, Size::new(400.0, 40.0), "fewer rows than the grid");
    s.select_span(1, 2, 12);
    same(&s, size, "selection");
    s.scroll_display(12);
    same(&s, size, "scrollback");
    let f = snapshot_frame(&s, size);
    assert!(f.glyphs.iter().any(|g| g.c == 'h'), "history is visible");
    s.select_span(0, 0, 3);
    same(&s, size, "selection in scrollback");
    s.scroll_to_bottom();
    s.feed(b"\x1b[?1049h\x1b[2J\x1b[42malt\x1b[0m");
    same(&s, size, "alternate screen");
}

/// A PTY taller than the pane (another client's size): the bottom rows are drawn from the
/// top of the pane, so the prompt and cursor stay in view.
#[test]
fn a_taller_pty_shows_its_bottom() {
    let mut s = TermShared::new(20, 4);
    let height = 130.0;
    assert!(s.fit(300.0, height));
    let (cols, rows) = s.want();
    s.set_pty(cols, rows + 5);
    s.feed(format!("\x1b[1;1HTOP\x1b[{};1Hbot", rows + 5).as_bytes());
    let f = snapshot_frame(&s, Size::new(300.0, height));
    let last = PAD_Y + (f32::from(rows) - 1.0) * cell_h();
    assert!(
        f.glyphs.iter().any(|g| g.c == 'b' && g.y == last),
        "bottom row on the last line"
    );
    assert!(
        !f.glyphs.iter().any(|g| g.c == 'T'),
        "the top row is cropped"
    );
    assert!(
        cursor(&s, s.cell_w(), s.cell_h()).len > 0,
        "the cursor is in view"
    );
}

#[test]
fn frame_has_backgrounds_and_glyphs() {
    let mut s = TermShared::new(20, 3);
    s.feed(b"ab \x1b[41mX\x1b[0m");
    let f = snapshot_frame(&s, Size::new(400.0, 100.0));
    // full background + red cell behind X
    assert_eq!(f.rects.len(), 2);
    // spaces are not glyphs
    let cs: String = f.glyphs.iter().map(|g| g.c).collect();
    assert_eq!(cs, "abX");
    assert_eq!(f.glyphs[2].x, PAD_X + 3.0 * cell_w());
}

#[test]
fn underline_is_a_rect() {
    let mut s = TermShared::new(20, 3);
    s.feed(b"\x1b[4mU\x1b[0m");
    let f = snapshot_frame(&s, Size::new(400.0, 100.0));
    // background + underline under U
    assert_eq!(f.rects.len(), 2);
    assert_eq!(f.rects[1].h, 1.0);
}

#[test]
fn block_cursor_shows_the_glyph_under_it() {
    let mut s = TermShared::new(20, 3);
    s.feed(b"ab\x1b[D"); // cursor back onto `b`
    let c = cursor(&s, s.cell_w(), s.cell_h());
    assert_eq!(c.len, 1);
    assert_eq!(c.glyph.map(|g| g.c), Some('b'));
    // unfocused pane: hollow outline, no glyph
    s.focused = false;
    let c = cursor(&s, s.cell_w(), s.cell_h());
    assert_eq!(c.len, 4);
    assert!(c.glyph.is_none());
}

/// The GPU tests take turns: run in parallel, each creating its own instance and device, the
/// test binary crashed with SIGSEGV now and then (the app makes one device).
static GPU_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// This test's turn on the GPU, held until it ends; a failed test does not block the others.
fn gpu_turn() -> std::sync::MutexGuard<'static, ()> {
    GPU_TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A device, its queue and a pipeline for the GPU tests; `None` and a "skipped" line
/// without a wgpu adapter, a panic instead when `PROTOAGENT_REQUIRE_GPU` is set.
fn gpu() -> Option<(wgpu::Device, wgpu::Queue, Pipeline)> {
    use shader::Pipeline as _;
    let instance = wgpu::Instance::default();
    let Ok(adapter) = iced::futures::executor::block_on(
        instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
    ) else {
        assert!(
            std::env::var_os("PROTOAGENT_REQUIRE_GPU").is_none(),
            "no wgpu adapter, but PROTOAGENT_REQUIRE_GPU is set"
        );
        eprintln!("no wgpu adapter, skipped");
        return None;
    };
    let (device, queue) = iced::futures::executor::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor::default()),
    )
    .expect("device");
    let pipeline = Pipeline::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);
    Some((device, queue, pipeline))
}

/// ASCII entries come from the fast table and match the map; an unchanged cursor is not
/// uploaded again, a moved one is.
#[test]
fn ascii_fast_path_and_cursor_reuse() {
    let _turn = gpu_turn();
    use shader::Primitive as _;
    let Some((device, queue, mut pipeline)) = gpu() else {
        return;
    };
    let atlas = pipeline.atlas_mut(1.0);
    let e = atlas.get(&queue, 'a', Style::Bold).expect("a has a bitmap");
    let cached = atlas.ascii[Style::Bold as usize]['a' as usize].flatten();
    let mapped = atlas.entries[&('a', Style::Bold)].expect("in the map too");
    assert_eq!(
        (cached.map(|c| (c.u, c.v)), mapped.u),
        (Some((e.u, e.v)), e.u)
    );
    atlas.clear();
    assert!(atlas.ascii[Style::Bold as usize]['a' as usize].is_none());

    let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared.lock().unwrap().feed(b"ab");
    let grid = Grid {
        shared: Arc::clone(&shared),
    };
    let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(400.0, 100.0));
    let viewport = Viewport::with_physical_size(Size::new(400, 100), 1.0);
    let state = GridState::default();
    let draw =
        || <Grid as shader::Program<()>>::draw(&grid, &state, mouse::Cursor::Unavailable, bounds);
    let prim = draw();
    prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    fn pane(p: &mut Pipeline) -> &mut PaneBufs {
        p.panes.values_mut().next().expect("pane")
    }
    // a marker the upload would overwrite
    pane(&mut pipeline).cursor_rect_count = 99;
    draw().prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    assert_eq!(
        pane(&mut pipeline).cursor_rect_count,
        99,
        "same cursor: no upload"
    );
    shared.lock().unwrap().feed(b"c");
    draw().prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    assert_ne!(
        pane(&mut pipeline).cursor_rect_count,
        99,
        "the cursor moved"
    );
}

/// A glyph refused for space is not cached as missing: it shows once the atlas has room
/// again (#305). Skipped without a wgpu adapter.
#[test]
fn a_glyph_refused_for_space_is_not_cached_as_missing() {
    let _turn = gpu_turn();
    let Some((_, queue, mut pipeline)) = gpu() else {
        return;
    };
    let atlas = pipeline.atlas_mut(1.0);
    // full of old glyphs: refused now, cleared after the frame (#366)
    atlas.fresh = false;
    atlas.shelf_y = atlas.size;
    let epoch = atlas.epoch;
    assert!(atlas.get(&queue, 'a', Style::Regular).is_none());
    assert!(atlas.get_box(&queue, '─', 8, 16, 1).is_none());
    assert!(atlas.ascii[Style::Regular as usize]['a' as usize].is_none());
    assert!(!atlas.entries.contains_key(&('a', Style::Regular)));
    assert!(!atlas.boxes.contains_key(&('─', 8, 16)));
    assert_eq!(atlas.size, ATLAS, "old glyphs do not grow the atlas (#366)");
    assert_eq!(atlas.epoch, epoch, "no clear mid-frame (#363)");
    assert!(atlas.clear_due);
    // the end of the frame clears the atlas and the next frame gets the glyph
    shader::Pipeline::trim(&mut pipeline);
    let atlas = pipeline.atlas_mut(1.0);
    assert_eq!(atlas.epoch, epoch + 1);
    assert!(atlas.get(&queue, 'a', Style::Regular).is_some());
}

/// An overflow right after a clear grows the atlas by copying: entries keep their pixel
/// uvs and no pane has to rebuild (#363). Skipped without a wgpu adapter.
#[test]
fn growth_keeps_the_glyphs_in_place() {
    let _turn = gpu_turn();
    let Some((_, queue, mut pipeline)) = gpu() else {
        return;
    };
    let atlas = pipeline.atlas_mut(1.0);
    let a = atlas.get(&queue, 'a', Style::Regular).expect("a");
    let epoch = atlas.epoch;
    atlas.shelf_y = atlas.size;
    assert!(atlas.get(&queue, 'b', Style::Regular).is_some());
    assert_eq!(atlas.size, 2 * ATLAS, "grew");
    assert_eq!(atlas.epoch, epoch, "no rebuild");
    let kept = atlas.get(&queue, 'a', Style::Regular).expect("a");
    assert_eq!((kept.u, kept.v), (a.u, a.v));
}

/// One pane whose unique glyphs exceed the atlas: `prepare` cleared it and recursed
/// with the guard reset, until the stack overflowed (#212). Skipped without a wgpu adapter.
#[test]
fn atlas_overflow_in_one_pane_terminates() {
    let _turn = gpu_turn();
    use shader::Primitive as _;
    let Some((device, queue, mut pipeline)) = gpu() else {
        return;
    };
    // the #212 path: no room to grow
    pipeline.atlas_max = ATLAS;
    // CJK at 2x is ~30 px square: ~1500 fit the atlas, the screen has 2500 distinct ones
    let (cols, rows) = (100, 50);
    let text: String = (0..rows)
        .map(|r| {
            let line: String = (0..cols / 2)
                .filter_map(|c| char::from_u32(0x4E00 + (r * cols / 2 + c) as u32))
                .collect();
            line + "\r\n"
        })
        .collect();
    let shared = Arc::new(Mutex::new(TermShared::new(cols, rows)));
    shared.lock().unwrap().feed(text.as_bytes());
    let grid = Grid {
        shared: Arc::clone(&shared),
    };
    let size = Size::new(
        cols as f32 * cell_w() + 2.0 * PAD_X,
        rows as f32 * cell_h() + 2.0 * PAD_Y,
    );
    let bounds = Rectangle::new(iced::Point::ORIGIN, size);
    let viewport = Viewport::with_physical_size(
        Size::new((size.width * 2.0) as u32, (size.height * 2.0) as u32),
        2.0,
    );
    let prim = <Grid as shader::Program<()>>::draw(
        &grid,
        &GridState::default(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    for _ in 0..2 {
        prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    }
    // the glyphs past the end are dropped, not cleared for again (#212)
    assert_eq!(
        pipeline.atlas(2.0).expect("2.0 atlas").epoch,
        1,
        "one clear, for the first scale"
    );
    let pane = pipeline.panes.values().next().expect("pane");
    assert!(pane.glyph_count > 0);
    assert!(
        pane.glyph_count < (cols / 2 * rows) as u32,
        "the screen must overflow the atlas"
    );

    // with room to grow the same screen fits a bigger atlas, and new output no longer
    // clears it on every rebuild (#306, #331)
    let mut pipeline =
        <Pipeline as shader::Pipeline>::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);
    prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    assert!(pipeline.atlas(2.0).expect("2.0 atlas").size > ATLAS, "grew");
    let epoch = pipeline.atlas(2.0).expect("2.0 atlas").epoch;
    shared.lock().unwrap().feed(b"x");
    let prim = <Grid as shader::Program<()>>::draw(
        &grid,
        &GridState::default(),
        mouse::Cursor::Unavailable,
        bounds,
    );
    prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
    assert_eq!(
        pipeline.atlas(2.0).expect("2.0 atlas").epoch,
        epoch,
        "a rebuild keeps the atlas"
    );
}

#[test]
fn scale_key_quantizes_to_hundredths() {
    assert_eq!(scale_key(1.0), 100);
    assert_eq!(scale_key(1.004), 100);
    assert_eq!(scale_key(1.5), 150);
    assert_eq!(scale_key(2.0), 200);
    assert_eq!(scale_key(0.0), 1);
}

/// Mixed-DPI windows (1.0× and 2.0×) keep separate glyph atlases without clearing each other
/// every frame, and scale buckets are bounded by LRU eviction.
#[test]
fn mixed_dpi_scales_keep_atlases_without_clearing() {
    let _turn = gpu_turn();
    use shader::Pipeline as _;
    use shader::Primitive as _;
    let Some((device, queue, mut pipeline)) = gpu() else {
        return;
    };

    let shared_1 = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared_1.lock().unwrap().feed(b"hello 1x");
    let grid_1 = Grid {
        shared: Arc::clone(&shared_1),
    };
    let shared_2 = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared_2.lock().unwrap().feed(b"hello 2x");
    let grid_2 = Grid {
        shared: Arc::clone(&shared_2),
    };
    let state_1 = GridState::default();
    let state_2 = GridState::default();
    let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(400.0, 100.0));
    let vp_1 = Viewport::with_physical_size(Size::new(400, 100), 1.0);
    let vp_2 = Viewport::with_physical_size(Size::new(800, 200), 2.0);

    let p1 =
        <Grid as shader::Program<()>>::draw(&grid_1, &state_1, mouse::Cursor::Unavailable, bounds);
    p1.prepare(&mut pipeline, &device, &queue, &bounds, &vp_1);
    let p2 =
        <Grid as shader::Program<()>>::draw(&grid_2, &state_2, mouse::Cursor::Unavailable, bounds);
    p2.prepare(&mut pipeline, &device, &queue, &bounds, &vp_2);
    pipeline.trim();

    let epoch_1 = pipeline.atlas(1.0).expect("1.0 atlas").epoch;
    let epoch_2 = pipeline.atlas(2.0).expect("2.0 atlas").epoch;
    assert_eq!(pipeline.atlases.len(), 2);

    for _ in 0..5 {
        let p1 = <Grid as shader::Program<()>>::draw(
            &grid_1,
            &state_1,
            mouse::Cursor::Unavailable,
            bounds,
        );
        p1.prepare(&mut pipeline, &device, &queue, &bounds, &vp_1);
        let p2 = <Grid as shader::Program<()>>::draw(
            &grid_2,
            &state_2,
            mouse::Cursor::Unavailable,
            bounds,
        );
        p2.prepare(&mut pipeline, &device, &queue, &bounds, &vp_2);
        pipeline.trim();
    }

    assert_eq!(pipeline.atlases.len(), 2);
    assert_eq!(pipeline.atlas(1.0).expect("1.0 atlas").epoch, epoch_1);
    assert_eq!(pipeline.atlas(2.0).expect("2.0 atlas").epoch, epoch_2);

    // Exceeding MAX_SCALE_ATLASES evicts the least-recently-used scale bucket.
    for scale in [1.25_f32, 1.5, 1.75, 2.25, 2.5, 2.75, 3.0] {
        let _ = pipeline.atlas_for(scale, crate::termw::font_size());
    }
    assert!(pipeline.atlases.len() <= MAX_SCALE_ATLASES);
    assert!(pipeline.atlas(1.0).is_none(), "oldest scale 1.0 evicted");
    assert!(pipeline.atlas(3.0).is_some(), "newest scale retained");
}

/// Parser-under-load benchmark; numbers live in terminal-render.md §9.
/// `PROTOAGENT_UI_PROF=1 cargo test --release -p protoagent-ui --lib \
///   frame_lock_bench -- --ignored --nocapture --test-threads=1`
#[test]
#[ignore = "benchmark: needs a wgpu adapter and PROTOAGENT_UI_PROF=1"]
fn frame_lock_bench() {
    let _turn = gpu_turn();
    use crate::termw::prof;
    use shader::{Pipeline as _, Primitive as _};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    assert!(prof::on(), "run with PROTOAGENT_UI_PROF=1");
    let instance = wgpu::Instance::default();
    let adapter = iced::futures::executor::block_on(
        instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
    )
    .expect("adapter");
    let (device, queue) = iced::futures::executor::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor::default()),
    )
    .expect("device");
    eprintln!("adapter: {}", adapter.get_info().name);
    let mut pipeline = Pipeline::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);

    fn screen(cols: usize, rows: usize, kind: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for r in 0..rows * 8 {
            match kind {
                "plain" => out.extend((0..cols - 1).map(|c| b'a' + ((c + r) % 26) as u8)),
                "cyrillic" => {
                    let line: String = (0..cols - 1)
                        .map(|c| char::from_u32(0x430 + ((c + r) % 32) as u32).unwrap_or('я'))
                        .collect();
                    out.extend(line.bytes());
                }
                _ => {
                    for c in 0..cols - 1 {
                        let ch = (b'a' + ((c + r) % 26) as u8) as char;
                        let n = (c * 7 + r) % 255;
                        out.extend(format!("\x1b[38;5;{n}m{ch}").bytes());
                    }
                    out.extend(b"\x1b[0m");
                }
            }
            out.extend(b"\r\n");
        }
        out
    }

    fn line(name: &str, v: &mut [f64]) {
        v.sort_by(f64::total_cmp);
        let n = v.len().max(1);
        let at = |q: usize| v.get(n * q / 100).copied().unwrap_or(0.0);
        eprintln!(
            "  {name:<12} p50 {:>7.3} p99 {:>7.3} ms (n={})",
            at(50),
            at(99),
            v.len()
        );
    }

    for (cols, rows, kind) in [
        (286, 63, "plain"),
        (286, 63, "cyrillic"),
        (286, 63, "colour"),
        (120, 80, "colour"),
    ] {
        let stream = screen(cols, rows, kind);
        let (w, h) = (
            cols as f32 * cell_w() + 2.0 * PAD_X,
            rows as f32 * cell_h() + 2.0 * PAD_Y,
        );
        let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(w, h));
        let viewport = Viewport::with_physical_size(Size::new(w as u32, h as u32), 1.0);
        let shared = Arc::new(Mutex::new(TermShared::new(cols, rows)));
        shared.lock().unwrap().feed(&stream);
        let grid = Grid {
            shared: Arc::clone(&shared),
        };
        let state = GridState::default();
        let delta = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / 1e6;

        // one draw + prepare, paced like the worker's 8 ms wake-up
        let mut frame_loop = |secs: u64, pace: bool, bump: bool| {
            let (mut wait, mut hold, mut build, mut draw, mut prep) =
                (vec![], vec![], vec![], vec![], vec![]);
            let end = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < end {
                if bump {
                    shared.lock().unwrap().gen += 1;
                }
                delta(&prof::LOCK_WAIT_NS);
                delta(&prof::LOCK_HOLD_NS);
                delta(&prof::FRAME_NS);
                let t = Instant::now();
                let prim = <Grid as shader::Program<()>>::draw(
                    &grid,
                    &state,
                    mouse::Cursor::Unavailable,
                    bounds,
                );
                draw.push(t.elapsed().as_secs_f64() * 1e3);
                wait.push(delta(&prof::LOCK_WAIT_NS));
                hold.push(delta(&prof::LOCK_HOLD_NS));
                build.push(delta(&prof::FRAME_NS));
                let t = Instant::now();
                prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
                prep.push(t.elapsed().as_secs_f64() * 1e3);
                queue.submit([]);
                let _ = device.poll(wgpu::PollType::Poll);
                if pace {
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
            line("draw total", &mut draw);
            line("frame build", &mut build);
            line("lock wait", &mut wait);
            line("lock hold", &mut hold);
            line("prepare", &mut prep);
        };

        eprintln!("{kind} {cols}x{rows}, no parser, unpaced");
        frame_loop(2, false, true);

        // relock: the unyielding loop that starved the UI; feed_chunks: the worker's real
        // pacing on a log replay; gap: 200 us stands for the socket read between batches
        for mode in ["relock", "feed_chunks", "gap"] {
            eprintln!("{kind} {cols}x{rows}, parser {mode}, 8 ms pace");
            let stop = Arc::new(AtomicBool::new(false));
            let worker = {
                let (shared, stop, stream) =
                    (Arc::clone(&shared), Arc::clone(&stop), stream.clone());
                std::thread::spawn(move || {
                    let (mut bytes, mut waits, t0) = (0usize, Vec::new(), Instant::now());
                    'run: loop {
                        for chunk in stream.chunks(crate::termw::FEED_CHUNK) {
                            if stop.load(Relaxed) {
                                break 'run;
                            }
                            let t = Instant::now();
                            let mut s = shared.lock().unwrap();
                            waits.push(t.elapsed().as_secs_f64() * 1e3);
                            s.feed(chunk);
                            bytes += chunk.len();
                            drop(s);
                            match mode {
                                "feed_chunks" => std::thread::sleep(crate::termw::FEED_YIELD),
                                "gap" => std::thread::sleep(Duration::from_micros(200)),
                                _ => {}
                            }
                        }
                    }
                    (bytes as f64 / 1e6 / t0.elapsed().as_secs_f64(), waits)
                })
            };
            frame_loop(4, true, false);
            stop.store(true, Relaxed);
            let (mbs, mut waits) = worker.join().expect("worker");
            line("worker wait", &mut waits);
            eprintln!("  feed {mbs:.1} MB/s");
        }
    }
}

/// Damage on the alternate screen when a TUI redraws in place (#317); numbers live in
/// terminal-render.md §9. Each scenario writes one TUI frame, then reads `term.damage()`
/// (lines damaged, or full) and times a full `draw` + `prepare` of the pane.
/// `cargo test --release -p protoagent-ui --lib alt_screen_damage_bench -- --ignored --nocapture`
#[test]
#[ignore = "benchmark: needs a wgpu adapter"]
fn alt_screen_damage_bench() {
    let _turn = gpu_turn();
    use alacritty_terminal::term::TermDamage;
    use shader::{Pipeline as _, Primitive as _};
    use std::fmt::Write as _;
    use std::time::Instant;

    let instance = wgpu::Instance::default();
    let adapter = iced::futures::executor::block_on(
        instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
    )
    .expect("adapter");
    let (device, queue) = iced::futures::executor::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor::default()),
    )
    .expect("device");
    eprintln!("adapter: {}", adapter.get_info().name);
    let mut pipeline = Pipeline::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);

    let (cols, rows) = (286usize, 63usize);
    // message area of the TUI: rows 2..=rows-3 (1-based); header above, input and status below
    let (top, bottom) = (2usize, rows - 2);
    let height = bottom - top + 1;
    let word = |i: usize| ["the ", "agent ", "writes ", "a ", "reply ", "token ", "by "][i % 7];

    // "status": only the spinner / status line changes (a TUI waiting on the model)
    // "diff": streaming text; a diff renderer rewrites every row whose text changed, so when
    //         the text moves up a row each line of the area is rewritten by CUP, no scroll
    // "decstbm": the same text scrolled with a scroll region and a newline at its bottom
    for mode in ["status", "diff", "decstbm"] {
        let shared = Arc::new(Mutex::new(TermShared::new(cols, rows)));
        let mut setup = String::from("\x1b[?1049h\x1b[2J\x1b[1;1H\x1b[7m header \x1b[0m");
        if mode == "decstbm" {
            let _ = write!(setup, "\x1b[{top};{bottom}r");
        }
        shared.lock().unwrap().feed(setup.as_bytes());
        shared.lock().unwrap().term_mut().reset_damage();
        let grid = Grid {
            shared: Arc::clone(&shared),
        };
        let state = GridState::default();
        let (w, h) = (
            cols as f32 * cell_w() + 2.0 * PAD_X,
            rows as f32 * cell_h() + 2.0 * PAD_Y,
        );
        let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(w, h));
        let viewport = Viewport::with_physical_size(Size::new(w as u32, h as u32), 1.0);

        // a full message area to start from, as in a session with history
        let mut lines: Vec<String> = (0..height)
            .map(|r| {
                (0..cols - 1)
                    .map(|c| word(c + r).as_bytes()[c % 2] as char)
                    .collect()
            })
            .collect();
        lines.push(String::new());
        let mut shown: Vec<String> = vec![String::new(); height];
        let mut first = String::new();
        let start = lines.len() - height;
        for (r, text) in lines[start..].iter().enumerate() {
            let _ = write!(first, "\x1b[{};1H{text}", top + r);
            shown[r] = text.clone();
        }
        shared.lock().unwrap().feed(first.as_bytes());
        shared.lock().unwrap().term_mut().reset_damage();
        let (mut damaged, mut full, mut frames) = (Vec::new(), 0usize, 0usize);
        let (mut draw, mut prep) = (Vec::new(), Vec::new());
        for i in 0..2000 {
            let mut out = String::new();
            match mode {
                "status" => {
                    let spin = ['|', '/', '-', '\\'][i % 4];
                    let _ = write!(out, "\x1b[{rows};1H\x1b[2K {spin} working {i}");
                }
                _ => {
                    let w = word(i);
                    let newline = lines.last().map_or(0, String::len) + w.len() > cols - 1;
                    if newline {
                        lines.push(String::new());
                    }
                    lines.last_mut().expect("non-empty").push_str(w);
                    if mode == "diff" {
                        let start = lines.len().saturating_sub(height);
                        for (r, text) in lines[start..].iter().enumerate() {
                            if shown[r] != *text {
                                let _ = write!(out, "\x1b[{};1H\x1b[2K{text}", top + r);
                                shown[r] = text.clone();
                            }
                        }
                    } else {
                        if newline {
                            // the area is full from the start: a new line scrolls it
                            let _ = writeln!(out, "\x1b[{bottom};1H");
                        }
                        let row = bottom;
                        let _ = write!(out, "\x1b[{row};1H{}", lines.last().expect("non-empty"));
                    }
                }
            }
            let mut s = shared.lock().unwrap();
            s.feed(out.as_bytes());
            match s.term_mut().damage() {
                TermDamage::Full => full += 1,
                TermDamage::Partial(it) => damaged.push(it.count() as f64),
            }
            s.term_mut().reset_damage();
            drop(s);
            frames += 1;
            let t = Instant::now();
            let prim = <Grid as shader::Program<()>>::draw(
                &grid,
                &state,
                mouse::Cursor::Unavailable,
                bounds,
            );
            draw.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
            prep.push(t.elapsed().as_secs_f64() * 1e3);
            queue.submit([]);
            let _ = device.poll(wgpu::PollType::Poll);
        }
        let pct = |v: &mut Vec<f64>, q: usize| {
            v.sort_by(f64::total_cmp);
            v.get(v.len() * q / 100).copied().unwrap_or(0.0)
        };
        eprintln!(
            "{mode} {cols}x{rows}: {frames} frames, full damage {full}, partial lines p50 {} p99 {} max {}",
            pct(&mut damaged, 50),
            pct(&mut damaged, 99),
            damaged.last().copied().unwrap_or(0.0),
        );
        eprintln!(
            "  draw p50 {:.3} p99 {:.3} ms, prepare p50 {:.3} p99 {:.3} ms",
            pct(&mut draw, 50),
            pct(&mut draw, 99),
            pct(&mut prep, 50),
            pct(&mut prep, 99),
        );
    }
}
