//! `Watch` pushes the session list: right away, when a session starts, ends and is deleted —
//! the window does not poll. Separate file: PROTOAGENT_HOME is global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{SessionInfo, Status};
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn watch_pushes_session_changes() {
    let home = std::env::temp_dir().join(format!("pa-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let m = Arc::clone(&manager);
                std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
            }
        });
    }
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("short.toml"),
        "name = \"short\"\nlaunch = \"sleep 1\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();

    let (tx, rx) = crossbeam_channel::unbounded::<Vec<SessionInfo>>();
    let mut watch = Connection::connect().unwrap().watch().unwrap();
    std::thread::spawn(move || {
        while let Ok(list) = watch.next_update() {
            if tx.send(list).is_err() {
                return;
            }
        }
    });
    // wait for an update that satisfies `ok`; the timeout is far below any polling interval
    let wait = |what: &str, ok: &dyn Fn(&[SessionInfo]) -> bool| loop {
        let list = rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| panic!("no update: {what}"));
        if ok(&list) {
            return;
        }
    };
    let status = |l: &[SessionInfo]| l.iter().find(|s| s.name == "w").map(|s| s.status);

    wait("initial list", &|l| l.is_empty());
    manager
        .create(
            "w",
            "short",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    wait("started", &|l| status(l) == Some(Status::Running));
    wait(
        "exited",
        &|l| matches!(status(l), Some(s) if s != Status::Running),
    );
    manager.delete("w").unwrap();
    wait("deleted", &|l| status(l).is_none());
}
