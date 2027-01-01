//! Window terminals: groups (`pane_grid`), each with its own tabs like editor groups in VS Code.
//! A session is open in at most one pane; closing a pane
//! only detaches: the agent keeps running in the daemon.

use crate::persist::{SavedNode, SavedTab};
use crate::{Conn, NodeId, ProjectKey, SessionKey};
use iced::widget::pane_grid::{self, Axis, Configuration, Pane};
use protoagent_ui_lib::termw::TermShared;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

mod ops;
mod persist;

pub struct TermScreen {
    pub project: ProjectKey,
    pub session: SessionKey,
    pub shared: Arc<Mutex<TermShared>>,
    pub conn: Conn,
    /// last error from attempting to resume this session (cleared by `TermMsg::ResumeErr(_, None)`)
    pub resume_err: Option<String>,
    /// the next message of a headless session's feed, as typed (kept in sync with `draft_editor`)
    pub draft: String,
    /// multiline composer content for a headless session's feed
    pub draft_editor: iced::widget::text_editor::Content,
    /// permission questions answered from this pane, by request id
    pub answered: std::collections::HashSet<String>,
    /// tool calls and thinking blocks opened or closed by hand in the feed, by id
    pub toggled: std::collections::HashSet<String>,
    /// the models the headless agent offers (its `initialize` reply), asked when the picker
    /// first opens
    pub models: Vec<ModelOpt>,
    /// slash commands reported by `initialize`, with descriptions and argument hints
    pub commands: Vec<SlashCmd>,
    /// cached project-relative file paths for `@file` mentions in the feed composer
    pub files: Vec<String>,
    /// whether project files have already been requested for `@` completion
    pub files_loaded: bool,
    /// selected row index in the active `/` or `@` completion popup
    pub complete_idx: usize,
    /// completion query dismissed with Escape (stays hidden until the query changes)
    pub complete_dismissed: Option<String>,
    /// whether `initialize` has already been requested for this headless pane
    pub init_requested: bool,
    /// whether the active model catalog advertises `auto` permission mode
    pub supports_auto_mode: bool,
    /// previously sent prompts in this pane, for `↑`/`↓` recall in the composer
    pub history: Vec<String>,
    /// current cursor into `history` (`None` = typing a fresh draft)
    pub history_idx: Option<usize>,
    /// files and images attached to the next headless message
    pub attachments: Vec<AttachedFile>,
    /// in-flight copy/upload operations shown as pending chips in the composer
    pub uploading: Vec<PendingUpload>,
    /// diff cards toggled to side-by-side Split view, by tool use id
    pub split_diffs: std::collections::HashSet<String>,
    /// active mouse text selection range in a headless feed (content coordinates inside `scrollable`)
    pub feed_selection: Option<crate::views::feed::selectable::SelectionRange>,
    /// visual scroll position of the headless feed (`0.0` = top/oldest, `1.0` = bottom/newest)
    pub feed_scroll_ratio: f32,
    /// the model, permission mode, and effort level set from this pane
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    /// Sub-model overrides (e.g. planner / worker for composite models) set from this pane
    pub sub_models: HashMap<SubModelRole, String>,
    /// messages sent from this pane the agent has not taken yet
    pub queued: Vec<QueuedMessage>,
    /// monotonic id counter for `queued` entries so dismiss clicks are idempotent
    pub next_queued_id: u64,
    /// a file tool's proposed text edited before Allow, by request id
    pub editing: HashMap<String, iced::widget::text_editor::Content>,
    /// "undo file changes from here": the user message's uuid and, once the CLI's dry run
    /// answers, what it would restore
    pub rewind: Option<(String, Option<serde_json::Value>)>,
    /// Stop was pressed and the daemon has not answered yet: a second press sends nothing
    pub stopping: bool,
    /// subagent tool use ids whose `stop_task` control request is in flight
    pub stopping_tasks: std::collections::HashSet<String>,
    /// live MCP server statuses refreshed via `mcp_status`
    pub mcp_servers: Vec<protoagent_core::feed::McpServer>,
    /// whether the MCP status popover above the composer is open
    pub mcp_open: bool,
    /// Cached composer model/effort defaults derived from `(agent, args, catalog_gen)`.
    pub(crate) composer_defaults_cache: Mutex<Option<CachedComposerDefaults>>,
    /// Cached `Arc<CardViewState>` validated in-place without allocating so composer typing
    /// clones one `Arc` instead of copying card state sets/maps every frame.
    pub(crate) card_state_cache: Mutex<Option<Arc<crate::views::feed::CardViewState>>>,
    /// AskUserQuestion options picked so far: request id -> question text -> labels
    pub picks: HashMap<String, HashMap<String, Vec<String>>>,
    /// Spilled tool output blobs fetched lazily via `Request::BlobGet` (`sha256 -> slice state`).
    pub expanded_blobs: HashMap<String, ExpandedBlob>,
    /// Image attachments uploaded via `Request::BlobPut`, ready for the next `SessionPrompt`.
    pub uploaded_blobs: Vec<protoagent_protocol::BlobRef>,
    /// Per-request text drafts for pending ACP `Item::Elicitation` prompts.
    pub elicitation_drafts: HashMap<String, String>,
    /// True while an ACP `SessionPrompt` (including any inline image `BlobPut` uploads) is in flight.
    pub prompt_in_flight: bool,
    /// Outbound ACP prompt currently in flight (restored into the composer if send/upload fails).
    pub in_flight_prompt: Option<PendingPrompt>,
    /// Pending ACP prompts serialized behind `prompt_in_flight` so text cannot overtake uploads.
    pub pending_prompts: std::collections::VecDeque<PendingPrompt>,
}

/// Serialized outbound ACP prompt waiting behind an in-flight upload/send.
#[derive(Debug, Clone)]
pub struct PendingPrompt {
    pub text: String,
    pub draft: String,
    pub attachments: Vec<AttachedFile>,
    pub inline_imgs: Vec<(String, String)>,
    pub uploaded: Vec<protoagent_protocol::BlobRef>,
    pub legacy_fallback: Option<String>,
    pub queued_id: u64,
}

/// Paginated text accumulator for a lazily fetched `BlobRef` (`Request::BlobGet`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExpandedBlob {
    pub text: String,
    pub next_offset: u64,
    pub total_bytes: u64,
    pub eof: bool,
    /// Offset of the currently in-flight `BlobGet` request (prevents duplicate double-click fetches).
    pub pending_offset: Option<u64>,
    /// Trailing incomplete UTF-8 bytes (0..3 bytes) buffered across slice boundaries.
    pub utf8_tail: Vec<u8>,
}

/// A user message sent from a headless feed pane that has not been echoed yet.
#[derive(Debug, Clone)]
pub struct QueuedMessage {
    pub id: u64,
    pub text: String,
    pub at: usize,
}

/// Cached [`crate::views::feed::ComposerDefaults`] for a pane so `view()` avoids rebuilding
/// model × effort options on every frame.
pub(crate) struct CachedComposerDefaults {
    pub kind: protoagent_core::agent::AgentKind,
    pub agent: String,
    pub args: Vec<String>,
    pub catalog_gen: u64,
    pub defaults: Arc<crate::views::feed::ComposerDefaults>,
}

/// A sub-role exposed by a composite model (e.g. Orchestrator planner and worker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubModelRole {
    Planner,
    Executor,
}

impl SubModelRole {
    /// Short toolbar label for this sub-role picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planner => "plan",
            Self::Executor => "worker",
        }
    }
}

/// A model of the feed's picker: the CLI's alias (`value`), what it resolves to, its name,
/// supported reasoning effort levels (e.g. `low`, `medium`, `high`, `max`), and any sub-roles
/// exposed when selected.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelOpt {
    pub value: String,
    pub resolved: String,
    pub label: String,
    pub effort_levels: Vec<String>,
    pub sub_roles: &'static [SubModelRole],
}

impl std::fmt::Display for ModelOpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// A slash command offered in the headless feed's `/` completion menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCmd {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
}

/// Payload of a file or image attached to the headless composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentPayload {
    /// Base64-encoded image bytes sent inline as a multimodal content block (e.g. Claude).
    Inline { media_type: String, base64: String },
    /// Path to an owned copy saved/uploaded in the session node's private paste directory
    /// (for agents whose `stream-json` stdin only accepts text blocks, e.g. `agy`, or image
    /// formats outside Anthropic's inline media types).
    NodePath(String),
}

/// A file or image attached to the headless composer, copied immediately so the source can be
/// deleted right away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedFile {
    pub label: String,
    pub payload: AttachmentPayload,
    pub size_bytes: u64,
    pub is_image: bool,
}

/// An in-flight copy/upload shown in the composer until [`AttachedFile`] is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpload {
    pub id: u64,
    pub label: String,
    pub is_image: bool,
}

impl TermScreen {
    pub fn new(project: ProjectKey, session: SessionKey) -> Self {
        let shared = Arc::new(Mutex::new(TermShared::new(80, 24)));
        shared
            .lock()
            .unwrap()
            .feed
            .lock()
            .unwrap()
            .set_image_context(project.path.clone(), session.node.is_local());
        Self {
            project,
            session,
            shared,
            conn: Conn::Connecting,
            resume_err: None,
            draft: String::new(),
            draft_editor: iced::widget::text_editor::Content::new(),
            answered: Default::default(),
            toggled: Default::default(),
            models: Vec::new(),
            commands: Vec::new(),
            files: Vec::new(),
            files_loaded: false,
            complete_idx: 0,
            complete_dismissed: None,
            init_requested: false,
            supports_auto_mode: false,
            history: Vec::new(),
            history_idx: None,
            attachments: Vec::new(),
            uploading: Vec::new(),
            split_diffs: Default::default(),
            feed_selection: None,
            feed_scroll_ratio: 1.0,
            model: None,
            mode: None,
            effort: None,
            sub_models: HashMap::new(),
            queued: Vec::new(),
            next_queued_id: 0,
            editing: HashMap::new(),
            rewind: None,
            stopping: false,
            stopping_tasks: Default::default(),
            mcp_servers: Vec::new(),
            mcp_open: false,
            composer_defaults_cache: Mutex::new(None),
            card_state_cache: Mutex::new(None),
            picks: HashMap::new(),
            expanded_blobs: HashMap::new(),
            uploaded_blobs: Vec::new(),
            elicitation_drafts: HashMap::new(),
            prompt_in_flight: false,
            in_flight_prompt: None,
            pending_prompts: std::collections::VecDeque::new(),
        }
    }

    /// Replace the composer draft in both the editor buffer and the plain mirror.
    pub fn set_draft(&mut self, text: &str) {
        self.draft = text.to_string();
        self.draft_editor = iced::widget::text_editor::Content::with_text(text);
        // Move cursor to the end of the inserted text.
        self.draft_editor
            .perform(iced::widget::text_editor::Action::Move(
                iced::widget::text_editor::Motion::DocumentEnd,
            ));
    }

    /// Take the composer draft text and clear the editor.
    pub fn take_draft(&mut self) -> String {
        let editor_text = self.draft_editor.text();
        let text = if editor_text.trim().is_empty() && !self.draft.trim().is_empty() {
            std::mem::take(&mut self.draft)
        } else {
            self.draft.clear();
            editor_text
        };
        self.draft_editor = iced::widget::text_editor::Content::new();
        self.complete_idx = 0;
        self.complete_dismissed = None;
        text
    }
}

/// An editor group: a pane of the grid with its own tabs, one session each (VS Code's).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// the keys in `Workspace::terms`, in tab order
    pub tabs: Vec<SessionKey>,
    pub active: usize,
    /// the preview tab (VS Code's): the next rail click replaces it; pinned on any other open
    pub preview: Option<SessionKey>,
    /// most-recently-used tab keys, oldest -> newest
    pub history: Vec<SessionKey>,
}

impl Group {
    pub fn new(session: SessionKey) -> Self {
        let history = vec![session.clone()];
        Group {
            tabs: vec![session],
            active: 0,
            preview: None,
            history,
        }
    }

    /// Record the currently active tab as the most recently used.
    pub(super) fn record_active(&mut self) {
        if let Some(key) = self.tabs.get(self.active).cloned() {
            self.history.retain(|k| k != &key);
            self.history.push(key);
        }
    }

    /// The session the group shows.
    pub fn key(&self) -> Option<&SessionKey> {
        self.tabs.get(self.active)
    }
}

/// Where a session lands on a group (VS Code's drop zones): a tab of it, or a new group on
/// one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Center,
    /// a tab of the group, before its `n`th tab (`tabs.len()`: last)
    Tab(usize),
    Left,
    Right,
    Top,
    Bottom,
}

impl Zone {
    /// The side a split of `axis` puts the new group on (Open to the right / below).
    pub fn beside(axis: Axis) -> Self {
        match axis {
            Axis::Vertical => Zone::Right,
            Axis::Horizontal => Zone::Bottom,
        }
    }

    /// The grid's region of an edge; None for `Center`.
    fn region(self) -> Option<pane_grid::Region> {
        use pane_grid::{Edge, Region};
        Some(Region::Edge(match self {
            Zone::Center | Zone::Tab(_) => return None,
            Zone::Left => Edge::Left,
            Zone::Right => Edge::Right,
            Zone::Top => Edge::Top,
            Zone::Bottom => Edge::Bottom,
        }))
    }
}

/// A window's groups: a pane_grid of them and the focused one.
pub struct Groups {
    pub grid: pane_grid::State<Group>,
    pub focus: Pane,
}

/// A window the groups live in: the main one, or an OS window a group was moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Win {
    #[default]
    Main,
    Os(iced::window::Id),
}

/// A group's address: pane ids are unique only within one window's grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct At {
    pub win: Win,
    pub pane: Pane,
}

impl At {
    pub fn main(pane: Pane) -> Self {
        At {
            win: Win::Main,
            pane,
        }
    }
}

#[derive(Default)]
pub struct Workspace {
    pub terms: HashMap<SessionKey, TermScreen>,
    /// each window's groups; a window without a session has none
    pub areas: std::collections::BTreeMap<Win, Groups>,
    /// the window whose focused group has the keys
    pub win: Win,
}

impl Workspace {
    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// A window's groups.
    pub fn area(&self, win: Win) -> Option<&Groups> {
        self.areas.get(&win)
    }

    fn area_mut(&mut self, win: Win) -> Option<&mut Groups> {
        self.areas.get_mut(&win)
    }

    /// A group by its address.
    pub fn get(&self, at: At) -> Option<&Group> {
        self.area(at.win)?.grid.get(at.pane)
    }

    fn get_mut(&mut self, at: At) -> Option<&mut Group> {
        self.area_mut(at.win)?.grid.get_mut(at.pane)
    }

    /// The focused group's address.
    pub fn focus_at(&self) -> Option<At> {
        let g = self.area(self.win)?;
        Some(At {
            win: self.win,
            pane: g.focus,
        })
    }

    /// The focused group.
    pub fn group(&self) -> Option<&Group> {
        self.get(self.focus_at()?)
    }

    /// The session of the focused group's active tab.
    pub fn focused_key(&self) -> Option<&SessionKey> {
        self.group()?.key()
    }

    pub fn focused(&self) -> Option<&TermScreen> {
        self.terms.get(self.focused_key()?)
    }

    pub fn focused_mut(&mut self) -> Option<&mut TermScreen> {
        let key = self.focused_key()?.clone();
        self.terms.get_mut(&key)
    }

    /// Where a session is open: (group, tab index), in any window.
    pub fn locate(&self, session: &SessionKey) -> Option<(At, usize)> {
        self.areas.iter().find_map(|(win, g)| {
            g.grid.iter().find_map(|(p, grp)| {
                (grp.tabs.iter()).position(|k| k == session).map(|i| {
                    (
                        At {
                            win: *win,
                            pane: *p,
                        },
                        i,
                    )
                })
            })
        })
    }

    /// The focused window's groups in reading order: left to right, top to bottom.
    pub fn panes(&self) -> Vec<At> {
        self.panes_in(self.win)
    }

    /// Every window's groups: the main window's in reading order, then each other window's.
    pub fn all_panes(&self) -> Vec<At> {
        (self.areas.keys())
            .flat_map(|w| self.panes_in(*w))
            .collect()
    }

    /// A window's groups in reading order.
    pub fn panes_in(&self, win: Win) -> Vec<At> {
        fn walk(n: &pane_grid::Node, win: Win, out: &mut Vec<At>) {
            match n {
                pane_grid::Node::Pane(p) => out.push(At { win, pane: *p }),
                pane_grid::Node::Split { a, b, .. } => {
                    walk(a, win, out);
                    walk(b, win, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(g) = self.area(win) {
            walk(g.grid.layout(), win, &mut out);
        }
        out
    }

    /// The sessions on screen: every group's active tab, in every window.
    pub fn shown(&self) -> impl Iterator<Item = &SessionKey> {
        self.shown_with_main(true)
    }

    /// The sessions actually visible on screen: `Win::Main`'s active tabs only when
    /// `main_is_terminal` is true, plus every auxiliary `Win::Os(_)` window's active tabs
    /// unconditionally (auxiliary windows always render their pane grid).
    pub fn shown_with_main(&self, main_is_terminal: bool) -> impl Iterator<Item = &SessionKey> {
        self.areas
            .iter()
            .filter(move |(win, _)| main_is_terminal || **win != Win::Main)
            .flat_map(|(_, g)| g.grid.iter())
            .filter_map(|(_, grp)| grp.key())
    }
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
