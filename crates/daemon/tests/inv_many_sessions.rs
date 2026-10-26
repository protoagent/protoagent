//! Invariant 5 (PLAN §4.5.7): 100 concurrent streaming sessions → daemon RSS is stable, it does
//! not grow with the output volume. Each session streams `PER_SESSION` bytes and stays alive.
//! Memory is measured once every session has streamed `WARM` bytes (its screen history is full
//! by then) and compared with the peak over the rest of the stream, three times the warm-up.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SESSIONS: usize = 100;
/// An unoptimized daemon parses far slower (screen emulator, artifact regexes): less in debug.
const PER_SESSION: u64 = if cfg!(debug_assertions) {
    4_000_000
} else {
    16_000_000
};
const WARM: u64 = PER_SESSION / 4;

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap()
}

#[test]
fn hundred_streaming_sessions_keep_memory_flat() {
    let home = std::env::temp_dir().join(format!("pa-inv-many-{}", std::process::id()));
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
        agents.join("stream.toml"),
        format!(
            "name = \"stream\"\nlaunch = \"yes {line} | head -c {PER_SESSION}; exec sleep 1000\"\n\n[detect]\nkind = \"none\"\n"
        ),
    )
    .unwrap();
    let w = workdir.to_string_lossy().to_string();
    let rss_idle = rss_kb();
    let t0 = Instant::now();
    let sessions: Vec<_> = (0..SESSIONS)
        .map(|i| {
            let name = format!("s{i}");
            manager
                .create(&name, "stream", &w, None, BTreeMap::new())
                .expect("create");
            manager.reg.get(&name).unwrap()
        })
        .collect();
    let streamed = |min: u64| {
        sessions
            .iter()
            .all(|s| s.out_bytes.load(Ordering::Relaxed) >= min)
    };
    let wait = |min: u64, peak: &mut u64| {
        while !streamed(min) {
            assert!(
                t0.elapsed() < Duration::from_secs(180),
                "streaming took longer than 3 min"
            );
            *peak = (*peak).max(rss_kb());
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let mut ignored = 0;
    wait(WARM, &mut ignored);
    let rss_warm = rss_kb();
    let t_warm = t0.elapsed();
    let mut peak = rss_warm;
    wait(PER_SESSION, &mut peak);
    let rss_end = rss_kb();
    peak = peak.max(rss_end);
    let total: u64 = sessions
        .iter()
        .map(|s| s.out_bytes.load(Ordering::Relaxed))
        .sum();
    eprintln!(
        "{SESSIONS} sessions, {} MB in {:.1}s (warm-up {:.1}s); RSS idle {} → warm {} → peak {} → end {} MB",
        total / 1_000_000,
        t0.elapsed().as_secs_f64(),
        t_warm.as_secs_f64(),
        rss_idle / 1024,
        rss_warm / 1024,
        peak / 1024,
        rss_end / 1024
    );
    // three quarters of the output (300 MB in debug) went through after the warm-up
    assert!(
        peak.saturating_sub(rss_warm) < 64 * 1024,
        "daemon memory grew by {} MB with output volume",
        (peak - rss_warm) / 1024
    );

    std::thread::scope(|scope| {
        for i in 0..SESSIONS {
            let m = &manager;
            scope.spawn(move || m.stop(&format!("s{i}")));
        }
    });
    let _ = std::fs::remove_dir_all(&home);
}
