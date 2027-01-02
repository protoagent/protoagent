//! Invariant 4 (PLAN §4.5.7): `kill -9` of the daemon → clients bring it back; sessions are
//! restored by policy (resume-on-start). Runs the real `protoagentd` binary. Clients spawn the
//! daemon found next to their own executable (`client::spawn_daemon`); a test executable lives
//! in `target/*/deps`, so the test spawns `CARGO_BIN_EXE_protoagentd` the same way instead.

mod common;

use common::{spawn_daemon, wait_for};
use protoagent_core::client::daemon::{new_assignment, open_assignment};
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NewAssignment, SessionInfo, Status};
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

/// Any live process in the agent's process group (the agent leads it: setsid on the PTY).
fn alive(pgid: i32) -> bool {
    protoagent_sys::processes()
        .iter()
        .any(|p| !p.zombie && p.pgid == pgid)
}

fn session(sock: &Path, name: &str) -> Option<SessionInfo> {
    let mut conn = Connection::connect_to(sock).ok()?;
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
            // SAFETY: plain integers; kills the test agent process group spawned above.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

#[test]
fn daemon_kill9_is_restarted_and_resumes_running_sessions() {
    let home = std::env::temp_dir().join(format!("pa-inv-dkill9-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let sock = home.join("daemon.sock");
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
    wait_for("daemon up", Duration::from_secs(10), || {
        Connection::available_at(&sock)
    });
    let mut conn = Connection::connect_to(&sock).unwrap();
    let spec = NewAssignment {
        name: "job".into(),
        agent: "sleeper".into(),
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, false, None).unwrap();
    open_assignment(&mut conn, &wd, "job").unwrap();
    drop(conn);
    let before = session(&sock, &a.id).unwrap();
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
    assert!(
        !Connection::available_at(&sock),
        "the killed daemon still answers"
    );
    let t0 = Instant::now();
    cleanup.daemon = Some(spawn_daemon(&home));
    wait_for("daemon back", Duration::from_secs(10), || {
        Connection::available_at(&sock)
    });
    let back = t0.elapsed();
    let mut after = None;
    wait_for("session resumed", Duration::from_secs(15), || {
        after = session(&sock, &a.id).filter(|s| s.status == Status::Running && s.pid > 0);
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
    // SAFETY: plain integers; sends SIGTERM to the test daemon started above.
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

/// Real `protoagentd` SIGTERM test (kept in this reaper-free test binary so `start_background_tasks`
/// never steals `daemon.try_wait()` via `waitpid(-1)`).
#[test]
fn sigterm_flushes_logs_redacted_wire_rings_and_debounced_turn_recovery() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let home = common::temp_home("pa-sigterm-flush");
    let sock = home.join("daemon.sock");
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    let script = home.join("mock_acp.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-sigterm", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "sigterm-sess-1"}
        })
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sigterm-sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "hello-sigterm"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sigterm-sess-1",
                "api_key": "super-secret-value-12345",
                "update": {"sessionUpdate": "unknown_meta"}
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"stopReason": "end_turn"}
        })
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    std::fs::write(
        agents.join("mockacp.toml"),
        format!(
            "name = \"mockacp\"\nfamily = \"acp\"\nlaunch = \"python3 {}\"\nheadless = true\n\n[detect]\nkind = \"none\"\n\n[acp]\ntransport = \"acp\"\nhandshake_timeout_ms = 5000\n",
            script.display()
        ),
    )
    .unwrap();
    let wd = workdir.to_string_lossy().to_string();

    let mut cleanup = Cleanup {
        daemon: Some(spawn_daemon(&home)),
        agents: Vec::new(),
    };
    wait_for("daemon up", Duration::from_secs(10), || {
        Connection::available_at(&sock)
    });

    let mut conn = Connection::connect_to(&sock).unwrap();
    let a = new_assignment(
        &mut conn,
        &wd,
        NewAssignment {
            name: "sigterm-job".into(),
            agent: "mockacp".into(),
            headless: true,
            ..Default::default()
        },
        false,
        None,
    )
    .unwrap();
    open_assignment(&mut conn, &wd, "sigterm-job").unwrap();

    let mut started = None;
    wait_for("acp session id captured", Duration::from_secs(5), || {
        started = conn.list().ok().and_then(|l| {
            l.into_iter()
                .find(|s| s.name == a.id && s.agent_session_id == "sigterm-sess-1")
        });
        started.is_some()
    });
    cleanup.agents.push(started.unwrap().pid);
    conn.session_prompt(&a.id, "say hello", Vec::new()).unwrap();

    let log_path = home.join("logs").join(format!("{}.log", a.id));
    wait_for("turn completed", Duration::from_secs(5), || {
        std::fs::read_to_string(&log_path)
            .is_ok_and(|t| t.contains("hello-sigterm") && t.contains("turn_end"))
    });
    drop(conn);

    // Send SIGTERM immediately while the 2s debounced turn_recovery timer is still pending.
    let daemon = cleanup.daemon.as_mut().unwrap();
    // SAFETY: plain integer PID of the test daemon spawned above.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(st) = daemon.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not exit cleanly on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(
        status.code(),
        Some(0),
        "expected clean exit 0, got {status:?}"
    );
    cleanup.daemon = None;

    assert!(!sock.exists(), "SIGTERM must remove daemon.sock");
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    assert!(log_text.contains("hello-sigterm"));

    let wire_path = home.join("logs").join(format!("{}.wire.jsonl", a.id));
    assert!(wire_path.exists(), "SIGTERM must flush WireRing to disk");
    let wire_text = std::fs::read_to_string(&wire_path).unwrap();
    assert!(
        wire_text.contains("[REDACTED]"),
        "wire log must redact secret keys: {wire_text}"
    );
    assert!(
        !wire_text.contains("super-secret-value-12345"),
        "wire log leaked raw secret: {wire_text}"
    );

    let sessions: Vec<SessionInfo> = serde_json::from_slice(
        &std::fs::read(protoagent_core::paths::sessions_file(&home)).unwrap(),
    )
    .unwrap();
    let saved_s = sessions.iter().find(|s| s.name == a.id).unwrap();
    assert_eq!(
        saved_s.status,
        Status::Running,
        "SIGTERM snapshot must preserve Running status for resume-on-start"
    );

    let rec_path = home.join("turn_recovery.json");
    assert!(
        rec_path.exists(),
        "SIGTERM must flush debounced turn_recovery.json"
    );
    let rec: BTreeMap<String, protoagent_core::acp::TurnRecoveryState> =
        serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
    let state = rec.get(&a.id).expect("session turn_recovery entry");
    assert!(!state.in_progress_turn);
    assert!(
        !state.turn_fingerprints.is_empty(),
        "expected completed turn fingerprint in turn_recovery.json"
    );
    let _ = std::fs::remove_dir_all(&home);
}

/// Real `protoagentd` `kill -9` mid-turn inside the 2 s turn-end debounce window: because turn
/// start (`in_progress_turn = true`) persists immediately, `session/load` on restart emits
/// `turn_replace` before replaying the recovered turn rather than appending a duplicate.
#[test]
fn kill9_mid_turn_within_debounce_window_recovers_with_turn_replace() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    let home = common::temp_home("pa-kill9-mid-turn");
    let sock = home.join("daemon.sock");
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    let script = home.join("mock_acp_load.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

prompts = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-kill9-load", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "kill9-sess-1"}
        })
    elif method == "session/load":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "kill9-sess-1",
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "q1"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "kill9-sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "turn1-done"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "kill9-sess-1",
                "update": {
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "q2"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "kill9-sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "turn2-full"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "kill9-sess-1"}
        })
    elif method == "session/prompt":
        prompts += 1
        if prompts == 1:
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "kill9-sess-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "turn1-done"}
                    }
                }
            })
            send({
                "jsonrpc": "2.0",
                "id": mid,
                "result": {"stopReason": "end_turn"}
            })
        else:
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "kill9-sess-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "turn2-partial"}
                    }
                }
            })
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    std::fs::write(
        agents.join("mockacp.toml"),
        format!(
            "name = \"mockacp\"\nfamily = \"acp\"\nlaunch = \"python3 {s}\"\nresume = \"python3 {s}\"\nheadless = true\n\n[detect]\nkind = \"none\"\n\n[acp]\ntransport = \"acp\"\nhandshake_timeout_ms = 5000\n",
            s = script.display()
        ),
    )
    .unwrap();
    let wd = workdir.to_string_lossy().to_string();

    let mut cleanup = Cleanup {
        daemon: Some(spawn_daemon(&home)),
        agents: Vec::new(),
    };
    wait_for("daemon up", Duration::from_secs(10), || {
        Connection::available_at(&sock)
    });

    let mut conn = Connection::connect_to(&sock).unwrap();
    let a = new_assignment(
        &mut conn,
        &wd,
        NewAssignment {
            name: "kill9-job".into(),
            agent: "mockacp".into(),
            headless: true,
            ..Default::default()
        },
        false,
        None,
    )
    .unwrap();
    open_assignment(&mut conn, &wd, "kill9-job").unwrap();

    let mut started = None;
    wait_for("acp session id captured", Duration::from_secs(5), || {
        started = conn.list().ok().and_then(|l| {
            l.into_iter()
                .find(|s| s.name == a.id && s.agent_session_id == "kill9-sess-1")
        });
        started.is_some()
    });
    let old_pid = started.unwrap().pid;
    cleanup.agents.push(old_pid);

    let log_path = home.join("logs").join(format!("{}.log", a.id));
    let rec_path = home.join("turn_recovery.json");

    conn.session_prompt(&a.id, "q1", Vec::new()).unwrap();
    wait_for("turn1 completed", Duration::from_secs(5), || {
        std::fs::read_to_string(&log_path)
            .is_ok_and(|t| t.contains("turn1-done") && t.contains("turn_end"))
    });
    wait_for(
        "turn1 recovery persisted cleanly",
        Duration::from_secs(5),
        || {
            std::fs::read(&rec_path)
                .ok()
                .and_then(|b| {
                    serde_json::from_slice::<
                        BTreeMap<String, protoagent_core::acp::TurnRecoveryState>,
                    >(&b)
                    .ok()
                })
                .and_then(|m| m.get(&a.id).cloned())
                .is_some_and(|st| st.turn_fingerprints.len() == 1 && !st.in_progress_turn)
        },
    );

    // Start turn 2 (stays in flight) and kill -9 well inside the 2 s debounce window.
    conn.session_prompt(&a.id, "q2", Vec::new()).unwrap();
    wait_for("turn2 partial output", Duration::from_secs(5), || {
        std::fs::read_to_string(&log_path).is_ok_and(|t| t.contains("turn2-partial"))
    });
    drop(conn);
    std::thread::sleep(Duration::from_millis(200));

    let daemon = cleanup.daemon.as_mut().unwrap();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    wait_for("old agent gone", Duration::from_secs(10), || {
        !alive(old_pid)
    });

    let rec_after_kill: BTreeMap<String, protoagent_core::acp::TurnRecoveryState> =
        serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
    let st = rec_after_kill.get(&a.id).expect("session recovery state");
    assert_eq!(st.turn_fingerprints.len(), 1);
    assert!(
        st.in_progress_turn,
        "turn start must be persisted as in_progress_turn=true before kill -9"
    );

    // Restart daemon and verify session/load emits turn_replace before turn2-full.
    cleanup.daemon = Some(spawn_daemon(&home));
    wait_for("restarted daemon up", Duration::from_secs(10), || {
        Connection::available_at(&sock)
    });
    let mut resumed = None;
    wait_for("session resumed", Duration::from_secs(15), || {
        resumed = session(&sock, &a.id).filter(|s| s.status == Status::Running && s.pid > 0);
        resumed.is_some()
    });
    cleanup.agents.push(resumed.unwrap().pid);

    wait_for(
        "session/load replayed turn2-full",
        Duration::from_secs(10),
        || std::fs::read_to_string(&log_path).is_ok_and(|t| t.contains("turn2-full")),
    );
    let log_text = std::fs::read_to_string(&log_path).unwrap();
    let replace_pos = log_text
        .find("turn_replace")
        .unwrap_or_else(|| panic!("expected turn_replace before turn2-full, log:\n{log_text}"));
    let replay_pos = log_text.find("turn2-full").unwrap();
    assert!(
        replace_pos < replay_pos,
        "turn_replace must precede replayed turn2-full, log:\n{log_text}"
    );

    let daemon = cleanup.daemon.as_mut().unwrap();
    // SAFETY: plain integer PID of the restarted test daemon spawned above.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGTERM) };
    let t = Instant::now();
    while daemon.try_wait().unwrap().is_none() {
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "restarted daemon did not stop on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    cleanup.daemon = None;
    let _ = std::fs::remove_dir_all(&home);
}
