//! A Mac app started from Finder or the Dock gets launchd's environment: PATH without
//! Homebrew or nvm, no LANG, none of the keys exported in `.zshrc`. A Linux desktop launcher
//! likewise gives the session's PATH, without what `.zshrc` adds. The daemon and the agents
//! it starts inherit the UI's environment, so the UI takes the user's interactive login shell
//! environment once, before anything starts (`components/macos.md`, "Environment from Finder").

/// Printed before `env -0`: what an rc file prints on startup is cut off with it.
const MARK: &str = "__protoagent_env__";

/// Printed after `env -0`: the output is complete, even if a process the rc file left in the
/// background keeps stdout open.
const END: &str = "__protoagent_env_end__";

/// Variables of the shell process itself, not of the user's setup.
const SKIP: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

/// Imports the login shell's environment unless the UI already runs under a terminal (then
/// it has it). Must run before any thread starts: it calls `set_var`.
pub fn import() {
    if std::env::var_os("TERM").is_some() {
        return;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // a login-item start right after boot finds a cold disk: 3 s was not enough there
    let Some(out) = run_with_timeout(
        std::process::Command::new(&shell).args(["-lic", &script()]),
        std::time::Duration::from_secs(10),
    ) else {
        eprintln!(
            "[env] {shell} -lic gave no environment (10 s limit): inherited PATH + usual dirs"
        );
        let home = std::env::var("HOME").unwrap_or_default();
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", fallback_path(&path, &home));
        return;
    };
    let vars = to_import(&out, |k| std::env::var_os(k).is_some());
    eprintln!("[env] {} variables from {shell}", vars.len());
    for (k, v) in vars {
        std::env::set_var(k, v);
    }
}

/// What the shell runs to print its environment between `MARK` and `END`.
fn script() -> String {
    format!("printf {MARK}; env -0; printf {END}")
}

/// The output of `cmd`, a shell running `script()`; None if it ends without the environment
/// (an rc file that fails or execs another shell) or hangs (one waiting for input). The shell
/// is killed in any case.
fn run_with_timeout(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0; 8192];
        while let Ok(n @ 1..) = stdout.read(&mut chunk) {
            buf.extend_from_slice(&chunk[..n]);
            // what is printed after it (`.zlogout`, a background job) may come in the same read
            if let Some(end) = buf.windows(END.len()).position(|w| w == END.as_bytes()) {
                buf.truncate(end);
                let _ = tx.send(buf);
                return;
            }
        }
    });
    let got = rx.recv_timeout(timeout).ok();
    // also after an answer: `.zlogout` may hang, and `wait` has no limit
    let _ = child.kill();
    let _ = child.wait();
    got.map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `path` plus the dirs agents are usually installed in (the claude installer, Homebrew).
fn fallback_path(path: &str, home: &str) -> String {
    let extra = [
        format!("{home}/.local/bin"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ];
    let mut dirs: Vec<String> = path
        .split(':')
        .filter(|d| !d.is_empty())
        .map(String::from)
        .collect();
    for d in extra {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs.join(":")
}

/// What to take from the shell's output: PATH and the locale always (a launcher's are wrong),
/// anything else only if this process lacks it.
fn to_import(out: &str, have: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let Some((_, env)) = out.split_once(MARK) else {
        return Vec::new();
    };
    env.split('\0')
        .filter_map(|kv| kv.split_once('='))
        .filter(|(k, _)| !k.is_empty() && !SKIP.contains(k))
        .filter(|(k, _)| *k == "PATH" || *k == "LANG" || k.starts_with("LC_") || !have(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Option<String> {
        run_with_timeout(
            std::process::Command::new("/bin/sh").args(["-c", script]),
            std::time::Duration::from_secs(10),
        )
    }

    #[test]
    fn takes_path_locale_and_what_is_missing() {
        let out = format!(
            "welcome from .zshrc\n{MARK}PATH=/opt/homebrew/bin:/usr/bin\0LANG=en_US.UTF-8\0\
             LC_CTYPE=UTF-8\0ANTHROPIC_API_KEY=sk-1\0HOME=/Users/x\0PWD=/Users/x\0\
             MULTI=a\nb\0broken\0"
        );
        let have = |k: &str| k == "HOME" || k == "PATH";
        let got = to_import(&out, have);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            ["PATH", "LANG", "LC_CTYPE", "ANTHROPIC_API_KEY", "MULTI"]
        );
        assert_eq!(got[0].1, "/opt/homebrew/bin:/usr/bin");
        assert_eq!(got[4].1, "a\nb");
    }

    #[test]
    fn fallback_adds_usual_dirs_once() {
        assert_eq!(
            fallback_path("/usr/bin:/usr/local/bin", "/Users/x"),
            "/usr/bin:/usr/local/bin:/Users/x/.local/bin:/opt/homebrew/bin"
        );
    }

    #[test]
    fn reads_the_environment_of_a_real_shell() {
        let out = sh(&script()).unwrap();
        let vars = to_import(&out, |_| false);
        assert!(vars.iter().any(|(k, v)| k == "PATH" && !v.is_empty()));
        assert!(vars.iter().all(|(k, _)| !k.contains(END)));
    }

    #[test]
    fn a_background_process_does_not_hold_the_import() {
        let started = std::time::Instant::now();
        assert!(sh(&format!("sleep 9 & {}", script())).is_some());
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }

    #[test]
    fn output_after_the_end_is_cut_off() {
        let out = sh(&format!("{}bye", script())).unwrap();
        assert!(!to_import(&out, |_| false).is_empty());
        assert!(!out.contains("bye"));
    }

    #[test]
    fn a_shell_that_stays_after_the_end_does_not_hold_the_import() {
        let started = std::time::Instant::now();
        assert!(sh(&format!("{}; sleep 9; :", script())).is_some());
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }

    #[test]
    fn a_shell_without_the_environment_gives_none() {
        assert!(sh("echo rc failed; exit 1").is_none());
    }

    #[test]
    fn no_marker_no_import() {
        assert!(to_import("PATH=/x\0", |_| false).is_empty());
    }
}
