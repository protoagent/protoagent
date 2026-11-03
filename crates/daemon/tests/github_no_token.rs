//! A node without a GitHub token says so through the protocol ("No GitHub token on <node>"),
//! instead of the client filling in with its own. Separate file: the env is process-global.

use protoagent_core::daemon::{github, github_pr};
use protoagent_core::github::Problem;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn a_node_without_a_token_reports_no_token() {
    let home = std::path::PathBuf::from(format!("/tmp/claude-1000/pa-gn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    // no env token, and neither `gh` nor `git` on PATH; GitHub itself is unreachable
    std::env::remove_var("GITHUB_TOKEN");
    std::env::remove_var("GH_TOKEN");
    std::env::set_var("PATH", home.join("empty"));
    std::env::set_var("PROTOAGENT_GITHUB_API", "http://127.0.0.1:1");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let m = Arc::clone(&manager);
            std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
        }
    });
    let mut conn = Connection::connect().unwrap();
    let urls = vec!["https://github.com/o/r/pull/7".to_string()];
    let v = github(&mut conn, urls, vec![], true).unwrap();
    assert_eq!(v.problem, Some(Problem::NoToken));
    assert_eq!(v.viewer, None);
    assert!(v.entries.is_empty());
    let e = github_pr(&mut conn, "https://github.com/o/r/pull/7").unwrap_err();
    assert!(e.to_string().contains("no token"), "{e}");
    let _ = std::fs::remove_dir_all(&home);
}
