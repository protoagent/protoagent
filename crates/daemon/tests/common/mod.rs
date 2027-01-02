//! Helpers shared by the daemon integration tests (`mod common;` in each test file).
// Each test binary uses only some of these.
#![allow(dead_code)]

use protoagent_daemon::manager::Manager;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A fresh `$TMPDIR/<prefix>-<pid>` with an empty `logs/`.
pub fn temp_home(prefix: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("{prefix}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    home
}

/// Serves `manager` on `sock` via the daemon's `tokio` Unix socket server.
pub fn listen(manager: &Arc<Manager>, sock: &Path) {
    let listener = UnixListener::bind(sock).unwrap();
    let manager = Arc::clone(manager);
    std::thread::spawn(move || {
        let _ = protoagent_daemon::server::serve_listener(manager, listener);
    });
}

pub fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn rss_kb() -> u64 {
    protoagent_sys::proc_info(std::process::id() as i32)
        .expect("own process is readable")
        .rss_kb
}

/// The real `protoagentd` on `home`, like `client::spawn_daemon`: own process group, stderr to
/// daemon.err. Clients spawn the daemon found next to their own executable; a test executable
/// lives in `target/*/deps`, so tests spawn `CARGO_BIN_EXE_protoagentd` instead.
pub fn spawn_daemon(home: &Path) -> Child {
    let err = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.err"))
        .unwrap();
    // Spawns an isolated `protoagentd` daemon process under test (not a child of an in-process reaper).
    #[allow(clippy::disallowed_methods)]
    Command::new(env!("CARGO_BIN_EXE_protoagentd"))
        .env("PROTOAGENT_HOME", home)
        .env_remove("PROTOAGENT_RESUME_ON_START")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .process_group(0)
        .spawn()
        .unwrap()
}
