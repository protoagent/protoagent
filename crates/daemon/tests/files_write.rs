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

#[test]
fn git_status_revert_regex_search_and_replace_over_socket() {
    let home = common::temp_home("pa-git-replace-e2e");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);

    let work = home.join("repo");
    std::fs::create_dir_all(work.join("src")).unwrap();
    let app_rs = work.join("src/app.rs");
    let readme = work.join("README.md");
    std::fs::write(&app_rs, "let val_1 = 1;\nlet val_2 = 2;\n").unwrap();
    std::fs::write(&readme, "val_1 in docs\n").unwrap();

    // Initialize git repo and commit baseline
    let git = |args: &[&str]| {
        // via `output()`: the Manager's reaper runs in this process and would steal the child
        let out = protoagent_sys::output(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(args),
        )
        .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@protoagent.dev"]);
    git(&["config", "user.name", "Protoagent Test"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "initial"]);

    // Modify tracked file and create an untracked file
    std::fs::write(&app_rs, "let val_1 = 10;\nlet val_2 = 20;\n").unwrap();
    let new_rs = work.join("src/new.rs");
    std::fs::write(&new_rs, "pub const X: i32 = 1;\n").unwrap();

    let mut conn = Connection::connect_to(&sock).unwrap();
    let work_str = work.to_string_lossy().to_string();
    let app_canon = std::fs::canonicalize(&app_rs)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let new_canon = std::fs::canonicalize(&new_rs)
        .unwrap()
        .to_string_lossy()
        .to_string();

    // 1. GitRepoStatus over socket reports Modified and Untracked files
    let st = conn.git_repo_status(&work_str).unwrap();
    assert_eq!(
        st.entries.get(&app_canon),
        Some(&protoagent_protocol::GitFileStatus::Modified)
    );
    assert_eq!(
        st.entries.get(&new_canon),
        Some(&protoagent_protocol::GitFileStatus::Untracked)
    );

    // 2. SearchFiles with regex + glob include over socket matches only *.rs
    let hits = conn
        .search_files_opts(&work_str, r"val_\d+", true, true, "*.rs", 0)
        .unwrap();
    assert_eq!(hits.matches.len(), 2);
    assert!(hits.matches.iter().all(|m| m.path.ends_with("app.rs")));

    // 3. ReplaceInFiles over socket atomically replaces *.rs and leaves README.md intact
    let rep = conn
        .replace_in_files(
            &work_str,
            r"val_(\d+)",
            "num_$1",
            true,
            true,
            "*.rs",
            vec![],
        )
        .unwrap();
    assert_eq!(rep.files_changed, 1);
    assert_eq!(rep.replacements, 2);
    assert_eq!(
        std::fs::read_to_string(&app_rs).unwrap(),
        "let num_1 = 10;\nlet num_2 = 20;\n"
    );
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), "val_1 in docs\n");

    // 4. GitRevertFile over socket refuses untracked files and reverts tracked files to HEAD
    assert!(conn.git_revert_file(new_rs.to_str().unwrap()).is_err());
    conn.git_revert_file(app_rs.to_str().unwrap()).unwrap();
    assert_eq!(
        std::fs::read_to_string(&app_rs).unwrap(),
        "let val_1 = 1;\nlet val_2 = 2;\n"
    );
    let st_after = conn.git_repo_status(&work_str).unwrap();
    assert!(!st_after.entries.contains_key(&app_canon));
}
