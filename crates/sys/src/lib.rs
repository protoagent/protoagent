//! The only place with `#[cfg(target_os)]`: process table, reaping, desktop helpers.
//! Each build has exactly one implementation (`linux.rs` or `macos.rs`) with the same free
//! functions; this crate knows OS facts only, policy stays in the crates above it.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

/// One process as the OS reports it.
#[derive(Debug, Clone, Default)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub zombie: bool,
    pub comm: String,
    pub rss_kb: u64,
    /// user + system time, reaped children included
    pub cpu_ms: u64,
    /// bytes read from / written to storage, reaped children included; 0 if unreadable
    pub disk_read: u64,
    pub disk_write: u64,
}

/// All processes that can be read (one pass: stats, detect, health).
pub fn processes() -> Vec<ProcInfo> {
    pids().into_iter().filter_map(proc_info).collect()
}

/// Pids of every process in session `sid`: descendants that moved to their own process group
/// (job control in a shell) are still members, so a group kill alone misses them.
pub fn session_members(sid: i32) -> Vec<i32> {
    // sid and state only: a full `proc_info` per process read io / rusage nobody used here
    pids()
        .into_iter()
        .filter(|&pid| live_sid(pid) == Some(sid))
        .collect()
}

/// `waitid(P_ALL, WEXITED | WNOWAIT)`: blocks until a child exits and returns its pid
/// without reaping it, so the caller can leave children it does not own to their waiter.
pub fn peek_exited() -> std::io::Result<Option<i32>> {
    // SAFETY: siginfo_t is plain data, all-zero is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid, writable siginfo_t that outlives the call.
    let rc = unsafe { libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED | libc::WNOWAIT) };
    if rc == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid succeeded with WEXITED, so the kernel filled the child fields.
    let pid = unsafe { info.si_pid() };
    Ok((pid > 0).then_some(pid))
}

/// The real user id of this process.
pub fn uid() -> u32 {
    // SAFETY: getuid cannot fail and touches no memory.
    unsafe { libc::getuid() }
}

/// Online CPU cores (not the process's affinity mask).
pub fn cores() -> u32 {
    // SAFETY: sysconf only reads a system constant; no pointers involved.
    unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as u32
}

/// `(used, total)` bytes of the filesystem holding `path`; used counts root-reserved blocks,
/// as `df` does. `(0, 0)` if it cannot be read.
pub fn disk_usage(path: &std::path::Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    // SAFETY: statvfs is plain data, all-zero is a valid value.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `st` a writable statvfs, both outlive the call.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let frsize = st.f_frsize as u64;
    let total = st.f_blocks as u64 * frsize;
    (total.saturating_sub(st.f_bfree as u64 * frsize), total)
}

/// Run a helper without waiting for it; reap it off-thread so it does not linger as a zombie.
fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_members_match_the_full_walk() {
        let me = std::process::id() as i32;
        // SAFETY: getsid(0) reads this process's session id; no pointers involved.
        let sid = unsafe { libc::getsid(0) };
        let fast = super::session_members(sid);
        assert!(fast.contains(&me), "{fast:?}");
        let full: Vec<i32> = super::processes()
            .into_iter()
            .filter(|p| p.sid == sid && !p.zombie)
            .map(|p| p.pid)
            .collect();
        // a member can start or exit between the two walks; ours is in both
        assert!(full.contains(&me));
        assert!(
            fast.iter().filter(|p| !full.contains(p)).count() <= 2,
            "{fast:?} vs {full:?}"
        );
    }

    #[test]
    fn sees_itself() {
        let me = std::process::id() as i32;
        let p = super::proc_info(me).expect("own process is readable");
        // SAFETY: getsid/getpgid only read process attributes.
        let (sid, pgid) = unsafe { (libc::getsid(0), libc::getpgid(0)) };
        assert_eq!((p.pid, p.sid, p.pgid, p.zombie), (me, sid, pgid, false));
        assert!(p.ppid > 0 && p.rss_kb > 0 && !p.comm.is_empty(), "{p:?}");
        // the whole table, not just the newest processes: own parent and init are older
        let pids = super::pids();
        // SAFETY: getppid only reads the parent pid.
        let parent = unsafe { libc::getppid() };
        assert!(pids.contains(&me) && pids.contains(&parent) && pids.contains(&1));
        let (used, total) = super::disk_usage(std::path::Path::new("/"));
        assert!(total > 0 && used <= total && super::cores() > 0);
        assert!(super::processes().iter().any(|p| p.pid == me));
        let started = super::started(me).expect("own start time");
        assert_eq!(super::started(me), Some(started.clone()));
        assert_eq!(started.1, p.comm);
        assert!(!super::args(me).expect("own argv").is_empty());
        assert!(super::env(me)
            .expect("own env")
            .iter()
            .any(|kv| kv.contains('=')));
    }

    #[test]
    fn session_members_cover_leader_and_descendants() {
        use std::os::unix::process::CommandExt;
        // a session leader with a descendant: both are members of the session
        let mut leader = std::process::Command::new("sh");
        leader.args(["-c", "sleep 30 & wait"]);
        // SAFETY: setsid is async-signal-safe and runs between fork and exec.
        unsafe {
            leader.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            })
        };
        let mut child = leader.spawn().expect("spawn");
        let sid = child.id() as i32;
        let mut members = Vec::new();
        for _ in 0..100 {
            members = super::session_members(sid);
            if members.len() >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for pid in &members {
            // SAFETY: kill takes plain integers.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let _ = child.wait();
        assert!(members.len() >= 2, "{members:?}");
    }

    #[test]
    fn peek_exited_leaves_the_child_to_its_waiter() {
        let mut child = std::process::Command::new("true")
            .spawn()
            .expect("spawn true");
        let pid = child.id() as i32;
        // other tests may spawn children too; wait until ours shows up
        loop {
            match super::peek_exited() {
                Ok(Some(p)) if p == pid => break,
                Ok(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                Err(e) => panic!("waitid: {e}"),
            }
        }
        // not reaped: wait() still gets the status
        assert!(child.wait().expect("child still waitable").success());
    }
}
