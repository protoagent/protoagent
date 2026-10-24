//! E2E: полный жизненный цикл сессии через Manager (реальный PTY).

use protoagent_core::profiles::Profile;
use protoagent_daemon::hub::HubEvent;
use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn temp_home() -> PathBuf {
    let d = std::env::temp_dir().join(format!("pa-daemon-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("logs")).unwrap();
    d
}

use std::path::PathBuf;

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
    assert_eq!(info.status, "running");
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

    // resize не падает
    session
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .resize(100, 30)
        .unwrap();

    // stop → stopped
    manager.stop("e2e").unwrap();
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

    // delete
    manager.delete("e2e").unwrap();
    assert!(manager.reg.get("e2e").is_err());
    let _ = home;
}
