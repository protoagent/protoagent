use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use protoagent_core::profiles;
use protoagent_core::store::{project_exists, project_init, Assignment, Store};
use protoagent_protocol::client::{sock_path, Connection};

#[derive(Parser)]
#[command(
    name = "protoagent",
    version,
    about = "менеджер сессий агентной разработки"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// инициализировать проект в текущей папке
    Init {
        #[arg(short = 'n', long)]
        name: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// создать задание и запустить агента
    New {
        #[arg(short = 'a', long, default_value = "claude")]
        agent: String,
        #[arg(short = 'n', long)]
        name: Option<String>,
        #[arg(short = 'd', long)]
        dir: Option<String>,
        #[arg(long)]
        no_attach: bool,
    },
    /// открыть задание (ensure + attach)
    Open {
        name: String,
        #[arg(long)]
        no_attach: bool,
    },
    /// подключиться к живому выводу сессии (raw-режим)
    Attach {
        name: String,
        #[arg(long)]
        workdir: Option<String>,
    },
    /// список заданий
    Ls {
        #[arg(short = 'a', long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// удалить задание
    Rm { name: String },
    /// привязать agent session id вручную
    SetId { name: String, session_id: String },
    /// напечатать agent session id
    Id { name: String },
    /// поток вывода сессии (без raw-режима)
    Log { name: String },
    /// послать сигнал группе процессов сессии
    Signal {
        name: String,
        #[arg(default_value_t = 15)]
        sig: i32,
    },
    /// сверка глобального индекса
    Sync,
    /// запустить демон
    Daemon {
        /// перезапустить работающий демон (сессии поднимутся через resume)
        #[arg(long)]
        restart: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn new_short() -> String {
    protoagent_core::store::new_id()
        .get(..4)
        .unwrap()
        .to_string()
}

fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".into())
}

fn store_here() -> Result<Store> {
    Store::open(&cwd())
}

fn connect_with_daemon_autostart() -> Result<Connection> {
    let mut conn = protoagent_protocol::client::connect_or_spawn()?;
    if protoagent_protocol::client::daemon_stale() {
        // рестарт прерывает агентов на полуслове — молча только когда никто не работает
        if conn.list()?.iter().any(|i| i.status == "running") {
            eprintln!(
                "[protoagent] демон запущен со старого бинаря; `protoagent daemon --restart` \
                 обновит его (сессии поднимутся через resume)"
            );
        } else {
            conn = protoagent_protocol::client::restart_daemon()?;
        }
    }
    Ok(conn)
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Cmd::Init { name, description } => {
            let wd = cwd();
            let info = project_init(
                &wd,
                name.as_deref().unwrap_or(""),
                description.as_deref().unwrap_or(""),
            )?;
            println!("initialized protoagent project \"{}\" in {wd}", info.name);
            Ok(())
        }
        Cmd::New {
            agent,
            name,
            dir,
            no_attach,
        } => {
            let workdir = dir.unwrap_or_else(cwd);
            if !project_exists(&workdir) {
                bail!("no .protoagent in {workdir} — run `protoagent init` first");
            }
            let store = Store::open(&workdir)?;
            let short = new_short();
            let name = name.unwrap_or_else(|| format!("{agent}-{short}"));
            if store.name_taken(&name) {
                bail!("assignment \"{name}\" already exists");
            }
            let profiles = profiles::load_all(Some(&std::path::PathBuf::from(&workdir))).0;
            profiles::resolve(&profiles, &agent)?; // неизвестный агент — ошибка до записи

            let mut a = Assignment {
                id: protoagent_core::store::new_id(),
                name: name.clone(),
                agent: agent.clone(),
                agent_session_id: String::new(),
                workdir: store.workdir.to_string_lossy().to_string(),
                status: "created".into(),
                adhoc: false,
                created_at: protoagent_protocol::now_rfc3339(),
                updated_at: String::new(),
                last_opened_at: String::new(),
                // как в UI по умолчанию: claude без запросов разрешений
                args: if agent.starts_with("claude") {
                    vec!["--dangerously-skip-permissions".into()]
                } else {
                    Vec::new()
                },
                prompt: String::new(),
            };
            store.save(&a)?;

            let mut conn = connect_with_daemon_autostart()?;
            // профиль с {session_id} в launch (claude) — id назначает демон
            let info = conn.ensure(&a.id, &agent, &store.workdir.to_string_lossy(), None)?;
            a.agent_session_id = info.agent_session_id;

            // без назначенного id его найдёт демон (discovery в фоне)
            a.status = "running".into();
            store.save(&a)?;
            println!("launched {agent} session \"{name}\" ({})", a.id);

            if !no_attach {
                run_attach(&a.id)?;
            }
            Ok(())
        }
        Cmd::Open { name, no_attach } => {
            let store = store_here()?;
            let a = store.get(&name)?;
            let mut conn = connect_with_daemon_autostart()?;
            let mut a = a;
            let info = conn.ensure(
                &a.id,
                &a.agent,
                &a.workdir,
                Some(a.agent_session_id.clone()),
            )?;
            if a.agent_session_id.is_empty() {
                a.agent_session_id = info.agent_session_id;
            }
            a.last_opened_at = protoagent_protocol::now_rfc3339();
            a.status = "running".into();
            store.save(&a)?;
            if !no_attach {
                run_attach(&a.id)?;
            }
            Ok(())
        }
        Cmd::Attach { name, workdir } => {
            let wd = workdir.unwrap_or_else(cwd);
            let store = Store::open(&wd)?;
            let a = store.get(&name)?;
            connect_with_daemon_autostart()?.ensure(
                &a.id,
                &a.agent,
                &a.workdir,
                Some(a.agent_session_id.clone()),
            )?;
            run_attach(&a.id)
        }
        Cmd::Ls { all, json } => {
            if all {
                let rec = protoagent_core::store::recent_load();
                if json {
                    println!("{}", serde_json::to_string_pretty(&rec.projects)?);
                    return Ok(());
                }
                let hdr = ("NAME", "AGENT", "STATUS", "FOLDER");
                println!("{:<16} {:<9} {:<10} {}", hdr.0, hdr.1, hdr.2, hdr.3);
                for e in &rec.projects {
                    println!("{:<16} {:<9} {:<10} {}", e.name, "-", "-", e.path);
                }
                return Ok(());
            }
            let store = store_here()?;
            let assignments = store.list()?;
            let mut conn = connect_with_daemon_autostart()?;
            let infos = conn.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&assignments)?);
                return Ok(());
            }
            let hdr = ("NAME", "AGENT", "STATUS", "SESSION ID", "UPDATED");
            println!(
                "{:<16} {:<9} {:<10} {:<18} {}",
                hdr.0, hdr.1, hdr.2, hdr.3, hdr.4
            );
            for a in &assignments {
                let status = a.effective_status(&infos);
                let sid = if a.agent_session_id.len() > 16 {
                    format!("{}…", &a.agent_session_id[..16])
                } else if a.agent_session_id.is_empty() {
                    "-".into()
                } else {
                    a.agent_session_id.clone()
                };
                println!(
                    "{:<16} {:<9} {:<10} {:<18} {}",
                    a.name, a.agent, status, sid, a.updated_at
                );
            }
            Ok(())
        }
        Cmd::Rm { name } => {
            let store = store_here()?;
            let a = store.get(&name)?;
            let mut conn = connect_with_daemon_autostart()?;
            let _ = conn.delete(&a.id);
            store.delete(&a.id)?;
            println!("deleted {}", a.name);
            Ok(())
        }
        Cmd::SetId { name, session_id } => {
            let store = store_here()?;
            let mut a = store.get(&name)?;
            a.agent_session_id = session_id;
            store.save(&a)?;
            println!("linked {} -> {}", a.name, a.agent_session_id);
            Ok(())
        }
        Cmd::Id { name } => {
            let store = store_here()?;
            let a = store.get(&name)?;
            println!("{}", a.agent_session_id);
            Ok(())
        }
        Cmd::Log { name } => {
            let store = store_here()?;
            let a = store.get(&name)?;
            let mut conn = connect_with_daemon_autostart()?;
            let mut stream = conn.attach(&a.id)?;
            let mut stdout = std::io::stdout();
            loop {
                if stream.pump(&mut stdout)?.is_some() {
                    break; // сессия завершилась
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            Ok(())
        }
        Cmd::Signal { name, sig } => {
            let store = store_here()?;
            let a = store.get(&name)?;
            let mut conn = connect_with_daemon_autostart()?;
            conn.signal(&a.id, sig)?;
            println!("signal {sig} → {name}");
            Ok(())
        }
        Cmd::Sync => {
            let (kept, dropped) = protoagent_core::store::index_reconcile()?;
            println!("index: {kept} kept, {dropped} dropped");
            Ok(())
        }
        Cmd::Daemon { restart: true } => {
            protoagent_protocol::client::restart_daemon()?;
            println!("daemon restarted; running sessions resume");
            Ok(())
        }
        Cmd::Daemon { restart: false } => {
            // демон — отдельный бинарь protoagentd (рядом с cli)
            let exe = std::env::current_exe()?;
            let daemon_bin = exe
                .parent()
                .map(|p| p.join("protoagentd"))
                .ok_or_else(|| anyhow::anyhow!("protoagentd not found"))?;
            std::process::Command::new(daemon_bin).status()?;
            Ok(())
        }
    }
}

fn run_attach(assignment_id: &str) -> Result<()> {
    use crossterm::event::{Event as CtEvent, KeyCode, KeyEventKind, KeyModifiers};

    let mut stream = connect_with_daemon_autostart()?.attach(assignment_id)?;

    crossterm::terminal::enable_raw_mode()?;
    let size = crossterm::terminal::size().unwrap_or((80, 24));
    let _ = stream.send_resize(size.0, size.1);

    let (tx, rx) = std::sync::mpsc::channel::<AttachInput>();
    std::thread::spawn(move || loop {
        match crossterm::event::read() {
            Ok(CtEvent::Key(k)) if k.kind == KeyEventKind::Press => {
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && k.modifiers.contains(KeyModifiers::SHIFT)
                {
                    continue; // оставляем копирование приложению? v1: пропускаем
                }
                let msg: Option<AttachInput> = match k.code {
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        Some(AttachInput::Data(vec![0x03]))
                    }
                    KeyCode::Char(']') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        None // detach сигнал
                    }
                    KeyCode::Char(c) => {
                        if k.modifiers.contains(KeyModifiers::CONTROL) {
                            let b = (c.to_ascii_uppercase() as u8) & 0x1f;
                            Some(AttachInput::Data(vec![b]))
                        } else {
                            let mut buf = [0u8; 4];
                            Some(AttachInput::Data(
                                c.encode_utf8(&mut buf).as_bytes().to_vec(),
                            ))
                        }
                    }
                    KeyCode::Enter => Some(AttachInput::Data(b"\r".to_vec())),
                    KeyCode::Backspace => Some(AttachInput::Data(b"\x7f".to_vec())),
                    KeyCode::Tab => Some(AttachInput::Data(b"\t".to_vec())),
                    KeyCode::Esc => Some(AttachInput::Data(b"\x1b".to_vec())),
                    KeyCode::Up => Some(AttachInput::Data(b"\x1b[A".to_vec())),
                    KeyCode::Down => Some(AttachInput::Data(b"\x1b[B".to_vec())),
                    KeyCode::Right => Some(AttachInput::Data(b"\x1b[C".to_vec())),
                    KeyCode::Left => Some(AttachInput::Data(b"\x1b[D".to_vec())),
                    KeyCode::Home => Some(AttachInput::Data(b"\x1b[H".to_vec())),
                    KeyCode::End => Some(AttachInput::Data(b"\x1b[F".to_vec())),
                    _ => None,
                };
                match msg {
                    Some(AttachInput::Data(d)) => {
                        if tx.send(AttachInput::Data(d)).is_err() {
                            return;
                        }
                    }
                    Some(AttachInput::Resize(c, r)) => {
                        if tx.send(AttachInput::Resize(c, r)).is_err() {
                            return;
                        }
                    }
                    None => return, // Ctrl-] — detach
                }
            }
            Ok(CtEvent::Resize(c, r)) => {
                let _ = tx.send(AttachInput::Resize(c, r));
            }
            _ => {}
        }
    });

    let result = attach_loop(assignment_id, stream, &rx);

    crossterm::terminal::disable_raw_mode()?;
    println!("\r\n[protoagent] detached — сессия продолжает работать в фоне");
    result
}

enum AttachInput {
    Data(Vec<u8>),
    Resize(u16, u16),
}

fn attach_loop(
    assignment_id: &str,
    mut stream: protoagent_protocol::client::AttachStream,
    rx: &std::sync::mpsc::Receiver<AttachInput>,
) -> Result<()> {
    use protoagent_protocol::client::AttachEvent;
    let mut stdout = std::io::stdout();
    loop {
        loop {
            match rx.try_recv() {
                Ok(AttachInput::Data(d)) => {
                    let _ = stream.send_input(&d);
                }
                Ok(AttachInput::Resize(c, r)) => {
                    let _ = stream.send_resize(c, r);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // поток ввода завершился — это Ctrl-]
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        match stream.pump(&mut stdout) {
            Ok(Some(AttachEvent::Status { status, exit_code })) => {
                println!("\r\n[protoagent] сессия: {status} (код {exit_code})");
                return Ok(());
            }
            // курсор протух — дальше полный хвост: чистим экран
            Ok(Some(AttachEvent::Gap { .. })) => {
                let _ = std::io::Write::write_all(&mut stdout, b"\x1b[2J\x1b[H");
            }
            Ok(_) => {}
            // разрыв (отстали от потока / рестарт демона) — реконнект с cursor
            Err(_) => match reattach(assignment_id, stream.cursor, rx) {
                Some(s) => stream = s,
                None => return Ok(()),
            },
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

/// Переподключение с того же места; None — Ctrl-] во время ожидания.
fn reattach(
    assignment_id: &str,
    cursor: u64,
    rx: &std::sync::mpsc::Receiver<AttachInput>,
) -> Option<protoagent_protocol::client::AttachStream> {
    print!("\r\n[protoagent] соединение потеряно — переподключаюсь…\r\n");
    loop {
        let attached =
            connect_with_daemon_autostart().and_then(|mut c| c.attach_at(assignment_id, cursor));
        if let Ok(mut stream) = attached {
            stream.cursor = cursor;
            if let Ok((c, r)) = crossterm::terminal::size() {
                let _ = stream.send_resize(c, r);
            }
            return Some(stream);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Err(std::sync::mpsc::TryRecvError::Disconnected) = rx.try_recv() {
            return None;
        }
    }
}

// sock_path используется автостартом (диагностика)
#[allow(dead_code)]
fn sock_path_debug() -> std::path::PathBuf {
    sock_path()
}
