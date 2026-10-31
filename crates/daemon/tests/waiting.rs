//! The "waiting for the user" signal: BEL and OSC 9 from the agent and `Notify` set it, typed
//! input and `Notify clear` clear it, focus reports do not. Separate file: PROTOAGENT_HOME is
//! global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{NotifyKind, Request, SessionInfo};
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn waiting_set_and_cleared() {
    let home = std::env::temp_dir().join(format!("pa-waiting-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let m = Arc::clone(&manager);
                std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
            }
        });
    }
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

    let mut conn = Connection::connect().unwrap();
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
    let mut c = Connection::connect().unwrap();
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

    manager.delete("w").unwrap();
}
