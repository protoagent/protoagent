//! Invariant 6 (PLAN §4.5.7): runaway CPU → other sessions stay responsive. One busy-loop
//! session per CPU, and an echo session must still answer input quickly. The plan names
//! cgroup `cpu.weight` (the daemon does not set it yet) and CI runners have no delegated
//! cgroups, so this checks the outcome (round-trip latency under full CPU load), not the cgroup.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_daemon::hub::HubEvent;
use protoagent_daemon::manager::Manager;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// utime + stime of a process group (the agent may run under a wrapper), in clock ticks.
fn cpu_ticks(pgid: i32) -> u64 {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let s = std::fs::read_to_string(e.path().join("stat")).ok()?;
            let f: Vec<&str> = s.rsplit_once(')')?.1.split_whitespace().collect();
            (f[2].parse() == Ok(pgid))
                .then(|| f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap())
        })
        .sum()
}

#[test]
fn busy_loops_do_not_starve_a_neighbour() {
    let home = std::env::temp_dir().join(format!("pa-inv-cpu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();
    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("spin.toml"),
        "name = \"spin\"\nlaunch = \"while :; do :; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("echo.toml"),
        "name = \"echo\"\nlaunch = \"while read -r l; do echo got:$l; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let w = workdir.to_string_lossy().to_string();
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let spinners: Vec<String> = (0..cpus).map(|i| format!("spin{i}")).collect();
    for name in &spinners {
        manager
            .create(name, "spin", &w, None, BTreeMap::new())
            .expect("spin");
    }
    manager
        .create("echo", "echo", &w, None, BTreeMap::new())
        .expect("echo");
    let echo = manager.reg.get("echo").unwrap();
    let (_, rx) = echo.hub.subscribe();
    let spin0 = manager.reg.get("spin0").unwrap();
    let spin_pid = spin0.child.lock().unwrap().as_ref().unwrap().pid;
    std::thread::sleep(Duration::from_millis(500)); // let the loops saturate the CPUs

    let ticks0 = cpu_ticks(spin_pid);
    let t0 = Instant::now();
    let mut rtts = Vec::new();
    for n in 0..30 {
        let ask = Instant::now();
        manager
            .session_write("echo", format!("ping{n}\n").as_bytes())
            .unwrap();
        let want = format!("got:ping{n}");
        let mut seen = String::new();
        while !seen.contains(&want) {
            assert!(
                ask.elapsed() < Duration::from_secs(2),
                "neighbour stalled behind {cpus} busy loops"
            );
            if let Ok(HubEvent::Output(d)) = rx.try_recv() {
                seen.push_str(&String::from_utf8_lossy(&d));
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        rtts.push(ask.elapsed());
        std::thread::sleep(Duration::from_millis(100));
    }
    let window = t0.elapsed();
    let spun = cpu_ticks(spin_pid) - ticks0;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    rtts.sort();
    eprintln!(
        "{cpus} busy loops; echo round-trip median {:?}, worst {:?}; spin0 used {:.0}% CPU",
        rtts[rtts.len() / 2],
        rtts[rtts.len() - 1],
        spun as f64 / hz / window.as_secs_f64() * 100.0
    );
    // the load is real: a busy loop got a good share of a CPU during the measurement
    assert!(
        spun as f64 / hz > window.as_secs_f64() * 0.25,
        "the busy loop did not run"
    );

    std::thread::scope(|scope| {
        for name in spinners.iter().map(String::as_str).chain(["echo"]) {
            let m = &manager;
            scope.spawn(move || m.stop(name));
        }
    });
    let _ = std::fs::remove_dir_all(&home);
}
