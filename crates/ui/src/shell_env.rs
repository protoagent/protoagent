//! A Mac app started from Finder or the Dock gets launchd's environment: PATH without
//! Homebrew or nvm, no LANG, none of the keys exported in `.zshrc`. The daemon and the agents
//! it starts inherit the UI's environment, so the UI takes the user's interactive login shell
//! environment once, before anything starts (`components/macos.md`, "Environment from Finder").

/// Printed before `env -0`: what an rc file prints on startup is cut off with it.
const MARK: &str = "__protoagent_env__";

/// Variables of the shell process itself, not of the user's setup.
const SKIP: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

/// Imports the login shell's environment unless the UI already runs under a terminal (then
/// it has it). Must run before any thread starts: it calls `set_var`.
#[cfg(target_os = "macos")]
pub fn import() {
    if std::env::var_os("TERM").is_some() {
        return;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // a login-item start right after boot finds a cold disk: 3 s was not enough there
    let Some(out) = run_with_timeout(&shell, std::time::Duration::from_secs(10)) else {
        eprintln!("[env] {shell} -lic did not answer in 10 s: launchd's PATH + usual dirs");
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

/// `$SHELL -lic 'printf MARK; env -0'`; None if it fails or hangs (an rc file waiting for
/// input): the shell is killed then.
#[cfg(target_os = "macos")]
fn run_with_timeout(shell: &str, timeout: std::time::Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(shell)
        .args(["-lic", &format!("printf {MARK}; env -0")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let got = rx.recv_timeout(timeout).ok();
    if got.is_none() {
        let _ = child.kill();
    }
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

/// What to take from the shell's output: PATH and the locale always (launchd's are wrong),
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
    fn no_marker_no_import() {
        assert!(to_import("PATH=/x\0", |_| false).is_empty());
    }
}
