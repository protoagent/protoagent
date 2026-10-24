use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use protoagent_core::store::{project_exists, project_init, Assignment, Store};
use protoagent_core::{detect, profiles};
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
    Daemon,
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
    if Connection::available() {
        return Connection::connect();
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(protoagent_core::paths::home())?;
    let daemon_bin = exe
        .parent()
        .map(|p| p.join("protoagentd"))
        .ok_or_else(|| anyhow::anyhow!("protoagentd not found next to cli"))?;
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
    bail!("daemon did not start")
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
            let profile = profiles::resolve(&profiles, &agent)?;
            let marker = detect::snapshot(&profile, &workdir);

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
            };
            store.save(&a)?;

            let mut conn = connect_with_daemon_autostart()?;
            conn.create(&a.id, &agent, &store.workdir.to_string_lossy())?;

            a.status = "running".into();
            if let Ok(sid) = detect::discover(
                &profile,
                &workdir,
                &marker,
                std::time::Duration::from_secs(30),
            ) {
                a.agent_session_id = sid;
            }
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
            conn.ensure(
                &a.id,
                &a.agent,
                &a.workdir,
                Some(a.agent_session_id.clone()),
            )?;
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
            connect_with_daemon_autostart()?;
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
                let status = infos
                    .iter()
                    .find(|i| i.name == a.id)
                    .map(|i| i.status.clone())
                    .unwrap_or_else(|| a.status.clone());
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
        Cmd::Daemon => {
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

    let mut conn = connect_with_daemon_autostart()?;
    let mut stream = conn.attach(assignment_id)?;

    crossterm::terminal::enable_raw_mode()?;
    let _size = crossterm::terminal::size().unwrap_or((80, 24));
    let _ = stream.send_resize(_size.0, _size.1);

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

    let result = attach_loop(&mut stream, &rx);

    crossterm::terminal::disable_raw_mode()?;
    println!("\r\n[protoagent] detached — сессия продолжает работать в фоне");
    result
}

enum AttachInput {
    Data(Vec<u8>),
    Resize(u16, u16),
}

fn attach_loop(
    stream: &mut protoagent_protocol::client::AttachStream,
    rx: &std::sync::mpsc::Receiver<AttachInput>,
) -> Result<()> {
    loop {
        while let Ok(input) = rx.try_recv() {
            match input {
                AttachInput::Data(d) => stream.send_input(&d)?,
                AttachInput::Resize(c, r) => stream.send_resize(c, r)?,
            }
        }
        let mut stdout = std::io::stdout();
        match stream.pump(&mut stdout)? {
            Some(protoagent_protocol::client::AttachEvent::Status { status, exit_code }) => {
                println!("\r\n[protoagent] сессия: {status} (код {exit_code})");
                return Ok(());
            }
            Some(protoagent_protocol::client::AttachEvent::TailEnd) => {}
            None => {}
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

// sock_path используется автостартом (диагностика)
#[allow(dead_code)]
fn sock_path_debug() -> std::path::PathBuf {
    sock_path()
}
