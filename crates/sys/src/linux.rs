//! Linux: `/proc`, `prctl`, `xdg-open`, `notify-send`.

use crate::ProcInfo;

pub fn pids() -> Vec<i32> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

pub fn proc_info(pid: i32) -> Option<ProcInfo> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut p = parse_stat(pid, &stat)?;
    // io includes reaped children too; other users' processes are unreadable — stay 0
    if let Ok(io) = std::fs::read_to_string(format!("/proc/{pid}/io")) {
        p.disk_read = kv_u64(&io, "read_bytes").unwrap_or(0);
        p.disk_write = kv_u64(&io, "write_bytes").unwrap_or(0);
    }
    Some(p)
}

/// `/proc/<pid>/stat`; comm may contain spaces and parentheses, so fields count from the last ')'.
fn parse_stat(pid: i32, stat: &str) -> Option<ProcInfo> {
    // SAFETY: sysconf only reads a system constant; no pointers involved.
    let tick_ms = 1000 / (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64);
    // SAFETY: as above.
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) / 1024) as u64;
    let (head, rest) = stat.rsplit_once(')')?;
    let comm = head.split_once('(')?.1;
    // after "(comm)": [0]=state [1]=ppid [2]=pgrp [3]=session [11..=14]=utime,stime,cutime,cstime [21]=rss
    let f: Vec<&str> = rest.split_whitespace().collect();
    let num = |i: usize| f.get(i)?.parse::<i64>().ok();
    Some(ProcInfo {
        pid,
        ppid: num(1)? as i32,
        pgid: num(2)? as i32,
        sid: num(3)? as i32,
        zombie: f.first() == Some(&"Z"),
        comm: comm.to_string(),
        rss_kb: num(21)? as u64 * page_kb,
        // cutime/cstime are already finished children, they do not overlap the live ones
        cpu_ms: (11..=14).filter_map(num).sum::<i64>() as u64 * tick_ms,
        ..Default::default()
    })
}

/// `key: N` / `key N` from /proc files.
fn kv_u64(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once([':', ' '])?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

fn nul_list(pid: i32, file: &str) -> Option<Vec<String>> {
    let data = std::fs::read(format!("/proc/{pid}/{file}")).ok()?;
    let data = data.strip_suffix(b"\0").unwrap_or(&data);
    Some(
        data.split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// argv of a process.
pub fn args(pid: i32) -> Option<Vec<String>> {
    nul_list(pid, "cmdline")
}

/// Environment of a process as `KEY=value` (own user's processes only).
pub fn env(pid: i32) -> Option<Vec<String>> {
    nul_list(pid, "environ")
}

/// Path of a process's executable (own user's processes only).
pub fn exe_path(pid: i32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// Orphaned descendants are re-parented to us instead of init. `Ok(true)`: supported.
pub fn become_subreaper() -> std::io::Result<bool> {
    // SAFETY: PR_SET_CHILD_SUBREAPER takes an integer flag; no pointers involved.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(true)
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("xdg-open").arg(url))
}

/// Desktop notification; no notification daemon or no `notify-send` just means no popup.
pub fn notify(summary: &str) {
    let _ = crate::spawn_detached(
        std::process::Command::new("notify-send").args(["--app-name=protoagent", summary]),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn stat_with_parens_in_comm() {
        let s = "42 (a) (b) S 1 40 41 0 -1 0 0 0 0 0 7 3 2 1 20 0 1 0 0 0 5 0";
        let p = super::parse_stat(42, s).expect("parses");
        assert_eq!(
            (p.comm.as_str(), p.ppid, p.pgid, p.sid),
            ("a) (b", 1, 40, 41)
        );
        assert!(!p.zombie && p.rss_kb > 0);
        let z = super::parse_stat(1, &s.replace(" S ", " Z ")).expect("parses");
        assert!(z.zombie);
    }
}
