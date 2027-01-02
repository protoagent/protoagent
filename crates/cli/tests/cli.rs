//! The real `protoagent` binary against a real `protoagentd` in a temp home.
//!
//! Every test has its own `PROTOAGENT_HOME` and `HOME` (passed per command, never set on the
//! test process), so tests run in parallel and never touch `~/.protoagent`.
//!
//! The daemon: the CLI spawns `protoagentd` found next to its own executable
//! (`target/<profile>/`), but `cargo test -p protoagent-cli` does not build it. So the tests
//! build it once (a no-op when it is fresh) and start it themselves for the temp home, waiting for the
//! socket; the CLI then finds a live socket and never spawns its own. [`Cleanup`] stops it
//! (and whatever `daemon.pid` names, in case the CLI ever respawned one) with SIGTERM.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const FAKE_AGENT: &str = "name = \"fake\"\nlaunch = \"sleep 1000\"\nresume = \"sleep 1000\"\n\n[detect]\nkind = \"none\"\n";

/// Build `protoagentd` next to `cli` via `cargo build -p protoagent-daemon --bin protoagentd`.
fn build_daemon_bin(cli: &Path) {
    let mut cargo = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo.args([
        "build",
        "-q",
        "-p",
        "protoagent-daemon",
        "--bin",
        "protoagentd",
    ]);
    // cargo sets these for the test process; build scripts that watch them (ring:
    // CARGO_PKG_NAME) would make this build and the next outer one rebuild every time
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy();
        let set_by_cargo_test = [
            "CARGO_PKG_",
            "CARGO_MANIFEST_",
            "CARGO_CRATE_",
            "CARGO_BIN_",
        ]
        .iter()
        .any(|p| k.starts_with(p))
            || k == "CARGO_PRIMARY_PACKAGE"
            || k == "CARGO_TARGET_TMPDIR";
        if set_by_cargo_test {
            cargo.env_remove(&*k);
        }
    }
    let profile_dir = cli.parent().expect("binary has a parent dir");
    if profile_dir.file_name().is_some_and(|n| n == "release") {
        cargo.arg("--release");
    }
    let st = cargo.status().expect("run cargo build");
    assert!(st.success(), "cargo build protoagentd failed");
}

/// Resolve `protoagentd` next to `cli`, honoring `PROTOAGENT_TEST_SKIP_DAEMON_BUILD` and
/// deduplicating concurrent builds across `cargo-nextest` test processes using `File::lock()`.
fn resolve_daemon_bin(
    cli: &Path,
    skip_build: bool,
    nextest_run_id: Option<&std::ffi::OsStr>,
    stamp_dir: &Path,
    build: impl FnOnce(),
) -> PathBuf {
    use std::io::Write;

    let bin = cli.with_file_name("protoagentd");
    if skip_build {
        assert!(
            bin.is_file(),
            "PROTOAGENT_TEST_SKIP_DAEMON_BUILD is set, but {} does not exist",
            bin.display()
        );
        return bin;
    }

    if let Some(run_id) = nextest_run_id.filter(|v| !v.is_empty()) {
        let safe_id: String = run_id
            .to_string_lossy()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stamp_path = stamp_dir.join(format!("pa-cli-daemon-built-{safe_id}"));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&stamp_path)
            .expect("open daemon build stamp");
        f.lock().expect("lock daemon build stamp");
        if f.metadata().map(|m| m.len() > 0).unwrap_or(false) && bin.is_file() {
            return bin;
        }
        build();
        assert!(
            bin.is_file(),
            "daemon build finished, but {} does not exist",
            bin.display()
        );
        f.write_all(b"ok").expect("write daemon build stamp");
        f.flush().expect("flush daemon build stamp");
        return bin;
    }

    build();
    bin
}

/// `protoagentd` next to the CLI binary, built (or brought up to date) once per test run, so
/// a stale daemon binary is never tested.
fn daemon_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let cli = Path::new(env!("CARGO_BIN_EXE_protoagent"));
        let skip_build = std::env::var_os("PROTOAGENT_TEST_SKIP_DAEMON_BUILD")
            .is_some_and(|v| !v.is_empty() && v != "0");
        let run_id = std::env::var_os("NEXTEST_RUN_ID");
        resolve_daemon_bin(
            cli,
            skip_build,
            run_id.as_deref(),
            &std::env::temp_dir(),
            || build_daemon_bin(cli),
        )
    })
}

/// `bin` without the `PROTOAGENT_*` of a session these tests may run in: a step session's
/// `PROTOAGENT_CTL` would send the CLI to the real daemon.
fn hermetic(bin: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(bin);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("PROTOAGENT_") {
            cmd.env_remove(k);
        }
    }
    cmd
}

/// A temp home + project dir; stops the daemon on drop, whatever the test did.
struct Cleanup {
    root: PathBuf,
    daemon: Option<Child>,
}

impl Cleanup {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("pa-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("proj")).unwrap();
        Self { root, daemon: None }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn proj(&self) -> PathBuf {
        self.root.join("proj")
    }

    /// The real daemon on this home, as `client::spawn_daemon` starts it.
    fn start_daemon(&mut self) {
        let err = std::fs::File::create(self.home().join("daemon.err")).unwrap();
        let child = hermetic(daemon_bin())
            .env("PROTOAGENT_HOME", self.home())
            .env("HOME", &self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .process_group(0)
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let sock = self.home().join("daemon.sock");
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(&sock).is_err() {
            assert!(Instant::now() < deadline, "daemon did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `protoagent <args>` in `dir` on this home.
    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .args(args)
            .current_dir(dir)
            .env("PROTOAGENT_HOME", self.home())
            .env("HOME", &self.root)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// `init` + the fake agent profile in the project.
    fn init_project(&self) {
        let out = self.run(&self.proj(), &["init", "-n", "demo"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        let agents = self.proj().join(".protoagent").join("agents.d");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("fake.toml"), FAKE_AGENT).unwrap();
    }
}

fn sigterm(pid: i32) {
    // SAFETY: kill takes plain integers; a gone pid yields ESRCH, which is fine here.
    unsafe { libc::kill(pid, libc::SIGTERM) };
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // a daemon the CLI might have spawned itself is named in daemon.pid
        let other = std::fs::read_to_string(self.home().join("daemon.pid"))
            .ok()
            .and_then(|s| s.lines().next()?.trim().parse::<i32>().ok());
        let ours = self.daemon.as_ref().map(|c| c.id() as i32);
        for pid in ours.into_iter().chain(other) {
            sigterm(pid);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        if let Some(child) = self.daemon.as_mut() {
            while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = other.filter(|&p| Some(p) != ours) {
            while pid_alive(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn init_creates_the_project() {
    let t = Cleanup::new("init");
    let out = t.run(&t.proj(), &["init", "-n", "demo"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("initialized protoagent project \"demo\" in "),
        "{stdout}"
    );
    assert!(t.proj().join(".protoagent").is_dir());
}

#[test]
fn init_preserves_existing_metadata_and_fails_on_damaged_project_json() {
    let t = Cleanup::new("init-preserve");
    let proj = t.proj();
    let read_info = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(proj.join(".protoagent/project.json")).unwrap())
            .unwrap()
    };

    assert!(t
        .run(&proj, &["init", "--name", "Nice", "--description", "Desc"])
        .status
        .success());
    let info = read_info();
    assert_eq!(
        (info["name"].as_str(), info["description"].as_str()),
        (Some("Nice"), Some("Desc"))
    );

    // Bare init keeps both name and description.
    assert!(t.run(&proj, &["init"]).status.success());
    let info = read_info();
    assert_eq!(
        (info["name"].as_str(), info["description"].as_str()),
        (Some("Nice"), Some("Desc"))
    );

    // Updating only --name preserves description; updating only --description preserves name.
    assert!(t.run(&proj, &["init", "--name", "New"]).status.success());
    let info = read_info();
    assert_eq!(
        (info["name"].as_str(), info["description"].as_str()),
        (Some("New"), Some("Desc"))
    );

    assert!(t
        .run(&proj, &["init", "--description", "Updated"])
        .status
        .success());
    let info = read_info();
    assert_eq!(
        (info["name"].as_str(), info["description"].as_str()),
        (Some("New"), Some("Updated"))
    );

    // Damaged project.json fails without overwriting it.
    std::fs::write(proj.join(".protoagent/project.json"), "{broken").unwrap();
    let out = t.run(&proj, &["init"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(proj.join(".protoagent/project.json")).unwrap(),
        "{broken"
    );
}

#[test]
fn new_ls_rm_round_trip() {
    let mut t = Cleanup::new("new");
    t.init_project();
    t.start_daemon();
    let proj = t.proj();

    let out = t.run(&proj, &["new", "-a", "fake", "-n", "job", "--no-attach"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with("launched fake session \"job\" ("),
        "{stdout}"
    );

    let out = t.run(&proj, &["ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let mut lines = stdout.lines();
    let hdr = lines.next().unwrap();
    for col in ["NAME", "AGENT", "STATUS", "SESSION ID", "UPDATED"] {
        assert!(hdr.contains(col), "{hdr}");
    }
    let row: Vec<&str> = lines.next().expect("one row").split_whitespace().collect();
    assert_eq!(&row[..2], ["job", "fake"], "{stdout}");
    assert!(lines.next().is_none(), "{stdout}");

    let out = t.run(&proj, &["ls", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let list = v.as_array().expect("a JSON array");
    assert_eq!(list.len(), 1, "{v}");
    assert_eq!(list[0]["name"], "job");
    assert_eq!(list[0]["agent"], "fake");

    let out = t.run(&proj, &["rm", "job"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "deleted job\n");

    let out = t.run(&proj, &["ls", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v, serde_json::json!([]));
}

#[test]
fn halt_blocks_new_until_off() {
    let mut t = Cleanup::new("halt");
    t.init_project();
    t.start_daemon();
    let proj = t.proj();

    let out = t.run(&proj, &["halt", "on"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("halted:"),
        "{}",
        text(&out.stdout)
    );
    let out = t.run(&proj, &["new", "-a", "fake", "-n", "job", "--no-attach"]);
    assert!(!out.status.success(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("halted"),
        "{}",
        text(&out.stderr)
    );
    // refused before the assignment is written
    let out = t.run(&proj, &["ls", "--json"]);
    assert_eq!(text(&out.stdout).trim(), "[]");

    let out = t.run(&proj, &["halt", "off"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "running: sessions can start\n");
    let out = t.run(&proj, &["halt"]);
    assert_eq!(text(&out.stdout), "running: sessions can start\n");
}

#[test]
fn new_outside_a_project_fails() {
    let t = Cleanup::new("noproj");
    let proj = t.proj();
    let out = t.run(&proj, &["new", "-a", "fake", "--no-attach"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(stderr.starts_with("error: no .protoagent in "), "{stderr}");
    assert!(stderr.contains("run `protoagent init` first"), "{stderr}");
    // the local check fails before any daemon is involved
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn node_flag_on_a_local_command_fails() {
    let t = Cleanup::new("nodeflag");
    for args in [&["--node", "x", "init"][..], &["--node", "x", "node", "ls"]] {
        let out = t.run(&t.proj(), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(
            text(&out.stderr),
            "error: this command does not take --node\n",
            "{args:?}"
        );
    }
    assert!(!t.proj().join(".protoagent").exists());
}

/// Parse errors and missing pipelines exit 1; a good file reports its trust. No daemon starts.
#[test]
fn triggers_check_reports_spec_pipelines_and_trust() {
    use protoagent_core::pipeline::trust;
    let t = Cleanup::new("triggers");
    let proj = t.proj();
    let check = || t.run(&proj, &["triggers", "check"]);
    let fails = |needle: &str| {
        let out = check();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
        let err = text(&out.stderr);
        assert!(err.starts_with("error: ") && err.contains(needle), "{err}");
    };
    std::fs::create_dir_all(proj.join(".protoagent/pipelines")).unwrap();
    fails("triggers.toml");
    let write = |interval: &str| {
        let toml = format!(
            "[[trigger]]\nid = \"a\"\nsource = \"github_issues\"\ninterval = \"{interval}\"\n\
             pipeline = \"p\"\nroute_by_label = {{ bug = \"fix\" }}\n"
        );
        std::fs::write(proj.join(".protoagent/triggers.toml"), toml).unwrap();
    };
    write("5s");
    fails("trigger `a`: interval");
    write("1m");
    std::fs::write(proj.join(".protoagent/pipelines/p.toml"), "").unwrap();
    fails("trigger `a`: no pipeline `fix`");
    std::fs::write(proj.join(".protoagent/pipelines/fix.toml"), "").unwrap();
    let trusted = || {
        let out = check();
        assert!(out.status.success(), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    assert!(trusted().ends_with("trusted: no\n"));
    // the canonical project path keys the record
    let snap = trust::snapshot_triggers(&proj.canonicalize().unwrap()).unwrap();
    trust::trust_triggers(&t.home(), &snap).unwrap();
    assert!(trusted().ends_with("trusted: yes\n"));
    write("2m");
    assert!(trusted().ends_with("trusted: no\n"));
    // an agent's session cannot confirm its own edit
    for var in ["PROTOAGENT_SESSION", "PROTOAGENT_CTL"] {
        let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .args(["triggers", "trust"])
            .current_dir(&proj)
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env(var, "/nonexistent")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{var}");
        assert!(text(&out.stderr).contains("for the human"), "{var}");
    }
    assert!(trusted().ends_with("trusted: no\n"));
    let out = t.run(&proj, &["triggers", "trust"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(shown.contains("interval = \"2m\"") && shown.ends_with("trusted: yes\n"));
    assert!(trusted().ends_with("trusted: yes\n"));
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn queue_add_ls_pause_resume_rm_without_daemon() {
    let t = Cleanup::new("queue");
    let proj = t.proj();
    let changes = proj.join(".protoagent/changes");
    std::fs::create_dir_all(&changes).unwrap();

    // Reject --node on queue.
    let out = t.run(&proj, &["--node", "x", "queue", "ls"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: this command does not take --node\n"
    );

    // Invalid slug, missing pack, empty pack, --from 0, and --from past last wave.
    for args in [
        &["queue", "add", "../bad"][..],
        &["queue", "add", "missing"],
    ] {
        let out = t.run(&proj, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
    }
    std::fs::create_dir_all(changes.join("empty")).unwrap();
    let out = t.run(&proj, &["queue", "add", "empty"]);
    assert_eq!(out.status.code(), Some(1));

    let alpha = changes.join("alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(alpha.join("wave-1.md"), "feat: a1\n").unwrap();
    std::fs::write(alpha.join("wave-2.md"), "feat: a2\n").unwrap();
    let beta = changes.join("beta");
    std::fs::create_dir_all(&beta).unwrap();
    std::fs::write(beta.join("wave-1.md"), "feat: b1\n").unwrap();

    for args in [
        &["queue", "add", "alpha", "--from", "0"][..],
        &["queue", "add", "alpha", "--from", "3"],
    ] {
        let out = t.run(&proj, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
    }

    // Enqueue alpha (priority 1) and beta (priority 0, label approve).
    let out = t.run(
        &proj,
        &["queue", "add", "alpha", "--priority", "1", "--from", "1"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let q_alpha_1: serde_json::Value =
        serde_json::from_slice(&std::fs::read(alpha.join("queue.json")).unwrap()).unwrap();
    let first_enqueued = q_alpha_1["enqueued_at"].as_u64().unwrap();

    // Repeat add preserves enqueued_at.
    std::thread::sleep(Duration::from_millis(1100));
    let out = t.run(
        &proj,
        &["queue", "add", "alpha", "--priority", "5", "--label", "ui"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let q_alpha_2: serde_json::Value =
        serde_json::from_slice(&std::fs::read(alpha.join("queue.json")).unwrap()).unwrap();
    assert_eq!(q_alpha_2["enqueued_at"].as_u64().unwrap(), first_enqueued);
    assert_eq!(q_alpha_2["priority"].as_i64().unwrap(), 5);

    let out = t.run(
        &proj,
        &[
            "queue",
            "add",
            "beta",
            "--priority",
            "0",
            "--label",
            "approve",
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));

    // ls --json orders by priority and never starts a daemon.
    let out = t.run(&proj, &["queue", "ls", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let items: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(items[0]["slug"], "beta");
    assert_eq!(items[1]["slug"], "alpha");
    assert_eq!(items[1]["labels"], serde_json::json!(["ui"]));
    assert_eq!(items[1]["waves"][0]["state"], "pending");

    let out = t.run(&proj, &["queue", "ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let table = text(&out.stdout);
    assert!(table.contains("SLUG") && table.contains("beta") && table.contains("alpha"));

    // Pause / resume toggle paused flag.
    assert!(t.run(&proj, &["queue", "pause", "alpha"]).status.success());
    let q: serde_json::Value =
        serde_json::from_slice(&std::fs::read(alpha.join("queue.json")).unwrap()).unwrap();
    assert_eq!(q["paused"], true);
    assert!(t.run(&proj, &["queue", "resume", "alpha"]).status.success());
    let q: serde_json::Value =
        serde_json::from_slice(&std::fs::read(alpha.join("queue.json")).unwrap()).unwrap();
    assert_eq!(q["paused"], false);

    // Step sessions (`PROTOAGENT_CTL`) cannot mutate the wave queue, but can list it.
    for args in [
        &["queue", "add", "alpha"][..],
        &["queue", "pause", "alpha"],
        &["queue", "resume", "alpha"],
        &["queue", "rm", "alpha"],
    ] {
        let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .args(args)
            .current_dir(&proj)
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env("PROTOAGENT_CTL", "/nonexistent")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains("not allowed from a step session"),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .args(["queue", "ls"])
        .current_dir(&proj)
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .env("PROTOAGENT_CTL", "/nonexistent")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));

    // Corrupt queue.json reports a parse error rather than "not queued".
    std::fs::write(alpha.join("queue.json"), "{broken").unwrap();
    let out = t.run(&proj, &["queue", "pause", "alpha"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("invalid"),
        "{}",
        text(&out.stderr)
    );

    // rm deletes only queue.json, leaving wave files intact.
    assert!(t.run(&proj, &["queue", "rm", "alpha"]).status.success());
    assert!(!alpha.join("queue.json").exists());
    assert!(alpha.join("wave-1.md").exists());
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn pipelines_trust_validates_prints_summary_trusts_and_refuses_in_session() {
    use protoagent_core::pipeline::trust;
    let t = Cleanup::new("pipelines-trust");
    let proj = t.proj();
    std::fs::create_dir_all(proj.join(".protoagent/pipelines")).unwrap();
    std::fs::create_dir_all(proj.join(".protoagent/steps")).unwrap();
    std::fs::write(proj.join(".protoagent/steps/check.sh"), "echo ok\n").unwrap();

    // Reject --node on pipelines trust.
    let out = t.run(&proj, &["--node", "x", "pipelines", "trust", "p"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: this command does not take --node\n"
    );

    // Invalid pipeline TOML fails without writing a trust record.
    std::fs::write(proj.join(".protoagent/pipelines/bad.toml"), "not = [valid").unwrap();
    let out = t.run(&proj, &["pipelines", "trust", "bad"]);
    assert_eq!(out.status.code(), Some(1));
    let bad_snap = trust::snapshot(&proj.canonicalize().unwrap(), "bad").unwrap();
    assert!(!trust::trusted(&t.home(), &bad_snap));

    // Valid pipeline with a step script.
    let valid_toml = "name = \"p\"\nworktree = true\n[[step]]\nid = \"chk\"\nrun = \"sh .protoagent/steps/check.sh\"\n";
    std::fs::write(proj.join(".protoagent/pipelines/p.toml"), valid_toml).unwrap();
    let snap = trust::snapshot(&proj.canonicalize().unwrap(), "p").unwrap();
    assert!(!trust::trusted(&t.home(), &snap));

    // Refuse inside agent sessions (`PROTOAGENT_SESSION` and `PROTOAGENT_CTL`).
    for var in ["PROTOAGENT_SESSION", "PROTOAGENT_CTL"] {
        let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .args(["pipelines", "trust", "p"])
            .current_dir(&proj)
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env(var, "marker")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{var}");
        assert!(text(&out.stderr).contains("for the human"), "{var}");
        assert!(!trust::trusted(&t.home(), &snap), "{var}");
    }

    // Human invocation prints snapshot summary, trusts, and never spawns daemon.
    let out = t.run(&proj, &["pipelines", "trust", "p"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("sh .protoagent/steps/check.sh"), "{stdout}");
    assert!(
        stdout.contains("script .protoagent/steps/check.sh"),
        "{stdout}"
    );
    assert!(stdout.ends_with("trusted: yes\n"), "{stdout}");
    assert!(trust::trusted(&t.home(), &snap));
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn queue_resolves_git_common_root_from_linked_worktree() {
    let t = Cleanup::new("queue-wt");
    let proj = t.proj().canonicalize().unwrap();
    let wt = t.root.join("linked-wt");
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            text(&out.stderr)
        );
    };
    git(&proj, &["init", "-q", "-b", "main"]);
    git(&proj, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &proj,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/wt",
            wt.to_str().unwrap(),
        ],
    );

    let main_pack = proj.join(".protoagent/changes/epic-main");
    std::fs::create_dir_all(&main_pack).unwrap();
    std::fs::write(main_pack.join("wave-1.md"), "feat: from main\n").unwrap();

    // Without --workdir from inside linked worktree -> operates on main repo root and prints cd hint.
    let quoted_proj = proj.to_string_lossy().replace('\'', r"'\''");
    let expected_cd = format!("run the fixes from the project root: cd '{quoted_proj}'");
    let out = t.run(&wt, &["queue", "add", "epic-main"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains(&expected_cd),
        "{}",
        text(&out.stderr)
    );
    assert!(main_pack.join("queue.json").is_file());
    assert!(!wt.join(".protoagent/changes").exists());

    // From main repo root, no cd hint is printed.
    let out = t.run(&proj, &["queue", "ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        !text(&out.stderr).contains("run the fixes from the project root"),
        "{}",
        text(&out.stderr)
    );

    // Explicit --workdir pointing at main repo from linked worktree also prints cd hint.
    let out = t.run(
        &wt,
        &["--workdir", proj.to_str().unwrap(), "queue", "ls", "--json"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains(&expected_cd),
        "{}",
        text(&out.stderr)
    );
    let items: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(items.as_array().map(Vec::len), Some(1));
    assert_eq!(items[0]["slug"], "epic-main");

    // Running the fix commands from the hinted project root clears all blockers seen from wt.
    std::fs::create_dir_all(proj.join(".protoagent/pipelines")).unwrap();
    std::fs::write(
        proj.join(".protoagent/pipelines/p.toml"),
        "name = \"p\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        proj.join(".protoagent/triggers.toml"),
        "[[trigger]]\nid = \"w\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"p\"\n",
    )
    .unwrap();
    assert!(t.run(&proj, &["init"]).status.success());
    assert!(t.run(&proj, &["triggers", "trust"]).status.success());
    assert!(t.run(&proj, &["pipelines", "trust", "p"]).status.success());
    let out = t.run(&wt, &["queue", "ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        !text(&out.stderr).contains("preflight: intake is blocked"),
        "{}",
        text(&out.stderr)
    );

    // Explicit --workdir overrides auto-resolution and uses the linked worktree.
    let wt_pack = wt.join(".protoagent/changes/epic-wt");
    std::fs::create_dir_all(&wt_pack).unwrap();
    std::fs::write(wt_pack.join("wave-1.md"), "feat: from wt\n").unwrap();
    let out = t.run(
        &wt,
        &["--workdir", wt.to_str().unwrap(), "queue", "add", "epic-wt"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(wt_pack.join("queue.json").is_file());
    assert!(!proj.join(".protoagent/changes/epic-wt/queue.json").exists());
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn queue_add_and_ls_print_preflight_blockers_without_daemon() {
    let t = Cleanup::new("queue-preflight");
    let proj = t.proj();
    let pack = proj.join(".protoagent/changes/epic");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("wave-1.md"), "feat: one\n").unwrap();

    // Missing triggers.toml and not in recent.json.
    let out = t.run(&proj, &["queue", "add", "epic"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("triggers.toml is missing"), "{err}");
    assert!(err.contains("protoagent init"), "{err}");

    // Untrusted triggers.toml, untrusted pipeline, PAUSE, halted, not in recent.json.
    std::fs::create_dir_all(proj.join(".protoagent/pipelines")).unwrap();
    std::fs::write(
        proj.join(".protoagent/pipelines/p.toml"),
        "name = \"p\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        proj.join(".protoagent/triggers.toml"),
        "[[trigger]]\nid = \"waves\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"p\"\n",
    )
    .unwrap();
    std::fs::write(proj.join(".protoagent/PAUSE"), "").unwrap();
    std::fs::create_dir_all(t.home()).unwrap();
    std::fs::write(t.home().join("halted"), "").unwrap();

    let out = t.run(&proj, &["queue", "ls", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    // Stdout remains valid JSON even when preflight blockers print to stderr.
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON stdout");
    assert_eq!(parsed[0]["slug"], "epic");
    let err = text(&out.stderr);
    for needle in [
        "protoagent triggers trust",
        "protoagent pipelines trust p",
        "rm .protoagent/PAUSE",
        "protoagent halt off",
        "protoagent init",
    ] {
        assert!(err.contains(needle), "missing `{needle}` in stderr:\n{err}");
    }

    // Clear every blocker and confirm stderr has no preflight blockers.
    assert!(t.run(&proj, &["init"]).status.success());
    assert!(t.run(&proj, &["triggers", "trust"]).status.success());
    assert!(t.run(&proj, &["pipelines", "trust", "p"]).status.success());
    std::fs::remove_file(proj.join(".protoagent/PAUSE")).unwrap();
    std::fs::remove_file(t.home().join("halted")).unwrap();

    let out = t.run(&proj, &["queue", "ls", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        !text(&out.stderr).contains("preflight: intake is blocked"),
        "{}",
        text(&out.stderr)
    );
    assert!(!t.home().join("daemon.sock").exists());
}

#[test]
fn node_ls_on_an_empty_home() {
    let t = Cleanup::new("nodels");
    let out = t.run(&t.proj(), &["node", "ls"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let cols: Vec<&str> = stdout.split_whitespace().collect();
    assert_eq!(cols, ["ID", "HOST", "SOCKET"], "{stdout}");
    assert_eq!(stdout.lines().count(), 1);
}

#[test]
fn run_of_a_missing_pipeline_names_its_file() {
    let mut t = Cleanup::new("run");
    t.init_project();
    t.start_daemon();
    let out = t.run(&t.proj(), &["run", "x", "y"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.starts_with("error: ") && err.contains(".protoagent/pipelines/x.toml"),
        "{err}"
    );
}

/// `run replay` takes a step id, passes the feedback on, and names what is wrong otherwise.
#[test]
fn run_replay_runs_a_finished_run_again_from_a_step() {
    let mut t = Cleanup::new("replay");
    t.init_project();
    let dir = t.proj().join(".protoagent/pipelines");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("two.toml"),
        "name = \"two\"\n[[step]]\nid = \"a\"\nrun = \"echo a >> log\"\n\
         [[step]]\nid = \"b\"\nrun = \"echo b >> log\"\n",
    )
    .unwrap();
    t.start_daemon();
    let fails = |args: &[&str]| {
        let out = t.run(&t.proj(), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        text(&out.stderr)
    };
    for args in [&["run", "replay"][..], &["run", "replay", "r1"]] {
        let err = fails(args);
        assert!(
            err.contains("usage: protoagent run replay <run> <step> [feedback]"),
            "{err}"
        );
    }
    let err = fails(&["run", "replay", "nope", "a"]);
    assert!(err.contains("no run `nope`"), "{err}");
    let err = fails(&["run", "skip", "r1", "why", "extra"]);
    assert!(err.contains("too many arguments"), "{err}");

    let out = t.run(&t.proj(), &["run", "two", "task", "--trust"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let started: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = started["id"].as_str().unwrap().to_string();
    let wait_done = |log: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let out = t.run(&t.proj(), &["runs"]);
            let runs: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            let now = std::fs::read_to_string(t.proj().join("log")).unwrap_or_default();
            if runs[0]["state"] == "done" && now == log {
                return runs[0].clone();
            }
            assert!(Instant::now() < deadline, "{now:?} {runs}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait_done("a\nb\n");
    let err = fails(&["run", "replay", &id, "c"]);
    assert!(err.contains("no step `c`; its steps: a, b"), "{err}");
    let out = t.run(&t.proj(), &["run", "replay", &id, "b", "look at x"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let run = wait_done("a\nb\nb\n");
    let replayed = (run["history"].as_array().unwrap().iter())
        .find(|h| h["event"] == "replayed")
        .expect("the replay is in History");
    assert_eq!(
        (&replayed["step"], &replayed["detail"]),
        (&"b".into(), &"look at x".into())
    );
}

/// `handoff` waits up to 5 s for a daemon ack and exits non-zero with an error on failure.
#[test]
fn handoff_waits_for_ack_and_exits_nonzero_on_failure() {
    let mut t = Cleanup::new("handoff");
    let handoff = |t: &Cleanup, session: Option<&str>| {
        let mut cmd = hermetic(env!("CARGO_BIN_EXE_protoagent"));
        cmd.args(["handoff", "--blocked", "why"])
            .current_dir(t.proj())
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .stdin(Stdio::null());
        if let Some(s) = session {
            cmd.env("PROTOAGENT_SESSION", s);
        }
        let t0 = Instant::now();
        let out = cmd.output().unwrap();
        (out.status.code(), t0.elapsed(), text(&out.stderr))
    };

    // daemon down: fails non-zero quickly and does not start a daemon
    let (code, took, err) = handoff(&t, Some("s1"));
    assert_ne!(code, Some(0), "expected non-zero when daemon is down");
    assert!(!err.is_empty(), "expected error message on stderr");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert!(!t.home().join("daemon.sock").exists());

    // not a protoagent session: exits non-zero with an explanation
    let (code, _, err) = handoff(&t, None);
    assert_ne!(code, Some(0));
    assert!(err.contains("PROTOAGENT_SESSION"), "{err}");

    // stuck daemon socket: accepts connection and never replies -> times out at ~5 s
    std::fs::create_dir_all(t.home()).unwrap();
    let sock = t.home().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        std::thread::sleep(Duration::from_secs(7));
        drop(stream);
    });
    let (code, took, err) = handoff(&t, Some("s1"));
    assert_ne!(code, Some(0), "expected non-zero on timeout");
    assert!(
        took >= Duration::from_millis(4500) && took < Duration::from_secs(8),
        "unexpected timeout elapsed: {took:?}"
    );
    assert!(err.contains("timed out"), "{err}");
    let _ = std::fs::remove_file(&sock);
    let _ = server.join();

    // real daemon up, unknown session: exits non-zero with daemon's error
    t.start_daemon();
    let (code, _, err) = handoff(&t, Some("s1"));
    assert_ne!(code, Some(0));
    assert!(err.contains("session \"s1\" not found"), "{err}");
}

/// An accepted `handoff` says so: an agent took silence for a lost verdict and sent it twice.
#[test]
fn handoff_prints_what_the_daemon_received() {
    let t = Cleanup::new("handoff-ack");
    std::fs::create_dir_all(t.proj()).unwrap();
    std::fs::create_dir_all(t.home()).unwrap();
    let sock = t.home().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut r = std::io::BufReader::new(stream.try_clone().unwrap());
            let _hello: protoagent_protocol::Hello =
                protoagent_protocol::read_json(&mut r).unwrap();
            protoagent_protocol::write_json(
                &mut stream,
                &protoagent_protocol::HelloAck {
                    proto: protoagent_protocol::PROTO_VERSION,
                    server: "protoagentd/test".into(),
                    caps: Some(vec![protoagent_protocol::cap::HANDOFF_VERDICT.into()]),
                },
            )
            .unwrap();
            let req: serde_json::Value = protoagent_protocol::read_json(&mut r).unwrap();
            protoagent_protocol::write_json(
                &mut stream,
                &serde_json::json!({ "id": req["id"], "ok": true }),
            )
            .unwrap();
        }
    });
    let run = |args: &[&str]| {
        let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .arg("handoff")
            .args(args)
            .current_dir(t.proj())
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env("PROTOAGENT_SESSION", "s1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    let out = run(&[]);
    assert!(out.contains("received by the daemon (done)"), "{out}");
    let out = run(&["--verdict", "reject", "--finding", "a", "--finding", "b"]);
    assert!(out.contains("(verdict reject, findings: 2)"), "{out}");
    server.join().unwrap();
}

#[test]
fn handoff_verdict_validation_and_old_daemon_cap_check() {
    let t = Cleanup::new("handoff-verdict");
    let rd = t.proj().join(".protoagent/runs/r1");
    std::fs::create_dir_all(&rd).unwrap();
    let run_cli = |args: &[&str]| {
        let mut cmd = hermetic(env!("CARGO_BIN_EXE_protoagent"));
        cmd.args(args)
            .current_dir(t.proj())
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env("PROTOAGENT_SESSION", "s1")
            .env("PROTOAGENT_RUN_DIR", &rd)
            .stdin(Stdio::null());
        let out = cmd.output().unwrap();
        (out.status.code(), text(&out.stderr))
    };

    // Invalid verdict string
    let (code, err) = run_cli(&["handoff", "--verdict", "maybe"]);
    assert_ne!(code, Some(0));
    assert!(err.contains("invalid verdict"), "{err}");

    // Empty reject without findings
    let (code, err) = run_cli(&["handoff", "--verdict", "reject"]);
    assert_ne!(code, Some(0));
    assert!(err.contains("at least one finding"), "{err}");

    // Unknown schema field in findings file
    let bad_file = rd.join("bad.json");
    std::fs::write(&bad_file, r#"{"verdict":"ok","unexpected":1}"#).unwrap();
    let (code, err) = run_cli(&["handoff", "--findings-file", bad_file.to_str().unwrap()]);
    assert_ne!(code, Some(0));
    assert!(err.contains("invalid findings file schema"), "{err}");

    // Findings file outside run_dir
    let outside = t.root.join("outside.json");
    std::fs::write(&outside, r#"{"verdict":"ok","findings":[]}"#).unwrap();
    let (code, err) = run_cli(&["handoff", "--findings-file", outside.to_str().unwrap()]);
    assert_ne!(code, Some(0));
    assert!(err.contains("outside run_dir"), "{err}");

    // Old daemon lacking `handoff_verdict` cap -> CLI refuses to send verdict.
    std::fs::create_dir_all(t.home()).unwrap();
    let sock = t.home().join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut r = std::io::BufReader::new(stream.try_clone().unwrap());
        let _hello: protoagent_protocol::Hello = protoagent_protocol::read_json(&mut r).unwrap();
        protoagent_protocol::write_json(
            &mut stream,
            &protoagent_protocol::HelloAck {
                proto: protoagent_protocol::PROTO_VERSION,
                server: "protoagentd/old".into(),
                caps: Some(vec![protoagent_protocol::cap::PIPELINES.into()]),
            },
        )
        .unwrap();
    });
    let valid_file = rd.join("findings.json");
    std::fs::write(
        &valid_file,
        r#"{"verdict":"reject","findings":["real issue"]}"#,
    )
    .unwrap();
    let (code, err) = run_cli(&["handoff", "--findings-file", valid_file.to_str().unwrap()]);
    assert_ne!(code, Some(0));
    assert!(err.contains("does not support handoff verdicts"), "{err}");
    let _ = std::fs::remove_file(&sock);
    let _ = server.join();
}

#[test]
fn log_streams_live_output_after_tail_end_until_status() {
    use std::io::{BufRead, BufReader};

    let mut t = Cleanup::new("log-stream");
    t.init_project();
    let gate = t.root.join("release.gate");
    let agents = t.proj().join(".protoagent").join("agents.d");
    std::fs::write(
        agents.join("gated.toml"),
        format!(
            "name = \"gated\"\n\
             launch = \"printf 'before-tail\\\\n'; while [ ! -f '{}' ]; do sleep 0.05; done; printf 'after-tail\\\\n'\"\n\n\
             [detect]\nkind = \"none\"\n",
            gate.display()
        ),
    )
    .unwrap();
    t.start_daemon();

    let out = t.run(
        &t.proj(),
        &["new", "-a", "gated", "-n", "logtest", "--no-attach"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));

    let ls = t.run(&t.proj(), &["ls", "--json"]);
    assert!(ls.status.success(), "{}", text(&ls.stderr));
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&ls.stdout).unwrap();
    let id = rows
        .iter()
        .find(|r| r["name"] == "logtest")
        .and_then(|r| r["id"].as_str())
        .expect("logtest assignment id");
    let log_file = t.home().join("logs").join(format!("{id}.log"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&log_file)
        .unwrap_or_default()
        .contains("before-tail")
    {
        assert!(Instant::now() < deadline, "before-tail never logged");
        std::thread::sleep(Duration::from_millis(25));
    }

    let mut child = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .args(["log", "logtest"])
        .current_dir(t.proj())
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        let mut buf = BufReader::new(stdout);
        let mut line = String::new();
        while buf.read_line(&mut line).unwrap_or(0) > 0 {
            let _ = tx.send(std::mem::take(&mut line));
        }
    });

    let mut collected = String::new();
    let mut saw_before = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !saw_before {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "protoagent log did not print before-tail");
        let line = rx.recv_timeout(rem).expect("before-tail line");
        collected.push_str(&line);
        if line.contains("before-tail") {
            saw_before = true;
        }
    }
    // Give `protoagent log` a brief moment after TailEnd to prove it does not exit early.
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        child.try_wait().unwrap().is_none(),
        "protoagent log exited early on TailEnd"
    );

    std::fs::write(&gate, b"go").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(100)) {
            collected.push_str(&line);
        }
        if child.try_wait().unwrap().is_some() {
            break;
        }
    }
    let status = child
        .try_wait()
        .unwrap()
        .expect("protoagent log did not exit after session ended");
    reader.join().unwrap();
    while let Ok(line) = rx.try_recv() {
        collected.push_str(&line);
    }
    assert!(status.success(), "log exit status: {status}");
    assert!(collected.contains("before-tail"), "{collected:?}");
    assert!(collected.contains("after-tail"), "{collected:?}");
}

#[test]
fn hook_command_is_fail_safe_and_routes_stdin_and_legacy_notify() {
    use std::io::Write;

    let mut t = Cleanup::new("hook-failsafe");
    t.init_project();

    // 1. Missing PROTOAGENT_SESSION exits 0 cleanly without needing a daemon.
    let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .arg("hook")
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "missing session: {:?}", out.status);

    // 2. Unreachable daemon socket with PROTOAGENT_SESSION set still exits 0.
    let mut child = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .arg("hook")
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .env("PROTOAGENT_SESSION", "absent")
        .env("PROTOAGENT_CTL", t.root.join("missing.sock"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"AfterAgent","prompt_response":"Done."}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "dead socket: {:?}", out.status);

    // 3. Real daemon: oversized (> 1 MiB) and invalid UTF-8 stdin exit 0 cleanly.
    t.start_daemon();
    let out = t.run(&t.proj(), &["new", "-a", "fake", "-n", "hk", "--no-attach"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let launch_stdout = text(&out.stdout);
    let sess_id = launch_stdout
        .split('(')
        .nth(1)
        .and_then(|s| s.split(')').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("missing session id in {launch_stdout:?}"));

    for payload in [vec![b'a'; 1024 * 1024 + 16], vec![0xff, 0xfe, b'{', b'}']] {
        let mut child = hermetic(env!("CARGO_BIN_EXE_protoagent"))
            .arg("hook")
            .env("PROTOAGENT_HOME", t.home())
            .env("HOME", &t.root)
            .env("PROTOAGENT_SESSION", sess_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(&payload);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "edge payload: {:?}", out.status);
    }

    // 4. Real daemon: piped Gemini AfterAgent stdin and Codex legacy notify arg both update state.
    let mut child = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .arg("hook")
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .env("PROTOAGENT_SESSION", sess_id)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"hook_event_name":"AfterAgent","session_id":"gem-cli-1","prompt_response":"Done."}"#,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "gemini hook: {:?}", out.status);

    let id_out = t.run(&t.proj(), &["id", "hk"]);
    assert!(id_out.status.success(), "{}", text(&id_out.stderr));
    assert_eq!(text(&id_out.stdout).trim(), "gem-cli-1");

    let out = hermetic(env!("CARGO_BIN_EXE_protoagent"))
        .args([
            "hook",
            r#"{"type":"agent-turn-complete","thread-id":"codex-cli-2","last-assistant-message":"Finished."}"#,
        ])
        .env("PROTOAGENT_HOME", t.home())
        .env("HOME", &t.root)
        .env("PROTOAGENT_SESSION", sess_id)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "codex notify: {:?}", out.status);

    let id_out = t.run(&t.proj(), &["id", "hk"]);
    assert!(id_out.status.success(), "{}", text(&id_out.stderr));
    assert_eq!(text(&id_out.stdout).trim(), "codex-cli-2");
}

#[test]
fn hooks_list_and_config_subcommands() {
    let t = Cleanup::new("hooks-cli");

    let out = t.run(&t.proj(), &["hooks", "list"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let table = text(&out.stdout);
    for agent in [
        "claude", "codex", "gemini", "qwen", "kimi", "cursor", "vibe",
    ] {
        assert!(table.contains(agent), "missing {agent} in {table}");
    }
    assert!(table.contains("cline"), "expected skipped cline note");

    let out = t.run(&t.proj(), &["hooks", "list", "--json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let json: serde_json::Value = serde_json::from_str(&text(&out.stdout)).expect("valid JSON");
    assert_eq!(json["adapters"].as_array().map(Vec::len), Some(7));
    assert_eq!(json["skipped"][0]["agent"], "cline");

    let gem = t.run(&t.proj(), &["hooks", "config", "gemini"]);
    assert!(gem.status.success(), "{}", text(&gem.stderr));
    let gem_json: serde_json::Value = serde_json::from_str(&text(&gem.stdout)).expect("json");
    assert!(gem_json["hooks"].get("BeforeAgent").is_some());
    assert!(gem_json["hooks"].get("AfterModel").is_none());

    let kimi = t.run(&t.proj(), &["hooks", "config", "kimi"]);
    assert!(kimi.status.success(), "{}", text(&kimi.stderr));
    assert!(text(&kimi.stdout).contains("[[hooks]]"));

    let codex = t.run(&t.proj(), &["hooks", "config", "codex"]);
    assert!(codex.status.success(), "{}", text(&codex.stderr));
    assert!(text(&codex.stdout).contains("onFailure = \"continue\""));

    let cline = t.run(&t.proj(), &["hooks", "config", "cline"]);
    assert!(!cline.status.success(), "cline config must fail");
    assert!(
        text(&cline.stderr).contains("CLINE_HOOKS_DIR"),
        "{}",
        text(&cline.stderr)
    );
}

#[test]
fn resolve_daemon_bin_skips_when_requested_and_dedups_nextest_run() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = std::env::temp_dir().join(format!("pa-cli-daemon-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cli = dir.join("protoagent");
    let daemon = dir.join("protoagentd");

    // skip_build = true returns protoagentd without invoking the builder.
    std::fs::write(&daemon, b"bin").unwrap();
    let builds = AtomicUsize::new(0);
    let got = resolve_daemon_bin(
        &cli,
        true,
        Some(std::ffi::OsStr::new("ignored-run")),
        &dir,
        || {
            builds.fetch_add(1, Ordering::SeqCst);
        },
    );
    assert_eq!(got, daemon);
    assert_eq!(builds.load(Ordering::SeqCst), 0);

    // Two concurrent callers sharing a NEXTEST_RUN_ID build exactly once under File::lock().
    std::fs::remove_file(&daemon).unwrap();
    let builds = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let cli = cli.clone();
        let dir = dir.clone();
        let daemon = daemon.clone();
        let builds = Arc::clone(&builds);
        handles.push(std::thread::spawn(move || {
            resolve_daemon_bin(
                &cli,
                false,
                Some(std::ffi::OsStr::new("run-dedup/test")),
                &dir,
                || {
                    builds.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(50));
                    std::fs::write(&daemon, b"built").unwrap();
                },
            )
        }));
    }
    for h in handles {
        assert_eq!(h.join().unwrap(), daemon);
    }
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    assert!(dir.join("pa-cli-daemon-built-run-dedup_test").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}
