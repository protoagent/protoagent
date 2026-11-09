//! A state file cut short by a crash or a power cut is set aside as `<file>.bad`, never
//! silently replaced by an empty one.

use protoagent_core::paths::read_json_or_set_aside;

#[test]
fn damaged_state_is_kept_aside_not_overwritten() {
    let home = std::env::temp_dir().join(format!("pa-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let file = home.join("state.json");
    let damaged = br#"{"version": 1, "items": [{"id": "old1""#;
    std::fs::write(&file, damaged).unwrap();

    // the damaged bytes survive for recovery; the caller starts from its default
    assert!(read_json_or_set_aside::<serde_json::Value>(&file).is_none());
    assert_eq!(std::fs::read(home.join("state.json.bad")).unwrap(), damaged);
    assert!(!file.exists());
    // a missing file is just missing — nothing set aside
    assert!(read_json_or_set_aside::<serde_json::Value>(&home.join("nope.json")).is_none());
    assert!(!home.join("nope.json.bad").exists());
    let _ = std::fs::remove_dir_all(&home);
}
