//! The home holds terminal logs and the daemon socket: only the user may enter it.
//! Separate file: PROTOAGENT_HOME is process-global.

use std::os::unix::fs::PermissionsExt;

#[test]
fn ensure_home_makes_the_home_private() {
    let home = std::env::temp_dir().join(format!("pa-home-perms-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("PROTOAGENT_HOME", &home);
    let mode = || std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;

    // fresh install
    protoagent_core::paths::ensure_home().unwrap();
    assert_eq!(mode(), 0o700);
    assert!(home.join("logs").is_dir());

    // existing install created with the old default 755
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
    protoagent_core::paths::ensure_home().unwrap();
    assert_eq!(mode(), 0o700);
    let _ = std::fs::remove_dir_all(&home);
}
