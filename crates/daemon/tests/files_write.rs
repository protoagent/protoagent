//! End-to-end tests of `Request::WriteFile` over a real daemon unix socket:
//! atomic write + read round-trip, permission preservation, optimistic concurrency conflict
//! (`ERR_CONFLICT`), force overwrite, and symlink target writes.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::is_conflict;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

#[test]
fn write_file_roundtrip_conflict_and_force_over_socket() {
    let home = common::temp_home("pa-write-file-e2e");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);

    let work = home.join("proj");
    std::fs::create_dir_all(&work).unwrap();
    let cfg = work.join("settings.toml");
    let cfg_str = cfg.to_string_lossy().to_string();

    let mut conn = Connection::connect_to(&sock).unwrap();

    // 1. Write new file and read it back via ReadFile
    let e1 = conn
        .write_file(&cfg_str, b"theme = \"b4\"\n", None)
        .unwrap();
    assert_eq!(e1.size, 13);
    let mut read_back = Vec::new();
    conn.read_file(&cfg_str, &mut read_back).unwrap();
    assert_eq!(read_back, b"theme = \"b4\"\n");

    // 2. Custom permissions survive overwrite with matching mtime
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o750)).unwrap();
    let st = conn.stat_file(&cfg_str).unwrap();
    let e2 = conn
        .write_file(
            &cfg_str,
            b"theme = \"b4\"\nwrap = true\n",
            Some(st.mtime_ms),
        )
        .unwrap();
    assert_eq!(e2.mode & 0o777, 0o750);

    // 3. Stale expected_mtime_ms returns machine-readable ERR_CONFLICT without overwriting
    let err = conn
        .write_file(&cfg_str, b"stale", Some(e2.mtime_ms - 5_000))
        .expect_err("stale mtime must fail with conflict");
    assert!(is_conflict(&err), "expected conflict error, got: {err:#}");
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "theme = \"b4\"\nwrap = true\n"
    );

    // 4. Force overwrite (`expected_mtime_ms = None`) succeeds
    let e3 = conn.write_file(&cfg_str, b"forced = true\n", None).unwrap();
    assert_eq!(e3.size, 14);
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "forced = true\n");

    // 5. Writing through a symlink updates its target and keeps the symlink intact
    let link = work.join("active.toml");
    std::os::unix::fs::symlink(&cfg, &link).unwrap();
    let link_str = link.to_string_lossy().to_string();
    let _ = conn.write_file(&link_str, b"via_link = 1\n", None).unwrap();
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "via_link = 1\n");

    // 6. New daemon reports write_file capability and serves find_files / search_files / git_file_diff
    assert!(conn.supports_write_file());
    let found = conn.find_files(work.to_str().unwrap(), 0).unwrap();
    assert!(found.files.iter().any(|f| f == "settings.toml"));

    let search = conn
        .search_files(work.to_str().unwrap(), "via_link", true, 0)
        .unwrap();
    assert_eq!(search.matches.len(), 1);
    assert_eq!(search.matches[0].line, 1);

    let git_diff = conn.git_file_diff(&cfg_str).unwrap();
    assert!(!git_diff.tracked);
}
