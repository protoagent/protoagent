//! Moving a session between nodes: two daemons on two homes and sockets, as a client sees a
//! remote node and the local one. The source runs a "Claude" (file-glob profile) in a worktree
//! that is dirty and ahead of origin; the move carries the conversation (bigger than one
//! chunk) and the branch, resumes it on the target and marks the source.
//! Separate file: the git identity is set in the process env.

mod common;

use common::wait_for;
use protoagent_core::client::daemon::{new_assignment, open_assignment, project};
use protoagent_core::client::moves::{move_session, plan, project_for_remote, MoveReq};
use protoagent_core::detect::claude_dir;
use protoagent_core::store::Store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NewAssignment, Status, MOVE_CHUNK};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn git(dir: &Path, args: &[&str]) -> String {
    // via `output()`: the Managers' reapers run in this process and would steal the child
    let out = protoagent_sys::output(
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args),
    )
    .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A daemon on `home/daemon.sock`, and a `cl` profile for `project` whose conversations live
/// under `home/claude`; its resume records the session id in `home/resumed`.
fn node(home: &Path) -> (Arc<Manager>, PathBuf) {
    let m = Arc::new(Manager::new(home.to_path_buf(), std::process::id() as i32));
    m.start_background_tasks();
    let sock = home.join("daemon.sock");
    common::listen(&m, &sock);
    (m, sock)
}

fn profile(home: &Path, project: &Path) {
    let agents = project.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    let toml = format!(
        "name = \"cl\"\nlaunch = \"sleep 100\"\nresume = \"echo {{session_id}} > {}; sleep 100\"\n\n\
         [detect]\nkind = \"file-glob\"\ndir = \"{}/claude/{{dir_dash}}\"\n",
        home.join("resumed").display(),
        home.display()
    );
    std::fs::write(agents.join("cl.toml"), toml).unwrap();
}

#[test]
fn a_session_moves_with_its_conversation_and_branch() {
    for (k, v) in [
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@t"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@t"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ] {
        std::env::set_var(k, v);
    }
    let root = std::fs::canonicalize(common::temp_home("pa-move")).unwrap();
    let (a_home, b_home) = (root.join("a"), root.join("b"));
    for h in [&a_home, &b_home] {
        std::fs::create_dir_all(h.join("logs")).unwrap();
    }

    // origin, the source's checkout and the target's clone of it
    let origin = root.join("origin.git");
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README"), "hi\n").unwrap();
    git(&seed, &["add", "README"]);
    git(&seed, &["commit", "-q", "-m", "init"]);
    git(&seed, &["push", "-q", origin.to_str().unwrap(), "main"]);
    let src_repo = a_home.join("proj");
    let dst_repo = b_home.join("proj");
    for r in [&src_repo, &dst_repo] {
        git(
            &root,
            &["clone", "-q", origin.to_str().unwrap(), r.to_str().unwrap()],
        );
    }
    profile(&a_home, &src_repo);
    profile(&b_home, &dst_repo);

    let (a_mgr, a_sock) = node(&a_home);
    let (b_mgr, b_sock) = node(&b_home);
    let mut src = Connection::connect_to(&a_sock).unwrap();
    let mut dst = Connection::connect_to(&b_sock).unwrap();
    let src_wd = src_repo.to_str().unwrap().to_string();
    let dst_wd = dst_repo.to_str().unwrap().to_string();

    let spec = NewAssignment {
        name: "Fix tests".into(),
        agent: "cl".into(),
        agent_session_id: "sid-1".into(),
        worktree: true,
        ..Default::default()
    };
    let a = new_assignment(&mut src, &src_wd, spec, false, None).unwrap();
    // the conversation, past one chunk, and a subagent's transcript beside it
    let convo = claude_dir(
        &format!("{}/claude/{{dir_dash}}", a_home.display()),
        &a.worktree,
    );
    std::fs::create_dir_all(convo.join("sid-1/subagents")).unwrap();
    let big = "{\"type\":\"user\"}\n".repeat(MOVE_CHUNK / 8);
    std::fs::write(convo.join("sid-1.jsonl"), &big).unwrap();
    std::fs::write(convo.join("sid-1/subagents/agent-x.jsonl"), "{}\n").unwrap();
    // a commit ahead of origin, then uncommitted work
    let wt = Path::new(&a.worktree);
    std::fs::write(wt.join("ahead.txt"), "ahead\n").unwrap();
    git(wt, &["add", "ahead.txt"]);
    git(wt, &["commit", "-q", "-m", "ahead"]);
    std::fs::write(wt.join("dirty.txt"), "wip\n").unwrap();
    open_assignment(&mut src, &src_wd, &a.id).unwrap();

    let p = plan(&mut src, &src_wd, &a.id, "gpu").unwrap();
    assert_eq!((p.branch.as_str(), p.dirty), (a.branch.as_str(), true));
    assert!(p.bytes > MOVE_CHUNK as u64, "{p:?}");
    // the target finds its project by the same origin, once it is among its recents
    assert_eq!(project_for_remote(&mut dst, &p.remote).unwrap(), None);
    protoagent_core::store::project_init(&dst_wd, "proj", "").unwrap();
    project(&mut dst, &dst_wd, true, false).unwrap();
    assert_eq!(
        project_for_remote(&mut dst, &p.remote).unwrap(),
        Some(dst_wd.clone())
    );

    let m = MoveReq {
        workdir: &src_wd,
        key: &a.id,
        dest: &dst_wd,
        from: "gpu",
        to: "mac",
    };
    let mut phases = Vec::new();
    let moved = move_session(&mut src, &mut dst, &m, |ph| phases.push(ph)).unwrap();
    assert!(
        phases.len() >= 4,
        "packing, copying in chunks, starting: {phases:?}"
    );

    // the branch arrived with the commit ahead and the WIP one, in a worktree of the target
    assert_eq!(moved.branch, a.branch);
    let dwt = Path::new(&moved.worktree);
    assert!(
        dwt.starts_with(b_home.join("proj-wt")),
        "{}",
        moved.worktree
    );
    assert_eq!(
        std::fs::read_to_string(dwt.join("dirty.txt")).unwrap(),
        "wip\n"
    );
    assert!(dwt.join("ahead.txt").exists());
    assert_eq!(git(dwt, &["log", "-1", "--format=%s"]), "WIP: moved to mac");
    // the conversation sits under the target's cwd, and the agent resumed it
    let dconvo = claude_dir(
        &format!("{}/claude/{{dir_dash}}", b_home.display()),
        &moved.worktree,
    );
    assert_eq!(
        std::fs::read_to_string(dconvo.join("sid-1.jsonl")).unwrap(),
        big
    );
    assert!(dconvo.join("sid-1/subagents/agent-x.jsonl").exists());
    wait_for("resume on the target", Duration::from_secs(10), || {
        std::fs::read_to_string(b_home.join("resumed")).is_ok_and(|s| s.trim() == "sid-1")
    });
    assert_eq!(moved.agent_session_id, "sid-1");
    assert!(moved.moved_to.is_empty());

    // the source is stopped and marked; its package goes with the next export's cleanup
    let left = Store::open_in(&a_home, &src_wd)
        .unwrap()
        .get(&a.id)
        .unwrap();
    assert_eq!(left.moved_to, "mac");
    let st = a_mgr.reg.get(&a.id).unwrap().status();
    assert_ne!(st, Status::Running);
    // moving it again: the branch is checked out in the first copy's worktree, so git
    // refuses, before a conversation or an assignment is written
    let err = move_session(&mut src, &mut dst, &m, |_| {}).unwrap_err();
    assert!(
        format!("{err:#}").contains("branch pa/fix-tests"),
        "{err:#}"
    );
    assert_eq!(
        Store::open_in(&b_home, &dst_wd)
            .unwrap()
            .list()
            .unwrap()
            .len(),
        1
    );

    for (mgr, id) in [(&a_mgr, &a.id), (&b_mgr, &moved.id)] {
        let _ = mgr.delete(id);
    }
    let _ = std::fs::remove_dir_all(&root);
}
