#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
#![allow(non_snake_case)]

mod inspector;
mod modal;
mod palette;
mod statusbar;

use anyhow::Context;
use iced::widget::{
    button, canvas, column, container, row, scrollable, text, text_input, Column, Row,
};
use iced::{keyboard, Alignment, Element, Length, Subscription, Task};
use protoagent_core::store::{project_exists, project_init, recent_load, Store};
use protoagent_core::{detect, profiles};
use protoagent_protocol::client::Connection;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use protoagent_ui_lib::termw::TerminalWidget;
use protoagent_ui_lib::theme;

// ═══ терминальный worker ═══

#[derive(Debug, Clone)]
enum TermCmd {
    Input(Vec<u8>),
    Resize(u16, u16),
}

static CMD_TX: Mutex<Option<std::collections::HashMap<String, std::sync::mpsc::Sender<TermCmd>>>> =
    Mutex::new(None);
static RESTART_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn term_cmd(assignment: &str, cmd: &TermCmd) {
    if let Some(map) = CMD_TX.lock().unwrap().as_ref() {
        if let Some(tx) = map.get(assignment) {
            let _ = tx.send(cmd.clone());
        }
    }
}

fn worker_cmd_rx(assignment: &str) -> std::sync::mpsc::Receiver<TermCmd> {
    let (tx, rx) = std::sync::mpsc::channel::<TermCmd>();
    if let Some(map) = CMD_TX.lock().unwrap().as_mut() {
        map.insert(assignment.to_string(), tx);
    }
    rx
}

fn worker_loop(
    assignment: String,
    workdir: String,
    cmd_rx: std::sync::mpsc::Receiver<TermCmd>,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
) {
    use iced::futures::SinkExt;
    let mut cursor: u64 = 0;
    let mut restart_ok = false;
    loop {
        let Ok(mut conn) = Connection::connect() else {
            let _ = tx.send(Msg::TermStatus("daemon down — reconnecting".into(), -1));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };
        if restart_ok {
            if let Ok(store) = Store::open(workdir.as_str()) {
                if let Ok(a) = store.get(assignment.as_str()) {
                    let _ = conn.ensure(
                        &a.id,
                        &a.agent,
                        &a.workdir,
                        Some(a.agent_session_id.clone()),
                    );
                }
            }
        }
        let Ok(mut stream) = conn.attach_at(assignment.as_str(), cursor) else {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };
        let _ = tx.send(Msg::TermTailEnd);
        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    TermCmd::Input(d) => {
                        restart_ok = true;
                        let _ = stream.send_input(&d);
                    }
                    TermCmd::Resize(c, r) => {
                        let _ = stream.send_resize(c, r);
                    }
                }
            }
            match stream.pump_with(|data| {
                cursor += data.len() as u64;
                let _ = tx.send(Msg::TermOutput(data.to_vec()));
            }) {
                Ok(Some(protoagent_protocol::client::AttachEvent::Status {
                    status,
                    exit_code,
                })) => {
                    let _ = tx.send(Msg::TermStatus(status, exit_code));
                    return; // агент завершился сам
                }
                Ok(_) => {}
                Err(_) => {
                    let _ = tx.send(Msg::TermStatus("connection lost — reconnecting".into(), -1));
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
}

// ═══ модель ═══

#[derive(Default, Clone, PartialEq)]
enum Screen {
    #[default]
    Home,
    Project(String),
    Terminal {
        assignment: String,
    },
}

#[derive(Default, Clone, Debug)]
struct ProjectState {
    path: String,
    info: protoagent_core::store::ProjectInfo,
    assignments: Vec<protoagent_core::store::Assignment>,
    daemon_status: Vec<protoagent_protocol::SessionInfo>,
    artifacts: Vec<UiArtifact>,
    peaks: std::collections::HashMap<String, u64>,
}

#[derive(Debug, Clone)]
struct UiArtifact {
    assign: String,
    kind: String,
    text: String,
    url: String,
    count: u32,
}

#[derive(Clone)]
struct TermScreen {
    assignment: String,
    project_path: String,
    shared: Arc<Mutex<protoagent_ui_lib::termw::TermShared>>,
    cols: u16,
    rows: u16,
    status: String,
}

// ═══ сообщения ═══

#[derive(Debug, Clone)]
enum Msg {
    Tick,
    KeyInput(keyboard::Key, keyboard::Modifiers),
    OpenProject(String),
    ProjectOpened(ProjectState),
    ProjectOpenedError(String),
    OpenGeneral,
    PickFolder,
    FolderPicked(Result<String, String>),
    InitProject(String),
    OpenTerminal {
        path: String,
        id: String,
    },
    OpenExternal {
        path: String,
        id: String,
    },
    NewAdhoc {
        path: String,
        agent: String,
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
    CopyId(String),
    ToggleAgent,
    Sync,
    Select(String),
    BackToProject,
    GoHome,
    WindowResized(f32, f32),
    OpenUrl(String),
    BudgetApply {
        id: String,
        high: String,
        max: String,
    },
    ModalPin {
        path: String,
        id: String,
    },
    ModalDelete {
        path: String,
        id: String,
        name: String,
    },
    ToggleRail,
    ToggleInspector,
    ToggleInspectorTab,
    ToggleDensity,
    PaletteOpen,
    PaletteClose,
    PaletteQuery(String),
    PaletteMove(i32),
    PaletteExec,
    CloseModal,
    ModalText(String),
    TermOutput(Vec<u8>),
    TermTailEnd,
    TermScrollDelta(i32),
    TermStatus(String, i32),
    TermKey(Vec<u8>),
    Noop,
}

// ═══ приложение ═══

struct App {
    screen: Screen,
    recents: Vec<protoagent_core::store::RecentEntry>,
    project: Option<ProjectState>,
    general: Option<ProjectState>,
    term: Option<TermScreen>,
    daemon_ok: bool,
    status_msg: String,
    events: Vec<(String, String)>,
    density: theme::Density,
    rail_open: bool,
    inspector_open: bool,
    inspector_tab: inspector::Tab,
    palette: palette::Palette,
    modal: Option<modal::Kind>,
    modal_text: String,
    new_agent: String,
    selected: Option<String>,
    summary: (usize, usize, usize),
}

impl Default for App {
    fn default() -> Self {
        Self {
            screen: Screen::Home,
            recents: vec![],
            project: None,
            general: None,
            term: None,
            daemon_ok: false,
            status_msg: String::new(),
            events: vec![],
            density: theme::Density::default(),
            rail_open: true,
            inspector_open: true,
            inspector_tab: Default::default(),
            palette: palette::Palette::default(),
            modal: None,
            modal_text: String::new(),
            new_agent: "claude".into(),
            selected: None,
            summary: (0, 0, 0),
        }
    }
}

fn chrono_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!(
        "{}:{:02}:{:02}",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    )
}

// ═══ основная логика ═══

impl App {
    fn push_event(&mut self, text: &str) {
        let t = chrono_hms();
        self.events.push((t.clone(), text.to_string()));
        if self.events.len() > 50 {
            self.events.remove(0);
        }
        self.status_msg = format!("{t} · {text}");
    }

    fn current_path(&self) -> String {
        self.project
            .as_ref()
            .map(|p| p.path.clone())
            .unwrap_or_else(|| {
                protoagent_core::store::general_dir()
                    .to_string_lossy()
                    .to_string()
            })
    }

    fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            iced::time::every(std::time::Duration::from_secs(2)).map(|_| Msg::Tick),
            iced::window::resize_events()
                .map(|(_, size)| Msg::WindowResized(size.width, size.height)),
            keyboard::on_key_press(|key, modifiers| Some(Msg::KeyInput(key.clone(), modifiers))),
        ];
        let term_assignment = self.term.as_ref().map(|t| t.assignment.clone());
        if let Some(a2) = term_assignment {
            subs.push(Subscription::run_with_id(
                protoagent_ui_lib::termw::STREAM_CHANNEL_ID,
                iced::stream::channel(
                    protoagent_ui_lib::termw::STREAM_CHANNEL_ID,
                    move |mut out| async move {
                        use iced::futures::SinkExt;
                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                        let cmd_rx = worker_cmd_rx(&a2);
                        let w2 = protoagent_core::paths::home();
                        std::thread::spawn(move || {
                            worker_loop(a2, w2.to_string_lossy().to_string(), cmd_rx, tx);
                        });
                        while let Some(msg) = rx.recv().await {
                            if out.send(msg).await.is_err() {
                                return;
                            }
                        }
                    },
                ),
            ));
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Noop => Task::none(),
            Msg::Tick => {
                self.daemon_ok = Connection::available();
                let mut tasks: Vec<Task<Msg>> = Vec::new();
                if let Some(p) = self.project.as_ref().map(|x| x.path.clone()) {
                    let p2 = p.clone();
                    tasks.push(Task::perform(
                        async move { refresh_state(&p2) },
                        |r| match r {
                            Ok(state) => Msg::ProjectOpened(state),
                            Err(_) => Msg::Noop,
                        },
                    ));
                }
                if let Some(g) = self.general.as_ref().map(|x| x.path.clone()) {
                    let g2 = g.clone();
                    tasks.push(Task::perform(
                        async move { refresh_state(&g2) },
                        |r| match r {
                            Ok(state) => Msg::ProjectOpened(state),
                            Err(_) => Msg::Noop,
                        },
                    ));
                }
                if tasks.is_empty() {
                    Task::none()
                } else {
                    Task::batch(tasks)
                }
            }
            Msg::KeyInput(key, modifiers) => self.handle_key(key, modifiers),
            Msg::OpenProject(path) => {
                let p = path.clone();
                Task::perform(async move { open_project(&p) }, |r| match r {
                    Ok(state) => Msg::ProjectOpened(state),
                    Err(e) => Msg::ProjectOpenedError(e.to_string()),
                })
            }
            Msg::ProjectOpened(state) => {
                let gd = protoagent_core::store::general_dir()
                    .to_string_lossy()
                    .to_string();
                if state.path == gd {
                    self.general = Some(state.clone());
                }
                let displaying = match &self.screen {
                    Screen::Project(p) => *p == state.path,
                    _ => false,
                };
                if displaying {
                    self.project = Some(state);
                } else if let Some(cur) = self.project.as_mut() {
                    if cur.path == state.path {
                        *cur = state;
                    }
                }
                // сбросить selected если задание не найдено
                if let Some(sid) = &self.selected {
                    let found = self
                        .project
                        .as_ref()
                        .map(|p| p.assignments.iter().any(|x| &x.id == sid))
                        .unwrap_or(false)
                        || self
                            .general
                            .as_ref()
                            .map(|g| g.assignments.iter().any(|x| &x.id == sid))
                            .unwrap_or(false);
                    if !found {
                        self.selected = None;
                    }
                }
                Task::none()
            }
            Msg::PickFolder => Task::perform(async move { pick_folder().await }, Msg::FolderPicked),
            Msg::FolderPicked(Ok(path)) => {
                let p = path.clone();
                Task::perform(async move { Msg::OpenProject(p) }, |m| m)
            }
            Msg::FolderPicked(Err(e)) => {
                if !e.is_empty() && e != "отменено" && e != "cancelled" {
                    self.push_event(&e);
                }
                Task::none()
            }
            Msg::OpenGeneral => {
                let gd = protoagent_core::store::general_dir()
                    .to_string_lossy()
                    .to_string();
                Task::perform(async move { Msg::OpenProject(gd) }, |m| m)
            }
            Msg::InitProject(path) => {
                let p2 = path.clone();
                Task::perform(
                    async move { protoagent_core::store::project_init(&p2, "", "") },
                    move |r| match r {
                        Ok(info) => Msg::ProjectOpened(make_state(
                            &path,
                            info,
                            vec![],
                            vec![],
                            vec![],
                            Default::default(),
                        )),
                        Err(e) => Msg::ProjectOpenedError(e.to_string()),
                    },
                )
            }
            Msg::OpenTerminal { path, id } => {
                self.selected = Some(id.clone());
                self.screen = Screen::Terminal {
                    assignment: id.clone(),
                };
                self.term = Some(TermScreen {
                    assignment: id.clone(),
                    project_path: path.clone(),
                    shared: Arc::new(Mutex::new(protoagent_ui_lib::termw::TermShared::new(
                        80, 24,
                    ))),
                    cols: 80,
                    rows: 24,
                    status: "connecting…".into(),
                });
                let p2 = path.clone();
                let id2 = id.clone();
                Task::perform(
                    async move {
                        let store = Store::open(&p2)?;
                        let a = store.get(&id2)?;
                        let mut conn = Connection::connect()?;
                        conn.ensure(
                            &a.id,
                            &a.agent,
                            &a.workdir,
                            Some(a.agent_session_id.clone()),
                        )?;
                        Ok(())
                    },
                    |r: anyhow::Result<()>| match r {
                        Ok(()) => Msg::Noop,
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::OpenExternal { path, id } => {
                let exe = std::env::current_exe().unwrap_or_default();
                for (bin, prefix) in [
                    ("gnome-terminal", vec!["--"]),
                    ("konsole", vec!["-e"]),
                    ("xfce4-terminal", vec!["-x"]),
                    ("alacritty", vec!["-e"]),
                    ("xterm", vec!["-e"]),
                ] {
                    if std::process::Command::new(bin)
                        .args(&prefix)
                        .arg(exe.join("protoagent"))
                        .arg("attach")
                        .arg(&id)
                        .arg("--workdir")
                        .arg(&path)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .is_ok()
                    {
                        self.push_event(&format!("opened {id} in external terminal"));
                        return Task::none();
                    }
                }
                self.push_event("terminal emulator not found");
                Task::none()
            }
            Msg::NewAdhoc { path, agent } => {
                let p = path.clone();
                let a = agent.clone();
                Task::perform(
                    async move { new_adhoc_session(&p, &a) },
                    move |r: anyhow::Result<(String, String)>| match r {
                        Ok((id, workdir)) => Msg::OpenTerminal {
                            path: workdir,
                            id: id.clone(),
                        },
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::StopAssignment { path, id } => {
                let p = path.clone();
                let n = id.clone();
                self.push_event(&format!("stopping {n}…"));
                Task::perform(
                    async move {
                        let store = Store::open(&p)?;
                        let a = store.get(&n)?;
                        let mut conn = Connection::connect()?;
                        conn.call_stop(&a.id)?;
                        Ok(())
                    },
                    |r: anyhow::Result<()>| match r {
                        Ok(()) => Msg::Noop,
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::RestartAssignment { path, id } => {
                let p = path.clone();
                let n = id.clone();
                self.push_event(&format!("restart (resume): {n}"));
                Task::perform(
                    async move {
                        let store = Store::open(&p)?;
                        let a = store.get(&n)?;
                        let mut conn = Connection::connect()?;
                        conn.ensure(
                            &a.id,
                            &a.agent,
                            &a.workdir,
                            Some(a.agent_session_id.clone()),
                        )?;
                        Ok(())
                    },
                    |r: anyhow::Result<()>| match r {
                        Ok(()) => Msg::Noop,
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::DeleteAssignment { path, id } => {
                let p = path.clone();
                let n = id.clone();
                Task::perform(
                    async move {
                        let store = Store::open(&p)?;
                        let a = store.get(&n)?;
                        let mut conn = Connection::connect()?;
                        let _ = conn.delete(&a.id);
                        store.delete(&a.id)?;
                        Ok(())
                    },
                    |r: anyhow::Result<()>| match r {
                        Ok(()) => Msg::Noop,
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::PinAssignment { path, id, name } => {
                let p = path.clone();
                let n = name.clone();
                let i = id.clone();
                Task::perform(
                    async move {
                        let store = Store::open(&p)?;
                        let mut a = store.get(&i)?;
                        a.adhoc = false;
                        a.name = n.clone();
                        store.save(&a)?;
                        Ok(())
                    },
                    |r: anyhow::Result<()>| match r {
                        Ok(()) => Msg::Noop,
                        Err(e) => Msg::TermStatus(e.to_string(), -1),
                    },
                )
            }
            Msg::CopyId(id) => {
                let ok = copy_to_clipboard(&id);
                self.push_event(if ok {
                    "id copied"
                } else {
                    "clipboard unavailable"
                });
                Task::none()
            }
            Msg::Sync => match protoagent_core::store::index_reconcile() {
                Ok((kept, dropped)) => {
                    self.push_event(&format!("index: {kept} kept, {dropped} dropped"));
                    Task::none()
                }
                Err(e) => {
                    self.push_event(&e.to_string());
                    Task::none()
                }
            },
            Msg::Select(id) => {
                self.selected = Some(id);
                Task::none()
            }
            Msg::OpenUrl(url) => {
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                Task::none()
            }
            Msg::ToggleRail => {
                self.rail_open = !self.rail_open;
                Task::none()
            }
            Msg::ToggleInspector => {
                self.inspector_open = !self.inspector_open;
                Task::none()
            }
            Msg::ToggleInspectorTab => {
                self.inspector_tab = self.inspector_tab.toggle_next();
                Task::none()
            }
            Msg::ToggleDensity => {
                self.density = self.density.toggle();
                self.push_event(&format!("density: {:?}", self.density));
                Task::none()
            }
            Msg::PaletteOpen => {
                self.palette.open();
                Task::none()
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
                if d < 0 {
                    self.palette.sel = self.palette.sel.saturating_sub((-d) as usize);
                } else {
                    self.palette.sel += d as usize;
                }
                Task::none()
            }
            Msg::PaletteExec => self.palette_exec(),
            Msg::CloseModal => {
                self.modal = None;
                Task::none()
            }
            Msg::ModalText(v) => {
                self.modal_text = v;
                Task::none()
            }
            Msg::TermOutput(data) => {
                if let Some(t) = self.term.as_mut() {
                    t.shared.lock().unwrap().feed(&data);
                }
                Task::none()
            }
            Msg::TermTailEnd => {
                if let Some(t) = self.term.as_mut() {
                    t.status = "connected".into();
                    let (c, r) = (t.cols, t.rows);
                    let a = t.assignment.clone();
                    // SIGWINCH ping-pong: TUI перерисовывается под текущий размер
                    return Task::perform(
                        async move {
                            if let Ok(mut conn) = Connection::connect() {
                                let _ = conn.resize(&a, c, r.saturating_sub(1));
                                let _ = conn.resize(&a, c, r);
                            }
                        },
                        |_| Msg::Noop,
                    );
                }
                Task::none()
            }
            Msg::TermScrollDelta(lines) => {
                if let Some(t) = self.term.as_mut() {
                    t.shared.lock().unwrap().scroll_display(lines);
                }
                Task::none()
            }
            Msg::TermStatus(status, code) => {
                if let Some(t) = self.term.as_mut() {
                    t.status = format!("{status} ({code})");
                    t.shared.lock().unwrap().feed(
                        format!("\r\n\x1b[38;5;245m[protoagent] {status} (код {code})\x1b[0m\r\n")
                            .as_bytes(),
                    );
                }
                Task::none()
            }
            Msg::TermKey(bytes) => {
                if let Some(t) = self.term.as_mut() {
                    term_cmd(&t.assignment, &TermCmd::Input(bytes));
                }
                Task::none()
            }
            Msg::WindowResized(w, h) => {
                if let Some(t) = self.term.as_mut() {
                    let cols = ((w - 40.0) / protoagent_ui_lib::termw::CELL_W) as u16;
                    let rows = ((h - 140.0) / protoagent_ui_lib::termw::CELL_H) as u16;
                    if cols != t.cols && rows != t.rows && cols > 5 && rows > 3 {
                        t.cols = cols;
                        t.rows = rows;
                        t.shared
                            .lock()
                            .unwrap()
                            .resize(cols as usize, rows as usize);
                        term_cmd(&t.assignment, &TermCmd::Resize(cols, rows));
                    }
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    // ——— клавиатура ———

    fn handle_key(&mut self, key: keyboard::Key, modifiers: keyboard::Modifiers) -> Task<Msg> {
        use keyboard::key::Named;
        let ctrl = modifiers.contains(keyboard::Modifiers::CTRL);

        if self.palette.open {
            return match (&key, modifiers) {
                (keyboard::Key::Named(Named::Escape), _) => {
                    self.palette.close();
                    Task::none()
                }
                (keyboard::Key::Named(Named::ArrowDown), _) => {
                    self.palette.sel += 1;
                    Task::none()
                }
                (keyboard::Key::Named(Named::ArrowUp), _) => {
                    self.palette.sel = self.palette.sel.saturating_sub(1);
                    Task::none()
                }
                (keyboard::Key::Named(Named::Enter), _) => self.palette_exec(),
                (keyboard::Key::Character(ref c), m) if !m.contains(keyboard::Modifiers::CTRL) => {
                    self.palette.query.push_str(&c.to_string());
                    self.palette.sel = 0;
                    Task::none()
                }
                (keyboard::Key::Named(Named::Backspace), _) => {
                    self.palette.query.pop();
                    self.palette.sel = 0;
                    Task::none()
                }
                _ => Task::none(),
            };
        }

        if self.modal.is_some() {
            if let (keyboard::Key::Named(Named::Escape), _) = (&key, modifiers) {
                self.modal = None;
            }
            return Task::none();
        }

        if ctrl {
            if let keyboard::Key::Character(ref c) = key {
                return match c.as_str() {
                    "p" => {
                        self.palette.open();
                        Task::none()
                    }
                    "t" => {
                        let path = self.current_path();
                        let agent = self.new_agent.clone();
                        Task::perform(async move { Msg::NewAdhoc { path, agent } }, |m| m)
                    }
                    "b" => {
                        self.rail_open = !self.rail_open;
                        Task::none()
                    }
                    "i" => {
                        self.inspector_open = !self.inspector_open;
                        Task::none()
                    }
                    _ => Task::none(),
                };
            }
        }

        if matches!(self.screen, Screen::Terminal { .. }) {
            if let Some(bytes) = key_to_input(&key, modifiers) {
                return Task::perform(async move { Msg::TermKey(bytes) }, |m| m);
            }
        }
        Task::none()
    }

    fn palette_exec(&mut self) -> Task<Msg> {
        let items = self.palette_items();
        let visible = palette::filtered(&items, &self.palette.query);
        if let Some(item) = visible.get(self.palette.sel) {
            let msg = item.msg.clone();
            self.palette.close();
            return Task::perform(async move { msg }, |m| m);
        }
        Task::none()
    }

    fn palette_items(&self) -> Vec<palette::Item> {
        let mut items: Vec<palette::Item> = Vec::new();

        // Attention: failed/oom-killed первыми
        for p in [&self.project, &self.general].into_iter().flatten() {
            for a in &p.assignments {
                let status = p
                    .daemon_status
                    .iter()
                    .find(|i| i.name == a.id)
                    .map(|i| i.status.clone())
                    .unwrap_or_else(|| a.status.clone());
                if status == "failed" || status == "oom-killed" {
                    items.push(palette::Item {
                        section: "attention",
                        label: format!("Restart (resume): {}", a.name),
                        msg: Msg::RestartAssignment {
                            path: p.path.clone(),
                            id: a.id.clone(),
                        },
                    });
                }
            }
        }

        items.push(palette::Item {
            section: "screens",
            label: "Home".into(),
            msg: Msg::GoHome,
        });
        items.push(palette::Item {
            section: "screens",
            label: "General (default workspace)".into(),
            msg: Msg::OpenGeneral,
        });
        for e in &self.recents {
            items.push(palette::Item {
                section: "screens",
                label: format!("Project: {}", e.name),
                msg: Msg::OpenProject(e.path.clone()),
            });
        }
        items.push(palette::Item {
            section: "actions",
            label: "New terminal (claude, General)".into(),
            msg: Msg::NewAdhoc {
                path: protoagent_core::store::general_dir()
                    .to_string_lossy()
                    .to_string(),
                agent: "claude".into(),
            },
        });
        items.push(palette::Item {
            section: "actions",
            label: "New terminal (opencode, General)".into(),
            msg: Msg::NewAdhoc {
                path: protoagent_core::store::general_dir()
                    .to_string_lossy()
                    .to_string(),
                agent: "opencode".into(),
            },
        });
        items.push(palette::Item {
            section: "actions",
            label: "Add project…".into(),
            msg: Msg::PickFolder,
        });
        items.push(palette::Item {
            section: "actions",
            label: "Sync index".into(),
            msg: Msg::Sync,
        });
        if let Some(id) = &self.selected {
            items.push(palette::Item {
                section: "actions",
                label: format!("Copy session id ({id})"),
                msg: Msg::CopyId(id.clone()),
            });
        }
        items.push(palette::Item {
            section: "view",
            label: "Toggle rail (Ctrl+B)".into(),
            msg: Msg::ToggleRail,
        });
        items.push(palette::Item {
            section: "view",
            label: "Toggle inspector (Ctrl+I)".into(),
            msg: Msg::ToggleInspector,
        });
        items.push(palette::Item {
            section: "view",
            label: "Toggle density".into(),
            msg: Msg::ToggleDensity,
        });
        items
    }

    // ——— view ———

    fn view(&self) -> Element<'_, Msg> {
        let pad = self.density.pad();
        let font = self.density.font();

        let header = self.view_header(self.density.font());
        let rail: Element<'_, Msg> = if self.rail_open {
            self.view_rail()
        } else {
            column![].into()
        };
        let center: Element<'_, Msg> = match &self.screen {
            Screen::Home => self.view_home(),
            Screen::Project(path) => match &self.project {
                Some(p) if p.path == *path => self.view_project(p),
                Some(g) if g.path == protoagent_core::store::general_dir().to_string_lossy() => {
                    self.view_project(g)
                }
                _ => container(text("loading…")).into(),
            },
            Screen::Terminal { assignment } => match &self.term {
                Some(t) => self.view_terminal(t, assignment, font),
                None => container(text("…")).into(),
            },
        };
        let inspector: Element<'_, Msg> = if self.inspector_open {
            self.view_inspector()
        } else {
            column![].into()
        };
        let status_msg = self.status_msg.clone();
        let statusbar = statusbar::view(&status_msg, self.daemon_ok, self.density);

        column![
            header,
            row![rail, center, inspector]
                .width(Length::Fill)
                .height(Length::Fill),
            statusbar,
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_header(&self, font: f32) -> Element<'_, Msg> {
        row![
            text("protoagent").size(font + 3.0).color(theme::BLUE),
            button(text("palette · Ctrl P").size(11)).on_press(Msg::PaletteOpen),
            iced::widget::horizontal_space(),
            button(text("+ New terminal").size(12)).on_press(Msg::NewAdhoc {
                path: self.current_path(),
                agent: self.new_agent.clone(),
            }),
            button(text("Add project").size(12)).on_press(Msg::PickFolder),
            text(if self.daemon_ok {
                "● daemon"
            } else {
                "● daemon down"
            })
            .size(11)
            .color(if self.daemon_ok {
                theme::GREEN
            } else {
                theme::RED
            }),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .into()
    }

    fn view_rail(&self) -> Element<'_, Msg> {
        let mut col = column![
            text("NODES").size(10).color(theme::FG_FAINT),
            text("local").size(12).color(theme::FG_FAINT),
            text("").size(6),
            text("PROJECTS").size(10).color(theme::FG_FAINT),
            button(
                row![
                    text("★ General").size(12).color(theme::YELLOW),
                    text("default").size(10).color(theme::FG_FAINT),
                ]
                .spacing(6),
            )
            .on_press(Msg::OpenGeneral)
            .width(Length::Fill),
        ]
        .spacing(4);
        for e in &self.recents {
            col = col.push(
                button(text(e.name.clone()).size(12))
                    .on_press(Msg::OpenProject(e.path.clone()))
                    .width(Length::Fill),
            );
        }
        col = col.push(text("").size(6));
        col = col.push(text("SESSIONS").size(10).color(theme::FG_FAINT));
        if let Some(p) = &self.project {
            for a in &p.assignments {
                let status = p
                    .daemon_status
                    .iter()
                    .find(|i| i.name == a.id)
                    .map(|i| i.status.clone())
                    .unwrap_or_else(|| a.status.clone());
                let (dot, color) = theme::status_dot(&status);
                let badge = if a.adhoc {
                    text("·ad-hoc").size(10).color(theme::FG_FAINT)
                } else {
                    text("").size(10)
                };
                col = col.push(
                    button(
                        row![text(dot).color(color), text(a.name.clone()).size(11), badge,]
                            .spacing(4),
                    )
                    .on_press(Msg::Select(a.id.clone()))
                    .width(Length::Fill),
                );
            }
        }
        scrollable(container(col.spacing(6)).padding([8, 8]))
            .height(Length::Fill)
            .into()
    }

    fn view_inspector(&self) -> Element<'_, Msg> {
        let sel = self.selected.clone();
        let (name, status, peak, artifacts) = self.selected_context(sel.as_deref());

        let rows: Vec<inspector::Row> = artifacts
            .iter()
            .map(|a| inspector::Row {
                assign: a.assign.clone(),
                kind: a.kind.clone(),
                text: a.text.clone(),
                url: a.url.clone(),
                count: a.count,
            })
            .collect();

        let ctx = inspector::Ctx {
            name,
            tab: self.inspector_tab,
            artifacts: rows,
            peak_mb: peak,
            out_kb: 0,
            status,
            events: &self.events,
        };

        let tabs = row![
            button(text("Artifacts").size(11)).on_press(Msg::ToggleInspectorTab),
            button(text("Resources").size(11)).on_press(Msg::ToggleInspectorTab),
            button(text("Events").size(11)).on_press(Msg::ToggleInspectorTab),
        ]
        .spacing(4);

        container(
            column![
                row![
                    text("INSPECTOR").size(10).color(theme::FG_FAINT),
                    iced::widget::horizontal_space(),
                    button(text("Ctrl+I").size(10)).on_press(Msg::ToggleInspector),
                ],
                tabs,
                inspector::view(&ctx),
            ]
            .spacing(8),
        )
        .width(Length::Fixed(280.0))
        .height(Length::Fill)
        .padding([8, 8])
        .style(|_| container::Style {
            background: Some(theme::BG_DEEP.into()),
            ..Default::default()
        })
        .into()
    }

    fn selected_context(&self, sel_id: Option<&str>) -> (String, String, u64, Vec<UiArtifact>) {
        let sources: Vec<&ProjectState> = [&self.project, &self.general]
            .into_iter()
            .flatten()
            .collect();
        for p in sources {
            if let Some(a) = p.assignments.iter().find(|x| Some(x.id.as_str()) == sel_id) {
                let status = p
                    .daemon_status
                    .iter()
                    .find(|i| i.name == a.id)
                    .map(|i| i.status.clone())
                    .unwrap_or_else(|| a.status.clone());
                let arts: Vec<UiArtifact> = p
                    .artifacts
                    .iter()
                    .filter(|x| x.assign == a.name)
                    .cloned()
                    .collect();
                return (
                    a.name.clone(),
                    status,
                    p.peaks.get(&a.id).copied().unwrap_or(0),
                    arts,
                );
            }
        }
        (String::new(), String::new(), 0, vec![])
    }

    fn view_statusbar(&self) -> Element<'_, Msg> {
        row![
            text(self.status_msg.clone()).size(11).color(theme::FG_DIM),
            iced::widget::horizontal_space(),
            text(format!("density: {:?}", self.density))
                .size(11)
                .color(theme::FG_FAINT),
            text(" · Ctrl+P palette · Ctrl+T new terminal · Ctrl+B rail · Ctrl+I inspector")
                .size(11)
                .color(theme::FG_FAINT),
        ]
        .spacing(10)
        .padding([6, 14])
        .width(Length::Fill)
        .into()
    }

    // ——— экраны ———

    fn view_home(&self) -> Element<'_, Msg> {
        let (run, fail, total) = self.summary;
        let mut col = column![row![
            text("Sessions").size(20),
            text(format!("{run} running · {fail} failed · {total} total"))
                .size(13)
                .color(theme::FG_DIM),
        ]
        .spacing(12)
        .align_y(Alignment::Center),]
        .spacing(12);

        if let Some(g) = &self.general {
            col = col.push(
                button(
                    column![
                        row![
                            text("★ General").size(15),
                            text("default").size(10).color(theme::FG_FAINT),
                        ]
                        .spacing(8),
                        text("default workspace — ask anything, no project folder required")
                            .size(12)
                            .color(theme::FG_DIM),
                        button(text("+ New terminal").size(12)).on_press(Msg::NewAdhoc {
                            path: g.path.clone(),
                            agent: self.new_agent.clone(),
                        }),
                    ]
                    .spacing(6)
                    .align_x(Alignment::Start),
                )
                .padding(14)
                .on_press(Msg::OpenGeneral)
                .width(Length::Fill),
            );
        }

        for e in &self.recents {
            if e.path == protoagent_core::store::general_dir().to_string_lossy() {
                continue;
            }
            col = col.push(
                button(
                    column![
                        row![
                            text(e.name.clone()).size(15),
                            text(e.description.clone()).size(12).color(theme::FG_DIM),
                        ]
                        .spacing(8),
                        text(e.path.clone()).size(11).color(theme::BLUE),
                        button(text("+ New terminal").size(11)).on_press(Msg::NewAdhoc {
                            path: e.path.clone(),
                            agent: self.new_agent.clone(),
                        }),
                    ]
                    .spacing(4)
                    .align_x(Alignment::Start),
                )
                .padding(14)
                .on_press(Msg::OpenProject(e.path.clone()))
                .width(Length::Fill),
            );
        }

        if self.recents.is_empty() {
            col = col.push(
                container(
                    column![
                        text("Pick an agent above and open a terminal").size(14),
                        button(text("Open General").size(13))
                            .padding(10)
                            .on_press(Msg::OpenGeneral),
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center),
                )
                .center_x(Length::Fill)
                .padding(30),
            );
        }
        scrollable(col.spacing(14)).into()
    }

    fn view_project(&self, p: &ProjectState) -> Element<'_, Msg> {
        let mut rows: Vec<Element<'_, Msg>> = Vec::new();
        for a in &p.assignments {
            let status = p
                .daemon_status
                .iter()
                .find(|i| i.name == a.id)
                .map(|i| i.status.clone())
                .unwrap_or_else(|| a.status.clone());
            let (dot, dotc) = theme::status_dot(&status);
            let peak = p.peaks.get(&a.id).copied().unwrap_or(0) / 1024;

            let chips: Vec<Element<'_, Msg>> = p
                .artifacts
                .iter()
                .filter(|x| x.assign == a.name)
                .take(3)
                .map(|x| {
                    let kind = match x.kind.as_str() {
                        "pr" => "PR",
                        "issue" => "issue",
                        "todo" => "todo",
                        _ => "link",
                    };
                    let xc = if x.count > 1 {
                        format!(" ×{}", x.count)
                    } else {
                        String::new()
                    };
                    button(text(format!("[{kind}{xc}]")).size(10).color(theme::BLUE))
                        .on_press(Msg::OpenUrl(x.url.clone()))
                        .into()
                })
                .collect();
            let chips_el: Element<'_, Msg> = if chips.is_empty() {
                text("").size(10).into()
            } else {
                Row::with_children(chips).spacing(4).into()
            };

            let restart_btn: Element<'_, Msg> = if status == "failed" || status == "oom-killed" {
                button(text("⟳ Restart (resume)").size(11).color(theme::YELLOW))
                    .on_press(Msg::RestartAssignment {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    })
                    .into()
            } else {
                text("").size(11).into()
            };

            let pin_btn: Element<'_, Msg> = if a.adhoc {
                button(text("Pin").size(11))
                    .on_press(Msg::ModalPin {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    })
                    .into()
            } else {
                text("").size(11).into()
            };

            rows.push(
                row![
                    text(dot).color(dotc),
                    text(a.name.clone()).size(13),
                    text(a.agent.clone()).size(12).color(theme::FG_DIM),
                    text(short_str(&a.agent_session_id, 14))
                        .size(11)
                        .color(theme::FG_FAINT),
                    if peak > 0 {
                        text(format!("peak {peak} MB"))
                            .size(11)
                            .color(theme::FG_DIM)
                    } else {
                        text("").size(11)
                    },
                    chips_el,
                    button(text("Terminal").size(11)).on_press(Msg::OpenTerminal {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    }),
                    button(text("⧉")).on_press(Msg::OpenExternal {
                        path: p.path.clone(),
                        id: a.id.clone(),
                    }),
                    restart_btn,
                    pin_btn,
                    button(text("✕").color(theme::RED)).on_press(Msg::ModalDelete {
                        path: p.path.clone(),
                        id: a.id.clone(),
                        name: a.name.clone(),
                    }),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
            );
        }

        let table: Element<'_, Msg> = if p.assignments.is_empty() {
            container(text("Pick an agent above and open a terminal"))
                .center_x(Length::Fill)
                .into()
        } else {
            Column::with_children(rows).spacing(4).into()
        };

        let runaway_row: Element<'_, Msg> = if p.daemon_status.iter().any(|i| i.status == "runaway")
        {
            row![
                text("runaway detected — kill the session?").color(theme::ORANGE),
                button(text("Kill")).on_press(Msg::Noop),
                button(text("Continue")).on_press(Msg::Noop),
            ]
            .spacing(8)
            .into()
        } else {
            column![].into()
        };

        container(
            column![
                row![
                    button(text("← Home")).on_press(Msg::GoHome),
                    text(p.info.name.clone()).size(20),
                    text(p.info.description.clone())
                        .size(13)
                        .color(theme::FG_DIM),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                text(p.path.clone()).size(11).color(theme::BLUE),
                row![
                    text("New session:").size(12).color(theme::FG_DIM),
                    button(text(format!("agent: {}", self.new_agent))).on_press(Msg::ToggleAgent),
                    button(text("Open terminal")).on_press(Msg::NewAdhoc {
                        path: p.path.clone(),
                        agent: self.new_agent.clone(),
                    }),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                table,
                runaway_row,
            ]
            .spacing(12),
        )
        .padding([10, self.density.pad() as u16])
        .into()
    }

    fn view_terminal(&self, t: &TermScreen, assignment: &str, font: f32) -> Element<'_, Msg> {
        let shared = Arc::clone(&t.shared);
        column![
            row![
                button(text("← back")).on_press(Msg::BackToProject),
                text(assignment.to_string()).size(font),
                text(t.status.clone()).size(11).color(theme::FG_DIM),
                iced::widget::horizontal_space(),
                button(text("⧉ External")).on_press(Msg::OpenExternal {
                    path: t.project_path.clone(),
                    id: t.assignment.clone(),
                }),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            container(
                iced::Element::new(iced::widget::canvas(TerminalWidget::new(shared))).map(|m| {
                    match m {
                        protoagent_ui_lib::termw::TermWidgetMsg::Scroll(n) => {
                            Msg::TermScrollDelta(n)
                        }
                    }
                }),
            )
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .spacing(10)
        .into()
    }
}

fn make_state(
    path: &str,
    info: protoagent_core::store::ProjectInfo,
    assignments: Vec<protoagent_core::store::Assignment>,
    statuses: Vec<protoagent_protocol::SessionInfo>,
    artifacts: Vec<UiArtifact>,
    peaks: std::collections::HashMap<String, u64>,
) -> ProjectState {
    ProjectState {
        path: path.into(),
        info,
        assignments,
        daemon_status: statuses,
        artifacts,
        peaks,
    }
}

fn short_str(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else if s.is_empty() {
        "-".into()
    } else {
        s.to_string()
    }
}

// ——— helpers ———

fn new_adhoc_session(path: &str, agent: &str) -> anyhow::Result<(String, String)> {
    let store = Store::open(path)?;
    let short = protoagent_core::store::new_id()
        .get(..4)
        .unwrap()
        .to_string();
    let mut name = format!("quick-{short}");
    while store.name_taken(&name) {
        name = format!("quick-{}", protoagent_core::store::new_id());
    }
    let a = protoagent_core::store::Assignment {
        id: protoagent_core::store::new_id(),
        name: name.clone(),
        agent: agent.to_string(),
        agent_session_id: String::new(),
        workdir: store.workdir.to_string_lossy().to_string(),
        status: "created".into(),
        created_at: protoagent_protocol::now_rfc3339(),
        updated_at: String::new(),
        last_opened_at: String::new(),
        adhoc: true,
    };
    store.save(&a)?;
    let mut conn = Connection::connect()?;
    conn.create(&a.id, agent, &store.workdir.to_string_lossy())?;
    Ok((a.id, store.workdir.to_string_lossy().to_string()))
}

fn copy_to_clipboard(text: &str) -> bool {
    match arboard::Clipboard::new() {
        Ok(mut cb) => cb.set_text(text.to_string()).is_ok(),
        Err(_) => false,
    }
}

fn connect_or_spawn() -> anyhow::Result<Connection> {
    if Connection::available() {
        return Connection::connect();
    }
    let exe = std::env::current_exe()?;
    let daemon_bin = exe
        .parent()
        .map(|p| p.join("protoagentd"))
        .ok_or_else(|| anyhow::anyhow!("protoagentd not found"))?;
    std::process::Command::new(daemon_bin)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("spawn daemon")?;
    for _ in 0..40 {
        if Connection::available() {
            return Connection::connect();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    anyhow::bail!("daemon did not start")
}

fn open_project(path: &str) -> anyhow::Result<ProjectState> {
    if !project_exists(path) {
        let base = PathBuf::from(path)
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        project_init(path, &base, "")?;
    }
    let abs = protoagent_core::store::validate_workdir(path)?;
    let abs_str = abs.to_string_lossy().to_string();
    let info = protoagent_core::store::project_load(&abs_str)?;
    protoagent_core::store::recent_add(&abs_str, &info)?;
    let store = Store::open(&abs_str)?;
    let assignments = store.list()?;
    let mut conn = Connection::connect()?;
    let statuses = conn.list()?;
    let (artifacts, peaks) = collect_extras(&store, &assignments);
    Ok(ProjectState {
        path: abs_str,
        info,
        assignments,
        daemon_status: statuses,
        artifacts,
        peaks,
    })
}

fn refresh_state(path: &str) -> anyhow::Result<ProjectState> {
    let info = protoagent_core::store::project_load(path)?;
    let store = Store::open(path)?;
    let assignments = store.list()?;
    let mut conn = Connection::connect()?;
    let statuses = conn.list()?;
    let (artifacts, peaks) = collect_extras(&store, &assignments);
    Ok(ProjectState {
        path: path.into(),
        info,
        assignments,
        daemon_status: statuses,
        artifacts,
        peaks,
    })
}

fn collect_extras(
    store: &Store,
    assignments: &[protoagent_core::store::Assignment],
) -> (Vec<UiArtifact>, std::collections::HashMap<String, u64>) {
    let mut artifacts: Vec<UiArtifact> = Vec::new();
    let mut peaks: std::collections::HashMap<String, u64> = Default::default();
    let base = store.workdir.join(".protoagent").join("assignments");
    for a in assignments {
        for art in protoagent_core::extract::Extractor::load_artifacts(
            base.join(format!("{}.extracted.json", a.id)),
        ) {
            artifacts.push(UiArtifact {
                assign: a.name.clone(),
                kind: art.kind,
                text: art.text,
                url: art.url,
                count: art.count,
            });
        }
        if let Ok(data) = std::fs::read_to_string(base.join(format!("{}.stats.json", a.id))) {
            if let Ok(st) = serde_json::from_slice::<protoagent_core::stats::Stats>(data.as_bytes())
            {
                let peak = st.runs.iter().map(|r| r.peak_mem_kb).max().unwrap_or(0);
                peaks.insert(a.id.clone(), peak);
            }
        }
    }
    artifacts.truncate(30);
    (artifacts, peaks)
}

fn init_project(path: &str) -> anyhow::Result<(String, protoagent_core::store::ProjectInfo)> {
    let info = protoagent_core::store::project_init(path, "", "")?;
    Ok((path.into(), info))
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
        Err(e) => Err(e.to_string()),
    }
}

fn key_to_input(key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Option<Vec<u8>> {
    use keyboard::key::Named;
    match key {
        keyboard::Key::Character(ref c) => {
            let s = c.to_string();
            if modifiers.contains(keyboard::Modifiers::CTRL) {
                let ch = s.chars().next().unwrap_or(' ');
                let b = (ch.to_ascii_uppercase() as u8) & 0x1f;
                Some(vec![b])
            } else {
                Some(s.into_bytes())
            }
        }
        keyboard::Key::Named(n) => match n {
            Named::Enter => Some(b"\r".to_vec()),
            Named::Backspace => Some(b"\x7f".to_vec()),
            Named::Tab => Some(b"\t".to_vec()),
            Named::Escape => Some(b"\x1b".to_vec()),
            Named::ArrowUp => Some(b"\x1b[A".to_vec()),
            Named::ArrowDown => Some(b"\x1b[B".to_vec()),
            Named::ArrowRight => Some(b"\x1b[C".to_vec()),
            Named::ArrowLeft => Some(b"\x1b[D".to_vec()),
            _ => None,
        },
        _ => None,
    }
}

impl From<protoagent_ui_lib::termw::TermWidgetMsg> for Msg {
    fn from(m: protoagent_ui_lib::termw::TermWidgetMsg) -> Self {
        match m {
            protoagent_ui_lib::termw::TermWidgetMsg::Scroll(n) => Msg::TermScrollDelta(n),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> App {
        App::default()
    }

    #[test]
    fn suggest_budget_shapes() {
        let (high, max) = protoagent_core::store::suggest_budget(812);
        assert!(high.ends_with('M') || high.ends_with('G'));
        assert!(max.ends_with('M') || max.ends_with('G'));
    }

    #[test]
    fn reducer_palette_open_close() {
        let mut app = test_app();
        app.palette.open();
        assert!(app.palette.open);
        let _ = app.update(Msg::PaletteClose);
        assert!(!app.palette.open);
    }

    #[test]
    fn reducer_palette_query_and_nav() {
        let mut app = test_app();
        app.palette.open();
        let _ = app.update(Msg::PaletteQuery("gen".into()));
        assert_eq!(app.palette.query, "gen");
        let _ = app.update(Msg::PaletteMove(1));
        let _ = app.update(Msg::PaletteMove(-1));
    }

    #[test]
    fn reducer_density_toggle() {
        let mut app = test_app();
        let before = app.density;
        let _ = app.update(Msg::ToggleDensity);
        assert_ne!(app.density, before);
        let _ = app.update(Msg::ToggleDensity);
        assert_eq!(app.density, before);
    }

    #[test]
    fn reducer_rail_inspector_toggle() {
        let mut app = test_app();
        let rail = app.rail_open;
        let insp = app.inspector_open;
        let _ = app.update(Msg::ToggleRail);
        let _ = app.update(Msg::ToggleInspector);
        assert_ne!(app.rail_open, rail);
        assert_ne!(app.inspector_open, insp);
    }

    #[test]
    fn reducer_select_persists() {
        let mut app = test_app();
        app.selected = Some("abc".into());
        // ProjectOpened без этой сессии сбрасывает selected
        let state = ProjectState {
            path: "/tmp/x".into(),
            info: Default::default(),
            assignments: vec![],
            daemon_status: vec![],
            artifacts: vec![],
            peaks: Default::default(),
        };
        let _ = app.update(Msg::ProjectOpened(state));
        // assignment "abc" не найден в новом состоянии → selected сброшен
        assert_eq!(app.selected, None, "selected должен сброситься");
    }
}

fn main() -> iced::Result {
    std::panic::set_hook(Box::new(|info| {
        let home = protoagent_core::paths::home();
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::write(
            home.join("ui-panic.log"),
            format!("PANIC: {info}\nloc: {:?}\n", info.location()),
        );
        eprintln!("PANIC: {info}");
    }));
    protoagent_core::paths::ensure_home().ok();
    iced::application("protoagent", App::update, App::view)
        .theme(|_| iced::Theme::Dark)
        .subscription(App::subscription)
        .run_with(|| (App::default(), Task::none()))
}
