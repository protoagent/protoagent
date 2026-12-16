//! The terminal model a worker feeds and a pane draws: `TermShared`, its feed buffer and chunked feeding.

use super::*;

pub(super) const BG: Color = crate::theme::TERM_BG;
pub(super) const FG: Color = crate::theme::TERM_FG;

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

/// Link under the cursor while Ctrl is held: segments as (viewport row, [start, end)).
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub segments: Vec<(usize, usize, usize)>,
    pub url: String,
}

/// Shared terminal state (accessed by the UI thread and view via Arc<Mutex>).
pub struct TermShared {
    pub term: Term<Clip>,
    clip: Clip,
    parser: Processor<SyncTimer>,
    /// the grid's size: always the PTY's as the daemon last reported it (`set_pty`), so output
    /// is parsed at the width the program wrote it for
    pub dim: Dim,
    /// the size this pane's area holds; differs from `dim` while another client owns the PTY
    want: (u16, u16),
    /// size computed by the view from widget bounds; the worker sends it to the PTY
    pub pending_pty: Option<(u16, u16)>,
    /// content generation: when it changes, the grid cache is redrawn
    pub gen: u64,
    /// pane is focused: solid cursor (otherwise hollow outline)
    pub focused: bool,
    pub hover_link: Option<Link>,
    /// pane is on screen; output on a hidden pane does not wake the UI (rebuilding and drawing would be wasted)
    pub visible: bool,
    /// the output read as stream-json: a headless session's view (`views::feed`) shows it
    /// instead of the grid. Kept for every pane, so it is whole whenever the view asks. Its
    /// own lock: parsing a large event must not hold the grid's, which every frame takes.
    pub feed: Arc<Mutex<FeedBuf>>,
    /// what the pane shows once the app knows: `Some(true)` the feed (the grid is not fed),
    /// `Some(false)` the grid (the feed is not kept); until then both are fed
    pub feed_view: Option<bool>,
}

/// The stream-json feed of a pane's output (`core::feed::Stream`) and its parsed Markdown.
#[derive(Default)]
pub struct FeedBuf {
    stream: protoagent_core::feed::Stream,
    /// Parsed GFM Markdown of the feed's text items by index: a text item never changes once
    /// pushed, and the view is rebuilt every frame.
    pub md: std::collections::HashMap<usize, Vec<crate::feed_md::MdBlock>>,
}

impl FeedBuf {
    pub fn feed(&self) -> &protoagent_core::feed::Feed {
        &self.stream.feed
    }

    /// The feed and the Markdown cache together, for a view that fills the cache as it draws.
    pub fn parts(
        &mut self,
    ) -> (
        &protoagent_core::feed::Feed,
        &mut std::collections::HashMap<usize, Vec<crate::feed_md::MdBlock>>,
    ) {
        (&self.stream.feed, &mut self.md)
    }

    /// Output into the feed; a snapshot from the daemon replaces it, and the indices the
    /// Markdown was cached by with it.
    pub fn push(&mut self, data: &[u8]) {
        if self.stream.push(data) {
            self.md.clear();
        }
    }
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
            want: (cols as u16, rows as u16),
            pending_pty: None,
            gen: 0,
            focused: true,
            hover_link: None,
            visible: true,
            feed: Default::default(),
            feed_view: None,
        }
    }

    pub(super) fn touch(&mut self) {
        self.gen = self.gen.wrapping_add(1);
    }

    /// Drops the content (a Gap: the full tail follows) but keeps the pane: focus, visibility,
    /// a resize not yet sent, and a `gen` that moves on so no cached frame matches.
    pub fn reset(&mut self) {
        *self.feed.lock().unwrap() = FeedBuf::default();
        self.term = Self::fresh_term(&self.dim, &self.clip);
        self.parser = Processor::new();
        self.hover_link = None;
        self.touch();
    }

    /// Fits the grid to the widget's area (the view calls it through `responsive`). True when this
    /// call changed the size: the view wakes the worker once per resize, not on every layout
    /// while the worker cannot take `pending_pty` (Backoff, exited).
    pub fn fit(&mut self, width: f32, height: f32) -> bool {
        // an intermediate layout (before the window has its size) produces tiny bounds —
        // shrinking the grid to 10 columns would irreversibly truncate scrollback
        if width < 240.0 || height < 120.0 {
            return false;
        }
        let cols = (((width - 2.0 * PAD_X) / cell_w()) as usize).max(10);
        let rows = (((height - 2.0 * PAD_Y) / cell_h()) as usize).max(4);
        let want = (cols as u16, rows as u16);
        let changed = want != self.want;
        if changed {
            self.want = want;
            // the daemon echoes the size back (`set_pty`); resizing now saves a frame at the old one
            self.resize(cols, rows);
            self.pending_pty = Some(want);
        }
        changed
    }

    /// The size this pane's area holds: what it asks the PTY for.
    pub fn want(&self) -> (u16, u16) {
        self.want
    }

    /// The PTY's size as the daemon reports it, whichever client asked: the grid follows it.
    pub fn set_pty(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (usize::from(cols).max(1), usize::from(rows).max(1));
        if (cols, rows) != (self.dim.cols, self.dim.rows) {
            self.resize(cols, rows);
        }
    }

    /// Top rows of a PTY taller than the pane, left out: the bottom (a TUI's prompt and
    /// cursor) stays in view. Viewport row `r` is drawn at screen row `r - crop()`.
    pub fn crop(&self) -> usize {
        self.dim.rows.saturating_sub(usize::from(self.want.1))
    }

    /// This pane's size when another client's is on the PTY: typing here takes it back.
    pub fn reclaim(&self) -> Option<(u16, u16)> {
        let dim = (self.dim.cols as u16, self.dim.rows as u16);
        (dim != self.want).then_some(self.want)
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

    /// Selected text (Ctrl+Shift+C).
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

    /// Logical line around `row` (wrapped screen rows joined):
    /// text + (row, col) of each character.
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

    /// OSC 8 hyperlink under `(row, col)`, with every cell sharing its `(id, uri)` on screen.
    fn osc8_link_at(&self, row: usize, col: usize) -> Option<Link> {
        if col >= self.dim.cols {
            return None;
        }
        let offset = self.term.grid().display_offset() as i32;
        let cell_link = |r: usize, c: usize| {
            let line = Line(r as i32 - offset);
            let cell = &self.term.grid()[line][Column(c)];
            cell.hyperlink().or_else(|| {
                (c > 0 && cell.flags.contains(Flags::WIDE_CHAR_SPACER))
                    .then(|| self.term.grid()[line][Column(c - 1)].hyperlink())
                    .flatten()
            })
        };
        let target = cell_link(row, col)?;
        let uri = target.uri();
        if !(uri.starts_with("http://")
            || uri.starts_with("https://")
            || uri.starts_with("file://"))
        {
            return None;
        }
        let mut segments: Vec<(usize, usize, usize)> = Vec::new();
        for r in 0..self.dim.rows {
            for c in 0..self.dim.cols {
                if cell_link(r, c).is_some_and(|h| h.id() == target.id() && h.uri() == target.uri())
                {
                    match segments.last_mut() {
                        Some(seg) if seg.0 == r && seg.2 == c => seg.2 = c + 1,
                        _ => segments.push((r, c, c + 1)),
                    }
                }
            }
        }
        Some(Link {
            segments,
            url: uri.to_string(),
        })
    }

    /// Full URL under cell (row, col), even if wrapped across multiple rows.
    pub fn link_at(&self, row: usize, col: usize) -> Option<Link> {
        if row >= self.dim.rows {
            return None;
        }
        if let Some(link) = self.osc8_link_at(row, col) {
            return Some(link);
        }
        let (s, pos) = self.logical_line(row);
        url_spans(&s).into_iter().find_map(|(a, b)| {
            // byte boundaries → char indices → (row, col)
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

/// Largest slice parsed under one lock, so a frame never waits for a whole replay.
pub const FEED_CHUNK: usize = 128 * 1024;
/// Pause between chunks (not after the last). `yield_now` is not enough: the UI thread sleeps on the mutex, and
/// `std::sync::Mutex` lets the worker relock long before that thread wakes up.
pub const FEED_YIELD: Duration = Duration::from_micros(1);

/// Parses output chunk by chunk, leaving the lock free between chunks for the UI thread.
pub fn feed_chunks(shared: &Mutex<TermShared>, data: &[u8]) {
    let (feed, view) = {
        let s = shared.lock().unwrap();
        (Arc::clone(&s.feed), s.feed_view)
    };
    if view != Some(false) {
        feed.lock().unwrap().push(data);
    }
    // a feed pane draws no grid: its NDJSON would only fill the scrollback
    if view == Some(true) {
        return;
    }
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
