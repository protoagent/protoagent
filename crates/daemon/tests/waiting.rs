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
