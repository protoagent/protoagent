//! The canvas widget on top of the GPU grid: mouse, selection, links, scrollbar.

use super::*;

/// Links in a line: byte (start, end) offsets; trailing punctuation is trimmed.
pub fn url_spans(s: &str) -> Vec<(usize, usize)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re =
        RE.get_or_init(|| regex::Regex::new(r#"https?://[^\s"'<>`│]+"#).expect("static regex"));
    re.find_iter(s)
        .map(|m| {
            let t = m
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '!', '?']);
            (m.start(), m.start() + t.len())
        })
        .collect()
}

/// Encode mouse events for a TUI (xterm): SGR `CSI < b;x;y M/m` or X10.
pub fn mouse_report(
    mode: TermMode,
    button: u8,
    col: usize,
    row: usize,
    pressed: bool,
    mods: keyboard::Modifiers,
) -> Vec<u8> {
    let mut b = button;
    if mods.shift() {
        b += 4;
    }
    if mods.alt() {
        b += 8;
    }
    if mods.control() {
        b += 16;
    }
    let (x, y) = (col + 1, row + 1);
    if mode.contains(TermMode::SGR_MOUSE) {
        format!("\x1b[<{b};{x};{y}{}", if pressed { 'M' } else { 'm' }).into_bytes()
    } else {
        // X10/normal: release = button 3; coordinates are clamped to 223
        let b = if pressed { b } else { 3 + (b & !3) };
        let enc = |v: usize| (32 + v.min(223)) as u8;
        vec![0x1b, b'[', b'M', 32 + b, enc(x), enc(y)]
    }
}

// ——— widget ———

#[derive(Debug, Clone)]
pub enum TermWidgetMsg {
    /// click inside the pane — makes it active
    Focus,
    /// mouse button press for a TUI in `MOUSE_MODE` (also focuses the pane)
    MousePress(Vec<u8>),
    /// raw bytes for the PTY (TUI mouse motion/release, scroll)
    Input(Vec<u8>),
    /// Ctrl+click on a link
    OpenUrl(String),
    /// selection or scroll changed the view — redraw needed
    Changed,
    /// a mouse selection ended with this text: it goes to the clipboard
    Selected(String),
}

#[derive(Clone)]
pub struct TerminalWidget {
    pub shared: Arc<Mutex<TermShared>>,
    /// lines per wheel notch (and proportional trackpad speed baseline)
    pub ctrl_scroll: u32,
    /// Held for a link click, its hover, and `Ctrl/Cmd + wheel` zoom: Ctrl on Linux,
    /// Cmd on a Mac (the key preset's)
    pub mouse_mods: keyboard::Modifiers,
}

impl TerminalWidget {
    pub fn new(
        shared: Arc<Mutex<TermShared>>,
        ctrl_scroll: u32,
        mouse_mods: keyboard::Modifiers,
    ) -> Self {
        Self {
            shared,
            ctrl_scroll,
            mouse_mods,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollTarget {
    History,
    AppMouse,
    AltScreen,
}

pub struct WidgetState {
    /// content generation of the last draw: frames with new content feed the profiler
    drawn_gen: Cell<u64>,
    selecting: bool,
    /// button currently held in TUI mouse mode (for drag reports)
    reporting: Option<u8>,
    last_click: Option<(Instant, usize, usize, u8)>,
    /// the selection's end at the last move: moves within one cell change nothing
    sel_end: Option<(GPoint, Side)>,
    /// the cell whose link was looked up at the last move with the link modifier held
    link_cell: Option<(usize, usize)>,
    mods: keyboard::Modifiers,
    /// the pointer during a selection (window coordinates): above or below the pane it
    /// scrolls the history
    drag_pos: Option<Point>,
    /// the next autoscroll step during a selection
    next_autoscroll: Option<Instant>,
    /// buffered fractional wheel/trackpad scroll lines
    scroll_accum: crate::scroll::ScrollAccum,
    /// active scroll destination for `scroll_accum` (switching resets remainder)
    scroll_target: Option<ScrollTarget>,
}

impl Default for WidgetState {
    fn default() -> Self {
        Self {
            drawn_gen: Cell::new(u64::MAX),
            selecting: false,
            reporting: None,
            last_click: None,
            sel_end: None,
            link_cell: None,
            mods: keyboard::Modifiers::empty(),
            drag_pos: None,
            next_autoscroll: None,
            scroll_accum: crate::scroll::ScrollAccum::default(),
            scroll_target: None,
        }
    }
}

/// Mouse cursor position → (column, viewport row, cell side).
pub(super) fn cell_at(p: Point, s: &TermShared) -> (usize, usize, Side) {
    let fx = ((p.x - PAD_X) / s.cell_w()).max(0.0);
    let col = (fx as usize).min(s.dim.cols.saturating_sub(1));
    let row = (((p.y - PAD_Y) / s.cell_h()).max(0.0) as usize + s.crop())
        .min(s.dim.rows.saturating_sub(1));
    let side = if fx.fract() < 0.5 {
        Side::Left
    } else {
        Side::Right
    };
    (col, row, side)
}

pub(super) fn grid_point(s: &TermShared, col: usize, row: usize) -> GPoint {
    let offset = s.term().map_or(0, |t| t.grid().display_offset() as i32);
    GPoint::new(Line(row as i32 - offset), Column(col))
}

impl TerminalWidget {
    /// Input handling in iced 0.13 terms (`Status` + message); `Program::update` maps it to an `Action`.
    pub(super) fn handle<M: From<TermWidgetMsg>>(
        &self,
        st: &mut WidgetState,
        event: Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> (Status, Option<M>) {
        let msg = |m: TermWidgetMsg| Some(M::from(m));
        if let Event::Keyboard(keyboard::Event::ModifiersChanged(m)) = event {
            st.mods = m;
            st.link_cell = None;
            let mut s = self.shared.lock().unwrap();
            // the underline is the overlay's, drawn on every draw: no new grid frame
            if !m.contains(self.mouse_mods) && s.hover_link.take().is_some() {
                return (Status::Ignored, msg(TermWidgetMsg::Changed));
            }
            return (Status::Ignored, None);
        }
        let Event::Mouse(ev) = event else {
            return (Status::Ignored, None);
        };
        let inside = cursor.position_in(bounds);
        // outside the pane only a release that ends its own drag matters: every pointer move
        // in the window reached every pane and waited for its lock behind a parse chunk
        let ends_drag = matches!(ev, mouse::Event::ButtonReleased(_))
            && (st.reporting.is_some() || st.selecting);
        // a selection follows the pointer outside the pane too: its edge row, then autoscroll
        let mut at = inside;
        if let (true, mouse::Event::CursorMoved { .. }, Some(p)) =
            (st.selecting, ev, cursor.position())
        {
            st.drag_pos = Some(p);
            at = Some(Point::new(p.x - bounds.x, p.y - bounds.y));
        }
        if at.is_none() && !ends_drag {
            return (Status::Ignored, None);
        }
        let mut s = self.shared.lock().unwrap();
        let mode = s.mode();
        // TUI mouse mode (enabled by claude/opencode) — Shift keeps selection for us
        let app_mouse = mode.intersects(TermMode::MOUSE_MODE) && !st.mods.shift();

        let (status, m) = match ev {
            mouse::Event::ButtonPressed(btn) => {
                self.press(st, &mut s, btn, inside, mode, app_mouse)
            }
            mouse::Event::CursorMoved { .. } => self.moved(st, &mut s, at, mode),
            mouse::Event::ButtonReleased(btn) => {
                release(st, &mut s, btn, cursor.position_in(bounds), mode)
            }
            mouse::Event::WheelScrolled { delta } => {
                self.wheel(st, &mut s, delta, inside, mode, app_mouse)
            }
            _ => (Status::Ignored, None),
        };
        (status, m.map(M::from))
    }

    /// A selection dragged above or below the pane scrolls the history, faster the farther
    /// the pointer is, and grows the selection to the edge row. Runs on redraws: a step
    /// publishes `Changed` (a redraw), a wait asks for a redraw at the next step.
    fn autoscroll<M: From<TermWidgetMsg>>(
        &self,
        st: &mut WidgetState,
        now: Instant,
        bounds: Rectangle,
    ) -> Option<canvas::Action<M>> {
        let (p, dist) = drag_outside(st, bounds)?;
        if let Some(next) = st.next_autoscroll.filter(|t| *t > now) {
            return Some(canvas::Action::request_redraw_at(next));
        }
        st.next_autoscroll = Some(now + Duration::from_millis(50));
        let mut s = self.shared.lock().unwrap();
        let lines = (dist / s.cell_h()) as i32 + dist.signum() as i32;
        if !s.scroll_display(lines) {
            return None;
        }
        let (col, row, side) = cell_at(Point::new(p.x - bounds.x, p.y - bounds.y), &s);
        let point = grid_point(&s, col, row);
        st.sel_end = Some((point, side));
        if s.term().is_some() {
            if let Some(sel) = s.term_mut().selection.as_mut() {
                sel.update(point, side);
            }
        }
        s.touch();
        Some(canvas::Action::publish(M::from(TermWidgetMsg::Changed)))
    }

    /// A button press: a link with Ctrl, a report to a TUI that takes the mouse, or a selection.
    fn press(
        &self,
        st: &mut WidgetState,
        s: &mut TermShared,
        btn: Button,
        inside: Option<Point>,
        mode: TermMode,
        app_mouse: bool,
    ) -> Reply {
        let Some(p) = inside else {
            return (Status::Ignored, None);
        };
        let (col, row, side) = cell_at(p, s);
        let code = match btn {
            Button::Left => 0,
            Button::Middle => 1,
            Button::Right => 2,
            _ => return (Status::Ignored, None),
        };
        if btn == Button::Left && st.mods.contains(self.mouse_mods) {
            if let Some(l) = s.link_at(row, col) {
                return (Status::Captured, Some(TermWidgetMsg::OpenUrl(l.url)));
            }
        }
        if app_mouse {
            st.reporting = Some(code);
            let bytes = mouse_report(mode, code, col, row, true, st.mods);
            return (Status::Captured, Some(TermWidgetMsg::MousePress(bytes)));
        }
        if btn != Button::Left {
            return (Status::Captured, Some(TermWidgetMsg::Focus));
        }
        // double-click selects a word, triple-click selects a line (alacritty: Semantic/Lines)
        let clicks = match st.last_click {
            Some((t, c, r, n))
                if t.elapsed() < Duration::from_millis(400) && c == col && r == row =>
            {
                n % 3 + 1
            }
            _ => 1,
        };
        st.last_click = Some((Instant::now(), col, row, clicks));
        let ty = match clicks {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        if s.term().is_none() {
            return (Status::Captured, Some(TermWidgetMsg::Focus));
        }
        let point = grid_point(s, col, row);
        s.term_mut().selection = Some(Selection::new(ty, point, side));
        st.selecting = true;
        st.sel_end = Some((point, side));
        s.touch();
        (Status::Captured, Some(TermWidgetMsg::Focus))
    }

    /// A pointer move: grows the selection, reports a drag, or highlights a link.
    fn moved(
        &self,
        st: &mut WidgetState,
        s: &mut TermShared,
        inside: Option<Point>,
        mode: TermMode,
    ) -> Reply {
        let Some(p) = inside else {
            return (Status::Ignored, None);
        };
        let (col, row, side) = cell_at(p, s);
        if st.selecting {
            let point = grid_point(s, col, row);
            if st.sel_end == Some((point, side)) {
                return (Status::Captured, None);
            }
            st.sel_end = Some((point, side));
            if s.term().is_some() {
                if let Some(sel) = s.term_mut().selection.as_mut() {
                    sel.update(point, side);
                }
            }
            s.touch();
            return (Status::Captured, Some(TermWidgetMsg::Changed));
        }
        if let Some(b) = st.reporting {
            if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                let bytes = mouse_report(mode, 32 + b, col, row, true, st.mods);
                return (Status::Captured, Some(TermWidgetMsg::Input(bytes)));
            }
        }
        // highlight the link under the cursor while Ctrl is held
        let link = if st.mods.contains(self.mouse_mods) {
            // within one cell the link is the same: `link_at` builds strings and runs
            // a regex
            if st.link_cell == Some((col, row)) {
                return (Status::Ignored, None);
            }
            st.link_cell = Some((col, row));
            s.link_at(row, col)
        } else {
            st.link_cell = None;
            None
        };
        if link != s.hover_link {
            s.hover_link = link;
            return (Status::Ignored, Some(TermWidgetMsg::Changed));
        }
        (Status::Ignored, None)
    }

    /// The wheel: reported to a TUI, arrows on the alternate screen, or the history scroll.
    fn wheel(
        &self,
        st: &mut WidgetState,
        s: &mut TermShared,
        delta: mouse::ScrollDelta,
        inside: Option<Point>,
        mode: TermMode,
        app_mouse: bool,
    ) -> Reply {
        let Some(p) = inside else {
            return (Status::Ignored, None);
        };
        // Ctrl (Cmd on macOS) + wheel is handled by the window subscription; capture before
        // touching `scroll_accum` so zoom gestures never pollute scroll remainder.
        if st.mods.contains(self.mouse_mods) {
            return (Status::Captured, None);
        }
        let target = if app_mouse {
            ScrollTarget::AppMouse
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            ScrollTarget::AltScreen
        } else {
            ScrollTarget::History
        };
        if st.scroll_target != Some(target) {
            st.scroll_accum.reset();
            st.scroll_target = Some(target);
        }
        let cell_h = s.cell_h().max(1.0);
        let step = self.ctrl_scroll.max(1) as f32;
        let raw_lines = match delta {
            mouse::ScrollDelta::Lines { y, .. } => y * step,
            mouse::ScrollDelta::Pixels { y, .. } => {
                (y / cell_h) * (step / crate::scroll::BASELINE_WHEEL_LINES)
            }
        };
        let steps = st.scroll_accum.push(raw_lines);
        if steps == 0 {
            return (Status::Captured, None);
        }
        let (col, row, _) = cell_at(p, s);
        match target {
            ScrollTarget::AppMouse => {
                let code = if steps > 0 { 64 } else { 65 };
                let n = steps.unsigned_abs().min(30);
                let bytes: Vec<u8> = (0..n)
                    .flat_map(|_| mouse_report(mode, code, col, row, true, st.mods))
                    .collect();
                (Status::Captured, Some(TermWidgetMsg::Input(bytes)))
            }
            // alternate screen without mouse mode (less, man): map wheel to arrow keys
            ScrollTarget::AltScreen => {
                let app = mode.contains(TermMode::APP_CURSOR);
                let key: &[u8] = match (steps > 0, app) {
                    (true, true) => b"\x1bOA",
                    (true, false) => b"\x1b[A",
                    (false, true) => b"\x1bOB",
                    (false, false) => b"\x1b[B",
                };
                let n = steps.unsigned_abs().min(30);
                let bytes = key.repeat(n as usize);
                (Status::Captured, Some(TermWidgetMsg::Input(bytes)))
            }
            ScrollTarget::History => {
                if !s.scroll_display(steps) {
                    st.scroll_accum.reset();
                    return (Status::Captured, None);
                }
                (Status::Captured, Some(TermWidgetMsg::Changed))
            }
        }
    }
}

/// A selection's pointer above (positive distance) or below (negative) the pane.
pub(super) fn drag_outside(st: &WidgetState, bounds: Rectangle) -> Option<(Point, f32)> {
    let p = st.drag_pos.filter(|_| st.selecting)?;
    let dist = if p.y < bounds.y {
        bounds.y - p.y
    } else if p.y > bounds.y + bounds.height {
        bounds.y + bounds.height - p.y
    } else {
        return None;
    };
    Some((p, dist))
}

/// What one input event does: captured or not, and the message it sends.
pub(super) type Reply = (Status, Option<TermWidgetMsg>);

/// A release: ends a reported press or a selection (also outside the pane).
pub(super) fn release(
    st: &mut WidgetState,
    s: &mut TermShared,
    btn: Button,
    inside: Option<Point>,
    mode: TermMode,
) -> Reply {
    if let Some(b) = st.reporting.take() {
        let p = inside.unwrap_or(Point::ORIGIN);
        let (col, row, _) = cell_at(p, s);
        let bytes = mouse_report(mode, b, col, row, false, st.mods);
        return (Status::Captured, Some(TermWidgetMsg::Input(bytes)));
    }
    if btn == Button::Left && st.selecting {
        st.selecting = false;
        if s.term().is_some()
            && s.term_mut()
                .selection
                .as_ref()
                .is_some_and(|x| x.is_empty())
        {
            s.term_mut().selection = None;
            s.touch();
        }
        if let Some(text) = s.selection_text() {
            return (Status::Captured, Some(TermWidgetMsg::Selected(text)));
        }
        return (Status::Captured, Some(TermWidgetMsg::Changed));
    }
    (Status::Ignored, None)
}

impl<M: 'static + From<TermWidgetMsg>> canvas::Program<M> for TerminalWidget {
    type State = WidgetState;

    fn update(
        &self,
        st: &mut WidgetState,
        event: &Event,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> Option<canvas::Action<M>> {
        if let Event::Window(iced::window::Event::RedrawRequested(now)) = event {
            return self.autoscroll(st, *now, bounds);
        }
        match self.handle(st, event.clone(), bounds, cursor) {
            (Status::Captured, Some(m)) => Some(canvas::Action::publish(m).and_capture()),
            // a drag out of the pane that kept the edge cell still starts the autoscroll
            (Status::Captured, None) if drag_outside(st, bounds).is_some() => {
                Some(canvas::Action::request_redraw().and_capture())
            }
            (Status::Captured, None) => Some(canvas::Action::capture()),
            (Status::Ignored, Some(m)) => Some(canvas::Action::publish(m)),
            (Status::Ignored, None) => None,
        }
    }

    fn mouse_interaction(
        &self,
        _st: &WidgetState,
        bounds: Rectangle,
        cursor: Cursor,
    ) -> mouse::Interaction {
        if !cursor.is_over(bounds) {
            return mouse::Interaction::default();
        }
        if self.shared.lock().unwrap().hover_link.is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::Text
        }
    }

    fn draw(
        &self,
        st: &WidgetState,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: Cursor,
    ) -> Vec<canvas::Geometry> {
        let t_draw = Instant::now();
        prof::frame(t_draw);
        let size = bounds.size();
        let s = self.shared.lock().unwrap();
        if st.drawn_gen.get() != s.gen {
            prof::changed(t_draw);
            st.drawn_gen.set(s.gen);
        }
        let mut overlay = canvas::Frame::new(renderer, size);
        if is_software_backend() {
            draw_software_grid(&mut overlay, &s, size);
        }
        draw_overlay(&mut overlay, &s, size);
        prof::add(&prof::DRAW_NS, t_draw);
        vec![overlay.into_geometry()]
    }
}

/// True when the UI runs on iced's CPU `tiny-skia` renderer (where `iced::widget::shader`
/// produces no output, so the canvas draws the terminal grid directly).
pub fn is_software_backend() -> bool {
    static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SOFTWARE.get_or_init(|| {
        std::env::var("ICED_BACKEND")
            .map(|v| v.eq_ignore_ascii_case("tiny-skia"))
            .unwrap_or(false)
    })
}

/// CPU fallback terminal renderer for `ICED_BACKEND=tiny-skia`: paints the terminal background,
/// cell backgrounds, styled text runs, and cursor onto the canvas frame.
fn draw_software_grid(frame: &mut canvas::Frame, s: &TermShared, size: Size) {
    frame.fill_rectangle(Point::ORIGIN, size, BG);

    let cw = s.cell_w();
    let ch = s.cell_h();
    let font_px = s.font_size();
    let rows = s.rows();
    let mut snap = frame::Snapshot::default();
    snap.capture(s, rows);

    let mut cur_row: Option<usize> = None;
    let mut cur_run: Option<frame::Run> = None;
    let mut text_buf = String::new();

    let flush = |frame: &mut canvas::Frame,
                 row: Option<usize>,
                 run: &mut Option<frame::Run>,
                 buf: &mut String| {
        let (Some(r), Some(rn)) = (row, run.take()) else {
            buf.clear();
            return;
        };
        let x = PAD_X + rn.col as f32 * cw;
        let y = PAD_Y + r as f32 * ch;
        let w = rn.len as f32 * cw;
        if rn.bg != BG {
            frame.fill_rectangle(Point::new(x, y), Size::new(w, ch), rn.bg);
        }
        if !buf.trim().is_empty() {
            let mut font = crate::theme::MONO;
            if rn.bold {
                font.weight = iced::font::Weight::Bold;
            }
            if rn.italic {
                font.style = iced::font::Style::Italic;
            }
            frame.fill_text(canvas::Text {
                content: std::mem::take(buf),
                position: Point::new(x, y),
                color: rn.fg,
                size: iced::Pixels(font_px),
                font,
                ..canvas::Text::default()
            });
        } else {
            buf.clear();
        }
        if rn.underline {
            frame.fill_rectangle(Point::new(x, y + ch - 2.0), Size::new(w, 1.0), rn.fg);
        }
        if rn.strike {
            frame.fill_rectangle(Point::new(x, y + ch * 0.5), Size::new(w, 1.0), rn.fg);
        }
    };

    for cell in &snap.cells {
        if cell
            .flags
            .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER)
        {
            continue;
        }
        let vrow = (cell.point.line.0 + snap.display_offset) as usize;
        let (run, c) = frame::Run::of(cell, snap.selection);
        let wide = cell
            .flags
            .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR);
        let cell_len = if wide { 2 } else { 1 };
        let same_run = cur_row == Some(vrow)
            && cur_run.is_some_and(|r| {
                r.col + r.len == run.col
                    && r.fg == run.fg
                    && r.bg == run.bg
                    && r.bold == run.bold
                    && r.italic == run.italic
                    && r.underline == run.underline
                    && r.strike == run.strike
            });
        if same_run {
            if let Some(r) = cur_run.as_mut() {
                r.len += cell_len;
            }
            text_buf.push(c);
        } else {
            flush(frame, cur_row, &mut cur_run, &mut text_buf);
            cur_row = Some(vrow);
            cur_run = Some(frame::Run {
                len: cell_len,
                ..run
            });
            text_buf.push(c);
        }
    }
    flush(frame, cur_row, &mut cur_run, &mut text_buf);

    // Cursor (visible when at bottom of scrollback and terminal has SHOW_CURSOR)
    if snap.display_offset == -(s.crop() as i32) {
        if let Some(term) = s.term() {
            let cursor = term.renderable_content().cursor;
            if cursor.shape != alacritty_terminal::vte::ansi::CursorShape::Hidden {
                let vrow = cursor.point.line.0 + snap.display_offset;
                if vrow >= 0 && (vrow as usize) < rows {
                    let cx = PAD_X + cursor.point.column.0 as f32 * cw;
                    let cy = PAD_Y + vrow as f32 * ch;
                    frame.fill_rectangle(
                        Point::new(cx, cy),
                        Size::new(cw, ch),
                        iced::Color {
                            a: 0.45,
                            ..crate::theme::FG
                        },
                    );
                }
            }
        }
    }
}

pub(super) fn draw_overlay(frame: &mut canvas::Frame, s: &TermShared, size: Size) {
    let display_offset = s.term().map_or(0, |t| t.grid().display_offset() as i32);
    // link under cursor (Ctrl): underline
    if let Some(l) = &s.hover_link {
        for &(row, start, end) in &l.segments {
            let Some(row) = row.checked_sub(s.crop()) else {
                continue;
            };
            frame.fill_rectangle(
                Point::new(
                    PAD_X + start as f32 * s.cell_w(),
                    PAD_Y + row as f32 * s.cell_h() + s.cell_h() - 2.0,
                ),
                Size::new((end - start) as f32 * s.cell_w(), 1.0),
                crate::theme::RUN,
            );
        }
    }

    // scrollback scrollbar: visible when scrolled up
    let history = s.term().map_or(0, |t| t.grid().history_size());
    if display_offset > 0 && history > 0 {
        let total = (history + s.rows()) as f32;
        let h = (size.height * s.rows() as f32 / total).max(24.0);
        let top = (size.height - h) * (1.0 - display_offset as f32 / history as f32);
        frame.fill_rectangle(
            Point::new(size.width - 6.0, top),
            Size::new(4.0, h),
            crate::theme::FG_3,
        );
    }
}
