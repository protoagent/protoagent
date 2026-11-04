//! `Screen` returns what the agent drew, with its colours, from the daemon's grid.
//!

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::TermColor;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn screen_returns_styled_tail() {
    let home = common::temp_home("pa-screen");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    common::listen(&manager, &sock);
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("menu.toml"),
        "name = \"menu\"\nlaunch = \"printf 'Proceed?\\\\r\\\\n\\\\033[31m1. Yes\\\\033[0m\\\\r\\\\n'; sleep 30\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager
        .create(
            "m",
            "menu",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .unwrap();

    let mut conn = Connection::connect_to(&sock).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let tail = loop {
        let tail = conn.screen("m", 2).unwrap();
        if tail.len() == 2 || Instant::now() > deadline {
            break tail;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text: Vec<String> = tail
        .iter()
        .map(|l| l.iter().map(|s| s.text.as_str()).collect())
        .collect();
    assert_eq!(text, ["Proceed?", "1. Yes"]);
    assert_eq!(tail[1][0].fg, Some(TermColor::Index(1)));
    assert_eq!(tail[0][0].fg, None);

    let e = conn.screen("nope", 2).unwrap_err();
    assert!(protoagent_protocol::is_not_found(&e));
    manager.delete("m").unwrap();
}
