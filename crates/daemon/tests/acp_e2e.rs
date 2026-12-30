//! End-to-end integration test for Wave 1A: single-owner ACP driver runtime on `out-mux-<k>`
//! communicating with a synthetic mock ACP agent over `SessionChannel::DedicatedPipe`.

use protoagent_core::store::{project_init, Assignment, Store};
use protoagent_daemon::manager::Manager;
use protoagent_daemon::registry::Status;
use protoagent_protocol::{BlobRef, PermissionDecision};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "pa-acp-e2e-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MOCK_ACP_PY: &str = r#"#!/usr/bin/env python3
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
                "agentInfo": {"name": "mock-acp", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "acp-sess-42"}
        })
    elif method == "session/prompt":
        # Stream two adjacent text deltas in a single write so out-mux reads them in one burst
        # and DriverRuntime's DeltaCoalescer merges them into "hello".
        d1 = json.dumps({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "hel"}
                }
            }
        })
        d2 = json.dumps({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-42",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "lo"}
                }
            }
        })
        sys.stdout.write(d1 + "\n" + d2 + "\n")
        sys.stdout.flush()
        # Ask for permission to read a file inside cwd; unattended policy auto-allows it.
        send({
            "jsonrpc": "2.0",
            "id": 9001,
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-sess-42",
                "toolCall": {
                    "toolCallId": "tc-1",
                    "title": "Read Cargo.toml",
                    "kind": "read",
                    "rawInput": {"path": sys.argv[1]}
                },
                "options": [
                    {"optionId": "allow-1", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-1", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        # Wait for the auto-allow reply before completing the turn.
        reply = json.loads(sys.stdin.readline())
        assert reply["id"] == 9001, f"unexpected reply: {reply}"
        # Emit a second permission request that requires a human decision.
        send({
            "jsonrpc": "2.0",
            "id": 9002,
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-sess-42",
                "toolCall": {
                    "toolCallId": "tc-2",
                    "title": "Delete file",
                    "kind": "delete",
                    "rawInput": {"path": sys.argv[1]}
                },
                "options": [
                    {"optionId": "allow-2", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-2", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        human_reply = json.loads(sys.stdin.readline())
        assert human_reply["id"] == 9002, f"unexpected human reply: {human_reply}"
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"stopReason": "end_turn"}
        })
"#;

#[test]
fn mock_acp_e2e_handshake_prompt_auto_allow_human_permission_and_stop() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("python3 not installed, skipping mock_acp_e2e");
        return;
    }
    let home = TempDir::new("home");
    let proj = TempDir::new("proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-e2e", "mock ACP E2E").unwrap();

    let script = home.0.join("mock_acp.py");
    std::fs::write(&script, MOCK_ACP_PY).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let agents_dir = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let target_file = proj.0.join("Cargo.toml");
    std::fs::write(&target_file, "[package]\nname = \"x\"\n").unwrap();
    let profile_toml = format!(
        r#"
name = "mockacp"
family = "acp"
launch = "python3 {script} {target}"
headless = true

[detect]
kind = "none"

[acp]
transport = "acp"
handshake_timeout_ms = 5000
"#,
        script = script.display(),
        target = target_file.display()
    );
    std::fs::write(agents_dir.join("mockacp.toml"), profile_toml).unwrap();

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp1".into(),
        name: "acp1".into(),
        agent: "mockacp".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp1", "mockacp", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp1").unwrap();
    assert!(
        session.driver_mailbox.is_some(),
        "ACP session must own a DriverMailbox"
    );

    // Wait for initialize -> session/new to capture agent_session_id.
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-sess-42" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for ACP session_id, got {:?}, log={}",
            session.snapshot().agent_session_id,
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(8192))
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Send a structured prompt via SessionPrompt (mailbox commands queue).
    mgr.session_prompt("acp1", "say hi".into(), Vec::<BlobRef>::new())
        .unwrap();

    // First permission (read inside cwd) is auto-allowed; wait for second (delete) to ask human.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_bytes = session.log.lock().unwrap().tail(16384);
        let text = String::from_utf8_lossy(&log_bytes);
        if text.contains("Delete file") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for human permission request, log={text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Answer the human permission request via Manager::session_permission.
    mgr.session_permission(
        "acp1",
        "9002",
        PermissionDecision::SelectOption {
            option_id: "allow-2".into(),
        },
    )
    .unwrap();
    assert!(
        session.snapshot().waiting_msg.is_empty(),
        "waiting_msg must clear after answering human permission"
    );

    // Wait for TurnEnd.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_bytes = session.log.lock().unwrap().tail(16384);
        let text = String::from_utf8_lossy(&log_bytes);
        if text.contains("\"event\":\"turn_end\"") {
            assert!(
                text.contains("\"text\":\"hello\""),
                "expected coalesced TextDelta 'hello' in log: {text}"
            );
            assert!(
                !session
                    .turn_recovery
                    .lock()
                    .unwrap()
                    .turn_fingerprints
                    .is_empty(),
                "expected turn fingerprint recorded in TurnRecoveryState"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for turn_end, log={text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Stop cleanly.
    mgr.stop("acp1").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().status == Status::Running {
        assert!(Instant::now() < deadline, "session did not stop cleanly");
        std::thread::sleep(Duration::from_millis(10));
    }
}
