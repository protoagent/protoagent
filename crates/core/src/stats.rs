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
/// (setsid), его шеллы/сборки/dev-серверы наследуют sid. Один проход по процессам на все сессии.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    /// RAM, КБ: сумма RSS по sid; в cgroup — anon+shmem (как считает лимит ядра)
    pub rss_kb: u64,
    /// tmpfs (/tmp, /dev/shm), заряженный на cgroup сессии, КБ; по sid не видно — 0
    pub shmem_kb: u64,
    pub pids: u64,
    pub cpu_ms: u64,
    /// байты с/на диск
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

impl From<&protoagent_sys::ProcInfo> for Usage {
    fn from(p: &protoagent_sys::ProcInfo) -> Self {
        Usage {
            rss_kb: p.rss_kb,
            pids: 1,
            cpu_ms: p.cpu_ms,
            disk_read: p.disk_read,
            disk_write: p.disk_write,
            ..Default::default()
        }
    }
}

/// Значение `key: N` / `key N` из файлов cgroup.
fn kv_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once([':', ' '])?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

pub fn usage_by_session() -> std::collections::HashMap<i32, Usage> {
    let mut out: std::collections::HashMap<i32, Usage> = Default::default();
    for p in protoagent_sys::processes() {
        out.entry(p.sid).or_default().add(&Usage::from(&p));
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
    for pid in procs.split_whitespace().filter_map(|p| p.parse().ok()) {
        if let Some(p) = protoagent_sys::proc_info(pid) {
            u.add(&Usage::from(&p));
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
pub fn claude_tmp_dir(cwd: &str, session_id: &str) -> std::path::PathBuf {
    let slug: String = cwd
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
/// `<claude projects>/<encoded cwd>/<session id>/subagents`.
pub fn claude_subagents_dir(cwd: &str, session_id: &str) -> std::path::PathBuf {
    crate::paths::claude_projects_dir()
        .join(crate::paths::claude_encode_path(cwd))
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

/// Transcript of a Claude Code session: `<claude projects>/<encoded cwd>/<session id>.jsonl`.
pub fn claude_transcript(cwd: &str, session_id: &str) -> std::path::PathBuf {
    crate::paths::claude_projects_dir()
        .join(crate::paths::claude_encode_path(cwd))
        .join(format!("{session_id}.jsonl"))
}

/// Whether the session has a live `/loop`: a recurring `CronCreate` not deleted, or a pending
/// `ScheduleWakeup` (last one not `stop`, its wake time plus 10 min not yet past `mtime`→now).
/// shortcut: counts creates − deletes instead of matching cron ids; match ids if one
/// session mixes several crons and deletes some.
pub fn loop_active(transcript: &str, idle: std::time::Duration) -> bool {
    let (mut crons, mut wake): (i64, Option<u64>) = (0, None);
    // tool_use inputs are raw JSON; the same text inside a message is escaped (\")
    for l in transcript.lines() {
        if l.contains(r#""name":"CronCreate","input""#) && l.contains(r#""recurring":true"#) {
            crons += 1;
        } else if l.contains(r#""name":"CronDelete","input""#) {
            crons -= 1;
        } else if let Some(i) = l.find(r#""name":"ScheduleWakeup","input":{"#) {
            let input = &l[i..];
            let stop = input.contains(r#""stop":true"#);
            let delay = input
                .split(r#""delaySeconds":"#)
                .nth(1)
                .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
            wake = if stop { None } else { delay.or(Some(3600)) };
        }
    }
    crons > 0 || wake.is_some_and(|d| idle.as_secs() <= d + 600)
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

#[cfg(test)]
mod tests {
    use super::loop_active;
    use std::time::Duration;

    #[test]
    fn loop_from_cron_and_wakeup() {
        let min = Duration::from_secs(60);
        let cron = r#"{"name":"CronCreate","input":{"cron":"*/30 * * * *","recurring":true}}"#;
        let del = r#"{"name":"CronDelete","input":{"id":"x"}}"#;
        let wake = r#"{"name":"ScheduleWakeup","input":{"delaySeconds":1200,"prompt":"p"}}"#;
        let stop = r#"{"name":"ScheduleWakeup","input":{"stop":true}}"#;
        assert!(loop_active(cron, min));
        assert!(!loop_active(&format!("{cron}\n{del}"), min));
        assert!(loop_active(wake, min));
        assert!(!loop_active(wake, Duration::from_secs(1200 + 601)));
        assert!(!loop_active(&format!("{wake}\n{stop}"), min));
        // a mention in a message is escaped JSON, not a call
        assert!(!loop_active(
            r#"{"text":"\"name\":\"CronCreate\",\"input\""}"#,
            min
        ));
    }
}
