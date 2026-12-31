//! Regression tests for `Tunnel::drop` cancelling an in-flight `nodes::probe` or live
//! `ssh -N` tunnel promptly even after a backlog of `retry_now` calls. Isolated binary so
//! prepending a fake `ssh` to `PATH` cannot affect other unit tests running in parallel.

use protoagent_core::client::nodes::Node;
use protoagent_core::client::tunnel::Tunnel;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static PATH_LOCK: Mutex<()> = Mutex::new(());

struct RmDir(PathBuf);

impl Drop for RmDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct PathGuard {
    prev: OsString,
}

impl PathGuard {
    fn prepend(bin: &Path) -> Self {
        let prev = std::env::var_os("PATH").unwrap_or_default();
        let next = format!("{}:{}", bin.display(), prev.to_string_lossy());
        std::env::set_var("PATH", next);
        Self { prev }
    }
}

impl Drop for PathGuard {
    fn drop(&mut self) {
        std::env::set_var("PATH", &self.prev);
    }
}

fn alive(pid: i32) -> bool {
    protoagent_sys::proc_info(pid).is_some_and(|p| !p.zombie)
}

fn wait_for_pid(pid_file: &Path, label: &str) -> i32 {
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(raw) = std::fs::read_to_string(pid_file) {
            if let Ok(p) = raw.trim().parse::<i32>() {
                return p;
            }
        }
        assert!(Instant::now() < wait_deadline, "{label} did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn drop_cancels_hung_probe_and_ignores_retry_backlog() {
    let _path_guard_lock = PATH_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("pa-tunnel-shutdown-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _rm = RmDir(dir.clone());
    let home = dir.join("home");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();

    let pid_file = dir.join("probe.pid");
    let ssh_path = bin.join("ssh");
    let script = format!(
        r#"#!/bin/sh
for a in "$@"; do
  [ "$a" = -N ] && exit 1
done
echo $$ > '{pid}'
exec sleep 30
"#,
        pid = pid_file.display()
    );
    std::fs::write(&ssh_path, script).unwrap();
    std::fs::set_permissions(&ssh_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _path = PathGuard::prepend(&bin);

    let node = Node {
        id: "hung-node".into(),
        host: "example-host".into(),
        socket: "/tmp/unused.sock".into(),
        ..Default::default()
    };
    let tunnel = Tunnel::start(&home, node, false);
    let pid = wait_for_pid(&pid_file, "fake ssh probe");

    for _ in 0..25 {
        tunnel.retry_now();
    }

    let t0 = Instant::now();
    drop(tunnel);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "Tunnel::drop took too long: {elapsed:?}"
    );
    assert!(
        !alive(pid),
        "fake ssh probe process {pid} should be terminated on drop"
    );
}

#[test]
fn drop_kills_live_ssh_tunnel_promptly_after_retry_backlog() {
    let _path_guard_lock = PATH_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("pa-tunnel-shutdown-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _rm = RmDir(dir.clone());
    let home = dir.join("home");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();

    let pid_file = dir.join("tunnel.pid");
    let probe_count = dir.join("probe.count");
    let ssh_path = bin.join("ssh");
    let script = format!(
        r#"#!/bin/sh
for a in "$@"; do
  if [ "$a" = -N ]; then
    echo $$ > '{pid}'
    exec sleep 30
  fi
done
echo 1 >> '{count}'
printf '{{"socket":"/tmp/unused.sock","proto":{proto},"version":"0.8.31"}}\n'
"#,
        pid = pid_file.display(),
        count = probe_count.display(),
        proto = protoagent_protocol::PROTO_VERSION
    );
    std::fs::write(&ssh_path, script).unwrap();
    std::fs::set_permissions(&ssh_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _path = PathGuard::prepend(&bin);

    let node = Node {
        id: "live-node".into(),
        host: "example-host".into(),
        socket: "/tmp/unused.sock".into(),
        ..Default::default()
    };
    let tunnel = Tunnel::start(&home, node, false);
    let pid = wait_for_pid(&pid_file, "fake ssh -N tunnel");

    for _ in 0..25 {
        tunnel.retry_now();
    }

    let t0 = Instant::now();
    drop(tunnel);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "Tunnel::drop took too long: {elapsed:?}"
    );
    assert!(
        !alive(pid),
        "fake ssh -N process {pid} should be terminated on drop"
    );
    let probes = std::fs::read_to_string(&probe_count)
        .unwrap_or_default()
        .lines()
        .count();
    assert!(
        probes <= 3,
        "expected stop to preempt retry backlog without probe loop, got {probes} probes"
    );
}
