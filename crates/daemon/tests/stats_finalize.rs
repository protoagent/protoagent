//! Regression test for issue #750: `stats.json` must be written before `PtyChild::set_done`
//! wakes `stop()` / shutdown, with zero leftover `.tmp.*` files.

mod common;

use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn stats_json_is_written_before_wait_done_returns() {
    let home = common::temp_home("pa-stats-before-done");
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("sleeper.toml"),
        "name = \"sleeper\"\nlaunch = \"sleep 30\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    manager
        .create(
            "s1",
            "sleeper",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let session = manager.reg.get("s1").unwrap();
    let child = session
        .child
        .lock()
        .unwrap()
        .clone()
        .expect("running child");

    manager.stop("s1").expect("stop");
    assert!(child.wait_done(Duration::from_secs(1)));
    assert!(
        session.stats_path.exists(),
        "stats.json must exist immediately when wait_done returns"
    );
    let stats: protoagent_core::stats::Stats =
        serde_json::from_slice(&std::fs::read(&session.stats_path).unwrap()).unwrap();
    assert_eq!(stats.runs.len(), 1);
    let leftovers: Vec<_> = std::fs::read_dir(session.stats_path.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
    let _ = std::fs::remove_dir_all(&home);
}
