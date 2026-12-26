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
        if let Some(p) = protoagent_sys::proc_info_if(pid, |p| !p.zombie && sids.contains(&p.sid)) {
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
        scan.feed_lines(transcript);
        scan
    }

    /// Folds transcript lines into `self` with a fast substring pre-filter.
    pub fn feed_lines(&mut self, chunk: &str) {
        // tool_use inputs are raw JSON; the same text inside a message is escaped (\")
        for l in chunk.lines() {
            if !l.contains("Cron")
                && !l.contains("ScheduleWakeup")
                && !l.contains("schedule")
                && !l.contains("manage_task")
            {
                continue;
            }
            if l.contains(r#""name":"CronCreate","input""#) && l.contains(r#""recurring":true"#) {
                self.crons += 1;
            } else if l.contains(r#""name":"CronDelete","input""#) {
                self.crons -= 1;
            } else if let Some(i) = l.find(r#""name":"ScheduleWakeup","input":{"#) {
                let input = &l[i..];
                let stop = input.contains(r#""stop":true"#);
                let delay = input
                    .split(r#""delaySeconds":"#)
                    .nth(1)
                    .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                self.wake = if stop { None } else { delay.or(Some(3600)) };
            } else if l.contains(r#""name":"schedule""#) {
                // Antigravity CLI `schedule` tool calls: recurring CronExpression or one-shot DurationSeconds
                if l.contains(r#""CronExpression""#) {
                    self.crons += 1;
                } else if let Some(rest) = l.split(r#""DurationSeconds":"#).nth(1) {
                    let delay = rest
                        .trim_start_matches(['"', '\\'])
                        .split(|c: char| !c.is_ascii_digit())
                        .next()
                        .and_then(|n| n.parse().ok());
                    self.wake = delay.or(Some(3600));
                }
            } else if l.contains(r#""name":"manage_task""#) && l.contains(r#"kill"#) {
                self.crons = (self.crons - 1).max(0);
            }
        }
    }

    /// A live cron, or a pending wakeup: its wake time plus 10 min not yet past `mtime`→now.
    pub fn active(&self, idle: std::time::Duration) -> bool {
        self.crons > 0 || self.wake.is_some_and(|d| idle.as_secs() <= d + 600)
    }
}

/// Incremental file-backed [`LoopScan`] checkpointed by `(offset, ino, head)`.
///
/// Only newly appended bytes are read and scanned; truncation, inode replacement, or a changed
/// file prefix resets the scan and reads from byte 0.
#[derive(Debug, Clone, Default)]
pub struct IncrementalLoopScan {
    scan: LoopScan,
    offset: u64,
    ino: u64,
    head: Vec<u8>,
}

const LOOP_HEAD_LEN: usize = 1024;

impl IncrementalLoopScan {
    /// Updates the scan with bytes appended to `path` since the last call.
    pub fn update_file(&mut self, path: &std::path::Path) -> LoopScan {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::{FileExt, MetadataExt};

        let Ok(mut f) = std::fs::File::open(path) else {
            *self = Self::default();
            return LoopScan::default();
        };
        let Ok(md) = f.metadata() else {
            *self = Self::default();
            return LoopScan::default();
        };
        let head_changed = !self.head.is_empty() && {
            let mut h = [0u8; LOOP_HEAD_LEN];
            let n = self.head.len().min(LOOP_HEAD_LEN);
            f.read_exact_at(&mut h[..n], 0).is_err() || h[..n] != self.head[..n]
        };
        if md.len() < self.offset || md.ino() != self.ino || head_changed {
            *self = Self::default();
            self.ino = md.ino();
        } else if md.len() == self.offset {
            return self.scan;
        }
        let mut tail = Vec::new();
        if f.seek(SeekFrom::Start(self.offset)).is_err() || f.read_to_end(&mut tail).is_err() {
            *self = Self::default();
            return LoopScan::default();
        }
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let more = LOOP_HEAD_LEN.saturating_sub(self.head.len()).min(done);
        self.head.extend_from_slice(&tail[..more]);
        if done > 0 {
            self.scan
                .feed_lines(&String::from_utf8_lossy(&tail[..done]));
            self.offset += done as u64;
        }
        if done < tail.len() {
            let mut view = self.scan;
            view.feed_lines(&String::from_utf8_lossy(&tail[done..]));
            view
        } else {
            self.scan
        }
    }
}

/// Whether the session has a live `/loop` (see [`LoopScan`]).
pub fn loop_active(transcript: &str, idle: std::time::Duration) -> bool {
    LoopScan::of(transcript).active(idle)
}

/// Total size of a file tree (bytes); symlinks are not followed.
/// Bounded by depth and entry count so huge/deep directories cannot stall callers.
pub fn dir_size(path: &std::path::Path) -> u64 {
    const MAX_DEPTH: usize = 32;
    const MAX_ENTRIES: usize = 100_000;
    let mut remaining = MAX_ENTRIES;
    dir_size_bounded(path, 0, MAX_DEPTH, &mut remaining)
}

fn dir_size_bounded(
    path: &std::path::Path,
    depth: usize,
    max_depth: usize,
    remaining: &mut usize,
) -> u64 {
    if depth >= max_depth || *remaining == 0 {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for e in rd.flatten() {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        total += match e.file_type() {
            Ok(t) if t.is_dir() => dir_size_bounded(&e.path(), depth + 1, max_depth, remaining),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        };
    }
    total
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

    #[test]
    fn incremental_loop_scan_matches_full_scan_across_cuts_and_rewrite() {
        let dir = std::env::temp_dir().join(format!("pa-loop-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.jsonl");
        let full = concat!(
            r#"{"type":"user","text":"hello"}"#,
            "\n",
            r#"{"name":"CronCreate","input":{"cron":"*/10 * * * *","recurring":true}}"#,
            "\n",
            r#"{"name":"ScheduleWakeup","input":{"delaySeconds":900,"prompt":"p"}}"#,
            "\n",
            r#"{"name":"CronDelete","input":{"id":"c1"}}"#,
            "\n",
            r#"{"name":"ScheduleWakeup","input":{"stop":true}}"#,
            "\n",
        );
        let bytes = full.as_bytes();
        let mut inc = super::IncrementalLoopScan::default();
        for cut in [15, 50, 105, 160, 210, bytes.len() - 3, bytes.len()] {
            std::fs::write(&file, &bytes[..cut]).unwrap();
            let got = inc.update_file(&file);
            let expected = super::LoopScan::of(&String::from_utf8_lossy(&bytes[..cut]));
            assert_eq!(got, expected, "mismatch at cut {cut}");
        }
        // Rewrite shorter with an active cron resets cleanly.
        let rewritten = r#"{"name":"CronCreate","input":{"recurring":true}}"#.to_string() + "\n";
        std::fs::write(&file, &rewritten).unwrap();
        assert_eq!(inc.update_file(&file), super::LoopScan::of(&rewritten));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dir_size_sums_nested_files_and_respects_bounds() {
        let dir = std::env::temp_dir().join(format!("pa-dir-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.join("root.bin"), [0u8; 5]).unwrap();
        std::fs::write(nested.join("leaf.bin"), [0u8; 7]).unwrap();

        assert_eq!(super::dir_size(&dir), 12);
        let mut remaining = 100usize;
        assert_eq!(super::dir_size_bounded(&dir, 0, 1, &mut remaining), 5);
        let mut remaining = 0usize;
        assert_eq!(super::dir_size_bounded(&dir, 0, 10, &mut remaining), 0);
        // With a budget of 1 entry, only one child of `dir` is visited (filesystem order).
        let mut remaining = 1usize;
        assert!(super::dir_size_bounded(&dir, 0, 10, &mut remaining) <= 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
