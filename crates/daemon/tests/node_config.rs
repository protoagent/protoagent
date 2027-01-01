//! End-to-end test for `Request::NodeConfig`: returns installed client metadata and
//! user-level (`~`) agent configs over a real daemon socket.

mod common;

use protoagent_core::client::daemon::node_config;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::sync::Arc;

#[test]
fn node_config_returns_clients_and_user_configs_over_socket() {
    let home = common::temp_home("pa-node-cfg-e2e");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);

    let mut conn = Connection::connect_to(&sock).unwrap();
    let cfg = node_config(&mut conn, false)
        .expect("node_config RPC succeeds")
        .expect("daemon advertises cap::NODE_CONFIG");
    assert!(!cfg.home.is_empty());
    let ids: Vec<&str> = cfg.clients.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        ["claude", "agy", "codex", "opencode", "gemini", "kimi", "cursor", "shell"]
    );

    // Explicit refresh re-probes cleanly and returns the same client roster.
    let refreshed = node_config(&mut conn, true)
        .expect("refresh node_config RPC succeeds")
        .expect("daemon advertises cap::NODE_CONFIG");
    assert_eq!(refreshed.clients.len(), 8);
    assert!(refreshed.clients.iter().any(|c| c.id == "shell"));
}
