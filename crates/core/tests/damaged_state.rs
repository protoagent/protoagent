//! A state file cut short by a crash or a power cut is set aside as `<file>.bad`, never
//! silently replaced by an empty one. Separate file: PROTOAGENT_HOME is process-global.

use protoagent_core::store::{Assignment, Store};

#[test]
fn damaged_index_is_kept_aside_not_overwritten() {
    let home = std::env::temp_dir().join(format!("pa-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let idx = home.join("index.json");
    let damaged = br#"{"version": 1, "assignments": [{"id": "old1""#;
    std::fs::write(&idx, damaged).unwrap();

    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Store::open(proj.to_str().unwrap()).unwrap();
    let a = Assignment {
        id: "beef01".into(),
        name: "n".into(),
        agent: "claude".into(),
        workdir: proj.to_string_lossy().to_string(),
        ..Default::default()
    };
    store.save(&a).unwrap();

    // the damaged bytes survive for recovery, the new index is valid and has the new entry
    assert_eq!(std::fs::read(home.join("index.json.bad")).unwrap(), damaged);
    let new: serde_json::Value = serde_json::from_slice(&std::fs::read(&idx).unwrap()).unwrap();
    assert_eq!(new["assignments"][0]["id"], "beef01");
    // a missing file is just missing — nothing set aside
    assert!(
        protoagent_core::paths::read_json_or_set_aside::<serde_json::Value>(
            &home.join("nope.json")
        )
        .is_none()
    );
    assert!(!home.join("nope.json.bad").exists());
    let _ = std::fs::remove_dir_all(&home);
}
