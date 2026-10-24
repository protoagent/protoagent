#![allow(dead_code)]
#![allow(unused_imports)]
#![allow(unused_variables)]
use iced::widget::{button, column, container, row, scrollable, text, text_input, Column};
use iced::{keyboard, Alignment, Element, Length, Subscription, Task};
use protoagent_core::store::{recent_load, Store};
use protoagent_protocol::client::Connection;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use protoagent_ui_lib::termw::TerminalWidget;

// ——— модель ———

#[derive(Default)]
struct App {
    screen: Screen,
    recents: Vec<protoagent_core::store::RecentEntry>,
    project: Option<ProjectState>,
    term: Option<TermScreen>,
    error: String,
    width: f32,
    height: f32,
}

#[derive(Default, Clone)]
enum Screen {
    #[default]
    Home,
    Project(String),
    Terminal {
        assignment: String,
        workdir: String,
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
    new_name: String,
    new_agent: String,
    creating: bool,
}

#[derive(Debug, Clone)]
struct UiArtifact {
    assign: String,
    kind: String,
    text: String,
    url: String,
}

#[derive(Clone)]
struct TermScreen {
    assignment: String,
    workdir: String,
    shared: Arc<Mutex<protoagent_ui_lib::termw::TermShared>>,
    cols: u16,
    rows: u16,
    cmd_tx: std::sync::mpsc::Sender<TermCmd>,
}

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

// ——— сообщения ———

#[derive(Debug, Clone)]
enum Msg {
    Tick,
    RecentsLoaded(Vec<protoagent_core::store::RecentEntry>),
    OpenProject(String),
    ProjectOpened(ProjectState),
    ProjectOpenedError(String),
    PickFolder,
    FolderPicked(Result<String, String>),
    InitProject(String),
    ProjectInited(String, protoagent_core::store::ProjectInfo),
    OpenTerminal(String),
    OpenExternal(String),
    StopAssignment(String),
    DeleteAssignment(String),
    AssignmentStopped(Result<(), String>),
    AssignmentDeleted(Result<(), String>),
    ShowCreateForm,
    NewName(String),
    ToggleAgent,
    CreateAssignment,
    AssignmentCreated(Result<(String,), String>),
    BackToProject,
    GoHome,
    TermOutput(Vec<u8>),
    TermTailEnd,
    TermScrollDelta(i32),
    TermStatus(String, i32),
    TermKey(Vec<u8>),
    WindowResized(f32, f32),
    OpenUrl(String),
    Noop,
}

// ——— вход/выход ———

fn main() -> iced::Result {
    std::panic::set_hook(Box::new(|info| {
        let home = protoagent_core::paths::home();
        let _ = std::fs::create_dir_all(&home);
        let msg = format!(
            "{} PANIC: {}\nloc: {:?}\n",
            protoagent_protocol::now_rfc3339(),
            info,
            info.location()
        );
        let _ = std::fs::write(home.join("ui-panic.log"), msg);
        eprintln!("PANIC: {info}");
    }));
    protoagent_core::paths::ensure_home().ok();
    iced::application("protoagent", App::update, App::view)
        .theme(|_| iced::Theme::Dark)
        .subscription(App::subscription)
        .run_with(|| (App::default(), Task::none()))
}

impl App {
    fn new() -> Self {
        Self::default()
    }

    fn subscription(&self) -> Subscription<Msg> {
        let mut subs: Vec<Subscription<Msg>> = vec![
            iced::time::every(std::time::Duration::from_secs(2)).map(|_| Msg::Tick),
            iced::window::resize_events()
                .map(|(_, size)| Msg::WindowResized(size.width, size.height)),
        ];
        // клавиатура для терминала
        if let Some(t) = &self.term {
            let assignment = t.assignment.clone();
            subs.push(iced::keyboard::on_key_press(move |key, modifiers| {
                key_to_input(&key, modifiers).map(Msg::TermKey)
            }));
            // поток вывода
            let a2 = assignment.clone();
            subs.push(Subscription::run_with_id(
                protoagent_ui_lib::termw::STREAM_CHANNEL_ID,
                iced::stream::channel(
                    protoagent_ui_lib::termw::STREAM_CHANNEL_ID,
                    move |mut out| async move {
                        use iced::futures::SinkExt;
                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                        let a3 = a2.clone();
                        std::thread::spawn(move || {
                            let Ok(mut conn) = Connection::connect() else {
                                let _ =
                                    tx.send(Msg::TermStatus("daemon connect failed".into(), -1));
                                return;
                            };
                            let Ok(mut stream) = conn.attach(&a3) else {
                                let _ = tx.send(Msg::TermStatus("attach failed".into(), -1));
                                return;
                            };
                            loop {
                                match stream.pump_with(|data| {
                                    let _ = tx.send(Msg::TermOutput(data.to_vec()));
                                }) {
                                    Ok(Some(
                                        protoagent_protocol::client::AttachEvent::Status {
                                            status,
                                            exit_code,
                                        },
                                    )) => {
                                        let _ = tx.send(Msg::TermStatus(status, exit_code));
                                        return;
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        let _ = tx.send(Msg::TermStatus(e.to_string(), -1));
                                        return;
                                    }
                                }
                            }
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
                if let Some(path) = self.project.as_ref().map(|p| p.path.clone()) {
                    return Task::perform(async move { refresh_state(&path) }, |r| match r {
                        Ok(state) => Msg::ProjectOpened(state),
                        Err(_) => Msg::Noop,
                    });
                }
                Task::none()
            }
            Msg::RecentsLoaded(r) => {
                self.recents = r;
                Task::none()
            }
            Msg::OpenProject(path) => {
                let p = path.clone();
                Task::perform(async move { open_project(&p) }, move |r| match r {
                    Ok(state) => Msg::ProjectOpened(state),
                    Err(e) => Msg::ProjectOpenedError(e.to_string()),
                })
            }
            Msg::ProjectOpenedError(e) => {
                self.error = e;
                Task::none()
            }
            Msg::ProjectOpened(state) => {
                self.screen = Screen::Project(state.path.clone());
                self.project = Some(state);
                Task::none()
            }
            Msg::PickFolder => Task::perform(async move { pick_folder().await }, Msg::FolderPicked),
            Msg::FolderPicked(Ok(path)) => {
                Task::perform(async move { Msg::OpenProject(path) }, |m| m)
            }
            Msg::FolderPicked(Err(e)) => {
                self.error = e;
                Task::none()
            }
            Msg::InitProject(path) => {
                let p = path.clone();
                Task::perform(async move { init_project(&p) }, move |r| match r {
                    Ok((pp, info)) => Msg::ProjectInited(pp, info),
                    Err(e) => Msg::ProjectInited(e.to_string(), Default::default()),
                })
            }
            Msg::ProjectInited(path_or_err, info) => {
                if info.name.is_empty() {
                    self.error = path_or_err;
                    return Task::none();
                }
                Task::perform(async move { Msg::OpenProject(path_or_err) }, |m| m)
            }
            Msg::OpenTerminal(assignment) => {
                if let Some(p) = &self.project {
                    self.screen = Screen::Terminal {
                        assignment: assignment.clone(),
                        workdir: p.path.clone(),
                    };
                    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<TermCmd>();
                    if let Some(map) = CMD_TX.lock().unwrap().as_mut() {
                        map.insert(assignment.clone(), cmd_tx.clone());
                    }
                    // cmd_rx уйдёт в worker при его старте
                    std::thread::spawn(move || while cmd_rx.recv().is_ok() {});
                    self.term = Some(TermScreen {
                        assignment: assignment.clone(),
                        workdir: p.path.clone(),
                        shared: Arc::new(Mutex::new(protoagent_ui_lib::termw::TermShared::new(
                            80, 24,
                        ))),
                        cols: 80,
                        rows: 24,
                        cmd_tx,
                    });
                    // ensure: агент должен работать
                    let path = p.path.clone();
                    let a2 = assignment.clone();
                    return Task::perform(
                        async move {
                            let store = Store::open(&path)?;
                            let a = store.get(&a2)?;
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
                    );
                }
                Task::none()
            }
            Msg::OpenExternal(assignment) => {
                if let Some(p) = &self.project {
                    let workdir = p.path.clone();
                    let exe = std::env::current_exe().unwrap_or_default();
                    let daemon_bin = exe.parent().map(|x| x.join("protoagentd"));
                    let _ = daemon_bin;
                    // внешний терминал: gnome-terminal/konsole/xterm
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
                            .arg(&assignment)
                            .arg("--workdir")
                            .arg(&workdir)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .is_ok()
                        {
                            self.error = format!("открыто во внешнем окне ({bin})");
                            return Task::none();
                        }
                    }
                    self.error = "терминальный эмулятор не найден".into();
                }
                Task::none()
            }
            Msg::StopAssignment(name) => {
                if let Some(p) = &self.project {
                    let path = p.path.clone();
                    let n = name.clone();
                    return Task::perform(
                        async move {
                            let store = Store::open(&path)?;
                            let a = store.get(&n)?;
                            let mut conn = Connection::connect()?;
                            conn.call_stop(&a.id)?;
                            Ok(())
                        },
                        |r: anyhow::Result<()>| match r {
                            Ok(()) => Msg::Noop,
                            Err(e) => Msg::TermStatus(e.to_string(), -1),
                        },
                    );
                }
                Task::none()
            }
            Msg::DeleteAssignment(name) => {
                if let Some(p) = &self.project {
                    let path = p.path.clone();
                    let n = name.clone();
                    return Task::perform(
                        async move {
                            let store = Store::open(&path)?;
                            let a = store.get(&n)?;
                            let mut conn = Connection::connect()?;
                            conn.delete(&a.id)?;
                            store.delete(&a.id)?;
                            Ok(())
                        },
                        |r: anyhow::Result<()>| match r {
                            Ok(()) => Msg::Noop,
                            Err(e) => Msg::TermStatus(e.to_string(), -1),
                        },
                    );
                }
                Task::none()
            }
            Msg::AssignmentStopped(_) | Msg::AssignmentDeleted(_) | Msg::AssignmentCreated(_) => {
                let path = self
                    .project
                    .as_ref()
                    .map(|p| p.path.clone())
                    .unwrap_or_default();
                Task::perform(async move { refresh_state(&path) }, |r| match r {
                    Ok(state) => Msg::ProjectOpened(state),
                    Err(_) => Msg::Noop,
                })
            }
            Msg::ShowCreateForm => {
                if let Some(p) = self.project.as_mut() {
                    p.creating = true;
                }
                Task::none()
            }
            Msg::NewName(v) => {
                if let Some(p) = self.project.as_mut() {
                    p.new_name = v;
                }
                Task::none()
            }
            Msg::ToggleAgent => {
                if let Some(p) = self.project.as_mut() {
                    p.new_agent = if p.new_agent == "claude" {
                        "opencode".into()
                    } else {
                        "claude".into()
                    };
                }
                Task::none()
            }
            Msg::CreateAssignment => {
                if let Some(p) = self.project.clone() {
                    let path = p.path;
                    let name = p.new_name;
                    let agent = p.new_agent;
                    return Task::perform(
                        async move {
                            let store = Store::open(&path)?;
                            let profiles = protoagent_core::profiles::load_all(Some(
                                &std::path::PathBuf::from(&path),
                            ))
                            .0;
                            let profile = protoagent_core::profiles::resolve(&profiles, &agent)?;
                            let marker = protoagent_core::detect::snapshot(&profile, &path);
                            let mut a = protoagent_core::store::Assignment {
                                id: protoagent_core::store::new_id(),
                                name: name.clone(),
                                agent: agent.clone(),
                                agent_session_id: String::new(),
                                workdir: store.workdir.to_string_lossy().to_string(),
                                status: "created".into(),
                                adhoc: true,
                                created_at: protoagent_protocol::now_rfc3339(),
                                updated_at: String::new(),
                                last_opened_at: String::new(),
                            };
                            store.save(&a)?;
                            let mut conn = Connection::connect()?;
                            conn.create(&a.id, &agent, &store.workdir.to_string_lossy())?;
                            if let Ok(sid) = protoagent_core::detect::discover(
                                &profile,
                                &path,
                                &marker,
                                std::time::Duration::from_secs(30),
                            ) {
                                a.agent_session_id = sid;
                            }
                            a.status = "running".into();
                            store.save(&a)?;
                            Ok((a.name,))
                        },
                        |r: Result<(String,), anyhow::Error>| match r {
                            Ok((n,)) => Msg::AssignmentCreated(Ok((n,))),
                            Err(e) => Msg::AssignmentCreated(Err(e.to_string())),
                        },
                    );
                }
                Task::none()
            }
            Msg::BackToProject => {
                self.term = None;
                if let Some(p) = &self.project {
                    let path = p.path.clone();
                    self.screen = Screen::Project(path.clone());
                    return Task::perform(async move { refresh_state(&path) }, |r| match r {
                        Ok(state) => Msg::ProjectOpened(state),
                        Err(_) => Msg::Noop,
                    });
                }
                Task::none()
            }
            Msg::GoHome => {
                self.term = None;
                self.screen = Screen::Home;
                self.project = None;
                let rec = recent_load();
                self.recents = rec.projects;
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
                    let (c, r) = (t.cols, t.rows);
                    term_cmd(&t.assignment, &TermCmd::Resize(c, r.saturating_sub(1)));
                    term_cmd(&t.assignment, &TermCmd::Resize(c, r));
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
                    t.shared.lock().unwrap().feed(
                        format!("\r\n\x1b[38;5;245m[protoagent] сессия: {status} (код {code})\x1b[0m\r\n").as_bytes(),
                    );
                }
                Task::none()
            }
            Msg::TermKey(bytes) => {
                if let Some(t) = self.term.as_mut() {
                    let _ = t.cmd_tx.send(TermCmd::Input(bytes));
                }
                Task::none()
            }
            Msg::OpenUrl(url) => {
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                Task::none()
            }
            Msg::WindowResized(w, h) => {
                self.width = w;
                self.height = h;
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
                        let a = t.assignment.clone();
                        return Task::perform(
                            async move {
                                let Ok(mut conn) = Connection::connect() else {
                                    return;
                                };
                                let Ok(mut stream) = conn.attach(&a) else {
                                    return;
                                };
                                let _ = stream.send_resize(cols, rows);
                            },
                            |_| Msg::Noop,
                        );
                    }
                }
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Msg> {
        match &self.screen {
            Screen::Home => self.view_home(),
            Screen::Project(path) => {
                if let Some(p) = &self.project {
                    self.view_project(p)
                } else {
                    container(text(format!("загрузка {path}…")))
                        .center_x(Length::Fill)
                        .into()
                }
            }
            Screen::Terminal { assignment, .. } => {
                if let Some(t) = &self.term {
                    self.view_terminal(t, assignment)
                } else {
                    container(text("…")).into()
                }
            }
        }
    }

    fn view_home(&self) -> Element<'_, Msg> {
        let mut col = column![row![
            text("Недавние проекты").size(20),
            button(text("+ Открыть проект…").size(14))
                .padding(10)
                .on_press(Msg::PickFolder),
        ]
        .spacing(14)
        .align_y(Alignment::Center),]
        .spacing(10);
        for e in &self.recents {
            col = col.push(
                button(
                    column![
                        text(e.name.clone()).size(15),
                        text(e.description.clone()).size(12),
                        text(e.path.clone())
                            .size(11)
                            .color(iced::Color::from_rgb8(0x7a, 0xa2, 0xf7)),
                    ]
                    .spacing(4),
                )
                .padding(8)
                .on_press(Msg::OpenProject(e.path.clone()))
                .width(Length::Fill),
            );
        }
        if self.recents.is_empty() {
            col = col.push(
                container(
                    column![
                        text("Пока нет проектов").size(16),
                        button(text("Открыть папку и создать проект").size(14))
                            .padding(12)
                            .on_press(Msg::PickFolder),
                    ]
                    .spacing(12)
                    .align_x(Alignment::Center),
                )
                .center_x(Length::Fill)
                .padding(30),
            );
        }
        if !self.error.is_empty() {
            col = col.push(
                text(format!("Ошибка: {}", self.error))
                    .size(12)
                    .color(iced::Color::from_rgb8(0xf7, 0x76, 0x8e)),
            );
        }
        scrollable(col.spacing(14)).into()
    }

    fn view_project(&self, p: &ProjectState) -> Element<'_, Msg> {
        let accent = iced::Color::from_rgb8(0x7a, 0xa2, 0xf7);
        let mut rows: Vec<Element<'_, Msg>> = Vec::new();
        for a in &p.assignments {
            let status = p
                .daemon_status
                .iter()
                .find(|i| i.name == a.id)
                .map(|i| i.status.clone())
                .unwrap_or_else(|| a.status.clone());
            rows.push(
                row![
                    text(match status.as_str() {
                        "running" => "● running",
                        "failed" => "● failed",
                        other => "○ other",
                    })
                    .color(match status.as_str() {
                        "running" => iced::Color::from_rgb8(0x9e, 0xce, 0x6a),
                        "failed" => iced::Color::from_rgb8(0xf7, 0x76, 0x8e),
                        _ => iced::Color::from_rgb8(0x7c, 0x7f, 0x9e),
                    }),
                    text(a.name.clone()),
                    text(a.agent.clone()).color(iced::Color::from_rgb8(0x7c, 0x7f, 0x9e)),
                    button(text("терминал")).on_press(Msg::OpenTerminal(a.name.clone())),
                    button(text("⧉")).on_press(Msg::OpenExternal(a.name.clone())),
                    button(text("стоп")).on_press(Msg::StopAssignment(a.name.clone())),
                    button(text("✕")).on_press(Msg::DeleteAssignment(a.name.clone())),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .into(),
            );
        }
        let table: Element<'_, Msg> = if p.assignments.is_empty() {
            container(text("нет заданий — создайте первое"))
                .center_x(Length::Fill)
                .into()
        } else {
            Column::with_children(rows).spacing(4).into()
        };

        // артефакты (ссылки/PR из вывода агентов)
        let mut art_col = column![text("Артефакты").size(16)].spacing(6);
        let art_count = p.artifacts.len();
        for a in p.artifacts.iter().take(20) {
            art_col = art_col.push(
                row![
                    text(match a.kind.as_str() {
                        "pr" => "[PR]",
                        "issue" => "[issue]",
                        "todo" => "[todo]",
                        _ => "[link]",
                    })
                    .color(accent),
                    text(a.text.clone()).size(12),
                    button(text("↗")).on_press(Msg::OpenUrl(a.url.clone())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        let artifacts_panel: Element<'_, Msg> = if art_count > 0 {
            container(scrollable(art_col).height(Length::Fixed(160.0)))
                .width(Length::Fill)
                .into()
        } else {
            column![].into()
        };

        // колонка «пик памяти» — бейджи из stats
        let peak_col: Element<'_, Msg> = if p.peaks.is_empty() {
            column![].into()
        } else {
            let mut pc = column![text("Память (пик)").size(14)].spacing(4);
            let mut ids: Vec<&String> = p.peaks.keys().collect();
            ids.sort();
            for id in ids {
                let kb = p.peaks[id];
                let mb = kb / 1024;
                if let Some(a) = p.assignments.iter().find(|x| &x.id == id) {
                    pc = pc.push(
                        text(format!("{} · {} МБ", a.name, mb))
                            .size(12)
                            .color(iced::Color::from_rgb8(0x7c, 0x7f, 0x9e)),
                    );
                }
            }
            pc.into()
        };

        container(
            column![
                row![
                    button(text("← проекты")).on_press(Msg::GoHome),
                    text(p.info.name.clone()).size(20),
                    text(p.info.description.clone())
                        .size(13)
                        .color(iced::Color::from_rgb8(0x7c, 0x7f, 0x9e)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                row![button(text("+ Новое задание")).on_press(Msg::ShowCreateForm),],
                if p.creating {
                    column![
                        text_input("имя задания", &p.new_name)
                            .on_input(Msg::NewName)
                            .on_submit(Msg::CreateAssignment)
                            .width(300),
                        row![
                            button(text(format!("агент: {}", p.new_agent)))
                                .on_press(Msg::ToggleAgent),
                            button(text("создать и открыть")).on_press(Msg::CreateAssignment),
                        ]
                        .spacing(8),
                    ]
                    .spacing(8)
                } else {
                    column![].spacing(0)
                },
                table,
                artifacts_panel,
                peak_col,
            ]
            .spacing(14),
        )
        .padding(18)
        .into()
    }

    fn view_terminal(&self, t: &TermScreen, assignment: &str) -> Element<'_, Msg> {
        let shared = Arc::clone(&t.shared);
        column![
            row![
                button(text("← Назад к проекту")).on_press(Msg::BackToProject),
                text(assignment.to_string()).size(15),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            container(
                iced::Element::new(iced::widget::canvas(
                    protoagent_ui_lib::termw::TerminalWidget::new(shared),
                ))
                .map(|m| match m {
                    protoagent_ui_lib::termw::TermWidgetMsg::Scroll(n) => {
                        Msg::TermScrollDelta(n)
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

// ——— helpers, блокирующие фазы ———

fn open_project(path: &str) -> anyhow::Result<ProjectState> {
    // авто-инициализация: папки без .protoagent становятся проектами
    if !protoagent_core::store::project_exists(path) {
        let base = std::path::Path::new(path)
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        protoagent_core::store::project_init(path, &base, "")?;
    }
    let abs = protoagent_core::store::validate_workdir(path)?;
    let info = protoagent_core::store::project_load(&abs.to_string_lossy())?;
    protoagent_core::store::recent_add(&abs.to_string_lossy(), &info)?;
    let store = Store::open(&abs.to_string_lossy())?;
    let assignments = store.list()?;
    let mut conn = Connection::connect()?;
    let statuses = conn.list()?;
    let (artifacts, peaks) = collect_extras(&store, &assignments);
    Ok(ProjectState {
        path: abs.to_string_lossy().to_string(),
        info,
        assignments,
        daemon_status: statuses,
        artifacts,
        peaks,
        new_name: String::new(),
        new_agent: "claude".into(),
        creating: false,
    })
}

fn collect_extras(
    store: &Store,
    assignments: &[protoagent_core::store::Assignment],
) -> (Vec<UiArtifact>, std::collections::HashMap<String, u64>) {
    let mut artifacts: Vec<UiArtifact> = Vec::new();
    let mut peaks: std::collections::HashMap<String, u64> = Default::default();
    for a in assignments {
        let base = store.workdir.join(".protoagent").join("assignments");
        for art in protoagent_core::extract::Extractor::load_artifacts(
            base.join(format!("{}.extracted.json", a.id)),
        ) {
            artifacts.push(UiArtifact {
                assign: a.name.clone(),
                kind: art.kind,
                text: art.text,
                url: art.url,
            });
        }
        let spath = base.join(format!("{}.stats.json", a.id));
        if let Ok(data) = std::fs::read_to_string(&spath) {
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
        new_name: String::new(),
        new_agent: "claude".into(),
        creating: false,
    })
}

fn init_project(path: &str) -> anyhow::Result<(String, protoagent_core::store::ProjectInfo)> {
    let info = protoagent_core::store::project_init(path, "", "")?;
    Ok((path.into(), info))
}

async fn pick_folder() -> Result<String, String> {
    let out = tokio::task::spawn_blocking(|| {
        std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title",
                "Выберите папку проекта",
            ])
            .output()
    })
    .await
    .map_err(|e| e.to_string())?;
    match out {
        Ok(o) if o.status.success() => {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if p.is_empty() {
                Err("папка не выбрана".into())
            } else {
                Ok(p)
            }
        }
        Ok(_) => Err("отменено".into()),
        Err(e) => Err(e.to_string()),
    }
}

use std::convert::TryFrom as _;

fn key_to_input(
    key: &iced::keyboard::Key,
    modifiers: iced::keyboard::Modifiers,
) -> Option<Vec<u8>> {
    use iced::keyboard::key::Named;
    use iced::keyboard::Key;
    match key {
        Key::Character(ref c) => {
            let s = c.to_string();
            if modifiers.contains(iced::keyboard::Modifiers::CTRL) {
                let ch = s.chars().next().unwrap_or(' ');
                let b = (ch.to_ascii_uppercase() as u8) & 0x1f;
                Some(vec![b])
            } else {
                Some(s.into_bytes())
            }
        }
        Key::Named(n) => match n {
            Named::Enter => Some(b"\r".to_vec()),
            Named::Backspace => Some(b"\x7f".to_vec()),
            Named::Tab => Some(b"\t".to_vec()),
            Named::Escape => Some(b"\x1b".to_vec()),
            Named::ArrowUp => Some(b"\x1b[A".to_vec()),
            Named::ArrowDown => Some(b"\x1b[B".to_vec()),
            Named::ArrowRight => Some(b"\x1b[C".to_vec()),
            Named::ArrowLeft => Some(b"\x1b[D".to_vec()),
            Named::Home => Some(b"\x1b[H".to_vec()),
            Named::End => Some(b"\x1b[F".to_vec()),
            Named::PageUp => Some(b"\x1b[5~".to_vec()),
            Named::PageDown => Some(b"\x1b[6~".to_vec()),
            _ => None,
        },
        _ => None,
    }
}
