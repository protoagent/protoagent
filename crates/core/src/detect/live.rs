//! Live conversations: scanning the process table for running agent sessions and their host app.

/// Conversation id -> where it is open ("Warp", "VS Code", "protoagent", …).
/// Claude passes `CLAUDE_CODE_SESSION_ID` to its child processes (hooks and
/// MCP servers live for the whole session), `agy` passes `ANTIGRAVITY_CONVERSATION_ID`;
/// resumed conversations are also visible in arguments (`--resume <id>`, `--session-id <id>`,
/// `--conversation <id>`, opencode `-s/--session <id>`).
/// Cached for 2 s: UI polls on every refresh.
pub fn live_sessions() -> std::collections::HashMap<String, String> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    type Live = std::collections::HashMap<String, String>;
    static CACHE: Mutex<Option<(Instant, Live)>> = Mutex::new(None);
    if let Some((t, m)) = CACHE.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(2) {
            return m.clone();
        }
    }
    let m = scan_live();
    *CACHE.lock().unwrap() = Some((Instant::now(), m.clone()));
    m
}

fn scan_live() -> std::collections::HashMap<String, String> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<IdCache>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(IdCache::default);
    let pids = protoagent_sys::pids();
    let alive: std::collections::HashSet<i32> = pids.iter().copied().collect();
    cache.retain(|pid, _| alive.contains(pid)); // a reused pid has another start time anyway
    scan_live_with(pids, |pid| match protoagent_sys::started(pid) {
        Some(key) => cached_ids(cache, pid, key, session_ids),
        None => Vec::new(), // gone
    })
}

/// pid -> ((start time, comm), session ids it carries). argv and env of a process are fixed until
/// exec, which keeps pid and start time but changes comm; so a known key skips re-reading them
/// (two reads per process on Linux, two KERN_PROCARGS2 sysctls on macOS).
type IdCache = std::collections::HashMap<i32, ((u64, String), Vec<String>)>;

fn cached_ids(
    cache: &mut IdCache,
    pid: i32,
    key: (u64, String),
    read: impl FnOnce(i32) -> Vec<String>,
) -> Vec<String> {
    match cache.get(&pid) {
        Some((k, ids)) if *k == key => ids.clone(),
        _ => {
            let ids = read(pid);
            cache.insert(pid, (key, ids.clone()));
            ids
        }
    }
}

/// Session ids a process holds: from an agent's argv, then from `CLAUDE_CODE_SESSION_ID` or
/// `ANTIGRAVITY_CONVERSATION_ID`.
fn session_ids(pid: i32) -> Vec<String> {
    let mut ids = Vec::new();
    let (args, env) = protoagent_sys::args_and_env(pid);
    // agent arguments
    if let Some(args) = args {
        let prog = args
            .first()
            .and_then(|a| a.rsplit('/').next())
            .unwrap_or("")
            .to_string();
        if matches!(prog.as_str(), "claude" | "opencode" | "agy") {
            for w in args.windows(2) {
                if matches!(
                    w[0].as_str(),
                    "--resume" | "-r" | "--session-id" | "--session" | "-s" | "--conversation"
                ) && !w[1].starts_with('-')
                    && !w[1].is_empty()
                {
                    ids.push(w[1].clone());
                }
            }
        } else if prog == "codex" {
            for w in args.windows(2) {
                if w[0] == "resume" && !w[1].starts_with('-') && !w[1].is_empty() {
                    ids.push(w[1].clone());
                }
            }
        }
    }
    // agent child processes: session id in environment
    let env = env.unwrap_or_default();
    for prefix in [
        "CLAUDE_CODE_SESSION_ID=",
        "ANTIGRAVITY_CONVERSATION_ID=",
        "CODEX_THREAD_ID=",
    ] {
        if let Some(id) = env.iter().find_map(|kv| kv.strip_prefix(prefix)) {
            if !id.is_empty() {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

fn scan_live_with(
    pids: Vec<i32>,
    mut ids_of: impl FnMut(i32) -> Vec<String>,
) -> std::collections::HashMap<String, String> {
    let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let me = std::process::id() as i32;
    for pid in pids {
        if pid == me {
            continue; // the reader itself (UI/CLI) may have inherited the id — it is not the owner
        }
        for id in ids_of(pid) {
            // a recognizable app takes priority over "another terminal" (a process could inherit
            // the id and detach from the tree — e.g. a window launched from a claude session)
            if out.get(&id).is_none_or(|h| h == "another terminal") {
                // host is not cached: an ancestor can exit and the process gets re-parented
                out.insert(id, host_of(pid));
            }
        }
    }
    out
}

/// The Mac app a binary belongs to: the outermost `X.app` in its path (VS Code's terminal
/// runs under `Visual Studio Code.app/…/Code Helper.app/…`), with the names users know.
fn mac_app(exe: &std::path::Path) -> Option<String> {
    let app = exe
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .find_map(|c| c.strip_suffix(".app"))?;
    Some(
        match app {
            "Visual Studio Code" => "VS Code",
            "iTerm" => "iTerm2",
            a => a,
        }
        .to_string(),
    )
}

/// App the process runs in: first recognizable ancestor.
fn host_of(pid: i32) -> String {
    let mut p = pid;
    for _ in 0..24 {
        let Some(info) = protoagent_sys::proc_info(p) else {
            break;
        };
        let comm = info.comm.as_str();
        let name = match comm {
            c if c.starts_with("warp") => Some("Warp"),
            "protoagentd" => Some("protoagent"),
            "code" | "code-insiders" | "cursor" => Some("VS Code"),
            c if c.starts_with("gnome-terminal") => Some("GNOME Terminal"),
            "konsole" => Some("Konsole"),
            "kitty" => Some("kitty"),
            "alacritty" => Some("Alacritty"),
            c if c.starts_with("wezterm") => Some("WezTerm"),
            c if c.starts_with("tmux") => Some("tmux"),
            "sshd" => Some("ssh"),
            _ => None,
        };
        if let Some(n) = name {
            return n.into();
        }
        if let Some(app) = protoagent_sys::exe_path(p).and_then(|e| mac_app(&e)) {
            return app;
        }
        let ppid = info.ppid;
        if ppid <= 1 {
            break;
        }
        p = ppid;
    }
    "another terminal".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn mac_app_names_the_outer_bundle() {
        let app = |p: &str| mac_app(Path::new(p));
        assert_eq!(
            app("/Applications/Warp.app/Contents/MacOS/stable").as_deref(),
            Some("Warp")
        );
        assert_eq!(
            app("/Applications/iTerm.app/Contents/MacOS/iTermServer-3.6.10").as_deref(),
            Some("iTerm2")
        );
        assert_eq!(
            app("/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper").as_deref(),
            Some("VS Code")
        );
        assert_eq!(
            app("/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal").as_deref(),
            Some("Terminal")
        );
        assert_eq!(app("/usr/bin/tmux"), None);
    }

    #[test]
    fn cached_ids_reread_only_a_new_process() {
        let mut cache = IdCache::default();
        let mut reads = 0;
        let mut get = |cache: &mut IdCache, pid, start, comm: &str| {
            cached_ids(cache, pid, (start, comm.into()), |p| {
                reads += 1;
                vec![format!("s{p}-{start}-{comm}")]
            })
        };
        assert_eq!(get(&mut cache, 7, 100, "claude"), ["s7-100-claude"]);
        assert_eq!(get(&mut cache, 7, 100, "claude"), ["s7-100-claude"]);
        // exec in place: same pid and start time, new comm
        assert_eq!(get(&mut cache, 7, 100, "node"), ["s7-100-node"]);
        // pid reused by a new process
        assert_eq!(get(&mut cache, 7, 200, "node"), ["s7-200-node"]);
        assert_eq!(get(&mut cache, 8, 100, "node"), ["s8-100-node"]);
        assert_eq!(reads, 4);
    }

    /// Cached scan vs the uncached one (argv + env of every process, the previous code) on the
    /// live process table, with timings.
    /// `cargo test --release -p protoagent-core --lib scan_matches -- --ignored --nocapture`
    #[test]
    #[ignore = "timing on the live process table"]
    fn scan_matches_uncached_scan() {
        type Live = std::collections::HashMap<String, String>;
        let time = |f: &dyn Fn() -> Live| {
            let t = std::time::Instant::now();
            let m = f();
            (t.elapsed(), m)
        };
        let full = || scan_live_with(protoagent_sys::pids(), session_ids);
        let (cold, _) = time(&scan_live);
        for _ in 0..5 {
            let (tf, a) = time(&full);
            let (tc, b) = time(&scan_live);
            let (_, c) = time(&full);
            eprintln!(
                "pids {} uncached {tf:?} cached {tc:?} (first cached {cold:?}) sessions {}",
                protoagent_sys::pids().len(),
                b.len()
            );
            // the table may change between scans; the cached result must equal a neighbour
            assert!(
                a == b || b == c,
                "uncached {a:?}\ncached {b:?}\nuncached {c:?}"
            );
        }
    }
}
