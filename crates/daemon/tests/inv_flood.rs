//! Invariant 1 (PLAN §4.5.7): an agent writes 1 GB in seconds → daemon memory stays within
//! budget, the log rotates, a second session keeps answering. 1 GB in release builds; an
//! unoptimized daemon (artifact regexes) is several times slower, so debug runs 256 MB —
//! still three full log rotations.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::hub::HubEvent;
use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BYTES: u64 = if cfg!(debug_assertions) {
    256_000_000
} else {
    1_000_000_000
};

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap()
}

#[test]
fn gigabyte_of_output_keeps_memory_bounded_and_neighbours_responsive() {
    let home = std::env::temp_dir().join(format!("pa-inv-flood-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    let line = "x".repeat(100);
    std::fs::write(
        agents.join("flood.toml"),
        format!("name = \"flood\"\nlaunch = \"yes {line} | head -c {BYTES}\"\n\n[detect]\nkind = \"none\"\n"),
    )
    .unwrap();
    std::fs::write(
        agents.join("echo.toml"),
        "name = \"echo\"\nlaunch = \"while read -r l; do echo got:$l; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let w = workdir.to_string_lossy().to_string();
    manager
        .create("echo", "echo", &w, None, BTreeMap::new())
        .expect("echo");
    let echo = manager.reg.get("echo").unwrap();
    let (_, rx) = echo.hub.subscribe();
    let rss0 = rss_kb();

    manager
        .create("flood", "flood", &w, None, BTreeMap::new())
        .expect("flood");
    let flood = manager.reg.get("flood").unwrap();
    let t0 = Instant::now();
    let (mut peak, mut worst, mut n) = (rss0, Duration::ZERO, 0u32);
    while flood.snapshot().status == protoagent_protocol::Status::Running {
        assert!(
            t0.elapsed() < Duration::from_secs(120),
            "the flood took longer than 2 min"
        );
        // the neighbour must answer while the flood runs
        n += 1;
        let ask = Instant::now();
        manager
            .session_write("echo", format!("ping{n}\n").as_bytes())
            .unwrap();
        let want = format!("got:ping{n}");
        let mut seen = String::new();
        while !seen.contains(&want) {
            assert!(
                ask.elapsed() < Duration::from_secs(1),
                "neighbour stalled during the flood"
            );
            if let Ok(HubEvent::Output(d)) = rx.try_recv() {
                seen.push_str(&String::from_utf8_lossy(&d));
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        worst = worst.max(ask.elapsed());
        peak = peak.max(rss_kb());
        std::thread::sleep(Duration::from_millis(100));
    }
    let secs = t0.elapsed().as_secs_f64();
    let produced = flood.out_bytes.load(std::sync::atomic::Ordering::Relaxed);
    let logs: Vec<u64> = std::fs::read_dir(home.join("logs"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("flood."))
        .map(|e| e.metadata().unwrap().len())
        .collect();
    eprintln!(
        "{:.0} MB in {secs:.1}s ({:.0} MB/s); RSS {} → peak {} MB; neighbour worst {:?} over {n} pings; logs {:?} MB",
        produced as f64 / 1e6,
        produced as f64 / 1e6 / secs,
        rss0 / 1024,
        peak / 1024,
        worst,
        logs.iter().map(|b| b / 1_000_000).collect::<Vec<_>>()
    );
    assert!(produced >= BYTES, "the whole flood went through");
    assert!(
        peak - rss0 < 200 * 1024,
        "daemon memory grew by {} MB",
        (peak - rss0) / 1024
    );
    assert!(logs.len() >= 2, "log rotated");
    assert!(
        logs.iter().sum::<u64>() <= 4 * 64 * 1024 * 1024,
        "rotation keeps disk bounded"
    );
}
