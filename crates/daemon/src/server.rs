use crate::hub::HubEvent;
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_protocol::{
    read_frame, read_json, write_frame, write_json, AttachEvent, Hello, HelloAck, Request,
    Response, SessionInfo, WireRequest, PROTO_VERSION,
};
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn run() -> anyhow::Result<()> {
    let sock = protoagent_core::paths::daemon_sock();
    let _ = std::fs::remove_file(&sock);
    let daemon_pid = std::process::id() as i32;
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
    let manager = Arc::new(Manager::new(protoagent_core::paths::home(), daemon_pid));
    manager.load_persisted();
    manager.start_background_tasks();
    let listener = UnixListener::bind(&sock)?;
    eprintln!(
        "protoagentd {} listening on {}",
        env!("CARGO_PKG_VERSION"),
        sock.display()
    );
    let _ = std::fs::write(
        protoagent_core::paths::home().join("daemon.pid"),
        daemon_pid.to_string(),
    );
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            let mut signals = signal_hook::iterator::Signals::new([
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGINT,
            ])
            .expect("signals");
            for sig in signals.forever() {
                eprintln!("protoagentd: signal {sig}, stopping sessions");
                manager.shutdown.store(true, Ordering::SeqCst);
                for info in manager.list() {
                    if info.status == "running" {
                        let _ = manager.stop(&info.name);
                    }
                }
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
        let req_id = wire.id;
        let req = wire.action;
        let req_id = wire.id;

        if let Request::Attach {
            name,
            after_gen: _,
            after_off: _,
        } = &req
        {
            let ok = manager.reg.get(name).is_ok();
            let resp = Response {
                id: req_id,
                ok,
                error: (!ok).then(|| format!("session \"{name}\" not found")),
                data: None,
            };
            if write_json(&mut w, &resp).is_err() {
                return;
            }
            if !ok {
                continue;
            }
            // attach-коннект становится выделенным
            attach_stream(&manager, &mut r, &mut w, name);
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
        } => wrap(manager.ensure(&name, &profile, &workdir, session_id, env)),
        Request::Stop { name } => wrap_ok(manager.stop(&name)),
        Request::Restart { name, profile } => wrap_ok(manager.restart(&name, profile)),
        Request::Delete { name } => wrap_ok(manager.delete(&name)),
        _ => Response {
            id: 0,
            ok: false,
            error: Some("misplaced action on control connection".into()),
            data: None,
        },
    }
}

fn wrap(r: anyhow::Result<SessionInfo>) -> Response {
    match r {
        Ok(info) => json_ok(serde_json::to_value(info).unwrap_or_default()),
        Err(e) => err(0, &e.to_string()),
    }
}

fn wrap_ok(r: anyhow::Result<()>) -> Response {
    match r {
        Ok(()) => Response {
            id: 0,
            ok: true,
            error: None,
            data: None,
        },
        Err(e) => err(0, &e.to_string()),
    }
}

fn err(id: u64, msg: &str) -> Response {
    Response {
        id,
        ok: false,
        error: Some(msg.into()),
        data: None,
    }
}

fn json_ok(data: serde_json::Value) -> Response {
    Response {
        id: 0,
        ok: true,
        error: None,
        data: Some(data),
    }
}

/// Потоковая передача сессии: tail → tail_end → live. Ввод от клиента → PTY.
fn attach_stream(manager: &Arc<Manager>, r: &mut UnixStream, w: &mut UnixStream, name: &str) {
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

    // хвост истории чанками
    let tail = session.log.lock().unwrap().tail(512 * 1024);
    for chunk in tail.chunks(32 * 1024) {
        if write_frame(w, chunk, true).is_err() {
            return;
        }
    }
    let _ = write_json(w, &AttachEvent::TailEnd);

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
    }

    let (sub_id, rx) = session.hub.subscribe();

    // читаем ввод/resize клиента
    let session_for_input = Arc::clone(&session);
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
                    } else if let Ok(ev) = serde_json::from_slice::<ResizeMsg>(&payload) {
                        let _ = child.resize(ev.cols, ev.rows);
                    }
                }
                Err(_) => return,
            }
        })
        .expect("spawn input thread");

    // стримим события сессии
    while let Ok(ev) = rx.recv() {
        let res = match ev {
            HubEvent::Output(data) => write_frame(w, &data, true),
            HubEvent::Status(status, exit_code) => {
                let _ = write_json(w, &AttachEvent::Status { status, exit_code });
                break;
            }
        };
        if res.is_err() {
            break;
        }
    }

    session.hub.unsubscribe(sub_id);
    // закрытие сокета (drop r/w) остановит input-поток
    let _ = input_thread.join();
}

#[derive(serde::Deserialize)]
struct ResizeMsg {
    #[serde(default)]
    cols: u16,
    #[serde(default)]
    rows: u16,
}
