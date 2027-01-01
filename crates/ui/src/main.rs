//! protoagent UI (iced): dashboard + embedded terminal.
//! Look: docs/ui/mockup/b4.html, rules: docs/ui/SYSTEM.md.
//! IO runs only in `Task::perform` / worker threads; update/view never block.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod app;
mod arrange;
mod daemon;
mod data;
mod fleet;
mod ids;
/// The UI is on a Mac: its key preset and glyphs, the Option setting. Tests render the Linux UI
/// on every OS, so snapshots do not depend on the machine.
const MAC: bool = cfg!(target_os = "macos") && !cfg!(test);

mod keys_table;
mod modal;
mod notify;
mod palette;
mod persist;
mod shell_env;
mod strip;
mod termworker;
mod views;
mod w;
mod workspace;

use app::{
    DaemonMsg, DragMsg, FilesMsg, FleetMsg, LayoutMsg, ModalMsg, NavMsg, PaletteMsg, PaneMsg,
    PrMsg, PrViewerMsg, RoleMsg, RunMsg, SessionMsg, TermMsg, ViewMsg, WindowMsg,
};
use daemon::Daemon;
use data::{HomeData, ProjectState};
use iced::widget::pane_grid;
use iced::{keyboard, Element, Subscription, Task};
pub use ids::{NodeId, PrKey, ProjectKey, SessionKey};
use persist::{PrefMsg, SavedScreen, UiState};
use protoagent_core::profiles;
use protoagent_core::store::{project_exists, Assignment};
use protoagent_ui_lib::termw::input::{key_to_input, paste_bytes};
use protoagent_ui_lib::termw::{self, TermWidgetMsg};
use protoagent_ui_lib::theme;
use std::collections::{BTreeMap, HashMap};
use termworker::{debug, term_cmd, Conn, TermCmd};
use views::QueueMsg;
pub use workspace::{TermScreen, Workspace};

// ═══ model ═══

#[derive(Default, Clone, Debug, PartialEq)]
pub enum Screen {
    #[default]
    Home,
    Project(ProjectKey),
    /// tabs and panes live in `App::ws`
    Terminal,
    /// pull requests of a session
    Prs(ProjectKey, SessionKey),
    /// a machine of the fleet: its gauges, facts and sessions
    Node(NodeId),
    /// a pipeline run of a project, by run id
    Run(ProjectKey, String),
}

/// Sections of the settings screen. A new one: a variant here, then its label and body in
/// `views/settings.rs` (the compiler points at both matches).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPage {
    #[default]
    General,
    Appearance,
    Terminal,
    Editor,
    Shortcuts,
    About,
}

/// What the inspector's Activity tab has for a session.
#[derive(Debug, Clone, PartialEq)]
pub enum ActivityFeed {
    Turns(Box<protoagent_core::activity::Activity>),
    /// the node's daemon predates the `activity` request
    OldDaemon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Artifacts,
    Resources,
    Activity,
}

/// Project screen tabs (B4)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTab {
    #[default]
    Sessions,
    Roles,
    Pipelines,
    Config,
}

/// Sub-tab filter inside the project `Sessions` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionFilter {
    #[default]
    All,
    Active,
    History,
}

/// Node screen tabs: live overview or client-first agent configs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeTab {
    #[default]
    Overview,
    Agents,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub time: String,
    pub text: String,
    /// the session it is about (None: an event of the window)
    pub session: Option<SessionKey>,
}

// ═══ messages ═══

// messages live for a single update — variant size does not matter
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Msg {
    /// a message with nothing to do (a task's ignored result, an inert widget)
    Noop,
    /// background `ui.json` write completed (`App::save_ui`)
    UiSaved,
    /// background operation result: Ok(event) / Err(error), tied to an assignment
    Done(Result<String, String>, Option<SessionKey>),
    /// (unmodified key for hotkeys, key with Shift/layout for input, modifiers)
    /// key, key with Shift applied, modifiers, the US-layout key for a non-Latin press
    KeyInput(
        keyboard::Key,
        keyboard::Key,
        keyboard::Modifiers,
        Option<keyboard::Key>,
    ),
    /// a node's answer to `github`, handled by `App::handle_gh`; Err = no daemon
    GhNode(NodeId, Box<Result<protoagent_core::github::View, String>>),
    /// a site icon fetched or read from its cache, `App::handle_favicon`
    Favicon(String, Option<app::favicon::Icon>),
    /// a GitHub user avatar fetched or read from its cache, `App::handle_avatar`
    Avatar(String, Option<iced::widget::image::Handle>),
    /// a node's answer to `linear`, handled by `App::handle_linear`; Err = no daemon
    LinearNode(NodeId, Box<Result<protoagent_core::linear::View, String>>),
    /// the tick, the session watch, daemon start/restart, handled by `App::handle_daemon`
    Daemon(DaemonMsg),
    /// home and projects: open, load, init, pick a folder; handled by `App::handle_nav`
    Nav(NavMsg),
    /// session lifecycle and the rail tree, handled by `App::handle_sessions`
    Session(SessionMsg),
    /// inspector, launch options, row menu, focus, modifiers; handled by `App::handle_view`
    View(ViewMsg),
    /// side panels and their widths, handled by `App::handle_layout`
    Layout(LayoutMsg),
    /// file browser dock, listing, clipboard and drag-to-session, handled by `App::handle_files`
    Files(FilesMsg),
    /// rail drag-and-drop, handled by `App::handle_drag`
    Drag(DragMsg),
    /// terminal output, widget events and input, handled by `App::handle_term`
    Term(TermMsg),
    /// terminal tabs and panes, handled by `App::handle_panes`
    Pane(PaneMsg),
    /// the command palette, handled by `App::handle_palette`
    Palette(PaletteMsg),
    /// modal dialogs and the settings screen, handled by `App::handle_modal`
    Modal(ModalMsg),
    /// clipboard, URLs, screenshots, restarting the UI; handled by `App::handle_window`
    Window(WindowMsg),
    /// a settings change, handled by `Prefs::update`
    Pref(PrefMsg),
    /// the PR screen and its actions, handled by `App::handle_prs`
    Pr(PrMsg),
    /// the built-in PR Viewer workspace tabs, handled by `App::handle_pr_viewer`
    PrViewer(PrViewerMsg),
    /// the Roles tab and the role editor, handled by `App::handle_roles`
    Role(RoleMsg),
    /// the Config tab (instructions, skill bundles, hooks, MCP, integrations), `App::handle_config`
    Config(app::ConfigMsg),
    /// the run screen and the Pipelines tab, handled by `App::handle_runs`
    Run(RunMsg),
    /// the queue and peek overlay, handled by `App::handle_queue`
    Queue(QueueMsg),
    /// nodes, their screen and dialogs, handled by `App::handle_fleet`
    Fleet(FleetMsg),
    /// the key editor of Settings, handled by `App::handle_keys`
    Keys(app::KeysMsg),
}

// ═══ application ═══

/// What floats over the shell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Overlay {
    #[default]
    Closed,
    Queue,
    Peek(SessionKey),
    /// a pipeline run's card: its gate or pause, answered without leaving the screen
    Run(ProjectKey, String),
}

/// An item of the attention set (`views::rail::needs_me`): a session, or a run of a project.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NeedKey {
    Session(SessionKey),
    Run(ProjectKey, String),
}

/// State of the background self-update check and apply flow.
#[derive(Debug, Clone, Default)]
pub struct UpdateState {
    pub available: Option<protoagent_core::update::ReleaseInfo>,
    pub busy: bool,
    pub note: Option<String>,
}

pub struct App {
    pub screen: Screen,
    pub update: UpdateState,
    /// what each node's daemon provides (`app/daemon.rs`): the local node, then the remote
    /// nodes of `nodes.json` (`App::fleet_tick`)
    pub nodes: BTreeMap<NodeId, app::NodeView>,
    /// the remote nodes' tunnels and facts, the fleet dialogs and toast (`app/fleet.rs`)
    pub fl: app::FleetUi,
    /// loaded projects by canonical path
    pub states: HashMap<ProjectKey, ProjectState>,
    pub(crate) states_lru: std::collections::VecDeque<ProjectKey>,
    /// PR screen: search, side, cursor
    pub prs: app::PrsUi,
    /// built-in PR Viewer workspace tabs, keyed by PR
    pub pr_viewer: app::PrViewerUi,
    /// open terminals: tabs × panes
    pub ws: Workspace,
    /// next opened terminal splits beside the active pane
    pending_split: Option<pane_grid::Axis>,
    /// a tab dragged over the groups
    pub tab_drag: app::TabDrag,
    /// the tab strips' wheel state, by group (`strip::Strips`)
    pub strips: strip::Strips<workspace::At>,
    /// the OS windows: the main one and those groups were moved to
    pub os: app::OsWindows,
    /// per-window UI scale overrides (absent = `prefs.scale`)
    pub window_scales: HashMap<workspace::Win, f64>,
    /// per-session headless feed font size overrides (absent = `prefs.feed_font`)
    pub tab_feed_fonts: HashMap<SessionKey, f32>,
    /// per-PR-viewer-tab content zoom overrides (absent = `1.0`)
    pub tab_pr_zooms: HashMap<PrKey, f32>,
    pub status_msg: String,
    pub events: Vec<Event>,
    /// the user's settings (Settings tab, `ui.json` → keys); saved as is
    pub prefs: persist::Prefs,
    /// side panels, their widths, the window width
    pub layout: app::Layout,
    /// file browser state, cache, thumbnails and drag-to-session
    pub files: app::FilesUi,
    /// keyboard: the key table, rebinding in Settings, modifiers held (`app::KeysUi`)
    pub keys: app::KeysUi,
    /// notifications are skipped for the session watched in a focused window
    pub window_focused: bool,
    /// `DaemonMsg::Tick`s so far: the safety reload runs every `SAFETY_TICKS`-th
    pub ticks: u32,
    pub insp: app::InspectorUi,
    /// transcript turns by session, for the inspector's Activity tab
    pub activity: HashMap<SessionKey, ActivityFeed>,
    pub(crate) activity_lru: std::collections::VecDeque<SessionKey>,
    /// site icons of link artifacts by host; None = the site has none (`app/favicon.rs`)
    pub favicons: HashMap<String, Option<app::favicon::Icon>>,
    pub(crate) favicons_lru: std::collections::VecDeque<String>,
    /// GitHub user avatars by normalized login; None = loading or missing (`app/favicon.rs`)
    pub avatars: HashMap<String, Option<iced::widget::image::Handle>>,
    pub(crate) avatars_lru: std::collections::VecDeque<String>,
    /// the queue / peek overlay, its filter and the peek's reply and screen
    pub queue: views::QueueUi,
    pub palette: palette::Palette,
    pub modal: Option<modal::Kind>,
    pub fields: modal::Fields,
    /// Roles tab search, role editor prompt, roles being started
    pub roles: app::RolesUi,
    /// Per-project Config tab state (section, scope toggle, expanded skills, forms)
    pub configs: HashMap<ProjectKey, app::ConfigUi>,
    /// the run screen's picked step and tail, the Pipelines tab's pipeline and task
    pub runs: app::RunsUi,
    /// the agent and options the next session starts with
    pub launch: app::LaunchUi,
    pub rail: app::RailUi,
    /// the header's halt popover is open
    pub halt_menu: bool,
    /// Active section tab per project (defaults to `ProjectTab::Sessions`).
    pub project_tabs: HashMap<ProjectKey, ProjectTab>,
    pub session_filter: SessionFilter,
    /// active section of the `:settings` workspace tab
    pub settings_page: SettingsPage,
    /// screen to return to when closing `:settings` (if opened from outside `Terminal`)
    pub settings_return: Option<Screen>,
    /// the session in the inspector outside the terminal screen
    pub selected: Option<(ProjectKey, SessionKey)>,
    /// screen from ui.json, opened once the daemon is ready
    restore: Option<UiState>,
    saved: UiState,
    save_in_flight: bool,
    pending_save: Option<UiState>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            screen: Screen::Home,
            update: UpdateState::default(),
            nodes: BTreeMap::from([(NodeId::local(), app::NodeView::default())]),
            fl: app::FleetUi::default(),
            states: HashMap::new(),
            states_lru: std::collections::VecDeque::new(),
            ws: Workspace::default(),
            pending_split: None,
            tab_drag: Default::default(),
            strips: Default::default(),
            os: Default::default(),
            window_scales: HashMap::new(),
            tab_feed_fonts: HashMap::new(),
            tab_pr_zooms: HashMap::new(),
            status_msg: String::new(),
            events: vec![],
            prefs: persist::Prefs::default(),
            layout: app::Layout::default(),
            files: app::FilesUi::default(),
            keys: app::KeysUi::default(),
            window_focused: true,
            ticks: 0,
            insp: app::InspectorUi::default(),
            activity: HashMap::new(),
            activity_lru: std::collections::VecDeque::new(),
            favicons: HashMap::new(),
            favicons_lru: std::collections::VecDeque::new(),
            avatars: HashMap::new(),
            avatars_lru: std::collections::VecDeque::new(),
            prs: app::PrsUi::default(),
            pr_viewer: app::PrViewerUi::default(),
            queue: views::QueueUi::default(),
            palette: palette::Palette::default(),
            modal: None,
            fields: modal::Fields::default(),
            roles: app::RolesUi::default(),
            configs: HashMap::new(),
            runs: app::RunsUi::default(),
            launch: app::LaunchUi::default(),
            rail: app::RailUi::default(),
            halt_menu: false,
            project_tabs: HashMap::new(),
            session_filter: SessionFilter::default(),
            settings_page: SettingsPage::default(),
            settings_return: None,
            selected: None,
            restore: None,
            saved: UiState::default(),
            save_in_flight: false,
            pending_save: None,
        }
    }
}

fn hms() -> String {
    let (h, m, s) = data::local_hms(data::now_secs());
    format!("{h:02}:{m:02}:{s:02}")
}

fn perform<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    map: impl FnOnce(T) -> Msg + Send + 'static,
) -> Task<Msg> {
    // map is FnOnce (captures id, etc.), so call it inside the future
    Task::perform(
        async move { map(tokio::task::spawn_blocking(f).await.expect("blocking task")) },
        |m| m,
    )
}

fn done(r: anyhow::Result<String>, session: Option<SessionKey>) -> Msg {
    Msg::Done(r.map_err(|e| format!("{e:#}")), session)
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let mut app = App::from_ui(persist::load_ui_state());
        let (d1, d2) = (Daemon::local(), Daemon::local());
        // the nodes of nodes.json and their tunnels from the start, not from the first tick
        let fleet = app.fleet_tick();
        let mut tasks = vec![
            fleet,
            perform(
                move || daemon::bring_up_daemon(&d1),
                |r| Msg::Daemon(DaemonMsg::Ready(r)),
            ),
            perform(
                move || data::load_home(&d2, &[]),
                |h| Msg::Daemon(DaemonMsg::HomeLoaded(NodeId::local(), h)),
            ),
        ];
        if !cfg!(test) && std::env::var("PROTOAGENT_UI_SHOT").is_err() {
            tasks.push(perform(
                || {
                    protoagent_core::update::check_latest_cached(
                        protoagent_protocol::VERSION,
                        false,
                    )
                    .map_err(|e| format!("{e:#}"))
                },
                |r| Msg::Window(WindowMsg::UpdateChecked(r, false)),
            ));
        }
        if let Ok(path) = std::env::var("PROTOAGENT_UI_SHOT") {
            let delay = std::env::var("PROTOAGENT_UI_SHOT_DELAY")
                .ok()
                .and_then(|d| d.parse().ok())
                .unwrap_or(3000u64);
            let _ = path;
            tasks.push(Task::perform(
                async move { tokio::time::sleep(std::time::Duration::from_millis(delay)).await },
                |_| Msg::Window(WindowMsg::ShotNow),
            ));
        }
        tasks.push(App::open_main());
        (app, Task::batch(tasks))
    }

    pub fn push_event(&mut self, text: &str, session: Option<SessionKey>) {
        let time = hms();
        self.status_msg = text.to_string();
        self.events.push(Event {
            time,
            text: text.to_string(),
            session,
        });
        if self.events.len() > 200 {
            self.events.remove(0);
        }
    }

    /// Project of the current screen (for a terminal, its project).
    pub fn current_project(&self) -> Option<ProjectKey> {
        match &self.screen {
            Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _) => Some(p.clone()),
            Screen::Terminal => self
                .ws
                .focused()
                .map(|t| t.project.clone())
                .or_else(|| self.ws.focused_key().and_then(SessionKey::config_project))
                .or_else(|| self.ws.focused_key().and_then(SessionKey::project_key))
                .or_else(|| {
                    self.ws
                        .focused_key()
                        .and_then(|k| k.run_key().map(|(p, _)| p))
                }),
            Screen::Home | Screen::Node(_) => None,
        }
    }

    /// Read-only Config tab state for `project` (never allocates when untouched).
    pub(crate) fn config_of(&self, project: &ProjectKey) -> &app::ConfigUi {
        static DEFAULT: std::sync::OnceLock<app::ConfigUi> = std::sync::OnceLock::new();
        self.configs
            .get(project)
            .unwrap_or_else(|| DEFAULT.get_or_init(app::ConfigUi::default))
    }

    /// Mutable Config tab state for `project`.
    pub(crate) fn config_of_mut(&mut self, project: &ProjectKey) -> &mut app::ConfigUi {
        self.configs.entry(project.clone()).or_default()
    }

    /// True when the `:settings` workspace tab is currently shown and focused.
    pub(crate) fn settings_focused(&self) -> bool {
        self.terminal_focused() && self.ws.focused_key().is_some_and(SessionKey::is_settings)
    }

    /// True when `:settings` is focused on the Keyboard shortcuts section.
    pub(crate) fn settings_shortcuts_active(&self) -> bool {
        self.settings_focused() && self.settings_page == SettingsPage::Shortcuts
    }

    /// Open or focus a non-terminal workspace tool tab (`:config:`, `:project:`, `:run:`).
    pub(crate) fn open_tool_tab(&mut self, project: &ProjectKey, key: &SessionKey) {
        if let Some((at, idx)) = self.ws.locate(key) {
            if matches!(at.win, crate::workspace::Win::Os(_)) {
                self.ws.activate(at, idx);
                return;
            }
        }
        self.ws.open(project, key, None);
        self.screen = Screen::Terminal;
    }

    /// Target for "New terminal": current project or General.
    pub fn new_terminal_msg(&self) -> Msg {
        Msg::Session(SessionMsg::NewAdhoc {
            project: self
                .current_project()
                .unwrap_or_else(|| ProjectKey::local(data::general_path())),
            agent: self.launch.agent.clone(),
        })
    }

    /// Session shown in the inspector: open terminal, else selected, else first in the project.
    pub fn inspected(&self) -> Option<(&ProjectState, &Assignment)> {
        let (project, session) = match (&self.screen, self.ws.focused(), &self.selected) {
            (Screen::Terminal, Some(t), _) => (t.project.clone(), Some(&t.session)),
            (_, _, Some((p, s))) => (p.clone(), Some(s)),
            _ => (self.current_project()?, None),
        };
        let p = self.states.get(&project)?;
        let a = match session {
            Some(s) => p.assignments.iter().find(|a| a.id == s.id)?,
            None => p.assignments.first()?,
        };
        Some((p, a))
    }

    /// The session's project and assignment, among the loaded projects of its node.
    /// A headless Claude session: its pane shows the feed, not a terminal.
    fn shows_feed(&self, s: &SessionKey) -> bool {
        // every agent with a headless mode has a feed dialect (`core::feed`)
        self.find(s)
            .is_some_and(|(p, a)| a.headless && p.resolved_kind(a).caps().headless)
    }

    /// Best-effort feed mode and resolved [`AgentKind`] for a session from loaded project state,
    /// live daemon session info, or home cards.
    fn known_feed_spec(&self, s: &SessionKey) -> Option<(bool, protoagent_core::agent::AgentKind)> {
        if let Some((p, a)) = self.find(s) {
            let kind = p.resolved_kind(a);
            return Some((a.headless && kind.caps().headless, kind));
        }
        let a = self
            .node(&s.node)
            .home
            .cards
            .iter()
            .flat_map(|c| &c.assignments)
            .find(|a| a.id == s.id)?;
        let kind = self
            .node(&s.node)
            .live
            .info_of(&s.id)
            .and_then(|i| i.agent_kind)
            .unwrap_or_else(|| protoagent_core::agent::AgentKind::from_name(&a.agent));
        if !a.headless {
            return Some((false, kind));
        }
        kind.caps().headless.then_some((true, kind))
    }

    /// Sets `TermShared::feed_view` and the feed parser's [`AgentKind`] for every open pane
    /// whose assignment is known so background tabs only parse their actual stream format
    /// (VT100 vs headless feed) with explicit dialect dispatch before first render.
    pub(crate) fn sync_feed_views(&self) {
        let scrollback = self.prefs.scrollback;
        for (key, t) in self
            .ws
            .terms
            .iter()
            .chain(self.runs.feed.iter().map(|t| (&t.session, t)))
        {
            if let Some((feed_on, kind)) = self.known_feed_spec(key) {
                let feed_buf = {
                    let mut s = t.shared.lock().unwrap();
                    s.set_scrollback(scrollback);
                    if s.feed_view != Some(feed_on) {
                        s.set_feed_view(feed_on);
                    }
                    feed_on.then(|| std::sync::Arc::clone(&s.feed))
                };
                if let Some(feed_buf) = feed_buf {
                    feed_buf.lock().unwrap().set_kind(kind);
                }
            }
        }
    }

    pub(crate) fn apply_term_prefs(&self) {
        let scrollback = self.prefs.scrollback;
        for t in self.ws.terms.values().chain(self.runs.feed.iter()) {
            t.shared.lock().unwrap().set_scrollback(scrollback);
        }
    }

    /// Effective UI scale for `win`: per-window override or global `prefs.scale`.
    pub(crate) fn window_scale(&self, win: workspace::Win) -> f64 {
        self.window_scales
            .get(&win)
            .copied()
            .unwrap_or(self.prefs.scale)
    }

    /// Adjusts `win`'s UI scale by `delta` steps of `0.10`, clamped to `0.8..=2.0`.
    pub(crate) fn zoom_window(&mut self, win: workspace::Win, delta: i32) {
        if delta == 0 {
            return;
        }
        let cur = self.window_scale(win);
        let next = ((cur + delta as f64 * 0.10) * 100.0).round() / 100.0;
        let next = next.clamp(0.8, 2.0);
        if (next - self.prefs.scale).abs() <= 0.005 {
            self.window_scales.remove(&win);
        } else {
            self.window_scales.insert(win, next);
        }
    }

    /// Resets `win`'s UI scale back to `prefs.scale`.
    pub(crate) fn reset_window_zoom(&mut self, win: workspace::Win) {
        self.window_scales.remove(&win);
    }

    /// Effective headless feed font size for `session`.
    pub(crate) fn tab_feed_font(&self, session: &SessionKey) -> f32 {
        self.tab_feed_fonts
            .get(session)
            .copied()
            .unwrap_or(self.prefs.feed_font)
    }

    /// Adjusts a terminal pane's font size by `delta` px (clamped to `termw::FONT_RANGE`).
    pub(crate) fn zoom_term(&mut self, session: &SessionKey, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(t) = self.ws.terms.get(session) else {
            return;
        };
        let mut s = t.shared.lock().unwrap();
        let next = termw::font_clamp(s.font_size() + delta as f32);
        if (next - self.prefs.term_font).abs() <= 0.05 {
            s.set_font_override(None);
        } else {
            s.set_font_override(Some(next));
        }
    }

    /// Resets a terminal pane's font size back to `prefs.term_font`.
    pub(crate) fn reset_term_zoom(&mut self, session: &SessionKey) {
        if let Some(t) = self.ws.terms.get(session) {
            t.shared.lock().unwrap().set_font_override(None);
        }
    }

    /// Adjusts a headless feed tab's font size by `delta` px (clamped to `11.0..=22.0`).
    pub(crate) fn zoom_feed(&mut self, session: &SessionKey, delta: i32) {
        if delta == 0 {
            return;
        }
        let cur = self.tab_feed_font(session);
        let next = (cur + delta as f32).clamp(11.0, 22.0);
        if (next - self.prefs.feed_font).abs() <= 0.05 {
            self.tab_feed_fonts.remove(session);
        } else {
            self.tab_feed_fonts.insert(session.clone(), next);
        }
    }

    /// Resets a headless feed tab's font size back to `prefs.feed_font`.
    pub(crate) fn reset_feed_zoom(&mut self, session: &SessionKey) {
        self.tab_feed_fonts.remove(session);
    }

    /// Effective content zoom factor for a built-in PR viewer tab (default `1.0`).
    pub(crate) fn tab_pr_zoom(&self, pr: &PrKey) -> f32 {
        self.tab_pr_zooms.get(pr).copied().unwrap_or(1.0)
    }

    /// Adjusts a PR viewer tab's content zoom by `delta` steps of `0.10`, clamped to `0.8..=1.8`.
    pub(crate) fn zoom_pr(&mut self, pr: &PrKey, delta: i32) {
        if delta == 0 {
            return;
        }
        let cur = self.tab_pr_zoom(pr);
        let next = ((cur + delta as f32 * 0.10) * 100.0).round() / 100.0;
        let next = next.clamp(0.8, 1.8);
        if (next - 1.0).abs() <= 0.005 {
            self.tab_pr_zooms.remove(pr);
        } else {
            self.tab_pr_zooms.insert(pr.clone(), next);
        }
    }

    /// Resets a PR viewer tab's content zoom back to `1.0`.
    pub(crate) fn reset_pr_zoom(&mut self, pr: &PrKey) {
        self.tab_pr_zooms.remove(pr);
    }

    /// Adjusts the active code/Markdown editor tab's font size by `delta` px (`11.0..=22.0`).
    pub(crate) fn zoom_active_editor(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let base = self.prefs.editor.font_size;
        if let Some(doc) = self
            .files
            .editor
            .active_tab_mut()
            .and_then(app::OpenFileTab::text_doc_mut)
        {
            let cur = doc.font_override.unwrap_or(base);
            let next = (cur + delta as f32).clamp(11.0, 22.0);
            let ov = ((next - base).abs() > 0.05).then_some(next);
            doc.font_override = ov;
            doc.editor.set_font_size(ov.unwrap_or(base), true);
        }
    }

    /// Resets the active code/Markdown editor tab's font size back to `prefs.editor.font_size`.
    pub(crate) fn reset_active_editor_zoom(&mut self) {
        let base = self.prefs.editor.font_size;
        if let Some(doc) = self
            .files
            .editor
            .active_tab_mut()
            .and_then(app::OpenFileTab::text_doc_mut)
        {
            doc.font_override = None;
            doc.editor.set_font_size(base, true);
        }
    }

    /// Contextual zoom for `win`: zooms the focused tab (terminal / feed / editor) when
    /// applicable, otherwise zooms `win` itself.
    pub(crate) fn zoom_in_window(&mut self, win: workspace::Win, delta: i32) {
        let in_groups = win != workspace::Win::Main || self.screen == Screen::Terminal;
        let focused = in_groups
            .then(|| {
                self.ws
                    .area(win)
                    .and_then(|g| g.grid.get(g.focus))
                    .and_then(|grp| grp.key().cloned())
            })
            .flatten();
        if let Some(key) = focused {
            if let Some(pr_key) = key.pr_key() {
                self.zoom_pr(&pr_key, delta);
                return;
            }
            if key.is_files() && self.files.editor.active_tab().is_some() {
                self.zoom_active_editor(delta);
                return;
            }
            if self.shows_feed(&key) {
                self.zoom_feed(&key, delta);
                return;
            }
            if self.ws.terms.contains_key(&key) {
                self.zoom_term(&key, delta);
                return;
            }
        }
        self.zoom_window(win, delta);
    }

    /// Contextual zoom reset for `win`.
    pub(crate) fn reset_zoom_in_window(&mut self, win: workspace::Win) {
        let in_groups = win != workspace::Win::Main || self.screen == Screen::Terminal;
        let focused = in_groups
            .then(|| {
                self.ws
                    .area(win)
                    .and_then(|g| g.grid.get(g.focus))
                    .and_then(|grp| grp.key().cloned())
            })
            .flatten();
        if let Some(key) = focused {
            if let Some(pr_key) = key.pr_key() {
                self.reset_pr_zoom(&pr_key);
                return;
            }
            if key.is_files() && self.files.editor.active_tab().is_some() {
                self.reset_active_editor_zoom();
                return;
            }
            if self.shows_feed(&key) {
                self.reset_feed_zoom(&key);
                return;
            }
            if self.ws.terms.contains_key(&key) {
                self.reset_term_zoom(&key);
                return;
            }
        }
        self.reset_window_zoom(win);
    }

    fn find(&self, s: &SessionKey) -> Option<(&ProjectState, &Assignment)> {
        self.states
            .iter()
            .filter(|(k, _)| k.node == s.node)
            .find_map(|(_, p)| p.assignments.iter().find(|a| a.id == s.id).map(|a| (p, a)))
    }

    fn project_name_of<'a>(&'a self, pk: &'a ProjectKey) -> std::borrow::Cow<'a, str> {
        if let Some(st) = self.states.get(pk) {
            return std::borrow::Cow::Borrowed(st.info.name.as_str());
        }
        std::path::Path::new(&pk.path)
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_else(|| std::borrow::Cow::Borrowed(pk.path.as_str()))
    }

    /// Active section tab for `pk` (defaults to [`ProjectTab::Sessions`]).
    pub(crate) fn project_tab_of(&self, pk: &ProjectKey) -> ProjectTab {
        self.project_tabs.get(pk).copied().unwrap_or_default()
    }

    /// Sets the active section tab for `pk`.
    pub(crate) fn set_project_tab(&mut self, pk: ProjectKey, tab: ProjectTab) {
        self.project_tabs.insert(pk, tab);
    }

    /// Project currently shown on screen (either `Screen::Project(k)` or a focused `:project:`
    /// tab on `Screen::Terminal`).
    pub(crate) fn active_project_key(&self) -> Option<ProjectKey> {
        match &self.screen {
            Screen::Project(k) => Some(k.clone()),
            Screen::Terminal => self.ws.focused_key().and_then(SessionKey::project_key),
            _ => None,
        }
    }

    /// Returns `(project_key, run_id)` when `key` represents a pipeline run tab — either a
    /// dedicated `:run:` tab or a `:project:` tab displaying an inline run on
    /// `ProjectTab::Pipelines`.
    pub(crate) fn open_run_for(&self, key: &SessionKey) -> Option<(ProjectKey, String)> {
        if let Some(rk) = key.run_key() {
            return Some(rk);
        }
        if let Some(pk) = key.project_key() {
            if self.project_tab_of(&pk) == ProjectTab::Pipelines {
                if let Some(rid) = self.runs.open_run_of(&pk) {
                    return Some((pk, rid.to_string()));
                }
            }
        }
        None
    }

    /// Resolves a human-readable title for any workspace tab key (never returning raw `:...` ids).
    /// A `:project:` tab always reflects that project's own [`ProjectTab`] (including an inline
    /// open pipeline run on `ProjectTab::Pipelines`), regardless of whether the tab is focused.
    pub(crate) fn tab_title(&self, key: &SessionKey) -> String {
        if key.is_files() {
            return format!("Files · {}", self.node_host(&self.files.node));
        }
        if key.is_settings() {
            return "Settings".to_string();
        }
        if let Some(pk) = key.config_project() {
            return format!("Config · {}", self.project_name_of(&pk));
        }
        if let Some((pk, run_id)) = self.open_run_for(key) {
            return self
                .states
                .get(&pk)
                .and_then(|st| {
                    st.runs
                        .iter()
                        .find(|r| r.id == run_id)
                        .map(|r| views::project::run_title(st, r).to_string())
                })
                .unwrap_or_else(|| format!("Run {run_id}"));
        }
        if let Some(pk) = key.project_key() {
            let proj_name = self.project_name_of(&pk);
            return match self.project_tab_of(&pk) {
                ProjectTab::Sessions => proj_name.into_owned(),
                ProjectTab::Roles => format!("Roles · {proj_name}"),
                ProjectTab::Pipelines => format!("Pipelines · {proj_name}"),
                ProjectTab::Config => format!("Config · {proj_name}"),
            };
        }
        if let Some(pr_key) = key.pr_key() {
            return self
                .pr_viewer
                .open
                .get(&pr_key)
                .map_or_else(|| pr_key.short_label(), app::PrTabState::tab_title);
        }
        self.find(key)
            .map(|(_, a)| a.name.clone())
            .unwrap_or_else(|| key.id.clone())
    }

    fn name_of(&self, s: &SessionKey) -> String {
        self.tab_title(s)
    }

    /// Projects of every node in rail order (pinned, manual, new), grouped by node: this
    /// machine first, then `nodes.json` order (Ctrl 1–0 run through the nodes as the rail
    /// shows them).
    pub fn rail_cards(&self) -> Vec<&data::HomeCard> {
        let cards = self.nodes.values().flat_map(|n| &n.home.cards);
        let mut v = data::rail_order(cards, &self.rail.project_order, &self.rail.pinned);
        let ids = self.node_ids();
        if ids.len() > 1 {
            let mut node_rank: HashMap<&NodeId, usize> = HashMap::with_capacity(ids.len());
            for (i, id) in ids.iter().enumerate() {
                node_rank.entry(id).or_insert(i);
            }
            v.sort_by_key(|c| node_rank.get(&c.node).copied().unwrap_or(usize::MAX));
        }
        v
    }

    /// Every session in rail tree order.
    pub fn flat_sessions(&self) -> Vec<(ProjectKey, SessionKey)> {
        data::flat_sessions(&self.rail_cards(), &self.rail.order)
            .into_iter()
            .map(|(c, a)| {
                let p = c.key();
                let s = p.session(&a.id);
                (p, s)
            })
            .collect()
    }

    fn refresh(&self, project: &ProjectKey) -> Task<Msg> {
        let (d, path) = (Daemon::for_node(&project.node), project.path.clone());
        let summarize = self.prefs.summaries;
        perform(
            move || {
                termw::prof::timed("refresh_state", || {
                    data::refresh_state(&d, &path, summarize)
                })
            },
            |r| match r {
                Ok(s) => Msg::Nav(NavMsg::ProjectLoaded(s, false)),
                Err(_) => Msg::Noop,
            },
        )
    }

    /// `refresh` after an action the daemon persists: a node that pushes `ProjectsChanged`
    /// reloads its open projects itself, so only an old daemon or a project not open needs it.
    fn refresh_unpushed(&self, project: &ProjectKey) -> Task<Msg> {
        let pushes = self
            .nodes
            .get(&project.node)
            .is_some_and(|n| n.ok && n.projects_gen.is_some());
        let open = self.current_project().as_ref() == Some(project)
            || self.selected.as_ref().is_some_and(|(p, _)| p == project);
        if pushes && open {
            Task::none()
        } else {
            self.refresh(project)
        }
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        // up to once a frame per printing pane, only to redraw: it changes no App state, so the
        // tail below (review sync, sync_overlay, terminal locks) would recompute the same
        if let Msg::Term(TermMsg::Output(_)) = msg {
            termworker::redraw_queued_done();
            return Task::none();
        }
        // the same for a widget's redraw (wheel, selection, link hover), its typed input and a
        // key `handle_key` hands on (a second update per keystroke): their handlers change no
        // App state the tail reads
        // and a tab strip's scroll / live drag / ghost pointer (many per second)
        if let Msg::Term(
            TermMsg::Key(_) | TermMsg::Widget(_, TermWidgetMsg::Changed | TermWidgetMsg::Input(_)),
        )
        | Msg::Pane(
            PaneMsg::TabScroll(..)
            | PaneMsg::StripDrag { .. }
            | PaneMsg::StripAutoScroll
            | PaneMsg::Pointer(..),
        ) = msg
        {
            return self.handle(msg);
        }
        let tick = matches!(msg, Msg::Daemon(DaemonMsg::Tick));
        let open = self.open_projects();
        let mut task = self.handle(msg);
        // a push reloads only the open projects: one shown again may have missed some
        for p in self.open_projects().iter().filter(|p| !open.contains(p)) {
            task = Task::batch([task, self.refresh(p)]);
        }
        // a window whose groups are gone closes (`app::windows`)
        if !self.os.open.is_empty() {
            task = Task::batch([task, self.sync_windows()]);
        }
        if tick {
            task = Task::batch([
                task,
                self.gh_poll(),
                self.favicon_poll(),
                self.avatar_poll(),
                self.fleet_tick(),
                self.insp_tail_poll(),
                self.activity_poll(),
                self.run_tail_poll(),
                self.peek_poll(),
            ]);
        }
        // each project shows the review set of its own node's GitHub
        for (k, st) in &mut self.states {
            if let Some(n) = self.nodes.get(&k.node) {
                if st.review != n.gh.review {
                    st.review = n.gh.review.clone();
                }
            }
        }
        for n in self.nodes.values_mut() {
            if n.live.review != n.gh.review {
                n.live.review = n.gh.review.clone();
            }
        }
        self.sync_overlay();
        self.sync_visible();
        task = Task::batch([task, self.flush_pending_ping_pong()]);
        // ui.json is fsynced off the UI thread: at most once a Tick, not on every drag event or keystroke
        if tick {
            task = Task::batch([task, self.save_ui()]);
        }
        task
    }

    /// Schedules writing ui.json off the UI thread if the UI state changed since the last write.
    /// Coalesces rapid changes while a write is already in flight.
    fn save_ui(&mut self) -> Task<Msg> {
        let ui = self.ui_state();
        if ui == self.saved {
            return Task::none();
        }
        self.saved = ui.clone();
        if self.save_in_flight {
            self.pending_save = Some(ui);
            return Task::none();
        }
        self.save_in_flight = true;
        perform(move || persist::save_ui_state(&ui), |_| Msg::UiSaved)
    }

    /// Writes ui.json synchronously for exit and restart paths so nothing is lost on shutdown.
    fn save_ui_sync(&mut self) {
        let ui = self.ui_state();
        if ui != self.saved || self.pending_save.is_some() || self.save_in_flight {
            self.pending_save = None;
            persist::save_ui_state(&ui);
            self.saved = ui;
        }
    }

    fn handle(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Noop => Task::none(),
            Msg::UiSaved => {
                if let Some(ui) = self.pending_save.take() {
                    perform(move || persist::save_ui_state(&ui), |_| Msg::UiSaved)
                } else {
                    self.save_in_flight = false;
                    Task::none()
                }
            }
            Msg::Done(r, id) => {
                match r {
                    Ok(m) if m.is_empty() => {}
                    Ok(m) => self.push_event(&m, id),
                    Err(e) => self.push_event(&format!("error: {e}"), id),
                }
                Task::none()
            }
            Msg::KeyInput(key, typed, modifiers, latin) => {
                self.handle_key(key, typed, modifiers, latin)
            }
            Msg::GhNode(node, r) => self.handle_gh(node, *r),
            Msg::Favicon(host, bytes) => self.handle_favicon(host, bytes),
            Msg::Avatar(login, handle) => self.handle_avatar(login, handle),
            Msg::LinearNode(node, r) => self.handle_linear(node, *r),
            Msg::Daemon(m) => self.handle_daemon(m),
            Msg::Nav(m) => self.handle_nav(m),
            Msg::Session(m) => self.handle_sessions(m),
            Msg::View(m) => self.handle_view(m),
            Msg::Layout(m) => self.handle_layout(m),
            Msg::Files(m) => self.handle_files(m),
            Msg::Drag(m) => self.handle_drag(m),
            Msg::Term(m) => self.handle_term(m),
            Msg::Pane(m) => self.handle_panes(m),
            Msg::Palette(m) => self.handle_palette(m),
            Msg::Modal(m) => self.handle_modal(m),
            Msg::Keys(m) => self.handle_keys(m),
            Msg::Window(m) => self.handle_window(m),
            Msg::Pref(m) => {
                self.prefs.update(m);
                self.apply_editor_prefs();
                self.apply_term_prefs();
                Task::none()
            }
            Msg::Pr(m) => self.handle_prs(m),
            Msg::PrViewer(m) => self.handle_pr_viewer(m),
            Msg::Role(m) => self.handle_roles(m),
            Msg::Config(m) => self.handle_config(m),
            Msg::Run(m) => self.handle_runs(m),
            Msg::Queue(m) => self.handle_queue(m),
            Msg::Fleet(m) => self.handle_fleet(m),
        }
    }

    /// Session transitions → desktop notifications. The baseline is tracked even when they are
    /// off, so turning them on does not fire for what happened meanwhile.
    fn notify_transitions(&mut self, node: &NodeId) {
        let Some(n) = self.nodes.get_mut(node) else {
            return;
        };
        let notes = notify::transitions(&mut n.notify_seen, &n.sessions);
        if !self.prefs.notify {
            return;
        }
        // the user is already looking at this session
        let watched = (self.window_focused && self.terminal_focused())
            .then(|| self.ws.focused_key())
            .flatten();
        for n in notes {
            let s = SessionKey {
                node: node.clone(),
                id: n.session,
            };
            if watched != Some(&s) {
                protoagent_sys::notify(&format!("{}: {}", self.name_of(&s), n.what));
            }
        }
    }

    /// Active tabs currently visible across `Win::Main` (when on `Screen::Terminal`) and every
    /// auxiliary OS window.
    pub(crate) fn shown_sessions(&self) -> impl Iterator<Item = &SessionKey> {
        self.ws.shown_with_main(self.screen == Screen::Terminal)
    }

    /// True when the `Files` workspace tab is visible in `Win::Main` (on `Screen::Terminal`)
    /// or in any auxiliary OS window.
    pub(crate) fn files_shown(&self) -> bool {
        self.shown_sessions().any(|k| k.is_files())
    }

    /// True when the currently focused OS window is displaying a workspace pane grid
    /// (`Win::Main` on `Screen::Terminal`, or an auxiliary `Win::Os(_)` window with panes).
    pub(crate) fn terminal_focused(&self) -> bool {
        match self.os.focused {
            workspace::Win::Main => self.screen == Screen::Terminal,
            workspace::Win::Os(_) => self.ws.area(self.os.focused).is_some(),
        }
    }

    /// Visible: every group's shown tab across `Win::Main` (when on `Screen::Terminal`)
    /// and every open auxiliary OS window.
    pub(crate) fn sync_visible(&self) {
        if self.ws.terms.is_empty() {
            return;
        }
        let shown: Vec<&SessionKey> = self.shown_sessions().collect();
        for (key, t) in &self.ws.terms {
            let on = shown.contains(&key);
            let mut s = t.shared.lock().unwrap();
            if s.visible != on {
                s.visible = on;
                drop(s);
                if on {
                    term_cmd(key, TermCmd::Wake);
                }
            }
        }
    }

    /// A window's view: the main one has the whole app, another its groups only.
    fn view_window(&self, id: iced::window::Id) -> Element<'_, Msg> {
        termworker::redraw_queued_done();
        match self.os.win(id) {
            workspace::Win::Main => self.view(),
            win => views::window_view(self, win),
        }
    }

    fn view(&self) -> Element<'_, Msg> {
        termworker::redraw_queued_done();
        let t = std::time::Instant::now();
        let mut layers = vec![views::shell(self)];
        layers.extend(views::overlay(self));
        layers.extend(views::toast(self));
        layers.extend(views::dialog(self));
        if self.palette.open {
            layers.push(palette::view(&self.palette));
        }
        if let Some(kind) = &self.modal {
            let (project_commands, project_config) = match kind {
                modal::Kind::Role { project, .. } => self
                    .states
                    .get(project)
                    .map(|s| (s.commands.as_slice(), Some(&s.config)))
                    .unwrap_or((&[], None)),
                _ => (&[][..], None),
            };
            let modal_node = match kind {
                modal::Kind::Role { project, .. } => project.node.clone(),
                _ => self
                    .current_project()
                    .map(|p| p.node)
                    .unwrap_or_else(NodeId::local),
            };
            let node_clients = match self.fl.node_configs.get(&modal_node) {
                Some(crate::app::NodeConfigStatus::Loaded(cfg)) => Some(cfg.clients.as_slice()),
                _ => None,
            };
            layers.push(modal::view(
                kind,
                &self.fields,
                &self.launch.opts,
                &self.roles.prompt,
                &self.keys.map,
                self.launch.node_catalogs(&modal_node),
                project_commands,
                project_config,
                node_clients,
            ));
        }
        let el = iced::widget::Stack::with_children(layers).into();
        termw::prof::view(t);
        el
    }
}

fn modal_focus() -> Task<Msg> {
    iced::widget::operation::focus(modal::INPUT_ID)
}

// ——— helpers ———

/// What `pick_path` lets the user choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickKind {
    Folder,
    File,
}

/// The native open panel (NSOpenPanel); rfd runs it on the main thread for us.
#[cfg(target_os = "macos")]
async fn pick_path(
    title: &'static str,
    start_dir: Option<String>,
    kind: PickKind,
) -> Result<String, String> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_can_create_directories(kind == PickKind::Folder);
    if let Some(dir) = start_dir {
        let p = std::path::PathBuf::from(dir);
        if p.is_dir() {
            dialog = dialog.set_directory(p);
        }
    }
    let picked = match kind {
        PickKind::Folder => dialog.pick_folder().await,
        PickKind::File => dialog.pick_file().await,
    };
    picked
        .map(|f| f.path().display().to_string())
        .ok_or_else(|| "cancelled".into())
}

#[cfg(not(target_os = "macos"))]
async fn pick_path(
    title: &'static str,
    start_dir: Option<String>,
    kind: PickKind,
) -> Result<String, String> {
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new("zenity");
        cmd.args(["--file-selection", "--title", title]);
        if kind == PickKind::Folder {
            cmd.arg("--directory");
        }
        if let Some(dir) = start_dir {
            let p = std::path::Path::new(&dir);
            if p.is_dir() {
                let with_sep = if dir.ends_with('/') {
                    dir
                } else {
                    format!("{dir}/")
                };
                cmd.arg(format!("--filename={with_sep}"));
            }
        }
        cmd.output()
    })
    .await
    .map_err(|e| e.to_string())?;
    match out {
        Ok(o) if o.status.success() => {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if p.is_empty() {
                Err("cancelled".into())
            } else {
                Ok(p)
            }
        }
        Ok(_) => Err("cancelled".into()),
        Err(e) => Err(format!("file dialog (zenity): {e}")),
    }
}

/// Fifo holds a key's echo back to the next frame (~16 ms). wgpu resolves this mode to
/// Immediate, then Mailbox, then Fifo, whichever the surface has; naming Mailbox itself panics
/// where it is missing (X11). Immediate may tear, but the UI only draws on change.
const PRESENT_MODE: &str = "no_vsync";

/// A key press for `handle_key`. A focused text input captures Esc only to drop its focus, so
/// Esc comes through anyway: the palette would stay open with nothing focused otherwise.
fn key_msg(e: iced::Event, status: iced::event::Status) -> Option<Msg> {
    match e {
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modified_key,
            modifiers,
            physical_key,
            ..
        }) if status == iced::event::Status::Ignored
            || key == keyboard::Key::Named(keyboard::key::Named::Escape) =>
        {
            let latin = keys_table::latin_key(&key, physical_key);
            Some(Msg::KeyInput(key, modified_key, modifiers, latin))
        }
        _ => None,
    }
}

/// The protoagent home: the env is read once, on first use (in `main`, before any thread);
/// the daemon the UI connects to (`client::sock_path`) follows the same env.
fn home() -> &'static std::path::Path {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(protoagent_core::paths::home)
}

/// On VMs (e.g. VirtualBox) wgpu can open a GL/GLES device that lacks
/// `SHADER_FLOAT16_IN_FLOAT32` and panic inside `create_shader_module` instead
/// of letting iced fall back to `tiny-skia`. Detect that panic payload so we
/// can re-exec with `ICED_BACKEND=tiny-skia`.
fn is_wgpu_shader_panic(payload: &(dyn std::any::Any + Send)) -> bool {
    let msg = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("");
    msg.contains("SHADER_FLOAT16_IN_FLOAT32")
        || (msg.contains("wgpu error:") && msg.contains("create_shader_module"))
}

fn main() -> iced::Result {
    termw::prof::since_start();
    protoagent_protocol::client::set_default_client("ui");
    // before any thread and before the daemon starts: it inherits this environment
    shell_env::import();
    if std::env::var_os("ICED_PRESENT_MODE").is_none() {
        std::env::set_var("ICED_PRESENT_MODE", PRESENT_MODE);
    }
    std::panic::set_hook(Box::new(|info| {
        let home = home();
        let _ = std::fs::create_dir_all(home);
        let _ = std::fs::write(home.join("ui-panic.log"), format!("PANIC: {info}\n"));
        eprintln!("PANIC: {info}");
    }));
    protoagent_core::paths::ensure_home(home()).ok();
    let run = || {
        // a daemon: several OS windows (`app::windows`); `boot` opens the main one
        iced::daemon(App::boot, App::update, App::view_window)
            .title(App::window_title)
            .theme(|_: &App, _| iced::Theme::Dark)
            .font(theme::FONT_REGULAR)
            .font(theme::FONT_MONO_BOLD)
            .font(theme::FONT_ITALIC)
            .font(theme::FONTS_SANS[0])
            .font(theme::FONTS_SANS[1])
            .font(theme::FONTS_SANS[2])
            .font(theme::FONTS_SANS[3])
            .default_font(theme::SANS)
            // UI scale: per-window override or Settings → Interface size
            .scale_factor(|app: &App, id| app.window_scale(app.os.win(id)) as f32)
            .subscription(App::subscription)
            .run()
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(res) => res,
        Err(payload) => {
            #[cfg(unix)]
            if std::env::var_os("ICED_BACKEND").is_none() && is_wgpu_shader_panic(&*payload) {
                if let Ok(exe) = std::env::current_exe() {
                    use std::os::unix::process::CommandExt;
                    eprintln!(
                        "wgpu shader validation failed; restarting with ICED_BACKEND=tiny-skia"
                    );
                    let _ = std::process::Command::new(exe)
                        .args(std::env::args_os().skip(1))
                        .env("ICED_BACKEND", "tiny-skia")
                        .exec();
                }
            }
            std::panic::resume_unwind(payload);
        }
    }
}

#[cfg(test)]
mod main_tests;
