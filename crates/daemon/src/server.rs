use crate::hub::HubEvent;
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::github;
use protoagent_protocol::{
    read_frame, read_json, write_frame, write_json, AttachEvent, Hello, HelloAck, Request,
    Response, SessionInfo, WireRequest, PROTO_VERSION,
};
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Эксклюзивная блокировка «я — демон этого дома» на всё время жизни процесса.
/// Проверки сокета мало: при рестарте окно и CLI могут поднять демон
/// одновременно — оба не видят сокета, второй отбирает его у первого, и первый
/// остаётся сиротой со своими копиями агентов. flock снимается ядром и при падении.
pub fn acquire_lock(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if f.try_lock().is_err() {
        anyhow::bail!("another daemon holds {}", path.display());
    }
    Ok(f)
}

pub fn run() -> anyhow::Result<()> {
    // private home (logs, socket) before anything is created in it
    // the env is read once here; everything below gets this home explicitly
    let home = protoagent_core::paths::home();
    protoagent_core::paths::ensure_home(&home)?;
    // до любых действий с сокетом и sessions.json
    let _lock = acquire_lock(&home.join("daemon.lock"))?;
    let sock = protoagent_core::paths::daemon_sock(&home);
    // живой демон уже слушает — не отбираем у него сокет (его сессии стали бы
    // недоступны); мёртвый сокет-файл — убираем
    if UnixStream::connect(&sock).is_ok() {
        anyhow::bail!("daemon already running on {}", sock.display());
    }
    let _ = std::fs::remove_file(&sock);
    let daemon_pid = std::process::id() as i32;
    // orphaned agent processes are re-parented to the daemon, so the reaper collects them
    protoagent_sys::become_subreaper()?;
    let manager = Arc::new(Manager::new(home.clone(), daemon_pid));
    // drop index entries whose project folders are gone, pick up new ones
    if let Err(e) = protoagent_core::store::index_reconcile(&home) {
        eprintln!("index reconcile: {e}");
    }
    // миграция логов старого именования (.log.0 → .log)
    if let Ok(entries) = std::fs::read_dir(&manager.reg.logs_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(base) = name.strip_suffix(".log.0") {
                let target = manager.reg.logs_dir.join(format!("{base}.log"));
                if !target.exists() {
                    let _ = std::fs::rename(e.path(), target);
                }
            }
        }
    }
    let was_running = manager.load_persisted();
    manager.start_background_tasks();
    let listener = UnixListener::bind(&sock)?;
    {
        // после bind: клиенты уже могут подключаться, ensure сериализован
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || manager.resume_on_start(&was_running));
    }
    eprintln!(
        "protoagentd {} listening on {}",
        env!("CARGO_PKG_VERSION"),
        sock.display()
    );
    let _ = protoagent_protocol::client::write_daemon_pid(daemon_pid);
    {
        let manager = Arc::clone(&manager);
        let sock = sock.clone();
        std::thread::spawn(move || {
            let mut signals = signal_hook::iterator::Signals::new([
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGINT,
            ])
            .expect("signals");
            if let Some(sig) = signals.forever().next() {
                eprintln!("protoagentd: signal {sig}, stopping sessions");
                // снимок с running → следующий старт поднимет их (resume-on-start)
                manager.reg.persist_now();
                manager.shutdown.store(true, Ordering::SeqCst);
                std::thread::scope(|scope| {
                    for info in manager.list() {
                        if info.status == Status::Running {
                            let m = &manager;
                            scope.spawn(move || m.stop(&info.name));
                        }
                    }
                });
                let _ = std::fs::remove_file(&sock);
                std::process::exit(0);
            }
        });
    }
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let manager = Arc::clone(&manager);
                std::thread::Builder::new()
                    .name("conn".into())
                    .spawn(move || serve(manager, s))
                    .ok();
            }
            Err(e) => eprintln!("accept: {e}"),
        }
    }
    Ok(())
}

pub fn serve(manager: Arc<Manager>, stream: UnixStream) {
    let mut w = stream.try_clone().expect("try_clone");
    let mut r = stream;

    // handshake
    let hello: Hello = match read_json(&mut r) {
        Ok(h) => h,
        Err(_) => return,
    };
    if hello.proto != PROTO_VERSION {
        let _ = write_json(
            &mut w,
            &HelloAck {
                proto: PROTO_VERSION,
                server: format!("incompatible (want {PROTO_VERSION})"),
            },
        );
        return;
    }
    if write_json(
        &mut w,
        &HelloAck {
            proto: PROTO_VERSION,
            server: format!("protoagentd/{}", env!("CARGO_PKG_VERSION")),
        },
    )
    .is_err()
    {
        return;
    }

    // запросы
    loop {
        let (binary, payload) = match read_frame(&mut r) {
            Ok(x) => x,
            Err(_) => return, // клиент отключился
        };
        if binary {
            return; // бинарные фреймы только от attach-клиентов на attach-коннекте
        }
        let wire: WireRequest = match serde_json::from_slice(&payload) {
            Ok(x) => x,
            Err(e) => {
                let _ = write_json(&mut w, &err(0, &e.to_string()));
                continue;
            }
        };
        let req_id = wire.id;
        let req = wire.action;

        if let Request::Attach { name, after_off } = &req {
            let resp = match manager.reg.get(name) {
                Ok(_) => Response {
                    ok: true,
                    ..Default::default()
                },
                Err(e) => error_response(&e),
            };
            let ok = resp.ok;
            if write_json(&mut w, &resp).is_err() {
                return;
            }
            if !ok {
                continue;
            }
            // attach-коннект становится выделенным
            attach_stream(&manager, &mut r, &mut w, name, *after_off);
            return;
        }

        if let Request::Watch = req {
            let resp = Response {
                ok: true,
                id: req_id,
                ..Default::default()
            };
            if write_json(&mut w, &resp).is_ok() {
                watch_stream(&manager, &mut w);
            }
            return;
        }

        let mut resp = dispatch(&manager, req);
        resp.id = req_id;
        if write_json(&mut w, &resp).is_err() {
            return;
        }
    }
}

fn dispatch(manager: &Arc<Manager>, req: Request) -> Response {
    match req {
        Request::List => json_ok(serde_json::to_value(manager.list()).unwrap_or_default()),
        Request::Health => json_ok(
            serde_json::to_value(manager.reg.health(manager.daemon_pid)).unwrap_or_default(),
        ),
        Request::Create {
            name,
            profile,
            workdir,
            env,
        } => wrap(manager.create(&name, &profile, &workdir, None, env)),
        Request::Ensure {
            name,
            profile,
            workdir,
            session_id,
            env,
            fork_from,
        } => wrap(match fork_from {
            Some(from) => manager.fork(&name, &profile, &workdir, &from, env),
            None => manager.ensure(&name, &profile, &workdir, session_id, env),
        }),
        Request::Stop { name } => wrap_ok(manager.stop(&name)),
        Request::Input { name, data } => wrap_ok(manager.session_write(&name, &data)),
        Request::Notify {
            name,
            kind,
            message,
        } => wrap_ok(manager.notify(&name, kind, &message)),
        Request::Resize { name, cols, rows } => wrap_ok(manager.session_resize(&name, cols, rows)),
        Request::Artifacts { name } => match manager.artifacts(&name) {
            Ok(v) => json_ok(v),
            Err(e) => error_response(&e),
        },
        Request::Screen { name, lines } => match manager.reg.get(&name) {
            Ok(s) => json_ok(
                serde_json::to_value(s.screen.lock().unwrap().styled_tail(lines as usize))
                    .unwrap_or_default(),
            ),
            Err(e) => error_response(&e),
        },
        Request::Signal { name, sig } => wrap_ok(manager.signal(&name, sig)),
        Request::Restart { name, profile } => wrap_ok(manager.restart(&name, profile)),
        Request::Delete { name } => wrap_ok(manager.delete(&name)),
        Request::AssignmentNew {
            workdir,
            spec,
            start,
            fork_from,
        } => wrap_assignment(manager.assignment_new(&workdir, spec, start, fork_from)),
        Request::AssignmentOpen { workdir, key } => {
            wrap_assignment(manager.assignment_open(&workdir, &key))
        }
        Request::AssignmentUpdate {
            workdir,
            key,
            patch,
        } => wrap_assignment(manager.assignment_update(&workdir, &key, patch)),
        Request::AssignmentDelete { workdir, key } => {
            wrap_assignment(manager.assignment_delete(&workdir, &key))
        }
        Request::Machine => json_ok(serde_json::to_value(machine(manager)).unwrap_or_default()),
        Request::Projects => json_ok(
            serde_json::to_value(protoagent_core::project::summaries(&manager.reg.home))
                .unwrap_or_default(),
        ),
        Request::Project { workdir, open } => {
            match protoagent_core::project::snapshot(&manager.reg.home, &workdir, open) {
                Ok(s) => json_ok(serde_json::to_value(s).unwrap_or_default()),
                Err(e) => error_response(&e),
            }
        }
        Request::Github {
            urls,
            heads,
            focused,
        } => json_ok(
            serde_json::to_value(github::poll(
                &manager.github,
                &manager.reg.home,
                &urls,
                &heads,
                focused,
            ))
            .unwrap_or_default(),
        ),
        Request::GithubPr { url } => {
            gh_answer(with_github(manager, |c| github::pr_detail(c, &url)))
        }
        Request::GithubMerge { url, head_oid } => {
            let r = with_github(manager, |c| {
                let mut d = github::pr_detail(c, &url)?;
                // pin the head the user confirmed: GitHub refuses if commits landed since
                d.head_oid = head_oid;
                github::merge(c, &d)
            });
            if r.is_ok() {
                github::invalidate(&manager.github, &url);
            }
            gh_answer(r.map(|()| serde_json::Value::Null))
        }
        Request::GithubCiLog { url, lines } => gh_answer(with_github(manager, |c| {
            github::ci_log(c, &url, lines as usize)
        })),
        _ => err(0, "misplaced action on control connection"),
    }
}

/// Runs `f` with this daemon's GitHub client; a token problem becomes the error text.
fn with_github<T>(
    manager: &Manager,
    f: impl FnOnce(&github::Client) -> Result<T, String>,
) -> Result<T, String> {
    github::client(&manager.github)
        .map_err(|p| p.to_string())
        .and_then(|c| f(&c))
}

/// A GitHub action's result; the error is GitHub's (or the node's token problem) as text.
fn gh_answer<T: serde::Serialize>(r: Result<T, String>) -> Response {
    match r {
        Ok(v) => json_ok(serde_json::to_value(v).unwrap_or_default()),
        Err(e) => err(0, &e),
    }
}

fn wrap(r: anyhow::Result<SessionInfo>) -> Response {
    match r {
        Ok(info) => json_ok(serde_json::to_value(info).unwrap_or_default()),
        Err(e) => error_response(&e),
    }
}

fn wrap_assignment(r: anyhow::Result<protoagent_core::store::Assignment>) -> Response {
    match r {
        Ok(a) => json_ok(serde_json::to_value(a).unwrap_or_default()),
        Err(e) => error_response(&e),
    }
}

fn wrap_ok(r: anyhow::Result<()>) -> Response {
    match r {
        Ok(()) => Response {
            ok: true,
            ..Default::default()
        },
        Err(e) => error_response(&e),
    }
}

/// An error answer with its machine-readable code, if the error has one.
fn error_response(e: &anyhow::Error) -> Response {
    let code = e
        .downcast_ref::<crate::registry::SessionNotFound>()
        .map(|_| protoagent_protocol::ERR_NOT_FOUND.to_string());
    Response {
        code,
        ..err(0, &e.to_string())
    }
}

fn err(id: u64, msg: &str) -> Response {
    Response {
        id,
        error: Some(msg.into()),
        ..Default::default()
    }
}

fn json_ok(data: serde_json::Value) -> Response {
    Response {
        ok: true,
        data: Some(data),
        ..Default::default()
    }
}

/// Watch connection: the session list now and after every change. Unchanged lists are not
/// resent (stats tick every second), except as a heartbeat after a quiet spell — the failed
/// write is how a client that went away ends this thread.
fn watch_stream(manager: &Arc<Manager>, w: &mut UnixStream) {
    let mut seen = 0;
    let mut last = Vec::new();
    loop {
        let update = protoagent_protocol::SessionsUpdate {
            sessions: manager.list(),
        };
        let bytes = serde_json::to_vec(&update).unwrap_or_default();
        if bytes != last {
            if write_frame(w, &bytes, false).is_err() {
                return;
            }
            last = bytes;
        }
        let now = manager
            .reg
            .wait_change(seen, std::time::Duration::from_secs(5));
        if now == seen {
            last.clear(); // quiet for 5 s: resend as a heartbeat
        }
        seen = now;
    }
}

/// Потоковая передача сессии: tail → tail_end → live. Ввод от клиента → PTY.
fn attach_stream(
    manager: &Arc<Manager>,
    r: &mut UnixStream,
    w: &mut UnixStream,
    name: &str,
    after_off: u64,
) {
    let session = match manager.reg.get(name) {
        Ok(s) => s,
        Err(e) => {
            let _ = write_json(
                w,
                &AttachEvent::Status {
                    status: e.to_string(),
                    exit_code: -1,
                },
            );
            return;
        }
    };

    // Хвост, позиция и подписка — под локом лога: ридер сессии пишет лог и
    // делает broadcast под ним же, поэтому между хвостом и live нет дыр/дублей.
    // Cursor = длина сохранённой истории; протух (ротация вытеснила старое,
    // или отставание больше хвоста) → Gap + полный хвост.
    const TAIL_MAX: u64 = 512 * 1024;
    let (tail, stale, total, (sub_id, rx)) = {
        let log = session.log.lock().unwrap();
        let total = log.total_len();
        let stale = after_off > 0 && (after_off > total || total - after_off > TAIL_MAX);
        // a client starting from a blank terminal gets the screen as it is now, not a replay
        // that starts mid-screen without the modes set at startup; a plain reconnect keeps
        // its terminal and gets the missed bytes. Counted into the client's cursor like
        // output; TailEnd resets the cursor right after.
        let tail = if after_off == 0 || stale {
            session.screen.lock().unwrap().snapshot()
        } else {
            log.tail((total - after_off) as usize)
        };
        (tail, stale, total, session.hub.subscribe())
    };
    if stale {
        let _ = write_json(w, &AttachEvent::Gap { dropped: after_off });
    }
    for chunk in tail.chunks(32 * 1024) {
        if write_frame(w, chunk, true).is_err() {
            session.hub.unsubscribe(sub_id);
            return;
        }
    }
    let _ = write_json(w, &AttachEvent::TailEnd { offset: total });

    // статус, если сессия уже завершилась
    let status = session.status();
    if status != Status::Running {
        let code = session.snapshot().exit_code;
        let _ = write_json(
            w,
            &AttachEvent::Status {
                status: status.as_str().into(),
                exit_code: code,
            },
        );
        // у завершённой сессии live-событий не будет — не держим поток
        session.hub.unsubscribe(sub_id);
        return;
    }

    // читаем ввод/resize клиента
    let session_for_input = Arc::clone(&session);
    let reg = manager.reg.clone();
    let mut r2 = r.try_clone().expect("try_clone");
    let input_thread = std::thread::Builder::new()
        .name(format!("in-{name}"))
        .spawn(move || loop {
            match read_frame(&mut r2) {
                Ok((binary, payload)) => {
                    let child = session_for_input.child.lock().unwrap().clone();
                    let Some(child) = child else { return };
                    if binary {
                        if child.write(&payload).is_err() {
                            return;
                        }
                        if session_for_input.user_input(&payload) {
                            reg.notify();
                        }
                    } else if let Ok(ev) = serde_json::from_slice::<ResizeMsg>(&payload) {
                        let _ = session_for_input.resize(ev.cols, ev.rows);
                    }
                }
                Err(_) => return,
            }
        })
        .expect("spawn input thread");

    // стримим события сессии.
    // The hub hands out PTY reads as they come — ~116 B each under a flood (`seq`), ~300k
    // frames/s, three syscalls each: the 1024-event queue overflowed and the client was
    // dropped about once a second. Whatever is already queued goes out as one frame.
    const BATCH: usize = 256 << 10;
    let mut status = None;
    while let Ok(ev) = rx.recv() {
        let mut out = match ev {
            HubEvent::Output(data) => data,
            HubEvent::Status(s, code) => {
                status = Some((s, code));
                break;
            }
        };
        while out.len() < BATCH && status.is_none() {
            match rx.try_recv() {
                Ok(HubEvent::Output(data)) => out.extend_from_slice(&data),
                Ok(HubEvent::Status(s, code)) => status = Some((s, code)),
                Err(_) => break,
            }
        }
        if write_frame(w, &out, true).is_err() {
            status = None;
            break;
        }
        if status.is_some() {
            break;
        }
    }
    if let Some((status, exit_code)) = status {
        let _ = write_json(w, &AttachEvent::Status { status, exit_code });
    }

    session.hub.unsubscribe(sub_id);
    // input-поток висит в read_frame, а r/w закроются только после join — без shutdown
    // взаимная блокировка: хаб отцепил отставшего клиента, клиент ждёт данных вечно.
    // EOF → клиент переподключается с cursor и получает Gap + хвост.
    let _ = r.shutdown(std::net::Shutdown::Both);
    let _ = input_thread.join();
}

#[derive(serde::Deserialize)]
struct ResizeMsg {
    #[serde(default)]
    cols: u16,
    #[serde(default)]
    rows: u16,
}

/// CPU ticks `(busy, total)` of the previous `machine` call: cpu_pct averages since then.
static LAST_CPU: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);

fn machine(manager: &Manager) -> protoagent_protocol::Machine {
    let mut now = protoagent_sys::cpu_ticks();
    let mut prev = LAST_CPU.lock().unwrap().take();
    if prev.is_none() {
        // the first call has nothing to average over: measure for a second
        prev = now;
        std::thread::sleep(std::time::Duration::from_secs(1));
        now = protoagent_sys::cpu_ticks();
    }
    *LAST_CPU.lock().unwrap() = now;
    let cpu_pct = match (prev, now) {
        (Some((b0, t0)), Some((b1, t1))) if t1 > t0 => {
            (b1.saturating_sub(b0) as f32 * 100.0 / (t1 - t0) as f32).clamp(0.0, 100.0)
        }
        _ => 0.0,
    };
    let home = &manager.reg.home;
    let (mem_used, mem_total) = protoagent_sys::memory();
    let (disk_used, disk_total) = protoagent_sys::disk_usage(home);
    protoagent_protocol::Machine {
        cpu_pct,
        cores: protoagent_sys::cores(),
        mem_used,
        mem_total,
        disk_used,
        disk_total,
        disk_path: home.to_string_lossy().into_owned(),
        load1: protoagent_sys::load1(),
        uptime_s: protoagent_sys::uptime_s(),
        agents: manager.reg.running() as u32,
    }
}
