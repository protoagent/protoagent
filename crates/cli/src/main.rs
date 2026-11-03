use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use protoagent_core::store::{project_exists, project_init, Store};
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
        /// run the agent in a new git worktree on branch pa/<name>
        #[arg(long)]
        worktree: bool,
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
    /// report from an agent hook that its session waits for the user (or no longer does);
    /// the session comes from PROTOAGENT_SESSION, a Claude hook's JSON from stdin.
    /// Always exits 0: a hook must never break the agent.
    Notify {
        #[arg(long, default_value = "wait", value_parser = ["wait", "stop", "clear"])]
        kind: String,
        message: Option<String>,
    },
    /// запустить демон
    Daemon {
        /// перезапустить работающий демон (сессии поднимутся через resume)
        #[arg(long)]
        restart: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    if let Cmd::Notify { kind, message } = cli.command {
        // the daemon may be gone or stuck: give up after 1 s either way
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(notify(&kind, message)));
        if let Ok(Err(e)) = rx.recv_timeout(std::time::Duration::from_secs(1)) {
            eprintln!("protoagent notify: {e:#}");
        }
        std::process::exit(0);
    }
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn notify(kind: &str, message: Option<String>) -> Result<()> {
    use std::io::{IsTerminal, Read};
    let Ok(name) = std::env::var("PROTOAGENT_SESSION") else {
        return Ok(()); // not started by protoagent
    };
    let message = match message {
        Some(m) => m,
        None if !std::io::stdin().is_terminal() => {
            let mut raw = String::new();
            std::io::stdin().read_to_string(&mut raw)?;
            hook_message(&raw)
        }
        None => String::new(),
    };
    let kind = serde_json::from_value(serde_json::json!(kind))?;
    // an old daemon rejects the request: nothing to do about it
    Connection::connect()?.call(&protoagent_protocol::Request::Notify {
        name,
        kind,
        message,
    })?;
    Ok(())
}

/// The text of a Claude hook's JSON: `message` (Notification) or the reply that ended the
/// turn (Stop).
fn hook_message(raw: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
    v["message"]
        .as_str()
        .or(v["last_assistant_message"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn new_short() -> String {
    let mut id = protoagent_core::store::new_id();
    id.truncate(4);
    id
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
    use protoagent_core::daemon::{connect_fresh, DaemonBuild};
    let (conn, build) = connect_fresh()?;
    if build == DaemonBuild::Stale {
        eprintln!(
            "[protoagent] демон запущен со старого бинаря; `protoagent daemon --restart` \
             обновит его (сессии поднимутся через resume)"
        );
    }
    Ok(conn)
}

fn abs_path(dir: &str) -> Result<String> {
    Ok(std::fs::canonicalize(dir)?.to_string_lossy().to_string())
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
            protoagent_core::store::recent_add(&abs_path(&wd)?, &info)?;
            Ok(())
        }
        Cmd::New {
            agent,
            name,
            dir,
            no_attach,
            worktree,
        } => {
            let workdir = dir.unwrap_or_else(cwd);
            if !project_exists(&workdir) {
                bail!("no .protoagent in {workdir} — run `protoagent init` first");
            }
            // the daemon has its own cwd: send an absolute path
            let workdir = abs_path(&workdir)?;
            let short = new_short();
            let name = name.unwrap_or_else(|| format!("{agent}-{short}"));
            let spec = protoagent_protocol::NewAssignment {
                name,
                agent: agent.clone(),
                // как в UI по умолчанию: claude без запросов разрешений
                args: if agent.starts_with("claude") {
                    vec![protoagent_core::daemon::SKIP_PERMISSIONS.into()]
                } else {
                    Vec::new()
                },
                worktree,
                ..Default::default()
            };
            let mut conn = connect_with_daemon_autostart()?;
            // без назначенного id его найдёт демон (discovery в фоне)
            let a = protoagent_core::daemon::new_assignment(&mut conn, &workdir, spec, true, None)?;
            println!("launched {agent} session \"{}\" ({})", a.name, a.id);
            let info = protoagent_core::store::project_load(&workdir)?;
            protoagent_core::store::recent_add(&workdir, &info)?;
            if !a.worktree.is_empty() {
                println!("worktree {} on branch {}", a.worktree, a.branch);
            }

            if !no_attach {
                run_attach(&a.id)?;
            }
            Ok(())
        }
        Cmd::Open { name, no_attach } => {
            let mut conn = connect_with_daemon_autostart()?;
            let a = protoagent_core::daemon::open_assignment(&mut conn, &cwd(), &name)?;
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
                // the recents as the daemon reads them, in the old `recent.json` shape
                let rec: Vec<protoagent_core::store::RecentEntry> =
                    protoagent_core::daemon::projects(&mut connect_with_daemon_autostart()?)?
                        .into_iter()
                        .filter(|p| !p.general)
                        .map(|p| protoagent_core::store::RecentEntry {
                            path: p.path,
                            name: p.name,
                            description: p.description,
                            last_opened: p.last_opened,
                        })
                        .collect();
                if json {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                    return Ok(());
                }
                let hdr = ("NAME", "AGENT", "STATUS", "FOLDER");
                println!("{:<16} {:<9} {:<10} {}", hdr.0, hdr.1, hdr.2, hdr.3);
                for e in &rec {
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
            let mut conn = connect_with_daemon_autostart()?;
            let a = protoagent_core::daemon::delete_assignment(&mut conn, &cwd(), &name)?;
            println!("deleted {}", a.name);
            if !a.worktree.is_empty() {
                println!(
                    "worktree kept (uncommitted or unmerged work): {} on branch {}",
                    a.worktree, a.branch
                );
            }
            Ok(())
        }
        Cmd::SetId { name, session_id } => {
            let patch = protoagent_protocol::AssignmentPatch {
                agent_session_id: Some(session_id),
                ..Default::default()
            };
            let mut conn = connect_with_daemon_autostart()?;
            let a = protoagent_core::daemon::update_assignment(&mut conn, &cwd(), &name, patch)?;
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
        Cmd::Notify { .. } => Ok(()), // handled in main: it always exits 0
        Cmd::Daemon { restart: true } => {
            protoagent_protocol::client::restart_daemon()?;
            println!("daemon restarted; running sessions resume");
            Ok(())
        }
        Cmd::Daemon { restart: false } => {
            // демон — отдельный бинарь protoagentd (рядом с cli)
            let daemon_bin = protoagent_protocol::client::sibling_bin("protoagentd")?;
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
