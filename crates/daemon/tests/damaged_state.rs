//! A damaged sessions.json is set aside on daemon start, not overwritten by the next persist.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;

#[test]
fn damaged_sessions_file_is_kept_aside() {
    let home = std::env::temp_dir().join(format!("pa-damaged-sessions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let sessions = protoagent_core::paths::sessions_file();
    let damaged = br#"[{"id": "a", "name": "x", "status": "runn"#;
    std::fs::write(&sessions, damaged).unwrap();

    let manager = Manager::new(home.clone(), std::process::id() as i32);
    assert!(manager.load_persisted().is_empty());
    manager.persist();

    let mut bad = sessions.clone().into_os_string();
    bad.push(".bad");
    assert_eq!(
        std::fs::read(bad).unwrap(),
        damaged,
        "damaged list kept for recovery"
    );
    let _ = std::fs::remove_dir_all(&home);
}
