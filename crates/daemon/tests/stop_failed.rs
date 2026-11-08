//! The user's Stop on a failed session (its process already gone) marks it stopped.

mod common;

use common::wait_for;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::Status;
use std::collections::BTreeMap;
use std::time::Duration;

#[test]
fn user_stop_clears_failed() {
    let home = common::temp_home("pa-stop-failed");
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("die.toml"),
        "name = \"die\"\nlaunch = \"exit 130\"\nresume = \"exit 130\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let workdir = workdir.to_string_lossy();
    manager
        .create("die", "die", &workdir, None, BTreeMap::new())
        .expect("create");
    let session = manager.reg.get("die").unwrap();
    wait_for("status failed", Duration::from_secs(5), || {
        session.snapshot().status == Status::Failed
    });
    assert!(manager.stop("die").is_err(), "plain stop needs a process");

    manager.user_stop("die").expect("user stop");
    let info = session.snapshot();
    assert_eq!(info.status, Status::Stopped);
    assert_eq!(info.exit_code, 130);
}
