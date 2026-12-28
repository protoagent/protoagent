//! Pipeline steps (assignments with `run`) and the built-in `sh` profile. Own test binary: a
//! second in-process Manager would reap this one's children and lose their exit codes.

mod common;

use protoagent_core::store::Store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::NewAssignment;

fn git(dir: &std::path::Path, args: &[&str]) {
    // via `output()`: the Manager's reaper runs in this process and would steal the child
    let out = protoagent_sys::output(
        std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(dir)
            .args(args),
    )
    .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// Pipeline steps: assignments with `run` share one role, leave the run's worktree alone, run
/// `sh` commands literally and are not resumed by the daemon.
#[test]
fn run_step_assignments() {
    use protoagent_protocol::Status;
    use std::time::Duration;
    let home = std::fs::canonicalize(common::temp_home("pa-run-steps")).unwrap();
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("probe.toml"),
        "name = \"probe\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    git(&proj, &["init", "-q"]);
    git(&proj, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let wt = home.join("wt");
    git(
        &proj,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "pa/run",
            wt.to_str().unwrap(),
        ],
    );
    let (wd, wts) = (proj.to_str().unwrap(), wt.to_str().unwrap());
    let store = Store::open_in(&home, wd).unwrap();
    let step = |name: &str, agent: &str, prompt: &str, run: &str| {
        let spec = NewAssignment {
            name: name.into(),
            unique_name: true,
            agent: agent.into(),
            prompt: prompt.into(),
            role: "r1".into(),
            ..Default::default()
        };
        let a = manager
            .assignment_new_step(wd, spec, run, name, wts, "pa/run", None)
            .unwrap();
        assert_eq!(a.step, name);
        manager.assignment_open(wd, &a.id).unwrap()
    };
    for run in ["run1", "run2"] {
        let dir = proj.join(".protoagent/runs").join(run);
        std::fs::create_dir_all(&dir).unwrap();
        let json = format!(
            r#"{{"v": 1, "id": "{run}", "pipeline": {{"name": "p", "step": []}}, "roles": [],
                "workdir": "{wd}", "state": "running", "cursor": 0, "steps": [], "history": [],
                "created_at": "2026-12-28T10:00:00Z"}}"#
        );
        std::fs::write(dir.join("run.json"), json).unwrap();
    }
    let status = |id: &str| manager.reg.get(id).unwrap().snapshot();

    // one role, two runs: both live at once
    let a1 = step("dev", "probe", "", "run1");
    let a2 = step("dev", "probe", "", "run2");
    assert_ne!(a1.id, a2.id);
    assert_eq!((a1.run.as_str(), a1.worktree.as_str()), ("run1", wts));
    assert_eq!(status(&a1.id).status, Status::Running);
    assert_eq!(status(&a2.id).status, Status::Running);

    // a role's own session is not one of its live run steps (#191)
    let own = NewAssignment {
        name: "own".into(),
        agent: "probe".into(),
        role: "r1".into(),
        ..Default::default()
    };
    let own = manager.assignment_new(wd, own, true, None).unwrap();
    assert!(own.run.is_empty() && own.id != a2.id, "{own:?}");
    manager.assignment_delete(wd, &own.id).unwrap();

    // deleting a step keeps the run's (clean, removable) worktree
    manager.assignment_delete(wd, &a1.id).unwrap();
    assert!(store.get(&a1.id).is_err());
    assert!(wt.exists(), "the run's worktree is kept");

    // sh: the prompt is the command, its exit code is the session's
    let x = step("check", "sh", "exit 3", "run1");
    common::wait_for("sh exits", Duration::from_secs(10), || {
        status(&x.id).status != Status::Running
    });
    assert_eq!(status(&x.id).exit_code, 3);
    let out = home.join("out.txt");
    let cmd = format!("echo 'a$b;c\"d' > {}", out.display());
    let y = step("lit", "sh", &cmd, "run1");
    common::wait_for("sh writes", Duration::from_secs(10), || {
        status(&y.id).status != Status::Running
    });
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "a$b;c\"d\n");

    // daemon restart: the step stays down, a plain assignment comes back
    let plain = NewAssignment {
        name: "plain".into(),
        agent: "probe".into(),
        ..Default::default()
    };
    let p = manager.assignment_new(wd, plain, true, None).unwrap();
    manager.reg.persist_now();
    manager
        .shutdown
        .store(true, std::sync::atomic::Ordering::SeqCst);
    manager.stop(&a2.id).unwrap();
    manager.stop(&p.id).unwrap();
    let manager2 = Manager::new(home.clone(), std::process::id() as i32);
    let names = manager2.load_persisted();
    assert!(names.contains(&a2.id) && names.contains(&p.id), "{names:?}");
    manager2.resume_on_start(&names);
    assert_eq!(manager2.reg.get(&p.id).unwrap().status(), Status::Running);
    assert_ne!(manager2.reg.get(&a2.id).unwrap().status(), Status::Running);
    manager2.stop(&p.id).unwrap();
}
