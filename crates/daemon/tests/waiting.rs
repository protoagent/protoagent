//! The "waiting for the user" signal: BEL and OSC 9 from the agent and `Notify` set it, typed
//! input and `Notify clear` clear it, focus reports do not; `Hook` sorts prompts by asker.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NotifyKind, Request, SessionInfo};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn waiting_set_and_cleared() {
    let home = common::temp_home("pa-waiting");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // rings the bell once, then sends every non-empty input line back as an OSC 9 notification
    std::fs::write(
        agents.join("bell.toml"),
        r#"name = "bell"
launch = '''echo "$PROTOAGENT_SESSION" > sess.txt; printf '\a'; while read l; do [ -n "$l" ] && printf '\033]9;%s\007' "$l"; done'''

[detect]
kind = "none"
"#,
    )
    .unwrap();

    let mut conn = Connection::connect_to(&sock).unwrap();
    let mut wait = |what: &str, ok: &dyn Fn(&SessionInfo) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let list = conn.list().unwrap();
            let s = list.iter().find(|s| s.name == "w").expect("session w");
            if ok(s) {
                return s.clone();
            }
            assert!(Instant::now() < deadline, "{what}: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let waiting = |s: &SessionInfo| !s.waiting_since.is_empty();

    manager
        .create(
            "w",
            "bell",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();
    wait("BEL sets waiting", &waiting);
    assert_eq!(
        std::fs::read_to_string(workdir.join("sess.txt")).unwrap(),
        "w\n",
        "PROTOAGENT_SESSION in the agent's environment"
    );

    // a pane gaining and losing focus is not an answer
    let mut c = Connection::connect_to(&sock).unwrap();
    c.input("w", b"\x1b[I\x1b[O").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    wait("focus reports keep waiting", &waiting);

    // an empty line: typed input clears, the agent prints nothing back. Ctrl-U first: the
    // focus bytes above still sit in the tty line buffer and would come back as OSC 9.
    c.input("w", b"\x15\r").unwrap();
    wait("input clears", &|s| !waiting(s));

    // a line comes back as OSC 9
    c.input("w", b"pick one\r").unwrap();
    let s = wait("OSC 9 sets waiting", &|s| {
        waiting(s) && !s.waiting_msg.is_empty()
    });
    assert_eq!(s.waiting_msg, "pick one");

    let notify = |c: &mut Connection, kind, message: &str| {
        c.call(&Request::Notify {
            name: "w".into(),
            kind,
            message: message.into(),
            worker: false,
        })
        .unwrap();
    };
    notify(&mut c, NotifyKind::Clear, "");
    wait("Notify clear", &|s| !waiting(s) && s.waiting_msg.is_empty());
    notify(&mut c, NotifyKind::Wait, "Claude needs your permission");
    let s = wait("Notify wait", &waiting);
    assert_eq!(s.waiting_msg, "Claude needs your permission");

    // Stop: the turn ended, nothing is asked; a prompt makes it busy
    notify(&mut c, NotifyKind::Clear, "");
    wait("prompt: busy", &|s| !waiting(s) && !s.idle);
    notify(&mut c, NotifyKind::Stop, "done");
    let s = wait("Stop: idle, not waiting", &|s| !waiting(s) && s.idle);
    assert!(!s.idle_since.is_empty());
    // a notification at the end of the turn is not a question
    c.input("w", b"after stop\r").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    wait("idle ignores OSC 9", &|s| !waiting(s) && s.idle);

    // a turn that ends on a question waits for the answer
    notify(
        &mut c,
        NotifyKind::Stop,
        "Plan is ready.\n\n**Merge it?**\n",
    );
    let s = wait("Stop with a question", &|s| waiting(s) && s.idle);
    assert_eq!(s.waiting_msg, "**Merge it?**");
    c.input("w", b"\x15\r").unwrap();
    wait("answered: idle", &|s| !waiting(s) && s.idle);

    // a menu between turns still counts
    notify(&mut c, NotifyKind::Wait, "Claude needs your permission");
    wait("Notify wait while idle", &|s| waiting(s) && s.idle);
    c.input("w", b"\x15\r").unwrap();
    wait("menu answered", &|s| !waiting(s));

    // a hook's raw JSON: the daemon tells a subagent's prompt from the main agent's
    let hook = |c: &mut Connection, raw: &str| {
        c.call(&Request::Hook {
            name: "w".into(),
            raw: raw.into(),
        })
        .unwrap();
    };
    hook(
        &mut c,
        r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","agent_id":"a1"}"#,
    );
    let s = wait("a subagent asks", &waiting);
    assert_eq!(s.waiting_msg, "Claude needs your permission to use Bash");
    hook(
        &mut c,
        r#"{"hook_event_name":"Stop","last_assistant_message":"Queue is full."}"#,
    );
    std::thread::sleep(Duration::from_millis(100));
    wait("the main turn's end keeps it", &|s| waiting(s) && s.idle);
    hook(
        &mut c,
        r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#,
    );
    wait("the subagent's end takes it", &|s| !waiting(s) && s.idle);

    manager.delete("w").unwrap();
}

#[test]
fn osc7501_probe_and_status_drive_turn_state() {
    let home = common::temp_home("pa-osc7501");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // Sends OSC 7501 probe, reads the daemon's capability reply, then echoes each input word
    // as an OSC 7501 state transition.
    // dd reads the whole reply (a leftover would join the next line), and probe.txt appears
    // only after the tty is back in line mode, so the test types into line mode
    let reply_len = protoagent_core::extract::OSC7501_REPLY.len();
    std::fs::write(
        agents.join("osc7501.toml"),
        format!(r#"name = "osc7501"
launch = '''stty raw -echo 2>/dev/null || true; printf '\033]7501;?\007'; dd bs=1 count={reply_len} of=probe.tmp 2>/dev/null; stty -raw 2>/dev/null || true; mv probe.tmp probe.txt; while read l; do case "$l" in work) printf '\033]7501;state=working\007' ;; block) printf '\033]7501;state=blocked:kind=permission:msg=QWxsb3cgZGVwbG95Pw==\007' ;; done) printf '\033]7501;state=done\007' ;; esac; done'''

[detect]
kind = "none"
"#),
    )
    .unwrap();

    let mut conn = Connection::connect_to(&sock).unwrap();
    let mut wait = |what: &str, ok: &dyn Fn(&SessionInfo) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let list = conn.list().unwrap();
            let s = list.iter().find(|s| s.name == "o").expect("session o");
            if ok(s) {
                return s.clone();
            }
            assert!(Instant::now() < deadline, "{what}: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    manager
        .create(
            "o",
            "osc7501",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();

    // Wait for probe reply to be written by the child.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(b) = std::fs::read(workdir.join("probe.txt")) {
            if b.len() >= reply_len {
                let s = String::from_utf8_lossy(&b);
                assert!(
                    s.contains("7501;?:states="),
                    "expected OSC 7501 reply, got {s:?}"
                );
                break;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for probe.txt");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut c = Connection::connect_to(&sock).unwrap();
    // Flush any remaining bytes from the probe reply in the tty line buffer, then drive states.
    c.input("o", b"\x15\r").unwrap();
    c.input("o", b"done\r").unwrap();
    wait("done sets idle", &|s| s.idle && s.waiting_since.is_empty());

    c.input("o", b"work\r").unwrap();
    wait("working clears idle", &|s| {
        !s.idle && s.waiting_since.is_empty()
    });

    c.input("o", b"block\r").unwrap();
    let s = wait("blocked sets waiting", &|s| !s.waiting_since.is_empty());
    assert_eq!(s.waiting_msg, "Allow deploy?");

    c.input("o", b"done\r").unwrap();
    wait("done clears waiting and sets idle", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    manager.delete("o").unwrap();
}

#[test]
fn multi_agent_hooks_drive_turn_state_and_redact_secrets() {
    let home = common::temp_home("pa-hooks-multi");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    std::fs::create_dir_all(&workdir).unwrap();
    // Place stub overrides in the home layer so builtin profiles can replace `launch` with sleep.
    let agents = home.join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();

    for prof in [
        "gemini", "qwen", "kimi", "cursor", "vibe", "codex", "cline", "my-codex",
    ] {
        std::fs::write(
            agents.join(format!("{prof}.toml")),
            format!("name = \"{prof}\"\nlaunch = \"sleep 60\"\n\n[detect]\nkind = \"none\"\n"),
        )
        .unwrap();
        manager
            .create(
                &format!("s-{prof}"),
                prof,
                &workdir.to_string_lossy(),
                None,
                BTreeMap::new(),
            )
            .unwrap();
    }

    let mut conn = Connection::connect_to(&sock).unwrap();
    let wait =
        |conn: &mut Connection, name: &str, what: &str, ok: &dyn Fn(&SessionInfo) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let list = conn.list().unwrap();
                let s = list
                    .iter()
                    .find(|s| s.name == name)
                    .unwrap_or_else(|| panic!("session {name}"));
                if ok(s) {
                    return s.clone();
                }
                assert!(Instant::now() < deadline, "{name} {what}: {s:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
    let send_hook = |conn: &mut Connection, name: &str, raw: &str| {
        conn.call(&Request::Hook {
            name: name.into(),
            raw: raw.into(),
        })
        .unwrap();
    };

    // Gemini: BeforeAgent -> Notification with secret redacted -> AfterAgent.
    send_hook(
        &mut conn,
        "s-gemini",
        r#"{"hook_event_name":"BeforeAgent","session_id":"gem-1"}"#,
    );
    wait(&mut conn, "s-gemini", "BeforeAgent", &|s| {
        !s.idle && s.agent_session_id == "gem-1"
    });
    send_hook(
        &mut conn,
        "s-gemini",
        r#"{"hook_event_name":"Notification","message":"Cookie: a=1; session=supersecret99"}"#,
    );
    let gs = wait(&mut conn, "s-gemini", "redacted Notification", &|s| {
        !s.waiting_since.is_empty()
    });
    assert!(gs.waiting_msg.contains("[REDACTED]"), "{}", gs.waiting_msg);
    assert!(
        !gs.waiting_msg.contains("supersecret99"),
        "{}",
        gs.waiting_msg
    );
    send_hook(
        &mut conn,
        "s-gemini",
        r#"{"hook_event_name":"AfterAgent","prompt_response":"All done."}"#,
    );
    wait(&mut conn, "s-gemini", "AfterAgent", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    // Qwen: subagent PermissionRequest survives main Stop until SubagentStop.
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"PermissionRequest","agent_id":"sub-1","tool_name":"Shell"}"#,
    );
    let qs = wait(&mut conn, "s-qwen", "PermissionRequest", &|s| {
        !s.waiting_since.is_empty()
    });
    assert_eq!(qs.waiting_msg, "Qwen needs your permission to use Shell");
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"Stop","session_id":"qwen-root","last_assistant_message":"Waiting."}"#,
    );
    wait(&mut conn, "s-qwen", "Stop keeps subagent wait", &|s| {
        s.idle && !s.waiting_since.is_empty() && s.agent_session_id == "qwen-root"
    });
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"SubagentStop","agent_id":"sub-1"}"#,
    );
    wait(&mut conn, "s-qwen", "SubagentStop clears wait", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    // Kimi: agent_name prompt cleared by PermissionResult deny.
    send_hook(
        &mut conn,
        "s-kimi",
        r#"{"hook_event_name":"PermissionRequest","agent_name":"rev","tool_name":"Edit"}"#,
    );
    wait(&mut conn, "s-kimi", "PermissionRequest", &|s| {
        !s.waiting_since.is_empty()
    });
    send_hook(
        &mut conn,
        "s-kimi",
        r#"{"hook_event_name":"PermissionResult","agent_name":"rev","decision":"deny"}"#,
    );
    wait(&mut conn, "s-kimi", "PermissionResult deny", &|s| {
        s.waiting_since.is_empty()
    });

    // Cursor: root binding, invalid session_id rejected, stop idles.
    send_hook(
        &mut conn,
        "s-cursor",
        r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"cur-1"}"#,
    );
    wait(&mut conn, "s-cursor", "beforeSubmitPrompt", &|s| {
        !s.idle && s.agent_session_id == "cur-1"
    });
    send_hook(
        &mut conn,
        "s-cursor",
        r#"{"hook_event_name":"beforeSubmitPrompt","session_id":"--last"}"#,
    );
    send_hook(
        &mut conn,
        "s-cursor",
        r#"{"hook_event_name":"beforeSubmitPrompt","session_id":"../escape"}"#,
    );
    send_hook(
        &mut conn,
        "s-cursor",
        r#"{"hook_event_name":"stop","last_assistant_message":"Done."}"#,
    );
    let cs = wait(&mut conn, "s-cursor", "stop", &|s| s.idle);
    assert_eq!(cs.agent_session_id, "cur-1");

    // Vibe: child approval survives root post_agent until child post_agent.
    send_hook(
        &mut conn,
        "s-vibe",
        r#"{"hook_event_name":"notification","notification_type":"approval_requested","parent_session_id":"root","agent_name":"child-v"}"#,
    );
    wait(&mut conn, "s-vibe", "child approval", &|s| {
        !s.waiting_since.is_empty()
    });
    send_hook(
        &mut conn,
        "s-vibe",
        r#"{"hook_event_name":"post_agent","session_id":"vibe-1","response":"Done."}"#,
    );
    wait(&mut conn, "s-vibe", "root post_agent keeps child", &|s| {
        s.idle && !s.waiting_since.is_empty() && s.agent_session_id == "vibe-1"
    });
    send_hook(
        &mut conn,
        "s-vibe",
        r#"{"hook_event_name":"post_agent","parent_session_id":"root","agent_name":"child-v"}"#,
    );
    wait(&mut conn, "s-vibe", "child post_agent clears", &|s| {
        s.idle && s.waiting_since.is_empty()
    });

    // Codex: 14-event hooks + legacy notify backwards-compatibility.
    send_hook(
        &mut conn,
        "s-codex",
        r#"{"hook_event_name":"permissionRequest","tool_name":"shell"}"#,
    );
    wait(&mut conn, "s-codex", "permissionRequest", &|s| {
        !s.waiting_since.is_empty()
    });
    send_hook(
        &mut conn,
        "s-codex",
        r#"{"hook_event_name":"interrupt","thread_id":"cx-1","reason":"stopped"}"#,
    );
    wait(&mut conn, "s-codex", "interrupt", &|s| {
        s.idle && s.waiting_since.is_empty() && s.agent_session_id == "cx-1"
    });
    send_hook(
        &mut conn,
        "s-codex",
        r#"{"type":"agent-turn-complete","thread-id":"cx-2","last-assistant-message":"All done."}"#,
    );
    wait(&mut conn, "s-codex", "legacy notify", &|s| {
        s.idle && s.agent_session_id == "cx-2"
    });

    // Malformed JSON, unknown events, foreign profile hooks, and Cline payloads are ignored.
    for ignored in [
        "not json",
        r#"{"hook_event_name":"TotallyUnknown"}"#,
        r#"{"hook_event_name":"Stop","session_id":"foreign-claude","last_assistant_message":"x"}"#,
        r#"{"clineVersion":"3.0.77","hookName":"TaskComplete","taskId":"t1"}"#,
    ] {
        send_hook(&mut conn, "s-gemini", ignored);
    }
    let gs_after = wait(&mut conn, "s-gemini", "still idle", &|s| s.idle);
    assert_eq!(gs_after.agent_session_id, "gem-1");

    // Cline session ignores stray Claude Stop completely.
    send_hook(
        &mut conn,
        "s-cline",
        r#"{"hook_event_name":"Stop","session_id":"cline-leak","last_assistant_message":"bad"}"#,
    );
    std::thread::sleep(Duration::from_millis(80));
    let cl_after = wait(&mut conn, "s-cline", "cline unchanged", &|s| !s.idle);
    assert_eq!(cl_after.agent_session_id, "");

    // Custom my-codex receives Codex stop with workspace_roots + thread_id (not misclassified as Cursor).
    send_hook(
        &mut conn,
        "s-my-codex",
        r#"{"hook_event_name":"stop","thread_id":"cx-custom","workspace_roots":["/repo"],"last_assistant_message":"Done."}"#,
    );
    wait(&mut conn, "s-my-codex", "my-codex stop", &|s| {
        s.idle && s.agent_session_id == "cx-custom"
    });

    // Qwen ignores idle_prompt/auth_success notifications and child StopFailure does not idle main.
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"UserPromptSubmit","session_id":"qwen-root"}"#,
    );
    wait(&mut conn, "s-qwen", "qwen busy", &|s| !s.idle);
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"Notification","notification_type":"idle_prompt","message":"idle"}"#,
    );
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"Notification","notification_type":"auth_success","message":"ok"}"#,
    );
    send_hook(
        &mut conn,
        "s-qwen",
        r#"{"hook_event_name":"StopFailure","agent_id":"sub-q","session_id":"child-q"}"#,
    );
    std::thread::sleep(Duration::from_millis(80));
    let q_still = wait(&mut conn, "s-qwen", "still busy", &|s| !s.idle);
    assert!(q_still.waiting_since.is_empty());
    assert_eq!(q_still.agent_session_id, "qwen-root");

    // Vibe keeps closing question after post_agent followed by notification turn_completed.
    send_hook(
        &mut conn,
        "s-vibe",
        r#"{"hook_event_name":"post_agent","session_id":"vibe-2","last_assistant_message":"Merge it now?"}"#,
    );
    send_hook(
        &mut conn,
        "s-vibe",
        r#"{"hook_event_name":"notification","notification_type":"turn_completed"}"#,
    );
    std::thread::sleep(Duration::from_millis(80));
    let v_after = wait(&mut conn, "s-vibe", "keeps closing question", &|s| {
        s.idle && !s.waiting_since.is_empty()
    });
    assert_eq!(v_after.waiting_msg, "Merge it now?");

    // Empty-password URL token and multi-line TurnEnd secrets are never surfaced.
    send_hook(
        &mut conn,
        "s-gemini",
        r#"{"hook_event_name":"Notification","message":"https://SEC11:@api.stripe.com/v1"}"#,
    );
    let gs_url = wait(&mut conn, "s-gemini", "redacts empty-pass url", &|s| {
        !s.waiting_since.is_empty() && s.waiting_msg.contains("stripe.com")
    });
    assert!(
        gs_url.waiting_msg.contains("[REDACTED]"),
        "{}",
        gs_url.waiting_msg
    );
    assert!(
        !gs_url.waiting_msg.contains("SEC11"),
        "{}",
        gs_url.waiting_msg
    );

    send_hook(
        &mut conn,
        "s-gemini",
        r#"{"hook_event_name":"AfterAgent","prompt_response":"tokens:\n  - MULTILINESEC\n\nMerge it now?"}"#,
    );
    let gs_ml = wait(
        &mut conn,
        "s-gemini",
        "multiline TurnEnd keeps only question",
        &|s| s.idle && !s.waiting_since.is_empty() && s.waiting_msg == "Merge it now?",
    );
    assert_eq!(gs_ml.waiting_msg, "Merge it now?");
    assert!(
        !gs_ml.waiting_msg.contains("MULTILINESEC"),
        "{}",
        gs_ml.waiting_msg
    );

    for prof in [
        "gemini", "qwen", "kimi", "cursor", "vibe", "codex", "cline", "my-codex",
    ] {
        manager.delete(&format!("s-{prof}")).unwrap();
    }
}
