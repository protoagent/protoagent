//! The reaper thread waits on any child; `manager::output()` children must still be reaped by
//! their own wait, not stolen (which used to fail the Command with ECHILD).

use protoagent_daemon::manager::{output, Manager};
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
