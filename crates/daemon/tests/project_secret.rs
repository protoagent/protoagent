//! End-to-end test for `Request::SetProjectSecret`: atomic `0600` writes, comment preservation,
//! invalid input rejection, clearing keys, and verifying secret values never travel back over the wire.

mod common;

use protoagent_core::client::daemon::{project, projects, set_project_secret};
use protoagent_core::store::Store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[test]
fn project_secret_set_clear_and_never_leaks_over_wire() {
    let home = common::temp_home("pa-secret-e2e");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);

    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let wd = std::fs::canonicalize(&proj)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let wd = wd.as_str();
    protoagent_core::store::project_init(wd, "Proj", "a test").unwrap();
    Store::open_in(&home, wd).unwrap();
    let env_path = proj.join(".env.proto");
    std::fs::write(&env_path, "# header comment\nOTHER_KEY=keep\n").unwrap();

    let mut conn = Connection::connect_to(&sock).unwrap();

    // Set LINEAR_API_KEY
    let after_set = set_project_secret(&mut conn, wd, "LINEAR_API_KEY", Some("lin_super_secret"))
        .expect("set_project_secret succeeds");
    let set_json = serde_json::to_string(&after_set).unwrap();
    assert!(!set_json.contains("lin_super_secret"));
    assert!(
        after_set
            .iter()
            .find(|i| i.id == "linear")
            .unwrap()
            .configured
    );
    let custom = after_set.iter().find(|i| i.id == "custom").unwrap();
    assert!(custom
        .keys
        .iter()
        .any(|k| k.key == "OTHER_KEY" && k.configured));

    let mode = std::fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let raw = std::fs::read_to_string(&env_path).unwrap();
    assert!(raw.contains("# header comment"));
    assert!(raw.contains("OTHER_KEY=keep"));
    assert!(raw.contains("LINEAR_API_KEY=lin_super_secret"));

    // Snapshot reports configured without leaking secret value
    let snap = project(&mut conn, wd, true, false).expect("project snapshot");
    let snap_json = serde_json::to_string(&snap).unwrap();
    assert!(!snap_json.contains("lin_super_secret"));
    assert!(
        snap.config
            .integrations
            .iter()
            .find(|i| i.id == "linear")
            .unwrap()
            .configured
    );

    // Projects summary marks has_tokens
    let list = projects(&mut conn).expect("projects list");
    assert!(list
        .iter()
        .any(|p| p.path.ends_with("proj") && p.has_tokens));

    // Invalid keys and newline values are rejected
    assert!(set_project_secret(&mut conn, wd, "bad-key", Some("x")).is_err());
    assert!(set_project_secret(&mut conn, wd, "", Some("x")).is_err());
    assert!(set_project_secret(&mut conn, wd, "1BAD", Some("x")).is_err());
    assert!(set_project_secret(&mut conn, wd, "LINEAR_API_KEY", Some("a\nb")).is_err());

    // Clear LINEAR_API_KEY preserves header and unrelated keys
    let after_clear =
        set_project_secret(&mut conn, wd, "LINEAR_API_KEY", None).expect("clear succeeds");
    assert!(
        !after_clear
            .iter()
            .find(|i| i.id == "linear")
            .unwrap()
            .configured
    );
    let raw_after = std::fs::read_to_string(&env_path).unwrap();
    assert!(raw_after.contains("# header comment"));
    assert!(raw_after.contains("OTHER_KEY=keep"));
    assert!(!raw_after.contains("LINEAR_API_KEY"));

    let _ = std::fs::remove_dir_all(&home);
}
