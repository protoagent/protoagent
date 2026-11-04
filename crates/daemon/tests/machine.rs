//! `machine`: the node's load for the gauges (M6 stage 6). A real daemon on a temp socket.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn machine_stats_are_sane() {
    let home = std::env::temp_dir().join(format!("pa-mach-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let m = Arc::clone(&manager);
            std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
        }
    });
    let mut conn = Connection::connect().unwrap();
    // the first call measures CPU over ~1 s, the second averages since the first
    for _ in 0..2 {
        let m = protoagent_core::daemon::machine(&mut conn).unwrap();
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
