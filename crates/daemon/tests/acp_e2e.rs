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
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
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
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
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
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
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

const MOCK_CODEX_APP_SERVER_PY: &str = r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    assert "jsonrpc" not in obj, f"must omit jsonrpc: {obj}"
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

active_turn = None
thread_id = "codex-thr-1"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    assert "jsonrpc" not in msg, f"unexpected jsonrpc field: {msg}"
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"id": mid, "result": {"userAgent": "codex/0.180.0 (linux)"}})
    elif method == "initialized":
        continue
    elif method == "thread/start":
        assert "effort" not in params, f"thread/start must not send effort: {params}"
        ap = params.get("approvalPolicy")
        if ap is not None and ap not in ("untrusted", "on-request", "never"):
            send({"id": mid, "error": {"code": -32600, "message": f"unknown approvalPolicy variant: {ap!r}"}})
            continue
        thread_id = "codex-thr-1"
        send({"id": mid, "result": {"thread": {"id": thread_id, "model": "gpt-5-codex"}}})
    elif method == "thread/fork":
        last_turn = params.get("lastTurnId", "")
        assert params.get("threadId") == "codex-thr-1", params
        assert last_turn == "turn-1", f"expected lastTurnId=turn-1, got {params}"
        thread_id = "codex-thr-forked"
        send({"id": mid, "result": {"thread": {"id": thread_id, "model": "gpt-5-codex"}}})
    elif method == "turn/interrupt":
        if not params.get("turnId"):
            send({"id": mid, "error": {"code": -32602, "message": "turnId required"}})
        else:
            send({"id": mid, "result": {}})
    elif method == "turn/start":
        ap = params.get("approvalPolicy")
        if ap is not None and ap not in ("untrusted", "on-request", "never"):
            send({"id": mid, "error": {"code": -32600, "message": f"unknown approvalPolicy variant: {ap!r}"}})
            continue
        sp = params.get("sandboxPolicy")
        if not isinstance(sp, dict) or sp.get("type") not in ("readOnly", "workspaceWrite", "dangerFullAccess"):
            send({"id": mid, "error": {"code": -32600, "message": f"invalid sandboxPolicy: {sp!r}"}})
            continue
        for item in params.get("input") or []:
            assert item.get("type") in ("text", "localImage"), item
        active_turn = "turn-1"
        send({"id": mid, "result": {"turn": {"id": active_turn}}})
        send({"method": "turn/started", "params": {"threadId": thread_id, "turn": {"id": active_turn}}})
        send({
            "id": 8001,
            "method": "item/commandExecution/requestApproval",
            "params": {"itemId": "c1", "command": ["sh", "-c", "echo need-approval; true"]}
        })
        reply = json.loads(sys.stdin.readline())
        assert reply["id"] == 8001 and reply["result"]["decision"] == "accept", reply
        steer = json.loads(sys.stdin.readline())
        assert steer["method"] == "turn/steer" and steer["params"]["expectedTurnId"] == active_turn, steer
        send({"id": steer["id"], "result": {}})
        send({"method": "item/agentMessage/delta", "params": {"itemId": "m1", "delta": "codex-ok"}})
        send({
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": {"inputTokens": 500, "cachedInputTokens": 200, "cacheWriteInputTokens": 100, "outputTokens": 50},
                    "modelContextWindow": 200000
                }
            }
        })
        send({"method": "turn/completed", "params": {"turn": {"id": active_turn, "status": "completed"}}})
"#;

#[test]
fn mock_codex_app_server_e2e_spawn_steer_approval_and_fork_with_last_turn_id() {
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
        eprintln!("python3 not installed, skipping codex app-server E2E");
        return;
    }
    let home = TempDir::new("codex-home");
    let proj = TempDir::new("codex-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "codex-e2e", "mock Codex app-server E2E").unwrap();

    let script_path = home.0.join("mockcodex.py");
    std::fs::write(&script_path, MOCK_CODEX_APP_SERVER_PY).unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    let agents_d = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_d).unwrap();
    std::fs::write(
        agents_d.join("mockcodex.toml"),
        format!(
            r#"name = "mockcodex"
family = "codex"
launch = "unused"

[detect]
kind = "none"

[acp]
binary = "{}"
args = []
transport = "codex-app-server"
enable_fs_callbacks = false
enable_terminal_callbacks = false
"#,
            script_path.display()
        ),
    )
    .unwrap();

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "cx-e2e".into(),
        name: "cx-e2e".into(),
        agent: "mockcodex".into(),
        workdir: wd.clone(),
        headless: true,
        prompt: "hello codex".into(),
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.create("cx-e2e", "mockcodex", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("cx-e2e").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384)).into_owned();
        if log_text.contains(r#""request_id":"8001""#) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for codex approval request, log={log_text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.session_permission(
        "cx-e2e",
        "8001",
        PermissionDecision::SelectOption {
            option_id: "accept".into(),
        },
    )
    .unwrap();
    mgr.session_control(
        "cx-e2e",
        protoagent_protocol::SessionControl::Steer {
            text: "steer message".into(),
        },
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log_text =
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384)).into_owned();
        if log_text.contains("codex-ok") && log_text.contains(r#""event":"turn_end""#) {
            assert!(
                log_text.contains(r#""uncached_input_tokens":200"#),
                "expected 500-300=200 uncached input tokens: {log_text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for codex turn_end, log={log_text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(session.snapshot().agent_session_id, "codex-thr-1");
    mgr.user_stop("cx-e2e").unwrap();

    // Fork with fork_at -> sends thread/fork with lastTurnId="turn-1".
    let forked_a = Assignment {
        id: "cx-fork".into(),
        name: "cx-fork".into(),
        agent: "mockcodex".into(),
        workdir: wd.clone(),
        headless: true,
        fork_at: "turn-1".into(),
        ..Assignment::default()
    };
    store.save(&forked_a).unwrap();
    mgr.fork("cx-fork", "mockcodex", &wd, "codex-thr-1", BTreeMap::new())
        .unwrap();
    let forked_sess = mgr.reg.get("cx-fork").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while forked_sess.snapshot().agent_session_id != "codex-thr-forked" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for forked codex thread id, got {:?}",
            forked_sess.snapshot().agent_session_id
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    mgr.user_stop("cx-fork").unwrap();
}

const MOCK_ACP_TERMINAL_PY: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

pids_file = sys.argv[1]
rpc_seq = 100

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def call(method, params):
    global rpc_seq
    rpc_seq += 1
    cid = rpc_seq
    send({"jsonrpc": "2.0", "id": cid, "method": method, "params": params})
    while True:
        raw = sys.stdin.readline()
        assert raw, f"EOF waiting for reply to {method}"
        msg = json.loads(raw)
        if msg.get("id") == cid:
            return msg

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        assert msg["params"]["clientCapabilities"]["terminal"] is True, msg
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-acp-term", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": False}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-term-1"}})
    elif method == "session/prompt":
        sid = "acp-term-1"
        # 1. wait_for_exit registered BEFORE exit + output + release
        r = call("terminal/create", {
            "sessionId": sid,
            "command": "sh",
            "args": ["-c", "sleep 0.1; echo before-exit; exit 7"],
        })
        t1 = r["result"]["terminalId"]
        o_running = call("terminal/output", {"sessionId": sid, "terminalId": t1})["result"]
        assert "exitStatus" not in o_running, f"running output must omit exitStatus: {o_running}"
        w1 = call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t1})["result"]
        assert w1 == {"exitCode": 7, "signal": None}, w1
        o1 = call("terminal/output", {"sessionId": sid, "terminalId": t1})["result"]
        assert "before-exit" in o1["output"] and o1["truncated"] is False, o1
        assert o1["exitStatus"] == {"exitCode": 7, "signal": None}, o1
        assert call("terminal/release", {"sessionId": sid, "terminalId": t1})["result"] == {}

        # 2. wait_for_exit called AFTER exit
        t2 = call("terminal/create", {
            "sessionId": sid,
            "command": "sh",
            "args": ["-c", "echo after-exit"],
        })["result"]["terminalId"]
        deadline = time.monotonic() + 5.0
        while True:
            o2 = call("terminal/output", {"sessionId": sid, "terminalId": t2})["result"]
            if "exitStatus" in o2:
                break
            assert time.monotonic() < deadline, f"t2 did not exit: {o2}"
            time.sleep(0.02)
        assert "after-exit" in o2["output"] and o2["exitStatus"] == {"exitCode": 0, "signal": None}, o2
        w2 = call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t2})["result"]
        assert w2 == {"exitCode": 0, "signal": None}, w2
        call("terminal/release", {"sessionId": sid, "terminalId": t2})

        # 3. 4 MiB ring truncation
        t3 = call("terminal/create", {
            "sessionId": sid,
            "command": "python3",
            "args": ["-c", "import sys; sys.stdout.write('A' * (4*1024*1024 + 512) + 'TAIL'); sys.stdout.flush()"],
        })["result"]["terminalId"]
        w3 = call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t3})["result"]
        assert w3 == {"exitCode": 0, "signal": None}, w3
        o3 = call("terminal/output", {"sessionId": sid, "terminalId": t3})["result"]
        assert o3["truncated"] is True, f"expected truncated=True"
        assert o3["output"].endswith("TAIL"), f"tail missing"
        assert len(o3["output"].encode("utf-8")) == 4 * 1024 * 1024, len(o3["output"])
        call("terminal/release", {"sessionId": sid, "terminalId": t3})

        # 4. 8-terminal concurrent cap
        cap_ids = []
        for _ in range(8):
            cr = call("terminal/create", {"sessionId": sid, "command": "sleep", "args": ["60"]})
            assert "result" in cr, cr
            cap_ids.append(cr["result"]["terminalId"])
        over = call("terminal/create", {"sessionId": sid, "command": "true"})
        assert over["error"]["code"] == -32001, over
        for tid in cap_ids:
            assert call("terminal/release", {"sessionId": sid, "terminalId": tid})["result"] == {}

        # 5. cwd containment (.. and symlink escape) and blocked env
        bad_rel = call("terminal/create", {"sessionId": sid, "command": "true", "cwd": "../outside"})
        assert bad_rel["error"]["code"] == -32001, bad_rel
        bad_sym = call("terminal/create", {"sessionId": sid, "command": "true", "cwd": "escape"})
        assert bad_sym["error"]["code"] == -32001, bad_sym
        bad_env = call("terminal/create", {
            "sessionId": sid,
            "command": "true",
            "env": [{"name": "PROTOAGENT_CTL", "value": "/tmp/x"}],
        })
        assert bad_env["error"]["code"] == -32001, bad_env

        # 6. terminal/kill terminates child + grandchild trapping SIGTERM
        pg_file = os.path.join(os.path.dirname(pids_file), "pg.pids")
        t_kill = call("terminal/create", {
            "sessionId": sid,
            "command": "sh",
            "args": ["-c", f"trap '' TERM; (trap '' TERM; sleep 60) & echo $$ $! > '{pg_file}'; wait"],
        })["result"]["terminalId"]
        deadline = time.monotonic() + 5.0
        while not os.path.exists(pg_file):
            assert time.monotonic() < deadline, "pg_file not created"
            time.sleep(0.01)
        assert call("terminal/kill", {"sessionId": sid, "terminalId": t_kill})["result"] == {}
        wk = call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t_kill})["result"]
        assert wk["exitCode"] is None and wk["signal"] == "SIGKILL", wk
        call("terminal/release", {"sessionId": sid, "terminalId": t_kill})

        # 7. Leave one terminal running so mgr.stop() cleans it up with zero zombies.
        shut_file = os.path.join(os.path.dirname(pids_file), "shut.pid")
        call("terminal/create", {
            "sessionId": sid,
            "command": "sh",
            "args": ["-c", f"echo $$ > '{shut_file}'; sleep 60"],
        })
        deadline = time.monotonic() + 5.0
        while not os.path.exists(shut_file):
            assert time.monotonic() < deadline, "shut_file not created"
            time.sleep(0.01)

        with open(pids_file, "w") as f:
            f.write(open(pg_file).read().strip() + " " + open(shut_file).read().strip() + "\n")

        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ALL_TERM_CHECKS_OK"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

const MOCK_ACP_TERMINAL_DISABLED_PY: &str = r#"#!/usr/bin/env python3
import json, sys

sentinel = sys.argv[1]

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
        assert msg["params"]["clientCapabilities"]["terminal"] is False, msg
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-acp-termdis", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": False}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-termdis-1"}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "id": 777,
            "method": "terminal/create",
            "params": {
                "sessionId": "acp-termdis-1",
                "command": "sh",
                "args": ["-c", f"touch '{sentinel}'"],
            }
        })
        reply = json.loads(sys.stdin.readline())
        assert reply["id"] == 777, reply
        assert reply["error"]["code"] == -32601, reply
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-termdis-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "DISABLED_OK"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

#[test]
fn mock_acp_e2e_terminal_callbacks_full_lifecycle_limits_security_and_zero_zombies() {
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
        eprintln!("python3 not installed, skipping terminal callbacks E2E");
        return;
    }
    let home = TempDir::new("term-home");
    let root = TempDir::new("term-root");
    let proj = root.0.join("proj");
    let outside = root.0.join("outside");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, proj.join("escape")).unwrap();
    let wd = proj.to_string_lossy().to_string();
    project_init(&wd, "acp-term", "mock ACP terminal E2E").unwrap();

    let script = home.0.join("mockterm.py");
    std::fs::write(&script, MOCK_ACP_TERMINAL_PY).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    let pids_file = home.0.join("term.pids");

    let agents_d = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_d).unwrap();
    std::fs::write(
        agents_d.join("mockterm.toml"),
        format!(
            r#"name = "mockterm"
family = "acp"
launch = "python3 {script} {pids}"
headless = true

[detect]
kind = "none"

[acp]
transport = "acp"
handshake_timeout_ms = 5000
enable_terminal_callbacks = true
"#,
            script = script.display(),
            pids = pids_file.display()
        ),
    )
    .unwrap();

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    mgr.start_background_tasks();
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-term".into(),
        name: "acp-term".into(),
        agent: "mockterm".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp-term", "mockterm", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp-term").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-term-1" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session id"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.session_prompt("acp-term", "run checks".into(), Vec::new())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = String::from_utf8_lossy(&session.log.lock().unwrap().tail(32768)).into_owned();
        if text.contains("\"event\":\"turn_end\"") {
            assert!(
                text.contains("ALL_TERM_CHECKS_OK"),
                "expected all terminal checks ok, log={text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for terminal E2E turn_end, log={text}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    let pids: Vec<i32> = std::fs::read_to_string(&pids_file)
        .expect("pids file written")
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 3, "expected leader, grandchild, and shut pids");

    mgr.stop("acp-term").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().status == Status::Running {
        assert!(Instant::now() < deadline, "session did not stop");
        std::thread::sleep(Duration::from_millis(10));
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if pids
            .iter()
            .all(|&pid| protoagent_sys::proc_info(pid).is_none())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    for pid in pids {
        assert!(
            protoagent_sys::proc_info(pid).is_none(),
            "terminal pid {pid} leaked or remained zombie: {:?}",
            protoagent_sys::proc_info(pid)
        );
    }
}

#[test]
fn mock_acp_e2e_terminal_callbacks_disabled_returns_32601() {
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
        eprintln!("python3 not installed, skipping disabled terminal callbacks E2E");
        return;
    }
    let home = TempDir::new("termdis-home");
    let proj = TempDir::new("termdis-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-termdis", "mock ACP disabled terminal E2E").unwrap();

    let sentinel = proj.0.join("must-not-exist");
    setup_mock_acp_profile(
        &home,
        "mocktermdis",
        MOCK_ACP_TERMINAL_DISABLED_PY,
        &sentinel.display().to_string(),
    );

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    mgr.start_background_tasks();
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-termdis".into(),
        name: "acp-termdis".into(),
        agent: "mocktermdis".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp-termdis", "mocktermdis", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp-termdis").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-termdis-1" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session id"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.session_prompt("acp-termdis", "try create".into(), Vec::new())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384)).into_owned();
        if text.contains("\"event\":\"turn_end\"") {
            assert!(text.contains("DISABLED_OK"), "log={text}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for turn_end, log={text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !sentinel.exists(),
        "disabled terminal/create must never spawn commands"
    );
    mgr.stop("acp-termdis").unwrap();
}

const MOCK_ACP_PIPELINED_OUTPUT_PY: &str = r#"#!/usr/bin/env python3
import json, sys

rpc_seq = 200

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def next_id():
    global rpc_seq
    rpc_seq += 1
    return rpc_seq

def read_reply(want_id):
    while True:
        raw = sys.stdin.readline()
        assert raw, f"EOF waiting for reply {want_id}"
        msg = json.loads(raw)
        if msg.get("id") == want_id:
            return msg

def call(method, params):
    cid = next_id()
    send({"jsonrpc": "2.0", "id": cid, "method": method, "params": params})
    return read_reply(cid)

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
                "agentInfo": {"name": "mock-acp-pipe", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": False}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-pipe-1"}})
    elif method == "session/prompt":
        sid = "acp-pipe-1"
        t0 = call("terminal/create", {"sessionId": sid, "command": "true"})["result"]["terminalId"]
        call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t0})
        t1 = call("terminal/create", {
            "sessionId": sid,
            "command": "python3",
            "args": ["-c", "import sys; sys.stdout.write('A' * (4*1024*1024 + 512) + 'TAIL'); sys.stdout.flush()"],
        })["result"]["terminalId"]
        call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t1})

        # Case 1: tiny output + 4 MiB output + release pipelined in one write().
        id_a, id_b, id_c = next_id(), next_id(), next_id()
        batch1 = (
            json.dumps({"jsonrpc": "2.0", "id": id_a, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t0}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": id_b, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t1}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": id_c, "method": "terminal/release", "params": {"sessionId": sid, "terminalId": t1}}) + "\n"
        )
        sys.stdout.write(batch1)
        sys.stdout.flush()

        r1 = json.loads(sys.stdin.readline())
        r2 = json.loads(sys.stdin.readline())
        r3 = json.loads(sys.stdin.readline())
        assert [r1["id"], r2["id"], r3["id"]] == [id_a, id_b, id_c], (r1.get("id"), r2.get("id"), r3.get("id"))
        assert r2["result"]["truncated"] is True and r2["result"]["output"].endswith("TAIL")
        assert len(r2["result"]["output"].encode("utf-8")) == 4 * 1024 * 1024
        assert r3["result"] == {}, r3

        # Case 2: two 4 MiB outputs + release pipelined in one write().
        t2 = call("terminal/create", {
            "sessionId": sid,
            "command": "python3",
            "args": ["-c", "import sys; sys.stdout.write('B' * (4*1024*1024 + 256) + 'END2'); sys.stdout.flush()"],
        })["result"]["terminalId"]
        call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t2})
        id_d, id_e, id_f = next_id(), next_id(), next_id()
        batch2 = (
            json.dumps({"jsonrpc": "2.0", "id": id_d, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t2}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": id_e, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t2}}) + "\n" +
            json.dumps({"jsonrpc": "2.0", "id": id_f, "method": "terminal/release", "params": {"sessionId": sid, "terminalId": t2}}) + "\n"
        )
        sys.stdout.write(batch2)
        sys.stdout.flush()

        r4 = json.loads(sys.stdin.readline())
        r5 = json.loads(sys.stdin.readline())
        r6 = json.loads(sys.stdin.readline())
        assert [r4["id"], r5["id"], r6["id"]] == [id_d, id_e, id_f], (r4.get("id"), r5.get("id"), r6.get("id"))
        assert r4["result"]["output"].endswith("END2") and r5["result"]["output"].endswith("END2")
        assert r6["result"] == {}, r6

        call("terminal/release", {"sessionId": sid, "terminalId": t0})
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "PIPELINED_4MIB_OK"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

#[test]
fn mock_acp_e2e_pipelined_4mib_terminal_output_and_release_does_not_drop_replies() {
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
        eprintln!("python3 not installed, skipping pipelined 4 MiB terminal E2E");
        return;
    }
    let home = TempDir::new("pipe4m-home");
    let proj = TempDir::new("pipe4m-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-pipe4m", "mock ACP pipelined 4 MiB terminal E2E").unwrap();

    let script = home.0.join("mockpipe4m.py");
    std::fs::write(&script, MOCK_ACP_PIPELINED_OUTPUT_PY).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let agents_d = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_d).unwrap();
    std::fs::write(
        agents_d.join("mockpipe4m.toml"),
        format!(
            r#"name = "mockpipe4m"
family = "acp"
launch = "python3 {}"
headless = true

[detect]
kind = "none"

[acp]
transport = "acp"
handshake_timeout_ms = 5000
enable_terminal_callbacks = true
"#,
            script.display()
        ),
    )
    .unwrap();

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    mgr.start_background_tasks();
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-pipe4m".into(),
        name: "acp-pipe4m".into(),
        agent: "mockpipe4m".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp-pipe4m", "mockpipe4m", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp-pipe4m").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-pipe-1" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session id"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.session_prompt("acp-pipe4m", "pipeline test".into(), Vec::new())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = String::from_utf8_lossy(&session.log.lock().unwrap().tail(32768)).into_owned();
        if text.contains("\"event\":\"turn_end\"") {
            assert!(
                text.contains("PIPELINED_4MIB_OK"),
                "expected pipelined 4 MiB replies to succeed in FIFO order, log={text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pipelined 4 MiB turn_end, log={text}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    mgr.stop("acp-pipe4m").unwrap();
}

const MOCK_ACP_EIGHT_4MIB_PY: &str = r#"#!/usr/bin/env python3
import json, sys

ready_file = sys.argv[1]
rpc_seq = 500
prompt_count = 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def next_id():
    global rpc_seq
    rpc_seq += 1
    return rpc_seq

def read_reply(want_id):
    while True:
        raw = sys.stdin.readline()
        assert raw, f"EOF waiting for reply {want_id}"
        msg = json.loads(raw)
        if msg.get("id") == want_id:
            return msg

def call(method, params):
    cid = next_id()
    send({"jsonrpc": "2.0", "id": cid, "method": method, "params": params})
    return read_reply(cid)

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
                "agentInfo": {"name": "mock-acp-8x4m", "version": "1.0.0"},
                "agentCapabilities": {"loadSession": False}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "acp-8x4m-1"}})
    elif method == "session/prompt":
        prompt_count += 1
        sid = "acp-8x4m-1"
        if prompt_count == 1:
            # 1. Create 8 terminals each filling a full 4 MiB ring and pipeline all 8 outputs + 8 releases.
            tids = []
            for i in range(8):
                tid = call("terminal/create", {
                    "sessionId": sid,
                    "command": "python3",
                    "args": ["-c", f"import sys; sys.stdout.write('{i}' * (4*1024*1024 + 128) + 'TAG{i}'); sys.stdout.flush()"],
                })["result"]["terminalId"]
                tids.append(tid)
            for tid in tids:
                w = call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": tid})["result"]
                assert w == {"exitCode": 0, "signal": None}, w

            out_ids = [next_id() for _ in range(8)]
            rel_ids = [next_id() for _ in range(8)]
            lines = []
            for oid, tid in zip(out_ids, tids):
                lines.append(json.dumps({"jsonrpc": "2.0", "id": oid, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": tid}}))
            for rid, tid in zip(rel_ids, tids):
                lines.append(json.dumps({"jsonrpc": "2.0", "id": rid, "method": "terminal/release", "params": {"sessionId": sid, "terminalId": tid}}))
            sys.stdout.write("\n".join(lines) + "\n")
            sys.stdout.flush()

            replies = [json.loads(sys.stdin.readline()) for _ in range(16)]
            assert [r["id"] for r in replies] == out_ids + rel_ids, [r.get("id") for r in replies]
            for i, r in enumerate(replies[:8]):
                res = r["result"]
                assert res["truncated"] is True, (i, res["truncated"])
                assert res["output"].endswith(f"TAG{i}"), i
                assert len(res["output"].encode("utf-8")) == 4 * 1024 * 1024, (i, len(res["output"]))
            for r in replies[8:]:
                assert r["result"] == {}, r

            # 2. JSON-escaped 4 MiB ANSI ESC output stays bounded <= 4 MiB escaped.
            t_esc = call("terminal/create", {
                "sessionId": sid,
                "command": "python3",
                "args": ["-c", "import sys; sys.stdout.write('\\x1b' * (4*1024*1024 + 64) + 'TAIL'); sys.stdout.flush()"],
            })["result"]["terminalId"]
            assert call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t_esc})["result"] == {"exitCode": 0, "signal": None}
            o_esc = call("terminal/output", {"sessionId": sid, "terminalId": t_esc})["result"]
            assert o_esc["truncated"] is True
            assert o_esc["output"].endswith("TAIL")
            assert len(json.dumps(o_esc["output"])) - 2 <= 4 * 1024 * 1024
            assert call("terminal/release", {"sessionId": sid, "terminalId": t_esc})["result"] == {}

            # 3. Pipeline 4 MiB output + release while signaling host to enqueue a concurrent prompt.
            t_d = call("terminal/create", {
                "sessionId": sid,
                "command": "python3",
                "args": ["-c", "import sys; sys.stdout.write('D' * (4*1024*1024 + 64) + 'DEND'); sys.stdout.flush()"],
            })["result"]["terminalId"]
            call("terminal/wait_for_exit", {"sessionId": sid, "terminalId": t_d})
            open(ready_file, "w").write("ready")
            d1, d2, d3 = next_id(), next_id(), next_id()
            sys.stdout.write(
                json.dumps({"jsonrpc": "2.0", "id": d1, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t_d}}) + "\n" +
                json.dumps({"jsonrpc": "2.0", "id": d2, "method": "terminal/output", "params": {"sessionId": sid, "terminalId": t_d}}) + "\n" +
                json.dumps({"jsonrpc": "2.0", "id": d3, "method": "terminal/release", "params": {"sessionId": sid, "terminalId": t_d}}) + "\n"
            )
            sys.stdout.flush()
            rd1 = json.loads(sys.stdin.readline())
            rd2 = json.loads(sys.stdin.readline())
            rd3 = json.loads(sys.stdin.readline())
            assert [rd1["id"], rd2["id"], rd3["id"]] == [d1, d2, d3]
            assert rd1["result"]["output"].endswith("DEND") and rd2["result"]["output"].endswith("DEND")
            assert rd3["result"] == {}

            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "EIGHT_4MIB_AND_ESC_OK"}
                    }
                }
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            send({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": sid,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": "DRAIN_PROMPT_OK"}
                    }
                }
            })
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;

#[test]
fn mock_acp_e2e_eight_4mib_outputs_escaped_output_and_prompt_during_drain() {
    if protoagent_sys::output(std::process::Command::new("python3").arg("--version")).is_err() {
        eprintln!("python3 not installed, skipping 8x4MiB terminal E2E");
        return;
    }
    let home = TempDir::new("eight4m-home");
    let proj = TempDir::new("eight4m-proj");
    let wd = proj.0.to_string_lossy().to_string();
    project_init(&wd, "acp-8x4m", "mock ACP 8x4MiB terminal E2E").unwrap();
    let ready_file = home.0.join("ready_for_prompt");

    let script = home.0.join("mock8x4m.py");
    std::fs::write(&script, MOCK_ACP_EIGHT_4MIB_PY).unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let agents_d = home.0.join("agents.d");
    std::fs::create_dir_all(&agents_d).unwrap();
    std::fs::write(
        agents_d.join("mock8x4m.toml"),
        format!(
            r#"name = "mock8x4m"
family = "acp"
launch = "python3 {script} {ready}"
headless = true

[detect]
kind = "none"

[acp]
transport = "acp"
handshake_timeout_ms = 5000
enable_terminal_callbacks = true
"#,
            script = script.display(),
            ready = ready_file.display()
        ),
    )
    .unwrap();

    let mgr = Manager::new(home.0.clone(), std::process::id() as i32);
    mgr.start_background_tasks();
    let store = Store::open_in(&home.0, &wd).unwrap();
    let a = Assignment {
        id: "acp-8x4m".into(),
        name: "acp-8x4m".into(),
        agent: "mock8x4m".into(),
        workdir: wd.clone(),
        headless: true,
        ..Assignment::default()
    };
    store.save(&a).unwrap();

    mgr.ensure("acp-8x4m", "mock8x4m", &wd, None, BTreeMap::new())
        .unwrap();
    let session = mgr.reg.get("acp-8x4m").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.snapshot().agent_session_id != "acp-8x4m-1" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session id"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    mgr.session_prompt("acp-8x4m", "run 8x4m".into(), Vec::new())
        .unwrap();

    // Wait for the agent to reach the final pipelined 4 MiB drain, then enqueue a second prompt.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready_file.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for drain phase, log={}",
            String::from_utf8_lossy(&session.log.lock().unwrap().tail(16384))
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    session
        .driver_mailbox
        .as_ref()
        .unwrap()
        .push_command(DriverCommand::Prompt {
            text: "during drain".into(),
            images: Vec::new(),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = String::from_utf8_lossy(&session.log.lock().unwrap().tail(65536)).into_owned();
        if text.contains("EIGHT_4MIB_AND_ESC_OK") && text.contains("DRAIN_PROMPT_OK") {
            assert!(
                !text.contains("write_refused"),
                "healthy session must not fail during 8x4MiB or prompt drain: {text}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for 8x4MiB + follow-up prompt completion, log={text}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    mgr.stop("acp-8x4m").unwrap();
}
