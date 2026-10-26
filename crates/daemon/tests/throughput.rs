//! Attach throughput under a flood: bytes/s that reach a normal client, PTY read sizes, and
//! how often the hub drops the client (EOF → reattach). `cargo test --release -p
//! protoagent-daemon --test throughput -- --ignored --nocapture`
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::{AttachEvent, Connection};
use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
#[ignore]
fn flood_reaches_the_client() {
    let home = std::env::temp_dir().join(format!("pa-throughput-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    // seq: short lines, like real build/log output
    std::fs::write(
        agents.join("flood.toml"),
        "name = \"flood\"\nlaunch = \"seq 1 100000000\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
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
    manager
        .create(
            "flood",
            "flood",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");
    let session = manager.reg.get("flood").unwrap();

    let t0 = Instant::now();
    let (mut got, mut drops, mut frames) = (0u64, 0u32, 0u64);
    let mut cursor = 0u64;
    while t0.elapsed() < Duration::from_secs(5) {
        let mut conn = Connection::connect().unwrap();
        let mut stream = conn.attach_at("flood", cursor).unwrap();
        loop {
            if t0.elapsed() >= Duration::from_secs(5) {
                break;
            }
            match stream.pump_with(|d| {
                got += d.len() as u64;
                frames += 1;
            }) {
                Ok(Some(AttachEvent::Gap { .. }))
                | Ok(Some(AttachEvent::TailEnd { .. }))
                | Ok(_) => {}
                Err(_) => {
                    drops += 1;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        cursor = stream.cursor;
    }
    let produced = session.out_bytes.load(std::sync::atomic::Ordering::Relaxed);
    let secs = t0.elapsed().as_secs_f64();
    eprintln!(
        "produced {:.1} MB/s, received {:.1} MB/s ({:.0}%), frames {} (avg {} B), drops {}",
        produced as f64 / secs / 1e6,
        got as f64 / secs / 1e6,
        got as f64 * 100.0 / produced.max(1) as f64,
        frames,
        got / frames.max(1),
        drops
    );
    let _ = manager.stop("flood");
}
