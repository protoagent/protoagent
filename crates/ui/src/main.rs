//! protoagent UI (iced): дашборд + встроенный терминал. Вид — docs/ui/prototype.html.
//! IO только в `Task::perform` / потоке воркера; update/view не блокируют.

mod app;
mod daemon;
mod data;
mod ids;
mod keys_table;
mod modal;
mod notify;
mod palette;
#[cfg(any(target_os = "macos", test))]
mod shell_env;
mod termworker;
mod views;
mod w;
mod workspace;

use app::{DragMsg, LayoutMsg};
use daemon::Daemon;
use data::{HomeData, PrefMsg, ProjectState, SavedScreen, UiState};
use iced::widget::pane_grid;
use iced::{keyboard, Element, Subscription, Task};
pub use ids::{NodeId, ProjectKey, SessionKey};
use protoagent_core::profiles;
use protoagent_core::store::{project_exists, Assignment, Store};
use protoagent_ui_lib::termw::input::{key_to_input, paste_bytes};
use protoagent_ui_lib::termw::{self, TermWidgetMsg};
use protoagent_ui_lib::theme;
use std::collections::{BTreeMap, HashMap};
use termworker::{debug, term_cmd, Conn, TermCmd};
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
}

/// Sections of the settings screen. A new one: a variant here, then its label and body in
/// `views/settings.rs` (the compiler points at both matches).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsPage {
    #[default]
    General,
    Shortcuts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Artifacts,
    Resources,
    Events,
}

/// Project screen tabs (B4)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTab {
    #[default]
    Sessions,
    Roles,
    History,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub time: String,
    pub text: String,
    /// the session it is about (None: an event of the window)
    pub session: Option<SessionKey>,
}

/// A node's session list as a stream: reconnects after a pause while its daemon is down.
fn daemon_watch(node: NodeId) -> impl iced::futures::Stream<Item = Msg> {
    let daemon = Daemon::for_node(&node);
    iced::stream::channel(
        4,
        |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
            use iced::futures::SinkExt;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
            // the thread ends on the first send after the window closed (heartbeat ≤ 5 s)
            std::thread::spawn(move || loop {
                if let Ok(mut w) = daemon.connect().and_then(|c| c.watch()) {
                    while let Ok(list) = w.next_update() {
                        if tx.send(Msg::Sessions(node.clone(), Some(list))).is_err() {
                            return;
                        }
                    }
                }
                if tx.send(Msg::Sessions(node.clone(), None)).is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
            });
            while let Some(msg) = rx.recv().await {
                if out.send(msg).await.is_err() {
                    return;
                }
            }
        },
    )
}

// ═══ сообщения ═══

// сообщения живут один update — размер варианта не важен
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Msg {
    Tick,
    /// session list pushed by a node's daemon watch; None — the daemon is unreachable
    Sessions(NodeId, Option<Vec<protoagent_protocol::SessionInfo>>),
    HomeLoaded(NodeId, HomeData),
    /// (клавиша без модификаторов — для хоткеев, с Shift/раскладкой — для ввода, модификаторы)
    /// key, key with Shift applied, modifiers, the US-layout key for a non-Latin press
    KeyInput(
        keyboard::Key,
        keyboard::Key,
        keyboard::Modifiers,
        Option<keyboard::Key>,
    ),
    // навигация
    GoHome,
    OpenGeneral,
    OpenProject(ProjectKey),
    ProjectLoaded(ProjectState, bool),
    ProjectError(String),
    PickFolder,
    FolderPicked(Result<String, String>),
    InitProject {
        project: ProjectKey,
        name: String,
        desc: String,
    },
    // сессии
    /// выбор строки в таблице — детали в инспекторе
    SelectSession {
        project: ProjectKey,
        session: SessionKey,
    },
    OpenTerminal {
        project: ProjectKey,
        session: SessionKey,
    },
    NewAdhoc {
        project: ProjectKey,
        agent: String,
    },
    /// разговор из хранилища агента → задание с этим session id → терминал (resume)
    AdoptSession {
        project: ProjectKey,
        agent: String,
        /// the agent's own conversation id, not ours
        conversation: String,
        title: String,
        /// разговор открыт где-то ещё — продолжить копией (fork), не трогая оригинал
        fork: bool,
    },
    StopAssignment {
        project: ProjectKey,
        session: SessionKey,
    },
    RestartAssignment {
        project: ProjectKey,
        session: SessionKey,
    },
    DeleteAssignment {
        project: ProjectKey,
        session: SessionKey,
    },
    PinAssignment {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    BudgetApply {
        project: ProjectKey,
        agent: String,
        high: String,
        max: String,
    },
    /// результат фоновой операции: Ok(событие) / Err(ошибка), с привязкой к заданию
    Done(Result<String, String>, Option<SessionKey>),
    SetAgent(String),
    OpenLaunch,
    RestartUi,
    /// rail drag-and-drop, handled by `App::handle_drag`
    Drag(DragMsg),
    /// rail project header: fold / unfold its sessions
    ToggleProject(ProjectKey),
    /// ★: pin a project to the top of the rail and Home (or unpin)
    PinProject(ProjectKey),
    /// next (+1) / previous (-1) session in rail tree order (Alt ↑↓, Alt+Shift ↑↓)
    StepSession(i32),
    SetLaunch(data::LaunchOpts),
    CopyText(String, &'static str),
    /// open (Some) / close the `⋯` menu of a sessions table row
    RowMenu(Option<SessionKey>),
    ProjectTab(ProjectTab),
    OpenUrl(String),
    OpenPrs {
        project: ProjectKey,
        session: SessionKey,
    },
    PrQuery(String),
    /// Open (false) / Merged (true) side of the PR screen
    PrMergedTab(bool),
    PrSelect(usize),
    PrMove(i32),
    /// M: read the PR afresh, then ask (the node of the session, url)
    PrMerge(NodeId, String),
    PrMergeReady(
        NodeId,
        String,
        Result<protoagent_core::github::PrDetail, String>,
    ),
    PrMergeConfirm(NodeId, String, protoagent_core::github::PrDetail),
    PrMerged(NodeId, String, Result<(), String>),
    /// L: failed job's log tail into the session
    /// the log went out or failed: (PR url, session, result)
    PrLogSent(String, SessionKey, Result<String, String>),
    PrSendLog {
        url: String,
        session: SessionKey,
    },
    /// a node's answer to `github`; Err = no daemon
    GhNode(NodeId, Box<Result<protoagent_core::github::View, String>>),
    /// header button: open / close the queue
    ToggleQueue,
    OverlayClose,
    QueueFilter(Option<data::SessionState>),
    /// peek a session
    PeekAt(SessionKey),
    /// next (+1) / previous (-1) of `needs_me`, in peek
    PeekStep(i32),
    PeekScreen(SessionKey, Vec<protoagent_protocol::ScreenLine>),
    /// an answer button: the option's key goes to the agent
    PeekSend(String),
    PeekReply(String),
    /// Enter: send the reply; not waiting — open the terminal
    PeekSubmit,
    /// session, the reply text, why it was not sent
    PeekReplyFailed(SessionKey, String, String),
    // демон
    StartDaemon,
    RestartDaemon,
    DaemonReady(Result<String, String>),
    // вид
    /// side panels and their widths, handled by `App::handle_layout`
    Layout(LayoutMsg),
    ToggleKeys,
    InspectorTab(InspectorTab),
    /// artifact kind filter in the inspector; None = all
    ArtFilter(Option<String>),
    /// inspector PR group: show all its PRs / only the first three
    InspectorExpand(protoagent_ui_lib::model::PrState),
    /// screen tail of an errored session for the inspector: (run key, lines)
    InspectorTail(String, Vec<(String, bool)>),
    /// выбрать сессию и открыть её лимиты (вкладка Resources инспектора)
    ShowLimits {
        project: ProjectKey,
        session: SessionKey,
    },
    // палитра
    PaletteOpen,
    PaletteClose,
    PaletteQuery(String),
    PaletteMove(i32),
    PaletteExec,
    PaletteRun(usize),
    // модалки
    ModalPin {
        project: ProjectKey,
        session: SessionKey,
    },
    ModalDelete {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    ModalBudget {
        project: ProjectKey,
        session: SessionKey,
    },
    /// role editor; role None: a new role
    ModalRole {
        project: ProjectKey,
        role: Option<String>,
    },
    RoleQuery(String),
    RoleAgent(String),
    RoleWorktree(bool),
    RoleMem(String),
    RoleLaunch(data::LaunchOpts),
    RoleExtra(String),
    RolePrompt(iced::widget::text_editor::Action),
    /// `start`: Save & start
    RoleSave {
        start: bool,
    },
    RoleStar {
        project: ProjectKey,
        role: String,
    },
    /// a live session of the role is opened instead
    RoleStart {
        project: ProjectKey,
        role: String,
    },
    /// the session started, or why not
    RoleStarted {
        project: ProjectKey,
        role: String,
        result: Result<SessionKey, String>,
    },
    RoleDelete,
    ModalName(String),
    ModalDesc(String),
    CloseModal,
    OpenSettings,
    SettingsGo(SettingsPage),
    /// back to the screen Settings was opened from
    CloseSettings,
    ModifiersChanged(keyboard::Modifiers),
    WindowFocused(bool),
    /// a settings change, handled by `Prefs::update`
    Pref(PrefMsg),
    // терминал (id сессии — у событий воркера и виджета)
    /// воркер дописал вывод в TermShared — перерисовка
    TermOutput(SessionKey),
    TermTailEnd(SessionKey),
    TermConn(SessionKey, Conn),
    Term(SessionKey, TermWidgetMsg),
    TermKey(Vec<u8>),
    TermPaste,
    TermCopy,
    /// второй шаг отправки из редактора: Enter отдельной записью
    TermSendRaw(SessionKey, Vec<u8>),
    // вкладки и панели
    ShowTerminals,
    CloseTab(usize),
    CycleTab(i32),
    PaneClicked(pane_grid::Pane),
    PaneResized(pane_grid::ResizeEvent),
    PaneDragged(pane_grid::DragEvent),
    FocusAdjacent(pane_grid::Direction),
    SplitPane(pane_grid::Axis),
    ClosePane(Option<SessionKey>),
    // отладка: снимок окна (PROTOAGENT_UI_SHOT)
    ShotNow,
    ShotTake,
    Shot(iced::window::Screenshot),
    Noop,
}

// ═══ приложение ═══

/// What floats over the shell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Overlay {
    #[default]
    Closed,
    Queue,
    Peek(SessionKey),
}

pub struct App {
    pub screen: Screen,
    /// what each node's daemon provides (`app/daemon.rs`); one entry, the local node, until
    /// the fleet (M6 stage 5) adds the nodes of `nodes.json`
    pub nodes: BTreeMap<NodeId, app::NodeView>,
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
    pub prefs: data::Prefs,
    /// side panels, their widths, the window width
    pub layout: app::Layout,
    /// The modifiers of `SessionByNumber` are held: the session list shows the numbers
    pub digit_mods_held: bool,
    /// The effective key table
    pub keys: keys_table::Keymap,
    /// What `prefs.keys` had that could not apply; shown in Settings
    pub key_warnings: Vec<String>,
    /// notifications are skipped for the session watched in a focused window
    pub window_focused: bool,
    pub inspector_tab: InspectorTab,
    pub art_filter: Option<String>,
    /// inspector PR groups shown in full
    pub insp_open: Vec<protoagent_ui_lib::model::PrState>,
    /// screen tail of the inspected errored session: (run key, lines)
    pub insp_tail: (String, Vec<(String, bool)>),
    pub overlay: Overlay,
    /// queue chip: None = all
    pub queue_filter: Option<data::SessionState>,
    pub peek_reply: String,
    /// last screen of the peeked session: (id, rows)
    pub peek_screen: (Option<SessionKey>, Vec<protoagent_protocol::ScreenLine>),
    /// an answer went out on this screen; its options are spent
    pub peek_sent: bool,
    pub palette: palette::Palette,
    pub modal: Option<modal::Kind>,
    pub fields: modal::Fields,
    /// prompt of the role editor
    pub role_prompt: iced::widget::text_editor::Content,
    pub role_query: String,
    /// the project `role_query` was typed in: other projects start with an empty search
    pub role_query_project: Option<ProjectKey>,
    /// roles whose session is being created
    pub role_starting: std::collections::BTreeSet<String>,
    pub new_agent: String,
    pub launch: data::LaunchOpts,
    /// rail tree: manual session order (ids) per project
    pub order: HashMap<ProjectKey, Vec<String>>,
    /// rail tree: manual project order, pinned and collapsed projects
    pub project_order: Vec<ProjectKey>,
    pub pinned: std::collections::BTreeSet<ProjectKey>,
    pub collapsed: std::collections::BTreeSet<ProjectKey>,
    pub drag: app::RailDrag,
    /// assignment whose `⋯` row menu is open
    pub row_menu: Option<SessionKey>,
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
            states: HashMap::new(),
            ws: Workspace::default(),
            pending_split: None,
            status_msg: String::new(),
            events: vec![],
            prefs: data::Prefs::default(),
            layout: app::Layout::default(),
            digit_mods_held: false,
            keys: keys_table::Keymap::default(),
            key_warnings: Vec::new(),
            window_focused: true,
            inspector_tab: InspectorTab::default(),
            art_filter: None,
            insp_open: Vec::new(),
            prs: app::PrsUi::default(),
            insp_tail: Default::default(),
            overlay: Overlay::default(),
            queue_filter: None,
            peek_reply: String::new(),
            peek_screen: Default::default(),
            peek_sent: false,
            palette: palette::Palette::default(),
            modal: None,
            fields: modal::Fields::default(),
            role_prompt: Default::default(),
            role_query: String::new(),
            role_query_project: None,
            role_starting: Default::default(),
            new_agent: "claude".into(),
            launch: Default::default(),
            order: HashMap::new(),
            project_order: Vec::new(),
            pinned: Default::default(),
            collapsed: Default::default(),
            drag: Default::default(),
            row_menu: None,
            project_tab: ProjectTab::default(),
            settings_back: Screen::Home,
            selected: None,
            restore: None,
            saved: UiState::default(),
        }
    }
}

fn hms() -> String {
    // локальное время: смещение берём у libc (localtime_r)
    let now = data::now_secs();
    // SAFETY: libc::tm is plain integers (and a nullable pointer), all-zero is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers come from live locals; localtime_r is the thread-safe variant.
    unsafe { libc::localtime_r(&(now as libc::time_t), &mut tm) };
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
        let app = App::from_ui(data::load_ui_state());
        let (d1, d2) = (Daemon::local(), Daemon::local());
        let mut tasks = vec![
            perform(move || bring_up_daemon(&d1), Msg::DaemonReady),
            perform(
                move || data::load_home(&d2, Vec::new()),
                |h| Msg::HomeLoaded(NodeId::local(), h),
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
                |_| Msg::ShotNow,
            ));
        }
        (app, Task::batch(tasks))
    }

    /// The window as `ui.json` left it; the screen and the tabs open once the daemon is up.
    /// The file holds the local node's paths, as before the keys (`ui_state` writes them back).
    fn from_ui(ui: UiState) -> Self {
        let mut nodes = App::default().nodes;
        if let Some(n) = nodes.get_mut(&NodeId::local()) {
            n.seen_ready = ui.seen_ready.clone();
        }
        let prefs = ui.prefs.clone().sanitized();
        termw::set_font_size(prefs.term_font);
        let (keys, key_warnings) = keys_table::Keymap::from_config(&prefs.keys);
        for w in &key_warnings {
            eprintln!("[keys] {w}");
        }
        App {
            layout: app::Layout {
                rail_open: ui.rail_open,
                inspector_open: ui.inspector_open,
                rail_w: ui.rail_w.clamp(160.0, 520.0),
                insp_w: ui.insp_w.clamp(220.0, 640.0),
                ..Default::default()
            },
            new_agent: ui.new_agent.clone(),
            launch: ui.launch.clone(),
            order: (ui.order.iter())
                .map(|(p, ids)| (ProjectKey::local(p), ids.clone()))
                .collect(),
            project_order: ui.project_order.iter().map(ProjectKey::local).collect(),
            pinned: ui.pinned.iter().map(ProjectKey::local).collect(),
            collapsed: ui.collapsed.iter().map(ProjectKey::local).collect(),
            nodes,
            prefs,
            keys,
            key_warnings,
            restore: Some(ui.clone()),
            saved: ui,
            ..Default::default()
        }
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
            Screen::Project(p) | Screen::Prs(p, _) => Some(p.clone()),
            Screen::Terminal => self.ws.focused().map(|t| t.project.clone()),
            Screen::Home | Screen::Settings(_) => None,
        }
    }

    /// Куда «New terminal»: текущий проект или General.
    pub fn new_terminal_msg(&self) -> Msg {
        Msg::NewAdhoc {
            project: self
                .current_project()
                .unwrap_or_else(|| ProjectKey::local(data::general_path())),
            agent: self.new_agent.clone(),
        }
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

    fn ui_state(&self) -> UiState {
        let screen = match &self.screen {
            Screen::Settings(_) => &self.settings_back,
            s => s,
        };
        let screen = match screen {
            Screen::Home | Screen::Settings(_) => SavedScreen::Home,
            Screen::Project(p) | Screen::Prs(p, _) => SavedScreen::Project {
                path: p.path.clone(),
            },
            Screen::Terminal => SavedScreen::Terminal {
                path: String::new(),
                id: String::new(),
            },
        };
        // ui.json keeps its format: the local node's paths. Only that node exists yet; where
        // another node's rail state goes is decided with the node rail (M6 stage 5).
        let local = |k: &&ProjectKey| k.node.is_local();
        let paths = |keys: &mut dyn Iterator<Item = &ProjectKey>| {
            keys.filter(local)
                .map(|k| k.path.clone())
                .collect::<Vec<_>>()
        };
        let state = UiState {
            rail_open: self.layout.rail_open,
            inspector_open: self.layout.inspector_open,
            new_agent: self.new_agent.clone(),
            launch: self.launch.clone(),
            rail_w: self.layout.rail_w,
            insp_w: self.layout.insp_w,
            order: (self.order.iter())
                .filter(|(k, _)| k.node.is_local())
                .map(|(k, ids)| (k.path.clone(), ids.clone()))
                .collect(),
            project_order: paths(&mut self.project_order.iter()),
            pinned: paths(&mut self.pinned.iter()).into_iter().collect(),
            collapsed: paths(&mut self.collapsed.iter()).into_iter().collect(),
            seen_ready: self.local().seen_ready.clone(),
            prefs: self.prefs.clone(),
            ..self.saved.clone()
        };
        // пока не восстановили экран — не затираем сохранённый
        if self.restore.is_some() {
            return state;
        }
        UiState {
            screen,
            tabs: self.ws.save(),
            active_tab: self.ws.active,
            ..state
        }
    }

    /// Projects of every node in rail order (pinned, manual, new).
    pub fn rail_cards(&self) -> Vec<&data::HomeCard> {
        let cards = self.nodes.values().flat_map(|n| &n.home.cards);
        data::rail_order(cards, &self.project_order, &self.pinned)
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
        perform(
            move || termw::prof::timed("refresh_state", || data::refresh_state(&d, &path)),
            |r| match r {
                Ok(s) => Msg::ProjectLoaded(s, false),
                Err(_) => Msg::Noop,
            },
        )
    }

    fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            // files (assignments, artifacts) are polled; session state is pushed by the daemon
            iced::time::every(std::time::Duration::from_secs(2)).map(|_| Msg::Tick),
            iced::window::resize_events()
                .map(|(_, size)| Msg::Layout(LayoutMsg::WindowResized(size.width))),
            // on_key_press отдаёт клавишу без Shift — для ввода нужен modified_key
            iced::event::listen_with(|e, status, _| key_msg(e, status)),
            // терминал не захватывает ModifiersChanged (Status::Ignored) — событие дойдёт
            iced::event::listen_with(|e, _, _| match e {
                iced::Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                    Some(Msg::ModifiersChanged(m))
                }
                iced::Event::Window(iced::window::Event::Focused) => Some(Msg::WindowFocused(true)),
                iced::Event::Window(iced::window::Event::Unfocused) => {
                    Some(Msg::WindowFocused(false))
                }
                _ => None,
            }),
        ];
        if std::env::var_os("PROTOAGENT_UI_DEBUG").is_some() {
            subs.push(iced::event::listen_raw(|e, status, _| {
                if let iced::Event::Keyboard(k) = &e {
                    debug(&format!("raw {k:?} status={status:?}"));
                }
                None
            }));
        }
        for id in self.nodes.keys() {
            subs.push(Subscription::run_with(id.clone(), |n| {
                daemon_watch(n.clone())
            }));
        }
        for t in self.ws.terms.values() {
            subs.push(termworker::subscription(t));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        let tick = matches!(msg, Msg::Tick);
        let mut task = self.handle(msg);
        if tick {
            task = Task::batch([
                task,
                self.gh_poll(),
                self.insp_tail_poll(),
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
        let ui = self.ui_state();
        if ui != self.saved {
            data::save_ui_state(&ui);
            self.saved = ui;
        }
        task
    }

    fn handle(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Noop => Task::none(),
            Msg::RowMenu(id) => {
                self.row_menu = id;
                Task::none()
            }
            Msg::InspectorExpand(k) => {
                match self.insp_open.iter().position(|x| *x == k) {
                    Some(i) => {
                        self.insp_open.remove(i);
                    }
                    None => self.insp_open.push(k),
                }
                Task::none()
            }
            Msg::InspectorTail(key, lines) => {
                if self.insp_tail.0 == key {
                    self.insp_tail.1 = lines;
                }
                Task::none()
            }
            Msg::ProjectTab(t) => {
                self.project_tab = t;
                Task::none()
            }
            msg @ Msg::GhNode(..) => self.handle_gh(msg),
            msg @ (Msg::ModalRole { .. }
            | Msg::RoleQuery(..)
            | Msg::RoleAgent(..)
            | Msg::RoleWorktree(..)
            | Msg::RoleMem(..)
            | Msg::RoleLaunch(..)
            | Msg::RoleExtra(..)
            | Msg::RolePrompt(..)
            | Msg::RoleSave { .. }
            | Msg::RoleStar { .. }
            | Msg::RoleStart { .. }
            | Msg::RoleStarted { .. }
            | Msg::RoleDelete) => self.handle_roles(msg),
            msg @ (Msg::OpenPrs { .. }
            | Msg::PrQuery(..)
            | Msg::PrMergedTab(..)
            | Msg::PrSelect(..)
            | Msg::PrMove(..)
            | Msg::PrMerge(..)
            | Msg::PrMergeReady(..)
            | Msg::PrMergeConfirm(..)
            | Msg::PrMerged(..)
            | Msg::PrLogSent(..)
            | Msg::PrSendLog { .. }) => self.handle_prs(msg),
            msg @ (Msg::Tick
            | Msg::Sessions(..)
            | Msg::HomeLoaded(..)
            | Msg::StartDaemon
            | Msg::RestartDaemon
            | Msg::DaemonReady(..)) => self.handle_daemon(msg),
            msg @ (Msg::ModifiersChanged(..)
            | Msg::WindowFocused(..)
            | Msg::SetAgent(..)
            | Msg::OpenLaunch
            | Msg::SetLaunch(..)
            | Msg::InspectorTab(..)
            | Msg::ArtFilter(..)
            | Msg::ShowLimits { .. }) => self.handle_view(msg),
            msg @ (Msg::ToggleQueue
            | Msg::OverlayClose
            | Msg::QueueFilter(..)
            | Msg::PeekAt(..)
            | Msg::PeekStep(..)
            | Msg::PeekScreen(..)
            | Msg::PeekSend(..)
            | Msg::PeekReply(..)
            | Msg::PeekSubmit
            | Msg::PeekReplyFailed(..)) => self.handle_queue(msg),
            Msg::KeyInput(key, typed, modifiers, latin) => {
                self.handle_key(key, typed, modifiers, latin)
            }
            msg @ (Msg::GoHome
            | Msg::OpenGeneral
            | Msg::OpenProject(..)
            | Msg::ProjectLoaded(..)
            | Msg::ProjectError(..)
            | Msg::PickFolder
            | Msg::FolderPicked(..)
            | Msg::InitProject { .. }) => self.handle_nav(msg),
            msg @ (Msg::SelectSession { .. }
            | Msg::OpenTerminal { .. }
            | Msg::NewAdhoc { .. }
            | Msg::AdoptSession { .. }
            | Msg::StopAssignment { .. }
            | Msg::RestartAssignment { .. }
            | Msg::DeleteAssignment { .. }
            | Msg::PinAssignment { .. }
            | Msg::BudgetApply { .. }
            | Msg::ToggleProject(..)
            | Msg::PinProject(..)
            | Msg::StepSession(..)) => self.handle_sessions(msg),
            Msg::Done(r, id) => {
                match r {
                    Ok(m) if m.is_empty() => {}
                    Ok(m) => self.push_event(&m, id),
                    Err(e) => self.push_event(&format!("error: {e}"), id),
                }
                Task::none()
            }
            msg @ (Msg::CopyText(..)
            | Msg::OpenUrl(..)
            | Msg::ShotNow
            | Msg::ShotTake
            | Msg::Shot(..)
            | Msg::RestartUi) => self.handle_window(msg),
            msg @ (Msg::PaletteOpen
            | Msg::PaletteClose
            | Msg::PaletteQuery(..)
            | Msg::PaletteMove(..)
            | Msg::PaletteExec
            | Msg::PaletteRun(..)) => self.handle_palette(msg),
            msg @ (Msg::ModalPin { .. }
            | Msg::ModalDelete { .. }
            | Msg::ModalBudget { .. }
            | Msg::ModalName(..)
            | Msg::ModalDesc(..)
            | Msg::CloseModal
            | Msg::OpenSettings
            | Msg::SettingsGo(..)
            | Msg::CloseSettings
            | Msg::ToggleKeys) => self.handle_modal(msg),
            Msg::Pref(m) => {
                self.prefs.update(m);
                Task::none()
            }
            Msg::Drag(m) => self.handle_drag(m),
            Msg::Layout(m) => self.handle_layout(m),
            msg @ (Msg::TermOutput(..)
            | Msg::TermTailEnd(..)
            | Msg::Term(..)
            | Msg::TermConn(..)
            | Msg::TermKey(..)
            | Msg::TermPaste
            | Msg::TermCopy
            | Msg::TermSendRaw(..)) => self.handle_term(msg),
            msg @ (Msg::ShowTerminals
            | Msg::CloseTab(..)
            | Msg::CycleTab(..)
            | Msg::PaneClicked(..)
            | Msg::PaneResized(..)
            | Msg::PaneDragged(..)
            | Msg::FocusAdjacent(..)
            | Msg::SplitPane(..)
            | Msg::ClosePane(..)) => self.handle_panes(msg),
        }
    }

    /// Восстановление окна из ui.json: вкладки (каждой сессии — ensure), экран.
    fn restore_ui(&mut self, ui: UiState) -> Vec<Task<Msg>> {
        let mut tasks = Vec::new();
        let mut tabs = ui.tabs.clone();
        // формат до вкладок: одна сессия на экране терминала
        if let SavedScreen::Terminal { path, id } = &ui.screen {
            if tabs.is_empty() && !id.is_empty() {
                tabs.push(data::SavedTab {
                    layout: data::SavedNode::Pane {
                        path: path.clone(),
                        id: id.clone(),
                    },
                    focus: id.clone(),
                });
            }
        }
        let opened = self.ws.restore(&tabs, ui.active_tab, |path, id| {
            project_exists(path) && Store::open(path).and_then(|s| s.get(id)).is_ok()
        });
        let mut projects: Vec<ProjectKey> = Vec::new();
        for (project, session) in opened {
            let (path, id, d) = (
                project.path.clone(),
                session.id.clone(),
                Daemon::for_node(&session.node),
            );
            if !projects.contains(&project) {
                projects.push(project);
            }
            tasks.push(perform(
                move || app::ensure_unless_failed(&d, &path, &id).map(|_| String::new()),
                move |r| done(r, Some(session)),
            ));
        }
        for p in &projects {
            tasks.push(self.refresh(p));
        }
        match ui.screen {
            SavedScreen::Project { path } if project_exists(&path) => {
                tasks.push(Task::done(Msg::OpenProject(ProjectKey::local(path))));
            }
            SavedScreen::Terminal { .. } if !self.ws.is_empty() => {
                self.screen = Screen::Terminal;
                self.selected = self
                    .ws
                    .focused()
                    .map(|t| (t.project.clone(), t.session.clone()));
            }
            _ => {}
        }
        tasks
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
        if self.palette.open {
            layers.push(palette::view(&self.palette, &self.palette_items()));
        }
        if let Some(kind) = &self.modal {
            layers.push(modal::view(
                kind,
                &self.fields,
                &self.launch,
                &self.role_prompt,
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

fn main() -> iced::Result {
    termw::prof::since_start();
    // before any thread and before the daemon starts: it inherits this environment
    #[cfg(target_os = "macos")]
    shell_env::import();
    if std::env::var_os("ICED_PRESENT_MODE").is_none() {
        std::env::set_var("ICED_PRESENT_MODE", PRESENT_MODE);
    }
    std::panic::set_hook(Box::new(|info| {
        let home = protoagent_core::paths::home();
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::write(home.join("ui-panic.log"), format!("PANIC: {info}\n"));
        eprintln!("PANIC: {info}");
    }));
    protoagent_core::paths::ensure_home(&protoagent_core::paths::home()).ok();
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
            name: format!("quick-{id}"),
            agent: "claude".into(),
            adhoc: true,
            ..Default::default()
        }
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
        let _ = app.update(Msg::PaletteOpen);
        assert!(app.palette.open);
        let _ = app.update(Msg::PaletteQuery("view".into()));
        let _ = app.update(Msg::PaletteMove(1));
        assert_eq!(app.palette.sel, 1);
        let _ = app.update(Msg::PaletteMove(100));
        let n = palette::filtered(&app.palette_items(), "view").len();
        assert_eq!(app.palette.sel, n - 1, "не выходит за список");
        let _ = app.update(Msg::PaletteClose);
        assert!(!app.palette.open);
    }

    #[test]
    fn toggles_and_tabs() {
        let mut app = App::default();
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleRail));
        let _ = app.update(Msg::Layout(LayoutMsg::ToggleInspector));
        let _ = app.update(Msg::Pref(PrefMsg::ToggleDensity));
        let _ = app.update(Msg::InspectorTab(InspectorTab::Events));
        assert!(!app.layout.rail_open && !app.layout.inspector_open);
        assert_eq!(app.prefs.density, theme::Density::Compact);
        assert_eq!(app.inspector_tab, InspectorTab::Events);
    }

    /// Each `PrefMsg` writes its own `Prefs` field and no other saved App state.
    #[test]
    fn pref_msgs_touch_only_their_field() {
        type Change = fn(&mut data::Prefs);
        let font = termw::FONT_DEFAULT + 2.0;
        let cases: [(PrefMsg, Change); 6] = [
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
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![]), true));
        let _ = app.update(Msg::OpenSettings);
        let _ = app.update(Msg::SettingsGo(SettingsPage::Shortcuts));
        // opening again keeps the section and the screen to return to
        let _ = app.update(Msg::OpenSettings);
        assert_eq!(app.screen, Screen::Settings(SettingsPage::Shortcuts));
        assert_eq!(
            app.ui_state().screen,
            SavedScreen::Project { path: "/p".into() },
            "ui.json keeps the screen under Settings"
        );
        let _ = app.update(Msg::CloseSettings);
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
    }

    #[test]
    fn role_search_stays_in_its_project() {
        let mut app = App {
            restore: None,
            ..App::default()
        };
        let _ = app.update(Msg::ProjectLoaded(state("/a", vec![]), true));
        let _ = app.update(Msg::RoleQuery("test".into()));
        assert_eq!(app.role_query_of(&ProjectKey::local("/a")), "test");
        let _ = app.update(Msg::ProjectLoaded(state("/b", vec![]), true));
        assert_eq!(app.role_query_of(&ProjectKey::local("/b")), "");
    }

    #[test]
    fn navigation_home_project_terminal() {
        let mut app = App {
            restore: None,
            ..App::default()
        };
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![adhoc("a1")]), true));
        assert_eq!(app.screen, Screen::Project(ProjectKey::local("/p")));
        // фоновое обновление не уводит с экрана
        let _ = app.update(Msg::GoHome);
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![adhoc("a1")]), false));
        assert_eq!(app.screen, Screen::Home);
        let _ = app.update(Msg::OpenTerminal {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
        });
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.current_project(), Some(ProjectKey::local("/p")));
        assert_eq!(app.inspected().map(|(_, a)| a.id.as_str()), Some("a1"));
        assert_eq!(
            app.ui_state().tabs.len(),
            1,
            "вкладка сохраняется в ui.json"
        );
        let _ = app.update(Msg::GoHome);
        assert!(!app.ws.is_empty(), "терминалы живут во вкладках");
        let _ = app.update(Msg::ClosePane(None));
        assert!(app.ws.is_empty());
    }

    #[test]
    fn modals_open_and_close() {
        let mut app = App::default();
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![adhoc("a1")]), true));
        let _ = app.update(Msg::ModalPin {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
        });
        assert!(matches!(app.modal, Some(modal::Kind::Pin { .. })));
        assert_eq!(app.fields.name, "a1", "имя предзаполнено без quick-");
        // пустое имя — модалка остаётся
        let _ = app.update(Msg::PinAssignment {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
            name: "  ".into(),
        });
        assert!(app.modal.is_some());
        let _ = app.update(Msg::ModalDelete {
            project: ProjectKey::local("/p"),
            session: SessionKey::local("a1"),
            name: "x".into(),
        });
        assert!(matches!(app.modal, Some(modal::Kind::Delete { .. })));
        let _ = app.update(Msg::CloseModal);
        assert!(app.modal.is_none());
        // папка без .protoagent → модалка инициализации, имя из папки
        let dir = std::env::temp_dir().join(format!("pa-ui-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = app.update(Msg::OpenProject(ProjectKey::local(dir.to_string_lossy())));
        assert!(matches!(app.modal, Some(modal::Kind::Init { .. })));
        assert!(app.fields.name.starts_with("pa-ui-init-"));
    }

    #[test]
    fn budget_apply_writes_project_layer() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(format!("pa-ui-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = app.update(Msg::BudgetApply {
            project: ProjectKey::local(dir.to_string_lossy()),
            agent: "claude".into(),
            high: "1024M".into(),
            max: "1280M".into(),
        });
        let f =
            std::fs::read_to_string(dir.join(".protoagent/agents.d/budget-claude.toml")).unwrap();
        assert!(f.contains("1280M"), "{f}");
        assert!(app.modal.is_none());
    }
}
