//! `machine`: the node's load for the gauges (M6 stage 6). A real daemon on a temp socket.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::sync::Arc;

#[test]
fn machine_stats_are_sane() {
    let home = common::temp_home("pa-mach");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let mut conn = Connection::connect_to(&sock).unwrap();
    // unprimed (no `run`): the first call reports 0, the second averages since the first
    for _ in 0..2 {
        let m = protoagent_core::client::daemon::machine(&mut conn).unwrap();
        assert!((0.0..=100.0).contains(&m.cpu_pct), "{m:?}");
        assert!(
            m.cores > 0 && m.mem_total > 0 && m.mem_used <= m.mem_total,
            "{m:?}"
        );
        assert!(m.disk_total > 0 && m.disk_used <= m.disk_total, "{m:?}");
        assert_eq!(m.disk_path, home.to_string_lossy());
        assert!(m.uptime_s > 0 && m.load1 >= 0.0 && m.agents == 0, "{m:?}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn health_exposes_live_runtime_metrics() {
    let home = common::temp_home("pa-health-rt");
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    let mut conn = Connection::connect_to(&sock).unwrap();

    let resp = conn.call(&protoagent_protocol::Request::Health).unwrap();
    let health: protoagent_protocol::Health =
        serde_json::from_value(resp.data.expect("health data")).unwrap();
    let rt = health.runtime.expect("Health::runtime must be populated");
    assert!(rt.num_workers >= 2, "expected >= 2 tokio workers: {rt:?}");
    assert!(
        rt.num_alive_tasks >= 1,
        "expected alive server tasks: {rt:?}"
    );
    assert!(
        rt.rpc_fast_in_flight >= 1,
        "health runs on rpc-fast lane: {rt:?}"
    );

    // Subsequent I/O RPC completes cleanly and server remains responsive.
    let _ = protoagent_core::client::daemon::machine(&mut conn).unwrap();
    let resp2 = conn.call(&protoagent_protocol::Request::Health).unwrap();
    let health2: protoagent_protocol::Health =
        serde_json::from_value(resp2.data.expect("health data 2")).unwrap();
    let rt2 = health2.runtime.expect("Health::runtime 2");
    assert_eq!(rt2.rpc_io_in_flight, 0, "io lane drained: {rt2:?}");
    assert_eq!(rt2.rpc_io_queue_depth, 0, "io queue drained: {rt2:?}");
    let _ = std::fs::remove_dir_all(&home);
}
