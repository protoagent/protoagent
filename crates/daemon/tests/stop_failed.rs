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
        "name = \"die\"\nlaunch = \"exit 137\"\nresume = \"exit 137\"\n\n[detect]\nkind = \"none\"\n",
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
    assert_eq!(info.exit_code, 137);
}

#[test]
fn interactive_pty_ctrl_c_resolves_to_stopped() {
    let home = common::temp_home("pa-pty-ctrlc");
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("sleeper.toml"),
        "name = \"sleeper\"\nlaunch = \"printf READY; exec sleep 30\"\nresume = \"printf READY; exec sleep 30\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let workdir = workdir.to_string_lossy();
    manager
        .create("zz", "sleeper", &workdir, None, BTreeMap::new())
        .expect("create");
    let session = manager.reg.get("zz").unwrap();
    wait_for("child printed READY", Duration::from_secs(5), || {
        let tail = session.log.lock().unwrap().tail(1024);
        String::from_utf8_lossy(&tail).contains("READY")
    });

    manager.session_write("zz", b"\x03").expect("send ctrl-c");
    wait_for("status stopped", Duration::from_secs(5), || {
        session.snapshot().status != Status::Running
    });
    let info = session.snapshot();
    assert_eq!(info.status, Status::Stopped);
    assert!(
        protoagent_protocol::is_sigint_exit(info.exit_code),
        "expected SIGINT exit code, got {}",
        info.exit_code
    );
    assert_eq!(
        protoagent_protocol::exit_signal_name(info.exit_code),
        Some("SIGINT")
    );
}
