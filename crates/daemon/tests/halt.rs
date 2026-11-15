//! Halt stops every running session and no session starts until it is off.

mod common;

use common::wait_for;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::Status;
use std::collections::BTreeMap;
use std::time::Duration;

#[test]
fn halt_stops_all_and_blocks_starts() {
    let home = common::temp_home("pa-halt");
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("nap.toml"),
        "name = \"nap\"\nlaunch = \"sleep 60\"\nresume = \"sleep 60\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let workdir = workdir.to_string_lossy();
    for name in ["a", "b"] {
        manager
            .create(name, "nap", &workdir, None, BTreeMap::new())
            .expect("create");
    }

    manager.halt(true).expect("halt on");
    for name in ["a", "b"] {
        let s = manager.reg.get(name).unwrap();
        wait_for("stopped", Duration::from_secs(10), || {
            s.snapshot().status == Status::Stopped
        });
    }
    assert!(manager.reg.health(0).halted);
    let err = manager
        .ensure("a", "nap", &workdir, None, BTreeMap::new())
        .unwrap_err();
    assert!(format!("{err:#}").contains("halted"), "{err:#}");
    assert!(manager
        .create("c", "nap", &workdir, None, BTreeMap::new())
        .is_err());
    // the flag is on disk: a restarted daemon is still halted
    let again = Manager::new(home.clone(), std::process::id() as i32);
    assert!(again.reg.health(0).halted);

    manager.halt(false).expect("halt off");
    assert!(!manager.reg.health(0).halted);
    manager
        .ensure("a", "nap", &workdir, None, BTreeMap::new())
        .expect("starts again");
    manager.stop("a").expect("stop");
}
