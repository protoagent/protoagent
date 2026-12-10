//! The user's colour tag on a session: kept by the daemon across a restart of the session and
//! of the daemon (`sessions.json`).

mod common;

use common::wait_for;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::Status;
use std::collections::BTreeMap;
use std::time::Duration;

#[test]
fn color_survives_restarts() {
    let home = common::temp_home("pa-session-color");
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("nap.toml"),
        "name = \"nap\"\nlaunch = \"sleep 30\"\nresume = \"sleep 30\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let workdir = workdir.to_string_lossy();
    manager
        .create("nap", "nap", &workdir, None, BTreeMap::new())
        .expect("create");
    assert!(manager.set_color("missing", Some(1)).is_err());
    manager.set_color("nap", Some(4)).expect("set colour");

    manager.restart("nap", None).expect("restart");
    let session = manager.reg.get("nap").unwrap();
    wait_for("running again", Duration::from_secs(5), || {
        session.snapshot().status == Status::Running
    });
    assert_eq!(
        session.snapshot().color,
        Some(4),
        "a new run keeps the colour"
    );

    manager.stop("nap").expect("stop");
    manager.reg.persist_now();
    let reloaded = Manager::new(home.clone(), std::process::id() as i32);
    reloaded.load_persisted();
    assert_eq!(reloaded.reg.get("nap").unwrap().snapshot().color, Some(4));

    reloaded.set_color("nap", None).expect("clear");
    assert_eq!(reloaded.reg.get("nap").unwrap().snapshot().color, None);
}
