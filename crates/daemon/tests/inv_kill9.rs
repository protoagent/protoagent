//! Invariant 3 (PLAN §4.5.7): `kill -9` of the agent → zero zombies, the process group is
//! clean (even children that ignore SIGHUP), status failed, resume brings it back.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn stat(pid: i32) -> Option<(char, i32, i32)> {
    // (state, ppid, pgrp)
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = s.rsplit_once(')')?.1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some((f[0].chars().next()?, f[1].parse().ok()?, f[2].parse().ok()?))
}

fn procs() -> Vec<i32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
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
    // like the daemon: grandchildren reparent to us, not to init
    unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) };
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
    // the agent's process group: the leader and both sleeps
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
    wait_for("process group gone", Duration::from_secs(5), || {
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
