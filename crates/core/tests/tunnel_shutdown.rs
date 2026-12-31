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

#[test]
fn cold_start_unreachable_parks_offline_without_retrying() {
    use protoagent_core::client::nodes::NodeState;
    let _path_guard_lock = PATH_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("pa-tunnel-cold-offline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _rm = RmDir(dir.clone());
    let home = dir.join("home");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();

    let probe_count = dir.join("probe.count");
    let ssh_path = bin.join("ssh");
    let script = format!(
        r#"#!/bin/sh
echo 1 >> '{count}'
echo "ssh: connect to host example-host port 22: No route to host" >&2
exit 255
"#,
        count = probe_count.display()
    );
    std::fs::write(&ssh_path, script).unwrap();
    std::fs::set_permissions(&ssh_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _path = PathGuard::prepend(&bin);
    let node = Node {
        id: "cold-node".into(),
        host: "example-host".into(),
        socket: "/tmp/unused.sock".into(),
        ..Default::default()
    };
    let tunnel = Tunnel::start(&home, node, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let NodeState::Offline { last_seen, error } = tunnel.state() {
            assert_eq!(last_seen, 0);
            assert!(error.contains("No route to host"), "{error}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected Offline, got {:?}",
            tunnel.state()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let count_of = || {
        std::fs::read_to_string(&probe_count)
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert_eq!(count_of(), 1, "cold start should attempt once");
    let wait_t0 = Instant::now();
    assert_eq!(
        tunnel.wait_connected(Duration::from_secs(30)),
        Err(NodeState::Offline {
            error: "ssh: connect to host example-host port 22: No route to host".into(),
            last_seen: 0,
        })
    );
    assert!(
        wait_t0.elapsed() < Duration::from_secs(2),
        "wait_connected must fail fast on Offline instead of waiting 30s"
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(count_of(), 1, "offline node must not retry on its own");

    tunnel.retry_now();
    let retry_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if count_of() == 2 && matches!(tunnel.state(), NodeState::Offline { last_seen: 0, .. }) {
            break;
        }
        assert!(
            Instant::now() < retry_deadline,
            "expected manual retry to run once and park again (count={}, state={:?})",
            count_of(),
            tunnel.state()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(tunnel);
}

#[test]
fn live_drop_retries_once_then_parks_offline() {
    use protoagent_core::client::nodes::NodeState;
    let _path_guard_lock = PATH_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("pa-tunnel-live-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _rm = RmDir(dir.clone());
    let home = dir.join("home");
    let bin = dir.join("bin");
    std::fs::create_dir_all(home.join("nodes")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();

    // Serve a minimal protocol Hello handshake on the tunnel's local socket so the tunnel
    // reaches Connected without spawning a full daemon binary.
    let sock = home.join("nodes").join("drop-node.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let alive_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let server_flag = alive_flag.clone();
    let _server = std::thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        while server_flag.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    s.set_nonblocking(false).ok();
                    if protoagent_protocol::read_json::<_, protoagent_protocol::Hello>(&mut s)
                        .is_ok()
                    {
                        let ack = protoagent_protocol::HelloAck {
                            proto: protoagent_protocol::PROTO_VERSION,
                            server: "fake".into(),
                            caps: Some(Vec::new()),
                        };
                        let _ = protoagent_protocol::write_json(&mut s, &ack);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });

    let probe_count = dir.join("probe.count");
    let ssh_path = bin.join("ssh");
    let script = format!(
        r#"#!/bin/sh
echo 1 >> '{count}'
echo "ssh: connect to host example-host port 22: No route to host" >&2
exit 255
"#,
        count = probe_count.display()
    );
    std::fs::write(&ssh_path, script).unwrap();
    std::fs::set_permissions(&ssh_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let _path = PathGuard::prepend(&bin);
    let node = Node {
        id: "drop-node".into(),
        host: "example-host".into(),
        socket: "/tmp/unused.sock".into(),
        ..Default::default()
    };
    let tunnel = Tunnel::start(&home, node, false);
    tunnel
        .wait_connected(Duration::from_secs(5))
        .expect("connected via fake local socket");

    // Take the fake node down and trigger a tunnel failure (`was_up = true` -> follow_shared drop).
    alive_flag.store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_file(&sock);
    let mut saw_reconnecting = false;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match tunnel.state() {
            NodeState::Reconnecting { attempt, .. } => {
                assert_eq!(attempt, 1);
                saw_reconnecting = true;
            }
            NodeState::Offline { last_seen, .. } => {
                assert!(
                    saw_reconnecting,
                    "expected one grace Reconnecting before Offline"
                );
                assert!(last_seen > 0, "expected last_seen to be recorded");
                break;
            }
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "expected Offline after single grace retry, got {:?} (saw_reconnecting={saw_reconnecting})",
            tunnel.state()
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let count_of = || {
        std::fs::read_to_string(&probe_count)
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert_eq!(
        count_of(),
        1,
        "expected exactly one grace SSH probe after drop"
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        count_of(),
        1,
        "must stay quiet in Offline after grace retry fails"
    );

    tunnel.retry_now();
    let retry_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if count_of() == 2
            && matches!(tunnel.state(), NodeState::Offline { last_seen, .. } if last_seen > 0)
        {
            break;
        }
        assert!(
            Instant::now() < retry_deadline,
            "expected manual retry to invoke ssh once more (count={}, state={:?})",
            count_of(),
            tunnel.state()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(tunnel);
}
