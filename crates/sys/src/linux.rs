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

/// `(start time in clock ticks, comm)` from `/proc/<pid>/stat` alone: pid + start time name a
/// process, comm changes on exec.
pub fn started(pid: i32) -> Option<(u64, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (head, rest) = stat.rsplit_once(')')?;
    // after "(comm)": [19]=starttime
    let start = rest.split_whitespace().nth(19)?.parse().ok()?;
    Some((start, head.split_once('(')?.1.to_string()))
}

/// The session id of a live process (`None` for a zombie or a process that cannot be read):
/// one read of `/proc/<pid>/stat`.
pub fn live_sid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (sid, zombie) = stat_sid(&stat)?;
    (!zombie).then_some(sid)
}

/// (session, zombie) from a `/proc/<pid>/stat` line; fields count from the last ')'.
fn stat_sid(stat: &str) -> Option<(i32, bool)> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut f = rest.split_whitespace();
    let state = f.next()?;
    // after the state: ppid, pgrp, session
    let sid = f.nth(2)?.parse().ok()?;
    Some((sid, state == "Z"))
}

/// (ms per clock tick, KB per page): system constants, read once.
fn units() -> (u64, u64) {
    static UNITS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *UNITS.get_or_init(|| {
        // SAFETY: sysconf only reads a system constant; no pointers involved.
        let tick_ms = 1000 / (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64);
        // SAFETY: as above.
        let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) / 1024) as u64;
        (tick_ms, page_kb)
    })
}

/// `/proc/<pid>/stat`; comm may contain spaces and parentheses, so fields count from the last ')'.
fn parse_stat(pid: i32, stat: &str) -> Option<ProcInfo> {
    let (tick_ms, page_kb) = units();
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

/// Whether this OS exposes `/proc` (used for Linux cgroup scope lookups).
pub const HAS_PROCFS: bool = true;

/// Opens `ssh -- <host>` in an interactive terminal window (reaped off-thread).
pub fn open_ssh_terminal(host: &str) -> std::io::Result<()> {
    let tries: [(&str, &[&str]); 4] = [
        ("x-terminal-emulator", &["-e", "ssh", "--"]),
        ("gnome-terminal", &["--", "ssh", "--"]),
        ("konsole", &["-e", "ssh", "--"]),
        ("xterm", &["-e", "ssh", "--"]),
    ];
    for (bin, args) in tries {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(args).arg(host);
        if crate::spawn_detached(&mut cmd).is_ok() {
            return Ok(());
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("no terminal found: run `ssh {host}` yourself"),
    ))
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("xdg-open").arg(url))
}

/// Opens a local file or directory with its default application.
pub fn open_path(path: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("xdg-open").arg(path))
}

/// Reveals a local file or directory in the desktop file manager via Freedesktop FileManager1,
/// falling back to opening its parent directory with `xdg-open`.
pub fn reveal_path(path: &str) -> std::io::Result<()> {
    let uri = format!("file://{path}");
    let dbus = crate::spawn_detached(std::process::Command::new("dbus-send").args([
        "--session",
        "--dest=org.freedesktop.FileManager1",
        "--type=method_call",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1.ShowItems",
        &format!("array:string:{uri}"),
        "string:",
    ]));
    if dbus.is_ok() {
        return Ok(());
    }
    let parent = std::path::Path::new(path)
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or(path);
    crate::spawn_detached(std::process::Command::new("xdg-open").arg(parent))
}

/// Desktop notification; no notification daemon or no `notify-send` just means no popup.
pub fn notify(summary: &str) {
    let _ = crate::spawn_detached(
        std::process::Command::new("notify-send").args(["--app-name=protoagent", summary]),
    );
}

/// Whole-machine CPU ticks `(busy, total)` since boot, from the `cpu` line of /proc/stat.
pub fn cpu_ticks() -> Option<(u64, u64)> {
    parse_cpu_ticks(&std::fs::read_to_string("/proc/stat").ok()?)
}

/// user nice system idle iowait irq softirq steal …; idle + iowait are not busy.
fn parse_cpu_ticks(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let f: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse().ok())
        .collect();
    // guest/guest_nice (8, 9) are already counted in user/nice
    let total: u64 = f.iter().take(8).sum();
    let idle = f.get(3)? + f.get(4).unwrap_or(&0);
    Some((total - idle, total))
}

/// `(used, total)` RAM in bytes; used = total − MemAvailable, as `free` counts it.
pub fn memory() -> (u64, u64) {
    std::fs::read_to_string("/proc/meminfo").map_or((0, 0), |m| parse_meminfo(&m))
}

fn parse_meminfo(m: &str) -> (u64, u64) {
    // "MemTotal:   16000 kB"
    let kb = |key: &str| {
        m.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k == key).then(|| v.split_whitespace().next()?.parse::<u64>().ok())?
        })
    };
    let kb = |key| kb(key).map(|v| v * 1024);
    let total = kb("MemTotal").unwrap_or(0);
    let avail = kb("MemAvailable").or_else(|| kb("MemFree")).unwrap_or(0);
    (total.saturating_sub(avail), total)
}

/// The first number of a one-line /proc file (`loadavg`, `uptime`).
fn first_f64(file: &str) -> f64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

pub fn load1() -> f32 {
    first_f64("/proc/loadavg") as f32
}

pub fn uptime_s() -> u64 {
    first_f64("/proc/uptime") as u64
}

/// `renameat2(RENAME_NOREPLACE)`; EEXIST when `to` exists. See `crate::rename_noreplace`.
pub(crate) fn rename_excl_raw(from: &std::ffi::CStr, to: &std::ffi::CStr) -> std::io::Result<()> {
    // SAFETY: both pointers are NUL-terminated C strings borrowed for the duration of the call;
    // AT_FDCWD makes the paths resolve like rename(2).
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn stat_sid_reads_state_and_session_after_the_comm() {
        // comm with a space and a ')': fields count from the last one
        let line = "42 (a b) c) S 1 7 9 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0";
        assert_eq!(super::stat_sid(line), Some((9, false)));
        assert_eq!(super::stat_sid("43 (sh) Z 1 7 11 0"), Some((11, true)));
        assert_eq!(super::stat_sid("44 sh S 1"), None);
    }

    #[test]
    fn machine_proc_files() {
        let stat = "cpu  100 5 50 800 20 3 2 10 7 0\ncpu0 1 2 3 4 5 6 7 8 0 0\nintr 1\n";
        assert_eq!(super::parse_cpu_ticks(stat), Some((170, 990)));
        let mem = "MemTotal:       16000 kB\nMemFree:  1000 kB\nMemAvailable:   4000 kB\n";
        assert_eq!(super::parse_meminfo(mem), (12000 * 1024, 16000 * 1024));
        assert_eq!(
            super::parse_meminfo("MemTotal: 10 kB\nMemFree: 4 kB\n"),
            (6144, 10240)
        );
        assert!(super::memory().1 > 0 && super::uptime_s() > 0);
        assert!(super::cpu_ticks().is_some_and(|(b, t)| b <= t && t > 0));
    }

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
