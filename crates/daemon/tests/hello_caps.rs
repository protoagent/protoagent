//! The daemon reports every `cap::ALL` name in its `HelloAck`, so clients can skip fallbacks.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::cap;
use protoagent_protocol::client::Connection;
use std::sync::Arc;

#[test]
fn hello_ack_reports_all_caps() {
    let home = common::temp_home("pa-hello-caps");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);

    let conn = Connection::connect_to(&sock).unwrap();
    for name in cap::ALL {
        assert_eq!(conn.supports(name), Some(true), "cap {name}");
    }
    let ui_conn = Connection::connect_to_as(&sock, "ui/test").unwrap();
    for name in cap::ALL {
        assert_eq!(ui_conn.supports(name), Some(true), "ui cap {name}");
    }
    let _ = std::fs::remove_dir_all(&home);
}
