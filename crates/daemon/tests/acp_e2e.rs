//! End-to-end integration test for Wave 1A: single-owner ACP driver runtime on `out-mux-<k>`
//! communicating with a synthetic mock ACP agent over `SessionChannel::DedicatedPipe`.

use protoagent_core::driver::common::TurnFingerprinter;
use protoagent_core::driver::DriverCommand;
use protoagent_core::store::{project_init, Assignment, Store};
use protoagent_daemon::channel::STDIN_USER_SOFT_LIMIT;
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

const MOCK_ACP_REPLAY_PY: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

load_seen_path = sys.argv[1]
release_load_path = sys.argv[2]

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
                "agentInfo": {"name": "mock-acp-replay", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/load":
        # Wait until the test queues a prompt and confirms out-mux drained it into
        # AcpDriver::pending_prompts so replay events and TurnSignal::Started share one burst.
        with open(load_seen_path, "w") as f:
            f.write("seen\n")
        deadline = time.monotonic() + 5.0
        while not os.path.exists(release_load_path):
            assert time.monotonic() < deadline, "timed out waiting for release_load"
            time.sleep(0.005)
        replay = [
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-load",
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": {"type": "text", "text": "old question"}
                    }
                }
            },
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-load",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "stale-replay"}
                    }
                }
            },
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-load",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "stale-tc-1",
                        "title": "Replay read",
                        "kind": "read",
                        "rawInput": {}
                    }
                }
            },
            {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {"sessionId": "acp-sess-load"}
            },
        ]
        sys.stdout.write("".join(json.dumps(m) + "\n" for m in replay))
        sys.stdout.flush()
    elif method == "session/prompt":
        prompt_text = msg["params"]["prompt"][0]["text"]
        assert prompt_text == "fresh prompt", f"unexpected prompt: {prompt_text!r}"
        fresh = [
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-load",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "fresh-answer"}
                    }
                }
            },
            {
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-load",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "fresh-tc-1",
                        "title": "Fresh read",
                        "kind": "read",
                        "rawInput": {}
                    }
                }
            },
            {
                "jsonrpc": "2.0",
                "id": mid,
                "result": {"stopReason": "end_turn"}
            },
        ]
        sys.stdout.write("".join(json.dumps(m) + "\n" for m in fresh))
        sys.stdout.flush()
"#;

const MOCK_ACP_SATURATED_PY: &str = r#"#!/usr/bin/env python3
import json, sys, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

while True:
    line = sys.stdin.readline()
    if not line:
        break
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
                "agentInfo": {"name": "mock-acp-sat", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": True}
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "acp-sess-sat"}
        })
        # Stop reading stdin so the pipe buffer fills and non-control prompt writes hit WouldBlock.
        time.sleep(60)
        break
"#;

fn setup_mock_acp_profile(home: &TempDir, name: &str, script_body: &str, args: &str) {
    let script = home.0.join(format!("{name}.py"));
    std::fs::write(&script, script_body).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let agents_dir = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let launch = if args.is_empty() {
        format!("python3 {}", script.display())
    } else {
        format!("python3 {} {args}", script.display())
    };
    let profile_toml = format!(
        r#"
name = "{name}"
family = "acp"
launch = "{launch}"
headless = true

[detect]
kind = "none"

[acp]
transport = "acp"
handshake_timeout_ms = 5000
"#
    );
    std::fs::write(agents_dir.join(format!("{name}.toml")), profile_toml).unwrap();
}

#[test]
fn real_acp_session_load_replay_and_queued_prompt_do_not_leak_into_fingerprint() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("python3 not installed, skipping session/load replay regression test");
        return;
    }
    let home = TempDir::new("replay-home");
    let proj = TempDir::new("replay-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-replay", "mock ACP session/load replay").unwrap();
    let load_seen = home.0.join("load_seen");
    let release_load = home.0.join("release_load");
    let args = format!("{} {}", load_seen.display(), release_load.display());
    setup_mock_acp_profile(&home, "mockreplay", MOCK_ACP_REPLAY_PY, &args);

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-replay".into(),
        name: "acp-replay".into(),
        agent: "mockreplay".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure(
        "acp-replay",
        "mockreplay",
        &wd,
        Some("acp-sess-load".to_string()),
        BTreeMap::new(),
    )
    .unwrap();
    let session = mgr.reg.get("acp-replay").unwrap();

    // Wait until the mock agent is blocked inside session/load, then queue a prompt and wait
    // for out-mux to drain it into AcpDriver::pending_prompts before releasing session/load.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !load_seen.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for mock agent to enter session/load"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    mgr.session_prompt("acp-replay", "fresh prompt".into(), Vec::<BlobRef>::new())
        .unwrap();
    let mailbox = session.driver_mailbox.as_ref().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while mailbox.has_pending() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for out-mux to drain queued prompt"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    std::fs::write(&release_load, "go\n").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_bytes = session.log.lock().unwrap().tail(32768);
        let text = String::from_utf8_lossy(&log_bytes);
        if text.contains("\"event\":\"turn_end\"") {
            assert!(
                text.contains("\"event\":\"feed_reset\""),
                "expected FeedReset from session/load reconciliation: {text}"
            );
            assert!(
                text.contains("stale-replay") && text.contains("stale-tc-1"),
                "expected replayed text/tool events to be emitted in the burst: {text}"
            );
            assert!(
                text.contains("fresh-answer") && text.contains("fresh-tc-1"),
                "expected fresh turn text/tool events in log: {text}"
            );
            let rec = session.turn_recovery.lock().unwrap().clone();
            let expected =
                TurnFingerprinter::fingerprint(0, "assistant", "fresh-answer", &["fresh-tc-1"]);
            let leaked = TurnFingerprinter::fingerprint(
                0,
                "assistant",
                "stale-replayfresh-answer",
                &["stale-tc-1", "fresh-tc-1"],
            );
            assert!(
                !rec.in_progress_turn,
                "in_progress_turn must clear after turn_end"
            );
            assert_eq!(
                rec.turn_fingerprints,
                vec![expected],
                "turn fingerprint must cover only the fresh turn with zero replay leakage"
            );
            assert_ne!(
                rec.turn_fingerprints[0], leaked,
                "fingerprint must not include replayed text or tool ids"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for turn_end, log={text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.stop("acp-replay").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().status == Status::Running {
        assert!(Instant::now() < deadline, "session did not stop cleanly");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn real_acp_refused_prompt_write_terminates_session_cleanly() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("python3 not installed, skipping refused prompt write regression test");
        return;
    }
    let home = TempDir::new("sat-home");
    let proj = TempDir::new("sat-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-sat", "mock ACP saturated stdin").unwrap();
    setup_mock_acp_profile(&home, "mocksat", MOCK_ACP_SATURATED_PY, "");

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-sat".into(),
        name: "acp-sat".into(),
        agent: "mocksat".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp-sat", "mocksat", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp-sat").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-sess-sat" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for ACP session_id, got {:?}, log={}",
            session.snapshot().agent_session_id,
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(8192))
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Saturate stdin above STDIN_USER_SOFT_LIMIT (with slack for the kernel pipe buffer) so the
    // real AcpDriver's non-control session/prompt write fails immediately with WouldBlock.
    let child = session.child.lock().unwrap().clone().unwrap();
    child
        .write(&vec![b'x'; STDIN_USER_SOFT_LIMIT + (512 << 10)])
        .unwrap();

    // Manager::session_prompt rejects early when stdin is already above STDIN_USER_SOFT_LIMIT.
    // Push directly into the mailbox to exercise the race where a prompt was already queued
    // before stdin saturated and gets refused inside DriverRuntime::process_actions.
    session
        .driver_mailbox
        .as_ref()
        .unwrap()
        .push_command(DriverCommand::Prompt {
            text: "refused prompt".into(),
            images: Vec::new(),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_bytes = session.log.lock().unwrap().tail(16384);
        let text = String::from_utf8_lossy(&log_bytes);
        if text.contains("write_refused") && session.snapshot().status != Status::Running {
            assert!(
                text.contains("prompt write refused"),
                "expected refusal notice in log: {text}"
            );
            assert!(
                text.contains("protocol_fatal"),
                "expected protocol_fatal error kind in log: {text}"
            );
            assert!(
                session.snapshot().idle,
                "refused prompt write must clear busy turn state"
            );
            assert!(
                !session.turn_recovery.lock().unwrap().in_progress_turn,
                "in_progress_turn must not remain stuck after refused prompt write"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for refused prompt write to terminate session, status={:?}, idle={}, log={text}",
            session.snapshot().status,
            session.snapshot().idle
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
