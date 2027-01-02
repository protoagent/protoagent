//! The reaper thread waits on any child; `protoagent_sys::output()` children must still be
//! reaped by their own wait, not stolen (which used to fail the Command with ECHILD).

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_sys::OwnCommand;
use std::sync::Arc;

#[test]
fn output_children_are_not_stolen_by_reaper() {
    let home = std::env::temp_dir().join(format!("pa-reaper-own-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                for _ in 0..50 {
                    let out = OwnCommand::new("true").output().expect("spawn true");
                    assert!(out.status.success(), "{out:?}");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().expect("worker panicked");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// Core runs git / gh inside the daemon too: they must not lose their child to the reaper (#359).
#[test]
fn core_git_children_are_not_stolen_by_reaper() {
    let home = std::env::temp_dir().join(format!("pa-reaper-core-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let repo = home.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |a: &[&str]| {
        OwnCommand::new("git")
            .arg("-C")
            .arg(&repo)
            .args(a)
            .output()
            .unwrap()
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    let manager = Manager::new(home.clone(), std::process::id() as i32);
    manager.start_background_tasks();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let repo = repo.clone();
            std::thread::spawn(move || {
                for _ in 0..30 {
                    let r = protoagent_core::github::repo_of(&repo);
                    assert_eq!(r, Some(("o".into(), "r".into())));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().expect("worker panicked");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// All `fs.rs` git subprocesses must go through `protoagent_sys::output` so the active
/// subreaper never steals their PIDs with `ECHILD` (#751).
#[test]
fn fs_git_children_are_not_stolen_by_reaper() {
    use protoagent_protocol::client::Connection;
    use protoagent_protocol::{GitRepoStatusResult, Request};

    let home = common::temp_home("pa-reaper-fs");
    let repo = home.join("repo");
    let sock = home.join("daemon.sock");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |a: &[&str]| {
        let out = OwnCommand::new("git")
            .arg("-C")
            .arg(&repo)
            .args(a)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {a:?}: {out:?}");
    };
    let a_path = repo.join("a.txt");
    let b_path = repo.join("b.txt");
    std::fs::write(&a_path, "line1\nline2\n").unwrap();
    std::fs::write(&b_path, "orig\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "a.txt", "b.txt"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "-m",
        "init",
    ]);
    std::fs::write(&a_path, "line1\nchanged\n").unwrap();
    std::fs::write(&b_path, "dirty\n").unwrap();

    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);

    let repo_s = repo.to_string_lossy().into_owned();
    let a_s = a_path.to_string_lossy().into_owned();
    let a_canon = std::fs::canonicalize(&a_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let sock = sock.clone();
            let repo_s = repo_s.clone();
            let a_s = a_s.clone();
            let a_canon = a_canon.clone();
            std::thread::spawn(move || {
                let mut conn = Connection::connect_to(&sock).expect("connect");
                for _ in 0..20 {
                    let found = conn.call(&Request::FindFiles {
                        root: repo_s.clone(),
                        limit: 0,
                    });
                    assert!(found.is_ok(), "find_files: {found:?}");
                    let diff = conn.git_file_diff(&a_s).expect("git_file_diff");
                    assert!(diff.tracked && diff.modified == 1, "{diff:?}");
                    let st_resp = conn
                        .call(&Request::GitRepoStatus {
                            root: repo_s.clone(),
                        })
                        .expect("git_repo_status");
                    let st: GitRepoStatusResult =
                        serde_json::from_value(st_resp.data.expect("status data")).unwrap();
                    assert!(st.entries.contains_key(&a_canon), "{st:?}");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().expect("worker panicked");
    }

    let mut conn = Connection::connect_to(&sock).expect("connect");
    conn.call(&Request::GitRevertFile {
        path: b_path.to_string_lossy().into_owned(),
    })
    .expect("git_revert_file");
    assert_eq!(std::fs::read_to_string(&b_path).unwrap(), "orig\n");

    conn.call(&Request::ProjectCreate {
        parent: home.to_string_lossy().into_owned(),
        name: "newproj".into(),
        desc: String::new(),
        init_git: true,
    })
    .expect("project_create");
    assert!(home.join("newproj/.git").exists());

    let _ = std::fs::remove_dir_all(&home);
}
