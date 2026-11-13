//! Встроенный терминал: alacritty_terminal (VT-парсер + сетка), рендер на GPU (`gpu`).
//!
//! «Ощущение Warp»: выделение мышью и копирование, мышь в TUI (SGR/X10),
//! Ctrl+клик по ссылке, курсор по DECSCUSR с миганием, скроллбар истории.
//! The grid, cursor and decorations are drawn by `gpu::Grid`; the canvas widget stacked on
//! top handles input and draws only the hover link and the scrollbar.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{ClipboardType, Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use iced::event::Status;
use iced::mouse::{self, Button, Cursor};
use iced::widget::canvas::{self, Event};
use iced::{keyboard, Color, Point, Rectangle, Size};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod boxdraw;
mod frame;
pub mod gpu;
pub mod input;

/// Terminal font size, logical px (a UI setting, independent of the UI scale). Stored as f32
/// bits: one value for all panes, read from layout and the GPU renderer alike.
static FONT_BITS: AtomicU32 = AtomicU32::new(FONT_DEFAULT.to_bits());
/// 15 px was tuned next to a 1.15× UI on Linux; next to a Mac's 1.0× UI it read as
/// oversized, and Mac terminals default smaller (Ghostty 13, iTerm2 12, Terminal 11 pt).
pub const FONT_DEFAULT: f32 = if cfg!(target_os = "macos") {
    13.0
} else {
    15.0
};
pub const FONT_RANGE: std::ops::RangeInclusive<f32> = 10.0..=24.0;

pub fn font_size() -> f32 {
    f32::from_bits(FONT_BITS.load(Ordering::Relaxed))
}

pub fn set_font_size(px: f32) {
    let px = px.clamp(*FONT_RANGE.start(), *FONT_RANGE.end());
    FONT_BITS.store(px.to_bits(), Ordering::Relaxed);
}

/// Extra space between letters, logical px. At 13 px the bare advance (8.97 px at 1.15×) read
/// as cramped next to Warp; Warp's own pitch (~10 px, i.e. 1.0 here) looked too loose with our
/// thinner strokes, and thickening them to match looked monotonous — 0.5 was chosen by eye.
/// Scales with the font so the look stays the same at other sizes.
pub fn letter_spacing() -> f32 {
    letter_spacing_at(font_size())
}

/// JetBrains Mono: advance = 600/1000 em, plus the letter spacing
pub fn cell_w() -> f32 {
    cell_w_at(font_size())
}

pub fn cell_h() -> f32 {
    cell_h_at(font_size())
}

fn letter_spacing_at(font: f32) -> f32 {
    0.5 * font / 13.0
}

fn cell_w_at(font: f32) -> f32 {
    font * 0.6 + letter_spacing_at(font)
}

/// 17.5 px line at 13 px, tuned by eye; kept proportional
fn cell_h_at(font: f32) -> f32 {
    17.5 * font / 13.0
}

/// grid inset inside the widget: none, the text runs to the pane edge
pub const PAD_X: f32 = 0.0;
pub const PAD_Y: f32 = 0.0;
/// строк истории в памяти виджета (полная история — в логе демона)
pub const SCROLLBACK: usize = 10_000;

const BG: Color = crate::theme::TERM_BG;
const FG: Color = crate::theme::TERM_FG;

/// Keeps the last OSC 52 clipboard write (a TUI that owns the mouse, e.g. Claude Code,
/// copies its selection this way); the worker takes it after each feed.
#[derive(Clone, Default)]
pub struct Clip(Arc<Mutex<Option<String>>>);

impl EventListener for Clip {
    fn send_event(&self, event: alacritty_terminal::event::Event) {
        if let alacritty_terminal::event::Event::ClipboardStore(ClipboardType::Clipboard, text) =
            event
        {
            *self.0.lock().unwrap() = Some(text);
        }
    }
}

/// Synchronized output (DEC mode 2026): while a deadline is set the parser buffers the
/// update and applies it whole at ESU. A stub that always said "no timeout" made the parser
/// ignore BSU, so every half-drawn TUI frame (Claude Code clears, then repaints) got shown.
#[derive(Default)]
pub struct SyncTimer(Option<Instant>);

impl alacritty_terminal::vte::ansi::Timeout for SyncTimer {
    fn set_timeout(&mut self, duration: Duration) {
        self.0 = Some(Instant::now() + duration);
    }
    fn clear_timeout(&mut self) {
        self.0 = None;
    }
    fn pending_timeout(&self) -> bool {
        self.0.is_some()
    }
}

#[derive(Clone, Copy)]
pub struct Dim {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for Dim {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Ссылка под курсором при зажатом Ctrl: куски (строка вьюпорта, [start, end)).
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub segments: Vec<(usize, usize, usize)>,
    pub url: String,
}

/// Общее состояние терминала (UI-поток и view через Arc<Mutex>).
pub struct TermShared {
    pub term: Term<Clip>,
    clip: Clip,
    parser: Processor<SyncTimer>,
    pub dim: Dim,
    /// размер, который view насчитал по границам виджета; воркер отправляет его в PTY
    pub pending_pty: Option<(u16, u16)>,
    /// поколение содержимого: меняется — кэш сетки перерисовывается
    pub gen: u64,
    /// панель в фокусе: сплошной курсор (иначе — контур)
    pub focused: bool,
    pub hover_link: Option<Link>,
    /// панель на экране; вывод скрытой не будит UI (окно пересобирается и рисует кадр впустую)
    pub visible: bool,
}

impl TermShared {
    fn fresh_term(dim: &Dim, clip: &Clip) -> Term<Clip> {
        let config = TermConfig {
            scrolling_history: SCROLLBACK,
            // off by default in alacritty: `CSI > flags u` would be ignored, keys stay legacy
            kitty_keyboard: true,
            ..TermConfig::default()
        };
        Term::new(config, dim, clip.clone())
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        let dim = Dim { cols, rows };
        let clip = Clip::default();
        Self {
            term: Self::fresh_term(&dim, &clip),
            clip,
            parser: Processor::new(),
            dim,
            pending_pty: None,
            gen: 0,
            focused: true,
            hover_link: None,
            visible: true,
        }
    }

    fn touch(&mut self) {
        self.gen = self.gen.wrapping_add(1);
    }

    /// Drops the content (a Gap: the full tail follows) but keeps the pane: focus, visibility,
    /// a resize not yet sent, and a `gen` that moves on so no cached frame matches.
    pub fn reset(&mut self) {
        self.term = Self::fresh_term(&self.dim, &self.clip);
        self.parser = Processor::new();
        self.hover_link = None;
        self.touch();
    }

    /// Fits the grid to the widget's area (the view calls it through `responsive`). True when this
    /// call changed the size: the view wakes the worker once per resize, not on every layout
    /// while the worker cannot take `pending_pty` (Backoff, exited).
    pub fn fit(&mut self, width: f32, height: f32) -> bool {
        // промежуточная раскладка (окно ещё не получило размер) даёт крошки —
        // сжатие сетки до 10 колонок необратимо обрезало бы историю
        if width < 240.0 || height < 120.0 {
            return false;
        }
        let cols = (((width - 2.0 * PAD_X) / cell_w()) as usize).max(10);
        let rows = (((height - 2.0 * PAD_Y) / cell_h()) as usize).max(4);
        let changed = cols != self.dim.cols || rows != self.dim.rows;
        if changed {
            self.resize(cols, rows);
            self.pending_pty = Some((cols as u16, rows as u16));
        }
        changed
    }

    /// When a synchronized update must be shown even without its ESU (150 ms after BSU).
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().0
    }

    /// Applies a synchronized update whose ESU never came; true if the screen changed.
    pub fn expire_sync(&mut self) -> bool {
        if self.sync_deadline().is_some_and(|t| t <= Instant::now()) {
            self.parser.stop_sync(&mut self.term);
            self.touch();
            return true;
        }
        false
    }

    /// Text the program asked to put on the clipboard (OSC 52) since the last call.
    pub fn take_clipboard(&self) -> Option<String> {
        self.clip.0.lock().unwrap().take()
    }

    pub fn feed(&mut self, data: &[u8]) {
        let t = Instant::now();
        self.parser.advance(&mut self.term, data);
        prof::add(&prof::FEED_NS, t);
        prof::FEED_BYTES.fetch_add(data.len() as u64, prof::R);
        self.touch();
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
            self.touch();
        }
    }

    /// Scrolls the view; false when it was already at that end (alacritty clamps), so
    /// momentum scrolling at the bottom builds no new frame.
    pub fn scroll_display(&mut self, lines: i32) -> bool {
        let before = self.term.grid().display_offset();
        self.term.scroll_display(Scroll::Delta(lines));
        let moved = self.term.grid().display_offset() != before;
        if moved {
            self.touch();
        }
        moved
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.dim = Dim { cols, rows };
        self.term.resize(Dim { cols, rows });
        self.touch();
    }

    pub fn cols(&self) -> usize {
        self.dim.cols
    }

    pub fn rows(&self) -> usize {
        self.dim.rows
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Modes the key encoder needs (DECCKM, kitty keyboard flags).
    pub fn key_mode(&self) -> input::KeyMode {
        let mode = self.mode();
        let kitty = [
            (TermMode::DISAMBIGUATE_ESC_CODES, 1),
            (TermMode::REPORT_EVENT_TYPES, 2),
            (TermMode::REPORT_ALTERNATE_KEYS, 4),
            (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
            (TermMode::REPORT_ASSOCIATED_TEXT, 16),
        ]
        .iter()
        .filter(|(f, _)| mode.contains(*f))
        .map(|(_, b)| b)
        .sum();
        input::KeyMode {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            kitty,
        }
    }

    /// The app asked for bracketed paste (DECSET 2004).
    pub fn bracketed_paste(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Selects columns `[from, to]` of viewport row `row` (screenshot scripting).
    pub fn select_span(&mut self, row: usize, from: usize, to: usize) {
        let mut sel = Selection::new(
            SelectionType::Simple,
            GPoint::new(Line(row as i32), Column(from)),
            Side::Left,
        );
        sel.update(GPoint::new(Line(row as i32), Column(to)), Side::Right);
        self.term.selection = Some(sel);
        self.touch();
    }

    /// Выделенный текст (Ctrl+Shift+C).
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub fn clear_selection(&mut self) {
        if self.term.selection.take().is_some() {
            self.touch();
        }
    }

    fn wraps(&self, row: usize) -> bool {
        let line = Line(row as i32 - self.term.grid().display_offset() as i32);
        self.dim.cols > 0
            && self.term.grid()[line][Column(self.dim.cols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
    }

    /// Логическая строка вокруг `row` (перенесённые экранные строки склеены):
    /// текст + (строка, колонка) каждого символа.
    fn logical_line(&self, row: usize) -> (String, Vec<(usize, usize)>) {
        let mut first = row;
        while first > 0 && self.wraps(first - 1) {
            first -= 1;
        }
        let mut s = String::new();
        let mut pos = Vec::new();
        let mut r = first;
        loop {
            let line = Line(r as i32 - self.term.grid().display_offset() as i32);
            for c in 0..self.dim.cols {
                let cell = &self.term.grid()[line][Column(c)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                s.push(cell.c);
                pos.push((r, c));
            }
            if !self.wraps(r) || r + 1 >= self.dim.rows {
                break;
            }
            r += 1;
        }
        (s, pos)
    }

    /// URL под ячейкой (row, col) — целиком, даже если перенесён на следующие строки.
    pub fn link_at(&self, row: usize, col: usize) -> Option<Link> {
        if row >= self.dim.rows {
            return None;
        }
        let (s, pos) = self.logical_line(row);
        url_spans(&s).into_iter().find_map(|(a, b)| {
            // байтовые границы → индексы символов → (строка, колонка)
            let ca = s[..a].chars().count();
            let cb = s[..b].chars().count();
            let cells = &pos[ca..cb];
            if !cells.contains(&(row, col)) {
                return None;
            }
            let mut segments: Vec<(usize, usize, usize)> = Vec::new();
            for &(r, c) in cells {
                match segments.last_mut() {
                    Some(seg) if seg.0 == r => seg.2 = c + 1,
                    _ => segments.push((r, c, c + 1)),
                }
            }
            Some(Link {
                segments,
                url: s[a..b].to_string(),
            })
        })
    }
}

/// Ссылки в строке: (начало, конец) в байтах; хвостовая пунктуация отрезается.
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

/// Кодирование событий мыши для TUI (xterm): SGR `CSI < b;x;y M/m` или X10.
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
        // X10/normal: отпускание = кнопка 3; координаты ограничены 223
        let b = if pressed { b } else { 3 + (b & !3) };
        let enc = |v: usize| (32 + v.min(223)) as u8;
        vec![0x1b, b'[', b'M', 32 + b, enc(x), enc(y)]
    }
}

// ——— виджет ———

#[derive(Debug, Clone)]
pub enum TermWidgetMsg {
    /// клик в панель — она становится активной
    Focus,
    /// байты для PTY (события мыши для TUI, стрелки alternate-scroll)
    Input(Vec<u8>),
    /// Ctrl+клик по ссылке
    OpenUrl(String),
    /// выделение/скролл изменили картинку — нужна перерисовка
    Changed,
    /// a mouse selection ended with this text: it goes to the clipboard
    Selected(String),
}

#[derive(Clone)]
pub struct TerminalWidget {
    pub shared: Arc<Mutex<TermShared>>,
    /// строк за щелчок колеса с Ctrl
    pub ctrl_scroll: u32,
    /// Held for a link click, its hover and the `ctrl_scroll` wheel step: Ctrl on Linux,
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

pub struct WidgetState {
    /// content generation of the last draw: frames with new content feed the profiler
    drawn_gen: Cell<u64>,
    selecting: bool,
    /// кнопка, зажатая в режиме мыши TUI (для drag-отчётов)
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
        }
    }
}

/// Позиция курсора мыши → (колонка, строка вьюпорта, сторона ячейки).
fn cell_at(p: Point, s: &TermShared) -> (usize, usize, Side) {
    let fx = ((p.x - PAD_X) / cell_w()).max(0.0);
    let col = (fx as usize).min(s.dim.cols.saturating_sub(1));
    let row = (((p.y - PAD_Y) / cell_h()).max(0.0) as usize).min(s.dim.rows.saturating_sub(1));
    let side = if fx.fract() < 0.5 {
        Side::Left
    } else {
        Side::Right
    };
    (col, row, side)
}

fn grid_point(s: &TermShared, col: usize, row: usize) -> GPoint {
    GPoint::new(
        Line(row as i32 - s.term.grid().display_offset() as i32),
        Column(col),
    )
}

impl TerminalWidget {
    /// Input handling in iced 0.13 terms (`Status` + message); `Program::update` maps it to an `Action`.
    fn handle<M: From<TermWidgetMsg>>(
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
        // мышь TUI (claude/opencode включают режим) — Shift оставляет выделение нам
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
        let lines = (dist / cell_h()) as i32 + dist.signum() as i32;
        let mut s = self.shared.lock().unwrap();
        if !s.scroll_display(lines) {
            return None;
        }
        let (col, row, side) = cell_at(Point::new(p.x - bounds.x, p.y - bounds.y), &s);
        let point = grid_point(&s, col, row);
        st.sel_end = Some((point, side));
        if let Some(sel) = s.term.selection.as_mut() {
            sel.update(point, side);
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
            return (Status::Captured, Some(TermWidgetMsg::Input(bytes)));
        }
        if btn != Button::Left {
            return (Status::Captured, Some(TermWidgetMsg::Focus));
        }
        // двойной клик — слово, тройной — строка (alacritty: Semantic/Lines)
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
        let point = grid_point(s, col, row);
        s.term.selection = Some(Selection::new(ty, point, side));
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
            if let Some(sel) = s.term.selection.as_mut() {
                sel.update(point, side);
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
        // подсветка ссылки под курсором при зажатом Ctrl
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
        let lines = match delta {
            mouse::ScrollDelta::Lines { y, .. } => y.round() as i32,
            mouse::ScrollDelta::Pixels { y, .. } => (y / cell_h()).round() as i32,
        };
        if lines == 0 {
            return (Status::Captured, None);
        }
        let (col, row, _) = cell_at(p, s);
        // Ctrl: заданное в настройках число строк за щелчок
        let ctrl = st
            .mods
            .contains(self.mouse_mods)
            .then(|| lines * self.ctrl_scroll as i32);
        if app_mouse {
            let code = if lines > 0 { 64 } else { 65 };
            let n = ctrl.map_or(lines.unsigned_abs().min(5), |c| c.unsigned_abs());
            // Ctrl — наш шаг, не модификатор для TUI: Ctrl+колесо Claude Code не прокручивает
            let mods = st.mods.difference(self.mouse_mods);
            let bytes: Vec<u8> = (0..n)
                .flat_map(|_| mouse_report(mode, code, col, row, true, mods))
                .collect();
            return (Status::Captured, Some(TermWidgetMsg::Input(bytes)));
        }
        // alternate screen без мыши (less, man): колесо = стрелки
        if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let app = mode.contains(TermMode::APP_CURSOR);
            let key: &[u8] = match (lines > 0, app) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let n = ctrl.map_or(lines.unsigned_abs().min(10), |c| c.unsigned_abs());
            let bytes = key.repeat(n as usize);
            return (Status::Captured, Some(TermWidgetMsg::Input(bytes)));
        }
        if !s.scroll_display(ctrl.unwrap_or(lines * 3)) {
            return (Status::Captured, None);
        }
        (Status::Captured, Some(TermWidgetMsg::Changed))
    }
}

/// A selection's pointer above (positive distance) or below (negative) the pane.
fn drag_outside(st: &WidgetState, bounds: Rectangle) -> Option<(Point, f32)> {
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
type Reply = (Status, Option<TermWidgetMsg>);

/// A release: ends a reported press or a selection (also outside the pane).
fn release(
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
        if s.term.selection.as_ref().is_some_and(|x| x.is_empty()) {
            s.term.selection = None;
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
        draw_overlay(&mut overlay, &s, size);
        prof::add(&prof::DRAW_NS, t_draw);
        vec![overlay.into_geometry()]
    }
}

fn draw_overlay(frame: &mut canvas::Frame, s: &TermShared, size: Size) {
    let display_offset = s.term.grid().display_offset() as i32;
    // ссылка под курсором (Ctrl): подчёркивание
    if let Some(l) = &s.hover_link {
        for &(row, start, end) in &l.segments {
            frame.fill_rectangle(
                Point::new(
                    PAD_X + start as f32 * cell_w(),
                    PAD_Y + row as f32 * cell_h() + cell_h() - 2.0,
                ),
                Size::new((end - start) as f32 * cell_w(), 1.0),
                crate::theme::RUN,
            );
        }
    }

    // скроллбар истории: виден, когда прокручено вверх
    let history = s.term.grid().history_size();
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

/// Largest slice parsed under one lock, so a frame never waits for a whole replay.
pub const FEED_CHUNK: usize = 128 * 1024;
/// Pause between chunks (not after the last). `yield_now` is not enough: the UI thread sleeps on the mutex, and
/// `std::sync::Mutex` lets the worker relock long before that thread wakes up.
pub const FEED_YIELD: Duration = Duration::from_micros(1);

/// Parses output chunk by chunk, leaving the lock free between chunks for the UI thread.
pub fn feed_chunks(shared: &Mutex<TermShared>, data: &[u8]) {
    let mut chunks = data.chunks(FEED_CHUNK).peekable();
    while let Some(chunk) = chunks.next() {
        shared.lock().unwrap().feed(chunk);
        // only between chunks: after the last one there is nothing to make way for, and an
        // echo (one chunk) would pay the sleep before the UI wakes
        if chunks.peek().is_some() {
            std::thread::sleep(FEED_YIELD);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let offset = || shared.lock().unwrap().term.grid().display_offset();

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
    fn reset_keeps_pane_state() {
        let cell = |s: &TermShared| s.term.grid()[GPoint::new(Line(0), Column(0))].c;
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
        let l = t.link_at(0, 10).expect("ссылка под колонкой 10");
        assert_eq!(l.url, "https://github.com/o/r/pull/7");
        assert_eq!(l.segments, vec![(0, 4, 4 + l.url.len())]);
        assert!(t.link_at(0, 1).is_none());
    }

    #[test]
    fn wrapped_link_is_whole() {
        // 20 колонок: ссылка переносится на вторую строку
        let mut t = TermShared::new(20, 5);
        t.feed(b"go https://example.com/a/very/long ok");
        let l = t.link_at(1, 2).expect("клик по второй половине");
        assert_eq!(l.url, "https://example.com/a/very/long");
        assert_eq!(l.segments.len(), 2);
        assert_eq!(t.link_at(0, 5).map(|l| l.url), Some(l.url));
    }

    #[test]
    fn synchronized_update_is_applied_whole() {
        let cell = |s: &TermShared| s.term.grid()[GPoint::new(Line(0), Column(0))].c;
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
        t.term.selection = Some(sel);
        assert_eq!(t.selection_text().as_deref(), Some("hello"));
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
}

pub fn indexed_color(i: u8) -> Color {
    match i {
        0..=15 => crate::theme::ANSI[i as usize],
        // xterm 6×6×6 куб: уровни 0, 95, 135, 175, 215, 255
        16..=231 => {
            let n = i - 16;
            let lvl = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::from_rgb8(lvl(n / 36), lvl(n / 6 % 6), lvl(n % 6))
        }
        // 24 оттенка серого: 8, 18, … 238
        _ => {
            let v = 8 + (i - 232) * 10;
            Color::from_rgb8(v, v, v)
        }
    }
}

/// Замеры рендера: `PROTOAGENT_UI_PROF=1` → сводка в stderr раз в секунду.
pub mod prof {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    pub const R: Ordering = Ordering::Relaxed;
    pub static FEED_NS: AtomicU64 = AtomicU64::new(0);
    pub static FEED_BYTES: AtomicU64 = AtomicU64::new(0);
    pub static DRAW_NS: AtomicU64 = AtomicU64::new(0);
    pub static VIEW_NS: AtomicU64 = AtomicU64::new(0);
    /// GPU path: frame rebuilds, prepare, glyph rasterization
    pub static FRAME_NS: AtomicU64 = AtomicU64::new(0);
    pub static FRAMES: AtomicU64 = AtomicU64::new(0);
    pub static PREP_NS: AtomicU64 = AtomicU64::new(0);
    /// `Grid::draw`: waiting for `TermShared`, then holding it
    pub static LOCK_WAIT_NS: AtomicU64 = AtomicU64::new(0);
    pub static LOCK_HOLD_NS: AtomicU64 = AtomicU64::new(0);
    pub static RASTER_NS: AtomicU64 = AtomicU64::new(0);
    pub static RASTERS: AtomicU64 = AtomicU64::new(0);
    /// GPU resources, last observed: atlas glyphs, atlas fill (‰), instance buffer bytes
    pub static ATLAS_GLYPHS: AtomicU64 = AtomicU64::new(0);
    pub static ATLAS_FILL: AtomicU64 = AtomicU64::new(0);
    pub static BUF_BYTES: AtomicU64 = AtomicU64::new(0);
    pub static VIEWS: AtomicU64 = AtomicU64::new(0);

    struct Win {
        start: Instant,
        last_frame: Option<Instant>,
        frames: u64,
        max_gap_us: u64,
        key: Option<Instant>,
        key_lat_us: Vec<u64>,
        /// кадр до текущего и последний кадр с новым содержимым
        prev_draw: Option<Instant>,
        last_changed: Option<Instant>,
        /// интервалы между соседними кадрами, оба с новым содержимым: при сплошном
        /// потоке это полное время кадра — view, раскладка, prepare/render iced, а не только draw
        busy_us: Vec<u64>,
    }
    static WIN: Mutex<Option<Win>> = Mutex::new(None);
    /// Pane draws closer than this to the frame's first draw belong to that frame.
    const SAME_FRAME: std::time::Duration = std::time::Duration::from_millis(4);

    /// с первого вызова (начало main)
    pub fn since_start() -> std::time::Duration {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }

    /// замер фоновой задачи UI (Tick: load_home, refresh_state)
    pub fn timed<T>(what: &str, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let r = f();
        if on() {
            eprintln!("[tick] {what} {:.1}ms", t.elapsed().as_secs_f64() * 1e3);
        }
        r
    }

    pub fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("PROTOAGENT_UI_PROF").is_some())
    }

    pub fn add(c: &AtomicU64, since: Instant) {
        if on() {
            c.fetch_add(since.elapsed().as_nanos() as u64, R);
        }
    }

    /// пересборка дерева виджетов окна (`App::view`) — на каждое сообщение
    pub fn view(since: Instant) {
        if on() {
            add(&VIEW_NS, since);
            VIEWS.fetch_add(1, R);
        }
    }

    /// нажатие ушло в PTY — ждём первый кадр с новым содержимым
    pub fn key() {
        if on() {
            if let Some(w) = WIN.lock().unwrap().as_mut() {
                w.key.get_or_insert_with(Instant::now);
            }
        }
    }

    /// кадр, в котором содержимое изменилось: закрывает замер клавиша → кадр
    pub fn changed(now: Instant) {
        if !on() {
            return;
        }
        if let Some(w) = WIN.lock().unwrap().as_mut() {
            if let Some(k) = w.key.take() {
                w.key_lat_us.push(now.duration_since(k).as_micros() as u64);
            }
            // by frame (the first pane's draw), not by pane: several panes change in one frame
            let cur = w.last_frame.unwrap_or(now);
            if let Some(p) = w.prev_draw.filter(|p| Some(*p) == w.last_changed) {
                w.busy_us.push(cur.duration_since(p).as_micros() as u64);
            }
            w.last_changed = Some(cur);
        }
    }

    pub fn frame(now: Instant) {
        if !on() {
            return;
        }
        let mut g = WIN.lock().unwrap();
        let w = g.get_or_insert_with(|| Win {
            start: now,
            last_frame: None,
            frames: 0,
            max_gap_us: 0,
            key: None,
            key_lat_us: Vec::new(),
            prev_draw: None,
            last_changed: None,
            busy_us: Vec::new(),
        });
        if let Some(l) = w.last_frame {
            // every pane's draw calls this: draws right after the frame's first one are the
            // same window frame, or fps counted panes and max_gap measured between them.
            // shortcut: grouped by time; count from the renderer if one frame ever takes longer
            if now.duration_since(l) < SAME_FRAME {
                return;
            }
            w.max_gap_us = w.max_gap_us.max(now.duration_since(l).as_micros() as u64);
        }
        w.prev_draw = w.last_frame;
        w.last_frame = Some(now);
        w.frames += 1;
        let el = now.duration_since(w.start);
        if el.as_secs_f64() < 1.0 {
            return;
        }
        let ms = |c: &AtomicU64| c.swap(0, R) as f64 / 1e6;
        let (feed, draw, view) = (ms(&FEED_NS), ms(&DRAW_NS), ms(&VIEW_NS));
        let views = VIEWS.swap(0, R);
        let (frame_ms, prep_ms, raster_ms) = (ms(&FRAME_NS), ms(&PREP_NS), ms(&RASTER_NS));
        let (lock_wait, lock_hold) = (ms(&LOCK_WAIT_NS), ms(&LOCK_HOLD_NS));
        let gpu = format!(
            " | lock wait {lock_wait:.1}ms hold {lock_hold:.1}ms \
             | gpu rebuild {}× {frame_ms:.1}ms prepare {prep_ms:.1}ms raster {}× {raster_ms:.1}ms \
             | atlas {} glyphs {:.1}% bufs {}KB",
            FRAMES.swap(0, R),
            RASTERS.swap(0, R),
            ATLAS_GLYPHS.load(R),
            ATLAS_FILL.load(R) as f64 / 10.0,
            BUF_BYTES.load(R) / 1024
        );
        let bytes = FEED_BYTES.swap(0, R);
        let keys = if w.key_lat_us.is_empty() {
            String::new()
        } else {
            let n = w.key_lat_us.len() as u64;
            let avg = w.key_lat_us.iter().sum::<u64>() / n;
            let max = *w.key_lat_us.iter().max().expect("non-empty: checked above");
            format!(
                " | key→frame n={n} avg={:.1}ms max={:.1}ms",
                avg as f64 / 1e3,
                max as f64 / 1e3
            )
        };
        let busy = if w.busy_us.is_empty() {
            String::new()
        } else {
            let mut b = std::mem::take(&mut w.busy_us);
            b.sort_unstable();
            let n = b.len();
            let avg = b.iter().sum::<u64>() / n as u64;
            let p95 = b[(n * 95 / 100).min(n - 1)];
            format!(
                " | frame n={n} avg={:.1}ms p95={:.1}ms max={:.1}ms",
                avg as f64 / 1e3,
                p95 as f64 / 1e3,
                b[n - 1] as f64 / 1e3
            )
        };
        eprintln!(
            "[prof] fps={} max_gap={:.1}ms | view {views}× {view:.1}ms | feed {:.1}ms {}KB | overlay {:.1}ms{gpu}{busy}{keys}",
            w.frames,
            w.max_gap_us as f64 / 1e3,
            feed,
            bytes / 1024,
            draw,
        );
        *w = Win {
            start: now,
            last_frame: Some(now),
            frames: 0,
            max_gap_us: 0,
            key: w.key,
            key_lat_us: Vec::new(),
            prev_draw: w.prev_draw,
            last_changed: w.last_changed,
            busy_us: Vec::new(),
        };
    }

    #[test]
    fn osc52_write_reaches_take_clipboard() {
        let mut s = crate::termw::TermShared::new(20, 3);
        // OSC 52, clipboard "c", base64 of "hello", BEL-terminated
        s.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(s.take_clipboard().as_deref(), Some("hello"));
        assert_eq!(s.take_clipboard(), None, "taken once");
        s.reset();
        s.feed(b"\x1b]52;c;aGk=\x07");
        assert_eq!(
            s.take_clipboard().as_deref(),
            Some("hi"),
            "survives a reset"
        );
    }
}
