//! The feed of a headless Claude / Agy session (`core::feed`): messages with real GFM Markdown
//! tables, syntax-highlighted code and Bash commands, unified/split diffs with real file line
//! numbers and intra-line word-diff, compact Focus View live activity cards, collapsible thinking
//! traces, live static streaming phase, Plan Mode review cards, subagent progress, and a
//! VS Code-style multiline composer with `/` & `@` menus (Variant C: Claude Accent).

mod acp_cards;
mod explore;
mod ext;
mod init;
mod items;
mod permission;
mod subagents;
mod tool;
use explore::*;
pub(crate) use init::*;
use items::*;
use permission::*;
use subagents::*;
use tool::*;

pub(crate) mod composer;
pub(crate) mod selectable;

mod diff;

mod highlight;

mod markdown;

use super::*;
use crate::data::SessionState;
use components::{
    btn, chevron, edge, icon, icon_btn_s, semi, state_mark, state_word_at, surface, t, wait_ring,
    Kind, ICON_CLOSE, ICON_COPY, ICON_EDIT, ICON_EXTERNAL, ICON_FILE, ICON_IMAGE, ICON_SEARCH,
    ICON_SPARK, ICON_STOP, ICON_SUBSTEP, ICON_SYMLINK, ICON_TERM,
};
pub(in crate::views) use diff::split_path;
pub(crate) use diff::tool_diff_copy_text;
use diff::{
    inline_diff, precompute_numbered_diff, precompute_tool_diff, tool_diff_card,
    tool_diff_header_stats,
};
pub(crate) use highlight::code_block_spans;
use highlight::{bash_spans, user_message_spans};
pub(in crate::views) use highlight::{composer_format, ComposerHighlighter};
use iced::widget::text::Wrapping;
use iced::widget::{column, mouse_area, scrollable, space, Column};
use iced::{Background, Border, Padding};
use markdown::render_cached_blocks;
use protoagent_core::agent::AgentKind;
use protoagent_core::feed::{
    Answer, Item, LivePhase, PatchHunk, PermissionState, SubStep, ToolKind,
};
use protoagent_ui_lib::components::PrecomputedDiff;
use protoagent_ui_lib::termw::{
    is_image_path, resolve_read_target, CachedMd, CachedToolDiff, FEED_CACHE_WINDOW,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use theme::{
    CANVAS, DEPTH, FG, FG_2, FG_3, LINE, LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED, R_L, R_M,
    R_PILL, R_S, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, SP5, SP_XS, T_BODY, T_CAP, T_META,
};

pub(super) use protoagent_ui_lib::components::agent_accent;

/// Human-facing agent display name used in feed composer/permission copy.
pub(super) const fn agent_display_name(kind: AgentKind) -> &'static str {
    protoagent_ui_lib::components::agent_ui_spec(kind).feed_name
}

struct ScrollMinimap {
    session: SessionKey,
    ticks: Vec<bool>,
    scroll_ratio: f32,
}

impl ScrollMinimap {
    fn from_items(session: SessionKey, items: &[Item], scroll_ratio: f32) -> Self {
        let mut raw: Vec<bool> = items
            .iter()
            .filter(|it| {
                !matches!(
                    it,
                    Item::TurnEnd { error: None, .. } | Item::Notice { .. } | Item::Unknown(_)
                )
            })
            .map(|it| matches!(it, Item::User { text, .. } if !is_interruption_notice(text)))
            .collect();
        if raw.is_empty() {
            raw.push(false);
        }
        let max_ticks = 40usize;
        let ticks = if raw.len() > max_ticks {
            (0..max_ticks)
                .map(|b| {
                    let s = b * raw.len() / max_ticks;
                    let e = ((b + 1) * raw.len() / max_ticks).max(s + 1).min(raw.len());
                    raw[s..e].iter().any(|&u| u)
                })
                .collect()
        } else if raw.len() < 16 {
            let target = 20usize;
            let mut out = vec![false; target];
            for (i, &is_user) in raw.iter().enumerate() {
                if is_user {
                    let idx = i * (target - 1) / raw.len().saturating_sub(1).max(1);
                    out[idx] = true;
                }
            }
            out
        } else {
            raw
        };
        Self {
            session,
            ticks,
            scroll_ratio: if scroll_ratio.is_finite() {
                scroll_ratio.clamp(0.0, 1.0)
            } else {
                1.0
            },
        }
    }

    fn tick_geometry(&self, bounds: iced::Rectangle) -> (usize, f32, f32) {
        let n = self.ticks.len();
        let pitch = 6.0_f32;
        let total_h = (n.saturating_sub(1) as f32) * pitch + 2.0;
        let y0 = ((bounds.height - total_h) / 2.0).max(SP3);
        (n, pitch, y0)
    }
}

impl iced::widget::canvas::Program<Msg> for ScrollMinimap {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        bounds: iced::Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<iced::widget::canvas::Action<Msg>> {
        if let iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) =
            event
        {
            let pos = cursor.position_in(bounds)?;
            let (n, pitch, y0) = self.tick_geometry(bounds);
            if n <= 1 {
                return None;
            }
            let ratio = ((pos.y - y0) / ((n - 1) as f32 * pitch)).clamp(0.0, 1.0);
            return Some(iced::widget::canvas::Action::publish(Msg::Term(
                TermMsg::FeedScrollTo(self.session.clone(), ratio),
            )));
        }
        None
    }

    fn mouse_interaction(
        &self,
        _: &(),
        bounds: iced::Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> iced::mouse::Interaction {
        if cursor.position_in(bounds).is_some() {
            iced::mouse::Interaction::Pointer
        } else {
            iced::mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<iced::widget::canvas::Geometry> {
        use iced::widget::canvas;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let (n, pitch, y0) = self.tick_geometry(bounds);
        if n == 0 {
            return vec![frame.into_geometry()];
        }
        let active = ((n.saturating_sub(1) as f32) * self.scroll_ratio).round() as usize;
        for (i, &is_user) in self.ticks.iter().enumerate() {
            let (w, h, color) = if i == active {
                (14.0, 2.0, FG)
            } else if is_user {
                (12.0, 1.5, FG_3)
            } else {
                (8.0, 1.5, LINE_2)
            };
            let x = (bounds.width - w).max(0.0);
            let y = y0 + (i as f32) * pitch - h / 2.0;
            if y + h < 0.0 || y > bounds.height {
                continue;
            }
            frame.fill_rectangle(iced::Point::new(x, y), iced::Size::new(w, h), color);
        }
        vec![frame.into_geometry()]
    }
}

/// Lines of a tool's result or diff shown under its call; the rest is cut with a count.
const SHOWN: usize = 16;

/// Items drawn: the view is rebuilt every frame, so a long session shows its latest ones.
const DRAWN: usize = FEED_CACHE_WINDOW;

/// Lines of a tool call opened by hand.
const OPENED: usize = 500;

/// Per-frame snapshot of cached Markdown, diffs, and probed image handles shared with widget builders
/// after `feed.lock()` is released.
#[derive(Default)]
pub(super) struct FeedRenderCache {
    pub md: HashMap<usize, Arc<CachedMd>>,
    pub diffs: HashMap<usize, Arc<PrecomputedDiff>>,
    pub perm_md: HashMap<String, Arc<CachedMd>>,
    pub perm_diffs: HashMap<String, Arc<PrecomputedDiff>>,
    pub image_probes: HashMap<String, Option<iced::widget::image::Handle>>,
}

/// Whether a tool card is expanded given its completion/error state and manual toggle state.
pub(super) fn is_tool_open(toggled: bool, result: Option<&str>, is_error: bool) -> bool {
    let usual = result.is_none() || is_error;
    usual != toggled
}

/// Owned snapshot of the small per-pane UI state read by feed card builders.
/// Decoupled from composer fields (`draft_editor`, `files`, `commands`, `history`, etc.)
/// so typing in the composer does not invalidate `iced::widget::lazy`.
/// Cached as `Arc<CardViewState>` on [`TermScreen::card_state_cache`] and validated in-place
/// with zero allocations so steady-state frames clone a single `Arc`.
pub(crate) struct CardViewState {
    session: SessionKey,
    project_path: String,
    toggled: BTreeSet<String>,
    split_diffs: BTreeSet<String>,
    stopping_tasks: BTreeSet<String>,
    answered: BTreeSet<String>,
    picks: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    expanded_blobs: BTreeMap<String, crate::workspace::ExpandedBlob>,
    elicitation_drafts: BTreeMap<String, String>,
    rewind: Option<(String, Option<Value>)>,
    /// Precomputed deterministic hash of all fields above.
    state_hash: u64,
}

impl CardViewState {
    fn from_pane(pane: &TermScreen) -> Self {
        let session = pane.session.clone();
        let project_path = pane.project.path.clone();
        let toggled: BTreeSet<String> = pane.toggled.iter().cloned().collect();
        let split_diffs: BTreeSet<String> = pane.split_diffs.iter().cloned().collect();
        let stopping_tasks: BTreeSet<String> = pane.stopping_tasks.iter().cloned().collect();
        let answered: BTreeSet<String> = pane.answered.iter().cloned().collect();
        let picks: BTreeMap<String, BTreeMap<String, Vec<String>>> = pane
            .picks
            .iter()
            .map(|(rid, qs)| {
                (
                    rid.clone(),
                    qs.iter().map(|(q, v)| (q.clone(), v.clone())).collect(),
                )
            })
            .collect();
        let expanded_blobs: BTreeMap<String, crate::workspace::ExpandedBlob> = pane
            .expanded_blobs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let elicitation_drafts: BTreeMap<String, String> = pane
            .elicitation_drafts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let rewind = pane.rewind.clone();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        session.hash(&mut h);
        project_path.hash(&mut h);
        toggled.hash(&mut h);
        split_diffs.hash(&mut h);
        stopping_tasks.hash(&mut h);
        answered.hash(&mut h);
        picks.hash(&mut h);
        expanded_blobs.hash(&mut h);
        elicitation_drafts.hash(&mut h);
        match &rewind {
            None => 0u8.hash(&mut h),
            Some((uuid, dry)) => {
                1u8.hash(&mut h);
                uuid.hash(&mut h);
                match dry {
                    None => 0u8.hash(&mut h),
                    Some(v) => {
                        1u8.hash(&mut h);
                        hash_json_value(v, &mut h);
                    }
                }
            }
        }
        Self {
            session,
            project_path,
            toggled,
            split_diffs,
            stopping_tasks,
            answered,
            picks,
            expanded_blobs,
            elicitation_drafts,
            rewind,
            state_hash: h.finish(),
        }
    }

    fn matches_pane(&self, pane: &TermScreen) -> bool {
        self.session == pane.session
            && self.project_path == pane.project.path
            && self.toggled.len() == pane.toggled.len()
            && self.toggled.iter().all(|k| pane.toggled.contains(k))
            && self.split_diffs.len() == pane.split_diffs.len()
            && self
                .split_diffs
                .iter()
                .all(|k| pane.split_diffs.contains(k))
            && self.stopping_tasks.len() == pane.stopping_tasks.len()
            && self
                .stopping_tasks
                .iter()
                .all(|k| pane.stopping_tasks.contains(k))
            && self.answered.len() == pane.answered.len()
            && self.answered.iter().all(|k| pane.answered.contains(k))
            && self.picks.len() == pane.picks.len()
            && self.picks.iter().all(|(rid, qs)| {
                pane.picks.get(rid).is_some_and(|pqs| {
                    qs.len() == pqs.len() && qs.iter().all(|(q, v)| pqs.get(q) == Some(v))
                })
            })
            && self.expanded_blobs.len() == pane.expanded_blobs.len()
            && self
                .expanded_blobs
                .iter()
                .all(|(k, v)| pane.expanded_blobs.get(k) == Some(v))
            && self.elicitation_drafts.len() == pane.elicitation_drafts.len()
            && self
                .elicitation_drafts
                .iter()
                .all(|(k, v)| pane.elicitation_drafts.get(k) == Some(v))
            && self.rewind == pane.rewind
    }

    fn snapshot(pane: &TermScreen) -> Arc<Self> {
        let mut guard = pane.card_state_cache.lock().unwrap();
        if let Some(cached) = guard.as_ref() {
            if cached.matches_pane(pane) {
                return Arc::clone(cached);
            }
        }
        let fresh = Arc::new(Self::from_pane(pane));
        *guard = Some(Arc::clone(&fresh));
        fresh
    }
}

/// Read-only view of card UI state: either owned inside `iced::widget::lazy` or borrowed during
/// live inline permission editing.
#[derive(Clone, Copy)]
pub(super) enum CardStateRef<'c> {
    Borrowed {
        pane: &'c TermScreen,
        has_draft: bool,
    },
    Owned {
        state: &'c CardViewState,
        has_draft: bool,
    },
}

impl<'c> CardStateRef<'c> {
    pub(super) fn session(&self) -> &'c SessionKey {
        match self {
            Self::Borrowed { pane, .. } => &pane.session,
            Self::Owned { state, .. } => &state.session,
        }
    }

    pub(super) fn project_path(&self) -> &'c str {
        match self {
            Self::Borrowed { pane, .. } => &pane.project.path,
            Self::Owned { state, .. } => &state.project_path,
        }
    }

    pub(super) fn is_toggled(&self, id: &str) -> bool {
        match self {
            Self::Borrowed { pane, .. } => pane.toggled.contains(id),
            Self::Owned { state, .. } => state.toggled.contains(id),
        }
    }

    pub(super) fn is_tool_open(&self, id: &str, result: Option<&str>, is_error: bool) -> bool {
        is_tool_open(self.is_toggled(id), result, is_error)
    }

    pub(super) fn is_split_diff(&self, id: &str) -> bool {
        match self {
            Self::Borrowed { pane, .. } => pane.split_diffs.contains(id),
            Self::Owned { state, .. } => state.split_diffs.contains(id),
        }
    }

    pub(super) fn is_stopping_task(&self, id: &str) -> bool {
        match self {
            Self::Borrowed { pane, .. } => pane.stopping_tasks.contains(id),
            Self::Owned { state, .. } => state.stopping_tasks.contains(id),
        }
    }

    pub(super) fn is_answered(&self, rid: &str) -> bool {
        match self {
            Self::Borrowed { pane, .. } => pane.answered.contains(rid),
            Self::Owned { state, .. } => state.answered.contains(rid),
        }
    }

    pub(super) fn picks(&self, rid: &str, question: &str) -> Option<&'c [String]> {
        match self {
            Self::Borrowed { pane, .. } => pane
                .picks
                .get(rid)
                .and_then(|m| m.get(question))
                .map(Vec::as_slice),
            Self::Owned { state, .. } => state
                .picks
                .get(rid)
                .and_then(|m| m.get(question))
                .map(Vec::as_slice),
        }
    }

    pub(super) fn rewind(&self) -> Option<&'c (String, Option<Value>)> {
        match self {
            Self::Borrowed { pane, .. } => pane.rewind.as_ref(),
            Self::Owned { state, .. } => state.rewind.as_ref(),
        }
    }

    pub(super) fn has_draft(&self) -> bool {
        match self {
            Self::Borrowed { has_draft, .. } | Self::Owned { has_draft, .. } => *has_draft,
        }
    }

    pub(super) fn expanded_blob(&self, sha256: &str) -> Option<&'c crate::workspace::ExpandedBlob> {
        match self {
            Self::Borrowed { pane, .. } => pane.expanded_blobs.get(sha256),
            Self::Owned { state, .. } => state.expanded_blobs.get(sha256),
        }
    }

    pub(super) fn elicitation_draft(&self, key: &str) -> &'c str {
        match self {
            Self::Borrowed { pane, .. } => {
                pane.elicitation_drafts.get(key).map_or("", String::as_str)
            }
            Self::Owned { state, .. } => {
                state.elicitation_drafts.get(key).map_or("", String::as_str)
            }
        }
    }
}

/// Borrowed editor state present only while the user is actively editing a pending permission card.
#[derive(Clone, Copy)]
pub(super) struct LivePermEdit<'e> {
    pub editing: &'e HashMap<String, iced::widget::text_editor::Content>,
    pub keymap: &'e crate::keys_table::Keymap,
    pub input_blocked: bool,
}

/// Shared rendering context threaded through feed card builders.
#[derive(Clone, Copy)]
pub(super) struct CardRenderCtx<'c, 'e> {
    pub state: CardStateRef<'c>,
    pub cache: &'c FeedRenderCache,
    pub agent_kind: AgentKind,
    pub controls: bool,
    pub live_edit: Option<LivePermEdit<'e>>,
}

/// Display metrics for [`feed_pane`] (body font size in px and reading-column width; `0.0` = full).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FeedLook {
    pub font: f32,
    pub width: f32,
}

/// Dependency and payload for `iced::widget::lazy` isolating settled feed cards from composer
/// typing and streaming tail updates (`partial_md`, `live`, `queued_items`).
struct FeedListDep {
    state: Arc<CardViewState>,
    has_draft: bool,
    agent_kind: AgentKind,
    controls: bool,
    font_bits: u32,
    width_bits: u32,
    selection: Option<selectable::SelectionRange>,
    gen: u64,
    items_rev: u64,
    skip: usize,
    visible: Arc<[Item]>,
    cache: FeedRenderCache,
    cache_sig: u64,
}

impl Hash for FeedListDep {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.state.state_hash.hash(h);
        self.has_draft.hash(h);
        self.agent_kind.hash(h);
        self.controls.hash(h);
        self.font_bits.hash(h);
        self.width_bits.hash(h);
        match self.selection {
            None => 0u8.hash(h),
            Some(sel) => {
                1u8.hash(h);
                sel.anchor.x.to_bits().hash(h);
                sel.anchor.y.to_bits().hash(h);
                sel.focus.x.to_bits().hash(h);
                sel.focus.y.to_bits().hash(h);
            }
        }
        self.gen.hash(h);
        self.items_rev.hash(h);
        self.skip.hash(h);
        self.cache_sig.hash(h);
    }
}

fn cache_signature(cache: &FeedRenderCache) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut md_keys: Vec<usize> = cache.md.keys().copied().collect();
    md_keys.sort_unstable();
    md_keys.hash(&mut h);
    let mut diff_keys: Vec<usize> = cache.diffs.keys().copied().collect();
    diff_keys.sort_unstable();
    diff_keys.hash(&mut h);
    let mut perm_md_keys: Vec<&str> = cache.perm_md.keys().map(String::as_str).collect();
    perm_md_keys.sort_unstable();
    perm_md_keys.hash(&mut h);
    let mut perm_diff_keys: Vec<&str> = cache.perm_diffs.keys().map(String::as_str).collect();
    perm_diff_keys.sort_unstable();
    perm_diff_keys.hash(&mut h);
    let mut img_entries: Vec<(&str, bool)> = cache
        .image_probes
        .iter()
        .map(|(k, v)| (k.as_str(), v.is_some()))
        .collect();
    img_entries.sort_unstable();
    img_entries.hash(&mut h);
    h.finish()
}

#[cfg(test)]
thread_local! {
    /// Counts how many times `build_cards` runs (to verify `lazy` skips rebuilds on composer typing).
    pub(super) static CARD_LIST_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Zero-allocation content hash for pending permission file-edit diffs.
fn hash_perm_diff(tool_name: &str, input: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    tool_name.hash(&mut hasher);
    hash_json_value(input, &mut hasher);
    hasher.finish()
}

fn hash_json_value(v: &Value, h: &mut impl Hasher) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => {
            1u8.hash(h);
            b.hash(h);
        }
        Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                0u8.hash(h);
                i.hash(h);
            } else if let Some(u) = n.as_u64() {
                1u8.hash(h);
                u.hash(h);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(h);
                f.to_bits().hash(h);
            }
        }
        Value::String(s) => {
            3u8.hash(h);
            s.hash(h);
        }
        Value::Array(arr) => {
            4u8.hash(h);
            arr.len().hash(h);
            for item in arr {
                hash_json_value(item, h);
            }
        }
        Value::Object(map) => {
            5u8.hash(h);
            map.len().hash(h);
            for (k, val) in map {
                k.hash(h);
                hash_json_value(val, h);
            }
        }
    }
}

thread_local! {
    /// (text zoom, column width) of the feed being drawn, from `Prefs` (set by `feed_pane`)
    static LOOK: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((1.0, 820.0)) };
    /// Active mouse selection range of the feed being drawn (set by `feed_pane`).
    static FEED_SELECTION: std::cell::Cell<Option<selectable::SelectionRange>> =
        const { std::cell::Cell::new(None) };
}

/// Deterministic `scrollable` widget id for a headless feed pane (used for drag auto-scroll).
pub(crate) fn feed_scroll_id(session: &SessionKey) -> iced::widget::Id {
    iced::widget::Id::from(format!("feed-scroll:{}:{}", session.node, session.id))
}

/// Active mouse selection range of the feed currently being rendered.
pub(super) fn current_selection() -> Option<selectable::SelectionRange> {
    FEED_SELECTION.with(std::cell::Cell::get)
}

/// A feed text size, scaled by the feed font setting.
pub(super) fn fs(px: f32) -> f32 {
    px * LOOK.with(|l| l.get().0)
}

/// The centered reading column width; `f32::INFINITY` when the setting is "full width".
pub(super) fn read_width() -> f32 {
    LOOK.with(|l| l.get().1)
}

pub(crate) use composer::ComposerDefaults;

struct FeedListOutput<'a> {
    list: El<'a>,
    empty: bool,
    facts: (String, String, u64, u64),
    feed_cmds: Vec<String>,
    feed_mcps: Vec<protoagent_core::feed::McpServer>,
    suggestion: Option<String>,
    subagents: Vec<SubagentSummary>,
}

/// Shared Phases 1–3 of a headless session feed: cache lookup, off-lock Markdown/diff parsing,
/// lazy settled cards, streaming tail, and bottom-anchored selectable scrollable list.
fn build_feed_list<'a>(
    pane: &'a TermScreen,
    busy: bool,
    agent_kind: AgentKind,
    look: FeedLook,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> FeedListOutput<'a> {
    let font = look.font;
    let width = look.width;
    let caps = agent_kind.caps();
    // every feed text size scales with the body size (`Prefs::feed_font`); width 0 is the pane
    let width = if width > 0.0 { width } else { f32::INFINITY };
    LOOK.with(|l| l.set((font / theme::T_BODY, width)));
    FEED_SELECTION.with(|s| s.set(pane.feed_selection));
    // Phase 1: hold `feed.lock()` briefly to evict stale cache entries, take an Arc slice of the
    // visible items, copy small metadata, and gather already-cached Arcs + miss indices.
    let feed = Arc::clone(&pane.shared.lock().unwrap().feed);
    let mut cache = FeedRenderCache::default();
    let mut md_misses: Vec<usize> = Vec::new();
    let mut diff_misses: Vec<usize> = Vec::new();
    let mut perm_md_misses: Vec<usize> = Vec::new();
    let mut perm_diff_misses: Vec<(usize, u64)> = Vec::new();
    let mut partial_cached: Option<Arc<CachedMd>> = None;
    let mut partial_miss: Option<String> = None;

    let mut has_pending_perm = false;
    let (
        gen,
        items_rev,
        skip,
        visible,
        facts,
        feed_cmds,
        feed_mcps,
        suggestion,
        live,
        queued_items,
        subagents,
    ) = {
        let mut f = feed.lock().unwrap();
        let (skip, visible) = f.visible_items(DRAWN);
        f.evict_before(skip);
        let gen = f.gen();
        let items_rev = f.items_rev();
        let facts = {
            let fd = f.feed();
            (
                fd.model.clone(),
                fd.permission_mode.clone(),
                fd.context,
                fd.context_window,
            )
        };
        let feed_cmds = f.feed().slash_commands.clone();
        let feed_mcps = f.feed().mcp_servers.clone();
        let suggestion = f.feed().prompt_suggestion.clone();
        let live = f.feed().live.clone();
        let subagents = collect_subagents(&f.feed().items, busy);
        const PARTIAL_MD_INTERVAL: std::time::Duration = std::time::Duration::from_millis(80);
        if !f.feed().partial.is_empty() {
            if let Some((ref raw, last_parsed, ref arc)) = f.partial_md {
                if raw == &f.feed().partial {
                    partial_cached = Some(Arc::clone(arc));
                } else if last_parsed.elapsed() >= PARTIAL_MD_INTERVAL
                    || f.feed().partial.ends_with('\n')
                {
                    partial_miss = Some(f.feed().partial.clone());
                } else {
                    partial_cached = Some(Arc::clone(arc));
                }
            } else {
                partial_miss = Some(f.feed().partial.clone());
            }
        }
        let start = pending_queued_start(&f.feed().items, &pane.queued);
        let queued_items: Vec<(u64, String)> = pane
            .queued
            .iter()
            .skip(start)
            .map(|m| (m.id, m.text.clone()))
            .collect();

        for (offset, it) in visible.iter().enumerate() {
            let idx = skip + offset;
            match it {
                Item::Text { .. } => {
                    if let Some(arc) = f.md.get(&idx) {
                        cache.md.insert(idx, Arc::clone(arc));
                    } else {
                        md_misses.push(idx);
                    }
                }
                Item::Tool {
                    id,
                    name,
                    kind,
                    input,
                    result,
                    is_error,
                    patch,
                    ..
                } => {
                    if !is_error
                        && is_tool_open(pane.toggled.contains(id), result.as_deref(), *is_error)
                    {
                        let patch_len = patch.len();
                        let has_result = result.is_some();
                        if let Some(entry) = f.diffs.get(&idx) {
                            if entry.patch_len == patch_len && entry.has_result == has_result {
                                cache.diffs.insert(idx, Arc::clone(&entry.diff));
                            } else if tool_diff_header_stats(*kind, name, input, patch).is_some() {
                                diff_misses.push(idx);
                            }
                        } else if tool_diff_header_stats(*kind, name, input, patch).is_some() {
                            diff_misses.push(idx);
                        }
                    }
                    if pane.session.node.is_local() {
                        if let Some(p) = resolve_read_target(*kind, name, input, &pane.project.path)
                            .filter(|p| is_image_path(p))
                        {
                            if let Some(handle) = f.image_probes.get(&p) {
                                cache.image_probes.insert(p, handle.clone());
                            }
                        }
                    }
                }
                Item::Permission {
                    request_id,
                    tool_name,
                    kind,
                    input,
                    state: PermissionState::Pending,
                    ..
                } if !pane.answered.contains(request_id)
                    && !pane.editing.contains_key(request_id) =>
                {
                    has_pending_perm = true;
                    if kind.resolve(tool_name) == ToolKind::Plan {
                        let plan_text = input["plan"].as_str().unwrap_or_default();
                        if !plan_text.is_empty() {
                            if let Some((cached_raw, arc)) = f.perm_md.get(request_id) {
                                if cached_raw == plan_text {
                                    cache.perm_md.insert(request_id.clone(), Arc::clone(arc));
                                } else {
                                    perm_md_misses.push(idx);
                                }
                            } else {
                                perm_md_misses.push(idx);
                            }
                        }
                    } else if tool_diff_header_stats(*kind, tool_name, input, &[]).is_some() {
                        let key = hash_perm_diff(tool_name, input);
                        if let Some((cached_key, arc)) = f.perm_diffs.get(request_id) {
                            if *cached_key == key {
                                cache.perm_diffs.insert(request_id.clone(), Arc::clone(arc));
                            } else {
                                perm_diff_misses.push((idx, key));
                            }
                        } else {
                            perm_diff_misses.push((idx, key));
                        }
                    }
                }
                _ => {}
            }
        }
        (
            gen,
            items_rev,
            skip,
            visible,
            facts,
            feed_cmds,
            feed_mcps,
            suggestion,
            live,
            queued_items,
            subagents,
        )
    };

    // Phase 2: compute cache misses (Markdown parsing, syntect highlighting, diff computation)
    // outside `feed.lock()`, then store back only if the feed generation has not reset.
    let mut new_md: Vec<(usize, Arc<CachedMd>)> = Vec::with_capacity(md_misses.len());
    for idx in md_misses {
        if let Some(Item::Text { text, .. }) = visible.get(idx - skip) {
            let parsed = Arc::new(CachedMd::parse_with(text, highlight::code_block_spans));
            cache.md.insert(idx, Arc::clone(&parsed));
            new_md.push((idx, parsed));
        }
    }
    let mut new_partial: Option<(String, std::time::Instant, Arc<CachedMd>)> = None;
    if let Some(raw) = partial_miss {
        let parsed = Arc::new(CachedMd::parse_with(&raw, highlight::code_block_spans));
        partial_cached = Some(Arc::clone(&parsed));
        new_partial = Some((raw, std::time::Instant::now(), parsed));
    }
    let mut new_diffs: Vec<(usize, CachedToolDiff)> = Vec::with_capacity(diff_misses.len());
    for idx in diff_misses {
        if let Some(Item::Tool {
            name,
            kind,
            input,
            result,
            patch,
            ..
        }) = visible.get(idx - skip)
        {
            let path = input["file_path"].as_str().unwrap_or_default();
            let diff = Arc::new(precompute_tool_diff(*kind, name, input, patch, path));
            cache.diffs.insert(idx, Arc::clone(&diff));
            new_diffs.push((
                idx,
                CachedToolDiff {
                    patch_len: patch.len(),
                    has_result: result.is_some(),
                    diff,
                },
            ));
        }
    }
    let mut new_perm_md: Vec<(String, String, Arc<CachedMd>)> =
        Vec::with_capacity(perm_md_misses.len());
    for idx in perm_md_misses {
        if let Some(Item::Permission {
            request_id, input, ..
        }) = visible.get(idx - skip)
        {
            let plan_text = input["plan"].as_str().unwrap_or_default();
            if !plan_text.is_empty() {
                let parsed = Arc::new(CachedMd::parse_with(plan_text, highlight::code_block_spans));
                cache
                    .perm_md
                    .insert(request_id.clone(), Arc::clone(&parsed));
                new_perm_md.push((request_id.clone(), plan_text.to_string(), parsed));
            }
        }
    }
    let mut new_perm_diffs: Vec<(String, u64, Arc<PrecomputedDiff>)> =
        Vec::with_capacity(perm_diff_misses.len());
    for (idx, key) in perm_diff_misses {
        if let Some(Item::Permission {
            request_id,
            tool_name,
            kind,
            input,
            ..
        }) = visible.get(idx - skip)
        {
            let path = input["file_path"].as_str().unwrap_or_default();
            let diff = Arc::new(precompute_numbered_diff(*kind, tool_name, input, path));
            cache
                .perm_diffs
                .insert(request_id.clone(), Arc::clone(&diff));
            new_perm_diffs.push((request_id.clone(), key, diff));
        }
    }

    if !new_md.is_empty()
        || new_partial.is_some()
        || !new_diffs.is_empty()
        || !new_perm_md.is_empty()
        || !new_perm_diffs.is_empty()
    {
        let mut f = feed.lock().unwrap();
        if f.gen() == gen {
            for (idx, parsed) in new_md {
                f.md.insert(idx, parsed);
            }
            if let Some(p) = new_partial {
                f.set_partial_md(p);
            }
            for (idx, entry) in new_diffs {
                f.diffs.insert(idx, entry);
            }
            for (rid, raw, parsed) in new_perm_md {
                f.perm_md.insert(rid, (raw, parsed));
            }
            for (rid, key, diff) in new_perm_diffs {
                f.perm_diffs.insert(rid, (key, diff));
            }
        }
    }

    // Phase 3: build settled cards with zero mutexes held, isolated from composer typing and
    // streaming tail updates (`partial_md`, `live`, `queued_items`) via `iced::widget::lazy`
    // whenever no inline permission editor is active.
    let has_draft = has_pending_perm && !pane.draft.trim().is_empty();
    let has_settled = skip > 0 || !visible.is_empty();
    let last_grouped_active = partial_cached.is_none()
        && matches!(live, LivePhase::ToolInput { .. })
        && last_group_is_active(&visible);
    let minimap = ScrollMinimap::from_items(pane.session.clone(), &visible, pane.feed_scroll_ratio);
    let settled_col: Option<El<'a>> = if !has_settled {
        None
    } else if !pane.editing.is_empty() {
        let rcx = CardRenderCtx {
            state: CardStateRef::Borrowed { pane, has_draft },
            cache: &cache,
            agent_kind,
            controls: caps.control_requests,
            live_edit: Some(LivePermEdit {
                editing: &pane.editing,
                keymap,
                input_blocked,
            }),
        };
        Some(build_settled_cards(
            rcx,
            font,
            width,
            pane.feed_selection,
            skip,
            &visible,
        ))
    } else {
        let cache_sig = cache_signature(&cache);
        let dep = FeedListDep {
            state: CardViewState::snapshot(pane),
            has_draft,
            agent_kind,
            controls: caps.control_requests,
            font_bits: font.to_bits(),
            width_bits: width.to_bits(),
            selection: pane.feed_selection,
            gen,
            items_rev,
            skip,
            visible,
            cache,
            cache_sig,
        };
        Some(iced::widget::lazy(dep, build_settled_cards_lazy).into())
    };
    let tail_col = build_streaming_tail(
        &pane.session,
        last_grouped_active,
        partial_cached.as_deref(),
        &live,
        &queued_items,
    );
    let mut sections: Vec<El<'a>> = Vec::with_capacity(2);
    if let Some(s) = settled_col {
        sections.push(s);
    }
    if let Some(tail) = tail_col {
        sections.push(tail);
    }
    let empty = sections.is_empty();
    let feed_col = Column::with_children(sections)
        .spacing(SP3)
        .width(Length::Fill);
    let framed_col: El<'a> = container(container(feed_col).max_width(read_width()))
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: SP4,
            right: SP4,
            bottom: SP3,
            left: SP4,
        })
        .into();

    let sel_key = pane.session.clone();
    let scroll_key = pane.session.clone();
    let on_scroll_key = pane.session.clone();
    let copy_key = pane.session.clone();
    let list_scroll = scrollable(
        selectable::selection_area(pane.session.clone(), framed_col, move |sel| {
            Msg::Term(TermMsg::FeedSelect(sel_key.clone(), sel))
        })
        .on_auto_scroll(move |dy| Msg::Term(TermMsg::FeedAutoScroll(scroll_key.clone(), dy)))
        .on_select_end(move || Msg::Term(TermMsg::FeedCopySelection(copy_key.clone()))),
    )
    .id(feed_scroll_id(&pane.session))
    .direction(scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(0)
            .scroller_width(0)
            .anchor(scrollable::Anchor::End),
    ))
    .on_scroll(move |vp| {
        let raw = vp.relative_offset().y;
        let ratio = if raw.is_finite() {
            (1.0 - raw).clamp(0.0, 1.0)
        } else {
            1.0
        };
        Msg::Term(TermMsg::FeedScroll(on_scroll_key.clone(), ratio))
    })
    .height(Length::Fill)
    .width(Length::Fill);

    let list: El<'a> = if !empty {
        let minimap_overlay =
            container(iced::widget::canvas(minimap).width(20).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding::ZERO.right(SP1));
        iced::widget::stack![list_scroll, minimap_overlay]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        list_scroll.into()
    };

    FeedListOutput {
        list,
        empty,
        facts,
        feed_cmds,
        feed_mcps,
        suggestion,
        subagents,
    }
}

/// A headless session's pane body.
pub(crate) fn feed_pane<'a>(
    pane: &'a TermScreen,
    busy: bool,
    agent_kind: AgentKind,
    defaults: &ComposerDefaults,
    look: FeedLook,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
) -> El<'a> {
    let caps = agent_kind.caps();
    let out = build_feed_list(pane, busy, agent_kind, look, keymap, input_blocked);
    let mcps = if pane.mcp_servers.is_empty() {
        &out.feed_mcps
    } else {
        &pane.mcp_servers
    };
    let ctx_used = out.facts.2;
    let comp = composer::composer(
        pane,
        out.facts,
        &out.feed_cmds,
        mcps,
        out.suggestion.as_deref(),
        busy,
        agent_kind,
        caps.control_requests,
        defaults,
        keymap,
        input_blocked,
    );

    let mut body = Column::new()
        .width(Length::Fill)
        .height(Length::Fill)
        .push(out.list);
    if let Some(el) = render_subagents(pane, caps.control_requests, &out.subagents) {
        body = body.push(el);
    }
    let (has_acp_items, usage_tokens, usage_cache_pct, usage_cost_usd, usage_cost_est) = {
        let s = pane.shared.lock().unwrap();
        let f = s.feed.lock().unwrap();
        let feed = f.feed();
        let items = &feed.items;
        let has_acp = feed.usage.is_some()
            || feed.capabilities.is_some()
            || items.iter().any(|it| {
                matches!(
                    it,
                    Item::Plan { .. }
                        | Item::Elicitation { .. }
                        | Item::AuthRequired { .. }
                        | Item::Ext { .. }
                ) || matches!(it, Item::Permission { options, .. } if !options.is_empty())
            });
        let (tok, cache_pct, cost, est) = if let Some(u) = &feed.usage {
            let total_tok = u
                .context_used
                .unwrap_or(u.uncached_input_tokens + u.cache_read_tokens + u.output_tokens);
            let cache_pct = u.cache_hit_ratio().map(|r| (r * 100.0).round() as u8);
            let cost = u.cost_usd.unwrap_or_else(|| {
                items
                    .iter()
                    .rev()
                    .find_map(|it| match it {
                        Item::TurnEnd { cost_usd, .. } if *cost_usd > 0.0 => Some(*cost_usd),
                        _ => None,
                    })
                    .unwrap_or(0.0)
            });
            (total_tok, cache_pct, cost, u.cost_estimated)
        } else if has_acp {
            let cost = items
                .iter()
                .rev()
                .find_map(|it| match it {
                    Item::TurnEnd { cost_usd, .. } if *cost_usd > 0.0 => Some(*cost_usd),
                    _ => None,
                })
                .unwrap_or(0.0);
            (ctx_used, None, cost, false)
        } else {
            (0, None, 0.0, false)
        };
        (has_acp, tok, cache_pct, cost, est)
    };
    if has_acp_items {
        let tok = (usage_tokens > 0).then(|| format!("{} tok", tokens(usage_tokens)));
        if let Some(pill) = acp_cards::usage_pill(
            tok.as_deref(),
            usage_cache_pct,
            usage_cost_usd,
            usage_cost_est,
        ) {
            body = body.push(
                container(pill)
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
            );
        }
    }
    body = body.push(comp);

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(CANVAS)),
            ..Default::default()
        })
        .into()
}

/// Read-only live feed preview (no composer) embedded in the Run screen for headless steps.
pub(crate) fn feed_preview<'a>(
    pane: &'a TermScreen,
    agent_kind: AgentKind,
    look: FeedLook,
    keymap: &'a crate::keys_table::Keymap,
    input_blocked: bool,
    height: f32,
) -> El<'a> {
    let out = build_feed_list(pane, false, agent_kind, look, keymap, input_blocked);
    let body: El<'a> = if out.empty {
        container(t("Waiting for output…", T_META, FG_3))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    } else {
        out.list
    };
    container(body)
        .width(Length::Fill)
        .height(Length::Fixed(height))
        .style(|_| container::Style {
            background: Some(Background::Color(CANVAS)),
            border: Border {
                color: LINE,
                width: 1.0,
                radius: R_M.into(),
            },
            ..Default::default()
        })
        .into()
}

fn build_settled_cards_lazy(dep: &FeedListDep) -> El<'static> {
    let rcx = CardRenderCtx {
        state: CardStateRef::Owned {
            state: &dep.state,
            has_draft: dep.has_draft,
        },
        cache: &dep.cache,
        agent_kind: dep.agent_kind,
        controls: dep.controls,
        live_edit: None,
    };
    build_settled_cards(
        rcx,
        f32::from_bits(dep.font_bits),
        f32::from_bits(dep.width_bits),
        dep.selection,
        dep.skip,
        &dep.visible,
    )
}

/// Returns `true` when the trailing maximal run of activity items forms a grouped run
/// (2+ tool calls) with at least one in-flight tool call.
fn last_group_is_active(visible: &[Item]) -> bool {
    let start = visible
        .iter()
        .rposition(|it| !is_activity_item(it))
        .map_or(0, |i| i + 1);
    let mut tool_count = 0usize;
    let mut has_active = false;
    for it in &visible[start..] {
        if is_tool_item(it) {
            tool_count += 1;
            if matches!(it, Item::Tool { result: None, .. }) {
                has_active = true;
            }
        }
    }
    tool_count >= 2 && has_active
}

fn build_settled_cards<'c, 'e>(
    rcx: CardRenderCtx<'c, 'e>,
    font: f32,
    width: f32,
    selection: Option<selectable::SelectionRange>,
    skip: usize,
    visible: &[Item],
) -> El<'e> {
    // Re-apply thread-locals inside `build_settled_cards` because `iced::widget::lazy` invokes
    // its view closure during `diff()` after `feed_pane()` has already returned.
    LOOK.with(|l| l.set((font / theme::T_BODY, width)));
    FEED_SELECTION.with(|s| s.set(selection));
    #[cfg(test)]
    CARD_LIST_BUILDS.with(|c| c.set(c.get() + 1));

    let mut rendered: Vec<(Option<&str>, El<'e>)> = Vec::with_capacity(visible.len() + 1);
    if skip > 0 {
        rendered.push((
            None,
            t(format!("{skip} earlier items"), fs(T_META), FG_3).into(),
        ));
    }
    let record_turn_file = |files: &mut Vec<(String, usize, usize)>, it: &Item| {
        if let Item::Tool {
            name,
            kind,
            input,
            is_error: false,
            patch,
            ..
        } = it
        {
            if matches!(kind.resolve(name), ToolKind::Edit | ToolKind::Write) {
                let path = input["file_path"].as_str().unwrap_or_default();
                let base = path.rsplit('/').next().unwrap_or(path);
                if !base.is_empty() {
                    if let Some((a, r)) = tool_diff_header_stats(*kind, name, input, patch) {
                        if let Some(existing) = files.iter_mut().find(|(n, _, _)| n == base) {
                            existing.1 += a;
                            existing.2 += r;
                        } else {
                            files.push((base.to_string(), a, r));
                        }
                    }
                }
            }
        }
    };
    let mut turn_files: Vec<(String, usize, usize)> = Vec::new();

    // Focus View: fold consecutive runs of 2+ tool calls (with interleaved Thinking traces)
    // into a live timeline while running and a quiet 1-line summary once settled.
    fn item_scope(it: &Item) -> Option<&str> {
        match it {
            Item::Ext { scope_id, .. }
            | Item::Tool { scope_id, .. }
            | Item::Text { scope_id, .. }
            | Item::Thinking { scope_id, .. } => scope_id.as_deref(),
            _ => None,
        }
    }
    let mut rel = 0usize;
    while rel < visible.len() {
        if is_activity_item(&visible[rel]) {
            let start = rel;
            let group_scope = item_scope(&visible[start]);
            let mut tool_count = 0usize;
            while rel < visible.len()
                && is_activity_item(&visible[rel])
                && item_scope(&visible[rel]) == group_scope
            {
                if is_tool_item(&visible[rel]) {
                    tool_count += 1;
                }
                rel += 1;
            }
            if tool_count >= 2 {
                for it in &visible[start..rel] {
                    record_turn_file(&mut turn_files, it);
                }
                rendered.push((
                    group_scope,
                    activity_group(rcx, skip + start, &visible[start..rel]),
                ));
                continue;
            }
            rel = start;
        }
        let abs_idx = skip + rel;
        let cur_scope = item_scope(&visible[rel]);
        let is_real_user =
            matches!(&visible[rel], Item::User { text, .. } if !is_interruption_notice(text));
        if is_real_user {
            turn_files.clear();
        } else {
            record_turn_file(&mut turn_files, &visible[rel]);
        }
        let el = match &visible[rel] {
            Item::Text { text, .. } => {
                if let Some(parsed) = rcx.cache.md.get(&abs_idx) {
                    assistant_text(rcx.state, abs_idx, parsed, text)
                } else {
                    let parsed = CachedMd::parse_with(text, highlight::code_block_spans);
                    assistant_text(rcx.state, abs_idx, &parsed, text)
                }
            }
            Item::TurnEnd {
                cost_usd,
                error: None,
                error_kind: None,
            } => turn_footer(*cost_usd, &turn_files),
            other => item(rcx, abs_idx, other),
        };
        if rel > 0 && is_real_user {
            rendered.push((None, space::vertical().height(SP5).into()));
        }
        rendered.push((cur_scope, el));
        rel += 1;
    }

    // Group consecutive elements that were tagged with the same `scope_id` while building, so
    // activity-group collapsing and user spacers stay strictly 1:1 with each element's scope.
    if rendered.iter().any(|(s, _)| s.is_some()) {
        let mut grouped: Vec<El<'e>> = Vec::new();
        let mut pending_scope: Option<&str> = None;
        let mut bucket: Vec<El<'e>> = Vec::new();
        let flush = |grouped: &mut Vec<El<'e>>, scope: Option<&str>, items: &mut Vec<El<'e>>| {
            if items.is_empty() {
                return;
            }
            if let Some(sid) = scope {
                let hdr = t(format!("subagent · {sid}"), fs(T_CAP), FG_3).font(MONO);
                let mut col = Column::new().spacing(SP1).push(hdr);
                for el in items.drain(..) {
                    col = col.push(el);
                }
                grouped.push(
                    container(col)
                        .padding(Padding::ZERO.left(SP3))
                        .style(|_| surface(CANVAS, LINE, R_S))
                        .into(),
                );
            } else {
                grouped.append(items);
            }
        };
        for (scope, el) in rendered {
            if scope != pending_scope && !bucket.is_empty() {
                flush(&mut grouped, pending_scope, &mut bucket);
            }
            pending_scope = scope;
            bucket.push(el);
        }
        flush(&mut grouped, pending_scope, &mut bucket);
        return Column::with_children(grouped)
            .spacing(SP2)
            .width(Length::Fill)
            .into();
    }

    Column::with_children(rendered.into_iter().map(|(_, el)| el))
        .spacing(SP2)
        .width(Length::Fill)
        .into()
}

/// Renders the volatile streaming tail (`partial_md`, live phase line, and queued user bubbles)
/// outside `iced::widget::lazy` so streaming updates never rebuild settled cards.
fn build_streaming_tail<'e>(
    session: &SessionKey,
    last_grouped_active: bool,
    partial_cached: Option<&CachedMd>,
    live: &LivePhase,
    queued_items: &[(u64, String)],
) -> Option<El<'e>> {
    let mut tail: Vec<El<'e>> = Vec::with_capacity(queued_items.len() + 1);
    let suppress_live = last_grouped_active && matches!(live, LivePhase::ToolInput { .. });
    if let Some(partial) = partial_cached {
        tail.push(render_cached_blocks(&session.node, partial));
    } else if !suppress_live {
        if let Some(live_line) = live_phase_line(live) {
            tail.push(live_line);
        }
    }
    for (id, q) in queued_items {
        let footer = row![
            t("queued", fs(T_CAP), FG_3),
            space::horizontal(),
            icon_btn_s(
                ICON_CLOSE,
                Kind::Quiet,
                Msg::Term(TermMsg::FeedDismissQueued(session.clone(), *id)),
            ),
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill);
        let bubble = container(
            column![
                selectable::selectable_rich(user_message_spans(q))
                    .selection(current_selection())
                    .size(fs(T_BODY))
                    .wrapping(Wrapping::Word),
                footer,
            ]
            .spacing(SP1),
        )
        .padding(Padding::from([SP2, SP3]))
        .max_width(560.0)
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: Border {
                radius: R_L.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        tail.push(row![space::horizontal(), bubble].width(Length::Fill).into());
    }
    (!tail.is_empty()).then(|| {
        Column::with_children(tail)
            .spacing(SP3)
            .width(Length::Fill)
            .into()
    })
}

/// Static status line while a turn streams before text arrives (`SYSTEM.md` §9: no animations).
fn live_phase_line<'a>(phase: &LivePhase) -> Option<El<'a>> {
    let text = match phase {
        LivePhase::Idle => return None,
        LivePhase::Requesting => "Requesting…".to_string(),
        LivePhase::Compacting => "Compacting context…".to_string(),
        LivePhase::Thinking { tokens: 0 } => "Thinking…".to_string(),
        LivePhase::Thinking { tokens: n } => format!("Thinking · {} tokens", tokens(*n)),
        LivePhase::ToolInput { name } => format!("Preparing {name}…"),
    };
    Some(
        row![icon(ICON_SPARK, 12.0, FG_3), t(text, fs(T_META), FG_3)]
            .spacing(SP1 + SP_XS)
            .align_y(Alignment::Center)
            .into(),
    )
}

/// An assistant Markdown block with a Copy button (mouse selection is handled natively by `SelectionArea`).
fn assistant_text<'c, 'e>(
    ctx: CardStateRef<'c>,
    _idx: usize,
    cached: &CachedMd,
    raw: &str,
) -> El<'e> {
    row![
        container(render_cached_blocks(&ctx.session().node, cached)).width(Length::Fill),
        icon_btn_s(
            ICON_COPY,
            Kind::Quiet,
            Msg::Term(TermMsg::FeedCopy(raw.to_string())),
        ),
    ]
    .spacing(SP1)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

/// Whether the agent took a message sent when the feed had `at` items: its echo came since.
pub(crate) fn echoed(items: &[Item], text: &str, at: usize) -> bool {
    let text = text.trim();
    (items.get(at..).into_iter().flatten()).any(|i| match i {
        Item::User {
            text: t,
            attachments,
            ..
        } => t.trim() == text || (t.is_empty() && !attachments.is_empty() && text.starts_with('[')),
        _ => false,
    })
}

/// First index into `queued` that has not been resolved yet.
/// Once a later queued message is echoed by the agent, any earlier entry is treated as
/// superseded/dropped and is no longer shown.
pub(crate) fn pending_queued_start(
    items: &[Item],
    queued: &[crate::workspace::QueuedMessage],
) -> usize {
    queued
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| echoed(items, &m.text, m.at))
        .map_or(0, |(i, _)| i + 1)
}

/// A token count as people say it: 950, 17.8k, 1M.
pub(super) fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3).replace(".0k", "k"),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_stats_and_breakdown_count_all_tool_kinds() {
        let mk = |name: &str, kind: ToolKind, input: Value| Item::Tool {
            id: "t".into(),
            name: name.into(),
            kind,
            input,
            result: Some("ok".into()),
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let items = [
            Item::Thinking {
                text: "planning".into(),
                scope_id: None,
            },
            mk("Read", ToolKind::Read, serde_json::json!({})),
            mk("read_file", ToolKind::Read, serde_json::json!({})),
            mk("Grep", ToolKind::Search, serde_json::json!({})),
            mk("WebFetch", ToolKind::Fetch, serde_json::json!({})),
            mk("Bash", ToolKind::Shell, serde_json::json!({})),
            mk(
                "Edit",
                ToolKind::Edit,
                serde_json::json!({
                    "file_path": "/work/a.rs",
                    "old_string": "let x = 1;",
                    "new_string": "let x = 2;\nlet y = 3;",
                }),
            ),
            mk("Agent", ToolKind::Subagent, serde_json::json!({})),
            mk("update_steps", ToolKind::Other, serde_json::json!({})),
        ];
        assert!(items.iter().all(is_activity_item));
        let stats = ActivityStats::from_slice(&items);
        assert_eq!(stats.total_steps, 8);
        assert_eq!(stats.done_steps, 8);
        assert_eq!(stats.thoughts, 1);
        assert_eq!(stats.added, 2);
        assert_eq!(stats.removed, 1);
        assert_eq!(stats.state(), SessionState::Done);
        assert_eq!(
            stats.reads
                + stats.searches
                + stats.fetches
                + stats.commands
                + stats.edits
                + stats.subagents
                + stats.other,
            stats.total_steps
        );
        assert_eq!(
            activity_breakdown(&stats),
            "2 reads, 1 search, 1 fetch, 1 cmd, 1 edit, 1 agent, 1 action"
        );
    }

    #[test]
    fn activity_stats_tracks_running_and_error_states() {
        let mk = |result: Option<&str>, is_error: bool| Item::Tool {
            id: "t".into(),
            name: "Bash".into(),
            kind: ToolKind::Shell,
            input: serde_json::json!({}),
            result: result.map(str::to_string),
            is_error,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let running = [mk(Some("ok"), true), mk(Some("ok"), false), mk(None, false)];
        let rs = ActivityStats::from_slice(&running);
        assert_eq!(rs.state(), SessionState::Running);
        assert_eq!(rs.errors, 1);
        assert_eq!(rs.done_steps, 2);
        assert_eq!(rs.total_steps, 3);
        assert_eq!(rs.last_done_idx, Some(1));
        assert_eq!(rs.active_idx, Some(2));

        let failed = [mk(Some("ok"), false), mk(Some("boom"), true)];
        let fs = ActivityStats::from_slice(&failed);
        assert_eq!(fs.state(), SessionState::Error);
        assert_eq!(fs.errors, 1);

        // Parallel tool calls: an earlier active call with a later completed call preserves both.
        let parallel = [mk(None, false), mk(Some("done"), false)];
        let ps = ActivityStats::from_slice(&parallel);
        assert_eq!(ps.state(), SessionState::Running);
        assert_eq!(ps.active_idx, Some(0));
        assert_eq!(ps.last_done_idx, Some(1));

        // Errored Edit/Write calls must not inflate +added/-removed diff stats.
        let failed_edit = [Item::Tool {
            id: "e1".into(),
            name: "Edit".into(),
            kind: ToolKind::Edit,
            input: serde_json::json!({
                "file_path": "/work/a.rs",
                "old_string": "a",
                "new_string": "b\nc",
            }),
            result: Some("rejected".into()),
            is_error: true,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        }];
        let es = ActivityStats::from_slice(&failed_edit);
        assert_eq!(es.edits, 1);
        assert_eq!(es.added, 0);
        assert_eq!(es.removed, 0);
        assert_eq!(es.errors, 1);
    }

    #[test]
    fn compact_step_target_strips_project_prefix_and_truncates_utf8() {
        let read_it = Item::Tool {
            id: "r1".into(),
            name: "read_file".into(),
            kind: ToolKind::Read,
            input: serde_json::json!({"file_path": "/work/crates/ui/src/theme.rs"}),
            result: Some("ok".into()),
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let (ic, name, arg) = compact_step_target(&read_it, "/work/");
        assert!(ic.is_some());
        assert_eq!(name, "read_file");
        assert_eq!(arg, "crates/ui/src/theme.rs");

        // Sibling worktree sharing the project prefix must not be clipped.
        let sibling_it = Item::Tool {
            id: "r2".into(),
            name: "read_file".into(),
            kind: ToolKind::Read,
            input: serde_json::json!({"file_path": "/work-other/src/main.rs"}),
            result: Some("ok".into()),
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let (_, _, sibling_arg) = compact_step_target(&sibling_it, "/work");
        assert_eq!(sibling_arg, "/work-other/src/main.rs");

        // Exact project root must not be blanked out.
        let root_it = Item::Tool {
            id: "r3".into(),
            name: "read_file".into(),
            kind: ToolKind::Read,
            input: serde_json::json!({"file_path": "/work"}),
            result: Some("ok".into()),
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let (_, _, root_arg) = compact_step_target(&root_it, "/work");
        assert_eq!(root_arg, "/work");

        let long = "ф".repeat(90);
        let cmd_it = Item::Tool {
            id: "c1".into(),
            name: "run_command".into(),
            kind: ToolKind::Shell,
            input: serde_json::json!({"command": long}),
            result: None,
            is_error: false,
            patch: Vec::new(),
            substeps: Vec::new(),
            subagent_status: None,
            subagent_task_id: None,
            output_blob: None,
            scope_id: None,
        };
        let (_, _, truncated) = compact_step_target(&cmd_it, "/work");
        assert_eq!(truncated.chars().count(), 64);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn a_queued_message_is_taken_by_its_echo() {
        let user = |s: &str| Item::User {
            text: s.into(),
            uuid: String::new(),
            attachments: Vec::new(),
        };
        let items = [user("hi"), user("go")];
        assert!(echoed(&items, "go", 1));
        assert!(echoed(&items, " go \n", 1), "trimmed echo matches");
        assert!(
            !echoed(&items, "hi", 1),
            "an earlier same text is not its echo"
        );
        assert!(!echoed(&items, "go", 2));
    }

    #[test]
    fn pending_queued_drops_earlier_entries_when_later_is_echoed() {
        let user = |s: &str| Item::User {
            text: s.into(),
            uuid: String::new(),
            attachments: Vec::new(),
        };
        let msg = |id, text: &str, at| crate::workspace::QueuedMessage {
            id,
            text: text.into(),
            at,
        };
        let items = [user("merge PR #3187")];
        let queued = vec![msg(1, "continue", 0), msg(2, "merge PR #3187", 0)];
        assert_eq!(pending_queued_start(&items, &queued), queued.len());

        let queued_with_newer = vec![
            msg(1, "continue", 0),
            msg(2, "merge PR #3187", 0),
            msg(3, "one more", 1),
        ];
        assert_eq!(pending_queued_start(&items, &queued_with_newer), 2);

        let snapshot_queued = vec![msg(1, "Then run the tests.", usize::MAX)];
        assert_eq!(pending_queued_start(&items, &snapshot_queued), 0);
    }

    #[test]
    fn token_counts_read_as_people_say_them() {
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(17_800), "17.8k");
        assert_eq!(tokens(200_000), "200k");
        assert_eq!(tokens(1_000_000), "1M");
    }

    #[test]
    fn models_and_commands_come_from_initialize() {
        let init = serde_json::json!({
            "models": [{"value": "sonnet", "resolvedModel": "claude-sonnet-5-5",
                "displayName": "Sonnet 5.5", "description": "x",
                "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high", "max"]}],
            "commands": [{"name": "/review", "description": "Review PR", "argumentHint": "[pr]"}]
        });
        let m = models(&init);
        assert_eq!(
            (
                m[0].value.as_str(),
                m[0].resolved.as_str(),
                m[0].label.as_str()
            ),
            ("sonnet", "claude-sonnet-5-5", "Sonnet 5.5")
        );
        assert_eq!(m[0].effort_levels, vec!["low", "medium", "high", "max"]);
        let c = commands(&init);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "review");
        assert_eq!(c[0].description, "Review PR");
        assert_eq!(c[0].argument_hint, "[pr]");
    }

    #[test]
    fn suggestions_say_what_they_save() {
        let s = serde_json::json!([
            {"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "rm x"}],
             "behavior": "allow", "destination": "localSettings"},
            {"type": "setMode", "mode": "acceptEdits", "destination": "session"},
        ]);
        assert_eq!(
            super::saves(&s),
            "rule Bash(rm x) → localSettings; mode acceptEdits → session"
        );
        assert_eq!(super::saves(&serde_json::Value::Null), "");
    }

    #[test]
    fn mark_word_diffs_runs_once_per_diff() {
        let input = serde_json::json!({
            "file_path": "src/lib.rs",
            "old_string": "let x = 1;\n",
            "new_string": "let x = 2;\n"
        });
        let patch = vec![PatchHunk {
            old_start: 1,
            new_start: 1,
            lines: vec!["-let x = 1;".into(), "+let x = 2;".into()],
        }];

        let before = diff::WORD_DIFF_CALLS.with(std::cell::Cell::get);
        let _ = diff::diff_from_tool(ToolKind::Edit, "Edit", &input, &[]);
        assert_eq!(
            diff::WORD_DIFF_CALLS.with(std::cell::Cell::get) - before,
            1,
            "diff_from_tool without patch must call mark_word_diffs once"
        );

        let before = diff::WORD_DIFF_CALLS.with(std::cell::Cell::get);
        let _ = diff::diff_from_tool(ToolKind::Edit, "Edit", &input, &patch);
        assert_eq!(
            diff::WORD_DIFF_CALLS.with(std::cell::Cell::get) - before,
            1,
            "diff_from_tool with patch must call mark_word_diffs once"
        );

        let before = diff::WORD_DIFF_CALLS.with(std::cell::Cell::get);
        let _ = diff::numbered_diff(ToolKind::Edit, "Edit", &input);
        assert_eq!(
            diff::WORD_DIFF_CALLS.with(std::cell::Cell::get) - before,
            1,
            "standalone numbered_diff must call mark_word_diffs once"
        );
    }

    #[test]
    fn collapsed_tool_card_skips_diff_and_caches_once_opened() {
        let pk = ProjectKey::local("/proj");
        let sk = pk.session("s1");
        let mut pane = TermScreen::new(pk, sk);
        let ndjson = [
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "e1",
                        "name": "Edit",
                        "input": {
                            "file_path": "src/main.rs",
                            "old_string": "let a = 1;",
                            "new_string": "let a = 2;"
                        }
                    }]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "e1",
                        "content": "ok"
                    }]
                },
                "tool_use_result": {
                    "structuredPatch": [{
                        "oldStart": 1,
                        "oldLines": 1,
                        "newStart": 1,
                        "newLines": 1,
                        "lines": ["-let a = 1;", "+let a = 2;"]
                    }]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "w1",
                        "name": "Write",
                        "input": {
                            "file_path": "src/new.rs",
                            "content": "fn hello() {}\n"
                        }
                    }]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "w1",
                        "content": "ok"
                    }]
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, ndjson.as_bytes());

        let kind = protoagent_core::agent::AgentKind::Claude;
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::default();

        let render = |p: &TermScreen| {
            let _ = feed_pane(
                p,
                false,
                kind,
                &defaults,
                FeedLook {
                    font: 13.0,
                    width: 820.0,
                },
                &keymap,
                false,
            );
        };

        let before = diff::WORD_DIFF_CALLS.with(std::cell::Cell::get);
        render(&pane);
        assert_eq!(
            diff::WORD_DIFF_CALLS.with(std::cell::Cell::get),
            before,
            "collapsed tool cards must not invoke mark_word_diffs"
        );
        {
            let s = pane.shared.lock().unwrap();
            let f = s.feed.lock().unwrap();
            assert!(
                f.diffs.is_empty(),
                "collapsed tool cards must not populate FeedBuf::diffs"
            );
        }

        // Open both cards: each computes and caches its diff once.
        pane.toggled.insert("e1".into());
        pane.toggled.insert("w1".into());
        render(&pane);
        let after_open = diff::WORD_DIFF_CALLS.with(std::cell::Cell::get);
        assert_eq!(after_open - before, 2);
        {
            let s = pane.shared.lock().unwrap();
            let f = s.feed.lock().unwrap();
            assert_eq!(f.diffs.len(), 2);
        }

        // Second frame reuses cached PrecomputedDiff without running word diffing again.
        render(&pane);
        assert_eq!(diff::WORD_DIFF_CALLS.with(std::cell::Cell::get), after_open);
    }

    #[test]
    fn view_uses_cached_image_probe_without_restatting() {
        let dir =
            std::env::temp_dir().join(format!("protoagent-feed-img-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("preview.png");
        std::fs::write(&img_path, b"stub-image-bytes").unwrap();

        let pk = ProjectKey::local(dir.to_string_lossy().as_ref());
        let sk = pk.session("s-img");
        let pane = TermScreen::new(pk, sk);
        let ndjson = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "read-img-1",
                    "name": "Read",
                    "input": { "file_path": img_path.to_string_lossy() }
                }]
            }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, ndjson.as_bytes());

        let key = img_path.to_string_lossy().into_owned();
        let probed_before = {
            let s = pane.shared.lock().unwrap();
            let f = s.feed.lock().unwrap();
            f.image_probes.get(&key).is_some_and(Option::is_some)
        };
        assert!(probed_before, "ingest must cache Handle for existing image");

        // Remove the file from disk before rendering: view() must use the cached probe, not stat().
        std::fs::remove_file(&img_path).unwrap();
        let kind = protoagent_core::agent::AgentKind::Claude;
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::default();
        let _ = feed_pane(
            &pane,
            false,
            kind,
            &defaults,
            FeedLook {
                font: 13.0,
                width: 820.0,
            },
            &keymap,
            false,
        );

        let still_cached = {
            let s = pane.shared.lock().unwrap();
            let f = s.feed.lock().unwrap();
            f.image_probes.get(&key).is_some_and(Option::is_some)
        };
        assert!(
            still_cached,
            "view() must keep using cached image probe without re-statting"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lazy_isolates_card_list_from_composer_typing() {
        let pk = ProjectKey::local("/proj");
        let sk = pk.session("s-lazy");
        let mut pane = TermScreen::new(pk, sk);
        let ndjson = [
            serde_json::json!({
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": "Hello from **lazy** feed." }] }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "t1",
                        "name": "Bash",
                        "input": { "command": "echo hi" }
                    }]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "t1",
                        "content": "hi"
                    }]
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, ndjson.as_bytes());

        let kind = protoagent_core::agent::AgentKind::Claude;
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::default();

        let builds = || CARD_LIST_BUILDS.with(std::cell::Cell::get);

        let mut tree = iced::advanced::widget::Tree::empty();
        let mut frame = |p: &TermScreen| {
            let el = feed_pane(
                p,
                false,
                kind,
                &defaults,
                FeedLook {
                    font: 13.0,
                    width: 820.0,
                },
                &keymap,
                false,
            );
            tree.diff(el.as_widget());
        };

        let before = builds();
        frame(&pane);
        let after_mount = builds();
        assert_eq!(after_mount - before, 1, "initial mount builds cards once");
        let cached_state = Arc::clone(
            pane.card_state_cache
                .lock()
                .unwrap()
                .as_ref()
                .expect("card_state_cache populated"),
        );

        // Typing in the composer must not rebuild the card list or reallocate CardViewState.
        pane.set_draft("hello world");
        frame(&pane);
        pane.set_draft("hello world, still typing a longer prompt…");
        frame(&pane);
        assert_eq!(
            builds(),
            after_mount,
            "composer typing must not rebuild lazy feed card list"
        );
        assert!(
            Arc::ptr_eq(
                &cached_state,
                pane.card_state_cache.lock().unwrap().as_ref().unwrap()
            ),
            "composer typing must reuse cached Arc<CardViewState>"
        );

        // Toggling a tool card must invalidate both the cached Arc<CardViewState> and lazy list.
        pane.toggled.insert("t1".into());
        frame(&pane);
        assert_eq!(
            builds() - after_mount,
            1,
            "toggling a tool card must rebuild the feed card list"
        );
        assert!(
            !Arc::ptr_eq(
                &cached_state,
                pane.card_state_cache.lock().unwrap().as_ref().unwrap()
            ),
            "toggling a tool card must replace cached Arc<CardViewState>"
        );
    }

    #[test]
    fn lazy_rebuilds_once_when_draft_toggles_with_pending_permission() {
        let pk = ProjectKey::local("/proj");
        let sk = pk.session("s-lazy-perm");
        let mut pane = TermScreen::new(pk, sk);
        let ndjson = serde_json::json!({
            "type": "control_request",
            "request_id": "req-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "ls" }
            }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, ndjson.as_bytes());

        let kind = protoagent_core::agent::AgentKind::Claude;
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::default();
        let builds = || CARD_LIST_BUILDS.with(std::cell::Cell::get);

        let mut tree = iced::advanced::widget::Tree::empty();
        let mut frame = |p: &TermScreen| {
            let el = feed_pane(
                p,
                false,
                kind,
                &defaults,
                FeedLook {
                    font: 13.0,
                    width: 820.0,
                },
                &keymap,
                false,
            );
            tree.diff(el.as_widget());
        };

        let before = builds();
        frame(&pane);
        let after_mount = builds();
        assert_eq!(after_mount - before, 1);
        let cached_state = Arc::clone(
            pane.card_state_cache
                .lock()
                .unwrap()
                .as_ref()
                .expect("card_state_cache populated"),
        );

        // First non-whitespace char switches "Deny" -> "Deny, tell Claude" once
        // without reallocating Arc<CardViewState>.
        pane.set_draft("n");
        frame(&pane);
        let after_first = builds();
        assert_eq!(after_first - after_mount, 1);
        assert!(Arc::ptr_eq(
            &cached_state,
            pane.card_state_cache.lock().unwrap().as_ref().unwrap()
        ));

        // Further keystrokes keep `has_draft == true`, so the card list stays cached.
        pane.set_draft("no, please use another flag");
        frame(&pane);
        assert_eq!(builds(), after_first);
        assert!(Arc::ptr_eq(
            &cached_state,
            pane.card_state_cache.lock().unwrap().as_ref().unwrap()
        ));
    }

    #[test]
    fn lazy_isolates_settled_cards_from_streaming_tail() {
        let pk = ProjectKey::local("/proj");
        let sk = pk.session("s-lazy-tail");
        let mut pane = TermScreen::new(pk, sk);
        let settled = serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "Settled message." }] }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, settled.as_bytes());

        let kind = protoagent_core::agent::AgentKind::Claude;
        let defaults = ComposerDefaults::default();
        let keymap = crate::keys_table::Keymap::default();
        let builds = || CARD_LIST_BUILDS.with(std::cell::Cell::get);
        let partial_rev = |p: &TermScreen| {
            p.shared
                .lock()
                .unwrap()
                .feed
                .lock()
                .unwrap()
                .partial_md_rev()
        };

        let mut tree = iced::advanced::widget::Tree::empty();
        let mut frame = |p: &TermScreen| {
            let el = feed_pane(
                p,
                false,
                kind,
                &defaults,
                FeedLook {
                    font: 13.0,
                    width: 820.0,
                },
                &keymap,
                false,
            );
            tree.diff(el.as_widget());
        };

        let before = builds();
        frame(&pane);
        let after_mount = builds();
        assert_eq!(
            after_mount - before,
            1,
            "initial mount builds settled cards once"
        );

        let rev0 = partial_rev(&pane);
        // Streaming text deltas advance partial_md_rev without rebuilding settled cards.
        let delta1 = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": { "type": "text_delta", "text": "Streaming line 1\n" }
            }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, delta1.as_bytes());
        frame(&pane);
        let rev1 = partial_rev(&pane);
        assert!(rev1 > rev0, "first streaming delta updates partial_md_rev");
        assert_eq!(
            builds(),
            after_mount,
            "streaming partial_md must not rebuild settled cards"
        );

        let delta2 = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": { "type": "text_delta", "text": "Streaming line 2\n" }
            }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, delta2.as_bytes());
        frame(&pane);
        let rev2 = partial_rev(&pane);
        assert!(rev2 > rev1, "second streaming delta updates partial_md_rev");
        assert_eq!(
            builds(),
            after_mount,
            "repeated partial_md updates must not rebuild settled cards"
        );

        // Live thinking phase updates and queued user bubbles stay in the tail too.
        let thinking = serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": { "type": "thinking_delta", "thinking": "considering options" }
            }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, thinking.as_bytes());
        frame(&pane);
        assert_eq!(
            builds(),
            after_mount,
            "live phase updates must not rebuild settled cards"
        );

        pane.queued.push(crate::workspace::QueuedMessage {
            id: 1,
            text: "follow-up".into(),
            at: 1,
        });
        frame(&pane);
        assert_eq!(
            builds(),
            after_mount,
            "queued tail bubbles must not rebuild settled cards"
        );

        // Committing a new settled item invalidates the lazy settled card list once.
        let settled2 = serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "Streaming line 1\nStreaming line 2" }] }
        })
        .to_string()
            + "\n";
        protoagent_ui_lib::termw::feed_chunks(&pane.shared, settled2.as_bytes());
        frame(&pane);
        assert_eq!(
            builds() - after_mount,
            1,
            "new settled item must rebuild settled cards once"
        );
    }

    #[test]
    fn agy_streaming_delta_does_not_bump_items_rev() {
        let mut buf = protoagent_ui_lib::termw::FeedBuf::default();
        buf.set_kind(protoagent_core::agent::AgentKind::Agy);
        let init_rev = buf.items_rev();
        let delta = serde_json::json!({
            "event": "step_update",
            "type": "step_update",
            "step_update": {
                "step_type": "agent_response",
                "state": "STREAMING",
                "text_delta": "Hello "
            }
        })
        .to_string()
            + "\n";
        buf.push(delta.as_bytes());
        assert_eq!(
            buf.items_rev(),
            init_rev,
            "Agy streaming delta must not bump items_rev"
        );
        let completed_state = "done".to_ascii_uppercase();
        let completed = serde_json::json!({
            "event": "step_update",
            "type": "step_update",
            "step_update": {
                "step_type": "agent_response",
                "state": completed_state,
                "text_delta": "world"
            }
        })
        .to_string()
            + "\n";
        buf.push(completed.as_bytes());
        assert!(
            buf.items_rev() > init_rev,
            "Agy completed response must bump items_rev"
        );
    }
}
