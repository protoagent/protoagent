//! Two Managers in one process (as in a test binary) share one reaper: each session's exit
//! code reaches its own Manager, whichever of them started first.

mod common;

use common::wait_for;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::Status;
use std::collections::BTreeMap;
use std::time::Duration;

fn manager_with_exit(tag: &str, code: i32) -> Manager {
    let home = common::temp_home(&format!("pa-two-managers-{tag}"));
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("quit.toml"),
        format!(
            "name = \"quit\"\nlaunch = \"sleep 0.3; exit {code}\"\n\n[detect]\nkind = \"none\"\n"
        ),
    )
    .unwrap();
    manager
        .create(
            "quit",
            "quit",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    manager
}

#[test]
fn each_manager_gets_its_sessions_exit_code() {
    let a = manager_with_exit("a", 3);
    let b = manager_with_exit("b", 4);
    for (m, code) in [(&a, 3), (&b, 4)] {
        let s = m.reg.get("quit").unwrap();
        wait_for("the session ended", Duration::from_secs(10), || {
            s.snapshot().status != Status::Running
        });
        assert_eq!(s.snapshot().exit_code, code);
    }
}
