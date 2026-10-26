//! Invariant 4 (PLAN §4.5.7): `kill -9` of the daemon → clients bring it back; sessions are
//! restored by policy (resume-on-start). Runs the real `protoagentd` binary. Clients spawn the
//! daemon found next to their own executable (`client::spawn_daemon`); a test executable lives
//! in `target/*/deps`, so the test spawns `CARGO_BIN_EXE_protoagentd` the same way instead.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_core::daemon::{new_assignment, open_assignment};
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NewAssignment, SessionInfo, Status};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Any live process in the agent's process group (the agent leads it: setsid on the PTY).
fn alive(pgid: i32) -> bool {
    std::fs::read_dir("/proc").unwrap().flatten().any(|e| {
        std::fs::read_to_string(e.path().join("stat"))
            .ok()
            .and_then(|s| {
                let f: Vec<&str> = s.rsplit_once(')')?.1.split_whitespace().collect();
                Some(f[0] != "Z" && f[2].parse() == Ok(pgid))
            })
            .unwrap_or(false)
    })
}

fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Like `client::spawn_daemon`: own process group, stderr to daemon.err.
fn spawn_daemon(home: &Path) -> Child {
    let err = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.err"))
        .unwrap();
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

fn session(name: &str) -> Option<SessionInfo> {
    let mut conn = Connection::connect().ok()?;
    conn.list().ok()?.into_iter().find(|s| s.name == name)
}

/// Whatever happens, no daemon and no agent outlives the test.
struct Cleanup {
    daemon: Option<Child>,
    agents: Vec<i32>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
        for &pid in &self.agents {
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

#[test]
fn daemon_kill9_is_restarted_and_resumes_running_sessions() {
    let home = std::env::temp_dir().join(format!("pa-inv-dkill9-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("sleeper.toml"),
        "name = \"sleeper\"\nlaunch = \"sleep 1000\"\nresume = \"sleep 1000\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = workdir.to_string_lossy().to_string();

    let mut cleanup = Cleanup {
        daemon: Some(spawn_daemon(&home)),
        agents: Vec::new(),
    };
    wait_for("daemon up", Duration::from_secs(10), Connection::available);
    let mut conn = Connection::connect().unwrap();
    let spec = NewAssignment {
        name: "job".into(),
        agent: "sleeper".into(),
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, false, None).unwrap();
    open_assignment(&mut conn, &wd, "job").unwrap();
    drop(conn);
    let before = session(&a.id).unwrap();
    assert_eq!(before.status, Status::Running);
    assert!(before.pid > 0);
    cleanup.agents.push(before.pid);

    // kill -9: no chance to save anything or stop the agent
    let daemon = cleanup.daemon.as_mut().unwrap();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    // the PTY master died with the daemon: the agent gets SIGHUP — no orphan to duplicate
    wait_for("old agent gone", Duration::from_secs(10), || {
        !alive(before.pid)
    });

    // a client finds no daemon and brings one up, as `connect_or_spawn` does
    assert!(!Connection::available(), "the killed daemon still answers");
    let t0 = Instant::now();
    cleanup.daemon = Some(spawn_daemon(&home));
    wait_for(
        "daemon back",
        Duration::from_secs(10),
        Connection::available,
    );
    let back = t0.elapsed();
    let mut after = None;
    wait_for("session resumed", Duration::from_secs(15), || {
        after = session(&a.id).filter(|s| s.status == Status::Running && s.pid > 0);
        after.is_some()
    });
    let after = after.unwrap();
    cleanup.agents.push(after.pid);
    eprintln!(
        "daemon back in {back:?}, session resumed in {:?} (pid {} → {})",
        t0.elapsed(),
        before.pid,
        after.pid
    );
    assert_ne!(after.pid, before.pid, "a new agent process");
    assert!(alive(after.pid));

    // graceful stop takes the agents down with it
    let daemon = cleanup.daemon.as_mut().unwrap();
    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let t = Instant::now();
    while daemon.try_wait().unwrap().is_none() {
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "daemon did not stop on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    wait_for(
        "agent stopped with the daemon",
        Duration::from_secs(10),
        || !alive(after.pid),
    );
    let _ = std::fs::remove_dir_all(&home);
}
