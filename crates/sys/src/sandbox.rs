//! OS sandbox wrapper for agent and run-step sessions (`O0`/`O1b` in
//! `docs/components/orchestration.md`). All `#[cfg(target_os)]` sandboxing lives here (`ARCH-03`).
//!
//! - Linux: requires `bubblewrap` (`bwrap`). Fails explicitly if missing; never falls back unsandboxed.
//! - macOS: wraps with `/usr/bin/sandbox-exec` and an SBPL profile that keeps macOS Keychain usable
//!   for Claude Code login while blocking `~/.protoagent/gh-token`, `daemon.sock`, `nodes/*.sock`,
//!   `~/.ssh`, and `~/.config/gh`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Host env vars permitted inside a sandboxed session. All other host vars (e.g. `GH_TOKEN`,
/// `GITHUB_TOKEN`, `SSH_AUTH_SOCK`, cloud credentials) are stripped.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "COLORTERM",
    "TMPDIR",
    "TZ",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    // Needed by Linux `systemd-run --user --scope` when `budgets::wrap_command` runs inside the
    // sandboxed shell wrapper. Moving the budget wrapper outside `bwrap` can drop this later.
    "XDG_RUNTIME_DIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "GOPATH",
    "NPM_CONFIG_CACHE",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CONFIG_DIR",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
];

/// Paths and options controlling how a session is sandboxed.
#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub workdir: PathBuf,
    pub run_dir: Option<PathBuf>,
    pub ctl_sock: Option<PathBuf>,
    pub protoagent_home: PathBuf,
    pub user_home: PathBuf,
    pub writable_paths: Vec<PathBuf>,
    pub readonly_paths: Vec<PathBuf>,
    /// Extra host env var names permitted in addition to [`ENV_ALLOWLIST`] (e.g. from profile).
    pub extra_env_allowlist: Vec<String>,
    /// Mount `workdir` read-only (used for parallel fan-out audit/review steps so members cannot
    /// overwrite each other). `run_dir` and `ctl_sock` remain writable.
    pub read_only_workdir: bool,
    /// Directories mounted read-only over everything else, even inside a writable path. A missing
    /// one is an error.
    pub ro_mounts: Vec<PathBuf>,
    /// Directories whose content the session can neither read nor change, even inside another
    /// path of the policy, except where a `ro_mounts` entry covers it. A missing one is an error:
    /// it may have been moved to a place that is not denied.
    pub deny_paths: Vec<PathBuf>,
    /// Override `bwrap` binary path (used by tests to simulate a missing binary).
    pub bwrap_bin: Option<PathBuf>,
}

/// Command line and sanitized environment ready for `exec`.
#[derive(Debug, Clone)]
pub struct SandboxedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl SandboxedCommand {
    /// Builds a `std::process::Command` from this sandboxed invocation with `current_dir`,
    /// `env_clear()`, and the sanitized environment applied.
    pub fn to_command(&self, current_dir: impl AsRef<Path>) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args)
            .current_dir(current_dir)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        cmd
    }
}

/// Filters `host_env` through [`ENV_ALLOWLIST`] and applies session-provided `extra_env` overrides.
pub fn sanitize_env(
    host_env: &[(String, String)],
    extra_env: &[(String, String)],
) -> Vec<(String, String)> {
    sanitize_env_with_allowlist(host_env, extra_env, &[])
}

/// Filters `host_env` through [`ENV_ALLOWLIST`] plus `extra_allowlist`, then applies
/// session-provided `extra_env` overrides.
pub fn sanitize_env_with_allowlist(
    host_env: &[(String, String)],
    extra_env: &[(String, String)],
    extra_allowlist: &[String],
) -> Vec<(String, String)> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in host_env {
        if ENV_ALLOWLIST.contains(&k.as_str()) || extra_allowlist.iter().any(|a| a == k) {
            out.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in extra_env {
        out.insert(k.clone(), v.clone());
    }
    out.into_iter().collect()
}

fn canonical_or_orig(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn sbpl_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out
}

/// Forbids renaming the parents of `dir`: Seatbelt rules match paths, so with a parent renamed the
/// content would be at a path without a rule.
fn keep_parents(lines: &mut Vec<String>, dir: &Path) {
    for parent in dir.ancestors().skip(1).filter(|a| a.parent().is_some()) {
        let p = sbpl_escape(&parent.to_string_lossy());
        lines.push(format!("(deny file-write-unlink (literal \"{p}\"))"));
    }
}

/// Builds the macOS Seatbelt (SBPL) profile for `policy`. Kept cross-platform so unit tests
/// validate it on Linux too.
///
/// Uses `(allow default)` so macOS Keychain remains reachable for Claude Code login while the
/// dedicated `gh` token lives in `~/.protoagent/gh-token` (blocked below along with daemon/node
/// sockets, `~/.ssh`, `~/.config/gh`, and cloud credentials).
pub fn macos_seatbelt_profile(policy: &SandboxPolicy) -> String {
    let mut lines = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        String::new(),
        "; Deny protoagent home, sockets, gh token, ssh, and cloud credentials".to_string(),
    ];

    let mut deny_dirs = vec![policy.protoagent_home.clone()];
    let default_pa = policy.user_home.join(".protoagent");
    if default_pa != policy.protoagent_home {
        deny_dirs.push(default_pa.clone());
    }
    for rel in [".ssh", ".config/gh", ".aws", ".kube", ".gnupg", ".docker"] {
        deny_dirs.push(policy.user_home.join(rel));
    }
    for dir in &deny_dirs {
        let p = sbpl_escape(&canonical_or_orig(dir).to_string_lossy());
        lines.push(format!("(deny file-read* file-write* (subpath \"{p}\"))"));
        lines.push(format!(
            "(deny network-outbound (remote unix-socket (subpath \"{p}\")))"
        ));
    }
    // Explicitly deny the separate gh token file even if protoagent_home is overridden elsewhere.
    let gh_tok = sbpl_escape(&canonical_or_orig(&default_pa.join("gh-token")).to_string_lossy());
    lines.push(format!(
        "(deny file-read* file-write* (literal \"{gh_tok}\"))"
    ));
    let home_gh_tok =
        sbpl_escape(&canonical_or_orig(&policy.protoagent_home.join("gh-token")).to_string_lossy());
    if home_gh_tok != gh_tok {
        lines.push(format!(
            "(deny file-read* file-write* (literal \"{home_gh_tok}\"))"
        ));
    }

    lines.push(String::new());
    lines.push("; Re-allow session control socket, workdir, run_dir, and caches".to_string());
    if let Some(ctl) = &policy.ctl_sock {
        let p = sbpl_escape(&canonical_or_orig(ctl).to_string_lossy());
        lines.push(format!("(allow file-read* file-write* (literal \"{p}\"))"));
        lines.push(format!(
            "(allow network-outbound (remote unix-socket (literal \"{p}\")))"
        ));
    }
    let wd = sbpl_escape(&canonical_or_orig(&policy.workdir).to_string_lossy());
    if policy.read_only_workdir {
        lines.push(format!("(allow file-read* (subpath \"{wd}\"))"));
        lines.push(format!("(deny file-write* (subpath \"{wd}\"))"));
    } else {
        lines.push(format!("(allow file-read* file-write* (subpath \"{wd}\"))"));
    }
    if let Some(rd) = &policy.run_dir {
        let p = sbpl_escape(&canonical_or_orig(rd).to_string_lossy());
        lines.push(format!("(allow file-read* file-write* (subpath \"{p}\"))"));
    }
    for wp in &policy.writable_paths {
        let p = sbpl_escape(&canonical_or_orig(wp).to_string_lossy());
        lines.push(format!("(allow file-read* file-write* (subpath \"{p}\"))"));
    }
    for rp in &policy.readonly_paths {
        let p = sbpl_escape(&canonical_or_orig(rp).to_string_lossy());
        lines.push(format!("(allow file-read* (subpath \"{p}\"))"));
    }
    // Last, since the last matching rule wins.
    for dp in &policy.deny_paths {
        let dir = canonical_or_orig(dp);
        let p = sbpl_escape(&dir.to_string_lossy());
        lines.push(format!("(deny file-read* file-write* (subpath \"{p}\"))"));
        keep_parents(&mut lines, &dir);
    }
    for rm in &policy.ro_mounts {
        let dir = canonical_or_orig(rm);
        let p = sbpl_escape(&dir.to_string_lossy());
        lines.push(format!("(allow file-read* (subpath \"{p}\"))"));
        lines.push(format!("(deny file-write* (subpath \"{p}\"))"));
        keep_parents(&mut lines, &dir);
    }
    lines.join("\n")
}

/// Checks whether the platform OS sandbox runtime (`bwrap` on Linux, `/usr/bin/sandbox-exec` on
/// macOS) is installed and available.
pub fn sandbox_runtime_available() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if crate::find_in_path("bwrap").is_some() {
            Ok(())
        } else {
            Err("sandbox = true requires bubblewrap (`bwrap`) on Linux, but `bwrap` was not found in PATH".into())
        }
    }
    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            Ok(())
        } else {
            Err(
                "sandbox = true requires `/usr/bin/sandbox-exec` on macOS, but it was not found"
                    .into(),
            )
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err("OS sandbox is not supported on this platform".into())
    }
}

/// Wraps `sh -c <cmd_line>` inside the platform OS sandbox with a secret-free environment.
pub fn wrap_shell_command(
    policy: &SandboxPolicy,
    cmd_line: &str,
    extra_env: &[(String, String)],
) -> io::Result<SandboxedCommand> {
    let args = vec!["-c".to_string(), cmd_line.to_string()];
    wrap_exec_command_in(policy, &policy.workdir, "sh", &args, extra_env)
}

/// Wraps a direct executable invocation (`program` + `program_args`, no `sh -c` interpolation)
/// inside the platform OS sandbox rooted at `chdir` with a secret-free environment.
pub fn wrap_exec_command_in(
    policy: &SandboxPolicy,
    chdir: &Path,
    program: &str,
    program_args: &[String],
    extra_env: &[(String, String)],
) -> io::Result<SandboxedCommand> {
    for dir in policy.ro_mounts.iter().chain(&policy.deny_paths) {
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("sandbox: {} is not a directory", dir.display()),
            ));
        }
    }
    let host_env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let env = sanitize_env_with_allowlist(&host_env, extra_env, &policy.extra_env_allowlist);
    wrap_platform(policy, chdir, program, program_args, env)
}

#[cfg(target_os = "linux")]
fn find_bwrap(policy: &SandboxPolicy) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(explicit) = &policy.bwrap_bin {
        if explicit.is_file() {
            return Ok(explicit.clone());
        }
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "sandbox = true requires bubblewrap (`bwrap`) on Linux, but `{}` was not found; install `bubblewrap` or set `sandbox = false` on trusted steps",
                explicit.display()
            ),
        ));
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("bwrap");
        if let Ok(md) = std::fs::metadata(&candidate) {
            if md.is_file() && (md.permissions().mode() & 0o111) != 0 {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "sandbox = true requires bubblewrap (`bwrap`) on Linux, but `bwrap` was not found in PATH; install `bubblewrap` or set `sandbox = false` on trusted steps",
    ))
}

#[cfg(target_os = "linux")]
fn wrap_platform(
    policy: &SandboxPolicy,
    chdir: &Path,
    program: &str,
    program_args: &[String],
    env: Vec<(String, String)>,
) -> io::Result<SandboxedCommand> {
    let bwrap = find_bwrap(policy)?;
    let mut args: Vec<String> = vec![
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--die-with-parent".into(),
    ];

    let mask_if_present = |args: &mut Vec<String>, p: &Path| {
        if p.exists() {
            let s = canonical_or_orig(p).to_string_lossy().into_owned();
            args.push("--tmpfs".into());
            args.push(s);
        }
    };

    // Mask protoagent home (daemon.sock, nodes/*.sock, gh-token, trusted/, sessions.json)
    // and host credential directories.
    mask_if_present(&mut args, &policy.protoagent_home);
    let default_pa = policy.user_home.join(".protoagent");
    if default_pa != policy.protoagent_home {
        mask_if_present(&mut args, &default_pa);
    }
    for rel in [".ssh", ".config/gh", ".aws", ".kube", ".gnupg", ".docker"] {
        mask_if_present(&mut args, &policy.user_home.join(rel));
    }

    // Re-expose only this session's ctl.sock from inside protoagent_home.
    if let Some(ctl) = &policy.ctl_sock {
        if ctl.exists() {
            let s = canonical_or_orig(ctl).to_string_lossy().into_owned();
            args.push("--bind".into());
            args.push(s.clone());
            args.push(s);
        }
    }

    // Re-expose read-only paths (e.g. shared git common dir for worktrees).
    for rp in &policy.readonly_paths {
        if rp.exists() {
            let s = canonical_or_orig(rp).to_string_lossy().into_owned();
            args.push("--ro-bind".into());
            args.push(s.clone());
            args.push(s);
        }
    }

    // Re-expose writable paths AFTER all tmpfs masks so tests/projects under /tmp or home work.
    let bind_rw = |args: &mut Vec<String>, p: &Path| {
        if p.exists() {
            let s = canonical_or_orig(p).to_string_lossy().into_owned();
            args.push("--bind".into());
            args.push(s.clone());
            args.push(s);
        }
    };
    let bind_ro = |args: &mut Vec<String>, p: &Path| {
        if p.exists() {
            let s = canonical_or_orig(p).to_string_lossy().into_owned();
            args.push("--ro-bind".into());
            args.push(s.clone());
            args.push(s);
        }
    };
    if policy.read_only_workdir {
        bind_ro(&mut args, &policy.workdir);
    } else {
        bind_rw(&mut args, &policy.workdir);
    }
    if let Some(rd) = &policy.run_dir {
        bind_rw(&mut args, rd);
    }
    for wp in &policy.writable_paths {
        bind_rw(&mut args, wp);
    }
    // Last, so that they cover the binds above.
    for dp in &policy.deny_paths {
        mask_if_present(&mut args, dp);
    }
    for rm in &policy.ro_mounts {
        bind_ro(&mut args, rm);
    }

    args.push("--chdir".into());
    let chdir_arg = if chdir.exists() {
        canonical_or_orig(chdir)
    } else {
        chdir.to_path_buf()
    };
    args.push(chdir_arg.to_string_lossy().into_owned());
    args.push("--".into());
    args.push(program.to_string());
    args.extend(program_args.iter().cloned());

    Ok(SandboxedCommand {
        program: bwrap.to_string_lossy().into_owned(),
        args,
        env,
    })
}

#[cfg(target_os = "macos")]
fn wrap_platform(
    policy: &SandboxPolicy,
    _chdir: &Path,
    program: &str,
    program_args: &[String],
    env: Vec<(String, String)>,
) -> io::Result<SandboxedCommand> {
    let seatbelt = Path::new("/usr/bin/sandbox-exec");
    if !seatbelt.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "sandbox = true requires `/usr/bin/sandbox-exec` on macOS, but it was not found",
        ));
    }
    let profile = macos_seatbelt_profile(policy);
    let mut args = vec!["-p".into(), profile, "--".into(), program.to_string()];
    args.extend(program_args.iter().cloned());
    Ok(SandboxedCommand {
        program: seatbelt.to_string_lossy().into_owned(),
        args,
        env,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn wrap_platform(
    _policy: &SandboxPolicy,
    _chdir: &Path,
    _program: &str,
    _program_args: &[String],
    _env: Vec<(String, String)>,
) -> io::Result<SandboxedCommand> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "OS sandbox is not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy(base: &Path) -> SandboxPolicy {
        let home = base.join("pa-home");
        let user = base.join("user");
        let wd = base.join("proj");
        let rd = wd.join(".protoagent/runs/r1");
        let ctl = home.join("ctl/s1.sock");
        SandboxPolicy {
            workdir: wd,
            run_dir: Some(rd),
            ctl_sock: Some(ctl),
            protoagent_home: home,
            user_home: user,
            writable_paths: Vec::new(),
            readonly_paths: Vec::new(),
            extra_env_allowlist: Vec::new(),
            read_only_workdir: false,
            ro_mounts: Vec::new(),
            deny_paths: Vec::new(),
            bwrap_bin: None,
        }
    }

    #[test]
    fn sanitize_env_strips_secrets_and_keeps_allowlist() {
        let host = vec![
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), "/home/alice".into()),
            ("GH_TOKEN".into(), "ghp_secret".into()),
            ("GITHUB_TOKEN".into(), "ghp_secret2".into()),
            ("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into()),
            ("AWS_SECRET_ACCESS_KEY".into(), "aws_secret".into()),
            ("ANTHROPIC_API_KEY".into(), "sk-ant".into()),
        ];
        let extra = vec![
            ("PROTOAGENT_CTL".into(), "/pa/ctl/s1.sock".into()),
            ("TERM".into(), "xterm-256color".into()),
        ];
        let map: BTreeMap<_, _> = sanitize_env(&host, &extra).into_iter().collect();
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(map.get("HOME").map(String::as_str), Some("/home/alice"));
        assert_eq!(
            map.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant")
        );
        assert_eq!(
            map.get("PROTOAGENT_CTL").map(String::as_str),
            Some("/pa/ctl/s1.sock")
        );
        assert_eq!(map.get("TERM").map(String::as_str), Some("xterm-256color"));
        for forbidden in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "SSH_AUTH_SOCK",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(!map.contains_key(forbidden), "{forbidden} leaked");
        }

        let host_with_custom = vec![
            ("CUSTOM_AGENT_KEY".into(), "custom-val".into()),
            ("GH_TOKEN".into(), "ghp_secret".into()),
        ];
        let custom_map: BTreeMap<_, _> =
            sanitize_env_with_allowlist(&host_with_custom, &[], &["CUSTOM_AGENT_KEY".to_string()])
                .into_iter()
                .collect();
        assert_eq!(
            custom_map.get("CUSTOM_AGENT_KEY").map(String::as_str),
            Some("custom-val")
        );
        assert!(!custom_map.contains_key("GH_TOKEN"));
    }

    #[test]
    fn macos_seatbelt_profile_blocks_secrets_and_allows_ctl_and_workdir() {
        let p = sample_policy(Path::new("/tmp/sb-test"));
        let sbpl = macos_seatbelt_profile(&p);
        assert!(sbpl.contains("(version 1)"));
        assert!(sbpl.contains("(allow default)"));
        assert!(sbpl.contains("(deny file-read* file-write* (subpath \"/tmp/sb-test/pa-home\"))"));
        assert!(sbpl.contains("(deny file-read* file-write* (subpath \"/tmp/sb-test/user/.ssh\"))"));
        assert!(sbpl.contains(
            "(deny file-read* file-write* (literal \"/tmp/sb-test/user/.protoagent/gh-token\"))"
        ));
        assert!(sbpl
            .contains("(deny file-read* file-write* (literal \"/tmp/sb-test/pa-home/gh-token\"))"));
        assert!(sbpl.contains(
            "(allow file-read* file-write* (literal \"/tmp/sb-test/pa-home/ctl/s1.sock\"))"
        ));
        assert!(sbpl.contains(
            "(allow network-outbound (remote unix-socket (literal \"/tmp/sb-test/pa-home/ctl/s1.sock\")))"
        ));
        assert!(sbpl.contains("(allow file-read* file-write* (subpath \"/tmp/sb-test/proj\"))"));
        assert!(sbpl.contains(
            "(allow file-read* file-write* (subpath \"/tmp/sb-test/proj/.protoagent/runs/r1\"))"
        ));
    }

    #[test]
    fn macos_seatbelt_profile_denies_holdout_and_mounts_it_read_only() {
        let deny = "(deny file-read* file-write* (subpath \"/tmp/sb-ho/proj/checks/h\"))";
        let keep_parent = "(deny file-write-unlink (literal \"/tmp/sb-ho/proj/checks\"))";
        let allow_wd = "(allow file-read* file-write* (subpath \"/tmp/sb-ho/proj\"))";
        let (read, no_write) = (
            "(allow file-read* (subpath \"/tmp/sb-ho/proj/checks/h\"))",
            "(deny file-write* (subpath \"/tmp/sb-ho/proj/checks/h\"))",
        );
        let holdout = PathBuf::from("/tmp/sb-ho/proj/checks/h");
        let at = |sbpl: &str, rule: &str| {
            (sbpl.lines().position(|l| l == rule)).unwrap_or_else(|| panic!("{rule}\n{sbpl}"))
        };

        let mut agent = sample_policy(Path::new("/tmp/sb-ho"));
        agent.deny_paths = vec![holdout.clone()];
        let sbpl = macos_seatbelt_profile(&agent);
        assert!(at(&sbpl, deny) > at(&sbpl, allow_wd), "{sbpl}");
        at(&sbpl, keep_parent);
        assert!(!sbpl.contains(read));

        let mut run = sample_policy(Path::new("/tmp/sb-ho"));
        run.ro_mounts = vec![holdout];
        let sbpl = macos_seatbelt_profile(&run);
        assert!(at(&sbpl, read) > at(&sbpl, allow_wd), "{sbpl}");
        assert!(at(&sbpl, no_write) > at(&sbpl, allow_wd), "{sbpl}");
        assert!(at(&sbpl, keep_parent) > at(&sbpl, allow_wd), "{sbpl}");
        assert!(!sbpl.contains(deny));
    }

    /// A policy on real directories with a holdout inside the writable workdir.
    fn holdout_policy(tag: &str) -> (PathBuf, SandboxPolicy, PathBuf) {
        let base = std::env::temp_dir().join(format!("pa-sb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let base = std::fs::canonicalize(base).expect("canonicalize");
        let p = sample_policy(&base);
        let holdout = p.workdir.join("checks/h");
        std::fs::create_dir_all(&holdout).expect("mkdir holdout");
        std::fs::create_dir_all(p.run_dir.as_ref().unwrap()).expect("mkdir run_dir");
        std::fs::write(holdout.join("secret"), "s3cret\n").expect("secret");
        (base, p, holdout)
    }

    #[test]
    fn missing_holdout_fails_explicitly() {
        let (base, p, holdout) = holdout_policy("ho-missing");
        std::fs::remove_dir_all(&holdout).expect("rm holdout");
        let deny = SandboxPolicy {
            deny_paths: vec![holdout.clone()],
            ..p.clone()
        };
        let ro = SandboxPolicy {
            ro_mounts: vec![holdout],
            ..p
        };
        let errs = [&deny, &ro].map(|p| wrap_shell_command(p, "true", &[]).map(|_| ()));
        let _ = std::fs::remove_dir_all(&base);
        for e in errs {
            assert_eq!(e.expect_err("must fail").kind(), io::ErrorKind::NotFound);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_args_mask_holdout_and_bind_it_read_only_after_the_workdir() {
        let (base, mut p, holdout) = holdout_policy("ho-args");
        // only the arguments are looked at, nothing runs
        p.bwrap_bin = Some(PathBuf::from("/bin/sh"));
        let h = holdout.to_string_lossy().into_owned();
        let wd = p.workdir.to_string_lossy().into_owned();
        let at = |p: &SandboxPolicy, want: &[&str]| {
            let args = wrap_shell_command(p, "true", &[]).expect("wrap").args;
            args.windows(want.len()).position(|w| w == want)
        };
        let (mask, bind) = (["--tmpfs", &h], ["--ro-bind", &h, &h]);

        p.deny_paths = vec![holdout.clone()];
        assert!(at(&p, &mask) > at(&p, &["--bind", &wd, &wd]));
        assert_eq!(at(&p, &bind), None);

        p.deny_paths.clear();
        p.ro_mounts = vec![holdout];
        assert!(at(&p, &bind) > at(&p, &["--bind", &wd, &wd]));
        assert_eq!(at(&p, &mask), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sandbox_hides_holdout_from_agents_and_keeps_it_read_only_for_its_step() {
        #[cfg(target_os = "linux")]
        if skipped_in_a_sandboxed_step("sandbox_hides_holdout") {
            return;
        }
        let (base, p, holdout) = holdout_policy("ho-run");
        let run = |p: &SandboxPolicy, script: &str| {
            let wrapped = wrap_shell_command(p, script, &[]).expect("wrap");
            let mut cmd = std::process::Command::new(&wrapped.program);
            cmd.args(&wrapped.args).current_dir(&p.workdir).env_clear();
            cmd.envs(wrapped.env);
            let out = crate::output(&mut cmd).expect("run sandbox");
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let agent = SandboxPolicy {
            deny_paths: vec![holdout.clone()],
            ..p.clone()
        };
        // `set -e` ignores a failing `! cmd`, hence the `&& exit`
        let mut script = "echo ok > work.out; cat checks/h/secret && exit 1; \
                          echo bad >> checks/h/secret; "
            .to_string();
        if cfg!(target_os = "macos") {
            script += "mv checks moved && exit 2; ";
        }
        script += "exit 0";
        let hidden = run(&agent, &script);
        let step = SandboxPolicy {
            ro_mounts: vec![holdout.clone()],
            ..p.clone()
        };
        let mut script = "grep -q s3cret checks/h/secret || exit 1; \
                          echo bad >> checks/h/secret && exit 2; touch checks/h/new && exit 3; \
                          rm -f checks/h/secret && exit 4; "
            .to_string();
        if cfg!(target_os = "macos") {
            script += "mv checks moved && exit 5; ";
        }
        script += "exit 0";
        let read_only = run(&step, &script);
        let work_ok = p.workdir.join("work.out").exists();
        let secret = std::fs::read_to_string(holdout.join("secret"));
        let files = std::fs::read_dir(&holdout).map(|d| d.count());
        let _ = std::fs::remove_dir_all(&base);
        assert!(hidden.0 && work_ok, "agent step: {}", hidden.1);
        assert!(read_only.0, "holdout step: {}", read_only.1);
        assert_eq!(secret.expect("secret kept"), "s3cret\n");
        assert_eq!(files.expect("holdout kept"), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_bwrap_fails_explicitly() {
        let mut p = sample_policy(Path::new("/tmp/sb-missing"));
        p.bwrap_bin = Some(PathBuf::from("/nonexistent/bwrap"));
        let err = wrap_shell_command(&p, "echo hi", &[]).expect_err("must fail without bwrap");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("bwrap"), "{err}");
    }

    /// Inside a sandboxed pipeline step (the CI gate) bwrap cannot make a second namespace: true then,
    /// with a note. Anywhere else a bwrap that does not work fails the test.
    #[cfg(target_os = "linux")]
    fn skipped_in_a_sandboxed_step(test: &str) -> bool {
        let nested = std::env::var_os("PROTOAGENT_CTL").is_some()
            && std::process::Command::new("bwrap")
                .args(["--ro-bind", "/", "/", "true"])
                .output()
                .is_ok_and(|o| !o.status.success());
        if nested {
            eprintln!("{test}: skipped, no nested bwrap in a sandboxed step");
        }
        nested
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_blocks_daemon_sock_ssh_nodes_gh_token_and_env_while_allowing_workdir_run_dir_and_ctl()
    {
        if skipped_in_a_sandboxed_step("bwrap_blocks_daemon_sock") {
            return;
        }
        use std::os::unix::net::UnixListener;

        let base = std::env::temp_dir().join(format!("pa-sb-linux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let p = sample_policy(&base);
        std::fs::create_dir_all(p.protoagent_home.join("nodes")).expect("mkdir nodes");
        std::fs::create_dir_all(p.protoagent_home.join("ctl")).expect("mkdir ctl");
        std::fs::create_dir_all(p.user_home.join(".ssh")).expect("mkdir ssh");
        std::fs::create_dir_all(p.run_dir.as_ref().unwrap()).expect("mkdir run_dir");

        let _daemon_l = UnixListener::bind(p.protoagent_home.join("daemon.sock")).expect("daemon");
        let _node_l = UnixListener::bind(p.protoagent_home.join("nodes/n1.sock")).expect("node");
        let _ctl_l = UnixListener::bind(p.ctl_sock.as_ref().unwrap()).expect("ctl");
        std::fs::write(p.protoagent_home.join("gh-token"), "ghp_secret\n").expect("gh-token");
        std::fs::write(p.user_home.join(".ssh/id_rsa"), "secret-key\n").expect("ssh");

        let script = format!(
            concat!(
                "set -e; ",
                "echo ok > work.out; ",
                "echo ok > \"{rd}/run.out\"; ",
                "test ! -e \"{home}/daemon.sock\"; ",
                "test ! -e \"{home}/nodes/n1.sock\"; ",
                "test ! -e \"{home}/gh-token\"; ",
                "test ! -e \"{user}/.ssh/id_rsa\"; ",
                "test -S \"{ctl}\"; ",
                "test -z \"${{GH_TOKEN:-}}\""
            ),
            rd = p.run_dir.as_ref().unwrap().display(),
            home = p.protoagent_home.display(),
            user = p.user_home.display(),
            ctl = p.ctl_sock.as_ref().unwrap().display(),
        );
        let wrapped = wrap_shell_command(&p, &script, &[]).expect("wrap");
        let mut cmd = std::process::Command::new(&wrapped.program);
        cmd.args(&wrapped.args).env_clear();
        for (k, v) in &wrapped.env {
            cmd.env(k, v);
        }
        let out = crate::output(&mut cmd).expect("run bwrap");
        let ok = out.status.success();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let work_ok = p.workdir.join("work.out").exists();
        let run_ok = p.run_dir.as_ref().unwrap().join("run.out").exists();
        let _ = std::fs::remove_dir_all(&base);
        assert!(ok, "bwrap script failed: {stderr}");
        assert!(work_ok && run_ok);
    }

    #[test]
    fn macos_seatbelt_profile_supports_read_only_workdir() {
        let mut p = sample_policy(Path::new("/tmp/sb-ro"));
        p.read_only_workdir = true;
        let sbpl = macos_seatbelt_profile(&p);
        assert!(sbpl.contains("(allow file-read* (subpath \"/tmp/sb-ro/proj\"))"));
        assert!(sbpl.contains("(deny file-write* (subpath \"/tmp/sb-ro/proj\"))"));
        assert!(sbpl.contains(
            "(allow file-read* file-write* (subpath \"/tmp/sb-ro/proj/.protoagent/runs/r1\"))"
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_read_only_workdir_blocks_repo_writes_but_allows_run_dir() {
        if skipped_in_a_sandboxed_step("bwrap_read_only_workdir") {
            return;
        }
        let base = std::env::temp_dir().join(format!("pa-sb-ro-linux-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut p = sample_policy(&base);
        p.read_only_workdir = true;
        std::fs::create_dir_all(&p.protoagent_home).expect("mkdir home");
        std::fs::create_dir_all(&p.user_home).expect("mkdir user");
        std::fs::create_dir_all(p.run_dir.as_ref().unwrap()).expect("mkdir run_dir");
        std::fs::write(p.workdir.join("tracked.txt"), "hello\n").expect("write tracked");

        let script = format!(
            concat!(
                "set -e; ",
                "test -f tracked.txt; ",
                "! (echo bad > work.out 2>/dev/null); ",
                "echo ok > \"{rd}/handoff.md\""
            ),
            rd = p.run_dir.as_ref().unwrap().display(),
        );
        let wrapped = wrap_shell_command(&p, &script, &[]).expect("wrap");
        let mut cmd = std::process::Command::new(&wrapped.program);
        cmd.args(&wrapped.args).env_clear();
        for (k, v) in &wrapped.env {
            cmd.env(k, v);
        }
        let out = crate::output(&mut cmd).expect("run bwrap");
        let ok = out.status.success();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let work_blocked = !p.workdir.join("work.out").exists();
        let run_ok = p.run_dir.as_ref().unwrap().join("handoff.md").exists();
        let _ = std::fs::remove_dir_all(&base);
        assert!(ok, "bwrap ro script failed: {stderr}");
        assert!(work_blocked && run_ok);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrap_exec_command_in_avoids_shell_and_honors_chdir_and_ro_workdir() {
        let (base, mut p, _holdout) = holdout_policy("exec-in");
        p.bwrap_bin = Some(PathBuf::from("/bin/sh"));
        p.read_only_workdir = true;
        let sub = p.workdir.join("sub");
        std::fs::create_dir_all(&sub).expect("mkdir sub");

        let args = vec!["-n".to_string(), "hello; echo injected".to_string()];
        let boxed = wrap_exec_command_in(&p, &sub, "echo", &args, &[]).expect("wrap exec");
        let wd = p.workdir.to_string_lossy().into_owned();
        let sub_s = sub.to_string_lossy().into_owned();
        assert!(
            boxed.args.windows(3).any(|w| w == ["--ro-bind", &wd, &wd]),
            "missing ro-bind: {:?}",
            boxed.args
        );
        assert!(
            boxed.args.windows(2).any(|w| w == ["--chdir", &sub_s]),
            "missing chdir: {:?}",
            boxed.args
        );
        let tail = &boxed.args[boxed.args.len() - 4..];
        assert_eq!(tail, ["--", "echo", "-n", "hello; echo injected"]);
        assert!(
            !boxed.args.windows(2).any(|w| w == ["sh", "-c"]),
            "must not wrap direct exec in sh -c: {:?}",
            boxed.args
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sandboxed_command_to_command_sets_dir_args_and_clean_env() {
        let dir = std::env::temp_dir().join(format!("pa-sb-tocmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::env::set_var("PA_SB_LEAK_TEST", "should-not-leak");
        let boxed = SandboxedCommand {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                "printf '%s|%s|%s' \"$PWD\" \"$PA_SB_ALLOWED\" \"${PA_SB_LEAK_TEST:-}\"".into(),
            ],
            env: vec![("PA_SB_ALLOWED".into(), "yes".into())],
        };
        let mut cmd = boxed.to_command(&dir);
        let out = crate::output(&mut cmd).expect("run sandboxed command");
        let expected_dir = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut parts = stdout.split('|');
        let got_dir = std::path::PathBuf::from(parts.next().expect("pwd"));
        let got_dir = std::fs::canonicalize(&got_dir).unwrap_or(got_dir);
        assert_eq!(got_dir, expected_dir);
        assert_eq!(parts.next(), Some("yes"));
        assert_eq!(parts.next(), Some(""));
    }
}
