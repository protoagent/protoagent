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
    term: Option<Term<Clip>>,
    clip: Clip,
    parser: Processor<SyncTimer>,
    /// the grid's size: always the PTY's as the daemon last reported it (`set_pty`), so output
    /// is parsed at the width the program wrote it for
    pub dim: Dim,
    /// the size this pane's area holds; differs from `dim` while another client owns the PTY
    want: (u16, u16),
    /// an unfocused layout change recorded in `want` that has not yet been applied locally or pushed
    deferred_resize: bool,
    /// size computed by the view from widget bounds; the worker sends it to the PTY
    pub pending_pty: Option<(u16, u16)>,
    /// deferred `TailEnd` SIGWINCH ping-pong owed once this PTY pane becomes focused and owns the PTY
    pub pending_ping_pong: bool,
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
    /// scrollback history lines kept in widget memory for this pane (clamped to `500..=100_000`)
    scrollback: usize,
    /// per-pane font size override (logical px); `None` follows the global `termw::font_size()`
    font_override: Option<f32>,
}

/// Largest number of trailing feed items rendered and cached per pane.
pub const FEED_CACHE_WINDOW: usize = 200;

/// Pre-highlighted code block metadata stored inside [`CachedMd`].
pub struct CachedCodeBlock {
    pub copy_text: String,
    pub spans: Vec<Vec<iced::widget::text::Span<'static, ()>>>,
}

/// Parsed GFM Markdown AST paired with pre-highlighted code-block spans in traversal order.
pub struct CachedMd {
    pub blocks: Vec<crate::feed_md::MdBlock>,
    pub code_blocks: Vec<CachedCodeBlock>,
}

impl CachedMd {
    /// Parses `text` and pre-highlights every non-`diff` fenced code block using `hl`.
    pub fn parse_with<F>(text: &str, mut hl: F) -> Self
    where
        F: FnMut(&str, &[String]) -> Vec<Vec<iced::widget::text::Span<'static, ()>>>,
    {
        let blocks = crate::feed_md::parse(text);
        let mut code_blocks = Vec::new();
        collect_code_blocks(&blocks, &mut hl, &mut code_blocks);
        Self {
            blocks,
            code_blocks,
        }
    }

    /// Parses `text` using the default `syntect` + `two-face` multi-line highlighter.
    pub fn parse(text: &str) -> Self {
        Self::parse_with(text, crate::components::markdown::code_block_spans)
    }
}

fn collect_code_blocks<F>(
    blocks: &[crate::feed_md::MdBlock],
    hl: &mut F,
    out: &mut Vec<CachedCodeBlock>,
) where
    F: FnMut(&str, &[String]) -> Vec<Vec<iced::widget::text::Span<'static, ()>>>,
{
    for block in blocks {
        match block {
            crate::feed_md::MdBlock::CodeBlock { lang, lines } => {
                let copy_text = lines.join("\n");
                let spans = if lang.eq_ignore_ascii_case("diff") {
                    Vec::new()
                } else {
                    hl(lang, lines)
                };
                out.push(CachedCodeBlock { copy_text, spans });
            }
            crate::feed_md::MdBlock::List { items, .. } => {
                for item in items {
                    collect_code_blocks(&item.blocks, hl, out);
                }
            }
            crate::feed_md::MdBlock::Quote(inner) => {
                collect_code_blocks(inner, hl, out);
            }
            _ => {}
        }
    }
}

/// Cached syntax-highlighted diff for an expanded tool call card (`Edit`, `MultiEdit`, `Write`).
pub struct CachedToolDiff {
    pub patch_len: usize,
    pub has_result: bool,
    pub diff: Arc<crate::components::PrecomputedDiff>,
}

/// Returns whether `path` has a raster image extension eligible for inline feed preview.
pub fn is_image_path(path: &str) -> bool {
    let ext = path
        .rsplit('.')
        .next()
        .filter(|e| *e != path)
        .unwrap_or_default();
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

/// Resolves the target file path for a read-file tool call (`ToolKind::Read`), excluding
/// directory listings (`LS`/`list_dir`).
pub fn resolve_read_target(
    kind: protoagent_core::feed::ToolKind,
    name: &str,
    input: &serde_json::Value,
    project_path: &str,
) -> Option<String> {
    (kind.resolve(name) == protoagent_core::feed::ToolKind::Read
        && !matches!(name, "LS" | "list_dir"))
    .then(|| protoagent_core::feed::tool_file_path(input))
    .flatten()
    .map(|p| {
        if p.starts_with('/') || project_path.is_empty() {
            p.to_string()
        } else {
            format!("{}/{}", project_path.trim_end_matches('/'), p)
        }
    })
}

/// The stream-json feed of a pane's output (`core::feed::Stream`) and its parsed/highlighted caches.
pub struct FeedBuf {
    stream: protoagent_core::feed::Stream,
    /// Monotonically incremented on daemon snapshot reset so unlocked fills never overwrite fresh data.
    gen: u64,
    /// Monotonically incremented whenever feed bytes arrive or reset (for `lazy` card list invalidation).
    items_rev: u64,
    /// Monotonically incremented whenever `partial_md` is replaced or cleared.
    partial_md_rev: u64,
    /// Project directory and locality used to probe local image Read paths on ingest (off UI thread).
    project_path: String,
    is_local: bool,
    /// Index of the next item not yet scanned for local image Read paths.
    scanned_items: usize,
    /// Cached `Arc` slice of the latest `<= window` items, invalidated on `push`.
    visible_snapshot: Option<(usize, Arc<[protoagent_core::feed::Item]>)>,
    /// Pre-parsed and pre-highlighted GFM Markdown of text items by index.
    pub md: std::collections::HashMap<usize, Arc<CachedMd>>,
    /// Cached parse/highlight of the live streaming `feed.partial` buffer with its last parse time.
    pub partial_md: Option<(String, std::time::Instant, Arc<CachedMd>)>,
    /// Precomputed diffs for expanded tool call cards, keyed by item index.
    pub diffs: std::collections::HashMap<usize, CachedToolDiff>,
    /// Cached parsed Markdown for pending `ExitPlanMode` permission cards, keyed by `request_id`.
    pub perm_md: std::collections::HashMap<String, (String, Arc<CachedMd>)>,
    /// Cached precomputed diffs for pending file-edit permission cards, keyed by `request_id`.
    pub perm_diffs:
        std::collections::HashMap<String, (u64, Arc<crate::components::PrecomputedDiff>)>,
    /// Cached local image file probes and handles populated off the UI thread during ingest.
    pub image_probes: std::collections::HashMap<String, Option<iced::widget::image::Handle>>,
}

impl Default for FeedBuf {
    fn default() -> Self {
        Self {
            stream: protoagent_core::feed::Stream::default(),
            gen: 0,
            items_rev: 0,
            partial_md_rev: 0,
            project_path: String::new(),
            is_local: true,
            scanned_items: 0,
            visible_snapshot: None,
            md: std::collections::HashMap::new(),
            partial_md: None,
            diffs: std::collections::HashMap::new(),
            perm_md: std::collections::HashMap::new(),
            perm_diffs: std::collections::HashMap::new(),
            image_probes: std::collections::HashMap::new(),
        }
    }
}

impl FeedBuf {
    pub fn feed(&self) -> &protoagent_core::feed::Feed {
        &self.stream.feed
    }

    pub fn set_kind(&mut self, kind: protoagent_core::agent::AgentKind) {
        self.stream.set_kind(kind);
    }

    pub fn kind(&self) -> Option<protoagent_core::agent::AgentKind> {
        self.stream.kind()
    }

    pub fn gen(&self) -> u64 {
        self.gen
    }

    pub fn items_rev(&self) -> u64 {
        self.items_rev
    }

    pub fn partial_md_rev(&self) -> u64 {
        self.partial_md_rev
    }

    /// Stores a newly parsed `partial_md` entry and advances [`Self::partial_md_rev`].
    pub fn set_partial_md(&mut self, entry: (String, std::time::Instant, Arc<CachedMd>)) {
        self.partial_md = Some(entry);
        self.partial_md_rev = self.partial_md_rev.wrapping_add(1);
    }

    pub fn project_path(&self) -> &str {
        &self.project_path
    }

    pub fn is_local(&self) -> bool {
        self.is_local
    }

    /// Configures project root and node locality for off-thread image path probing on ingest.
    pub fn set_image_context(&mut self, project_path: String, is_local: bool) {
        self.project_path = project_path;
        self.is_local = is_local;
        // Re-scan existing items if context changed before first view.
        self.scanned_items = 0;
    }

    /// The feed and the Markdown cache together, for callers that populate or inspect cached blocks.
    pub fn parts(
        &mut self,
    ) -> (
        &protoagent_core::feed::Feed,
        &mut std::collections::HashMap<usize, Arc<CachedMd>>,
    ) {
        (&self.stream.feed, &mut self.md)
    }

    /// Returns `(skip, items)` for the trailing `window` items, reusing the cached `Arc` slice
    /// when no new output arrived since the previous call.
    pub fn visible_items(&mut self, window: usize) -> (usize, Arc<[protoagent_core::feed::Item]>) {
        let items = &self.stream.feed.items;
        let skip = items.len().saturating_sub(window);
        if let Some((cached_skip, ref arc)) = self.visible_snapshot {
            if cached_skip == skip && arc.len() == items.len().saturating_sub(skip) {
                return (skip, Arc::clone(arc));
            }
        }
        let arc: Arc<[protoagent_core::feed::Item]> = Arc::from(&items[skip..]);
        self.visible_snapshot = Some((skip, Arc::clone(&arc)));
        (skip, arc)
    }

    /// Evicts cached Markdown, diffs, and resolved permission entries older than `skip`.
    pub fn evict_before(&mut self, skip: usize) {
        self.md.retain(|&idx, _| idx >= skip);
        self.diffs.retain(|&idx, _| idx >= skip);
        if !self.perm_md.is_empty() || !self.perm_diffs.is_empty() {
            let visible = self.stream.feed.items.get(skip..).unwrap_or(&[]);
            self.perm_md.retain(|rid, _| {
                visible.iter().any(|it| {
                    matches!(
                        it,
                        protoagent_core::feed::Item::Permission {
                            request_id,
                            state: protoagent_core::feed::PermissionState::Pending,
                            ..
                        } if request_id == rid
                    )
                })
            });
            self.perm_diffs.retain(|rid, _| {
                visible.iter().any(|it| {
                    matches!(
                        it,
                        protoagent_core::feed::Item::Permission {
                            request_id,
                            state: protoagent_core::feed::PermissionState::Pending,
                            ..
                        } if request_id == rid
                    )
                })
            });
        }
        if self.image_probes.len() > FEED_CACHE_WINDOW {
            let visible = self.stream.feed.items.get(skip..).unwrap_or(&[]);
            let live: std::collections::HashSet<String> = visible
                .iter()
                .filter_map(|it| match it {
                    protoagent_core::feed::Item::Tool {
                        name, kind, input, ..
                    } => resolve_read_target(*kind, name, input, &self.project_path)
                        .filter(|p| is_image_path(p)),
                    _ => None,
                })
                .collect();
            self.image_probes.retain(|k, _| live.contains(k));
        }
    }

    /// Marks the matching `Item::Elicitation` resolved so the attention inbox clears immediately.
    pub fn mark_elicitation_resolved(&mut self, request_id: &str) {
        if let Some(protoagent_core::feed::Item::Elicitation { resolved, .. }) =
            self.stream.feed.items.iter_mut().rev().find(|it| {
                matches!(it, protoagent_core::feed::Item::Elicitation { request_id: rid, .. } if rid == request_id)
            })
        {
            *resolved = true;
            self.items_rev = self.items_rev.wrapping_add(1);
            self.visible_snapshot = None;
        }
    }

    /// Marks the latest `Item::AuthRequired` resolved so the attention inbox clears immediately.
    pub fn mark_auth_resolved(&mut self) {
        if let Some(protoagent_core::feed::Item::AuthRequired { resolved, .. }) = self
            .stream
            .feed
            .items
            .iter_mut()
            .rev()
            .find(|it| matches!(it, protoagent_core::feed::Item::AuthRequired { .. }))
        {
            *resolved = true;
            self.items_rev = self.items_rev.wrapping_add(1);
            self.visible_snapshot = None;
        }
    }

    /// Output into the feed; a snapshot from the daemon replaces it and clears all derived caches.
    pub fn push(&mut self, data: &[u8]) {
        let _ = self.push_and_collect_images(data);
    }

    /// Output into the feed, returning newly encountered local image `Read` paths that should be
    /// probed off the UI thread and inserted into [`Self::image_probes`].
    pub fn push_and_collect_images(&mut self, data: &[u8]) -> Vec<String> {
        let prev_rev = self.stream.items_rev();
        let reset = self.stream.push(data);
        let (did_reset, mutated) = self.stream.take_invalidation();
        let items_changed =
            reset || did_reset || !mutated.is_empty() || self.stream.items_rev() != prev_rev;
        if reset {
            self.gen = self.gen.wrapping_add(1);
            self.items_rev = self.items_rev.wrapping_add(1);
            self.md.clear();
            self.partial_md = None;
            self.partial_md_rev = self.partial_md_rev.wrapping_add(1);
            self.diffs.clear();
            self.perm_md.clear();
            self.perm_diffs.clear();
            self.image_probes.clear();
            self.scanned_items = 0;
            self.visible_snapshot = None;
        } else if items_changed {
            self.items_rev = self.items_rev.wrapping_add(1);
            self.visible_snapshot = None;
            // Per-event invalidation handles `TurnReplace + replay` (even if new len >= old len)
            // and `TextDelta + TurnEnd` arriving in a single chunk.
            if did_reset {
                self.md.clear();
                self.diffs.clear();
                self.scanned_items = self.scanned_items.min(self.stream.feed.items.len());
            } else {
                for idx in mutated {
                    self.md.remove(&idx);
                }
            }
            let skip = self
                .stream
                .feed
                .items
                .len()
                .saturating_sub(FEED_CACHE_WINDOW);
            self.evict_before(skip);
        }

        if !self.is_local {
            self.scanned_items = self.stream.feed.items.len();
            return Vec::new();
        }
        let items = &self.stream.feed.items;
        let skip = items.len().saturating_sub(FEED_CACHE_WINDOW);
        let start = self.scanned_items.max(skip);
        let mut to_probe = Vec::new();
        if start < items.len() {
            for it in &items[start..] {
                if let protoagent_core::feed::Item::Tool {
                    name, kind, input, ..
                } = it
                {
                    if let Some(p) = resolve_read_target(*kind, name, input, &self.project_path) {
                        if is_image_path(&p)
                            && !self.image_probes.contains_key(&p)
                            && !to_probe.contains(&p)
                        {
                            to_probe.push(p);
                        }
                    }
                }
            }
            self.scanned_items = items.len();
        }
        to_probe
    }
}

impl TermShared {
    fn term_config(scrollback: usize) -> TermConfig {
        TermConfig {
            scrolling_history: scrollback,
            // off by default in alacritty: `CSI > flags u` would be ignored, keys stay legacy
            kitty_keyboard: true,
            ..TermConfig::default()
        }
    }

    fn fresh_term(dim: &Dim, clip: &Clip, scrollback: usize) -> Term<Clip> {
        Term::new(Self::term_config(scrollback), dim, clip.clone())
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        let dim = Dim { cols, rows };
        let clip = Clip::default();
        Self {
            term: None,
            clip,
            parser: Processor::new(),
            dim,
            want: (cols as u16, rows as u16),
            deferred_resize: false,
            pending_pty: None,
            pending_ping_pong: false,
            gen: 0,
            focused: true,
            hover_link: None,
            visible: true,
            feed: Default::default(),
            feed_view: None,
            scrollback: SCROLLBACK,
            font_override: None,
        }
    }

    /// Effective font size for this pane (logical px): per-pane override or global preference.
    pub fn font_size(&self) -> f32 {
        self.font_override.unwrap_or_else(super::font_size)
    }

    /// Sets or clears this pane's font size override (clamped to `FONT_RANGE`).
    /// Returns `true` if the effective override changed.
    pub fn set_font_override(&mut self, px: Option<f32>) -> bool {
        let next = px.map(super::font_clamp);
        if self.font_override == next {
            return false;
        }
        self.font_override = next;
        self.touch();
        true
    }

    /// Effective cell width (logical px) for this pane's font size.
    pub fn cell_w(&self) -> f32 {
        super::metrics::cell_w_at(self.font_size())
    }

    /// Effective cell height (logical px) for this pane's font size.
    pub fn cell_h(&self) -> f32 {
        super::metrics::cell_h_at(self.font_size())
    }

    /// Effective letter spacing (logical px) for this pane's font size.
    pub fn letter_spacing(&self) -> f32 {
        super::metrics::letter_spacing_at(self.font_size())
    }

    /// Configures this pane's scrollback history limit (clamped to `500..=100_000`).
    /// Updates any already-allocated VT grid immediately and is reused on future allocations/resets.
    pub fn set_scrollback(&mut self, lines: usize) {
        let clamped = lines.clamp(500, 100_000);
        if self.scrollback == clamped {
            return;
        }
        self.scrollback = clamped;
        if let Some(term) = self.term.as_mut() {
            term.set_options(Self::term_config(clamped));
            self.touch();
        }
    }

    /// Returns a reference to the VT terminal grid if it has been allocated.
    pub fn term(&self) -> Option<&Term<Clip>> {
        self.term.as_ref()
    }

    /// Returns a mutable reference to the VT terminal grid, allocating it lazily at `self.dim`
    /// if it has not been created yet or was dropped for a headless feed pane.
    pub fn term_mut(&mut self) -> &mut Term<Clip> {
        let dim = self.dim;
        let clip = &self.clip;
        let scrollback = self.scrollback;
        self.term
            .get_or_insert_with(|| Self::fresh_term(&dim, clip, scrollback))
    }

    /// Sets whether this pane renders the structured headless feed (`true`) or the VT grid (`false`).
    /// Entering feed mode drops any allocated `alacritty_terminal::Term` and its scrollback history.
    pub fn set_feed_view(&mut self, feed: bool) {
        self.feed_view = Some(feed);
        if feed && self.term.is_some() {
            self.term = None;
            self.parser = Processor::new();
            self.hover_link = None;
            self.touch();
        }
    }

    /// Drops the allocated VT terminal grid while a hidden pane is detached for idle,
    /// preserving scrollback limit, dimensions, `feed_view`, focus, visibility, and `pending_pty`.
    pub fn drop_term_for_idle(&mut self) {
        let had_term = self.term.take().is_some();
        self.parser = Processor::new();
        self.hover_link = None;
        if had_term {
            self.touch();
        }
    }

    pub(super) fn touch(&mut self) {
        self.gen = self.gen.wrapping_add(1);
    }

    /// Drops the content (a Gap: the full tail follows) but keeps the pane: focus, visibility,
    /// a resize not yet sent, and a `gen` that moves on so no cached frame matches.
    pub fn reset(&mut self) {
        let mut f = self.feed.lock().unwrap();
        let (project_path, is_local) = (f.project_path().to_string(), f.is_local());
        let mut fresh = FeedBuf::default();
        fresh.set_image_context(project_path, is_local);
        *f = fresh;
        drop(f);
        if self.feed_view == Some(true) {
            self.term = None;
        } else if self.term.is_some() {
            self.term = Some(Self::fresh_term(&self.dim, &self.clip, self.scrollback));
        }
        self.parser = Processor::new();
        self.hover_link = None;
        // A fresh `TailEnd` follows the Gap snapshot replay.
        self.pending_ping_pong = false;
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
        let cols = (((width - 2.0 * PAD_X) / self.cell_w()) as usize).max(10);
        let rows = (((height - 2.0 * PAD_Y) / self.cell_h()) as usize).max(4);
        let want = (cols as u16, rows as u16);
        let changed = want != self.want;
        if changed {
            self.want = want;
            if self.focused {
                self.deferred_resize = false;
                if (cols, rows) != (self.dim.cols, self.dim.rows) {
                    // the daemon echoes the size back (`set_pty`); resizing now saves a frame at the old one
                    self.resize(cols, rows);
                    self.pending_pty = Some(want);
                    // A real size change delivers SIGWINCH; avoid a redundant delayed ping-pong.
                    self.pending_ping_pong = false;
                    return true;
                }
                // PTY already matches `want` (e.g., newly shown tab catching up to `AttachEvent::Size`):
                // refresh `crop()` without queuing a redundant same-size resize or clearing `pending_ping_pong`.
                self.touch();
                return false;
            }
            // Keep `dim` at the PTY's size so incoming output parses at the geometry the
            // program wrote it for and `reclaim()` stays accurate until focus or input.
            self.deferred_resize = (cols, rows) != (self.dim.cols, self.dim.rows);
            self.touch();
            return true;
        }
        if self.focused && self.deferred_resize {
            self.deferred_resize = false;
            if (cols, rows) != (self.dim.cols, self.dim.rows) {
                self.resize(cols, rows);
                self.pending_pty = Some(want);
                self.pending_ping_pong = false;
                return true;
            }
        }
        false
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
        if (cols as u16, rows as u16) == self.want {
            self.deferred_resize = false;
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

    /// Like [`Self::reclaim`], clearing deferred resize/redraw flags because the caller is
    /// about to push a genuine PTY size change (which delivers `SIGWINCH`).
    pub fn take_reclaim(&mut self) -> Option<(u16, u16)> {
        let want = self.reclaim()?;
        self.deferred_resize = false;
        self.pending_ping_pong = false;
        Some(want)
    }

    /// When a synchronized update must be shown even without its ESU (150 ms after BSU).
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().0
    }

    /// Applies a synchronized update whose ESU never came; true if the screen changed.
    pub fn expire_sync(&mut self) -> bool {
        if self.sync_deadline().is_some_and(|t| t <= Instant::now()) {
            if let Some(term) = self.term.as_mut() {
                self.parser.stop_sync(term);
            } else {
                self.parser = Processor::new();
            }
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
        let dim = self.dim;
        let clip = &self.clip;
        let scrollback = self.scrollback;
        let term = self
            .term
            .get_or_insert_with(|| Self::fresh_term(&dim, clip, scrollback));
        self.parser.advance(term, data);
        prof::add(&prof::FEED_NS, t);
        prof::FEED_BYTES.fetch_add(data.len() as u64, prof::R);
        self.touch();
    }

    pub fn scroll_to_bottom(&mut self) {
        let Some(term) = self.term.as_mut() else {
            return;
        };
        if term.grid().display_offset() != 0 {
            term.scroll_display(Scroll::Bottom);
            self.touch();
        }
    }

    /// Scrolls the view; false when it was already at that end (alacritty clamps), so
    /// momentum scrolling at the bottom builds no new frame.
    pub fn scroll_display(&mut self, lines: i32) -> bool {
        let Some(term) = self.term.as_mut() else {
            return false;
        };
        let before = term.grid().display_offset();
        term.scroll_display(Scroll::Delta(lines));
        let moved = term.grid().display_offset() != before;
        if moved {
            self.touch();
        }
        moved
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.dim = Dim { cols, rows };
        if let Some(term) = self.term.as_mut() {
            term.resize(Dim { cols, rows });
        }
        self.touch();
    }

    pub fn cols(&self) -> usize {
        self.dim.cols
    }

    pub fn rows(&self) -> usize {
        self.dim.rows
    }

    pub fn mode(&self) -> TermMode {
        self.term.as_ref().map_or(TermMode::empty(), |t| *t.mode())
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
        self.term_mut().selection = Some(sel);
        self.touch();
    }

    /// Selected text (Ctrl+Shift+C).
    pub fn selection_text(&self) -> Option<String> {
        self.term
            .as_ref()?
            .selection_to_string()
            .filter(|s| !s.is_empty())
    }

    pub fn clear_selection(&mut self) {
        if self
            .term
            .as_mut()
            .is_some_and(|t| t.selection.take().is_some())
        {
            self.touch();
        }
    }

    fn wraps(&self, row: usize) -> bool {
        let Some(term) = self.term.as_ref() else {
            return false;
        };
        let line = Line(row as i32 - term.grid().display_offset() as i32);
        self.dim.cols > 0
            && term.grid()[line][Column(self.dim.cols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
    }

    /// Logical line around `row` (wrapped screen rows joined):
    /// text + (row, col) of each character.
    fn logical_line(&self, row: usize) -> (String, Vec<(usize, usize)>) {
        let Some(term) = self.term.as_ref() else {
            return (String::new(), Vec::new());
        };
        let mut first = row;
        while first > 0 && self.wraps(first - 1) {
            first -= 1;
        }
        let mut s = String::new();
        let mut pos = Vec::new();
        let mut r = first;
        loop {
            let line = Line(r as i32 - term.grid().display_offset() as i32);
            for c in 0..self.dim.cols {
                let cell = &term.grid()[line][Column(c)];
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
        let term = self.term.as_ref()?;
        if col >= self.dim.cols {
            return None;
        }
        let offset = term.grid().display_offset() as i32;
        let cell_link = |r: usize, c: usize| {
            let line = Line(r as i32 - offset);
            let cell = &term.grid()[line][Column(c)];
            cell.hyperlink().or_else(|| {
                (c > 0 && cell.flags.contains(Flags::WIDE_CHAR_SPACER))
                    .then(|| term.grid()[line][Column(c - 1)].hyperlink())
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
        if self.term.is_none() || row >= self.dim.rows {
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
        let (gen, to_probe) = {
            let mut f = feed.lock().unwrap();
            let paths = f.push_and_collect_images(data);
            (f.gen(), paths)
        };
        if !to_probe.is_empty() {
            // Probe local image files outside both `shared` and `feed` locks (off the UI thread).
            let probed: Vec<(String, Option<iced::widget::image::Handle>)> = to_probe
                .into_iter()
                .map(|p| {
                    let handle = std::path::Path::new(&p)
                        .is_file()
                        .then(|| iced::widget::image::Handle::from_path(&p));
                    (p, handle)
                })
                .collect();
            let mut f = feed.lock().unwrap();
            if f.gen() == gen {
                for (p, h) in probed {
                    f.image_probes.insert(p, h);
                }
            }
        }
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

#[cfg(test)]
mod scrollback_tests {
    use super::*;

    #[test]
    fn set_scrollback_clamps_and_updates_term() {
        let mut s = TermShared::new(80, 24);
        assert_eq!(s.scrollback, SCROLLBACK);

        s.set_scrollback(10);
        assert_eq!(s.scrollback, 500);
        assert_eq!(s.gen, 0);

        s.set_scrollback(500_000);
        assert_eq!(s.scrollback, 100_000);

        // No-op when value does not change.
        s.feed(b"hi");
        let gen_before = s.gen;
        s.set_scrollback(100_000);
        assert_eq!(s.gen, gen_before);

        // Updating an allocated term applies the new history limit and bumps gen.
        s.set_scrollback(1_200);
        assert_eq!(s.scrollback, 1_200);
        assert_eq!(s.gen, gen_before.wrapping_add(1));

        // Reset preserves configured scrollback.
        s.reset();
        assert_eq!(s.scrollback, 1_200);
        assert!(s.term().is_some());
    }

    #[test]
    fn drop_term_for_idle_drops_term_bumps_gen_only_when_some_and_preserves_state() {
        let mut s = TermShared::new(100, 30);
        s.set_scrollback(2_000);
        s.set_feed_view(false);
        s.focused = false;
        s.visible = false;
        s.pending_pty = Some((120, 40));

        // Dropping when no Term is allocated resets parser/hover_link without bumping gen.
        s.hover_link = Some(Link {
            segments: vec![(0, 0, 4)],
            url: "https://example.com".into(),
        });
        let gen_none = s.gen;
        s.drop_term_for_idle();
        assert!(s.term().is_none());
        assert!(s.hover_link.is_none());
        assert_eq!(s.gen, gen_none);

        // Allocate Term, then drop for idle: Term is dropped and gen advances once.
        s.feed(b"hello");
        assert!(s.term().is_some());
        s.hover_link = Some(Link {
            segments: vec![(0, 0, 5)],
            url: "https://example.com".into(),
        });
        let gen_some = s.gen;
        s.drop_term_for_idle();
        assert!(s.term().is_none());
        assert!(s.hover_link.is_none());
        assert_eq!(s.gen, gen_some.wrapping_add(1));

        // Calling again is a no-op for gen.
        let gen_after = s.gen;
        s.drop_term_for_idle();
        assert_eq!(s.gen, gen_after);

        // Pane configuration and pending resize remain intact.
        assert_eq!(s.scrollback, 2_000);
        assert_eq!((s.dim.cols, s.dim.rows), (100, 30));
        assert_eq!(s.feed_view, Some(false));
        assert!(!s.focused);
        assert!(!s.visible);
        assert_eq!(s.pending_pty, Some((120, 40)));
    }

    #[test]
    fn acp_text_delta_and_turn_replace_invalidate_cached_markdown() {
        use protoagent_protocol::events::{CanonicalEnvelope, CanonicalEvent};

        let mut fb = FeedBuf::default();
        let user = format!(
            "{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::User {
                    text: "hi".into(),
                    attachments: vec![],
                },
            ))
            .expect("serialize user")
        );
        let d1 = format!(
            "{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: "Hel".into(),
                    message_id: Some("m1".into()),
                },
            ))
            .expect("serialize d1")
        );
        let d2 = format!(
            "{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "lo".into(),
                    message_id: Some("m1".into()),
                },
            ))
            .expect("serialize d2")
        );
        let replace = format!(
            "{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                4,
                None,
                CanonicalEvent::TurnReplace { turn_idx: 0 },
            ))
            .expect("serialize replace")
        );

        fb.push(user.as_bytes());
        fb.push(d1.as_bytes());
        fb.md.insert(1, Arc::new(CachedMd::parse("Hel")));
        assert!(fb.md.contains_key(&1));

        // TextDelta grows item 1 in place -> cached entry for item 1 must be invalidated.
        fb.push(d2.as_bytes());
        assert!(!fb.md.contains_key(&1));
        fb.md.insert(1, Arc::new(CachedMd::parse("Hello")));

        // TurnReplace shrinks items -> md cache cleared so reused indices stay fresh.
        fb.push(replace.as_bytes());
        assert!(fb.md.is_empty());

        // Single chunk: TextDelta + TurnEnd must invalidate item 1's cached Markdown.
        let end = format!(
            "{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                5,
                None,
                CanonicalEvent::TurnEnd {
                    stop_reason: "end_turn".into(),
                    error: None,
                    error_kind: None,
                    usage: None,
                },
            ))
            .expect("serialize end")
        );
        fb.push(user.as_bytes());
        fb.push(d1.as_bytes());
        fb.md.insert(1, Arc::new(CachedMd::parse("Hel")));
        let burst = format!("{d2}{end}");
        fb.push(burst.as_bytes());
        assert!(
            !fb.md.contains_key(&1),
            "TextDelta + TurnEnd in one chunk must invalidate item 1"
        );

        // Single chunk: TurnReplace + longer replay must still clear stale cached Markdown.
        fb.md.insert(0, Arc::new(CachedMd::parse("old0")));
        fb.md.insert(1, Arc::new(CachedMd::parse("old1")));
        let replace_and_replay = format!("{replace}{user}{d1}{d2}{end}");
        fb.push(replace_and_replay.as_bytes());
        assert!(
            fb.md.is_empty(),
            "TurnReplace + replay in one chunk must clear md cache even when len >= old len"
        );
    }
}
