//! protoagent UI (iced): dashboard + embedded terminal.
//! Look: docs/ui/mockup/b4.html, rules: docs/ui/SYSTEM.md.
//! IO только в `Task::perform` / потоке воркера; update/view не блокируют.

mod app;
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
#[cfg(any(target_os = "macos", test))]
mod shell_env;
mod termworker;
mod views;
mod w;
mod workspace;

use app::{
    DaemonMsg, DragMsg, FleetMsg, LayoutMsg, ModalMsg, NavMsg, PaletteMsg, PaneMsg, PrMsg, RoleMsg,
    RunMsg, SessionMsg, TermMsg, ViewMsg, WindowMsg, BG_TICKS,
};
use daemon::Daemon;
use data::{HomeData, ProjectState};
use iced::widget::pane_grid;
use iced::{keyboard, Element, Subscription, Task};
pub use ids::{NodeId, ProjectKey, SessionKey};
use persist::{PrefMsg, SavedScreen, UiState};
use protoagent_core::profiles;
use protoagent_core::store::{project_exists, Assignment, Store};
use protoagent_ui_lib::termw::input::{key_to_input, paste_bytes};
use protoagent_ui_lib::termw::{self, TermWidgetMsg};
use protoagent_ui_lib::theme;
use std::collections::{BTreeMap, HashMap};
use termworker::{debug, term_cmd, Conn, TermCmd};
use views::QueueMsg;
pub use workspace::{TermScreen, Workspace};

// ═══ модель ═══

#[derive(Default, Clone, Debug, PartialEq)]
pub enum Screen {
    #[default]
    Home,
    Project(ProjectKey),
    /// вкладки и панели — в `App::ws`
    Terminal,
    /// pull requests of a session
    Prs(ProjectKey, SessionKey),
    /// settings with its open section; `App::settings_back` is the screen under it
    Settings(SettingsPage),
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
    Shortcuts,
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
    History,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub time: String,
    pub text: String,
    /// the session it is about (None: an event of the window)
    pub session: Option<SessionKey>,
}

// ═══ сообщения ═══

// сообщения живут один update — размер варианта не важен
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Msg {
    /// a message with nothing to do (a task's ignored result, an inert widget)
    Noop,
    /// результат фоновой операции: Ok(событие) / Err(ошибка), с привязкой к заданию
    Done(Result<String, String>, Option<SessionKey>),
    /// (клавиша без модификаторов — для хоткеев, с Shift/раскладкой — для ввода, модификаторы)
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
    /// the Roles tab and the role editor, handled by `App::handle_roles`
    Role(RoleMsg),
    /// the run screen and the Pipelines tab, handled by `App::handle_runs`
    Run(RunMsg),
    /// the queue and peek overlay, handled by `App::handle_queue`
    Queue(QueueMsg),
    /// nodes, their screen and dialogs, handled by `App::handle_fleet`
    Fleet(FleetMsg),
    /// the key editor of Settings, handled by `App::handle_keys`
    Keys(app::KeysMsg),
}

// ═══ приложение ═══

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedKey {
    Session(SessionKey),
    Run(ProjectKey, String),
}

pub struct App {
    pub screen: Screen,
    /// what each node's daemon provides (`app/daemon.rs`): the local node, then the remote
    /// nodes of `nodes.json` (`App::fleet_tick`)
    pub nodes: BTreeMap<NodeId, app::NodeView>,
    /// the remote nodes' tunnels and facts, the fleet dialogs and toast (`app/fleet.rs`)
    pub fl: app::FleetUi,
    /// загруженные проекты по каноническому пути
    pub states: HashMap<ProjectKey, ProjectState>,
    /// PR screen: search, side, cursor
    pub prs: app::PrsUi,
    /// открытые терминалы: вкладки × панели
    pub ws: Workspace,
    /// следующий открытый терминал встанет сплитом рядом с активной панелью
    pending_split: Option<pane_grid::Axis>,
    pub status_msg: String,
    pub events: Vec<Event>,
    /// the user's settings (Settings tab, `ui.json` → keys); saved as is
    pub prefs: persist::Prefs,
    /// side panels, their widths, the window width
    pub layout: app::Layout,
    /// The modifiers of `SessionByNumber` are held: the session list shows the numbers
    pub digit_mods_held: bool,
    /// Shift is held: a click on a session opens it beside the focused pane
    pub shift_held: bool,
    /// The effective key table
    pub keys: keys_table::Keymap,
    /// What `prefs.keys` had that could not apply; shown in Settings
    pub key_warnings: Vec<String>,
    /// Settings is capturing a chord for this action and slot
    pub rebinding: Option<app::Rebind>,
    /// the editor's last warning or refusal, shown under its action
    pub rebind_note: Option<app::RebindNote>,
    /// notifications are skipped for the session watched in a focused window
    pub window_focused: bool,
    /// `DaemonMsg::Tick`s so far: the safety reload runs every `SAFETY_TICKS`-th
    pub ticks: u32,
    /// Ticks seen while unfocused: only every `BG_TICKS`-th runs (#224).
    pub bg_ticks: u32,
    pub inspector_tab: InspectorTab,
    /// transcript turns by session, for the inspector's Activity tab
    pub activity: HashMap<SessionKey, ActivityFeed>,
    pub art_filter: Option<String>,
    /// site icons of link artifacts by host; None = the site has none (`app/favicon.rs`)
    pub favicons: HashMap<String, Option<app::favicon::Icon>>,
    /// inspector PR groups shown in full
    pub insp_open: Vec<protoagent_ui_lib::model::PrState>,
    /// screen tail of the inspected errored session: (run key, lines)
    pub insp_tail: (String, Vec<(String, bool)>),
    /// reads of `insp_tail`'s key so far (an empty answer is retried a few times)
    pub insp_tail_tries: u8,
    /// the queue / peek overlay, its filter and the peek's reply and screen
    pub queue: views::QueueUi,
    pub palette: palette::Palette,
    pub modal: Option<modal::Kind>,
    pub fields: modal::Fields,
    /// Roles tab search, role editor prompt, roles being started
    pub roles: app::RolesUi,
    /// the run screen's picked step and tail, the Pipelines tab's pipeline and task
    pub runs: app::RunsUi,
    pub new_agent: String,
    pub launch: persist::LaunchOpts,
    /// rail tree: manual session order (ids) per project
    pub order: HashMap<ProjectKey, Vec<String>>,
    /// rail tree: manual project order, pinned and collapsed projects
    pub project_order: Vec<ProjectKey>,
    pub pinned: std::collections::BTreeSet<ProjectKey>,
    pub collapsed: std::collections::BTreeSet<ProjectKey>,
    /// rail tree: nodes folded to their header (`UiState::folded_nodes`)
    pub folded_nodes: std::collections::BTreeSet<NodeId>,
    /// session id → colour tag (`UiState::tab_colors`)
    pub tab_colors: std::collections::BTreeMap<String, u8>,
    pub drag: app::RailDrag,
    /// assignment whose `⋯` row menu is open
    pub row_menu: Option<(SessionKey, app::MenuAt)>,
    /// the header's halt popover is open
    pub halt_menu: bool,
    pub project_tab: ProjectTab,
    /// the screen under Settings: closing returns to it, ui.json saves it
    pub settings_back: Screen,
    /// the session in the inspector outside the terminal screen
    pub selected: Option<(ProjectKey, SessionKey)>,
    /// экран из ui.json, открывается когда демон готов
    restore: Option<UiState>,
    saved: UiState,
}

impl Default for App {
    fn default() -> Self {
        Self {
            screen: Screen::Home,
            nodes: BTreeMap::from([(NodeId::local(), app::NodeView::default())]),
            fl: app::FleetUi::default(),
            states: HashMap::new(),
            ws: Workspace::default(),
            pending_split: None,
            status_msg: String::new(),
            events: vec![],
            prefs: persist::Prefs::default(),
            layout: app::Layout::default(),
            digit_mods_held: false,
            shift_held: false,
            keys: keys_table::Keymap::default(),
            key_warnings: Vec::new(),
            rebinding: None,
            rebind_note: None,
            window_focused: true,
            ticks: 0,
            bg_ticks: 0,
            inspector_tab: InspectorTab::default(),
            activity: HashMap::new(),
            art_filter: None,
            favicons: HashMap::new(),
            insp_open: Vec::new(),
            prs: app::PrsUi::default(),
            insp_tail: Default::default(),
            insp_tail_tries: 0,
            queue: views::QueueUi::default(),
            palette: palette::Palette::default(),
            modal: None,
            fields: modal::Fields::default(),
            roles: app::RolesUi::default(),
            runs: app::RunsUi::default(),
            new_agent: "claude".into(),
            launch: Default::default(),
            order: HashMap::new(),
            project_order: Vec::new(),
            pinned: Default::default(),
            collapsed: Default::default(),
            folded_nodes: Default::default(),
            tab_colors: Default::default(),
            drag: Default::default(),
            row_menu: None,
            halt_menu: false,
            project_tab: ProjectTab::default(),
            settings_back: Screen::Home,
            selected: None,
            restore: None,
            saved: UiState::default(),
        }
    }
}

fn hms() -> String {
    let tm = data::local_tm(data::now_secs());
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn perform<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    map: impl FnOnce(T) -> Msg + Send + 'static,
) -> Task<Msg> {
    // map — FnOnce (захватывает id и т.п.), поэтому вызываем его внутри future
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
                move || bring_up_daemon(&d1),
                |r| Msg::Daemon(DaemonMsg::Ready(r)),
            ),
            perform(
                move || data::load_home(&d2, &[]),
                |h| Msg::Daemon(DaemonMsg::HomeLoaded(NodeId::local(), h)),
            ),
        ];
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

    /// Проект текущего экрана (для терминала — его проект).
    pub fn current_project(&self) -> Option<ProjectKey> {
        match &self.screen {
            Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _) => Some(p.clone()),
            Screen::Terminal => self.ws.focused().map(|t| t.project.clone()),
            Screen::Home | Screen::Settings(_) | Screen::Node(_) => None,
        }
    }

    /// Куда «New terminal»: текущий проект или General.
    pub fn new_terminal_msg(&self) -> Msg {
        Msg::Session(SessionMsg::NewAdhoc {
            project: self
                .current_project()
                .unwrap_or_else(|| ProjectKey::local(data::general_path())),
            agent: self.new_agent.clone(),
        })
    }

    /// Сессия в инспекторе: открытый терминал, иначе выбранная, иначе первая в проекте.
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
    fn find(&self, s: &SessionKey) -> Option<(&ProjectState, &Assignment)> {
        self.states
            .iter()
            .filter(|(k, _)| k.node == s.node)
            .find_map(|(_, p)| p.assignments.iter().find(|a| a.id == s.id).map(|a| (p, a)))
    }

    fn name_of(&self, s: &SessionKey) -> String {
        self.find(s)
            .map(|(_, a)| a.name.clone())
            .unwrap_or_else(|| s.id.clone())
    }

    /// Projects of every node in rail order (pinned, manual, new), grouped by node: this
    /// machine first, then `nodes.json` order (Ctrl 1–0 run through the nodes as the rail
    /// shows them).
    pub fn rail_cards(&self) -> Vec<&data::HomeCard> {
        let cards = self.nodes.values().flat_map(|n| &n.home.cards);
        let mut v = data::rail_order(cards, &self.project_order, &self.pinned);
        let ids = self.node_ids();
        v.sort_by_key(|c| ids.iter().position(|n| *n == c.node).unwrap_or(usize::MAX));
        v
    }

    /// Every session in rail tree order.
    pub fn flat_sessions(&self) -> Vec<(ProjectKey, SessionKey)> {
        data::flat_sessions(&self.rail_cards(), &self.order)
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
            return Task::none();
        }
        // the same for a widget's redraw (wheel, selection, link hover), its typed input and a
        // key `handle_key` hands on (a second update per keystroke): their handlers change no
        // App state the tail reads
        if let Msg::Term(
            TermMsg::Key(_) | TermMsg::Widget(_, TermWidgetMsg::Changed | TermWidgetMsg::Input(_)),
        ) = msg
        {
            return self.handle(msg);
        }
        let tick = matches!(msg, Msg::Daemon(DaemonMsg::Tick));
        // a window in the background polls 5x less: nobody looks at what the Tick refreshes;
        // the timer itself stays, so a focus change does not restart its period
        if tick && !self.window_focused {
            self.bg_ticks = self.bg_ticks.wrapping_add(1);
            if !self.bg_ticks.is_multiple_of(BG_TICKS) {
                return Task::none();
            }
        }
        let mut task = self.handle(msg);
        if tick {
            task = Task::batch([
                task,
                self.gh_poll(),
                self.favicon_poll(),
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
        // ui.json is fsynced: at most once a Tick, not on every drag event or keystroke
        if tick {
            self.save_ui();
        }
        task
    }

    /// Writes ui.json if the UI state changed since the last write (Tick, focus loss, exit).
    fn save_ui(&mut self) {
        let ui = self.ui_state();
        if ui != self.saved {
            persist::save_ui_state(&ui);
            self.saved = ui;
        }
    }

    fn handle(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Noop => Task::none(),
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
            Msg::LinearNode(node, r) => self.handle_linear(node, *r),
            Msg::Daemon(m) => self.handle_daemon(m),
            Msg::Nav(m) => self.handle_nav(m),
            Msg::Session(m) => self.handle_sessions(m),
            Msg::View(m) => self.handle_view(m),
            Msg::Layout(m) => self.handle_layout(m),
            Msg::Drag(m) => self.handle_drag(m),
            Msg::Term(m) => self.handle_term(m),
            Msg::Pane(m) => self.handle_panes(m),
            Msg::Palette(m) => self.handle_palette(m),
            Msg::Modal(m) => self.handle_modal(m),
            Msg::Keys(m) => self.handle_keys(m),
            Msg::Window(m) => self.handle_window(m),
            Msg::Pref(m) => {
                self.prefs.update(m);
                Task::none()
            }
            Msg::Pr(m) => self.handle_prs(m),
            Msg::Role(m) => self.handle_roles(m),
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
        let watched = (self.window_focused && self.screen == Screen::Terminal)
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

    /// Видимы панели активной вкладки на экране терминалов.
    fn sync_visible(&self) {
        let tab = (self.screen == Screen::Terminal)
            .then(|| self.ws.tab())
            .flatten();
        for (key, t) in &self.ws.terms {
            let on = tab.is_some_and(|tab| tab.grid.iter().any(|(_, k)| k == key));
            let mut s = t.shared.lock().unwrap();
            if s.visible != on {
                s.visible = on;
            }
        }
    }

    fn view(&self) -> Element<'_, Msg> {
        let t = std::time::Instant::now();
        let mut layers = vec![views::shell(self)];
        layers.extend(views::overlay(self));
        layers.extend(views::toast(self));
        layers.extend(views::dialog(self));
        if self.palette.open {
            layers.push(palette::view(&self.palette));
        }
        if let Some(kind) = &self.modal {
            layers.push(modal::view(
                kind,
                &self.fields,
                &self.launch,
                &self.roles.prompt,
                &self.keys,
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

/// Демон для окна: поднять, если нет; устаревший (старый бинарь) — обновить,
/// когда никто не работает (рестарт прервал бы агентов на полуслове).
fn bring_up_daemon(daemon: &Daemon) -> Result<String, String> {
    use protoagent_core::client::daemon::DaemonBuild;
    match daemon.connect_fresh().map_err(|e| format!("{e:#}"))?.1 {
        DaemonBuild::Current => Ok("daemon ready".into()),
        DaemonBuild::Updated => Ok("daemon updated to the new build".into()),
        DaemonBuild::Stale => {
            Ok("daemon runs an old build — restart it from the header (sessions resume)".into())
        }
    }
}

/// The native folder panel (NSOpenPanel); rfd runs it on the main thread for us.
#[cfg(target_os = "macos")]
async fn pick_folder() -> Result<String, String> {
    rfd::AsyncFileDialog::new()
        .set_title("Open project folder")
        .pick_folder()
        .await
        .map(|f| f.path().display().to_string())
        .ok_or_else(|| "cancelled".into())
}

#[cfg(not(target_os = "macos"))]
async fn pick_folder() -> Result<String, String> {
    let out = tokio::task::spawn_blocking(|| {
        std::process::Command::new("zenity")
            .args(["--file-selection", "--directory"])
            .output()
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
        Err(e) => Err(format!("folder dialog (zenity): {e}")),
    }
}

/// RGBA-снимок окна → PPM (P6) без зависимостей; конвертируется в PNG снаружи.
fn save_ppm(path: &str, s: &iced::window::Screenshot) {
    let (w, h) = (s.size.width as usize, s.size.height as usize);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in s.rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&px[..3]);
    }
    let _ = std::fs::write(path, out);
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

fn main() -> iced::Result {
    termw::prof::since_start();
    // before any thread and before the daemon starts: it inherits this environment
    #[cfg(target_os = "macos")]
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
    iced::application(App::boot, App::update, App::view)
        .title("protoagent")
        .theme(|_: &App| iced::Theme::Dark)
        .font(theme::FONT_REGULAR)
        .font(theme::FONT_MONO_BOLD)
        .font(theme::FONT_ITALIC)
        .font(theme::FONTS_SANS[0])
        .font(theme::FONTS_SANS[1])
        .default_font(theme::SANS)
        // UI scale: a setting (Settings → Interface size)
        .scale_factor(|app: &App| app.prefs.scale as f32)
        .window(window_settings())
        .subscription(App::subscription)
        .run()
}

fn window_settings() -> iced::window::Settings {
    iced::window::Settings {
        size: iced::Size::new(1440.0, 900.0),
        // a close request ends the tunnels before the exit (`WindowMsg::Close`)
        exit_on_close_request: false,
        // Wayland app_id = the .desktop file name: the dock shows its name and icon
        #[cfg(target_os = "linux")]
        platform_specific: iced::window::settings::PlatformSpecific {
            application_id: "protoagent".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(path: &str, assignments: Vec<Assignment>) -> ProjectState {
        ProjectState {
            path: path.into(),
            assignments,
            ..Default::default()
        }
    }

    fn adhoc(id: &str) -> Assignment {
        Assignment {
            id: id.into(),
            name: format!("claude-{id}"),
            agent: "claude".into(),
            adhoc: true,
            ..Default::default()
        }
    }

    /// ui.json is written on Tick, not on every message (a drag or a keystroke each fsynced).
    #[test]
    fn ui_state_is_saved_on_tick_only() {
        let mut app = App::default();
        let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        let before = app.saved.clone();
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        assert_ne!(app.ui_state(), before, "the change is in memory");
        assert_eq!(app.saved, before, "not written yet");
        let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        assert_eq!(app.saved, app.ui_state(), "the next Tick writes it");
    }

    /// Another window on the daemon may have resized a shared session's PTY: focus sends this
    /// window's grid size again, even though the grid itself did not change.
    #[test]
    fn focus_resends_pane_sizes() {
        let mut app = App::default();
        let s = SessionKey::local("s1");
        let t = workspace::TermScreen::new(ProjectKey::local("/p"), s.clone());
        let shared = std::sync::Arc::clone(&t.shared);
        app.ws.terms.insert(s, t);
        let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
        assert_eq!(shared.lock().unwrap().pending_pty, None);
        let _ = app.update(Msg::View(ViewMsg::WindowFocused(true)));
        assert_eq!(shared.lock().unwrap().pending_pty, Some((80, 24)));
    }

    /// Between Ticks a change is written when the window closes or loses focus (#313).
    /// RestartUi spawns the current executable and Shot needs a real screenshot: not here.
    #[test]
    fn ui_state_is_saved_on_close_and_focus_loss() {
        let mut app = App::default();
        let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        assert_ne!(app.saved, app.ui_state());
        let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
        assert_eq!(app.saved, app.ui_state(), "focus loss writes it");
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        let _ = app.update(Msg::Window(WindowMsg::Close));
        assert_eq!(app.saved, app.ui_state(), "Close writes it");
    }

    /// An unfocused window runs one Tick in `BG_TICKS`; focus does not reset the timer (#224).
    #[test]
    fn unfocused_window_skips_most_ticks() {
        let mut app = App::default();
        let _ = app.update(Msg::View(ViewMsg::WindowFocused(false)));
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        for _ in 1..BG_TICKS {
            let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        }
        assert_ne!(
            app.saved,
            app.ui_state(),
            "skipped Ticks do not write ui.json"
        );
        let _ = app.update(Msg::Daemon(DaemonMsg::Tick));
        assert_eq!(app.saved, app.ui_state(), "the BG_TICKS-th runs");
    }

    /// A terminal's Output skips the update tail; the next message still runs it.
    #[test]
    fn term_output_skips_the_update_tail() {
        let mut app = App::default();
        let n = app.local_node();
        n.gh.review = ["a".to_string()].into();
        let _ = app.update(Msg::Term(TermMsg::Output(SessionKey::local("a"))));
        assert!(app.local_node().live.review.is_empty(), "no tail on Output");
        let changed = TermMsg::Widget(SessionKey::local("a"), TermWidgetMsg::Changed);
        let _ = app.update(Msg::Term(changed));
        assert!(
            app.local_node().live.review.is_empty(),
            "no tail on a widget redraw"
        );
        let _ = app.update(Msg::Noop);
        assert!(
            app.local_node().live.review.contains("a"),
            "the next message syncs"
        );
    }

    #[test]
    fn suggest_budget_shapes() {
        let (high, max) = protoagent_core::store::suggest_budget(812);
        assert!(high.ends_with('M') || high.ends_with('G'));
        assert!(max.ends_with('M') || max.ends_with('G'));
    }

    #[test]
    fn a_captured_esc_still_reaches_handle_key() {
        use iced::event::Status::{Captured, Ignored};
        use keyboard::key::{Code, Named, Physical};
        let press = |key: keyboard::Key| {
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: Physical::Code(Code::Escape),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::empty(),
                text: None,
                repeat: false,
            })
        };
        let esc = || press(keyboard::Key::Named(Named::Escape));
        let a = || press(keyboard::Key::Character("a".into()));
        assert!(key_msg(esc(), Captured).is_some());
        assert!(
            key_msg(a(), Captured).is_none(),
            "typing stays in the input"
        );
        assert!(key_msg(a(), Ignored).is_some());
    }

    /// wgpu falls back only from its Auto modes; a named mode panics where it is missing.
    #[test]
    fn default_present_mode_cannot_be_unsupported() {
        assert_eq!(PRESENT_MODE, "no_vsync");
    }

    #[test]
    fn palette_open_query_nav_close() {
        let mut app = App::default();
        let _ = app.update(Msg::Palette(PaletteMsg::Open));
        assert!(app.palette.open);
        let _ = app.update(Msg::Palette(PaletteMsg::Query("view".into())));
        let _ = app.update(Msg::Palette(PaletteMsg::Move(1)));
        assert_eq!(app.palette.sel, 1);
        let _ = app.update(Msg::Palette(PaletteMsg::Move(100)));
        let n = app.palette.shown.len();
        assert_eq!(app.palette.sel, n - 1, "не выходит за список");
        let _ = app.update(Msg::Palette(PaletteMsg::Close));
        assert!(!app.palette.open);
    }

    #[test]
    fn toggles_and_tabs() {
        let mut app = App::default();
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleInspector));
        let _ = app.update(Msg::Pref(PrefMsg::ToggleDensity));
        let _ = app.update(Msg::View(ViewMsg::InspectorTab(InspectorTab::Activity)));
        assert!(!app.layout.rail_open && !app.layout.inspector_open);
        assert_eq!(app.prefs.density, theme::Density::Compact);
        assert_eq!(app.inspector_tab, InspectorTab::Activity);
    }

    /// Each `PrefMsg` writes its own `Prefs` field and no other saved App state.
    #[test]
    fn pref_msgs_touch_only_their_field() {
        type Change = fn(&mut persist::Prefs);
        let font = termw::FONT_DEFAULT + 2.0;
        let cases: [(PrefMsg, Change); 11] = [
            (PrefMsg::SetScale(1.3), |p| p.scale = 1.3),
            (PrefMsg::SetTermFont(font), |p| {
                p.term_font = termw::FONT_DEFAULT + 2.0
            }),
            (PrefMsg::SetCtrlScroll(50), |p| p.ctrl_scroll = 50),
            (PrefMsg::ToggleDensity, |p| p.density = p.density.toggle()),
            (PrefMsg::ToggleNotify, |p| p.notify = !p.notify),
            (PrefMsg::ToggleOptionMeta, |p| {
                p.option_as_meta = !p.option_as_meta
            }),
            (PrefMsg::ToggleSummaries, |p| p.summaries = !p.summaries),
            (PrefMsg::ToggleHeadlessSteps, |p| {
                p.headless_steps = !p.headless_steps
            }),
            (PrefMsg::ToggleRailDetails, |p| {
                p.rail_details = !p.rail_details
            }),
            (PrefMsg::SetCpuWarn(50.0), |p| p.cpu_warn = 50.0),
            (PrefMsg::SetRamWarn(4.0), |p| p.ram_warn = 4.0),
        ];
        for (msg, change) in cases {
            let mut app = App::default();
            let before = app.ui_state();
            let mut want = before.prefs.clone();
            change(&mut want);
            assert_ne!(want, before.prefs, "{msg:?} is a no-op");
            let _ = app.update(Msg::Pref(msg.clone()));
            let want = UiState {
                prefs: want,
                ..before
            };
            assert_eq!(app.ui_state(), want, "{msg:?}");
        }
        termw::set_font_size(termw::FONT_DEFAULT);
    }

    /// Each `LayoutMsg` changes `App::layout` alone; of `ui.json`, only the layout keys.
    #[test]
    fn layout_msgs_touch_only_the_layout() {
        use LayoutMsg::*;
        type Change = fn(&mut app::Layout);
        let at = |x| Resize(iced::Point::new(x, 0.0));
        let cases: [(Vec<LayoutMsg>, Change); 6] = [
            (vec![ToggleRail], |l| l.rail_open = false),
            (vec![ToggleInspector], |l| l.inspector_open = false),
            (vec![WindowResized(1000.0)], |l| l.window_w = 1000.0),
            (vec![PanelDrag(Some(true))], |l| l.panel_drag = Some(true)),
            (
                vec![PanelDrag(Some(true)), at(300.0), PanelDrag(None)],
                |l| l.rail_w = 300.0,
            ),
            (
                vec![PanelDrag(Some(false)), at(1040.0), PanelDrag(None)],
                |l| l.insp_w = 400.0,
            ),
        ];
        for (msgs, change) in cases {
            let mut app = App::default();
            let before = app.ui_state();
            let mut want = app.layout.clone();
            change(&mut want);
            for m in &msgs {
                let _ = app.update(Msg::Layout(m.clone()));
            }
            assert_eq!(app.layout, want, "{msgs:?}");
            let ui = app.ui_state();
            let rest = UiState {
                rail_open: before.rail_open,
                inspector_open: before.inspector_open,
                rail_w: before.rail_w,
                insp_w: before.insp_w,
                ..ui
            };
            assert_eq!(rest, before, "{msgs:?}");
        }
    }

    /// Each `PaletteMsg` that does not run an item changes `App::palette` alone, not `ui.json`.
    #[test]
    fn palette_msgs_touch_only_the_palette() {
        use PaletteMsg::*;
        type Change = fn(&mut palette::Palette);
        let cases: [(Vec<PaletteMsg>, Change); 4] = [
            (vec![Open], |p| p.open = true),
            (vec![Open, Close], |_| {}),
            (vec![Open, Query("set".into())], |p| {
                p.open = true;
                p.query = "set".into();
            }),
            (vec![Open, Move(1)], |p| {
                p.open = true;
                p.sel = 1;
            }),
        ];
        for (msgs, change) in cases {
            let mut app = App::default();
            let before = app.ui_state();
            let mut want = app.palette.clone();
            change(&mut want);
            for m in &msgs {
                let _ = app.update(Msg::Palette(m.clone()));
            }
            let key = |p: &palette::Palette| (p.open, p.query.clone(), p.sel);
            assert_eq!(key(&app.palette), key(&want), "{msgs:?}");
            assert_eq!(app.ui_state(), before, "{msgs:?}");
        }
    }

    /// The App keys its rail state by `ProjectKey`; ui.json keeps the plain paths and ids it
    /// had before: what `from_ui` reads, `ui_state` writes back unchanged.
    #[test]
    fn ui_json_keeps_its_format_through_the_keyed_app() {
        let json = serde_json::json!({
            "screen": {"kind": "project", "path": "/p"},
            "tabs": [{"layout": {"kind": "pane", "path": "/p", "id": "a1"}, "focus": "a1"}],
            "active_tab": 0,
            "order": {"/p": ["a2", "a1"]},
            "project_order": ["/q", "/p"],
            "pinned": ["/q"],
            "collapsed": ["/p"],
            "seen_ready": {"a1": "2026-10-27T10:00:00Z"},
        });
        let ui: UiState = serde_json::from_value(json.clone()).expect("ui.json");
        let app = App::from_ui(ui.clone());
        let (p, q) = (ProjectKey::local("/p"), ProjectKey::local("/q"));
        assert_eq!(app.order[&p], ["a2", "a1"]);
        assert_eq!(app.project_order, [q.clone(), p.clone()]);
        assert!(app.pinned.contains(&q) && app.collapsed.contains(&p));
        assert_eq!(app.ui_state(), ui);
        let back = serde_json::to_value(app.ui_state()).expect("serializes");
        for (k, v) in json.as_object().expect("an object") {
            assert_eq!(&back[k], v, "{k}");
        }
    }

    #[test]
    fn settings_is_a_screen_over_the_last_one() {
        let mut app = App {
            restore: None,
            ..App::default()
        };
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/p", vec![]), true)));
        let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
        let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
        // opening again keeps the section and the screen to return to
        let _ = app.update(Msg::Modal(ModalMsg::OpenSettings));
        assert_eq!(app.screen, Screen::Settings(SettingsPage::Shortcuts));
        assert_eq!(
            app.ui_state().screen,
            SavedScreen::Project { path: "/p".into() },
            "ui.json keeps the screen under Settings"
        );
        let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
    }

    #[test]
    fn role_search_stays_in_its_project() {
        let mut app = App {
            restore: None,
            ..App::default()
        };
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/a", vec![]), true)));
        let _ = app.update(Msg::Role(RoleMsg::Query("test".into())));
        assert_eq!(app.role_query_of(&ProjectKey::local("/a")), "test");
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(state("/b", vec![]), true)));
        assert_eq!(app.role_query_of(&ProjectKey::local("/b")), "");
    }

    #[test]
    fn navigation_home_project_terminal() {
        let mut app = App {
            restore: None,
            ..App::default()
        };
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
            state("/p", vec![adhoc("a1")]),
            true,
        )));
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
        // фоновое обновление не уводит с экрана
        let _ = app.update(Msg::Nav(NavMsg::Home));
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
            state("/p", vec![adhoc("a1")]),
            false,
        )));
        assert_eq!(app.screen, Screen::Home);
        let _ = app.update(Msg::Session(SessionMsg::OpenTerminal {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
        }));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.current_project(), Some(ProjectKey::local("/p")));
        assert_eq!(app.inspected().map(|(_, a)| a.id.as_str()), Some("a1"));
        assert_eq!(
            app.ui_state().tabs.len(),
            1,
            "вкладка сохраняется в ui.json"
        );
        let _ = app.update(Msg::Nav(NavMsg::Home));
        assert!(!app.ws.is_empty(), "терминалы живут во вкладках");
        let _ = app.update(Msg::Pane(PaneMsg::Close(None)));
        assert!(app.ws.is_empty());
    }

    #[test]
    fn modals_open_and_close() {
        let mut app = App::default();
        let _ = app.update(Msg::Nav(NavMsg::ProjectLoaded(
            state("/p", vec![adhoc("a1")]),
            true,
        )));
        let _ = app.update(Msg::Modal(ModalMsg::Pin {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
        }));
        assert!(matches!(app.modal, Some(modal::Kind::Pin { .. })));
        assert_eq!(
            app.fields.name, "a1",
            "the name is prefilled without the agent prefix"
        );
        // пустое имя — модалка остаётся
        let _ = app.update(Msg::Session(SessionMsg::Pin {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
            name: "  ".into(),
        }));
        assert!(app.modal.is_some());
        let _ = app.update(Msg::Modal(ModalMsg::Delete {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
            name: "x".into(),
        }));
        assert!(matches!(app.modal, Some(modal::Kind::Delete { .. })));
        let _ = app.update(Msg::Modal(ModalMsg::Close));
        assert!(app.modal.is_none());
        // папка без .protoagent → модалка инициализации, имя из папки
        let dir = std::env::temp_dir().join(format!("pa-ui-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = app.update(Msg::Nav(NavMsg::OpenProject(ProjectKey::local(
            dir.to_string_lossy(),
        ))));
        assert!(matches!(app.modal, Some(modal::Kind::Init { .. })));
        assert!(app.fields.name.starts_with("pa-ui-init-"));
    }

    #[test]
    fn budget_apply_writes_project_layer() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(format!("pa-ui-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = app.update(Msg::Session(SessionMsg::BudgetApply {
            project: ProjectKey::local(dir.to_string_lossy()),
            agent: "claude".into(),
            high: "1024M".into(),
            max: "1280M".into(),
        }));
        let f =
            std::fs::read_to_string(dir.join(".protoagent/agents.d/budget-claude.toml")).unwrap();
        assert!(f.contains("1280M"), "{f}");
        assert!(app.modal.is_none());
    }
}

#[cfg(test)]
mod view_bench {
    use super::*;
    use crate::data::{HomeCard, UiArtifact};

    /// One project with `n` sessions and `per` PR artifacts each, its screen open.
    fn big(n: usize, per: usize) -> App {
        let ids: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
        let assignments: Vec<Assignment> = ids
            .iter()
            .map(|id| Assignment {
                id: id.clone(),
                name: id.clone(),
                agent: "claude".into(),
                branch: format!("b-{id}"),
                ..Default::default()
            })
            .collect();
        let artifacts = (ids.iter())
            .flat_map(|id| {
                (0..per).map(move |j| UiArtifact {
                    assign: id.clone(),
                    kind: if j % 2 == 0 { "pr" } else { "link" }.into(),
                    url: format!("https://github.com/o/r/pull/{j}"),
                    ..Default::default()
                })
            })
            .collect();
        let mut app = App::default();
        let key = ProjectKey::local("/p");
        app.local_node().home.cards = vec![HomeCard {
            path: "/p".into(),
            assignments: assignments.clone(),
            ..Default::default()
        }];
        let mut state = ProjectState {
            path: "/p".into(),
            assignments,
            ..Default::default()
        };
        state.set_artifacts(artifacts);
        app.states.insert(key.clone(), state);
        app.screen = Screen::Project(key);
        app
    }

    /// `cargo test --release -p protoagent-ui --bin protoagent-ui view_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "timing"]
    fn view_cost() {
        for (n, per) in [(20, 10), (60, 25), (150, 40)] {
            let app = big(n, per);
            let time = |what: &str, f: &dyn Fn()| {
                f();
                let t = std::time::Instant::now();
                for _ in 0..50 {
                    f();
                }
                eprintln!(
                    "{n:>4} sessions × {per:>2} artifacts  {what:<10} {:?}",
                    t.elapsed() / 50
                );
            };
            time("view", &|| drop(app.view()));
            time("rail", &|| drop(app.rail_cards()));
            let node = NodeId::local();
            let a = &app.states[&ProjectKey::local("/p")].assignments;
            time("own_pr×n", &|| {
                for x in a {
                    std::hint::black_box(app.own_pr(&node, x));
                }
            });
        }
    }
}

/// Golden screenshots of real screens: no daemon, no window. Renders on tiny-skia so the
/// image does not depend on the GPU. A changed screen fails; the fresh render is left in
/// `target/ui-snapshots/` to look at. To accept it, delete the baseline in
/// `tests/snapshots/` and rerun.
///
/// Data: `tests/fixtures/live.json`, a recording of a real daemon's answers, fed through the
/// same handlers the app uses. Re-record with
/// `cargo test -p protoagent-ui --bin protoagent-ui record_live -- --ignored`.
#[cfg(test)]
mod snapshots {
    use super::*;
    use protoagent_core::client::daemon as client;
    use protoagent_protocol::{GithubHead, Request};
    use std::path::{Path, PathBuf};

    /// What the UI got from the daemon, as the wire carried it.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Live {
        /// unix seconds of the recording: the tests' "now", so ages do not drift
        now: i64,
        health: Option<protoagent_protocol::Health>,
        projects: Vec<protoagent_core::project::ProjectSummary>,
        snapshots: Vec<protoagent_core::project::ProjectSnapshot>,
        sessions: Vec<protoagent_protocol::SessionInfo>,
        github: protoagent_core::github::View,
        #[serde(default)]
        linear: protoagent_core::linear::View,
    }

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live.json")
    }

    fn data<T: serde::de::DeserializeOwned>(
        c: &mut protoagent_protocol::client::Connection,
        r: &Request,
    ) -> Option<T> {
        (c.call(r).ok())
            .and_then(|r| r.data)
            .and_then(|d| serde_json::from_value(d).ok())
    }

    #[test]
    #[ignore = "records the live daemon into tests/fixtures/live.json"]
    fn record_live() {
        let mut c = Daemon::local().connect().expect("the local daemon is up");
        let health = data(&mut c, &Request::Health);
        let sessions = data(&mut c, &Request::List).unwrap_or_default();
        let projects = client::projects(&mut c).expect("projects");
        let snapshots: Vec<_> = (projects.iter())
            .map(|p| client::project(&mut c, &p.path, false, false).expect("project"))
            .collect();
        let heads: Vec<GithubHead> = (snapshots.iter())
            .flat_map(|s| &s.assignments)
            .filter(|a| !a.branch.is_empty())
            .map(|a| GithubHead {
                cwd: a.cwd().to_string(),
                branch: a.branch.clone(),
            })
            .collect();
        let urls: Vec<String> = (snapshots.iter())
            .flat_map(|s| &s.artifacts)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone())
            .collect();
        // the daemon fetches in the background: ask until the answer stops growing
        let mut github = protoagent_core::github::View::default();
        for _ in 0..10 {
            let v = client::github(&mut c, urls.clone(), heads.clone(), true).expect("github");
            let done = !github.entries.is_empty() && v.entries.len() == github.entries.len();
            github = v;
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        let items: Vec<protoagent_protocol::LinearItem> = (snapshots.iter())
            .flat_map(|s| s.artifacts.iter().map(move |x| (&s.path, x)))
            .filter(|(_, x)| protoagent_core::linear::issue_id(&x.url).is_some())
            .map(|(dir, x)| protoagent_protocol::LinearItem {
                dir: dir.clone(),
                url: x.url.clone(),
            })
            .collect();
        // the node fetches what is due before it answers
        let linear = client::linear(&mut c, items).expect("linear");
        let live = Live {
            now: crate::data::now_secs(),
            health,
            projects,
            snapshots,
            sessions,
            github,
            linear,
        };
        let json = serde_json::to_string_pretty(&live).expect("fixture serializes");
        std::fs::create_dir_all(fixture().parent().expect("has a parent")).expect("mkdir");
        std::fs::write(fixture(), json).expect("fixture is written");
    }

    /// The app as it was when the fixture was recorded, on `screen`.
    fn live(screen: Screen) -> App {
        let text = std::fs::read_to_string(fixture()).expect("tests/fixtures/live.json exists");
        let live: Live = serde_json::from_str(&text).expect("fixture parses");
        data::NOW.with(|n| n.set(Some(live.now)));
        let node = NodeId::local();
        let mut app = App::default();
        let cards = (live.projects.into_iter())
            .map(|p| data::card(&node, p, &live.sessions))
            .collect();
        let home = data::HomeData {
            cards,
            daemon_ok: true,
            health: live.health,
            ..Default::default()
        };
        let _ = app.handle_daemon(app::DaemonMsg::HomeLoaded(node.clone(), home));
        for snap in live.snapshots {
            let st = data::state_from(&node, snap, false);
            app.states.insert(st.key(), st);
        }
        let _ = app.handle_daemon(app::DaemonMsg::Sessions(node.clone(), Some(live.sessions)));
        let _ = app.handle_gh(node.clone(), Ok(live.github));
        let _ = app.handle_linear(node, Ok(live.linear));
        app.screen = screen;
        app
    }

    fn check(name: &str, app: &App) {
        check_el(name, (1440.0, 900.0), app.view());
    }

    fn check_el(name: &str, size: (f32, f32), el: iced::Element<'_, Msg>) {
        std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
        let settings = iced::Settings {
            fonts: vec![
                theme::FONT_REGULAR.into(),
                theme::FONT_MONO_BOLD.into(),
                theme::FONT_ITALIC.into(),
                theme::FONTS_SANS[0].into(),
                theme::FONTS_SANS[1].into(),
            ],
            default_font: theme::SANS,
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, size, el);
        let shot = ui.snapshot(&iced::Theme::Dark).expect("snapshot renders");
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        // always write the current render for review; matches_image creates a missing file
        let fresh = root.join("../../target/ui-snapshots").join(name);
        let _ = std::fs::remove_file(fresh.with_file_name(format!("{name}-tiny-skia.png")));
        shot.matches_image(&fresh).expect("fresh render is written");
        let ok = shot
            .matches_image(root.join("tests/snapshots").join(name))
            .expect("baseline is readable");
        assert!(
            ok,
            "{name} changed: see target/ui-snapshots/{name}-tiny-skia.png"
        );
    }

    /// The recorded session with the most PR artifacts, and its project.
    fn busiest(app: &App) -> (ProjectKey, SessionKey) {
        let prs = |st: &ProjectState, id: &str| {
            (st.artifacts_by_assign.get(id).into_iter().flatten())
                .filter(|&&i| st.artifacts[i].kind == "pr")
                .count()
        };
        let (st, a) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (prs(st, &a.id), a.id.clone()))
            .expect("the fixture has a session");
        (st.key(), SessionKey::local(a.id.clone()))
    }

    /// The terminal pane's header alone: the grid is a wgpu shader the snapshots cannot draw.
    #[test]
    fn pane_head() {
        let mut app = live(Screen::Terminal);
        let (p, s) = busiest(&app);
        let mut t = workspace::TermScreen::new(p, s.clone());
        t.conn = termworker::Conn::Connected;
        app.ws.terms.insert(s.clone(), t);
        check_el(
            "pane-head",
            (1000.0, 44.0),
            views::terminal::pane_head(&app, &s),
        );
    }

    /// The rail's session menu: Open to the right / below on top.
    #[test]
    fn rail_menu() {
        let mut app = live(Screen::Home);
        let (_, s) = busiest(&app);
        app.row_menu = Some((s, app::MenuAt::Rail));
        check("rail-menu", &app);
    }

    /// Two sessions side by side: the second opened beside the first.
    #[test]
    fn terminal_split() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let other = (app.states[&p].assignments.iter())
            .map(|a| p.session(&a.id))
            .find(|k| *k != s)
            .expect("the busiest project has two sessions");
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: s,
        }));
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p,
            session: other,
            axis: pane_grid::Axis::Vertical,
        }));
        for t in app.ws.terms.values_mut() {
            t.conn = termworker::Conn::Connected;
        }
        check("terminal-split", &app);
    }

    /// Resource figures at normal, warn and alarm load.
    #[test]
    fn pane_head_heat() {
        let col = iced::widget::column([(4.0, "410 MB"), (31.0, "1.8 GB"), (61.0, "20.1 GB")].map(
            |(c, r)| {
                iced::widget::container(views::terminal::resources(
                    c,
                    r,
                    &persist::Prefs::default(),
                ))
                .padding(8)
                .into()
            },
        ));
        let el = iced::widget::container(col).style(|_| iced::widget::container::Style {
            background: Some(theme::CANVAS.into()),
            ..Default::default()
        });
        check_el("pane-head-heat", (260.0, 130.0), el.into());
    }

    #[test]
    fn home_screen() {
        check("home", &live(Screen::Home));
    }

    /// The halt popover while sessions run.
    #[test]
    fn halt_menu() {
        let mut app = live(Screen::Home);
        app.halt_menu = true;
        check("halt-menu", &app);
    }

    /// All work halted: the project screen of the busiest session, everything stopped.
    #[test]
    fn halted() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        if let Some(h) = &mut app.local_node().home.health {
            h.halted = true;
        }
        let mut list = app.local().sessions.to_vec();
        for i in &mut list {
            i.status = protoagent_protocol::Status::Stopped;
        }
        let _ = app.handle_daemon(app::DaemonMsg::Sessions(NodeId::local(), Some(list)));
        check("halted", &app);
        app.halt_menu = true;
        check("halted-menu", &app);
    }

    /// Remove… confirmed over Today, with the rail hiding projects without sessions.
    #[test]
    fn home_forget() {
        let mut app = live(Screen::Home);
        app.prefs.hide_empty = true;
        let c = (app.rail_cards().into_iter())
            .find(|c| !c.general)
            .expect("the fixture has a project");
        app.modal = Some(modal::Kind::Forget {
            project: c.key(),
            name: c.name.clone(),
        });
        check("home-forget", &app);
    }

    #[test]
    fn project_screen() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        check("project", &app);
    }

    /// History: a closed session and found conversations, idle ones with Delete…,
    /// a live one without it. The real tab reads local files, so its rows are set here.
    #[test]
    fn project_history() {
        use protoagent_core::detect::AgentSession;
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let st = app.states.get_mut(&p).expect("busiest project has a state");
        let mut a = st.assignments[0].clone();
        a.closed = true;
        st.closed = vec![a];
        let conv = |id: &str, title: &str, ago: i64, live: bool| AgentSession {
            id: id.into(),
            title: title.into(),
            updated: data::NOW.with(|n| n.get()).unwrap_or(0) - ago,
            busy: live,
            live_in: live.then(|| "Warp".into()),
        };
        st.history = vec![
            (
                "claude".into(),
                conv("c1", "Fix the pipeline graph", 120, true),
            ),
            (
                "claude".into(),
                conv("c2", "Rail tags review", 86_400, false),
            ),
            ("claude".into(), conv("c3", "", 3 * 86_400, false)),
        ];
        app.project_tab = ProjectTab::History;
        app.screen = Screen::Project(p);
        check("project-history", &app);
    }

    /// A 32 px PNG site icon: an opaque `rgb` disc on transparency.
    fn icon_png(rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(32, 32, |x, y| {
            let (dx, dy) = (x as i32 - 16, y as i32 - 16);
            match dx * dx + dy * dy < 14 * 14 {
                true => image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
                false => image::Rgba([0, 0, 0, 0]),
            }
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png)
            .expect("PNG encodes");
        out.into_inner()
    }

    /// Site icons without the network: a dark silhouette for `dark` hosts (a light tile), a
    /// bright one for the rest of the hosts in `hosts`.
    fn fake_favicons(app: &mut App, hosts: &[&str], dark: &[&str]) {
        for h in hosts {
            let rgb = if dark.contains(h) {
                [20, 20, 24]
            } else {
                [90, 160, 240]
            };
            let _ = app.handle_favicon(h.to_string(), app::favicon::decode(&icon_png(rgb)));
        }
    }

    /// Link and file artifacts: the session with the most of them, each kind's filter.
    #[test]
    fn inspector_links_files() {
        let mut app = live(Screen::Home);
        let n = |st: &ProjectState, id: &str| {
            (st.artifacts_of(id))
                .filter(|x| x.kind == "link" || x.kind == "file")
                .count()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (n(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.screen = Screen::Project(p);
        app.art_filter = Some("file".into());
        check("inspector-files", &app);
        // links: the session with the most different sites
        let hosts = |st: &ProjectState, id: &str| {
            let mut h: Vec<&str> = (st.artifacts_of(id))
                .filter(|x| x.kind == "link")
                .filter_map(|x| app::favicon_host(&x.url))
                .collect();
            h.sort();
            h.dedup();
            h.len()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (hosts(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        // a dark icon, a bright one, and a host without an icon (its initial)
        fake_favicons(&mut app, &["upd.dev", "aident.ai"], &["upd.dev"]);
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.screen = Screen::Project(p);
        app.art_filter = Some("link".into());
        check("inspector-links", &app);
    }

    /// Linear issue links as rows with state and counters: the session with the most of them,
    /// its Links filter.
    #[test]
    fn inspector_linear() {
        let mut app = live(Screen::Home);
        let linear = |st: &ProjectState, id: &str| {
            (st.artifacts_of(id))
                .filter(|x| protoagent_core::linear::issue_id(&x.url).is_some())
                .count()
        };
        let (p, id) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .max_by_key(|(st, a)| (linear(st, &a.id), a.id.clone()))
            .map(|(st, a)| (st.key(), a.id.clone()))
            .expect("the fixture has a session");
        fake_favicons(&mut app, &["github.com"], &["github.com"]);
        app.selected = Some((p.clone(), SessionKey::local(id)));
        app.art_filter = Some("link".into());
        app.screen = Screen::Project(p);
        check("inspector-linear", &app);
    }

    /// The inspector's Activity tab on a real transcript (`tests/fixtures/transcript.jsonl`).
    #[test]
    fn inspector_activity() {
        // turn times are local: render them in UTC on every machine
        std::env::set_var("TZ", "UTC");
        extern "C" {
            fn tzset();
        }
        // SAFETY: POSIX tzset takes no arguments and only re-reads TZ; no other snapshot test
        // formats a local time.
        unsafe { tzset() };
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let text = std::fs::read_to_string(fixture().with_file_name("transcript.jsonl"))
            .expect("tests/fixtures/transcript.jsonl exists");
        let mut feed = protoagent_core::activity::read(&text);
        // the subagents' transcripts sit beside it, as Claude keeps them
        let path = fixture().with_file_name("transcript.jsonl");
        feed.subagents = protoagent_core::activity::subagents(&path);
        app.activity
            .insert(s.clone(), ActivityFeed::Turns(Box::new(feed)));
        app.selected = Some((p.clone(), s));
        app.inspector_tab = InspectorTab::Activity;
        app.screen = Screen::Project(p);
        check("inspector-activity", &app);
    }

    /// A session summary takes the inspector header's place (text a small model wrote for one of
    /// the owner's sessions).
    #[test]
    fn inspector_summary() {
        let mut app = live(Screen::Home);
        let (p, s) = busiest(&app);
        let text = "Сессия про перенос сессии между нодами: бэкенд и UI-пробы готовы, открыты два \
                    PR. Не проверено на настоящей удалённой ноде, только в тестах с двумя \
                    локальными демонами.";
        let summary = protoagent_core::summary::Summary {
            text: text.into(),
            ..Default::default()
        };
        let st = app
            .states
            .get_mut(&p)
            .expect("the busiest project is loaded");
        st.summaries.insert(s.id.clone(), summary);
        app.selected = Some((p.clone(), s));
        app.screen = Screen::Project(p);
        check("inspector-summary", &app);
    }

    /// Colour tags on neighbouring rail rows, the selected one among them: rows must stay
    /// apart and the selection must read on a tinted row.
    /// The rail's second line: an idle-between-turns session with running subagents reads
    /// running and shows them; a hot one shows its load.
    #[test]
    fn rail_details() {
        let mut app = live(Screen::Home);
        let live = &mut app
            .nodes
            .get_mut(&NodeId::local())
            .expect("local node")
            .live;
        let busy = (std::sync::Arc::make_mut(&mut live.daemon_status).iter_mut())
            .find(|i| i.idle && i.status == protoagent_protocol::Status::Running)
            .expect("an idle live session in the fixture");
        busy.subagents_active = 3;
        busy.subagents_total = 340;
        busy.rss_kb = 2_500_000;
        let id = busy
            .assignment_id
            .clone()
            .expect("the busy session has an assignment");
        check("rail-details", &app);
        // a selected two-line row: the frame spans the whole row, not just the name line
        let p = (app.rail_cards().into_iter())
            .find(|c| c.assignments.iter().any(|a| a.id == id))
            .map(|c| c.key())
            .expect("the busy session's rail card");
        app.selected = Some((p, SessionKey::local(id)));
        check("rail-details-select", &app);
    }

    #[test]
    fn rail_tags() {
        let mut app = live(Screen::Home);
        let (p, _) = busiest(&app);
        let ids: Vec<String> = (app.states[&p].assignments.iter())
            .map(|a| a.id.clone())
            .collect();
        // rail order may differ from the snapshot's: tag the first four, select the second
        for (id, tag) in ids.iter().zip([0u8, 0, 1, 1]) {
            app.tab_colors.insert(id.clone(), tag);
        }
        app.selected = Some((p.clone(), SessionKey::local(ids[1].clone())));
        app.screen = Screen::Project(p.clone());
        check("rail-tags", &app);
        // an untagged selected row sits on the project card
        app.selected = Some((p.clone(), SessionKey::local(ids[4].clone())));
        check("rail-select", &app);
        // a hovered project header shows its pin and add buttons
        app.drag.proj_hover = Some(p);
        check("rail-hover", &app);
    }

    /// Two nodes with the recorded projects each: the rail overflows, so the scrollbar shows
    /// beside the project cards, and node headers sit above them.
    #[test]
    fn rail_fleet() {
        use protoagent_core::client::nodes::{Node, NodeState};
        let mut app = live(Screen::Home);
        let gpu = NodeId::new("gpu");
        app.fl.fleet.nodes.push(fleet::Remote {
            node: Node {
                id: "gpu".into(),
                host: "192.168.31.63".into(),
                socket: "/s".into(),
            },
            state: NodeState::Connected,
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
        });
        let mut cards = app.nodes[&NodeId::local()].home.cards.clone();
        for c in &mut cards {
            c.node = gpu.clone();
        }
        app.nodes.entry(gpu).or_default().home.cards = cards;
        check("rail-fleet", &app);
    }

    #[test]
    fn prs_screen() {
        let mut app = live(Screen::Home);
        let node = NodeId::local();
        let (st, a) = (app.states.values())
            .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
            .find(|(_, a)| app.own_pr(&node, a).is_some())
            .expect("the fixture has a session with its own PR");
        let (p, s) = (st.key(), SessionKey::local(a.id.clone()));
        app.selected = Some((p.clone(), s.clone()));
        app.screen = Screen::Prs(p, s);
        check("prs", &app);
    }

    #[test]
    fn settings_screens() {
        check(
            "settings-general",
            &live(Screen::Settings(SettingsPage::General)),
        );
        check(
            "settings-shortcuts",
            &live(Screen::Settings(SettingsPage::Shortcuts)),
        );
    }

    #[test]
    fn node_screen() {
        check("node", &live(Screen::Node(NodeId::local())));
    }

    #[test]
    fn queue_overlay() {
        let mut app = live(Screen::Home);
        app.queue.overlay = Overlay::Queue;
        check("queue", &app);
    }

    #[test]
    fn palette_overlay() {
        let mut app = live(Screen::Home);
        let items = app.palette_items();
        app.palette.open(&items);
        check("palette", &app);
    }

    /// The busiest project's sessions as if they ran on node gpu: a session with a branch.
    fn on_gpu(app: &mut App) -> (ProjectKey, SessionKey) {
        let (lp, _) = busiest(app);
        let text = std::fs::read_to_string(fixture()).expect("fixture");
        let rec: Live = serde_json::from_str(&text).expect("fixture parses");
        let snap = (rec.snapshots.into_iter())
            .find(|s| s.path == lp.path)
            .expect("the busiest project has a snapshot");
        let st = data::state_from(&NodeId::new("gpu"), snap, false);
        let gp = st.key();
        let a = (st.assignments.iter())
            .find(|a| !a.branch.is_empty())
            .or(st.assignments.first())
            .expect("the project has a session");
        let s = gp.session(&a.id);
        app.states.insert(gp.clone(), st);
        (gp, s)
    }

    /// Move to this machine…: the dialog with a matched clone, then its progress.
    #[test]
    fn move_dialog() {
        let mut app = live(Screen::Home);
        let (p, s) = on_gpu(&mut app);
        app.selected = Some((p.clone(), s.clone()));
        app.screen = Screen::Project(p.clone());
        let _ = app.update(Msg::Modal(ModalMsg::Move {
            project: p.clone(),
            session: s.clone(),
        }));
        let plan = protoagent_protocol::MovePlan {
            agent_session_id: "sid".into(),
            remote: "git@github.com:mikeshukshin/cancore-meta.git".into(),
            branch: "pa/pr-review-loop".into(),
            dirty: true,
            bytes: 0,
        };
        let dest = Some("/home/mike/projects/cancore/meta".to_string());
        let _ = app.update(Msg::Session(SessionMsg::MovePlanned(
            s.clone(),
            Ok((plan, dest)),
        )));
        check("move-dialog", &app);
        let phase = protoagent_core::client::moves::MovePhase::Copying {
            done: 12 << 20,
            total: 40 << 20,
        };
        let _ = app.update(Msg::Session(SessionMsg::MoveStep(s, phase)));
        check("move-progress", &app);
    }
}
