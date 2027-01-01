use super::*;

/// Stream-json split across reads becomes feed items; terminal text and a reset leave
/// nothing behind.
#[test]
fn output_lines_fold_into_the_feed() {
    use protoagent_core::feed::Item;
    let shared = Mutex::new(TermShared::new(80, 24));
    let items = || {
        shared
            .lock()
            .unwrap()
            .feed
            .lock()
            .unwrap()
            .feed()
            .items
            .clone()
    };
    feed_chunks(
        &shared,
        b"\x1b[1mprompt\r\n{\"type\":\"user\",\"message\":{\"con",
    );
    assert!(items().is_empty(), "half a line waits");
    feed_chunks(&shared, b"tent\":\"hi\"}}\n");
    assert!(matches!(&items()[..], [Item::User { text, .. }] if text == "hi"));
    shared.lock().unwrap().reset();
    assert!(items().is_empty());
    // a terminal pane keeps no feed; a feed pane feeds no grid
    shared.lock().unwrap().feed_view = Some(false);
    feed_chunks(
        &shared,
        b"{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
    );
    assert!(items().is_empty());
    shared.lock().unwrap().feed_view = Some(true);
    let gen = shared.lock().unwrap().gen;
    feed_chunks(
        &shared,
        b"{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
    );
    assert_eq!(items().len(), 1);
    assert_eq!(shared.lock().unwrap().gen, gen, "the grid saw nothing");
}

#[test]
fn metrics_at_13px_match_the_old_constants() {
    assert_eq!(letter_spacing_at(13.0), 0.5);
    assert_eq!(cell_w_at(13.0), 13.0 * 0.6 + 0.5);
    assert_eq!(cell_h_at(13.0), 17.5);
    assert_eq!(font_size(), FONT_DEFAULT);
}

/// Starvation itself is timing: `relock` vs `feed_chunks` in `gpu::frame_lock_bench` shows it.
#[test]
fn feed_chunks_feeds_all_in_one_lock_per_chunk() {
    let shared = Mutex::new(TermShared::new(80, 24));
    let gen = shared.lock().unwrap().gen;
    feed_chunks(&shared, &vec![b'x'; 2 * FEED_CHUNK + 1]);
    assert_eq!(shared.lock().unwrap().gen, gen.wrapping_add(3));
}

/// A finished mouse selection carries its text (copy on select); a bare click carries none.
#[test]
fn released_selection_carries_its_text() {
    let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared.lock().unwrap().feed(b"see https://example.com/x ok");
    let w = TerminalWidget {
        shared,
        ctrl_scroll: 3,
        mouse_mods: keyboard::Modifiers::CTRL,
    };
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(1000.0, 1000.0));
    let mut send = |ev: mouse::Event, col: f32| {
        let at = Cursor::Available(Point::new(col * cell_w(), cell_h() * 0.5));
        w.handle::<TermWidgetMsg>(&mut st, Event::Mouse(ev), bounds, at)
            .1
    };
    let moved = mouse::Event::CursorMoved {
        position: Point::ORIGIN,
    };

    send(mouse::Event::ButtonPressed(Button::Left), 1.1);
    assert!(matches!(
        send(mouse::Event::ButtonReleased(Button::Left), 1.1),
        Some(TermWidgetMsg::Changed)
    ));

    send(mouse::Event::ButtonPressed(Button::Left), 4.1);
    send(moved, 8.9);
    match send(mouse::Event::ButtonReleased(Button::Left), 8.9) {
        Some(TermWidgetMsg::Selected(text)) => assert_eq!(text, "https"),
        m => panic!("expected Selected, got {m:?}"),
    }
}

/// A selection dragged above the pane scrolls the history and grows to the edge row;
/// back inside, the scroll stops.
#[test]
fn selection_dragged_out_autoscrolls() {
    let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared
        .lock()
        .unwrap()
        .feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\nh\r\ni\r\nj");
    let w = TerminalWidget {
        shared: shared.clone(),
        ctrl_scroll: 3,
        mouse_mods: keyboard::Modifiers::CTRL,
    };
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::new(0.0, 100.0), Size::new(1000.0, 3.0 * cell_h()));
    let mut send = |ev: Event, y: f32| {
        let at = Cursor::Available(Point::new(0.1 * cell_w(), y));
        canvas::Program::<TermWidgetMsg>::update(&w, &mut st, &ev, bounds, at)
    };
    let moved = Event::Mouse(mouse::Event::CursorMoved {
        position: Point::ORIGIN,
    });
    let redraw = |t: Instant| Event::Window(iced::window::Event::RedrawRequested(t));
    let offset = || {
        shared
            .lock()
            .unwrap()
            .term()
            .unwrap()
            .grid()
            .display_offset()
    };

    // press on the last row, drag above the pane
    let bottom = 100.0 + 2.5 * cell_h();
    send(
        Event::Mouse(mouse::Event::ButtonPressed(Button::Left)),
        bottom,
    );
    send(moved.clone(), 50.0);
    let t = Instant::now();
    assert!(send(redraw(t), 50.0).is_some());
    assert!(offset() > 0, "scrolled into the history");
    // the next step waits for its time
    let before = offset();
    send(redraw(t + Duration::from_millis(10)), 50.0);
    assert_eq!(offset(), before);
    send(redraw(t + Duration::from_millis(60)), 50.0);
    assert!(offset() > before);
    // back inside: no scroll
    send(moved.clone(), 110.0);
    let before = offset();
    assert!(send(redraw(t + Duration::from_millis(200)), 110.0).is_none());
    assert_eq!(offset(), before);
    send(moved, 50.0);
    send(redraw(t + Duration::from_millis(300)), 50.0);
    let text = shared.lock().unwrap().selection_text().unwrap();
    // from the top of the history to the pressed cell's left side
    assert_eq!(text, "a\nb\nc\nd\ne\nf\ng\nh\ni");
}

/// Moves within one cell and link-hover changes do not rebuild the grid frame (`gen`).
#[test]
fn hover_and_same_cell_moves_keep_gen() {
    let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared.lock().unwrap().feed(b"see https://example.com/x ok");
    let w = TerminalWidget {
        shared: shared.clone(),
        ctrl_scroll: 3,
        mouse_mods: keyboard::Modifiers::CTRL,
    };
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(1000.0, 1000.0));
    let at = |col: f32| Cursor::Available(Point::new(col * cell_w(), cell_h() * 0.5));
    let gen = || shared.lock().unwrap().gen;
    let send = |st: &mut WidgetState, ev: Event, col: f32| {
        w.handle::<TermWidgetMsg>(st, ev, bounds, at(col)).1
    };
    let moved = || {
        Event::Mouse(mouse::Event::CursorMoved {
            position: Point::ORIGIN,
        })
    };

    // selection: a move inside the cell changes nothing, the next cell does
    send(
        &mut st,
        Event::Mouse(mouse::Event::ButtonPressed(Button::Left)),
        1.1,
    );
    let g = gen();
    assert!(send(&mut st, moved(), 1.2).is_none());
    assert_eq!(gen(), g, "same cell, same side");
    assert!(matches!(
        send(&mut st, moved(), 2.1),
        Some(TermWidgetMsg::Changed)
    ));
    assert_ne!(gen(), g, "the selection grew");
    send(
        &mut st,
        Event::Mouse(mouse::Event::ButtonReleased(Button::Left)),
        2.1,
    );

    // Ctrl over a link: highlighted and cleared with a redraw, but no new frame
    send(
        &mut st,
        Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL)),
        0.0,
    );
    let g = gen();
    assert!(matches!(
        send(&mut st, moved(), 6.0),
        Some(TermWidgetMsg::Changed)
    ));
    assert!(shared.lock().unwrap().hover_link.is_some());
    let up = Event::Keyboard(keyboard::Event::ModifiersChanged(
        keyboard::Modifiers::empty(),
    ));
    assert!(matches!(
        send(&mut st, up, 6.0),
        Some(TermWidgetMsg::Changed)
    ));
    assert!(shared.lock().unwrap().hover_link.is_none());
    assert_eq!(gen(), g, "hover lives in the overlay");

    // the wheel down at the bottom of the history moves nothing: no message, no frame (#376)
    let down = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    });
    assert!(send(&mut st, down, 1.0).is_none());
    assert_eq!(gen(), g);
    // a move outside the pane is not this pane's
    let away = Cursor::Available(Point::new(-5.0, -5.0));
    let (status, m) = w.handle::<TermWidgetMsg>(&mut st, moved(), bounds, away);
    assert!(matches!(status, Status::Ignored) && m.is_none());
}

/// A link opens with the configured modifier, not with the preset's Ctrl.
#[test]
fn link_click_uses_the_configured_modifier() {
    let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
    shared.lock().unwrap().feed(b"see https://example.com/x ok");
    let w = TerminalWidget {
        shared,
        ctrl_scroll: 3,
        mouse_mods: keyboard::Modifiers::ALT,
    };
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(1000.0, 1000.0));
    let at = Cursor::Available(Point::new(6.0 * cell_w(), cell_h() * 0.5));
    let mut click = |m: keyboard::Modifiers| {
        let mods = Event::Keyboard(keyboard::Event::ModifiersChanged(m));
        w.handle::<TermWidgetMsg>(&mut st, mods, bounds, at);
        let press = Event::Mouse(mouse::Event::ButtonPressed(Button::Left));
        let got = w.handle::<TermWidgetMsg>(&mut st, press, bounds, at).1;
        let release = Event::Mouse(mouse::Event::ButtonReleased(Button::Left));
        w.handle::<TermWidgetMsg>(&mut st, release, bounds, at);
        got
    };
    assert!(!matches!(
        click(keyboard::Modifiers::CTRL),
        Some(TermWidgetMsg::OpenUrl(_))
    ));
    assert!(matches!(
        click(keyboard::Modifiers::ALT),
        Some(TermWidgetMsg::OpenUrl(u)) if u == "https://example.com/x"
    ));
}

/// One `true` per real resize: a pane whose worker cannot take `pending_pty` (Backoff)
/// no longer queues a Wake on every layout (#332).
#[test]
fn fit_reports_only_a_size_change() {
    let mut s = TermShared::new(10, 4);
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    assert!(s.fit(w, h));
    assert!(!s.fit(w, h), "same size again");
    assert!(s.pending_pty.is_some(), "still pending for the worker");
    assert!(!s.fit(10.0, 10.0), "a crumb layout is ignored");
}

#[test]
fn unfocused_fit_updates_want_without_queueing_pending_pty() {
    let mut s = TermShared::new(10, 4);
    s.focused = false;
    let gen0 = s.gen;
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    assert!(s.fit(w, h));
    assert_ne!(s.want(), (10, 4));
    assert_eq!(
        (s.cols(), s.rows()),
        (10, 4),
        "unfocused fit keeps the grid at the PTY size so output parses accurately"
    );
    assert_eq!(
        s.pending_pty, None,
        "unfocused panes must not hijack the PTY on layout resize"
    );
    assert_eq!(s.reclaim(), Some(s.want()));
    assert_ne!(s.gen, gen0, "unfocused fit touches gen for crop redraw");

    // Once focused, the deferred resize is promoted locally and queued for the PTY.
    s.focused = true;
    assert!(s.fit(w, h));
    assert_eq!((s.cols() as u16, s.rows() as u16), s.want());
    assert_eq!(s.pending_pty, Some(s.want()));
    assert_eq!(s.reclaim(), None);
    assert!(!s.fit(w, h), "no duplicate resize after promotion");
}

#[test]
fn set_pty_matching_want_clears_deferred_resize() {
    let mut s = TermShared::new(10, 4);
    s.focused = false;
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    assert!(s.fit(w, h));
    let want = s.want();
    assert_eq!(s.pending_pty, None);

    // PTY already reached `want` from another client while this pane was unfocused.
    s.set_pty(want.0, want.1);
    assert_eq!(s.reclaim(), None);

    s.focused = true;
    assert!(!s.fit(w, h), "no redundant resize when PTY already matches");
    assert_eq!(s.pending_pty, None);
}

#[test]
fn focused_fit_matching_pty_preserves_pending_ping_pong_and_changing_dim_clears_it() {
    let mut s = TermShared::new(10, 4);
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    let cols = ((w - 2.0 * PAD_X) / cell_w()) as u16;
    let rows = ((h - 2.0 * PAD_Y) / cell_h()) as u16;

    // PTY already matches the pane's area (e.g., from AttachEvent::Size).
    s.set_pty(cols, rows);
    s.pending_ping_pong = true;
    let gen0 = s.gen;
    assert!(!s.fit(w, h));
    assert_eq!(s.want(), (cols, rows));
    assert_ne!(s.gen, gen0, "crop redraw still runs");
    assert_eq!(s.pending_pty, None);
    assert!(s.pending_ping_pong);

    // Changing `dim` delivers SIGWINCH, so any deferred ping-pong is cleared.
    let (w2, h2) = (50.0 * cell_w(), 24.0 * cell_h());
    assert!(s.fit(w2, h2));
    assert_eq!(s.pending_pty, Some(s.want()));
    assert!(!s.pending_ping_pong);
}

#[test]
fn take_reclaim_clears_deferred_resize_and_pending_ping_pong() {
    let mut s = TermShared::new(10, 4);
    s.focused = false;
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    assert!(s.fit(w, h));
    let want = s.want();
    s.pending_ping_pong = true;

    assert_eq!(s.take_reclaim(), Some(want));
    assert!(!s.pending_ping_pong);
    // `deferred_resize` was cleared too: focusing at the same `want` queues no duplicate resize.
    s.focused = true;
    assert!(!s.fit(w, h));
    assert_eq!(s.pending_pty, None);
}

/// The grid follows the PTY whoever resized it, and the pane keeps the size it wants: a
/// later layout at the same size does not fight the other client, typing does.
#[test]
fn grid_follows_the_pty_size() {
    let mut s = TermShared::new(10, 4);
    let (w, h) = (40.0 * cell_w(), 20.0 * cell_h());
    assert!(s.fit(w, h));
    let want = s.want();
    assert_eq!((s.cols() as u16, s.rows() as u16), want);
    assert_eq!(s.reclaim(), None);
    s.set_pty(100, 30);
    assert_eq!((s.cols(), s.rows()), (100, 30));
    assert!(!s.fit(w, h), "the pane's own size did not change");
    assert_eq!(s.reclaim(), Some(want));
    assert_eq!(
        s.crop(),
        30 - usize::from(want.1),
        "a taller PTY shows its bottom"
    );
    s.set_pty(want.0, want.1);
    assert_eq!(s.reclaim(), None);
    assert_eq!(s.crop(), 0);
}

#[test]
fn reset_keeps_pane_state() {
    let cell = |s: &TermShared| s.term().unwrap().grid()[GPoint::new(Line(0), Column(0))].c;
    let mut s = TermShared::new(10, 3);
    s.feed(b"X");
    (s.focused, s.visible, s.pending_pty) = (false, false, Some((12, 4)));
    let gen = s.gen;
    s.reset();
    assert_eq!(cell(&s), ' ');
    assert_ne!(s.gen, gen);
    assert_eq!(
        (s.focused, s.visible, s.pending_pty),
        (false, false, Some((12, 4)))
    );
    assert_eq!((s.cols(), s.rows()), (10, 3));
}

#[test]
fn xterm_256_palette() {
    let rgb = |c: Color| {
        (
            (c.r * 255.0).round() as u8,
            (c.g * 255.0).round() as u8,
            (c.b * 255.0).round() as u8,
        )
    };
    assert_eq!(rgb(indexed_color(16)), (0, 0, 0));
    assert_eq!(rgb(indexed_color(21)), (0, 0, 255));
    assert_eq!(rgb(indexed_color(196)), (255, 0, 0));
    assert_eq!(rgb(indexed_color(231)), (255, 255, 255));
    assert_eq!(rgb(indexed_color(232)), (8, 8, 8));
}

#[test]
fn links_in_row_map_to_columns() {
    let mut t = TermShared::new(80, 5);
    t.feed("см. https://github.com/o/r/pull/7, ок".as_bytes());
    let l = t.link_at(0, 10).expect("link under column 10");
    assert_eq!(l.url, "https://github.com/o/r/pull/7");
    assert_eq!(l.segments, vec![(0, 4, 4 + l.url.len())]);
    assert!(t.link_at(0, 1).is_none());
}

#[test]
fn wrapped_link_is_whole() {
    // 20 columns: link wraps onto the second line
    let mut t = TermShared::new(20, 5);
    t.feed(b"go https://example.com/a/very/long ok");
    let l = t.link_at(1, 2).expect("click on second half");
    assert_eq!(l.url, "https://example.com/a/very/long");
    assert_eq!(l.segments.len(), 2);
    assert_eq!(t.link_at(0, 5).map(|l| l.url), Some(l.url));
}

#[test]
fn synchronized_update_is_applied_whole() {
    let cell = |s: &TermShared| s.term().unwrap().grid()[GPoint::new(Line(0), Column(0))].c;
    let mut s = TermShared::new(10, 3);
    s.feed(b"\x1b[?2026hX");
    assert_eq!(cell(&s), ' ', "half-drawn frame must not show");
    assert!(s.sync_deadline().is_some());
    s.feed(b"\x1b[?2026l");
    assert_eq!(cell(&s), 'X');
    // no ESU: shown once the deadline passes
    s.feed(b"\x1b[?2026h\rY");
    assert_eq!(cell(&s), 'X');
    std::thread::sleep(Duration::from_millis(160));
    assert!(s.expire_sync());
    assert_eq!(cell(&s), 'Y');
    // BSU/ESU split across PTY chunks (the worker feeds `FEED_CHUNK` = 128 KiB pieces): state carries over
    for chunk in [&b"\x1b[?20"[..], b"26h\rZ", b"\x1b[?2", b"026"] {
        s.feed(chunk);
        assert_eq!(cell(&s), 'Y');
    }
    s.feed(b"l");
    assert_eq!(cell(&s), 'Z');
}

#[test]
fn kitty_keyboard_flags_reach_the_key_encoder() {
    let mut s = TermShared::new(10, 3);
    s.feed(b"\x1b[?1h\x1b[>1u");
    assert_eq!(
        s.key_mode(),
        input::KeyMode {
            app_cursor: true,
            kitty: input::KITTY_DISAMBIGUATE
        }
    );
    s.feed(b"\x1b[<u");
    assert_eq!(s.key_mode().kitty, 0);
}

#[test]
fn selection_copies_text() {
    let mut t = TermShared::new(40, 5);
    t.feed(b"hello world");
    let p = |c| GPoint::new(Line(0), Column(c));
    let mut sel = Selection::new(SelectionType::Simple, p(0), Side::Left);
    sel.update(p(4), Side::Right);
    t.term_mut().selection = Some(sel);
    assert_eq!(t.selection_text().as_deref(), Some("hello"));
}

#[test]
fn headless_feed_pane_never_retains_term() {
    let shared = Mutex::new(TermShared::new(80, 24));
    assert!(shared.lock().unwrap().term().is_none());

    // Entering feed mode before any VT output never allocates Term.
    shared.lock().unwrap().set_feed_view(true);
    feed_chunks(
        &shared,
        b"{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
    );
    {
        let mut s = shared.lock().unwrap();
        assert!(s.term().is_none());
        let mut snap = frame::Snapshot::default();
        snap.capture(&s, s.rows());
        assert!(snap.cells.is_empty());
        assert!(!s.scroll_display(5));
        assert!(!s.expire_sync());
        assert!(s.selection_text().is_none());
        assert!(s.link_at(0, 0).is_none());
        s.resize(100, 30);
        assert!(s.term().is_none());
        assert_eq!(s.mode(), TermMode::empty());
    }

    // Output received before mode is known allocates Term lazily; switching to feed mode drops it.
    let unknown = Mutex::new(TermShared::new(80, 24));
    feed_chunks(&unknown, b"hello");
    assert!(unknown.lock().unwrap().term().is_some());
    unknown.lock().unwrap().set_feed_view(true);
    assert!(unknown.lock().unwrap().term().is_none());
}

#[test]
fn mouse_reports() {
    let sgr = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
    let none = keyboard::Modifiers::empty();
    assert_eq!(mouse_report(sgr, 0, 4, 2, true, none), b"\x1b[<0;5;3M");
    assert_eq!(mouse_report(sgr, 0, 4, 2, false, none), b"\x1b[<0;5;3m");
    assert_eq!(
        mouse_report(TermMode::MOUSE_REPORT_CLICK, 0, 0, 0, true, none),
        vec![0x1b, b'[', b'M', 32, 33, 33]
    );
}

#[test]
fn osc8_hyperlinks_resolve_across_wraps_and_reject_unknown_schemes() {
    let mut t = TermShared::new(20, 4);
    t.feed(
        b"see \x1b]8;;file:///home/mike/sheet-feed.png\x07sheet-feed.png\x1b]8;;\x07 \
          \x1b]8;;file:///home/mike/sheet-composer.png\x07long-wrapped-link.png\x1b]8;;\x07\r\n\
          \x1b]8;;javascript:alert(1)\x07bad\x1b]8;;\x07",
    );
    let first = t.link_at(0, 6).expect("first OSC 8 link");
    assert_eq!(first.url, "file:///home/mike/sheet-feed.png");
    assert_eq!(first.segments, [(0, 4, 18)]);
    assert!(t.link_at(0, 0).is_none());

    let wrapped = t.link_at(1, 2).expect("wrapped OSC 8 link");
    assert_eq!(wrapped.url, "file:///home/mike/sheet-composer.png");
    assert_eq!(wrapped.segments, [(0, 19, 20), (1, 0, 20)]);

    assert!(
        t.link_at(2, 1).is_none(),
        "unsupported URI scheme must not be clickable"
    );
}

#[test]
fn app_mouse_press_emits_mouse_press_so_pane_can_focus() {
    let shared = Arc::new(Mutex::new(TermShared::new(20, 5)));
    // Enable SGR mouse click reporting (like Claude Code / Antigravity CLI)
    shared.lock().unwrap().feed(b"\x1b[?1000h\x1b[?1006h");
    let w = TerminalWidget {
        shared,
        ctrl_scroll: 3,
        mouse_mods: keyboard::Modifiers::CTRL,
    };
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(1000.0, 1000.0));
    let at = Cursor::Available(Point::new(PAD_X + 1.0, PAD_Y + 1.0));

    let press = Event::Mouse(mouse::Event::ButtonPressed(Button::Left));
    let (status, msg) = w.handle::<TermWidgetMsg>(&mut st, press, bounds, at);
    assert_eq!(status, Status::Captured);
    assert!(
        matches!(msg, Some(TermWidgetMsg::MousePress(ref b)) if b == b"\x1b[<0;1;1M"),
        "expected MousePress, got {msg:?}"
    );

    let release = Event::Mouse(mouse::Event::ButtonReleased(Button::Left));
    let (status, msg) = w.handle::<TermWidgetMsg>(&mut st, release, bounds, at);
    assert_eq!(status, Status::Captured);
    assert!(
        matches!(msg, Some(TermWidgetMsg::Input(ref b)) if b == b"\x1b[<0;1;1m"),
        "expected Input on release, got {msg:?}"
    );
}

#[test]
fn feed_buf_evicts_md_and_diffs_older_than_drawn() {
    let mut buf = FeedBuf::default();
    let total = FEED_CACHE_WINDOW + 50;
    let mut ndjson = String::new();
    for i in 0..total {
        ndjson.push_str(&format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"msg {i}\"}}]}}}}\n"
        ));
    }
    buf.push(ndjson.as_bytes());
    let skip = total - FEED_CACHE_WINDOW;

    // Populate caches for indices both before and inside the trailing window.
    for idx in [0, 10, skip - 1, skip, skip + 1, total - 1] {
        buf.md.insert(idx, Arc::new(CachedMd::parse("hello")));
        buf.diffs.insert(
            idx,
            CachedToolDiff {
                patch_len: 0,
                has_result: true,
                diff: Arc::new(crate::components::PrecomputedDiff::default()),
            },
        );
    }
    buf.evict_before(skip);

    for evicted in [0, 10, skip - 1] {
        assert!(
            !buf.md.contains_key(&evicted),
            "md[{evicted}] should be evicted"
        );
        assert!(
            !buf.diffs.contains_key(&evicted),
            "diffs[{evicted}] should be evicted"
        );
    }
    for kept in [skip, skip + 1, total - 1] {
        assert!(buf.md.contains_key(&kept), "md[{kept}] should be retained");
        assert!(
            buf.diffs.contains_key(&kept),
            "diffs[{kept}] should be retained"
        );
    }

    // Pushing one more item must also trigger eviction automatically.
    buf.push(
        b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"extra\"}]}}\n",
    );
    assert!(
        !buf.md.contains_key(&skip),
        "push must evict md entry that fell out of FEED_CACHE_WINDOW"
    );
    assert!(
        !buf.diffs.contains_key(&skip),
        "push must evict diffs entry that fell out of FEED_CACHE_WINDOW"
    );
    assert!(buf.md.contains_key(&(skip + 1)));
}

#[test]
fn image_probe_cached_on_ingest_and_cleared_on_reset() {
    let dir = std::env::temp_dir().join(format!("protoagent-img-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img_path = dir.join("sample.png");
    std::fs::write(&img_path, b"not-a-real-png-but-file-exists").unwrap();

    let shared = Mutex::new(TermShared::new(80, 24));
    shared
        .lock()
        .unwrap()
        .feed
        .lock()
        .unwrap()
        .set_image_context(dir.to_string_lossy().into_owned(), true);

    let line = serde_json::json!({
        "type": "assistant",
        "message": {
            "content": [{
                "type": "tool_use",
                "id": "r1",
                "name": "Read",
                "input": { "file_path": img_path.to_string_lossy() }
            }]
        }
    })
    .to_string()
        + "\n";
    feed_chunks(&shared, line.as_bytes());

    let key = img_path.to_string_lossy().into_owned();
    let has_handle = {
        let s = shared.lock().unwrap();
        let f = s.feed.lock().unwrap();
        f.image_probes.get(&key).is_some_and(Option::is_some)
    };
    assert!(
        has_handle,
        "existing local image should be probed on ingest"
    );

    // Resetting preserves image context while clearing stale probe cache.
    shared.lock().unwrap().reset();
    {
        let s = shared.lock().unwrap();
        let f = s.feed.lock().unwrap();
        assert!(f.image_probes.is_empty());
        assert_eq!(f.project_path(), dir.to_string_lossy());
        assert!(f.is_local());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wheel_with_mouse_mod_is_captured_and_font_override_updates_metrics() {
    let shared = Arc::new(Mutex::new(TermShared::new(80, 24)));
    let base_w = shared.lock().unwrap().cell_w();
    let base_h = shared.lock().unwrap().cell_h();
    {
        let mut s = shared.lock().unwrap();
        assert!(s.set_font_override(Some(99.0)));
        assert_eq!(s.font_size(), *FONT_RANGE.end());
        assert!(s.cell_w() > base_w && s.cell_h() > base_h);
        assert!(s.set_font_override(Some(1.0)));
        assert_eq!(s.font_size(), *FONT_RANGE.start());
        assert!(s.set_font_override(None));
        assert_eq!(s.font_size(), font_size());
    }

    let w = TerminalWidget::new(shared, 10, keyboard::Modifiers::CTRL);
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
    let at = Cursor::Available(Point::new(10.0, 10.0));
    let mods = Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL));
    w.handle::<TermWidgetMsg>(&mut st, mods, bounds, at);

    let up = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    let down = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    });
    assert!(matches!(
        w.handle::<TermWidgetMsg>(&mut st, up, bounds, at),
        (Status::Captured, None)
    ));
    assert!(matches!(
        w.handle::<TermWidgetMsg>(&mut st, down, bounds, at),
        (Status::Captured, None)
    ));
}

fn feed_lines(shared: &Arc<Mutex<TermShared>>, n: usize) {
    let mut s = shared.lock().unwrap();
    let mut buf = String::new();
    for i in 0..n {
        buf.push_str(&format!("line {i}\r\n"));
    }
    s.feed(buf.as_bytes());
}

fn display_offset(shared: &Arc<Mutex<TermShared>>) -> usize {
    shared
        .lock()
        .unwrap()
        .term()
        .expect("term initialized")
        .grid()
        .display_offset()
}

fn wheel_event(delta: mouse::ScrollDelta) -> Event {
    Event::Mouse(mouse::Event::WheelScrolled { delta })
}

#[test]
fn wheel_accumulates_gentle_trackpad_pixels_and_scales_proportionally() {
    let shared = Arc::new(Mutex::new(TermShared::new(40, 10)));
    feed_lines(&shared, 80);
    let cell_h = shared.lock().unwrap().cell_h();
    let w = TerminalWidget::new(Arc::clone(&shared), 10, keyboard::Modifiers::CTRL);
    let mut st = WidgetState::default();
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
    let at = Cursor::Available(Point::new(20.0, 20.0));

    // Gentle 4 px trackpad deltas (< cell_h / 2) accumulate instead of rounding to 0.
    let step_px = 4.0_f32;
    let events = ((cell_h * 2.5) / step_px).ceil() as usize;
    let mut scrolled_events = 0;
    let mut seen_offsets = Vec::new();
    for _ in 0..events {
        let res = w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels { x: 0.0, y: step_px }),
            bounds,
            at,
        );
        if matches!(res, (Status::Captured, Some(TermWidgetMsg::Changed))) {
            scrolled_events += 1;
            seen_offsets.push(display_offset(&shared));
        }
    }
    let total_px = events as f32 * step_px;
    let expected = (total_px / cell_h).floor() as usize;
    assert!(
        expected >= 2,
        "expected at least 2 lines in {total_px} px (cell_h = {cell_h})"
    );
    assert_eq!(scrolled_events, expected);
    assert_eq!(display_offset(&shared), expected);
    // Moves 1 line at a time, never jumping by 10 lines on trackpad input.
    assert_eq!(seen_offsets, (1..=expected).collect::<Vec<_>>());

    // Scales proportionally with `ctrl_scroll`: 20 is 2× baseline, 5 is 0.5× baseline.
    let scroll_with = |ctrl_scroll: u32| -> usize {
        let sh = Arc::new(Mutex::new(TermShared::new(40, 10)));
        feed_lines(&sh, 120);
        let tw = TerminalWidget::new(Arc::clone(&sh), ctrl_scroll, keyboard::Modifiers::CTRL);
        let mut wst = WidgetState::default();
        let ch = sh.lock().unwrap().cell_h();
        for _ in 0..10 {
            tw.handle::<TermWidgetMsg>(
                &mut wst,
                wheel_event(mouse::ScrollDelta::Pixels { x: 0.0, y: ch }),
                bounds,
                at,
            );
        }
        display_offset(&sh)
    };
    let base = scroll_with(10);
    assert_eq!(base, 10);
    assert_eq!(scroll_with(20), 20);
    assert_eq!(scroll_with(5), 5);
}

#[test]
fn wheel_accumulates_gentle_line_deltas() {
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
    let at = Cursor::Available(Point::new(20.0, 20.0));

    // At default ctrl_scroll = 10, a 0.1-line macOS wheel click moves 1 line immediately.
    let sh10 = Arc::new(Mutex::new(TermShared::new(40, 10)));
    feed_lines(&sh10, 60);
    let w10 = TerminalWidget::new(Arc::clone(&sh10), 10, keyboard::Modifiers::CTRL);
    let mut st10 = WidgetState::default();
    let res = w10.handle::<TermWidgetMsg>(
        &mut st10,
        wheel_event(mouse::ScrollDelta::Lines { x: 0.0, y: 0.1 }),
        bounds,
        at,
    );
    assert!(matches!(
        res,
        (Status::Captured, Some(TermWidgetMsg::Changed))
    ));
    assert_eq!(display_offset(&sh10), 1);

    // At ctrl_scroll = 3, 0.1-line clicks produce 0.3 each and cross 1.0 on the 4th click.
    let sh3 = Arc::new(Mutex::new(TermShared::new(40, 10)));
    feed_lines(&sh3, 60);
    let w3 = TerminalWidget::new(Arc::clone(&sh3), 3, keyboard::Modifiers::CTRL);
    let mut st3 = WidgetState::default();
    for _ in 0..3 {
        let res = w3.handle::<TermWidgetMsg>(
            &mut st3,
            wheel_event(mouse::ScrollDelta::Lines { x: 0.0, y: 0.1 }),
            bounds,
            at,
        );
        assert!(matches!(res, (Status::Captured, None)));
        assert_eq!(display_offset(&sh3), 0);
    }
    let res = w3.handle::<TermWidgetMsg>(
        &mut st3,
        wheel_event(mouse::ScrollDelta::Lines { x: 0.0, y: 0.1 }),
        bounds,
        at,
    );
    assert!(matches!(
        res,
        (Status::Captured, Some(TermWidgetMsg::Changed))
    ));
    assert_eq!(display_offset(&sh3), 1);
}

#[test]
fn wheel_accumulates_in_app_mouse_and_alt_screen_modes() {
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
    let at = Cursor::Available(Point::new(20.0, 20.0));

    // SGR mouse mode: gentle Pixels accumulate into 1 SGR report (not 0 and not 10).
    let sh = Arc::new(Mutex::new(TermShared::new(40, 10)));
    sh.lock().unwrap().feed(b"\x1b[?1000h\x1b[?1006h");
    let cell_h = sh.lock().unwrap().cell_h();
    let w = TerminalWidget::new(Arc::clone(&sh), 10, keyboard::Modifiers::CTRL);
    let mut st = WidgetState::default();
    let half = cell_h * 0.55;
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels { x: 0.0, y: half }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    match w.handle::<TermWidgetMsg>(
        &mut st,
        wheel_event(mouse::ScrollDelta::Pixels { x: 0.0, y: half }),
        bounds,
        at,
    ) {
        (Status::Captured, Some(TermWidgetMsg::Input(bytes))) => {
            let s = String::from_utf8(bytes).expect("valid utf8");
            assert_eq!(s.matches("\x1b[<64;").count(), 1, "got {s:?}");
        }
        other => panic!("expected single SGR wheel report, got {other:?}"),
    }

    // Gentle Lines { y: 0.1 } with ctrl_scroll = 10 emits 1 SGR report.
    match w.handle::<TermWidgetMsg>(
        &mut st,
        wheel_event(mouse::ScrollDelta::Lines { x: 0.0, y: 0.1 }),
        bounds,
        at,
    ) {
        (Status::Captured, Some(TermWidgetMsg::Input(bytes))) => {
            let s = String::from_utf8(bytes).expect("valid utf8");
            assert_eq!(s.matches("\x1b[<64;").count(), 1, "got {s:?}");
        }
        other => panic!("expected single SGR wheel report, got {other:?}"),
    }

    // Alternate screen without mouse mode (ALT_SCREEN | ALTERNATE_SCROLL): single arrows.
    let sh_alt = Arc::new(Mutex::new(TermShared::new(40, 10)));
    sh_alt.lock().unwrap().feed(b"\x1b[?1049h");
    let ch = sh_alt.lock().unwrap().cell_h();
    let w_alt = TerminalWidget::new(Arc::clone(&sh_alt), 10, keyboard::Modifiers::CTRL);
    let mut st_alt = WidgetState::default();
    assert!(matches!(
        w_alt.handle::<TermWidgetMsg>(
            &mut st_alt,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.6
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    match w_alt.handle::<TermWidgetMsg>(
        &mut st_alt,
        wheel_event(mouse::ScrollDelta::Pixels {
            x: 0.0,
            y: ch * 0.6,
        }),
        bounds,
        at,
    ) {
        (Status::Captured, Some(TermWidgetMsg::Input(bytes))) => {
            assert_eq!(bytes, b"\x1b[A");
        }
        other => panic!("expected single Up arrow, got {other:?}"),
    }
    assert!(matches!(
        w_alt.handle::<TermWidgetMsg>(
            &mut st_alt,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: -ch * 1.1,
            }),
            bounds,
            at,
        ),
        (Status::Captured, Some(TermWidgetMsg::Input(bytes))) if bytes == b"\x1b[B"
    ));
}

#[test]
fn wheel_resets_remainder_on_reversal_boundary_zoom_and_target_change() {
    let bounds = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
    let at = Cursor::Available(Point::new(20.0, 20.0));
    let sh = Arc::new(Mutex::new(TermShared::new(40, 10)));
    feed_lines(&sh, 60);
    let ch = sh.lock().unwrap().cell_h();
    let w = TerminalWidget::new(Arc::clone(&sh), 10, keyboard::Modifiers::CTRL);
    let mut st = WidgetState::default();

    // Direction reversal discards buffered upward remainder.
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.8
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * -0.3
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.3
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    assert_eq!(display_offset(&sh), 0);

    // Hitting the bottom boundary resets remainder so a tiny downward move doesn't stay buffered.
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: -ch * 1.9
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    // First upward event of 0.8 should not trigger anything; remainder was reset.
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.8
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    // Holding mouse_mods captures without modifying buffered scroll remainder.
    w.handle::<TermWidgetMsg>(
        &mut st,
        Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL)),
        bounds,
        at,
    );
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: -ch * 2.0
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    w.handle::<TermWidgetMsg>(
        &mut st,
        Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::empty(),
        )),
        bounds,
        at,
    );
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.25
            }),
            bounds,
            at,
        ),
        (Status::Captured, Some(TermWidgetMsg::Changed))
    ));
    assert_eq!(display_offset(&sh), 1);

    // Switching from History to AppMouse resets any buffered remainder.
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.8
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
    sh.lock().unwrap().feed(b"\x1b[?1000h\x1b[?1006h");
    assert!(matches!(
        w.handle::<TermWidgetMsg>(
            &mut st,
            wheel_event(mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: ch * 0.4
            }),
            bounds,
            at,
        ),
        (Status::Captured, None)
    ));
}
