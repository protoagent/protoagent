//! protoagent UI (iced): дашборд + встроенный терминал. Вид — docs/ui/prototype.html.
//! IO только в `Task::perform` / потоке воркера; update/view не блокируют.

mod data;
mod modal;
mod palette;
mod views;
mod w;
mod workspace;

use data::{HomeData, ProjectState, SavedScreen, UiState};
use iced::widget::pane_grid;
use iced::{keyboard, Element, Subscription, Task};
use protoagent_core::profiles;
use protoagent_core::store::{project_exists, Assignment, Store};
use protoagent_protocol::client::{self, Connection};
use protoagent_ui_lib::termw::{self, TermShared, TermWidgetMsg};
use protoagent_ui_lib::theme;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
pub use workspace::{TermScreen, Workspace};

// ═══ терминальный воркер ═══

#[derive(Debug, Clone)]
enum TermCmd {
    Input(Vec<u8>),
    /// разбудить воркер: появился pending_pty (resize)
    Wake,
}

/// Каналы команд в воркеры открытых терминалов: id сессии → отправитель.
static CMD_TX: Mutex<Option<HashMap<String, crossbeam_channel::Sender<TermCmd>>>> =
    Mutex::new(None);

fn term_cmd(id: &str, cmd: TermCmd) {
    let map = CMD_TX.lock().unwrap();
    let tx = map.as_ref().and_then(|m| m.get(id));
    debug(&format!("term_cmd {id}: worker={} {cmd:?}", tx.is_some()));
    if let Some(tx) = tx {
        if matches!(cmd, TermCmd::Input(_)) {
            termw::prof::key();
        }
        let _ = tx.send(cmd);
    }
}

/// PROTOAGENT_UI_DEBUG=1 — трассировка ввода в stderr.
fn debug(msg: &str) {
    if std::env::var_os("PROTOAGENT_UI_DEBUG").is_some() {
        eprintln!("[ui] {msg}");
    }
}

/// Состояние подключения терминала (шапка экрана).
#[derive(Debug, Clone, PartialEq)]
pub enum Conn {
    Connecting,
    Connected,
    Exited { status: String, code: i32 },
    Lost,
}

/// Terminal subscription data: iced tells subscriptions apart by the data hash, so only the
/// session id is hashed (pane closed → subscription dropped → worker exits).
struct TermSub {
    id: String,
    path: String,
    shared: Arc<Mutex<TermShared>>,
}

impl std::hash::Hash for TermSub {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        ("term", &self.id).hash(h);
    }
}

/// Поток: attach к сессии демона, вывод → UI, ввод/resize → PTY, реконнект с cursor.
fn worker_loop(
    id: String,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
) {
    use protoagent_protocol::client::AttachEvent;
    let mut cursor: u64 = 0;
    let mut restart_ok = false;
    // подписка снята (ушли с экрана/открыли другую сессию) → tx закрыт → выходим
    while !tx.is_closed() {
        let Ok(mut conn) = Connection::connect() else {
            let _ = tx.send(Msg::TermConn(id.clone(), Conn::Lost));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };
        if restart_ok {
            if let Ok(store) = Store::open(&workdir) {
                let _ = ensure_and_record(&store, &id);
            }
        }
        let t_attach = std::time::Instant::now();
        let mut fed = 0usize;
        let mut stream = match conn.attach_at(&id, cursor) {
            Ok(s) => s,
            // сессию удалили (из CLI, другим окном) — панель закрывается сама
            Err(e) if e.to_string().contains("not found") => {
                let _ = tx.send(Msg::ClosePane(Some(id.clone())));
                return;
            }
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                continue;
            }
        };
        // новый коннект — PTY должен узнать актуальный размер
        if let Some((c, r)) = {
            let s = shared.lock().unwrap();
            Some((s.cols() as u16, s.rows() as u16))
        } {
            let _ = stream.send_resize(c, r);
        }
        // UI будим не чаще FRAME: на поток вывода — ~120 пересборок окна в секунду, а не на каждую порцию;
        // первая порция после тишины (эхо клавиши) уходит сразу
        const FRAME: std::time::Duration = std::time::Duration::from_millis(8);
        let mut dirty = false;
        let mut last_sent = std::time::Instant::now() - FRAME;
        let exited = loop {
            loop {
                match cmd_rx.try_recv() {
                    Ok(TermCmd::Input(d)) => {
                        restart_ok = true;
                        let _ = stream.send_input(&d);
                    }
                    Ok(TermCmd::Wake) => {}
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    // иначе wait_ready возвращался бы сразу — холостой цикл
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                }
            }
            if let Some((c, r)) = shared.lock().unwrap().pending_pty.take() {
                let _ = stream.send_resize(c, r);
            }
            // весь накопленный вывод — одним сообщением: один redraw вместо N
            let mut out = Vec::new();
            let r = stream.pump_with(|data| out.extend_from_slice(data));
            // разбор здесь, а не в UI-потоке: реплей лога (мегабайты) не морозит окно;
            // кусками — отрисовка не ждёт lock весь реплей
            if !out.is_empty() {
                fed += out.len();
                for chunk in out.chunks(64 * 1024) {
                    shared.lock().unwrap().feed(chunk);
                }
                dirty = true;
            }
            if dirty && last_sent.elapsed() >= FRAME {
                // скрытая панель: содержимое уже в TermShared, нарисуется при показе
                if shared.lock().unwrap().visible {
                    let _ = tx.send(Msg::TermOutput(id.clone()));
                }
                dirty = false;
                last_sent = std::time::Instant::now();
            }
            match r {
                Ok(Some(AttachEvent::TailEnd { .. })) => {
                    if termw::prof::on() {
                        eprintln!(
                            "[restore] {id}: tail_end {:.0}ms after start, attach→tail {:.0}ms, {}KB",
                            termw::prof::since_start().as_secs_f64() * 1e3,
                            t_attach.elapsed().as_secs_f64() * 1e3,
                            fed / 1024
                        );
                    }
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Connected));
                    let _ = tx.send(Msg::TermTailEnd(id.clone()));
                }
                Ok(Some(AttachEvent::Gap { .. })) => {
                    // дальше полный хвост; сброс тут же — до следующего feed
                    let mut s = shared.lock().unwrap();
                    let (c, r, focused) = (s.cols(), s.rows(), s.focused);
                    *s = TermShared::new(c, r);
                    s.focused = focused;
                }
                Ok(Some(AttachEvent::Status { status, exit_code })) => {
                    let _ = tx.send(Msg::TermConn(
                        id.clone(),
                        Conn::Exited {
                            status,
                            code: exit_code,
                        },
                    ));
                    break true;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Lost));
                    break false;
                }
            }
            if tx.is_closed() {
                return;
            }
            // спим до ввода или вывода — без опроса; таймаут — чтобы заметить закрытие подписки
            let mut wait = if dirty {
                FRAME.saturating_sub(last_sent.elapsed())
            } else {
                std::time::Duration::from_millis(500)
            };
            // a synchronized update without its ESU is shown at the deadline
            let deadline = {
                let mut s = shared.lock().unwrap();
                if s.expire_sync() {
                    dirty = true;
                }
                s.sync_deadline()
            };
            if let Some(t) = deadline {
                wait = wait.min(t.saturating_duration_since(std::time::Instant::now()));
            }
            stream.wait_ready(&cmd_rx, wait);
        };
        if dirty {
            let _ = tx.send(Msg::TermOutput(id.clone()));
        }
        cursor = stream.cursor;
        drop(stream);
        if !exited {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        }
        // агент завершился: клавиша → resume; Restart снаружи → сессия снова running
        loop {
            match cmd_rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(TermCmd::Wake) => {}
                Ok(TermCmd::Input(_)) => {
                    restart_ok = true;
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Connecting));
                    break;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if tx.is_closed() {
                        return;
                    }
                    let running = Connection::connect()
                        .and_then(|mut c| c.list())
                        .map(|l| l.iter().any(|i| i.name == id && i.status == "running"))
                        .unwrap_or(false);
                    if running {
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

// ═══ модель ═══

#[derive(Default, Clone, Debug, PartialEq)]
pub enum Screen {
    #[default]
    Home,
    Project(String),
    /// вкладки и панели — в `App::ws`
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Artifacts,
    Resources,
    Events,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub time: String,
    pub text: String,
    /// задание, к которому относится (None — общее событие окна)
    pub id: Option<String>,
}

// ═══ сообщения ═══

// сообщения живут один update — размер варианта не важен
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Msg {
    Tick,
    HomeLoaded(HomeData),
    /// (клавиша без модификаторов — для хоткеев, с Shift/раскладкой — для ввода, модификаторы)
    KeyInput(keyboard::Key, keyboard::Key, keyboard::Modifiers),
    WindowResized(f32),
    // навигация
    GoHome,
    OpenGeneral,
    OpenProject(String),
    ProjectLoaded(ProjectState, bool),
    ProjectError(String),
    PickFolder,
    FolderPicked(Result<String, String>),
    InitProject {
        path: String,
        name: String,
        desc: String,
    },
    // сессии
    /// выбор строки в таблице — детали в инспекторе
    SelectSession {
        path: String,
        id: String,
    },
    OpenTerminal {
        path: String,
        id: String,
    },
    NewAdhoc {
        path: String,
        agent: String,
    },
    /// разговор из хранилища агента → задание с этим session id → терминал (resume)
    AdoptSession {
        path: String,
        agent: String,
        id: String,
        title: String,
        /// разговор открыт где-то ещё — продолжить копией (fork), не трогая оригинал
        fork: bool,
    },
    StopAssignment {
        path: String,
        id: String,
    },
    RestartAssignment {
        path: String,
        id: String,
    },
    DeleteAssignment {
        path: String,
        id: String,
    },
    PinAssignment {
        path: String,
        id: String,
        name: String,
    },
    BudgetApply {
        path: String,
        agent: String,
        high: String,
        max: String,
    },
    /// результат фоновой операции: Ok(событие) / Err(ошибка), с привязкой к заданию
    Done(Result<String, String>, Option<String>),
    SetAgent(String),
    OpenLaunch,
    RestartUi,
    /// Some(true) — тянем границу левой панели, Some(false) — правой, None — отпустили
    PanelDrag(Option<bool>),
    /// перетаскивание сессии в левой панели: нажали / отпустили над сессией
    SessPress(String),
    SessRelease { path: String, id: String },
    /// курсор вошёл на сессию (во время переноса — сразу меняем местами)
    SessEnter { path: String, id: String },
    SessExit(String),
    RailResize(iced::Point),
    SetLaunch(data::LaunchOpts),
    Sync,
    CopyText(String, &'static str),
    OpenUrl(String),
    // демон
    StartDaemon,
    RestartDaemon,
    DaemonReady(Result<String, String>),
    // вид
    ToggleRail,
    ToggleInspector,
    ToggleDensity,
    InspectorTab(InspectorTab),
    /// выбрать сессию и открыть её лимиты (вкладка Resources инспектора)
    ShowLimits {
        path: String,
        id: String,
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
        path: String,
        id: String,
    },
    ModalDelete {
        path: String,
        id: String,
        name: String,
    },
    ModalBudget {
        path: String,
        id: String,
    },
    ModalName(String),
    ModalDesc(String),
    CloseModal,
    OpenSettings,
    CtrlHeld(bool),
    WindowFocused(bool),
    SetScale(f64),
    SetCtrlScroll(u32),
    // терминал (id сессии — у событий воркера и виджета)
    /// воркер дописал вывод в TermShared — перерисовка
    TermOutput(String),
    TermTailEnd(String),
    TermConn(String, Conn),
    Term(String, TermWidgetMsg),
    TermKey(Vec<u8>),
    TermPaste,
    TermCopy,
    /// второй шаг отправки из редактора: Enter отдельной записью
    TermSendRaw(String, Vec<u8>),
    Blink,
    // вкладки и панели
    ShowTerminals,
    SelectTab(usize),
    CloseTab(usize),
    CycleTab(i32),
    PaneClicked(pane_grid::Pane),
    PaneResized(pane_grid::ResizeEvent),
    PaneDragged(pane_grid::DragEvent),
    FocusAdjacent(pane_grid::Direction),
    SplitPane(pane_grid::Axis),
    ClosePane(Option<String>),
    // отладка: снимок окна (PROTOAGENT_UI_SHOT)
    ShotNow,
    ShotTake,
    Shot(iced::window::Screenshot),
    Noop,
}

// ═══ приложение ═══

pub struct App {
    pub screen: Screen,
    pub home: HomeData,
    /// загруженные проекты по каноническому пути
    pub states: HashMap<String, ProjectState>,
    /// открытые терминалы: вкладки × панели
    pub ws: Workspace,
    /// следующий открытый терминал встанет сплитом рядом с активной панелью
    pending_split: Option<pane_grid::Axis>,
    pub daemon_ok: bool,
    pub daemon_stale: bool,
    pub status_msg: String,
    pub events: Vec<Event>,
    pub density: theme::Density,
    pub rail_open: bool,
    pub inspector_open: bool,
    /// Ctrl зажат — в списке сессий подсказки Ctrl+1…0
    pub ctrl_held: bool,
    /// курсор мигает, только пока окно в фокусе и недавно был ввод
    pub window_focused: bool,
    pub last_input: std::time::Instant,
    pub inspector_tab: InspectorTab,
    pub palette: palette::Palette,
    pub modal: Option<modal::Kind>,
    pub fields: modal::Fields,
    pub new_agent: String,
    pub launch: data::LaunchOpts,
    /// ширина левой панели и идёт ли перетаскивание её границы
    pub rail_w: f32,
    pub panel_drag: Option<bool>,
    pub insp_w: f32,
    pub order: HashMap<String, Vec<String>>,
    pub sess_drag: Option<String>,
    /// за этот перенос порядок уже менялся (тогда отпускание — не клик)
    pub sess_moved: bool,
    pub sess_hover: Option<String>,
    /// задание в инспекторе вне экрана терминала: (путь проекта, id)
    pub selected: Option<(String, String)>,
    /// скорость вывода: id → (байт на прошлом опросе, когда, байт/с)
    pub rates: HashMap<String, (u64, std::time::Instant, f64)>,
    pub window_w: f32,
    /// масштаб интерфейса (настройки)
    pub scale: f64,
    /// строк за щелчок колеса с Ctrl (настройки)
    pub ctrl_scroll: u32,
    /// экран из ui.json, открывается когда демон готов
    restore: Option<UiState>,
    saved: UiState,
}

impl Default for App {
    fn default() -> Self {
        Self {
            screen: Screen::Home,
            home: HomeData::default(),
            states: HashMap::new(),
            ws: Workspace::default(),
            pending_split: None,
            daemon_ok: false,
            daemon_stale: false,
            status_msg: String::new(),
            events: vec![],
            density: theme::Density::default(),
            rail_open: true,
            inspector_open: true,
            ctrl_held: false,
            window_focused: true,
            last_input: std::time::Instant::now(),
            inspector_tab: InspectorTab::default(),
            palette: palette::Palette::default(),
            modal: None,
            fields: modal::Fields::default(),
            new_agent: "claude".into(),
            launch: Default::default(),
            rail_w: views::RAIL_W,
            panel_drag: None,
            insp_w: views::INSPECTOR_W,
            order: HashMap::new(),
            sess_drag: None,
            sess_moved: false,
            sess_hover: None,
            selected: None,
            rates: HashMap::new(),
            window_w: 1440.0,
            scale: theme::UI_SCALE,
            ctrl_scroll: data::default_ctrl_scroll(),
            restore: None,
            saved: UiState::default(),
        }
    }
}

fn hms() -> String {
    // локальное время: смещение берём у libc (localtime_r)
    let now = data::now_secs();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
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

fn done(r: anyhow::Result<String>, id: Option<String>) -> Msg {
    Msg::Done(r.map_err(|e| format!("{e:#}")), id)
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let ui = data::load_ui_state();
        let app = App {
            density: ui.density,
            rail_open: ui.rail_open,
            inspector_open: ui.inspector_open,
            new_agent: ui.new_agent.clone(),
            launch: ui.launch.clone(),
            rail_w: ui.rail_w.clamp(160.0, 520.0),
            insp_w: ui.insp_w.clamp(220.0, 640.0),
            order: ui.order.clone(),
            scale: ui.scale.clamp(0.8, 2.0),
            ctrl_scroll: ui.ctrl_scroll.clamp(1, 200),
            restore: Some(ui.clone()),
            saved: ui,
            ..Default::default()
        };
        let mut tasks = vec![
            perform(bring_up_daemon, Msg::DaemonReady),
            perform(data::load_home, Msg::HomeLoaded),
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

    pub fn push_event(&mut self, text: &str, id: Option<String>) {
        let time = hms();
        self.status_msg = text.to_string();
        self.events.push(Event {
            time,
            text: text.to_string(),
            id,
        });
        if self.events.len() > 200 {
            self.events.remove(0);
        }
    }

    /// Проект текущего экрана (для терминала — его проект).
    pub fn current_project_path(&self) -> Option<String> {
        match &self.screen {
            Screen::Project(p) => Some(p.clone()),
            Screen::Terminal => self.ws.focused().map(|t| t.path.clone()),
            Screen::Home => None,
        }
    }

    /// Куда «New terminal»: текущий проект или General.
    pub fn new_terminal_msg(&self) -> Msg {
        Msg::NewAdhoc {
            path: self
                .current_project_path()
                .unwrap_or_else(data::general_path),
            agent: self.new_agent.clone(),
        }
    }

    /// Сессия в инспекторе: открытый терминал, иначе выбранная, иначе первая в проекте.
    pub fn inspected(&self) -> Option<(&ProjectState, &Assignment)> {
        let (path, id) = match (&self.screen, self.ws.focused(), &self.selected) {
            (Screen::Terminal, Some(t), _) => (t.path.clone(), Some(t.id.clone())),
            (_, _, Some((p, i))) => (p.clone(), Some(i.clone())),
            _ => (self.current_project_path()?, None),
        };
        let p = self.states.get(&path)?;
        let a = match id {
            Some(id) => p.assignments.iter().find(|a| a.id == id)?,
            None => p.assignments.first()?,
        };
        Some((p, a))
    }

    fn find(&self, id: &str) -> Option<(&ProjectState, &Assignment)> {
        self.states
            .values()
            .find_map(|p| p.assignments.iter().find(|a| a.id == id).map(|a| (p, a)))
    }

    fn name_of(&self, id: &str) -> String {
        self.find(id)
            .map(|(_, a)| a.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    fn ui_state(&self) -> UiState {
        let screen = match &self.screen {
            Screen::Home => SavedScreen::Home,
            Screen::Project(p) => SavedScreen::Project { path: p.clone() },
            Screen::Terminal => SavedScreen::Terminal {
                path: String::new(),
                id: String::new(),
            },
        };
        // пока не восстановили экран — не затираем сохранённый
        if self.restore.is_some() {
            return UiState {
                rail_open: self.rail_open,
                inspector_open: self.inspector_open,
                density: self.density,
                new_agent: self.new_agent.clone(),
                scale: self.scale,
                ctrl_scroll: self.ctrl_scroll,
                launch: self.launch.clone(),
                rail_w: self.rail_w,
                insp_w: self.insp_w,
                order: self.order.clone(),
                ..self.saved.clone()
            };
        }
        UiState {
            screen,
            rail_open: self.rail_open,
            inspector_open: self.inspector_open,
            density: self.density,
            new_agent: self.new_agent.clone(),
            tabs: self.ws.save(),
            active_tab: self.ws.active,
            scale: self.scale,
            ctrl_scroll: self.ctrl_scroll,
            launch: self.launch.clone(),
            rail_w: self.rail_w,
            insp_w: self.insp_w,
            order: self.order.clone(),
        }
    }

    fn refresh(&self, path: String) -> Task<Msg> {
        perform(
            move || termw::prof::timed("refresh_state", || data::refresh_state(&path)),
            |r| match r {
                Ok(s) => Msg::ProjectLoaded(s, false),
                Err(_) => Msg::Noop,
            },
        )
    }

    fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            iced::time::every(std::time::Duration::from_secs(2)).map(|_| Msg::Tick),
            iced::window::resize_events().map(|(_, size)| Msg::WindowResized(size.width)),
            // on_key_press отдаёт клавишу без Shift — для ввода нужен modified_key
            iced::event::listen_with(|e, status, _| match (e, status) {
                (
                    iced::Event::Keyboard(keyboard::Event::KeyPressed {
                        key,
                        modified_key,
                        modifiers,
                        ..
                    }),
                    iced::event::Status::Ignored,
                ) => Some(Msg::KeyInput(key, modified_key, modifiers)),
                _ => None,
            }),
            // терминал не захватывает ModifiersChanged (Status::Ignored) — событие дойдёт
            iced::event::listen_with(|e, _, _| match e {
                iced::Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                    Some(Msg::CtrlHeld(m.control() && !m.shift() && !m.alt()))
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
        if self.blinking() {
            subs.push(iced::time::every(std::time::Duration::from_millis(530)).map(|_| Msg::Blink));
        }
        for t in self.ws.terms.values() {
            let (id, path, shared) = (t.id.clone(), t.path.clone(), Arc::clone(&t.shared));
            // id подписки = сессия: панель закрыли → iced снимает поток (воркер выходит)
            subs.push(Subscription::run_with(
                TermSub { id, path, shared },
                |d: &TermSub| {
                    let (id, path, shared) = (d.id.clone(), d.path.clone(), Arc::clone(&d.shared));
                    iced::stream::channel(64, move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                    use iced::futures::SinkExt;
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                    let (ctx, crx) = crossbeam_channel::unbounded();
                    CMD_TX
                        .lock()
                        .unwrap()
                        .get_or_insert_with(HashMap::new)
                        .insert(id.clone(), ctx);
                    std::thread::spawn(move || worker_loop(id, path, shared, crx, tx));
                    while let Some(msg) = rx.recv().await {
                        if out.send(msg).await.is_err() {
                            return;
                        }
                    }
                    })
                },
            ));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        if matches!(msg, Msg::KeyInput(..) | Msg::Term(..)) {
            self.last_input = std::time::Instant::now();
        }
        let task = self.handle(msg);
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
            Msg::Tick => {
                // мигание остановилось (простой) — курсор не должен застыть погашенным
                self.cursor_steady();
                self.daemon_stale = client::daemon_stale();
                let mut tasks = vec![perform(
                    || termw::prof::timed("load_home", data::load_home),
                    Msg::HomeLoaded,
                )];
                if let Some(p) = self.current_project_path() {
                    tasks.push(self.refresh(p));
                }
                if let Some((p, _)) = &self.selected {
                    if Some(p) != self.current_project_path().as_ref() {
                        tasks.push(self.refresh(p.clone()));
                    }
                }
                Task::batch(tasks)
            }
            Msg::HomeLoaded(h) => {
                self.daemon_ok = h.daemon_ok;
                self.home = h;
                Task::none()
            }
            Msg::WindowResized(w) => {
                self.window_w = w;
                Task::none()
            }
            Msg::KeyInput(key, typed, modifiers) => self.handle_key(key, typed, modifiers),
            Msg::CtrlHeld(on) => {
                self.ctrl_held = on;
                Task::none()
            }
            Msg::WindowFocused(on) => {
                self.window_focused = on;
                self.cursor_steady();
                Task::none()
            }

            // ——— навигация ———
            Msg::GoHome => {
                self.screen = Screen::Home;
                Task::none()
            }
            Msg::OpenGeneral => Task::done(Msg::OpenProject(data::general_path())),
            Msg::OpenProject(path) => {
                if !project_exists(&path) && path != data::general_path() {
                    self.fields = modal::Fields {
                        name: std::path::Path::new(&path)
                            .file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        desc: String::new(),
                    };
                    self.modal = Some(modal::Kind::Init { path });
                    return modal_focus();
                }
                perform(
                    move || data::open_project(&path),
                    |r| match r {
                        Ok(s) => Msg::ProjectLoaded(s, true),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }
            Msg::ProjectLoaded(mut state, navigate) => {
                let path = state.path.clone();
                if let Some(ord) = self.order.get(&path) {
                    // новые (нет в списке) — сверху, как раньше; остальные — в ручном порядке
                    state.assignments.sort_by_key(|a| {
                        ord.iter().position(|x| *x == a.id).map_or(0, |i| i + 1)
                    });
                }
                self.track_rates(&state);
                self.states.insert(path.clone(), state);
                if navigate {
                    self.screen = Screen::Project(path);
                    self.selected = None;
                }
                Task::none()
            }
            Msg::ProjectError(e) => {
                self.push_event(&e, None);
                Task::none()
            }
            Msg::PickFolder => Task::perform(pick_folder(), Msg::FolderPicked),
            Msg::FolderPicked(Ok(path)) => Task::done(Msg::OpenProject(path)),
            Msg::FolderPicked(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
                Task::none()
            }
            Msg::InitProject { path, name, desc } => {
                self.modal = None;
                perform(
                    move || {
                        protoagent_core::store::project_init(&path, name.trim(), desc.trim())
                            .map(|_| path)
                    },
                    |r| match r {
                        Ok(path) => Msg::OpenProject(path),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }

            // ——— сессии ———
            Msg::SelectSession { path, id } => {
                self.selected = Some((path, id));
                self.inspector_open = true;
                Task::none()
            }
            Msg::OpenTerminal { path, id } => {
                let name = self.name_of(&id);
                self.push_event(
                    &format!("ensure: {name} guaranteed running · attached with full history"),
                    Some(id.clone()),
                );
                self.selected = Some((path.clone(), id.clone()));
                self.screen = Screen::Terminal;
                // уже открыта — переход к панели; иначе новая вкладка или сплит
                let split = self.pending_split.take();
                self.ws.open(&path, &id, split);
                let (p2, i2) = (path.clone(), id.clone());
                Task::batch([
                    perform(
                        move || {
                            let store = Store::open(&p2)?;
                            ensure_and_record(&store, &i2).map(|_| String::new())
                        },
                        move |r| done(r, Some(id)),
                    ),
                    self.refresh(path),
                ])
            }
            Msg::AdoptSession {
                path,
                agent,
                id,
                title,
                fork,
            } => {
                let verb = if fork { "fork" } else { "resume" };
                self.push_event(&format!("{verb} {agent} conversation: {title}"), None);
                let args = if agent.starts_with("claude") {
                    self.launch.args()
                } else {
                    Vec::new()
                };
                perform(
                    move || adopt_session(&path, &agent, &id, &title, fork, args),
                    |r| match r {
                        Ok((id, path)) => Msg::OpenTerminal { path, id },
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            Msg::NewAdhoc { path, agent } => {
                self.push_event(&format!("starting {agent}…"), None);
                // флаги — claude-специфичные; другим агентам не передаём
                let opts = agent.starts_with("claude").then(|| self.launch.clone());
                perform(
                    move || new_adhoc_session(&path, &agent, opts),
                    |r| match r {
                        Ok((id, path)) => Msg::OpenTerminal { path, id },
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            Msg::StopAssignment { path, id } => {
                let name = self.name_of(&id);
                self.push_event(
                    &format!("stop {name}: SIGTERM group → 5s → SIGKILL"),
                    Some(id.clone()),
                );
                let refresh = self.refresh(path);
                let i2 = id.clone();
                perform(
                    move || {
                        client::connect_or_spawn()?.call_stop(&i2)?;
                        Ok(format!("{i2} stopped"))
                    },
                    move |r| done(r.map(|_| "stopped".into()), Some(id)),
                )
                .chain(refresh)
            }
            Msg::RestartAssignment { path, id } => {
                let name = self.name_of(&id);
                self.push_event(
                    &format!("resume {name}: same agent session id"),
                    Some(id.clone()),
                );
                let refresh = self.refresh(path.clone());
                let i2 = id.clone();
                perform(
                    move || {
                        let store = Store::open(&path)?;
                        // Restart из терминала работающей сессии = stop + resume
                        if let Ok(mut c) = Connection::connect() {
                            if c.list()?
                                .iter()
                                .any(|i| i.name == i2 && i.status == "running")
                            {
                                c.call_stop(&i2)?;
                            }
                        }
                        ensure_and_record(&store, &i2).map(|_| "running".to_string())
                    },
                    move |r| done(r, Some(id)),
                )
                .chain(refresh)
            }
            Msg::DeleteAssignment { path, id } => {
                self.modal = None;
                let name = self.name_of(&id);
                self.ws.close_id(&id);
                if self.screen == Screen::Terminal && self.ws.is_empty() {
                    self.screen = Screen::Project(path.clone());
                }
                if self.selected.as_ref().is_some_and(|(_, i)| *i == id) {
                    self.selected = None;
                }
                let refresh = self.refresh(path.clone());
                perform(
                    move || {
                        let store = Store::open(&path)?;
                        let a = store.get(&id)?;
                        if let Ok(mut c) = client::connect_or_spawn() {
                            let _ = c.delete(&a.id);
                        }
                        store.delete(&a.id)?;
                        Ok(format!("deleted {name}: JSON + log + daemon session"))
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            Msg::PinAssignment { path, id, name } => {
                let n = name.trim().to_string();
                if n.is_empty() {
                    return Task::none();
                }
                self.modal = None;
                let refresh = self.refresh(path.clone());
                let i2 = id.clone();
                perform(
                    move || {
                        let store = Store::open(&path)?;
                        let mut a = store.get(&i2)?;
                        if a.name != n && store.name_taken(&n) {
                            anyhow::bail!("name \"{n}\" is already taken");
                        }
                        a.adhoc = false;
                        a.name = n.clone();
                        store.save(&a)?;
                        Ok(format!("pinned as \"{n}\": role saved, session id kept"))
                    },
                    move |r| done(r, Some(id)),
                )
                .chain(refresh)
            }
            Msg::BudgetApply {
                path,
                agent,
                high,
                max,
            } => {
                self.modal = None;
                match profiles::write_project_budget(&path, &agent, &high, &max) {
                    Ok(_) => self.push_event(
                        &format!("budget {agent}: memory.high {high} / memory.max {max} — applies on next start"),
                        None,
                    ),
                    Err(e) => self.push_event(&format!("budget: {e}"), None),
                }
                self.refresh(path)
            }
            Msg::Done(r, id) => {
                match r {
                    Ok(m) if m.is_empty() => {}
                    Ok(m) => self.push_event(&m, id),
                    Err(e) => self.push_event(&format!("error: {e}"), id),
                }
                Task::none()
            }
            Msg::SetAgent(a) => {
                self.new_agent = a;
                Task::none()
            }
            Msg::PanelDrag(side) => {
                self.panel_drag = side;
                if self.sess_drag.take().is_some() && self.sess_moved {
                    data::save_ui_state(&self.ui_state());
                }
                Task::none()
            }
            Msg::SessPress(id) => {
                self.sess_drag = Some(id);
                self.sess_moved = false;
                Task::none()
            }
            Msg::SessExit(id) => {
                if self.sess_hover.as_deref() == Some(id.as_str()) {
                    self.sess_hover = None;
                }
                Task::none()
            }
            Msg::SessEnter { path, id } => {
                self.sess_hover = Some(id.clone());
                let Some(from) = self.sess_drag.clone().filter(|f| *f != id) else {
                    return Task::none();
                };
                let Some(p) = self.states.get_mut(&path) else {
                    return Task::none();
                };
                let list = &mut p.assignments;
                if let (Some(i), Some(j)) = (
                    list.iter().position(|a| a.id == from),
                    list.iter().position(|a| a.id == id),
                ) {
                    let a = list.remove(i);
                    list.insert(j, a);
                    // в памяти сразу — чтобы фоновое обновление проекта не откатило; на диск при отпускании
                    self.order
                        .insert(path, list.iter().map(|a| a.id.clone()).collect());
                    self.sess_moved = true;
                }
                Task::none()
            }
            Msg::SessRelease { path, id } => {
                self.panel_drag = None;
                let Some(from) = self.sess_drag.take() else {
                    return Task::none();
                };
                if self.sess_moved {
                    data::save_ui_state(&self.ui_state());
                    return Task::none();
                }
                if from == id {
                    return self.update(Msg::OpenTerminal { path, id });
                }
                Task::none()
            }
            Msg::RailResize(p) => {
                match self.panel_drag {
                    Some(true) => self.rail_w = p.x.clamp(160.0, 520.0),
                    Some(false) => self.insp_w = (self.window_w - p.x).clamp(220.0, 640.0),
                    None => {}
                }
                Task::none()
            }
            Msg::OpenLaunch => {
                self.modal = Some(modal::Kind::Launch);
                Task::none()
            }
            Msg::SetLaunch(o) => {
                self.launch = o;
                Task::none()
            }
            Msg::Sync => {
                match protoagent_core::store::index_reconcile() {
                    Ok((kept, dropped)) => self.push_event(
                        &format!(
                            "index synced with project folders: {kept} kept, {dropped} dropped"
                        ),
                        None,
                    ),
                    Err(e) => self.push_event(&format!("sync: {e}"), None),
                }
                Task::none()
            }
            Msg::CopyText(s, label) => {
                let ok = arboard::Clipboard::new()
                    .and_then(|mut c| c.set_text(s))
                    .is_ok();
                self.push_event(if ok { label } else { "clipboard unavailable" }, None);
                Task::none()
            }
            Msg::OpenUrl(url) => {
                if !url.is_empty() {
                    let _ = std::process::Command::new("xdg-open")
                        .arg(&url)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    self.push_event(&format!("xdg-open {url}"), None);
                }
                Task::none()
            }

            // ——— демон ———
            Msg::StartDaemon => perform(
                || {
                    client::connect_or_spawn()
                        .map(|_| "daemon started · sessions resume on start".to_string())
                },
                |r| Msg::DaemonReady(r.map_err(|e| format!("{e:#}"))),
            ),
            Msg::RestartDaemon => {
                self.push_event(
                    "restarting daemon… running sessions resume with the same id",
                    None,
                );
                perform(
                    || {
                        client::restart_daemon()
                            .map(|_| "daemon updated · sessions resumed".to_string())
                    },
                    |r| Msg::DaemonReady(r.map_err(|e| format!("{e:#}"))),
                )
            }
            Msg::DaemonReady(r) => {
                match r {
                    Ok(m) => {
                        self.daemon_ok = true;
                        self.push_event(&m, None);
                    }
                    Err(e) => {
                        self.daemon_ok = false;
                        self.push_event(&format!("daemon: {e}"), None);
                    }
                }
                self.daemon_stale = client::daemon_stale();
                let mut tasks = vec![perform(data::load_home, Msg::HomeLoaded)];
                // UI открывается там, где был: вкладки с панелями, затем экран
                if let Some(ui) = self.restore.take() {
                    tasks.extend(self.restore_ui(ui));
                }
                Task::batch(tasks)
            }

            // ——— вид ———
            Msg::ToggleRail => {
                self.rail_open = !self.rail_open;
                Task::none()
            }
            Msg::ToggleInspector => {
                self.inspector_open = !self.inspector_open;
                Task::none()
            }
            Msg::ToggleDensity => {
                self.density = self.density.toggle();
                Task::none()
            }
            Msg::InspectorTab(t) => {
                self.inspector_tab = t;
                Task::none()
            }
            Msg::ShowLimits { path, id } => {
                self.selected = Some((path, id));
                self.inspector_open = true;
                self.inspector_tab = InspectorTab::Resources;
                Task::none()
            }

            // ——— палитра ———
            Msg::PaletteOpen => {
                self.palette.open();
                iced::widget::operation::focus(palette::INPUT_ID)
            }
            Msg::PaletteClose => {
                self.palette.close();
                Task::none()
            }
            Msg::PaletteQuery(q) => {
                self.palette.query = q;
                self.palette.sel = 0;
                Task::none()
            }
            Msg::PaletteMove(d) => {
                let n = palette::filtered(&self.palette_items(), &self.palette.query).len();
                let sel = self.palette.sel as i32 + d;
                self.palette.sel = sel.clamp(0, n.saturating_sub(1) as i32) as usize;
                Task::none()
            }
            Msg::PaletteExec => Task::done(Msg::PaletteRun(self.palette.sel)),
            Msg::PaletteRun(i) => {
                let items = self.palette_items();
                let msg = palette::filtered(&items, &self.palette.query)
                    .get(i)
                    .map(|it| it.msg.clone());
                self.palette.close();
                msg.map(Task::done).unwrap_or_else(Task::none)
            }

            // ——— модалки ———
            Msg::ModalPin { path, id } => {
                let name = self.name_of(&id);
                self.fields = modal::Fields {
                    name: name.trim_start_matches("quick-").to_string(),
                    desc: String::new(),
                };
                let dest = if path == data::general_path() {
                    "~/.protoagent/assignments/".to_string()
                } else {
                    format!("{}/.protoagent/assignments/", path)
                };
                self.modal = Some(modal::Kind::Pin {
                    path,
                    dest: format!("{dest}{id}.json"),
                    id,
                });
                modal_focus()
            }
            Msg::ModalDelete { path, id, name } => {
                self.modal = Some(modal::Kind::Delete { path, id, name });
                Task::none()
            }
            Msg::ModalBudget { path, id } => {
                let Some((p, a)) = self.find(&id) else {
                    return Task::none();
                };
                let peak_mb = p.peaks.get(&id).copied().unwrap_or(0) / 1024;
                let limit = p.mem_max(&a.agent).map(String::from);
                let (high, max) = protoagent_core::store::suggest_budget(peak_mb);
                self.modal = Some(modal::Kind::Budget {
                    path,
                    agent: a.agent.clone(),
                    id,
                    peak_mb,
                    limit,
                    high,
                    max,
                });
                Task::none()
            }
            Msg::ModalName(v) => {
                self.fields.name = v;
                Task::none()
            }
            Msg::ModalDesc(v) => {
                self.fields.desc = v;
                Task::none()
            }
            Msg::OpenSettings => {
                self.palette.close();
                self.modal = Some(modal::Kind::Settings);
                Task::none()
            }
            Msg::SetScale(x) => {
                self.scale = x;
                Task::none()
            }
            Msg::SetCtrlScroll(n) => {
                self.ctrl_scroll = n;
                Task::none()
            }
            Msg::CloseModal => {
                self.modal = None;
                Task::none()
            }

            // ——— терминал ———
            Msg::TermOutput(_) => Task::none(),
            Msg::TermTailEnd(id) => {
                let Some(t) = self.ws.terms.get(&id) else {
                    return Task::none();
                };
                let (c, r) = {
                    let s = t.shared.lock().unwrap();
                    (s.cols() as u16, s.rows() as u16)
                };
                let id = t.id.clone();
                // SIGWINCH ping-pong: TUI перерисовывается под текущий размер
                perform(
                    move || {
                        if let Ok(mut conn) = Connection::connect() {
                            let _ = conn.resize(&id, c, r.saturating_sub(1));
                            std::thread::sleep(std::time::Duration::from_millis(120));
                            let _ = conn.resize(&id, c, r);
                        }
                    },
                    |_| Msg::Noop,
                )
            }
            Msg::Term(id, m) => self.on_term_widget(id, m),
            Msg::TermConn(id, c) => {
                if let Some(t) = self.ws.terms.get_mut(&id) {
                    if let Conn::Exited { status, code } = &c {
                        let text = format!("session {status} (code {code})");
                        let id = Some(t.id.clone());
                        t.conn = c.clone();
                        self.push_event(&text, id);
                        return Task::none();
                    }
                    t.conn = c;
                }
                Task::none()
            }
            Msg::TermKey(bytes) => {
                if let Some(t) = self.ws.focused() {
                    // ввод — к живому экрану, а не к прокрученной истории; выделение снимается
                    let mut s = t.shared.lock().unwrap();
                    s.scroll_to_bottom();
                    s.clear_selection();
                    drop(s);
                    term_cmd(&t.id, TermCmd::Input(bytes));
                }
                Task::none()
            }
            Msg::TermPaste => {
                if let (Some(t), Ok(text)) = (
                    self.ws.focused(),
                    arboard::Clipboard::new().and_then(|mut c| c.get_text()),
                ) {
                    let bracketed = t
                        .shared
                        .lock()
                        .unwrap()
                        .mode()
                        .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE);
                    term_cmd(&t.id, TermCmd::Input(paste_bytes(&text, bracketed)));
                }
                Task::none()
            }
            Msg::TermCopy => {
                let text = self
                    .ws
                    .focused()
                    .and_then(|t| t.shared.lock().unwrap().selection_text());
                match text {
                    Some(s) => {
                        let ok = arboard::Clipboard::new()
                            .and_then(|mut c| c.set_text(s))
                            .is_ok();
                        self.push_event(
                            if ok {
                                "selection copied"
                            } else {
                                "clipboard unavailable"
                            },
                            None,
                        );
                    }
                    None => {
                        self.push_event("nothing selected — drag over the terminal to select", None)
                    }
                }
                Task::none()
            }
            Msg::TermSendRaw(id, bytes) => {
                term_cmd(&id, TermCmd::Input(bytes));
                Task::none()
            }
            Msg::Blink => {
                for t in self.ws.terms.values() {
                    let mut s = t.shared.lock().unwrap();
                    let on = !s.blink_on;
                    s.set_blink(on);
                }
                Task::none()
            }

            // ——— вкладки и панели ———
            Msg::ShowTerminals => {
                if !self.ws.is_empty() {
                    self.screen = Screen::Terminal;
                }
                Task::none()
            }
            Msg::SelectTab(i) => {
                if let Some(t) = self.ws.tabs.get(i) {
                    let focus = t.focus;
                    self.ws.focus(i, focus);
                    self.screen = Screen::Terminal;
                }
                Task::none()
            }
            Msg::CloseTab(i) => {
                self.ws.close_tab(i);
                self.after_close()
            }
            Msg::CycleTab(d) => {
                let path = self.current_project_path();
                self.ws.cycle_tab(d, path.as_deref());
                Task::none()
            }
            Msg::PaneClicked(pane) => {
                self.ws.focus(self.ws.active, pane);
                Task::none()
            }
            Msg::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(t) = self.ws.tabs.get_mut(self.ws.active) {
                    t.grid.resize(split, ratio);
                }
                Task::none()
            }
            Msg::PaneDragged(ev) => {
                if let (pane_grid::DragEvent::Dropped { pane, target }, Some(t)) =
                    (ev, self.ws.tabs.get_mut(self.ws.active))
                {
                    t.grid.drop(pane, target);
                }
                Task::none()
            }
            Msg::FocusAdjacent(dir) => {
                if let Some(t) = self.ws.tab() {
                    if let Some(p) = t.grid.adjacent(t.focus, dir) {
                        self.ws.focus(self.ws.active, p);
                    }
                }
                Task::none()
            }
            Msg::SplitPane(axis) => {
                // как в Warp: сплит = новый терминал рядом (тот же агент и проект)
                let Some(t) = self.ws.focused() else {
                    return Task::done(self.new_terminal_msg());
                };
                let agent = self
                    .find(&t.id)
                    .map(|(_, a)| a.agent.clone())
                    .unwrap_or_else(|| self.new_agent.clone());
                let path = t.path.clone();
                self.pending_split = Some(axis);
                Task::done(Msg::NewAdhoc { path, agent })
            }
            Msg::ClosePane(id) => {
                let id = id.or_else(|| self.ws.focused_id().map(String::from));
                if let Some(id) = id {
                    let name = self.name_of(&id);
                    self.ws.close_id(&id);
                    self.push_event(
                        &format!("{name}: detached — keeps running in the daemon"),
                        Some(id),
                    );
                }
                self.after_close()
            }

            // ——— снимок окна ———
            Msg::ShotNow => {
                // PROTOAGENT_UI_SHOT_DO: состояние перед снимком (палитра, вкладка, модалка)
                let pre = match std::env::var("PROTOAGENT_UI_SHOT_DO").as_deref() {
                    Ok("palette") => Task::done(Msg::PaletteOpen),
                    Ok("resources") => Task::done(Msg::InspectorTab(InspectorTab::Resources)),
                    Ok("events") => Task::done(Msg::InspectorTab(InspectorTab::Events)),
                    Ok("compact") => Task::done(Msg::ToggleDensity),
                    Ok("settings") => Task::done(Msg::OpenSettings),
                    Ok("select") => {
                        // выделение строки 2 и подсветка ссылки строки 4 (как Ctrl+наведение)
                        if let Some(t) = self.ws.focused() {
                            use alacritty_terminal::index::{Column, Line, Point, Side};
                            use alacritty_terminal::selection::{Selection, SelectionType};
                            let mut sh = t.shared.lock().unwrap();
                            let mut sel = Selection::new(
                                SelectionType::Simple,
                                Point::new(Line(2), Column(2)),
                                Side::Left,
                            );
                            sel.update(Point::new(Line(2), Column(30)), Side::Right);
                            sh.term.selection = Some(sel);
                            sh.hover_link = sh.link_at(4, 30);
                            sh.gen += 1;
                        }
                        Task::none()
                    }
                    Ok("delete") => match self.inspected() {
                        Some((p, a)) => Task::done(Msg::ModalDelete {
                            path: p.path.clone(),
                            id: a.id.clone(),
                            name: a.name.clone(),
                        }),
                        None => Task::none(),
                    },
                    _ => Task::none(),
                };
                // снимок — после перерисовки с новым состоянием
                pre.chain(Task::perform(
                    async { tokio::time::sleep(std::time::Duration::from_millis(600)).await },
                    |_| Msg::ShotTake,
                ))
            }
            Msg::RestartUi => {
                data::save_ui_state(&self.ui_state());
                // новый процесс поднимет вкладки из ui.json; агенты живут в демоне
                match std::env::current_exe().and_then(|exe| {
                    use std::os::unix::process::CommandExt;
                    std::process::Command::new(exe).process_group(0).spawn()
                }) {
                    Ok(_) => iced::exit(),
                    Err(e) => {
                        self.push_event(&format!("restart UI: {e}"), None);
                        Task::none()
                    }
                }
            }
            Msg::ShotTake => iced::window::latest()
                .and_then(iced::window::screenshot)
                .map(Msg::Shot),
            Msg::Shot(s) => {
                if let Ok(path) = std::env::var("PROTOAGENT_UI_SHOT") {
                    save_ppm(&path, &s);
                }
                iced::exit()
            }
        }
    }

    /// События виджета терминала (мышь, ссылки, фокус).
    fn on_term_widget(&mut self, id: String, m: TermWidgetMsg) -> Task<Msg> {
        match m {
            TermWidgetMsg::Focus => {
                if let Some((tab, pane)) = self.ws.locate(&id) {
                    self.ws.focus(tab, pane);
                }
                Task::none()
            }
            TermWidgetMsg::Input(bytes) => {
                term_cmd(&id, TermCmd::Input(bytes));
                Task::none()
            }
            TermWidgetMsg::OpenUrl(url) => Task::done(Msg::OpenUrl(url)),
            TermWidgetMsg::Changed => Task::none(),
        }
    }

    /// После закрытия панели/вкладки: терминалов не осталось — к проекту.
    fn after_close(&mut self) -> Task<Msg> {
        if self.ws.is_empty() && self.screen == Screen::Terminal {
            self.screen = match self.selected.as_ref() {
                Some((p, _)) => Screen::Project(p.clone()),
                None => Screen::Home,
            };
        }
        Task::none()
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
        let mut paths: Vec<String> = Vec::new();
        for (path, id) in opened {
            if !paths.contains(&path) {
                paths.push(path.clone());
            }
            let i2 = id.clone();
            tasks.push(perform(
                move || {
                    let store = Store::open(&path)?;
                    ensure_and_record(&store, &i2).map(|_| String::new())
                },
                move |r| done(r, Some(id)),
            ));
        }
        for p in paths {
            tasks.push(self.refresh(p));
        }
        match ui.screen {
            SavedScreen::Project { path } if project_exists(&path) => {
                tasks.push(Task::done(Msg::OpenProject(path)));
            }
            SavedScreen::Terminal { .. } if !self.ws.is_empty() => {
                self.screen = Screen::Terminal;
                self.selected = self.ws.focused().map(|t| (t.path.clone(), t.id.clone()));
            }
            _ => {}
        }
        tasks
    }

    /// Скорость вывода по разнице out_bytes между опросами.
    fn track_rates(&mut self, state: &ProjectState) {
        let now = std::time::Instant::now();
        for i in &state.daemon_status {
            let e = self
                .rates
                .entry(i.name.clone())
                .or_insert((i.out_bytes, now, 0.0));
            let dt = now.duration_since(e.1).as_secs_f64();
            if dt >= 0.5 {
                let rate = i.out_bytes.saturating_sub(e.0) as f64 / dt;
                *e = (i.out_bytes, now, rate);
            }
        }
    }

    // ——— клавиатура ———

    fn handle_key(
        &mut self,
        key: keyboard::Key,
        typed: keyboard::Key,
        m: keyboard::Modifiers,
    ) -> Task<Msg> {
        debug(&format!(
            "key {key:?} {m:?} screen={:?} focused={:?}",
            self.screen,
            self.ws.focused_id()
        ));
        use keyboard::key::Named;
        use keyboard::Key;
        let ctrl = m.control();

        if self.palette.open {
            return match key {
                Key::Named(Named::Escape) => Task::done(Msg::PaletteClose),
                Key::Named(Named::ArrowDown) => Task::done(Msg::PaletteMove(1)),
                Key::Named(Named::ArrowUp) => Task::done(Msg::PaletteMove(-1)),
                Key::Character(c) if ctrl && c.as_str() == "p" => Task::done(Msg::PaletteClose),
                _ => Task::none(),
            };
        }
        if self.modal.is_some() {
            if key == Key::Named(Named::Escape) {
                self.modal = None;
            }
            return Task::none();
        }
        if ctrl && !m.shift() {
            if let Key::Character(c) = &key {
                match c.as_str() {
                    "p" => return Task::done(Msg::PaletteOpen),
                    "," => return Task::done(Msg::OpenSettings),
                    "t" => return Task::done(self.new_terminal_msg()),
                    "b" => return Task::done(Msg::ToggleRail),
                    "i" => return Task::done(Msg::ToggleInspector),
                    // Ctrl+1…9, 0 — сессия по номеру в списке
                    d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                        let n = (d.as_bytes()[0] - b'0') as usize;
                        let idx = if n == 0 { 9 } else { n - 1 };
                        let path = self.current_project_path();
                        let hit = path.as_ref().and_then(|p| {
                            self.states
                                .get(p)?
                                .assignments
                                .get(idx)
                                .map(|a| a.id.clone())
                        });
                        if let (Some(path), Some(id)) = (path, hit) {
                            return Task::done(Msg::OpenTerminal { path, id });
                        }
                        return Task::none();
                    }
                    _ => {}
                }
            }
            match key {
                Key::Named(Named::Tab) => return Task::done(Msg::CycleTab(1)),
                Key::Named(Named::PageDown) => return Task::done(Msg::CycleTab(1)),
                Key::Named(Named::PageUp) => return Task::done(Msg::CycleTab(-1)),
                _ => {}
            }
        }
        if self.screen == Screen::Terminal {
            if ctrl && m.shift() {
                // Warp-раскладка (Linux): Ctrl+Shift+D/E — сплиты, W — закрыть панель
                if let Key::Character(c) = &key {
                    match c.to_lowercase().as_str() {
                        "v" => return Task::done(Msg::TermPaste),
                        "c" => return Task::done(Msg::TermCopy),
                        "d" => return Task::done(Msg::SplitPane(pane_grid::Axis::Vertical)),
                        "e" => return Task::done(Msg::SplitPane(pane_grid::Axis::Horizontal)),
                        "w" => return Task::done(Msg::ClosePane(None)),
                        _ => {}
                    }
                }
                if key == Key::Named(Named::Tab) {
                    return Task::done(Msg::CycleTab(-1));
                }
                return Task::none(); // прочие Ctrl+Shift — сочетания приложения
            }
            if m.alt() && !ctrl {
                let dir = match key {
                    Key::Named(Named::ArrowLeft) => Some(pane_grid::Direction::Left),
                    Key::Named(Named::ArrowRight) => Some(pane_grid::Direction::Right),
                    Key::Named(Named::ArrowUp) => Some(pane_grid::Direction::Up),
                    Key::Named(Named::ArrowDown) => Some(pane_grid::Direction::Down),
                    _ => None,
                };
                if let Some(d) = dir {
                    return Task::done(Msg::FocusAdjacent(d));
                }
            }
            let app_cursor = self.ws.focused().is_some_and(|t| {
                t.shared
                    .lock()
                    .unwrap()
                    .mode()
                    .contains(alacritty_terminal::term::TermMode::APP_CURSOR)
            });
            // с Ctrl — латинская буква без Shift (^C), иначе — набранный символ
            let k = if m.control() { &key } else { &typed };
            if let Some(bytes) = key_to_input(k, m) {
                return Task::done(Msg::TermKey(app_cursor_keys(bytes, app_cursor)));
            }
        }
        Task::none()
    }

    fn palette_items(&self) -> Vec<palette::Item> {
        use palette::Item;
        let mut items = Vec::new();
        let general = data::general_path();

        // Attention: failed/oom-killed — первыми
        for p in self.states.values() {
            for a in &p.assignments {
                let st = a.effective_status(&p.daemon_status);
                if theme::is_failed(&st) {
                    items.push(Item {
                        section: "Attention",
                        label: format!("⟳ Restart (resume): {} · {st}", a.name),
                        msg: Msg::RestartAssignment {
                            path: p.path.clone(),
                            id: a.id.clone(),
                        },
                    });
                }
            }
        }
        items.push(Item {
            section: "Screens",
            label: "Home".into(),
            msg: Msg::GoHome,
        });
        for c in &self.home.cards {
            items.push(Item {
                section: "Screens",
                label: if c.general {
                    "Project General (default)".into()
                } else {
                    format!("Project {}", c.name)
                },
                msg: Msg::OpenProject(c.path.clone()),
            });
        }
        let here = self
            .current_project_path()
            .unwrap_or_else(|| general.clone());
        let here_name = self
            .states
            .get(&here)
            .map(|p| p.info.name.clone())
            .unwrap_or_else(|| "General".into());
        let agents: Vec<String> = self
            .states
            .get(&here)
            .map(|p| p.profiles.iter().map(|x| x.name.clone()).collect())
            .unwrap_or_else(|| vec!["claude".into(), "opencode".into()]);
        for agent in agents {
            items.push(Item {
                section: "Actions",
                label: format!("New terminal ({agent}) · {here_name}"),
                msg: Msg::NewAdhoc {
                    path: here.clone(),
                    agent,
                },
            });
        }
        items.push(Item {
            section: "Actions",
            label: "Add project (system dialog)".into(),
            msg: Msg::PickFolder,
        });
        items.push(Item {
            section: "Actions",
            label: "Sync index".into(),
            msg: Msg::Sync,
        });
        if let Some((p, a)) = self.inspected() {
            if !a.agent_session_id.is_empty() {
                items.push(Item {
                    section: "Actions",
                    label: format!("Copy session id of {}", a.name),
                    msg: Msg::CopyText(a.agent_session_id.clone(), "session id copied"),
                });
            }
            if a.adhoc {
                items.push(Item {
                    section: "Actions",
                    label: format!("Pin {} as assignment", a.name),
                    msg: Msg::ModalPin {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    },
                });
            }
        }
        if self.daemon_stale {
            items.push(Item {
                section: "Actions",
                label: "Restart daemon (new build · sessions resume)".into(),
                msg: Msg::RestartDaemon,
            });
        }
        // все сессии загруженных проектов → терминал
        for p in self.states.values() {
            for a in &p.assignments {
                items.push(Item {
                    section: "Sessions",
                    label: format!(
                        "{}{} · {}",
                        a.name,
                        if a.adhoc { " · ad-hoc" } else { "" },
                        p.info.name
                    ),
                    msg: Msg::OpenTerminal {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    },
                });
            }
        }
        // разговоры агентов текущего проекта, ещё без задания
        if let Some(p) = self.states.get(&here) {
            for (agent, s) in p.history.iter().filter(|(_, s)| !s.busy) {
                items.push(Item {
                    section: "Earlier",
                    label: format!(
                        "{} · {agent} · {}",
                        views::short(&s.title, 60),
                        data::rel_secs(s.updated)
                    ),
                    msg: Msg::AdoptSession {
                        path: p.path.clone(),
                        agent: agent.clone(),
                        id: s.id.clone(),
                        title: s.title.clone(),
                        fork: false,
                    },
                });
            }
        }
        items.push(Item {
            section: "View",
            label: "Settings & keyboard shortcuts".into(),
            msg: Msg::OpenSettings,
        });
        items.push(Item {
            section: "View",
            label: "Inspector: show / hide".into(),
            msg: Msg::ToggleInspector,
        });
        items.push(Item {
            section: "View",
            label: "Rail: show / hide".into(),
            msg: Msg::ToggleRail,
        });
        items.push(Item {
            section: "View",
            label: "Density: compact / comfortable".into(),
            msg: Msg::ToggleDensity,
        });
        items
    }

    /// Подписка Blink: в простое (окно без фокуса, 10 с без ввода) окно не перерисовывается 2 раза/с.
    fn blinking(&self) -> bool {
        self.screen == Screen::Terminal
            && !self.ws.is_empty()
            && self.window_focused
            && self.last_input.elapsed() < std::time::Duration::from_secs(10)
    }

    /// Видимы панели активной вкладки на экране терминалов.
    fn sync_visible(&self) {
        let tab = (self.screen == Screen::Terminal)
            .then(|| self.ws.tab())
            .flatten();
        for (id, t) in &self.ws.terms {
            let on = tab.is_some_and(|tab| tab.grid.iter().any(|(_, pid)| pid == id));
            let mut s = t.shared.lock().unwrap();
            if s.visible != on {
                s.visible = on;
            }
        }
    }

    fn cursor_steady(&mut self) {
        if !self.blinking() {
            for t in self.ws.terms.values() {
                let mut s = t.shared.lock().unwrap();
                if !s.blink_on {
                    s.set_blink(true);
                }
            }
        }
    }

    fn view(&self) -> Element<'_, Msg> {
        let t = std::time::Instant::now();
        let mut layers = vec![views::shell(self)];
        if self.palette.open {
            layers.push(palette::view(&self.palette, &self.palette_items()));
        }
        if let Some(kind) = &self.modal {
            layers.push(modal::view(
                kind,
                &self.fields,
                self.scale,
                self.ctrl_scroll,
                self.density,
                &self.launch,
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
fn bring_up_daemon() -> Result<String, String> {
    let mut conn = client::connect_or_spawn().map_err(|e| format!("{e:#}"))?;
    if client::daemon_stale() {
        let busy = conn
            .list()
            .map(|l| l.iter().any(|i| i.status == "running"))
            .unwrap_or(true);
        if !busy {
            client::restart_daemon().map_err(|e| format!("{e:#}"))?;
            return Ok("daemon updated to the new build".into());
        }
        return Ok(
            "daemon runs an old build — restart it from the header (sessions resume)".into(),
        );
    }
    Ok("daemon ready".into())
}

fn new_adhoc_session(
    path: &str,
    agent: &str,
    opts: Option<data::LaunchOpts>,
) -> anyhow::Result<(String, String)> {
    let store = Store::open(path)?;
    let workdir = store.workdir.to_string_lossy().to_string();
    profiles::resolve(&profiles::load_all(Some(&store.workdir)).0, agent)?;
    let mut name = format!("quick-{}", &protoagent_core::store::new_id()[..4]);
    while store.name_taken(&name) {
        name = format!("quick-{}", protoagent_core::store::new_id());
    }
    let now = protoagent_protocol::now_rfc3339();
    let mut a = Assignment {
        id: protoagent_core::store::new_id(),
        name,
        agent: agent.to_string(),
        workdir: workdir.clone(),
        status: "created".into(),
        created_at: now.clone(),
        last_opened_at: now,
        adhoc: true,
        args: opts.as_ref().map(|o| o.args()).unwrap_or_default(),
        prompt: opts.map(|o| o.prompt).unwrap_or_default(),
        ..Default::default()
    };
    store.save(&a)?;
    // профиль с {session_id} в launch (claude) — id назначает демон; иначе его
    // найдёт discovery демона и сам запишет в задание
    let info = client::connect_or_spawn()?.ensure(&a.id, agent, &workdir, None)?;
    if !info.agent_session_id.is_empty() {
        a.agent_session_id = info.agent_session_id;
        store.save(&a)?;
    }
    Ok((a.id, workdir))
}

/// Задание для существующего разговора агента: имя — из его заголовка.
/// Тот же session id уже привязан → открываем существующее задание.
/// `fork` — разговор живой в другом приложении: новое задание продолжает его
/// копией (`claude --resume … --fork-session`), оригинал не трогается.
fn adopt_session(
    path: &str,
    agent: &str,
    sid: &str,
    title: &str,
    fork: bool,
    args: Vec<String>,
) -> anyhow::Result<(String, String)> {
    let store = Store::open(path)?;
    let workdir = store.workdir.to_string_lossy().to_string();
    if !fork {
        if let Some(a) = store
            .list()?
            .into_iter()
            .find(|a| a.agent_session_id == sid)
        {
            return Ok((a.id, workdir));
        }
    }
    let title = if fork {
        format!("{} · fork", title.trim())
    } else {
        title.to_string()
    };
    let title = title.as_str();
    let base: String = title
        .trim()
        .chars()
        .take(32)
        .collect::<String>()
        .trim()
        .to_string();
    let base = if base.is_empty() {
        format!("{agent}-{}", &sid.chars().take(8).collect::<String>())
    } else {
        base
    };
    let mut name = base.clone();
    let mut n = 2;
    while store.name_taken(&name) {
        name = format!("{base} ({n})");
        n += 1;
    }
    let now = protoagent_protocol::now_rfc3339();
    let a = Assignment {
        id: protoagent_core::store::new_id(),
        name,
        agent: agent.to_string(),
        // у форка свой id — его найдёт discovery демона и запишет сюда
        agent_session_id: if fork { String::new() } else { sid.to_string() },
        // роль назначает пользователь (Pin), открытый разговор — без роли
        adhoc: true,
        args,
        workdir: workdir.clone(),
        status: "created".into(),
        created_at: now.clone(),
        last_opened_at: now,
        ..Default::default()
    };
    store.save(&a)?;
    if fork {
        client::connect_or_spawn()?.fork(&a.id, agent, &workdir, sid)?;
    }
    Ok((a.id, workdir))
}

/// ensure сессии; id, назначенный демоном, записывается в задание.
fn ensure_and_record(store: &Store, key: &str) -> anyhow::Result<()> {
    let mut a = store.get(key)?;
    let info = client::connect_or_spawn()?.ensure(
        &a.id,
        &a.agent,
        &a.workdir,
        Some(a.agent_session_id.clone()),
    )?;
    if a.agent_session_id.is_empty() && !info.agent_session_id.is_empty() {
        a.agent_session_id = info.agent_session_id;
    }
    a.last_opened_at = protoagent_protocol::now_rfc3339();
    a.status = "running".into();
    store.save(&a)?;
    Ok(())
}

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

/// Клавиша → байты для PTY (xterm-последовательности).
fn key_to_input(key: &keyboard::Key, m: keyboard::Modifiers) -> Option<Vec<u8>> {
    use keyboard::key::Named;
    let mut out = match key {
        keyboard::Key::Character(c) => {
            let s = c.to_string();
            if m.control() {
                let ch = s.chars().next()?;
                match ch {
                    'a'..='z' | 'A'..='Z' => vec![(ch.to_ascii_uppercase() as u8) & 0x1f],
                    '[' => vec![0x1b],
                    '\\' => vec![0x1c],
                    ']' => vec![0x1d],
                    ' ' | '@' => vec![0x00],
                    _ => s.into_bytes(),
                }
            } else {
                s.into_bytes()
            }
        }
        keyboard::Key::Named(n) => match n {
            Named::Enter => b"\r".to_vec(),
            Named::Backspace => b"\x7f".to_vec(),
            Named::Tab if m.shift() => b"\x1b[Z".to_vec(),
            Named::Tab => b"\t".to_vec(),
            Named::Escape => b"\x1b".to_vec(),
            Named::Space => b" ".to_vec(),
            Named::ArrowUp => b"\x1b[A".to_vec(),
            Named::ArrowDown => b"\x1b[B".to_vec(),
            Named::ArrowRight => b"\x1b[C".to_vec(),
            Named::ArrowLeft => b"\x1b[D".to_vec(),
            Named::Home => b"\x1b[H".to_vec(),
            Named::End => b"\x1b[F".to_vec(),
            Named::PageUp => b"\x1b[5~".to_vec(),
            Named::PageDown => b"\x1b[6~".to_vec(),
            Named::Insert => b"\x1b[2~".to_vec(),
            Named::Delete => b"\x1b[3~".to_vec(),
            Named::F1 => b"\x1bOP".to_vec(),
            Named::F2 => b"\x1bOQ".to_vec(),
            Named::F3 => b"\x1bOR".to_vec(),
            Named::F4 => b"\x1bOS".to_vec(),
            _ => return None,
        },
        _ => return None,
    };
    // Alt — ESC-префикс (meta)
    if m.alt() {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// Вставка в PTY: bracketed paste, если TUI его включил (многострочное не исполнится построчно).
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.replace('\n', "\r").into_bytes();
    }
    let mut b = b"\x1b[200~".to_vec();
    b.extend_from_slice(text.as_bytes());
    b.extend_from_slice(b"\x1b[201~");
    b
}

/// Режим APP_CURSOR (DECCKM): стрелки/Home/End — `ESC O x` вместо `ESC [ x`.
fn app_cursor_keys(bytes: Vec<u8>, app: bool) -> Vec<u8> {
    match bytes.as_slice() {
        [0x1b, b'[', k @ (b'A' | b'B' | b'C' | b'D' | b'H' | b'F')] if app => vec![0x1b, b'O', *k],
        _ => bytes,
    }
}

/// RGBA-снимок окна → PPM (P6) без зависимостей; конвертируется в PNG снаружи.
fn save_ppm(path: &str, s: &iced::window::Screenshot) {
    let (w, h) = (s.size.width as usize, s.size.height as usize);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in s.rgba.chunks_exact(4) {
        out.extend_from_slice(&px[..3]);
    }
    let _ = std::fs::write(path, out);
}

fn main() -> iced::Result {
    termw::prof::since_start();
    // vsync (Fifo) держит эхо нажатия до кадра (~16 мс); mailbox — та же задержка, что без vsync, но без разрывов.
    // shortcut: mailbox есть не на всех драйверах, при падении на старте — ICED_PRESENT_MODE=vsync
    if std::env::var_os("ICED_PRESENT_MODE").is_none() {
        std::env::set_var("ICED_PRESENT_MODE", "mailbox");
    }
    std::panic::set_hook(Box::new(|info| {
        let home = protoagent_core::paths::home();
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::write(home.join("ui-panic.log"), format!("PANIC: {info}\n"));
        eprintln!("PANIC: {info}");
    }));
    protoagent_core::paths::ensure_home().ok();
    iced::application(App::boot, App::update, App::view)
        .title("protoagent")
        .theme(|_: &App| iced::Theme::Dark)
        .font(theme::FONT_REGULAR)
        .font(theme::FONT_BOLD)
        .font(theme::FONT_ITALIC)
        .default_font(theme::MONO)
        // весь UI крупнее (читаемость как в Warp); терминал 13px × 1.15 ≈ 15px
        .scale_factor(|app: &App| app.scale as f32)
        .window_size((1440.0, 900.0))
        .subscription(App::subscription)
        .run()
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
        let _ = app.update(Msg::ToggleRail);
        let _ = app.update(Msg::ToggleInspector);
        let _ = app.update(Msg::ToggleDensity);
        let _ = app.update(Msg::InspectorTab(InspectorTab::Events));
        assert!(!app.rail_open && !app.inspector_open);
        assert_eq!(app.density, theme::Density::Compact);
        assert_eq!(app.inspector_tab, InspectorTab::Events);
    }

    #[test]
    fn navigation_home_project_terminal() {
        let mut app = App::default();
        app.restore = None;
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![adhoc("a1")]), true));
        assert_eq!(app.screen, Screen::Project("/p".into()));
        // фоновое обновление не уводит с экрана
        let _ = app.update(Msg::GoHome);
        let _ = app.update(Msg::ProjectLoaded(state("/p", vec![adhoc("a1")]), false));
        assert_eq!(app.screen, Screen::Home);
        let _ = app.update(Msg::OpenTerminal {
            path: "/p".into(),
            id: "a1".into(),
        });
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.current_project_path().as_deref(), Some("/p"));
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
            path: "/p".into(),
            id: "a1".into(),
        });
        assert!(matches!(app.modal, Some(modal::Kind::Pin { .. })));
        assert_eq!(app.fields.name, "a1", "имя предзаполнено без quick-");
        // пустое имя — модалка остаётся
        let _ = app.update(Msg::PinAssignment {
            path: "/p".into(),
            id: "a1".into(),
            name: "  ".into(),
        });
        assert!(app.modal.is_some());
        let _ = app.update(Msg::ModalDelete {
            path: "/p".into(),
            id: "a1".into(),
            name: "x".into(),
        });
        assert!(matches!(app.modal, Some(modal::Kind::Delete { .. })));
        let _ = app.update(Msg::CloseModal);
        assert!(app.modal.is_none());
        // папка без .protoagent → модалка инициализации, имя из папки
        let dir = std::env::temp_dir().join(format!("pa-ui-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = app.update(Msg::OpenProject(dir.to_string_lossy().to_string()));
        assert!(matches!(app.modal, Some(modal::Kind::Init { .. })));
        assert!(app.fields.name.starts_with("pa-ui-init-"));
    }

    #[test]
    fn budget_apply_writes_project_layer() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(format!("pa-ui-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = app.update(Msg::BudgetApply {
            path: dir.to_string_lossy().to_string(),
            agent: "claude".into(),
            high: "1024M".into(),
            max: "1280M".into(),
        });
        let f =
            std::fs::read_to_string(dir.join(".protoagent/agents.d/budget-claude.toml")).unwrap();
        assert!(f.contains("1280M"), "{f}");
        assert!(app.modal.is_none());
    }

    #[test]
    fn adopt_session_names_and_dedupes() {
        let dir = std::env::temp_dir().join(format!("pa-ui-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.to_string_lossy().to_string();
        let (id1, _) =
            adopt_session(&p, "opencode", "ses_1", "Проверка работы", false, vec![]).unwrap();
        let (id2, _) =
            adopt_session(&p, "opencode", "ses_1", "Проверка работы", false, vec![]).unwrap();
        assert_eq!(id1, id2, "тот же разговор — то же задание");
        let (id3, _) =
            adopt_session(&p, "opencode", "ses_2", "Проверка работы", false, vec![]).unwrap();
        let store = Store::open(&p).unwrap();
        let a1 = store.get(&id1).unwrap();
        assert_eq!(
            (a1.name.as_str(), a1.agent_session_id.as_str(), a1.adhoc),
            ("Проверка работы", "ses_1", true),
            "открытый разговор — без роли"
        );
        assert_eq!(store.get(&id3).unwrap().name, "Проверка работы (2)");
    }

    #[test]
    fn app_cursor_and_paste() {
        assert_eq!(app_cursor_keys(b"\x1b[A".to_vec(), true), b"\x1bOA");
        assert_eq!(app_cursor_keys(b"\x1b[A".to_vec(), false), b"\x1b[A");
        assert_eq!(app_cursor_keys(b"\x1b[3~".to_vec(), true), b"\x1b[3~");
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
    }

    #[test]
    fn keys_to_pty_bytes() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};
        let ch = |s: &str| Key::Character(s.into());
        assert_eq!(key_to_input(&ch("c"), Modifiers::CTRL), Some(vec![0x03]));
        assert_eq!(
            key_to_input(&ch("x"), Modifiers::ALT),
            Some(b"\x1bx".to_vec())
        );
        assert_eq!(
            key_to_input(&Key::Named(Named::Tab), Modifiers::SHIFT),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            key_to_input(&Key::Named(Named::Delete), Modifiers::empty()),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            views::chip_label("pr", "https://github.com/o/r/pull/123", 16),
            "PR #123"
        );
    }
}
