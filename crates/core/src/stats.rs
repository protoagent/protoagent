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

/// Process-tree resource usage by session id: an agent is its session leader
/// (setsid), and its shells/builds/dev-servers inherit sid. One pass over processes for all sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    /// RAM in KB: sum of RSS by sid; in cgroup — anon+shmem (matching kernel limit accounting)
    pub rss_kb: u64,
    /// tmpfs (/tmp, /dev/shm) charged to the session's cgroup, KB; not visible by sid -> 0
    pub shmem_kb: u64,
    pub pids: u64,
    pub cpu_ms: u64,
    /// bytes read/written from/to disk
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

/// Parse `key: N` / `key N` value from cgroup files.
fn kv_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once([':', ' '])?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

/// Usage of the sessions in `sids`, by session id. Only their members get the full read
/// (rusage / io): the rest of the process table costs a sid lookup each.
pub fn usage_by_session(
    sids: &std::collections::HashSet<i32>,
) -> std::collections::HashMap<i32, Usage> {
    let mut out: std::collections::HashMap<i32, Usage> = Default::default();
    for pid in protoagent_sys::pids() {
        if !protoagent_sys::live_sid(pid).is_some_and(|sid| sids.contains(&sid)) {
            continue;
        }
        if let Some(p) = protoagent_sys::proc_info(pid) {
            out.entry(p.sid).or_default().add(&Usage::from(&p));
        }
    }
    out
}

/// Process's own systemd scope (`run-*.scope`), if not shared with us:
/// without the wrapper the child lives in the daemon's cgroup, and measuring it would measure everyone.
pub fn own_scope(pid: i32) -> Option<std::path::PathBuf> {
    // systemd scopes are Linux only: elsewhere the `/proc` reads below fail every call
    if !protoagent_sys::HAS_PROCFS {
        return None;
    }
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
    // leader is the outer `sh -c` in the daemon's cgroup; its child (systemd-run) enters the scope
    let children =
        std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    let path = scoped(&pid.to_string()).or_else(|| children.split_whitespace().find_map(scoped))?;
    Some(std::path::PathBuf::from(format!("/sys/fs/cgroup{path}")))
}

/// cgroup resources: catches descendants that escaped via setsid (MCP servers, docker)
/// and session tmpfs files; cpu.stat also accumulates time of already-exited processes.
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

/// Claude Code session temp directory: `$TMPDIR/claude-<uid>/<cwd, non-alnum -> '-'>/<session id>`.
pub fn claude_tmp_dir(cwd: &str, session_id: &str) -> std::path::PathBuf {
    let uid = protoagent_sys::uid();
    std::env::temp_dir()
        .join(format!("claude-{uid}"))
        .join(crate::paths::claude_encode_path(cwd))
        .join(session_id)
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

/// What decides whether a session has a live `/loop`, read from its transcript: recurring
/// `CronCreate`s not deleted, and the delay of the last `ScheduleWakeup` (`None` after `stop`).
/// shortcut: counts creates − deletes instead of matching cron ids; match ids if one
/// session mixes several crons and deletes some.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoopScan {
    crons: i64,
    wake: Option<u64>,
}

impl LoopScan {
    pub fn of(transcript: &str) -> Self {
        let mut scan = Self::default();
        // tool_use inputs are raw JSON; the same text inside a message is escaped (\")
        for l in transcript.lines() {
            if l.contains(r#""name":"CronCreate","input""#) && l.contains(r#""recurring":true"#) {
                scan.crons += 1;
            } else if l.contains(r#""name":"CronDelete","input""#) {
                scan.crons -= 1;
            } else if let Some(i) = l.find(r#""name":"ScheduleWakeup","input":{"#) {
                let input = &l[i..];
                let stop = input.contains(r#""stop":true"#);
                let delay = input
                    .split(r#""delaySeconds":"#)
                    .nth(1)
                    .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                scan.wake = if stop { None } else { delay.or(Some(3600)) };
            } else if l.contains(r#""name":"schedule""#) {
                // Antigravity CLI `schedule` tool calls: recurring CronExpression or one-shot DurationSeconds
                if l.contains(r#""CronExpression""#) {
                    scan.crons += 1;
                } else if let Some(rest) = l.split(r#""DurationSeconds":"#).nth(1) {
                    let delay = rest
                        .trim_start_matches(['"', '\\'])
                        .split(|c: char| !c.is_ascii_digit())
                        .next()
                        .and_then(|n| n.parse().ok());
                    scan.wake = delay.or(Some(3600));
                }
            } else if l.contains(r#""name":"manage_task""#) && l.contains(r#"kill"#) {
                scan.crons = (scan.crons - 1).max(0);
            }
        }
        scan
    }

    /// A live cron, or a pending wakeup: its wake time plus 10 min not yet past `mtime`→now.
    pub fn active(&self, idle: std::time::Duration) -> bool {
        self.crons > 0 || self.wake.is_some_and(|d| idle.as_secs() <= d + 600)
    }
}

/// Whether the session has a live `/loop` (see [`LoopScan`]).
pub fn loop_active(transcript: &str, idle: std::time::Duration) -> bool {
    LoopScan::of(transcript).active(idle)
}

/// Total size of a file tree (bytes); symlinks are not followed.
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

    #[test]
    fn loop_from_agy_schedule_and_manage_task() {
        let min = Duration::from_secs(60);
        let cron = r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"schedule","args":{"CronExpression":"\"*/15 * * * *\"","Prompt":"\"check\""}}]}"#;
        let kill = r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"manage_task","args":{"Action":"\"kill\"","TaskId":"\"t1\""}}]}"#;
        let timer = r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"schedule","args":{"DurationSeconds":"600","Prompt":"\"ping\""}}]}"#;
        assert!(loop_active(cron, min));
        assert!(!loop_active(&format!("{cron}\n{kill}"), min));
        assert!(loop_active(timer, min));
        assert!(!loop_active(timer, Duration::from_secs(600 + 601)));
    }
}
