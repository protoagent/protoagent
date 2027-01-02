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

pub mod sandbox;

/// Whether this build targets macOS (used for macOS-specific UI layout such as the unified header).
pub const IS_MACOS: bool = cfg!(target_os = "macos");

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

/// Batched single-pass variant of [`session_members`] for stopping many sessions at once:
/// scans the process table once and groups live member pids by their session id.
pub fn session_members_map(sids: &[i32]) -> std::collections::HashMap<i32, Vec<i32>> {
    use std::collections::{HashMap, HashSet};
    let wanted: HashSet<i32> = sids.iter().copied().filter(|&sid| sid > 0).collect();
    if wanted.is_empty() {
        return HashMap::new();
    }
    let mut out: HashMap<i32, Vec<i32>> = HashMap::new();
    for pid in pids() {
        if let Some(sid) = live_sid(pid) {
            if wanted.contains(&sid) {
                out.entry(sid).or_default().push(pid);
            }
        }
    }
    out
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

/// Pids of children spawned by `spawn_own`; a process-wide reaper (the daemon's) leaves them
/// to their own wait. Held across spawn + insert, so any zombie the reaper peeks at is
/// already registered.
static OWN: std::sync::Mutex<std::collections::BTreeSet<i32>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
/// Signalled when a pid leaves `OWN`: the reaper waits on it instead of spinning.
static OWN_GONE: std::sync::Condvar = std::sync::Condvar::new();

/// Spawns `cmd` and hands the child to `wait`, which must wait for it. A reaper that calls
/// `wait_if_own` first does not steal the child (which would fail the wait with ECHILD).
/// Every short-lived child of the daemon process goes through here, core's git / gh included.
pub fn spawn_own<T>(
    cmd: &mut std::process::Command,
    wait: impl FnOnce(std::process::Child) -> std::io::Result<T>,
) -> std::io::Result<T> {
    /// Drops the pid from `OWN` even if `wait` panics: the reaper would block on it forever.
    struct Registered(i32);
    impl Drop for Registered {
        fn drop(&mut self) {
            OWN.lock().unwrap().remove(&self.0);
            OWN_GONE.notify_all();
        }
    }
    let (child, _reg) = {
        let mut own = OWN.lock().unwrap();
        let child = cmd.spawn()?;
        let pid = child.id() as i32;
        own.insert(pid);
        (child, Registered(pid))
    };
    wait(child)
}

/// `Command::output()` through `spawn_own`, with stdin closed.
pub fn output(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn_own(cmd, |child| child.wait_with_output())
}

/// Searches `PATH` (or accepts an explicit path containing `/`) for an executable file named `bin`.
pub fn find_in_path(bin: &str) -> Option<std::path::PathBuf> {
    find_in_path_in(bin, std::env::var_os("PATH").as_deref())
}

/// Deterministic variant of [`find_in_path`] searching an explicit `PATH` value.
pub fn find_in_path_in(
    bin: &str,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    if bin.is_empty() {
        return None;
    }
    if bin.contains('/') {
        let p = std::path::PathBuf::from(bin);
        return is_executable_file(&p).then_some(p);
    }
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(bin);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

/// Runs `cmd` through `spawn_own` with stdin closed and kills it if it exceeds `timeout`.
/// Output streams are drained on short helper threads (capped at `16 KiB` each) so noisy CLIs
/// never block on a full pipe or allocate unbounded memory.
/// Returns `Ok(None)` on timeout.
pub fn output_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<Option<std::process::Output>> {
    use std::io::Read;
    use std::process::Stdio;
    const MAX_CAPTURE: usize = 16 * 1024;

    fn drain(mut r: impl Read) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 2048];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = MAX_CAPTURE.saturating_sub(out.len());
            if room > 0 {
                out.extend_from_slice(&buf[..n.min(room)]);
            }
        }
        out
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn_own(cmd, |mut child| {
        let out_pipe = child.stdout.take();
        let err_pipe = child.stderr.take();
        let out_t = std::thread::spawn(move || out_pipe.map(drain).unwrap_or_default());
        let err_t = std::thread::spawn(move || err_pipe.map(drain).unwrap_or_default());

        let deadline = std::time::Instant::now() + timeout;
        let status = loop {
            match child.try_wait()? {
                Some(s) => break Some(s),
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();
        Ok(status.map(|status| std::process::Output {
            status,
            stdout,
            stderr,
        }))
    })
}

/// Builder wrapper around [`std::process::Command`] that only exposes subreaper-safe execution
/// methods registered in `OWN` (`output`, `output_timeout`, `spawn_own`).
#[derive(Debug)]
pub struct OwnCommand(std::process::Command);

impl OwnCommand {
    /// Creates a new subreaper-safe command for `program`.
    pub fn new(program: impl AsRef<std::ffi::OsStr>) -> Self {
        Self(std::process::Command::new(program))
    }

    pub fn arg(&mut self, arg: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.0.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.0.args(args);
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<std::path::Path>) -> &mut Self {
        self.0.current_dir(dir);
        self
    }

    pub fn env(
        &mut self,
        key: impl AsRef<std::ffi::OsStr>,
        val: impl AsRef<std::ffi::OsStr>,
    ) -> &mut Self {
        self.0.env(key, val);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<std::ffi::OsStr>,
        V: AsRef<std::ffi::OsStr>,
    {
        self.0.envs(vars);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.0.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.0.env_clear();
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<std::process::Stdio>) -> &mut Self {
        self.0.stdin(cfg);
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<std::process::Stdio>) -> &mut Self {
        self.0.stdout(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<std::process::Stdio>) -> &mut Self {
        self.0.stderr(cfg);
        self
    }

    /// Places the child in process group `pgroup` (`0` makes it leader of its own group).
    pub fn process_group(&mut self, pgroup: i32) -> &mut Self {
        use std::os::unix::process::CommandExt;
        self.0.process_group(pgroup);
        self
    }

    /// Runs the command through [`output`] (stdin closed, stdout/stderr piped, registered in `OWN`).
    pub fn output(&mut self) -> std::io::Result<std::process::Output> {
        output(&mut self.0)
    }

    /// Runs the command through [`output_timeout`] (stdin closed, capped capture, registered in `OWN`).
    pub fn output_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> std::io::Result<Option<std::process::Output>> {
        output_timeout(&mut self.0, timeout)
    }

    /// Spawns the command through [`spawn_own`] so a process-wide reaper leaves it to `wait`.
    pub fn spawn_own<T>(
        &mut self,
        wait: impl FnOnce(std::process::Child) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        spawn_own(&mut self.0, wait)
    }
}

/// For a reaper: if `pid` belongs to a `spawn_own` caller, waits until that caller has
/// reaped it and returns true; false means the reaper may reap it itself.
pub fn wait_if_own(pid: i32) -> bool {
    let own = OWN.lock().unwrap();
    if !own.contains(&pid) {
        return false;
    }
    drop(OWN_GONE.wait_while(own, |o| o.contains(&pid)).unwrap());
    true
}

/// Whether a write of up to [`SOCKET_WRITE_ROOM`] bytes to `socket` returns at once: there is
/// room for it, or the other side is gone and the write fails.
pub fn socket_writable(socket: std::os::fd::BorrowedFd<'_>) -> bool {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `fd` is one valid pollfd that outlives the call, and the count says one.
    unsafe { libc::poll(&mut fd, 1, 0) > 0 }
}

/// Room a socket has at least when `poll` reports it writable: the default low-water mark on
/// macOS; Linux reports it with most of the buffer free.
pub const SOCKET_WRITE_ROOM: usize = 2048;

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
    let total = (st.f_blocks as u64).saturating_mul(frsize);
    let free = (st.f_bfree as u64).saturating_mul(frsize);
    (total.saturating_sub(free), total)
}

/// The host name reported by the OS, or `None` if unavailable or empty.
pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is writable for `buf.len()` bytes; gethostname writes at most that many.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let s = std::str::from_utf8(&buf[..end]).ok()?;
    (!s.is_empty()).then(|| s.to_string())
}

/// Local `(hour, minute, second)` for unix timestamp `unix_secs` via `localtime_r`.
pub fn local_hms(unix_secs: i64) -> (i32, i32, i32) {
    // SAFETY: libc::tm is plain integers (and a nullable pointer), all-zero is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t = unix_secs as libc::time_t;
    // SAFETY: both pointers reference live locals; localtime_r is thread-safe.
    unsafe { libc::localtime_r(&t, &mut tm) };
    (tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Sends `SIGTERM` to `pid`; returns true if the signal was delivered.
pub fn send_sigterm(pid: i32) -> bool {
    // SAFETY: kill takes plain integers; ESRCH/EPERM simply return -1.
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

/// Raises the soft `RLIMIT_NOFILE` limit up to `target.min(rlim_max)` without ever lowering it.
/// Returns the resulting soft limit (or `0` if `getrlimit` failed).
pub fn raise_nofile_limit(target: u64) -> u64 {
    // SAFETY: rlimit is plain integers, all-zero is a valid value.
    let mut rl: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `rl` is a valid, writable rlimit that outlives the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
        return 0;
    }
    let cur = rl.rlim_cur as u64;
    let desired = if rl.rlim_max == libc::RLIM_INFINITY {
        target
    } else {
        target.min(rl.rlim_max as u64)
    };
    if desired <= cur {
        return cur;
    }
    rl.rlim_cur = desired as libc::rlim_t;
    // SAFETY: `rl` is a valid rlimit with `rlim_cur <= rlim_max`.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rl) } == 0 {
        desired
    } else {
        cur
    }
}

/// Returns true when an I/O error indicates process or system file-descriptor exhaustion
/// (`EMFILE` or `ENFILE`).
pub fn is_fd_limit_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

/// Opens `path` read-only with `O_NONBLOCK` and verifies it is a regular file.
///
/// Prevents FIFOs, sockets, and device nodes from blocking worker threads during `open()` or
/// subsequent reads.
pub fn open_regular_nonblocking(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    Ok(file)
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

/// Renames `from` to `to` unless `to` exists; an existing `to` (file, directory or dangling
/// symlink) is `ErrorKind::AlreadyExists` and both paths are left untouched. Atomic where the
/// OS and filesystem support it (Linux `renameat2(RENAME_NOREPLACE)`, macOS
/// `renamex_np(RENAME_EXCL)`). Where they report the flag as unsupported (EINVAL, ENOSYS,
/// ENOTSUP), falls back to check-then-rename: a `to` created between the check and the rename
/// is overwritten.
pub fn rename_noreplace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let cstr = |p: &std::path::Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
    };
    let (f, t) = (cstr(from)?, cstr(to)?);
    rename_or_fall_back(rename_excl_raw(&f, &t), from, to)
}

/// The fallback of [`rename_noreplace`]: given the result of the no-replace syscall, does
/// the check-then-rename when the flag is unsupported.
fn rename_or_fall_back(
    raw: std::io::Result<()>,
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    match raw {
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
            ) =>
        {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        r => r,
    }
}

#[cfg(test)]
mod tests {
    /// Removes a test's temp dir when the test ends, failed assertions included.
    struct RmDir(std::path::PathBuf);
    impl Drop for RmDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(name: &str) -> (std::path::PathBuf, RmDir) {
        let dir = std::env::temp_dir().join(format!("pa-sys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        (dir.clone(), RmDir(dir))
    }

    #[test]
    fn rename_noreplace_refuses_an_existing_destination() {
        let (dir, _rm) = temp_dir("rename");
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        let err = super::rename_noreplace(&a, &b).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&a).unwrap(), b"A");
        assert_eq!(std::fs::read(&b).unwrap(), b"B");
        super::rename_noreplace(&a, &c).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&c).unwrap(), b"A");
        let (d, e) = (dir.join("d"), dir.join("e"));
        std::fs::create_dir(&d).unwrap();
        super::rename_noreplace(&d, &e).unwrap();
        assert!(!d.exists() && e.is_dir());
    }

    /// An unsupported flag (EINVAL, ENOSYS, ENOTSUP) takes the check-then-rename path: it
    /// still refuses an existing `to` and renames otherwise. Other errors pass through.
    #[test]
    fn unsupported_flag_falls_back_to_check_then_rename() {
        let (dir, _rm) = temp_dir("rename-fallback");
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        for errno in [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP] {
            let raw = Err(std::io::Error::from_raw_os_error(errno));
            let err = super::rename_or_fall_back(raw, &a, &b).unwrap_err();
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists,
                "errno {errno}"
            );
            assert_eq!(std::fs::read(&b).unwrap(), b"B");
        }
        let raw = Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        super::rename_or_fall_back(raw, &a, &c).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), b"A");
        let raw = Err(std::io::Error::from_raw_os_error(libc::EACCES));
        let err = super::rename_or_fall_back(raw, &c, &dir.join("d")).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EACCES));
        assert!(c.exists());
    }

    #[test]
    fn session_members_match_the_full_walk() {
        use std::os::unix::process::CommandExt;

        /// Kills every process in the isolated session and reaps the leader even on panic.
        struct SessionGuard {
            child: std::process::Child,
            sid: i32,
        }
        impl Drop for SessionGuard {
            fn drop(&mut self) {
                // Kill leader first so it cannot fork more children, then any descendants.
                // SAFETY: kill takes plain integers; ESRCH is harmless if already gone.
                unsafe { libc::kill(self.sid, libc::SIGKILL) };
                for pid in super::session_members(self.sid) {
                    if pid != self.sid {
                        // SAFETY: kill takes plain integers; ESRCH is harmless if already gone.
                        unsafe { libc::kill(pid, libc::SIGKILL) };
                    }
                }
                let _ = self.child.wait();
            }
        }

        // Isolate the session from the test runner so parallel subprocess tests cannot
        // spawn or reap transient PIDs inside the session between the two walks.
        let mut leader = std::process::Command::new("sh");
        leader
            .args(["-c", "sleep 30 & wait"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: setsid is async-signal-safe and runs between fork and exec.
        unsafe {
            leader.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            })
        };
        let child = leader.spawn().expect("spawn session leader");
        let sid = child.id() as i32;
        let _guard = SessionGuard { child, sid };

        let mut fast = Vec::new();
        for _ in 0..100 {
            fast = super::session_members(sid);
            if fast.len() >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(fast.contains(&sid) && fast.len() >= 2, "{fast:?}");
        let mut full: Vec<i32> = super::processes()
            .into_iter()
            .filter(|p| p.sid == sid && !p.zombie)
            .map(|p| p.pid)
            .collect();
        fast.sort_unstable();
        full.sort_unstable();
        assert_eq!(fast, full, "session_members vs full walk for sid {sid}");
    }

    #[test]
    fn session_members_map_matches_session_members() {
        let me = std::process::id() as i32;
        // SAFETY: getsid(0) reads this process's session id; no pointers involved.
        let sid = unsafe { libc::getsid(0) };
        let map = super::session_members_map(&[sid, -1, 0]);
        let members = map.get(&sid).expect("own sid present");
        assert!(members.contains(&me), "{members:?}");
        assert!(!map.contains_key(&0) && !map.contains_key(&-1));
        assert!(super::session_members_map(&[]).is_empty());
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

    #[test]
    fn hostname_and_local_hms_work() {
        assert!(super::hostname().is_some_and(|h| !h.is_empty()));
        let (h, m, s) = super::local_hms(0);
        assert!((0..=23).contains(&h) && (0..=59).contains(&m) && (0..=60).contains(&s));
    }

    #[test]
    fn raise_nofile_limit_is_monotonic_and_detects_fd_errors() {
        let initial = super::raise_nofile_limit(0);
        assert!(initial > 0, "expected positive RLIMIT_NOFILE soft limit");
        let after_lower = super::raise_nofile_limit(1);
        assert_eq!(after_lower, initial, "must never lower RLIMIT_NOFILE");
        let after_same = super::raise_nofile_limit(initial);
        assert_eq!(after_same, initial);

        assert!(super::is_fd_limit_error(
            &std::io::Error::from_raw_os_error(libc::EMFILE)
        ));
        assert!(super::is_fd_limit_error(
            &std::io::Error::from_raw_os_error(libc::ENFILE)
        ));
        assert!(!super::is_fd_limit_error(
            &std::io::Error::from_raw_os_error(libc::EACCES)
        ));
    }

    #[test]
    fn find_in_path_in_checks_executables_and_explicit_paths() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("protoagent-sys-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let non_exec = dir.join("plain");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        let mut p = std::fs::metadata(&non_exec).unwrap().permissions();
        p.set_mode(0o644);
        std::fs::set_permissions(&non_exec, p).unwrap();

        let exec = dir.join("tool");
        std::fs::write(&exec, "#!/bin/sh\necho ok\n").unwrap();
        let mut p = std::fs::metadata(&exec).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&exec, p).unwrap();

        assert_eq!(super::find_in_path_in("", Some(dir.as_os_str())), None);
        assert_eq!(super::find_in_path_in("plain", Some(dir.as_os_str())), None);
        assert_eq!(
            super::find_in_path_in("tool", Some(dir.as_os_str())),
            Some(exec.clone())
        );
        assert_eq!(
            super::find_in_path_in(exec.to_str().unwrap(), None),
            Some(exec)
        );
        assert_eq!(
            super::find_in_path_in(non_exec.to_str().unwrap(), None),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_timeout_returns_output_and_kills_slow_commands() {
        let mut fast = std::process::Command::new("sh");
        fast.args(["-c", "echo hi"]);
        let out = super::output_timeout(&mut fast, std::time::Duration::from_secs(2))
            .unwrap()
            .expect("fast command completes");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");

        let mut slow = std::process::Command::new("sh");
        slow.args(["-c", "sleep 5"]);
        let timed_out =
            super::output_timeout(&mut slow, std::time::Duration::from_millis(80)).unwrap();
        assert!(timed_out.is_none(), "slow command should time out");
    }

    #[test]
    fn own_command_runs_through_own_helpers() {
        let (dir, _rm) = temp_dir("own-cmd");
        let out = super::OwnCommand::new("sh")
            .args(["-c", "printf '%s:%s' \"$PWD\" \"$PA_OWN_TEST\""])
            .current_dir(&dir)
            .env("PA_OWN_TEST", "ok")
            .process_group(0)
            .output()
            .expect("own output");
        assert!(out.status.success());
        let expected_dir = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        let got = String::from_utf8_lossy(&out.stdout);
        let (got_dir, got_val) = got.split_once(':').expect("dir:val");
        let got_dir = std::fs::canonicalize(got_dir).unwrap_or_else(|_| got_dir.into());
        assert_eq!(got_dir, expected_dir);
        assert_eq!(got_val, "ok");

        let timed = super::OwnCommand::new("sh")
            .arg("-c")
            .arg("echo timed-ok")
            .output_timeout(std::time::Duration::from_secs(2))
            .expect("own output_timeout")
            .expect("completes");
        assert!(timed.status.success());
        assert_eq!(String::from_utf8_lossy(&timed.stdout).trim(), "timed-ok");

        let spawned = super::OwnCommand::new("sh")
            .args(["-c", "exit 0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_own(|mut child| child.wait())
            .expect("own spawn_own");
        assert!(spawned.success());
    }

    #[test]
    fn open_regular_nonblocking_accepts_files_and_rejects_fifos() {
        let (dir, _rm) = temp_dir("open_reg_nb");
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let mut f = super::open_regular_nonblocking(&file).expect("regular file opens");
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut f, &mut buf).unwrap();
        assert_eq!(buf, "hello");

        let fifo = dir.join("pipe.fifo");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c_fifo is a valid NUL-terminated path with no interior NULs.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let err = super::open_regular_nonblocking(&fifo).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
