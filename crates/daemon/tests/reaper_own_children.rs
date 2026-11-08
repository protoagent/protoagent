//! The reaper thread waits on any child; `protoagent_sys::output()` children must still be
//! reaped by their own wait, not stolen (which used to fail the Command with ECHILD).

use protoagent_daemon::manager::Manager;
use protoagent_sys::output;
use std::process::Command;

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
                    let out = output(&mut Command::new("true")).expect("spawn true");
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
    let git = |a: &[&str]| output(Command::new("git").arg("-C").arg(&repo).args(a)).unwrap();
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
