//! macOS: `libproc` (`proc_*`), `sysctl(KERN_PROCARGS2)`, `open`, `osascript`.
//! No subreaper and no cgroups here: orphans go to launchd, and callers sweep by session id.

use crate::ProcInfo;
use std::ffi::c_void;

pub fn pids() -> Vec<i32> {
    // proc_listallpids counts pids, not bytes (unlike proc_listpids): reading the count as bytes
    // kept only the newest quarter of the table, so older processes (a parent claude, cargo) vanished
    // SAFETY: a null buffer with size 0 only asks for the number of pids.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    // the table can grow between the two calls: leave room
    let mut buf = vec![0i32; count as usize + 64];
    // SAFETY: `buf` is writable for exactly the byte count passed.
    let got = unsafe {
        libc::proc_listallpids(
            buf.as_mut_ptr().cast::<c_void>(),
            (buf.len() * size_of::<i32>()) as libc::c_int,
        )
    };
    if got <= 0 {
        return Vec::new();
    }
    buf.truncate(got as usize);
    buf.retain(|p| *p > 0);
    buf
}

/// Mach absolute time → milliseconds. Apple Silicon ticks are not nanoseconds (125/3).
// libc deprecates mach_timebase_info in favour of the mach2 crate; one call is not worth a dependency
#[allow(deprecated)]
fn mach_to_ms(ticks: u64) -> u64 {
    static TB: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    let (numer, denom) = *TB.get_or_init(|| {
        let mut tb = libc::mach_timebase_info_data_t { numer: 0, denom: 0 };
        // SAFETY: `tb` is a valid, writable out-parameter.
        unsafe { libc::mach_timebase_info(&mut tb) };
        (tb.numer.max(1), tb.denom.max(1))
    });
    (ticks as u128 * numer as u128 / denom as u128 / 1_000_000) as u64
}

fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: proc_bsdinfo is plain data, all-zero is a valid value.
    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let want = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `bsd` is writable for `want` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut bsd as *mut libc::proc_bsdinfo).cast::<c_void>(),
            want,
        )
    };
    if got != want {
        return None; // gone, or not ours to read
    }
    Some(bsd)
}

fn bsd_comm(bsd: &libc::proc_bsdinfo) -> String {
    let name: &[libc::c_char] = if bsd.pbi_name[0] != 0 {
        &bsd.pbi_name
    } else {
        &bsd.pbi_comm
    };
    let bytes: Vec<u8> = name
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `(start time in µs, comm)`: one syscall; pid + start time name a process, comm changes on exec.
pub fn started(pid: i32) -> Option<(u64, String)> {
    let bsd = bsd_info(pid)?;
    Some((
        bsd.pbi_start_tvsec * 1_000_000 + bsd.pbi_start_tvusec,
        bsd_comm(&bsd),
    ))
}

/// The session id of a live process (`None` for a zombie or a process that cannot be read):
/// `proc_pidinfo` for the state and `getsid`, without the rusage `proc_info` reads.
pub fn live_sid(pid: i32) -> Option<i32> {
    let bsd = bsd_info(pid)?;
    if bsd.pbi_status == libc::SZOMB {
        return None;
    }
    // SAFETY: getsid only reads a process attribute; -1 (EPERM/ESRCH) is handled below.
    let sid = unsafe { libc::getsid(pid) };
    (sid > 0).then_some(sid)
}

pub fn proc_info(pid: i32) -> Option<ProcInfo> {
    proc_info_if(pid, |_| true)
}

/// Checks `bsd_info` / `getsid` first and fetches `proc_pid_rusage` only when `keep(&info)`
/// returns `true`. Callers that want live processes only should check `!p.zombie` inside `keep`.
pub fn proc_info_if(pid: i32, keep: impl FnOnce(&ProcInfo) -> bool) -> Option<ProcInfo> {
    let bsd = bsd_info(pid)?;
    let zombie = bsd.pbi_status == libc::SZOMB;
    // SAFETY: getsid only reads a process attribute; -1 (EPERM/ESRCH) is handled below.
    let sid = unsafe { libc::getsid(pid) };
    let sid = if sid > 0 { sid } else { 0 };
    let comm = bsd_comm(&bsd);
    let mut p = ProcInfo {
        pid,
        ppid: bsd.pbi_ppid as i32,
        pgid: bsd.pbi_pgid as i32,
        sid,
        zombie,
        comm,
        ..Default::default()
    };
    if !keep(&p) {
        return None;
    }
    if !zombie {
        // SAFETY: rusage_info_v4 is plain data, all-zero is a valid value.
        let mut ru: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: for RUSAGE_INFO_V4 the kernel writes one rusage_info_v4 at the address passed
        // (the C type is `rusage_info_t *`, callers cast the struct's address).
        let rc = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V4,
                (&mut ru as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
            )
        };
        if rc == 0 {
            p.rss_kb = ru.ri_resident_size / 1024;
            // v4 carries reaped children too, like the Linux cutime/cstime sum
            p.cpu_ms = mach_to_ms(
                ru.ri_user_time
                    + ru.ri_system_time
                    + ru.ri_child_user_time
                    + ru.ri_child_system_time,
            );
            p.disk_read = ru.ri_diskio_bytesread;
            p.disk_write = ru.ri_diskio_byteswritten;
        }
    }
    Some(p)
}

/// Raw `KERN_PROCARGS2` buffer: `argc: i32`, exec path, NUL padding, argv, env.
fn procargs2(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0usize;
    // SAFETY: a null buffer asks sysctl for the size only.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` is writable for `size` bytes; the kernel updates `size` to what it wrote.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast::<c_void>(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

/// (argv, env) out of a `KERN_PROCARGS2` buffer.
fn parse_procargs2(buf: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?).max(0) as usize;
    let mut rest = buf.get(4..)?;
    // exec path, then the NUL padding before argv[0]
    let end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[end..];
    let start = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    rest = &rest[start..];
    let mut strings = rest
        .split(|b| *b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let argv: Vec<String> = strings.by_ref().take(argc).collect();
    let env: Vec<String> = strings.filter(|s| !s.is_empty()).collect();
    Some((argv, env))
}

pub fn args(pid: i32) -> Option<Vec<String>> {
    parse_procargs2(&procargs2(pid)?).map(|(a, _)| a)
}

/// Environment as `KEY=value` (own user's processes only).
pub fn env(pid: i32) -> Option<Vec<String>> {
    parse_procargs2(&procargs2(pid)?).map(|(_, e)| e)
}

/// Reads argv and environment from a single `sysctl(KERN_PROCARGS2)` call.
pub fn args_and_env(pid: i32) -> (Option<Vec<String>>, Option<Vec<String>>) {
    match procargs2(pid).and_then(|b| parse_procargs2(&b)) {
        Some((a, e)) => (Some(a), Some(e)),
        None => (None, None),
    }
}

/// Path of a process's executable; `comm` is cut to 16 bytes and often says little
/// (Warp's binary is `stable`), the path names the `.app`.
pub fn exe_path(pid: i32) -> Option<std::path::PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for the size passed; the kernel writes at most that many bytes.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(std::path::PathBuf::from(
        String::from_utf8_lossy(&buf).into_owned(),
    ))
}

/// macOS has no subreaper: orphans are re-parented to launchd. `Ok(false)`: not supported.
pub fn become_subreaper() -> std::io::Result<bool> {
    Ok(false)
}

/// Whether this OS exposes `/proc` (false on macOS).
pub const HAS_PROCFS: bool = false;

/// Opens `ssh <host>` in Terminal.app (reaped off-thread).
pub fn open_ssh_terminal(host: &str) -> std::io::Result<()> {
    let script = format!(
        "tell application \"Terminal\" to do script \"ssh {}\"",
        host.replace(['"', '\\'], "")
    );
    crate::spawn_detached(std::process::Command::new("osascript").args(["-e", &script]))
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("open").arg(url))
}

/// Opens a local file or directory with its default application.
pub fn open_path(path: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("open").arg(path))
}

/// Reveals a local file or directory in Finder (`open -R`).
pub fn reveal_path(path: &str) -> std::io::Result<()> {
    crate::spawn_detached(std::process::Command::new("open").args(["-R", path]))
}

/// Notification Center banner through `osascript`; failure just means no banner.
pub fn notify(summary: &str) {
    let text = summary.replace('\\', "\\\\").replace('"', "\\\"");
    let _ = crate::spawn_detached(std::process::Command::new("osascript").args([
        "-e",
        &format!("display notification \"{text}\" with title \"protoagent\""),
    ]));
}

/// Configures the macOS `NSWindow` owning `ns_view` with a compact unified toolbar so the
/// native traffic-light buttons sit vertically centered inside the custom unified header.
///
/// # Safety
/// `ns_view` must be a valid, non-null pointer to an `NSView` on the main thread.
pub unsafe fn configure_macos_titlebar(ns_view: *mut std::ffi::c_void) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSTitlebarSeparatorStyle, NSToolbar, NSView, NSWindowToolbarStyle};

    if ns_view.is_null() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: Caller guarantees `ns_view` is a valid, non-null `NSView` pointer on the main thread.
    let view: &NSView = unsafe { &*ns_view.cast::<NSView>() };
    let Some(window) = view.window() else {
        return;
    };
    let toolbar = NSToolbar::new(mtm);
    window.setToolbar(Some(&toolbar));
    window.setToolbarStyle(NSWindowToolbarStyle::UnifiedCompact);
    window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
}

/// A fixed-size value of `sysctlbyname`; `None` if the name is unknown.
fn sysctl_value<T: Copy>(name: &std::ffi::CStr) -> Option<T> {
    let mut v = std::mem::MaybeUninit::<T>::uninit();
    let mut len = size_of::<T>();
    // SAFETY: `v` is writable for `len` bytes; the kernel writes at most that many.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            v.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == size_of::<T>()).then(|| {
        // SAFETY: success with the full size means the kernel initialised all of `v`.
        unsafe { v.assume_init() }
    })
}

/// Marker trait for plain-data kernel structs where an all-zero bit pattern is valid.
///
/// # Safety
/// Implementors must be `#[repr(C)]` plain-old-data types with no invalid zero bit patterns.
unsafe trait ZeroedPod: Copy {}
// SAFETY: Both structs contain only integer fields where zero is a valid value.
unsafe impl ZeroedPod for libc::host_cpu_load_info {}
// SAFETY: As above.
unsafe impl ZeroedPod for libc::vm_statistics64 {}

/// `host_statistics64` of one flavor into `T`; `None` on a kernel error.
// libc deprecates mach_host_self in favour of the mach2 crate; one call is not worth a dependency
#[allow(deprecated)]
fn host_stats<T: ZeroedPod>(flavor: i32, count: u32) -> Option<T> {
    // SAFETY: `T: ZeroedPod` guarantees all-zero is a valid value for `T`.
    let mut v: T = unsafe { std::mem::zeroed() };
    let mut n = count;
    // SAFETY: `v` is writable for `count` natural_t words, the size of T for its flavor.
    let rc = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            flavor,
            (&mut v as *mut T).cast(),
            &mut n,
        )
    };
    (rc == libc::KERN_SUCCESS).then_some(v)
}

/// Whole-machine CPU ticks `(busy, total)` since boot.
pub fn cpu_ticks() -> Option<(u64, u64)> {
    let info: libc::host_cpu_load_info =
        host_stats(libc::HOST_CPU_LOAD_INFO, libc::HOST_CPU_LOAD_INFO_COUNT)?;
    let t = info.cpu_ticks.map(u64::from);
    let total: u64 = t.iter().sum();
    Some((total - t[libc::CPU_STATE_IDLE as usize], total))
}

/// `(used, total)` RAM in bytes; used = active + wired + compressed pages, as Activity Monitor.
pub fn memory() -> (u64, u64) {
    let total = sysctl_value::<u64>(c"hw.memsize").unwrap_or(0);
    let Some(vm) =
        host_stats::<libc::vm_statistics64>(libc::HOST_VM_INFO64, libc::HOST_VM_INFO64_COUNT)
    else {
        return (0, total);
    };
    // SAFETY: vm_page_size is a constant the kernel sets before any user code runs.
    let page = unsafe { libc::vm_page_size } as u64;
    let pages = vm.active_count as u64 + vm.wire_count as u64 + vm.compressor_page_count as u64;
    ((pages * page).min(total), total)
}

pub fn load1() -> f32 {
    let mut l = [0f64; 1];
    // SAFETY: `l` holds the one sample asked for.
    let n = unsafe { libc::getloadavg(l.as_mut_ptr(), 1) };
    if n == 1 {
        l[0] as f32
    } else {
        0.0
    }
}

pub fn uptime_s() -> u64 {
    let Some(boot) = sysctl_value::<libc::timeval>(c"kern.boottime") else {
        return 0;
    };
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().saturating_sub(boot.tv_sec as u64))
}

/// Paths currently opened by `pid`. Not implemented on macOS (callers fall back to store polling).
pub fn open_files(_pid: i32) -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// `renamex_np(RENAME_EXCL)`; EEXIST when `to` exists. See `crate::rename_noreplace`.
pub(crate) fn rename_excl_raw(from: &std::ffi::CStr, to: &std::ffi::CStr) -> std::io::Result<()> {
    // SAFETY: both pointers are NUL-terminated C strings borrowed for the duration of the call.
    let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if rc == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn procargs2_splits_argv_and_env() {
        let mut b = 3i32.to_ne_bytes().to_vec();
        b.extend(b"/bin/claude\0\0\0claude\0--resume\0abc\0HOME=/h\0A=b\0");
        let (argv, env) = super::parse_procargs2(&b).expect("parses");
        // the exec path and its NUL padding are skipped, argv starts at argv[0]
        assert_eq!(argv, ["claude", "--resume", "abc"]);
        assert_eq!(env, ["HOME=/h", "A=b"]);
    }

    #[test]
    fn exe_path_of_self() {
        let p = super::exe_path(std::process::id() as i32).expect("self");
        assert_eq!(p, std::env::current_exe().unwrap());
    }

    #[test]
    fn cpu_time_is_nonzero_for_a_busy_process() {
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_millis(50) {
            std::hint::black_box(0);
        }
        let p = super::proc_info(std::process::id() as i32).expect("self");
        assert!(p.cpu_ms > 0, "{p:?}");
    }
}
