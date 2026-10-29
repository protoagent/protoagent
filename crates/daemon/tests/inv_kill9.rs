//! Invariant 3 (PLAN §4.5.7): `kill -9` of the agent → zero zombies, the process group is
//! clean (even children that ignore SIGHUP), status failed, resume brings it back.
//! Separate file: PROTOAGENT_HOME is process-global. On macOS there is no subreaper (orphans go
//! to launchd), so "no zombies" holds trivially there; the session sweep is what is checked.

use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn stat(pid: i32) -> Option<(char, i32, i32)> {
    // (state, ppid, session)
    let p = protoagent_sys::proc_info(pid)?;
    Some((if p.zombie { 'Z' } else { 'S' }, p.ppid, p.sid))
}

fn procs() -> Vec<i32> {
    protoagent_sys::pids()
}

fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn kill9_leaves_no_zombies_and_resume_works() {
    let home = std::env::temp_dir().join(format!("pa-inv-kill9-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    // like the daemon: grandchildren reparent to us, not to init (Linux)
    protoagent_sys::become_subreaper().expect("subreaper call");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // two children that survive SIGHUP (MCP servers, dev servers, nohup'ed jobs)
    std::fs::write(
        agents.join("tree.toml"),
        "name = \"tree\"\nlaunch = \"trap '' HUP; sleep 1000 & sleep 1000 & wait\"\n\
         resume = \"trap '' HUP; sleep 1000 & sleep 1000 & wait\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager
        .create(
            "tree",
            "tree",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let session = manager.reg.get("tree").unwrap();
    let leader = session.child.lock().unwrap().as_ref().unwrap().pid;
    // the agent's session: the leader and both sleeps
    let group = || {
        procs()
            .into_iter()
            .filter(|&p| stat(p).is_some_and(|(st, _, g)| g == leader && st != 'Z'))
            .collect::<Vec<_>>()
    };
    wait_for("agent children started", Duration::from_secs(5), || {
        group().len() >= 3
    });

    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(leader),
        nix::sys::signal::SIGKILL,
    )
    .unwrap();

    wait_for("status failed", Duration::from_secs(5), || {
        session.snapshot().status == protoagent_protocol::Status::Failed
    });
    wait_for("session gone", Duration::from_secs(5), || {
        group().is_empty()
    });
    let me = std::process::id() as i32;
    wait_for("no zombie children", Duration::from_secs(5), || {
        !procs()
            .into_iter()
            .any(|p| stat(p).is_some_and(|(st, pp, _)| st == 'Z' && pp == me))
    });

    // restart registers a new session object
    manager.restart("tree", None).expect("resume");
    wait_for("running again", Duration::from_secs(5), || {
        manager
            .reg
            .get("tree")
            .is_ok_and(|s| s.snapshot().status == protoagent_protocol::Status::Running)
    });
    let _ = manager.stop("tree");
}
