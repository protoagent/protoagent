//! A role end to end at daemon level: saved, started, linked to its session, started again,
//! restarted with its settings.

mod common;

use protoagent_core::client::daemon::{new_assignment, open_assignment, update_assignment};
use protoagent_core::roles::{self, Role};
use protoagent_core::store::Store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{AssignmentPatch, NewAssignment};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How many times the agent reported these arguments in its log.
fn started_with(home: &Path, id: &str, args: &str, times: usize) {
    let log = home.join("logs").join(format!("{id}.log"));
    let want = format!("ARGS {args}");
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let s = String::from_utf8_lossy(&std::fs::read(&log).unwrap_or_default()).to_string();
        if s.matches(&want).count() >= times {
            return;
        }
        assert!(Instant::now() < until, "no \"{want}\" x{times} in: {s}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn role_start_link_reuse_restart() {
    let home = common::temp_home("pa-role-e2e");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // the name starts with "claude": the role's prompt is kept; the suffix lands in "$@"
    std::fs::write(
        agents.join("claude-probe.toml"),
        "name = \"claude-probe\"\nlaunch = \"sh -c 'echo ARGS \\\"$*\\\"; sleep 100' x\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = proj.to_str().unwrap();
    let store = Store::open_in(&home, wd).unwrap();
    let mut conn = Connection::connect_to(&sock).unwrap();

    let id = roles::save(
        wd,
        Role {
            name: "Reviewer".into(),
            agent: "claude-probe".into(),
            args: vec!["--model".into(), "opus".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let role = || roles::load(wd).into_iter().find(|r| r.id == id).unwrap();

    // start: the session is linked and runs with the role's settings
    let a = new_assignment(&mut conn, wd, role().assignment(), true, None).unwrap();
    assert_eq!(store.get(&a.id).unwrap().role, id);
    started_with(&home, &a.id, "--model opus", 1);

    // start again: the live session, not a second one
    let again = new_assignment(&mut conn, wd, role().assignment(), true, None).unwrap();
    assert_eq!(again.id, a.id);
    assert_eq!(store.list().unwrap().len(), 1);

    // session restart: same assignment, same settings
    conn.call_stop(&a.id).unwrap();
    open_assignment(&mut conn, wd, &a.id).unwrap();
    started_with(&home, &a.id, "--model opus", 2);

    // daemon restart: a new manager has only the files
    manager.delete(&a.id).unwrap();
    assert_eq!(role().args, ["--model", "opus"]);
    let second = Manager::new(home.clone(), std::process::id() as i32);
    let reopened = second.assignment_open(wd, &a.id).unwrap();
    assert_eq!(
        (reopened.id.as_str(), reopened.role.as_str()),
        (a.id.as_str(), id.as_str())
    );
    started_with(&home, &a.id, "--model opus", 1);
    second.delete(&a.id).unwrap();

    // stopped session: starting the role makes a new one, under a free name
    let next = new_assignment(&mut conn, wd, role().assignment(), false, None).unwrap();
    assert_ne!(next.id, a.id);
    assert_eq!(next.name, "Reviewer (2)");

    // pin: an ad-hoc session joins a role
    let adhoc = NewAssignment {
        name: "quick-1".into(),
        agent: "claude-probe".into(),
        adhoc: true,
        ..Default::default()
    };
    let q = new_assignment(&mut conn, wd, adhoc, false, None).unwrap();
    let patch = AssignmentPatch {
        adhoc: Some(false),
        role: Some("r2".into()),
        ..Default::default()
    };
    let pinned = update_assignment(&mut conn, wd, &q.id, patch).unwrap();
    assert_eq!((pinned.role.as_str(), pinned.adhoc), ("r2", false));
}

#[test]
fn roles_are_edited_through_the_daemon() {
    use protoagent_core::client::daemon::{role_delete, role_mark_run, role_save, role_star};
    let home = common::temp_home("pa-role-rpc");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = proj.to_str().unwrap();
    let mut conn = Connection::connect_to(&sock).unwrap();

    let id = role_save(
        &mut conn,
        wd,
        &Role {
            name: "Builder".into(),
            agent: "claude".into(),
            ..Default::default()
        },
    )
    .unwrap();
    role_star(&mut conn, wd, &id).unwrap();
    role_mark_run(&mut conn, wd, &id).unwrap();
    let saved = roles::load(wd).into_iter().find(|r| r.id == id).unwrap();
    assert!(saved.star && !saved.last_run_at.is_empty());

    role_delete(&mut conn, wd, &id).unwrap();
    assert!(roles::load(wd).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn budget_is_edited_through_the_daemon() {
    use protoagent_core::client::daemon::budget_set;
    let home = common::temp_home("pa-budget-rpc");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = proj.to_str().unwrap();
    let mut conn = Connection::connect_to(&sock).unwrap();

    budget_set(&mut conn, wd, "claude", "1024M", "1280M").unwrap();
    let f = std::fs::read_to_string(proj.join(".protoagent/agents.d/budget-claude.toml")).unwrap();
    assert!(f.contains("1024M") && f.contains("1280M"), "{f}");
    let _ = std::fs::remove_dir_all(&home);
}
