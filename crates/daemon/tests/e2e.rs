//! E2E: полный жизненный цикл сессии через Manager (реальный PTY).

use protoagent_core::profiles::Profile;
use protoagent_daemon::hub::HubEvent;
use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn temp_home() -> PathBuf {
    let d = std::env::temp_dir().join(format!("pa-daemon-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("logs")).unwrap();
    d
}

use protoagent_daemon::log::RotatingLog;
use protoagent_protocol::client::{AttachEvent, AttachStream, Connection};
use std::path::PathBuf;

/// Копит вывод, пока не придёт событие, удовлетворяющее `want` (или 3с).
fn pump_until(
    stream: &mut AttachStream,
    want: impl Fn(&AttachEvent) -> bool,
) -> (Vec<u8>, Option<AttachEvent>) {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(Some(ev)) = stream.pump(&mut out) {
            if want(&ev) {
                return (out, Some(ev));
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    (out, None)
}

#[test]
fn log_tail_is_newest_after_rotation() {
    let dir = std::env::temp_dir().join(format!("pa-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut log = RotatingLog::new(dir.join("s"), dir.clone());
    log.max_size = 10;
    for chunk in [b"aaaaaaaa", b"bbbbbbbb", b"cccccccc"] {
        log.append(chunk);
    }
    assert_eq!(log.tail(12), b"bbbbcccccccc");
    assert_eq!(log.total_len(), 24);
    // новый RotatingLog поверх существующего файла видит его размер
    assert_eq!(RotatingLog::new(dir.join("s"), dir).total_len(), 24);
}

#[test]
fn session_lifecycle_echo_input_resume() {
    let home = temp_home();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let daemon_pid = std::process::id() as i32;
    let manager = Arc::new(Manager::new(home.clone(), daemon_pid));
    manager.start_background_tasks();

    let workdir = home.join("work");
    std::fs::create_dir_all(&workdir).unwrap();

    // профиль-эхоагент: читает строку из stdin, отвечает
    let agents_dir = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("probe.toml"),
        r#"name = "probe"
launch = "while read -r l; do echo \"got:$l\"; done"

[detect]
kind = "none"
"#,
    )
    .unwrap();
    let profile = Profile {
        name: "probe".into(),
        launch: "while read -r l; do echo \"got:$l\"; done".into(),
        env: BTreeMap::new(),
        ..Profile::builtin("claude").unwrap()
    };

    // create
    let info = manager
        .create(
            "e2e",
            &profile.name,
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    assert_eq!(info.status, protoagent_protocol::Status::Running);
    assert!(info.pid > 0);

    let session = manager.reg.get("e2e").unwrap();

    // подписка на вывод
    let (sub_id, rx) = session.hub.subscribe();

    // ввод → агент должен ответить "got:hello"
    session
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .write(b"hello\n")
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got = false;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(HubEvent::Output(data)) => {
                if String::from_utf8_lossy(&data).contains("got:hello") {
                    got = true;
                    break;
                }
            }
            Ok(_) => {}
            Err(crossbeam_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }
    session.hub.unsubscribe(sub_id);
    assert!(got, "эхо от агента не получено");

    // attach через настоящий сокет: хвост → tail_end с offset = длина лога
    let listener = std::os::unix::net::UnixListener::bind(home.join("daemon.sock")).unwrap();
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let m = Arc::clone(&manager);
                std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
            }
        });
    }
    let mut conn = Connection::connect().unwrap();
    let mut stream = conn.attach_at("e2e", 0).unwrap();
    let (out, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::TailEnd { .. }));
    assert!(String::from_utf8_lossy(&out).contains("got:hello"));
    let total = session.log.lock().unwrap().total_len();
    assert!(matches!(ev, Some(AttachEvent::TailEnd { offset }) if offset == total));
    assert_eq!(stream.cursor, total);

    // resize не падает
    session
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .resize(100, 30)
        .unwrap();

    // stop → stopped, быстро (раньше ждал 5с+3с: флаг done не выставлялся)
    let t = Instant::now();
    manager.stop("e2e").unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(3),
        "stop: {:?}",
        t.elapsed()
    );
    // attach-клиент получает статус (раньше событие не парсилось)
    let (_, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::Status { .. }));
    assert!(matches!(ev, Some(AttachEvent::Status { ref status, .. }) if status == "stopped"));
    let cursor = stream.cursor;
    drop(stream);
    assert_eq!(
        session.status(),
        protoagent_daemon::registry::Status::Stopped
    );

    // ноль зомби после остановки
    std::thread::sleep(Duration::from_millis(100));
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", info.pid)).ok();
    if let Some(s) = stat {
        if let Some(rest) = s.rsplit_once(')') {
            let f: Vec<&str> = rest.1.split_whitespace().collect();
            assert!(f.first() != Some(&"Z"), "зомби-процесс после stop");
        }
    }

    // лог сохранился
    let tail = session.log.lock().unwrap().tail(4096);
    assert!(String::from_utf8_lossy(&tail).contains("got:hello"));

    // ensure → рестарт без потери лога
    manager
        .ensure(
            "e2e",
            &profile.name,
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    let s2 = manager.reg.get("e2e").unwrap();
    assert_eq!(s2.status(), protoagent_daemon::registry::Status::Running);
    let tail2 = s2.log.lock().unwrap().tail(8192);
    assert!(
        String::from_utf8_lossy(&tail2).contains("got:hello"),
        "история пропала после рестарта"
    );

    // реконнект с cursor: старое не повторяется
    let mut conn = Connection::connect().unwrap();
    let mut stream = conn.attach_at("e2e", cursor).unwrap();
    let (out, ev) = pump_until(&mut stream, |e| matches!(e, AttachEvent::TailEnd { .. }));
    assert!(ev.is_some());
    assert!(
        !String::from_utf8_lossy(&out).contains("got:hello"),
        "дубль истории"
    );
    drop(stream);

    // delete
    manager.delete("e2e").unwrap();
    assert!(manager.reg.get("e2e").is_err());
    assert!(
        !home.join("logs/e2e.log").exists() && !home.join("logs/e2e.log.deleted").exists(),
        "лог удалён целиком"
    );

    // ── resume-on-start: shutdown демона → новый демон поднимает running-сессии
    let wd = workdir.to_string_lossy().to_string();
    let store = protoagent_core::store::Store::open(&wd).unwrap();
    for id in ["keep", "user-stopped"] {
        store
            .save(&protoagent_core::store::Assignment {
                id: id.into(),
                name: id.into(),
                agent: "probe".into(),
                workdir: wd.clone(),
                ..Default::default()
            })
            .unwrap();
        manager
            .create(id, "probe", &wd, None, BTreeMap::new())
            .unwrap();
    }
    manager
        .reg
        .get("keep")
        .unwrap()
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .write(b"before\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // пользователь остановил сам → при следующем старте не поднимать
    manager.stop("user-stopped").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // путь SIGTERM-обработчика демона
    manager.reg.persist_now();
    manager
        .shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    manager.stop("keep").unwrap();

    let manager2 = Manager::new(home.clone(), daemon_pid);
    let names = manager2.load_persisted();
    assert_eq!(
        names,
        vec!["keep".to_string()],
        "поднимаем только бывшие running"
    );
    manager2.resume_on_start(&names);
    let s = manager2.reg.get("keep").unwrap();
    assert_eq!(s.status(), protoagent_daemon::registry::Status::Running);
    assert!(
        String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096)).contains("got:before"),
        "история после resume-on-start"
    );
    assert_ne!(
        manager2.reg.get("user-stopped").unwrap().status(),
        protoagent_daemon::registry::Status::Running
    );
    manager2.stop("keep").unwrap();

    // ── discovery в демоне: id без назначения находится в фоне и пишется в задание
    let sessions_dir = home.join("agent-store");
    std::fs::write(
        agents_dir.join("disc.toml"),
        format!(
            "name = \"disc\"\nlaunch = \"cat\"\n[detect]\nkind = \"file-glob\"\ndir = \"{}\"\npattern = \"*.jsonl\"\n",
            sessions_dir.display()
        ),
    )
    .unwrap();
    std::fs::create_dir_all(&sessions_dir).unwrap();
    store
        .save(&protoagent_core::store::Assignment {
            id: "disc1".into(),
            name: "disc1".into(),
            agent: "disc".into(),
            workdir: wd.clone(),
            ..Default::default()
        })
        .unwrap();
    manager2
        .create("disc1", "disc", &wd, None, BTreeMap::new())
        .unwrap();
    std::fs::write(sessions_dir.join("sess-42.jsonl"), b"{}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && store.get("disc1").unwrap().agent_session_id.is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(store.get("disc1").unwrap().agent_session_id, "sess-42");
    assert_eq!(
        manager2
            .reg
            .get("disc1")
            .unwrap()
            .snapshot()
            .agent_session_id,
        "sess-42"
    );
    manager2.stop("disc1").unwrap();

    // ── fork: запуск по шаблону `fork` с id исходного разговора
    std::fs::write(
        agents_dir.join("forky.toml"),
        "name = \"forky\"\nlaunch = \"cat\"\nfork = \"echo forked-from-{session_id}; cat\"\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager2
        .fork("f1", "forky", &wd, "orig-123", BTreeMap::new())
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let s = manager2.reg.get("f1").unwrap();
    assert!(
        String::from_utf8_lossy(&s.log.lock().unwrap().tail(4096)).contains("forked-from-orig-123"),
        "fork-шаблон с id исходного разговора"
    );
    assert!(
        manager2
            .fork("f2", "probe", &wd, "x", BTreeMap::new())
            .is_err(),
        "профиль без fork"
    );
    manager2.stop("f1").unwrap();
    let _ = home;
}

#[test]
fn second_daemon_cannot_take_the_lock() {
    let dir = std::env::temp_dir().join(format!("pa-lock-{}", std::process::id()));
    let lock = dir.join("daemon.lock");
    let first = protoagent_daemon::server::acquire_lock(&lock).expect("первый берёт");
    assert!(
        protoagent_daemon::server::acquire_lock(&lock).is_err(),
        "второй — нет"
    );
    drop(first);
    assert!(
        protoagent_daemon::server::acquire_lock(&lock).is_ok(),
        "после выхода первого — можно"
    );
}
