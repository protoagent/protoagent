//! `NewAssignment::worktree`: the agent runs in its own git worktree on `pa/<slug>`; delete
//! removes the worktree only when nothing in it can be lost and always keeps the branch.

mod common;

use protoagent_core::client::daemon::{delete_assignment, new_assignment};
use protoagent_core::store::Store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use std::path::Path;
use std::sync::Arc;

fn git(dir: &Path, args: &[&str]) -> String {
    // via `output()`: the Manager's reaper runs in this process and would steal the child
    let out = protoagent_sys::output(
        std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(dir)
            .args(args),
    )
    .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn worktree_per_assignment() {
    let home = common::temp_home("pa-worktree");
    let home = std::fs::canonicalize(&home).unwrap();
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    // the probe records its cwd outside any worktree, so the worktree itself stays clean
    let cwd_file = home.join("cwd.txt");
    let profile = format!(
        "name = \"probe\"\nlaunch = \"pwd > {}; sleep 100\"\n\n[detect]\nkind = \"none\"\n",
        cwd_file.display()
    );
    let setup = |dir: &Path| {
        let agents = dir.join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("probe.toml"), &profile).unwrap();
    };
    let spec = |name: &str| NewAssignment {
        name: name.into(),
        agent: "probe".into(),
        worktree: true,
        ..Default::default()
    };
    let mut conn = Connection::connect_to(&sock).unwrap();

    // not a git repository: a clear error, nothing written
    let plain = home.join("plain");
    setup(&plain);
    let plain = plain.to_str().unwrap().to_string();
    let err = new_assignment(&mut conn, &plain, spec("job"), false, None).unwrap_err();
    assert!(
        format!("{err:#}").contains("not in a git repository"),
        "{err:#}"
    );
    assert!(Store::open_in(&home, &plain)
        .unwrap()
        .list()
        .unwrap()
        .is_empty());

    let repo = home.join("repo");
    setup(&repo);
    std::fs::write(repo.join("README"), "hi\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let wd = repo.to_str().unwrap().to_string();
    let store = Store::open_in(&home, &wd).unwrap();

    // new: a worktree on pa/<slug> next to the repo; the agent runs there
    let a = new_assignment(&mut conn, &wd, spec("Fix tests"), true, None).unwrap();
    let wt = home.join("repo-wt").join("fix-tests");
    assert_eq!(a.worktree, wt.to_str().unwrap());
    assert_eq!(a.branch, "pa/fix-tests");
    assert_eq!(a.workdir, wd, "the assignment stays in the project");
    assert_eq!(store.get(&a.id).unwrap().branch, "pa/fix-tests");
    assert_eq!(git(&wt, &["branch", "--show-current"]), "pa/fix-tests");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::fs::read_to_string(&cwd_file)
        .unwrap_or_default()
        .trim()
        != a.worktree
    {
        assert!(
            std::time::Instant::now() < deadline,
            "agent did not start in the worktree"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // the session reports the worktree as its cwd: the watchdog and detection key on it (#213)
    let info = manager.reg.get(&a.id).unwrap().snapshot();
    assert_eq!(info.cwd(), a.worktree);

    // delete clean: the worktree goes, the branch stays
    let gone = delete_assignment(&mut conn, &wd, &a.id).unwrap();
    assert!(gone.worktree.is_empty(), "removed: {gone:?}");
    assert!(!wt.exists());
    git(&repo, &["rev-parse", "--verify", "refs/heads/pa/fix-tests"]);

    // the kept branch blocks the slug: the same name gets the id appended
    let again = new_assignment(&mut conn, &wd, spec("Fix tests"), false, None).unwrap();
    assert_eq!(again.branch, format!("pa/fix-tests-{}", again.id));

    // delete dirty: kept and reported
    let dirty = new_assignment(&mut conn, &wd, spec("dirty"), false, None).unwrap();
    std::fs::write(Path::new(&dirty.worktree).join("notes.txt"), "work").unwrap();
    let gone = delete_assignment(&mut conn, &wd, &dirty.id).unwrap();
    assert_eq!(gone.worktree, dirty.worktree, "kept: {gone:?}");
    assert!(Path::new(&dirty.worktree).join("notes.txt").exists());
    assert!(
        store.get(&dirty.id).is_err(),
        "the assignment is deleted anyway"
    );

    // delete with commits only on its branch: kept too
    let done = new_assignment(&mut conn, &wd, spec("done"), false, None).unwrap();
    let dw = Path::new(&done.worktree);
    std::fs::write(dw.join("feature"), "x").unwrap();
    git(dw, &["add", "feature"]);
    git(dw, &["commit", "-q", "-m", "feature"]);
    let gone = delete_assignment(&mut conn, &wd, &done.id).unwrap();
    assert_eq!(gone.worktree, done.worktree, "kept: {gone:?}");
    assert!(dw.join("feature").exists());

    // two creates of one name at once: git runs outside the lock, yet each gets its own name
    // and worktree (the first one's name is reserved until it is saved)
    let twins: Vec<_> = (0..2)
        .map(|_| {
            let (sock, wd) = (sock.clone(), wd.clone());
            std::thread::spawn(move || {
                let mut c = Connection::connect_to(&sock).unwrap();
                let spec = NewAssignment {
                    name: "twin".into(),
                    agent: "probe".into(),
                    worktree: true,
                    unique_name: true,
                    ..Default::default()
                };
                new_assignment(&mut c, &wd, spec, false, None).unwrap()
            })
        })
        .collect();
    let mut names: Vec<String> = twins
        .into_iter()
        .map(|t| {
            let a = t.join().unwrap();
            assert!(Path::new(&a.worktree).is_dir(), "{a:?}");
            a.name
        })
        .collect();
    names.sort();
    assert_eq!(names, ["twin", "twin (2)"]);
}
