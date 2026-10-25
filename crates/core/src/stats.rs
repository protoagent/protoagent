use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Run {
    pub started: String,
    #[serde(default)]
    pub finished: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub peak_mem_kb: u64,
    #[serde(default)]
    pub out_bytes: u64,
    #[serde(default)]
    pub cpu_ms: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Stats {
    #[serde(default)]
    pub runs: Vec<Run>,
}

/// Ресурсы деревьев процессов по session id: агент — лидер своей сессии
/// (setsid), его шеллы/сборки/dev-серверы наследуют sid. Один проход по /proc на все сессии.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub rss_kb: u64,
    pub pids: u64,
    pub cpu_ms: u64,
    /// байты с/на диск (read_bytes/write_bytes из /proc/<pid>/io)
    pub disk_read: u64,
    pub disk_write: u64,
}

pub fn usage_by_session() -> std::collections::HashMap<i32, Usage> {
    let tick_ms = 1000 / (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64);
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) / 1024) as u64;
    let mut out: std::collections::HashMap<i32, Usage> = Default::default();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        // после "(comm)": [0]=state [3]=session [11..=14]=utime,stime,cutime,cstime [21]=rss
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let f: Vec<&str> = rest.split_whitespace().collect();
        let (Some(sid), Some(rss)) = (
            f.get(3).and_then(|x| x.parse::<i32>().ok()),
            f.get(21).and_then(|x| x.parse::<u64>().ok()),
        ) else {
            continue;
        };
        let slot = out.entry(sid).or_default();
        slot.rss_kb += rss * page_kb;
        slot.pids += 1;
        // cutime/cstime — уже завершённые потомки, с живыми не пересекаются
        slot.cpu_ms += f[11..=14]
            .iter()
            .filter_map(|x| x.parse::<u64>().ok())
            .sum::<u64>()
            * tick_ms;
        // io тоже включает reaped-потомков; чужие процессы не читаются — пропуск
        if let Ok(io) = std::fs::read_to_string(e.path().join("io")) {
            for l in io.lines() {
                let n = |p: &str| l.strip_prefix(p).and_then(|v| v.trim().parse::<u64>().ok());
                if let Some(v) = n("read_bytes:") {
                    slot.disk_read += v;
                } else if let Some(v) = n("write_bytes:") {
                    slot.disk_write += v;
                }
            }
        }
    }
    out
}

/// VmHWM из /proc/<pid>/status — пик RSS процесса (КБ).
pub fn peak_rss_kb(pid: i32) -> Option<u64> {
    let data = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in data.lines() {
        if let Some(v) = line.strip_prefix("VmHWM:") {
            let kb: u64 = v.split_whitespace().next()?.parse().ok()?;
            return Some(kb);
        }
    }
    None
}

pub fn append_run(path: &std::path::Path, run: &Run) -> Result<()> {
    let mut stats: Stats = std::fs::read(path)
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default();
    stats.runs.push(run.clone());
    if stats.runs.len() > 50 {
        stats.runs.remove(0);
    }
    crate::paths::atomic_write(path, serde_json::to_vec_pretty(&stats)?.as_slice())
}
