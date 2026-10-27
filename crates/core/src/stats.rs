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
    /// RAM, КБ: сумма RSS по sid; в cgroup — anon+shmem (как считает лимит ядра)
    pub rss_kb: u64,
    /// tmpfs (/tmp, /dev/shm), заряженный на cgroup сессии, КБ; по sid не видно — 0
    pub shmem_kb: u64,
    pub pids: u64,
    pub cpu_ms: u64,
    /// байты с/на диск (read_bytes/write_bytes из `/proc/<pid>/io`)
    pub disk_read: u64,
    pub disk_write: u64,
}

impl Usage {
    fn add(&mut self, o: &Usage) {
        self.rss_kb += o.rss_kb;
        self.shmem_kb += o.shmem_kb;
        self.pids += o.pids;
        self.cpu_ms += o.cpu_ms;
        self.disk_read += o.disk_read;
        self.disk_write += o.disk_write;
    }
}

/// Один процесс из /proc/<pid>: (sid, его ресурсы).
fn proc_usage(dir: &std::path::Path) -> Option<(i32, Usage)> {
    // SAFETY: sysconf only reads a system constant; no pointers involved.
    let tick_ms = 1000 / (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64);
    // SAFETY: as above.
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) / 1024) as u64;
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    // после "(comm)": [0]=state [3]=session [11..=14]=utime,stime,cutime,cstime [21]=rss
    let (_, rest) = stat.rsplit_once(')')?;
    let f: Vec<&str> = rest.split_whitespace().collect();
    let sid = f.get(3)?.parse::<i32>().ok()?;
    let rss = f.get(21)?.parse::<u64>().ok()?;
    let mut u = Usage {
        rss_kb: rss * page_kb,
        pids: 1,
        // cutime/cstime — уже завершённые потомки, с живыми не пересекаются
        cpu_ms: f[11..=14]
            .iter()
            .filter_map(|x| x.parse::<u64>().ok())
            .sum::<u64>()
            * tick_ms,
        ..Default::default()
    };
    // io тоже включает reaped-потомков; чужие процессы не читаются — пропуск
    if let Ok(io) = std::fs::read_to_string(dir.join("io")) {
        u.disk_read = kv_u64(&io, "read_bytes").unwrap_or(0);
        u.disk_write = kv_u64(&io, "write_bytes").unwrap_or(0);
    }
    Some((sid, u))
}

/// Значение `key: N` / `key N` из файлов /proc и cgroup.
fn kv_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once([':', ' '])?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

pub fn usage_by_session() -> std::collections::HashMap<i32, Usage> {
    let mut out: std::collections::HashMap<i32, Usage> = Default::default();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for e in dir.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some((sid, u)) = proc_usage(&e.path()) {
            out.entry(sid).or_default().add(&u);
        }
    }
    out
}

/// Собственный systemd-scope процесса (`run-*.scope`), если он не общий с нами:
/// без обёртки ребёнок живёт в cgroup демона, и мерить её — мерить всех.
pub fn own_scope(pid: i32) -> Option<std::path::PathBuf> {
    let cg = |p: &str| {
        std::fs::read_to_string(format!("/proc/{p}/cgroup"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("0::").map(String::from))
            })
    };
    let mine = cg("self");
    let scoped = |p: &str| cg(p).filter(|c| c.ends_with(".scope") && Some(c) != mine.as_ref());
    // лидер — внешний `sh -c` в cgroup демона; в scope уходит его ребёнок (systemd-run)
    let children =
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    let path = scoped(&pid.to_string()).or_else(|| children.split_whitespace().find_map(scoped))?;
    Some(std::path::PathBuf::from(format!("/sys/fs/cgroup{path}")))
}

/// Ресурсы cgroup: ловит и потомков, ушедших через setsid (MCP-серверы, docker),
/// и tmpfs-файлы сессии; cpu.stat копит время уже умерших процессов.
pub fn cgroup_usage(cg: &std::path::Path) -> Option<Usage> {
    let mem = std::fs::read_to_string(cg.join("memory.stat")).ok()?;
    let procs = std::fs::read_to_string(cg.join("cgroup.procs")).unwrap_or_default();
    let mut u = Usage::default();
    for pid in procs.split_whitespace() {
        if let Some((_, p)) = proc_usage(&std::path::Path::new("/proc").join(pid)) {
            u.add(&p);
        }
    }
    let shmem = kv_u64(&mem, "shmem").unwrap_or(0) / 1024;
    u.rss_kb = kv_u64(&mem, "anon").unwrap_or(0) / 1024 + shmem;
    u.shmem_kb = shmem;
    if let Some(us) = std::fs::read_to_string(cg.join("cpu.stat"))
        .ok()
        .and_then(|s| kv_u64(&s, "usage_usec"))
    {
        u.cpu_ms = us / 1000;
    }
    Some(u)
}

/// Временная папка сессии Claude Code: `$TMPDIR/claude-<uid>/<cwd, не-алфанум → '-'>/<session id>`.
pub fn claude_tmp_dir(workdir: &str, session_id: &str) -> std::path::PathBuf {
    let slug: String = workdir
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    // SAFETY: getuid cannot fail and touches no memory.
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir()
        .join(format!("claude-{uid}"))
        .join(slug)
        .join(session_id)
}

/// Subagent transcripts of a Claude Code session:
/// `<claude projects>/<encoded workdir>/<session id>/subagents`.
pub fn claude_subagents_dir(workdir: &str, session_id: &str) -> std::path::PathBuf {
    crate::paths::claude_projects_dir()
        .join(crate::paths::claude_encode_path(workdir))
        .join(session_id)
        .join("subagents")
}

/// (total, active) `agent-*.jsonl` files in `dir`; active = modified within `active_within`.
pub fn subagent_counts(dir: &std::path::Path, active_within: std::time::Duration) -> (u64, u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let now = std::time::SystemTime::now();
    let (mut total, mut active) = (0, 0);
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("agent-") && name.ends_with(".jsonl")) {
            continue;
        }
        total += 1;
        let age = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok());
        // a future mtime (clock skew) errs in duration_since: count it as active
        if age.is_none_or(|a| a <= active_within) {
            active += 1;
        }
    }
    (total, active)
}

/// Размер дерева файлов (байты), симлинки не раскрываются.
pub fn dir_size(path: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// VmHWM из `/proc/<pid>/status` — пик RSS процесса (КБ).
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
