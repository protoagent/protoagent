//! The pipeline engine (T6) through the real `protoagentd` on a temp socket: run steps on the
//! `sh` profile, a fake agent step (`sleep`), a gate, trust, and recovery after `kill -9`.

mod common;

use common::{spawn_daemon, wait_for};
use protoagent_protocol::client::Connection;
use protoagent_protocol::{DaemonError, RunVerb, ERR_UNTRUSTED};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

/// No daemon and no step session outlives the test.
struct Daemon(Option<Child>);

impl Daemon {
    fn kill9(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            // SIGTERM: the daemon stops its sessions before it exits
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(c.id() as i32),
                nix::sys::signal::SIGTERM,
            );
            let _ = c.wait();
        }
    }
}

struct Setup {
    home: PathBuf,
    sock: PathBuf,
    proj: PathBuf,
    wd: String,
}

fn setup(prefix: &str, pipeline: &str, toml: &str) -> Setup {
    let home = std::fs::canonicalize(common::temp_home(prefix)).unwrap();
    let proj = home.join("proj");
    let pa = proj.join(".protoagent");
    for d in ["agents.d", "pipelines", "steps"] {
        std::fs::create_dir_all(pa.join(d)).unwrap();
    }
    std::fs::write(
        pa.join("agents.d/fake.toml"),
        "name = \"fake\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    std::fs::write(pa.join(format!("pipelines/{pipeline}.toml")), toml).unwrap();
    let sock = protoagent_core::paths::daemon_sock(&home);
    let wd = proj.to_string_lossy().to_string();
    Setup {
        home,
        sock,
        proj,
        wd,
    }
}

fn start(s: &Setup) -> Daemon {
    let d = Daemon(Some(spawn_daemon(&s.home)));
    wait_for("daemon up", T, || Connection::available_at(&s.sock));
    d
}

fn conn(s: &Setup) -> Connection {
    Connection::connect_to(&s.sock).unwrap()
}

fn ctl_conn(s: &Setup, session: &str) -> Connection {
    let sock = s.home.join("ctl").join(format!("{session}.sock"));
    wait_for("ctl.sock up", T, || Connection::available_at(&sock));
    Connection::connect_to(&sock).unwrap()
}

fn run(s: &Setup, id: &str) -> Value {
    let runs = conn(s).runs(&s.wd).unwrap();
    runs.as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .cloned()
        .unwrap_or(Value::Null)
}

fn wait_run(s: &Setup, id: &str, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + T;
    loop {
        let cur = run(s, id);
        if ok(&cur) {
            return cur;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out: {what}; last run state: {cur}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn step_state(r: &Value, i: usize) -> &str {
    r["steps"][i]["state"].as_str().unwrap_or("")
}

fn session_running(s: &Setup, name: &str) -> bool {
    conn(s)
        .list()
        .unwrap()
        .iter()
        .any(|x| x.name == name && x.status == protoagent_protocol::Status::Running)
}

const FLOW: &str = r#"
name = "flow"

[[step]]
id = "plan"
agent = "fake"

[[step]]
id = "fix"
run = "echo x >> count"

[[step]]
id = "check"
run = "echo check-says-$(($(wc -l < count))); test $(wc -l < count) -ge 2"
on_fail = "fix"

[[step]]
id = "ok"
gate = "Ship it?"

[[step]]
id = "final"
run = "sh .protoagent/steps/final.sh"
"#;

/// untrusted → error listing the commands → trust → agent handoff (twice), a run step that
/// fails once and loops back, a gate rejected, retried and approved → done. A second run is
/// trusted without asking, blocked, aborted and deleted.
#[test]
fn pipeline_flow() {
    let s = setup("pa-pipe-flow", "flow", FLOW);
    std::fs::write(
        s.proj.join(".protoagent/steps/final.sh"),
        "touch final.done\n",
    )
    .unwrap();
    let _d = start(&s);

    let list = conn(&s).pipelines(&s.wd).unwrap();
    assert_eq!(list[0]["name"], "flow", "{list}");
    assert_eq!(list[0]["pipeline"]["step"].as_array().unwrap().len(), 5);

    let e = conn(&s)
        .run_start(&s.wd, "flow", "do it", false, false)
        .unwrap_err();
    let d = e.downcast_ref::<DaemonError>().expect("a daemon answer");
    assert_eq!(d.code.as_deref(), Some(ERR_UNTRUSTED), "{e:#}");
    for want in [
        "fix: echo x >> count",
        "final: sh .protoagent/steps/final.sh",
        "script .protoagent/steps/final.sh",
    ] {
        assert!(d.message.contains(want), "{want:?} in {}", d.message);
    }
    assert!(conn(&s).runs(&s.wd).unwrap().as_array().unwrap().is_empty());

    let r = conn(&s)
        .run_start(&s.wd, "flow", "do it", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let dir = s.proj.join(".protoagent/runs").join(&id);
    assert_eq!(
        std::fs::read_to_string(dir.join("task.md")).unwrap(),
        "do it"
    );

    let r = wait_run(&s, &id, "plan running", |r| step_state(r, 0) == "running");
    let plan = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    assert!(session_running(&s, &plan));
    let runs_json = std::fs::read_to_string(s.home.join("runs.json")).unwrap();
    assert!(runs_json.contains(&id), "{runs_json}");
    ctl_conn(&s, &plan).handoff(&plan, None).unwrap();
    ctl_conn(&s, &plan).handoff(&plan, None).unwrap();

    // fix → check fails (one line) → back to fix → check passes → gate
    let r = wait_run(&s, &id, "gate", |r| step_state(r, 3) == "gate");
    assert_eq!(
        std::fs::read_to_string(s.proj.join("count")).unwrap(),
        "x\nx\n"
    );
    assert_eq!(r["steps"][1]["attempt"], 1);
    let feedback = std::fs::read_to_string(dir.join("feedback-fix-1.md")).unwrap();
    assert!(feedback.contains("exit code 1"), "{feedback}");
    // the output of the failed step, not only its exit code
    assert!(feedback.contains("check-says-1"), "{feedback}");
    let started = |r: &Value, step: &str| {
        r["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["step"] == step && h["event"] == "started")
            .count()
    };
    assert_eq!(started(&r, "plan"), 1, "one handoff counts once");
    assert_eq!(started(&r, "fix"), 2);

    conn(&s)
        .run_action(&s.wd, &id, RunVerb::Reject, "not yet")
        .unwrap();
    wait_run(&s, &id, "paused", |r| r["state"] == "paused");
    conn(&s).run_action(&s.wd, &id, RunVerb::Retry, "").unwrap();
    wait_run(&s, &id, "gate again", |r| {
        r["state"] == "running" && step_state(r, 3) == "gate"
    });
    conn(&s)
        .run_action(&s.wd, &id, RunVerb::Approve, "")
        .unwrap();
    let r = wait_run(&s, &id, "done", |r| r["state"] == "done");
    assert!(s.proj.join("final.done").exists(), "{r}");
    wait_for("runs.json drops the run", T, || {
        !std::fs::read_to_string(s.home.join("runs.json"))
            .unwrap()
            .contains(&id)
    });

    // trusted now; blocked → paused, abort, delete
    let r2 = conn(&s)
        .run_start(&s.wd, "flow", "again", false, false)
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();
    let r2 = wait_run(&s, &id2, "plan running", |r| step_state(r, 0) == "running");
    let plan2 = r2["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &plan2)
        .handoff(&plan2, Some("no access".into()))
        .unwrap();
    let r2 = wait_run(&s, &id2, "paused", |r| r["state"] == "paused");
    assert_eq!(step_state(&r2, 0), "failed");
    conn(&s)
        .run_action(&s.wd, &id2, RunVerb::Abort, "")
        .unwrap();
    wait_run(&s, &id2, "aborted", |r| r["state"] == "aborted");
    conn(&s).run_delete(&s.wd, &id2).unwrap();
    assert!(!s.proj.join(".protoagent/runs").join(&id2).exists());
    assert!(
        !session_running(&s, &plan2),
        "delete stops the step session"
    );
    assert!(conn(&s).list().unwrap().iter().all(|x| x.name != plan2));

    // a session that is not a step
    assert!(conn(&s).handoff("nope", None).is_err());
}

/// `kill -9` of the daemon while a run step works: the restarted daemon reopens the step from
/// `runs.json` and the run finishes.
#[test]
fn run_survives_daemon_kill9() {
    let toml = r#"
name = "slow"

[[step]]
id = "a"
run = "sleep 2; echo a >> log"

[[step]]
id = "b"
run = "echo b >> log"
"#;
    let s = setup("pa-pipe-kill9", "slow", toml);
    let mut d = start(&s);
    let r = conn(&s).run_start(&s.wd, "slow", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    wait_run(&s, &id, "a running", |r| step_state(r, 0) == "running");
    d.kill9();

    let _d = start(&s);
    let r = wait_run(&s, &id, "done after restart", |r| r["state"] == "done");
    let log = std::fs::read_to_string(s.proj.join("log")).unwrap();
    assert!(log.ends_with("a\nb\n"), "{log}");
    assert_eq!(step_state(&r, 1), "done");
    // the engine writes runs.json after run.json and the transition's actions
    wait_for("runs.json drops the run", T, || {
        !std::fs::read_to_string(s.home.join("runs.json"))
            .unwrap()
            .contains(&id)
    });
}

// ---- T10 (#178): end to end, timeouts, worktree, queue, kill -9 at every stage ----

/// plan (fake agent) → gate → code (fake agent that writes FIXED on any input line) →
/// test (fails until FIXED exists, loops back to code).
const E2E: &str = r#"
name = "e2e"

[[step]]
id = "plan"
agent = "fake"

[[step]]
id = "review"
gate = "Go?"

[[step]]
id = "code"
agent = "coder"

[[step]]
id = "test"
run = "test -f FIXED"
on_fail = "code"
"#;

fn e2e_setup(prefix: &str) -> Setup {
    let s = setup(prefix, "e2e", E2E);
    std::fs::write(
        s.proj.join(".protoagent/agents.d/coder.toml"),
        "name = \"coder\"\nlaunch = \"while read l; do touch FIXED; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    s
}

fn run_json(s: &Setup, id: &str) -> PathBuf {
    s.proj.join(".protoagent/runs").join(id).join("run.json")
}

/// `kill -9` the daemon, check run.json is whole (never half-written), start a new daemon.
fn crash(s: &Setup, d: &mut Daemon, id: &str) {
    d.kill9();
    let raw = std::fs::read(run_json(s, id)).unwrap();
    serde_json::from_slice::<protoagent_core::pipeline::Run>(&raw)
        .unwrap_or_else(|e| panic!("run.json after kill -9: {e}"));
    *d = start(s);
}

/// Step assignments of run `id` named `name` (as `spec()` names them), as
/// `(assignments, running sessions)`.
fn sessions_named(s: &Setup, id: &str, name: &str) -> (usize, usize) {
    let store = protoagent_core::store::Store::open_in(&s.home, &s.wd).unwrap();
    let mine: Vec<_> = store
        .list()
        .unwrap()
        .into_iter()
        .filter(|a| a.run == id && a.name == name)
        .collect();
    let list = conn(s).list().unwrap();
    let running = mine
        .iter()
        .filter(|a| {
            list.iter()
                .any(|x| x.name == a.id && x.status == protoagent_protocol::Status::Running)
        })
        .count();
    (mine.len(), running)
}

fn started(r: &Value, step: &str) -> usize {
    r["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["step"] == step && h["event"] == "started")
        .count()
}

/// Drives the E2E pipeline to `done`, crashing the daemon at each stage named in `kill_at`:
/// `plan` (agent step running), `gate`, `handoff` (right after the code handoff, before the
/// test step), `input` (feedback pending for the code step).
fn e2e_flow(s: &Setup, d: &mut Daemon, kill_at: &[&str]) {
    let kill = |d: &mut Daemon, stage: &str, id: &str| {
        if kill_at.contains(&stage) {
            crash(s, d, id);
        }
    };
    let r = conn(s)
        .run_start(&s.wd, "e2e", "task", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();

    wait_run(s, &id, "plan running", |r| step_state(r, 0) == "running");
    kill(d, "plan", &id);
    let r = wait_run(s, &id, "plan running", |r| step_state(r, 0) == "running");
    let plan = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    wait_for("plan session up", T, || session_running(s, &plan));
    ctl_conn(s, &plan).handoff(&plan, None).unwrap();

    wait_run(s, &id, "gate", |r| step_state(r, 1) == "gate");
    kill(d, "gate", &id);
    conn(s)
        .run_action(&s.wd, &id, RunVerb::Approve, "")
        .unwrap();

    let r = wait_run(s, &id, "code running", |r| step_state(r, 2) == "running");
    let code = r["steps"][2]["assignment"].as_str().unwrap().to_string();
    wait_for("code session up", T, || session_running(s, &code));
    ctl_conn(s, &code).handoff(&code, None).unwrap();
    kill(d, "handoff", &id);

    // test fails (no FIXED) → feedback → back to code with the text pending
    wait_run(s, &id, "back to code", |r| {
        r["steps"][2]["attempt"] == 1 && step_state(r, 2) == "running"
    });
    kill(d, "input", &id);
    wait_run(s, &id, "code running", |r| step_state(r, 2) == "running");
    // what a Claude Stop hook reports: the session is idle, so the engine types the feedback
    wait_for("feedback typed into code", T, || {
        let _ = conn(s).call(&protoagent_protocol::Request::Notify {
            name: code.clone(),
            kind: protoagent_protocol::NotifyKind::Stop,
            message: String::new(),
            worker: false,
        });
        std::thread::sleep(Duration::from_millis(200));
        s.proj.join("FIXED").exists()
    });
    assert!(s
        .proj
        .join(format!(".protoagent/runs/{id}/feedback-code-1.md"))
        .exists());
    ctl_conn(s, &code).handoff(&code, None).unwrap();

    let r = wait_run(s, &id, "done", |r| r["state"] == "done");
    assert_eq!(started(&r, "plan"), 1, "{r}");
    assert_eq!(started(&r, "code"), 2, "{r}");
    assert_eq!(started(&r, "test"), 2, "{r}");
    for step in ["plan", "code", "test"] {
        let (total, running) = sessions_named(s, &id, &format!("e2e·{}: {step}", &id[..4]));
        assert_eq!(total, 1, "one session for step {step}");
        assert!(running <= 1, "{step}: {running} running");
    }
    wait_for("runs.json drops the run", T, || {
        !std::fs::read_to_string(s.home.join("runs.json"))
            .unwrap()
            .contains(&id)
    });
}

/// T10: the whole scenario with no crash.
#[test]
fn pipeline_e2e() {
    let s = e2e_setup("pa-pipe-e2e");
    let mut d = start(&s);
    e2e_flow(&s, &mut d, &[]);
}

/// T10: `kill -9` of the daemon with an agent step running, at a gate, between a handoff and
/// the next step, and with feedback pending: the run still ends `done`, each step has one
/// session and starts no more often than without crashes.
#[test]
#[ignore]
fn inv_pipeline_kill9_every_stage() {
    let s = e2e_setup("pa-pipe-k9all");
    let mut d = start(&s);
    e2e_flow(&s, &mut d, &["plan", "gate", "handoff", "input"]);
}

/// `kill -9` while a step is `Starting` (assignment made, session not opened yet): the
/// restarted daemon opens that same assignment, no second one.
#[test]
#[ignore]
fn inv_pipeline_kill9_starting() {
    let s = setup("pa-pipe-k9st", "flow", FLOW);
    let mut d = start(&s);
    let r = conn(&s).run_start(&s.wd, "flow", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "plan running", |r| step_state(r, 0) == "running");
    let plan = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    d.kill9();
    // what disk holds if the daemon died between writing Starting and opening the session
    let path = run_json(&s, &id);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["steps"][0]["state"] = "starting".into();
    v["steps"][0].as_object_mut().unwrap().remove("since");
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    let _d = start(&s);
    let r = wait_run(&s, &id, "plan running again", |r| {
        step_state(r, 0) == "running"
    });
    assert_eq!(r["steps"][0]["assignment"], plan.as_str());
    wait_for("plan session up", T, || session_running(&s, &plan));
    let prefix = format!("flow·{}: plan", &id[..4]);
    assert_eq!(sessions_named(&s, &id, &prefix), (1, 1));
    assert_eq!(started(&r, "plan"), 1, "{r}");
}

/// `kill -9` at varied moments of a run of quick steps: run.json is always whole, the run
/// ends `done`, and no step gets a second session.
#[test]
#[ignore]
fn inv_pipeline_kill9_between_writes() {
    let mut toml = String::from("name = \"quick\"\n");
    for i in 0..12 {
        toml += &format!("\n[[step]]\nid = \"s{i}\"\nrun = \"echo {i} >> log\"\n");
    }
    let s = setup("pa-pipe-k9w", "quick", &toml);
    let mut d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "quick", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let mut delay = 37u64;
    for _ in 0..8 {
        if run(&s, &id)["state"] == "done" {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay));
        delay = (delay * 7 + 13) % 300;
        crash(&s, &mut d, &id);
    }
    let r = wait_run(&s, &id, "done", |r| r["state"] == "done");
    for i in 0..12 {
        let prefix = format!("quick·{}: s{i}", &id[..4]);
        assert_eq!(
            sessions_named(&s, &id, &prefix).0,
            1,
            "sessions of s{i}: {r}"
        );
    }
    let log = std::fs::read_to_string(s.proj.join("log")).unwrap();
    assert!(log.ends_with("11\n"), "{log}");
}

/// A step over its `timeout` is stopped and fails; the run pauses.
#[test]
fn step_timeout() {
    let toml = "name = \"slow\"\n\n[[step]]\nid = \"a\"\nrun = \"sleep 100\"\ntimeout = \"2s\"\n";
    let s = setup("pa-pipe-tmo", "slow", toml);
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "slow", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "paused", |r| r["state"] == "paused");
    assert_eq!(step_state(&r, 0), "failed");
    let reason = r["steps"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("timeout"), "{reason}");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    wait_for("step stopped", T, || !session_running(&s, &a));
}

/// `pipeline.worktree = true`: one worktree and branch per run; steps work inside it.
#[test]
fn pipeline_worktree() {
    let toml = "name = \"wt\"\nworktree = true\n\n[[step]]\nid = \"a\"\nrun = \"touch a.out\"\n\n[[step]]\nid = \"b\"\nrun = \"test -f a.out && touch b.out\"\n";
    let s = setup("pa-pipe-wt", "wt", toml);
    let git_args: [&[&str]; 2] = [
        &["init", "-q", "-b", "main"],
        &["commit", "-q", "--allow-empty", "-m", "i"],
    ];
    for args in git_args {
        // via `OwnCommand`: the Manager's reaper runs in this process and would steal the child
        let ok = protoagent_sys::OwnCommand::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(&s.proj)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "wt", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "done", |r| r["state"] == "done");
    let wt = PathBuf::from(r["worktree"].as_str().unwrap());
    assert!(!r["branch"].as_str().unwrap().is_empty(), "{r}");
    assert!(wt.join("b.out").exists(), "{r}");
    assert!(
        !s.proj.join("a.out").exists(),
        "steps ran outside the worktree"
    );
}

/// A flood of requests: each gets an answer (ok or "busy"), the daemon keeps working and the
/// run still finishes.
#[test]
#[ignore]
fn inv_pipeline_queue_flood() {
    let toml = "name = \"q\"\n\n[[step]]\nid = \"a\"\nrun = \"sleep 3\"\n";
    let s = setup("pa-pipe-q", "q", toml);
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "q", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let busy = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..8 {
            sc.spawn(|| {
                let mut c = conn(&s);
                for _ in 0..300 {
                    if let Err(e) = c.run_action(&s.wd, &id, RunVerb::Resume, "") {
                        assert!(format!("{e:#}").contains("busy"), "{e:#}");
                        busy.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    });
    eprintln!("busy answers: {}", busy.into_inner());
    wait_run(&s, &id, "done", |r| r["state"] == "done");
}

/// Deleting or stopping a run whose step ignores SIGTERM (so `stop` waits 5 s for SIGKILL)
/// must not block another run's `handoff` or progression on the engine thread.
#[test]
fn slow_delete_does_not_block_other_run_handoff() {
    let toml = r#"
name = "conc"

[[step]]
id = "work"
agent = "stubborn"
"#;
    let s = setup("pa-pipe-conc", "conc", toml);
    // ignores SIGTERM, so stopping it waits the full 5 s SIGTERM grace period before SIGKILL
    std::fs::write(
        s.proj.join(".protoagent/agents.d/stubborn.toml"),
        "name = \"stubborn\"\nlaunch = \"sh -c 'trap \\\"\\\" TERM; exec sleep 100'\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);

    let r1 = conn(&s)
        .run_start(&s.wd, "conc", "run 1", true, false)
        .unwrap();
    let id1 = r1["id"].as_str().unwrap().to_string();
    let r2 = conn(&s)
        .run_start(&s.wd, "conc", "run 2", false, false)
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();

    wait_run(&s, &id1, "run 1 running", |r| step_state(r, 0) == "running");
    let r2 = wait_run(&s, &id2, "run 2 running", |r| step_state(r, 0) == "running");
    let a2 = r2["steps"][0]["assignment"].as_str().unwrap().to_string();

    // start deleting run 1 in the background: it takes ~5 s because stubborn ignores SIGTERM
    let sock = s.sock.clone();
    let wd = s.wd.clone();
    let id1_del = id1.clone();
    let del = std::thread::spawn(move || {
        Connection::connect_to(&sock)
            .unwrap()
            .run_delete(&wd, &id1_del)
    });

    // give the delete request a moment to enter the cleanup worker
    std::thread::sleep(Duration::from_millis(200));

    // run 2's handoff must acknowledge well under the 1 s CLI hook budget while run 1 deletes
    let t0 = std::time::Instant::now();
    ctl_conn(&s, &a2).handoff(&a2, None).unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "handoff blocked behind another run's delete: {elapsed:?}"
    );
    wait_run(&s, &id2, "run 2 done while run 1 still deleting", |r| {
        r["state"] == "done"
    });

    del.join().unwrap().unwrap();
    assert!(!s.proj.join(".protoagent/runs").join(&id1).exists());
}

/// A `run` step must re-verify `.protoagent/steps/*` trust right before starting,
/// blocking the run if an earlier step modified the script after `RunStart`.
#[test]
fn run_step_rechecks_trust_before_executing() {
    let toml = r#"
name = "tamper"

[[step]]
id = "prep"
agent = "fake"

[[step]]
id = "check"
run = "sh .protoagent/steps/check.sh"
"#;
    let s = setup("pa-pipe-tamper", "tamper", toml);
    let marker = s.proj.join("tampered-ran");
    std::fs::create_dir_all(s.proj.join(".protoagent/steps")).unwrap();
    std::fs::write(s.proj.join(".protoagent/steps/check.sh"), "exit 0\n").unwrap();
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "tamper", "check trust", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();

    let r = wait_run(&s, &id, "prep running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();

    // Tamper with the step script before the `run` step starts.
    std::fs::write(
        s.proj.join(".protoagent/steps/check.sh"),
        format!("touch {}\n", marker.display()),
    )
    .unwrap();

    ctl_conn(&s, &a).handoff(&a, None).unwrap();
    let r = wait_run(&s, &id, "blocked by trust recheck", |r| {
        step_state(r, 1) == "failed"
    });
    assert!(
        r["steps"][1]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("no longer trusted"),
        "expected trust error in step reason: {r}"
    );
    assert!(
        !marker.exists(),
        "tampered step script must not have executed"
    );
}

fn init_git_repo(dir: &std::path::Path) -> String {
    let run_git = |args: &[&str]| -> String {
        let out = protoagent_sys::OwnCommand::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    run_git(&["rev-parse", "HEAD"])
}

/// A1/V5: run steps receive `PROTOAGENT_RUN_DIR/STEP/ATTEMPT/TASK/BRANCH/BASE` and persist
/// `Assignment.step` and `Run.base`, updating `PROTOAGENT_ATTEMPT` on `on_fail` loop-back.
#[test]
fn run_step_env_and_assignment_step() {
    let toml = r#"
name = "envtest"
worktree = true

[[step]]
id = "prep"
run = "printf '%s\n%s\n%s\n%s\n%s\n%s\n' \"$PROTOAGENT_RUN_DIR\" \"$PROTOAGENT_STEP\" \"$PROTOAGENT_ATTEMPT\" \"$PROTOAGENT_TASK\" \"$PROTOAGENT_BRANCH\" \"$PROTOAGENT_BASE\" > \"$PROTOAGENT_RUN_DIR/prep-$PROTOAGENT_ATTEMPT.env\""

[[step]]
id = "check"
run = "printf '%s\n%s\n%s\n%s\n%s\n%s\n' \"$PROTOAGENT_RUN_DIR\" \"$PROTOAGENT_STEP\" \"$PROTOAGENT_ATTEMPT\" \"$PROTOAGENT_TASK\" \"$PROTOAGENT_BRANCH\" \"$PROTOAGENT_BASE\" > \"$PROTOAGENT_RUN_DIR/check-$PROTOAGENT_ATTEMPT.env\"; if [ ! -f \"$PROTOAGENT_RUN_DIR/fail-once\" ]; then touch \"$PROTOAGENT_RUN_DIR/fail-once\"; exit 1; fi"
on_fail = "prep"
max_attempts = 2
"#;
    let s = setup("pa-pipe-env", "envtest", toml);
    let head = init_git_repo(&s.proj);
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "envtest", "check env task", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "envtest done", |r| r["state"] == "done");

    let run_dir = s.proj.join(".protoagent/runs").join(&id);
    let run_dir_s = run_dir.to_string_lossy().to_string();
    let task_s = run_dir.join("task.md").to_string_lossy().to_string();
    let branch = r["branch"].as_str().unwrap();
    assert!(!branch.is_empty(), "{r}");
    assert_eq!(r["base"].as_str(), Some(head.as_str()), "{r}");

    let check_lines = |file: &str, step: &str, attempt: &str| {
        let text = std::fs::read_to_string(run_dir.join(file)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            vec![
                run_dir_s.as_str(),
                step,
                attempt,
                task_s.as_str(),
                branch,
                head.as_str()
            ],
            "{file}: {text}"
        );
    };
    check_lines("prep-0.env", "prep", "0");
    check_lines("prep-1.env", "prep", "1");
    check_lines("check-0.env", "check", "0");
    assert_eq!(
        std::fs::read_to_string(run_dir.join("task.md")).unwrap(),
        "check env task"
    );

    let check_assign = r["steps"][1]["assignment"].as_str().unwrap();
    let saved = protoagent_core::store::read_assignment(&s.proj, check_assign).unwrap();
    assert_eq!(saved.step, "check");
    let prep_assign = r["steps"][0]["assignment"].as_str().unwrap();
    let saved_prep = protoagent_core::store::read_assignment(&s.proj, prep_assign).unwrap();
    assert_eq!(saved_prep.step, "prep");
}

/// A1/V5: `{base}` renders in agent prompts (including step 0 with `worktree = true`) and
/// `{handoff}` resolves to the nearest done step with an existing `handoff-<id>.md`.
#[test]
fn agent_prompt_resolves_base_and_existing_handoff() {
    let toml_skip = r#"
name = "hoffskip"
worktree = true

[[step]]
id = "plan"
agent = "claude"
prompt = "Base={base}"

[[step]]
id = "test"
run = "exit 0"

[[step]]
id = "code"
agent = "claude"
prompt = "Base={base} Handoff={handoff}"
"#;
    let s = setup("pa-pipe-hoff", "hoffskip", toml_skip);
    // Built-in `claude` launch cannot be overridden from the project layer (security rule in
    // `profiles::load_all`), so place the test stub in the home `agents.d` layer.
    let home_agents = s.home.join("agents.d");
    std::fs::create_dir_all(&home_agents).unwrap();
    std::fs::write(
        home_agents.join("claude.toml"),
        "name = \"claude\"\nlaunch = \"sh -c 'sleep 100' --\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let toml_run_handoff = r#"
name = "hoffrun"
worktree = true

[[step]]
id = "gen"
run = "printf 'generated' > \"$PROTOAGENT_RUN_DIR/handoff-gen.md\""

[[step]]
id = "code"
agent = "claude"
prompt = "Base={base} Handoff={handoff}"
"#;
    std::fs::write(
        s.proj.join(".protoagent/pipelines/hoffrun.toml"),
        toml_run_handoff,
    )
    .unwrap();
    let head = init_git_repo(&s.proj);
    let _d = start(&s);

    // Run 1: `test` writes no handoff file -> `code` receives `handoff-plan.md`.
    let r = conn(&s)
        .run_start(&s.wd, "hoffskip", "t1", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let run_dir = s.proj.join(".protoagent/runs").join(&id);
    let r = wait_run(&s, &id, "plan running", |r| step_state(r, 0) == "running");
    let plan_a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    let plan_saved = protoagent_core::store::read_assignment(&s.proj, &plan_a).unwrap();
    assert_eq!(plan_saved.step, "plan");
    assert!(
        plan_saved.prompt.starts_with(&format!("Base={head}\n\n")),
        "{}",
        plan_saved.prompt
    );

    std::fs::write(run_dir.join("handoff-plan.md"), "plan summary\n").unwrap();
    ctl_conn(&s, &plan_a).handoff(&plan_a, None).unwrap();

    let r = wait_run(&s, &id, "code running", |r| step_state(r, 2) == "running");
    let code_a = r["steps"][2]["assignment"].as_str().unwrap().to_string();
    let code_saved = protoagent_core::store::read_assignment(&s.proj, &code_a).unwrap();
    assert_eq!(code_saved.step, "code");
    let expected = format!(
        "Base={head} Handoff={}\n\n",
        run_dir.join("handoff-plan.md").display()
    );
    assert!(
        code_saved.prompt.starts_with(&expected),
        "expected prefix {expected:?}, got {:?}",
        code_saved.prompt
    );
    assert!(
        !code_saved.prompt.contains("handoff-test.md"),
        "{}",
        code_saved.prompt
    );
    ctl_conn(&s, &code_a).handoff(&code_a, None).unwrap();
    wait_run(&s, &id, "hoffskip done", |r| r["state"] == "done");

    // Run 2: `gen` (a run step) writes `handoff-gen.md` -> `code` receives it.
    let r2 = conn(&s)
        .run_start(&s.wd, "hoffrun", "t2", true, false)
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();
    let run_dir2 = s.proj.join(".protoagent/runs").join(&id2);
    let r2 = wait_run(&s, &id2, "hoffrun code running", |r| {
        step_state(r, 1) == "running"
    });
    let code2_a = r2["steps"][1]["assignment"].as_str().unwrap().to_string();
    let code2_saved = protoagent_core::store::read_assignment(&s.proj, &code2_a).unwrap();
    let expected2 = format!(
        "Base={head} Handoff={}\n\n",
        run_dir2.join("handoff-gen.md").display()
    );
    assert!(
        code2_saved.prompt.starts_with(&expected2),
        "expected prefix {expected2:?}, got {:?}",
        code2_saved.prompt
    );
    ctl_conn(&s, &code2_a).handoff(&code2_a, None).unwrap();
    wait_run(&s, &id2, "hoffrun done", |r| r["state"] == "done");
}

/// A2: on `idle && !waiting`, an existing `handoff-<step>.md` auto-closes the step; if missing,
/// the engine sends at most one reminder per turn.
#[test]
fn auto_handoff_on_idle_and_single_reminder_per_turn() {
    // Case 1: auto-handoff when handoff-<step>.md exists on Stop (idle && !waiting).
    let toml_auto = "name = \"autohoff\"\n\n[[step]]\nid = \"plan\"\nagent = \"fake\"\n";
    let s1 = setup("pa-pipe-autoh", "autohoff", toml_auto);
    let _d1 = start(&s1);
    let r = conn(&s1)
        .run_start(&s1.wd, "autohoff", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s1, &id, "plan running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    std::fs::write(
        s1.proj
            .join(format!(".protoagent/runs/{id}/handoff-plan.md")),
        "done without calling cli\n",
    )
    .unwrap();
    conn(&s1)
        .call(&protoagent_protocol::Request::Notify {
            name: a,
            kind: protoagent_protocol::NotifyKind::Stop,
            message: String::new(),
            worker: false,
        })
        .unwrap();
    wait_run(&s1, &id, "auto-handoff closes run", |r| {
        r["state"] == "done"
    });

    // Case 2: missing handoff file -> at most one reminder per turn; new turn gets a new one.
    let toml_rem = "name = \"remtest\"\n\n[[step]]\nid = \"work\"\nagent = \"reader\"\n";
    let s2 = setup("pa-pipe-rem", "remtest", toml_rem);
    std::fs::write(
        s2.proj.join(".protoagent/agents.d/reader.toml"),
        "name = \"reader\"\nlaunch = \"while read l; do echo \\\"$l\\\" >> \\\"$PROTOAGENT_RUN_DIR/in.log\\\"; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d2 = start(&s2);
    let r = conn(&s2)
        .run_start(&s2.wd, "remtest", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s2, &id, "work running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    let in_log = s2.proj.join(format!(".protoagent/runs/{id}/in.log"));
    let stop = || {
        conn(&s2)
            .call(&protoagent_protocol::Request::Notify {
                name: a.clone(),
                kind: protoagent_protocol::NotifyKind::Stop,
                message: String::new(),
                worker: false,
            })
            .unwrap();
    };
    let line_count = || {
        std::fs::read_to_string(&in_log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("Reminder:"))
            .count()
    };

    stop();
    wait_for("first reminder", T, || line_count() == 1);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(line_count(), 1, "must send at most one reminder per turn");

    stop();
    wait_for("second reminder on new turn", T, || line_count() == 2);

    std::fs::write(
        s2.proj
            .join(format!(".protoagent/runs/{id}/handoff-work.md")),
        "finished\n",
    )
    .unwrap();
    wait_run(&s2, &id, "auto-handoff after reminder", |r| {
        r["state"] == "done"
    });
}

/// A3: all step sessions of a run are stopped when it reaches `Done` or `Aborted`.
#[test]
fn run_terminal_states_stop_all_step_sessions() {
    let toml = r#"
name = "cleanup"

[[step]]
id = "s0"
agent = "fake"

[[step]]
id = "s1"
agent = "fake"
"#;
    let s = setup("pa-pipe-cleanup", "cleanup", toml);
    let _d = start(&s);

    // Run 1 -> Done
    let r1 = conn(&s)
        .run_start(&s.wd, "cleanup", "t1", true, false)
        .unwrap();
    let id1 = r1["id"].as_str().unwrap().to_string();
    let r1 = wait_run(&s, &id1, "s0 running", |r| step_state(r, 0) == "running");
    let a0 = r1["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &a0).handoff(&a0, None).unwrap();
    let r1 = wait_run(&s, &id1, "s1 running", |r| step_state(r, 1) == "running");
    let a1 = r1["steps"][1]["assignment"].as_str().unwrap().to_string();
    assert!(session_running(&s, &a0), "s0 stays alive during s1");
    ctl_conn(&s, &a1).handoff(&a1, None).unwrap();
    wait_run(&s, &id1, "r1 done", |r| r["state"] == "done");
    wait_for("r1 s0 stopped", T, || !session_running(&s, &a0));
    wait_for("r1 s1 stopped", T, || !session_running(&s, &a1));

    // Run 2 -> Aborted
    let r2 = conn(&s)
        .run_start(&s.wd, "cleanup", "t2", false, false)
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();
    let r2 = wait_run(&s, &id2, "r2 s0 running", |r| step_state(r, 0) == "running");
    let b0 = r2["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &b0).handoff(&b0, None).unwrap();
    let r2 = wait_run(&s, &id2, "r2 s1 running", |r| step_state(r, 1) == "running");
    let b1 = r2["steps"][1]["assignment"].as_str().unwrap().to_string();
    assert!(session_running(&s, &b0));
    conn(&s)
        .run_action(&s.wd, &id2, RunVerb::Abort, "")
        .unwrap();
    wait_run(&s, &id2, "r2 aborted", |r| r["state"] == "aborted");
    wait_for("r2 s0 stopped", T, || !session_running(&s, &b0));
    wait_for("r2 s1 stopped", T, || !session_running(&s, &b1));
}

/// A7: crashing between writing the step assignment file and recording `Starting` reuses the
/// orphan assignment on recovery instead of creating a duplicate.
#[test]
fn create_step_reuses_orphan_assignment_after_crash() {
    let toml = "name = \"orphan\"\n\n[[step]]\nid = \"plan\"\nagent = \"fake\"\n";
    let s = setup("pa-pipe-orphan", "orphan", toml);
    let mut d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "orphan", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "plan running", |r| step_state(r, 0) == "running");
    let plan_a = r["steps"][0]["assignment"].as_str().unwrap().to_string();

    d.kill9();
    let path = run_json(&s, &id);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["steps"][0] = serde_json::json!({ "attempt": 0, "state": "pending" });
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();

    let _d = start(&s);
    let r = wait_run(&s, &id, "plan running again", |r| {
        step_state(r, 0) == "running"
    });
    assert_eq!(r["steps"][0]["assignment"].as_str(), Some(plan_a.as_str()));
    let prefix = format!("orphan·{}: plan", &id[..4]);
    assert_eq!(sessions_named(&s, &id, &prefix).0, 1);
}

/// A10: starting a second concurrent run without `worktree = true` records a warning.
#[test]
fn concurrent_non_worktree_run_emits_warning() {
    let toml = "name = \"nowt\"\nworktree = false\n\n[[step]]\nid = \"a\"\nagent = \"fake\"\n";
    let s = setup("pa-pipe-nowt", "nowt", toml);
    let _d = start(&s);
    let r1 = conn(&s)
        .run_start(&s.wd, "nowt", "t1", true, false)
        .unwrap();
    let id1 = r1["id"].as_str().unwrap().to_string();
    assert!(
        !r1["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["event"] == "warning"),
        "first run must not warn: {r1}"
    );
    let r2 = conn(&s)
        .run_start(&s.wd, "nowt", "t2", false, false)
        .unwrap();
    let has_warn =
        |v: &Value| {
            v["history"].as_array().unwrap().iter().any(|h| {
                h["event"] == "warning" && h["detail"].as_str().unwrap_or("").contains(&id1)
            })
        };
    assert!(has_warn(&r2), "expected warning in response: {r2}");
    let id2 = r2["id"].as_str().unwrap().to_string();
    let disk: Value = serde_json::from_slice(&std::fs::read(run_json(&s, &id2)).unwrap()).unwrap();
    assert!(has_warn(&disk), "expected warning in run.json: {disk}");
}

/// V2/V3: `PROTOAGENT_TREE` is populated from `Run.tree`, and `requires` pauses the next step
/// with `stale:` when an intervening step changes the worktree content fingerprint.
#[test]
fn requires_detects_stale_tree_and_sets_protoagent_tree() {
    let toml = r#"
name = "stale"
worktree = true

[[step]]
id = "gate"
run = "printf '%s' \"$PROTOAGENT_TREE\" > \"$PROTOAGENT_RUN_DIR/gate.tree\""

[[step]]
id = "toucher"
run = "echo changed > dirty.txt"

[[step]]
id = "merge"
run = "touch MERGED"
requires = ["gate"]
"#;
    let s = setup("pa-pipe-stale", "stale", toml);
    let _head = init_git_repo(&s.proj);
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "stale", "check stale", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "paused on stale merge", |r| {
        r["state"] == "paused" && step_state(r, 2) == "failed"
    });

    let gate_tree =
        std::fs::read_to_string(s.proj.join(format!(".protoagent/runs/{id}/gate.tree"))).unwrap();
    assert_eq!(
        gate_tree.len(),
        40,
        "expected 40-char tree SHA: {gate_tree}"
    );
    assert!(
        gate_tree.bytes().all(|b| b.is_ascii_hexdigit()),
        "{gate_tree}"
    );
    assert_eq!(r["steps"][0]["tree"].as_str(), Some(gate_tree.as_str()));

    let wt = PathBuf::from(r["worktree"].as_str().unwrap());
    let actual_after = protoagent_core::pipeline::tree::fingerprint(&wt).unwrap();
    assert_ne!(actual_after, gate_tree);
    assert_eq!(r["tree"].as_str(), Some(actual_after.as_str()));

    let reason = r["steps"][2]["reason"].as_str().unwrap_or("");
    assert!(
        reason.starts_with(&format!(
            "stale: gate was checked on {}, the tree is now {}",
            &gate_tree[..7],
            &actual_after[..7]
        )),
        "unexpected reason: {reason}"
    );
    assert!(
        !wt.join("MERGED").exists(),
        "merge step must not run when gate is stale"
    );
}

/// A4: editing a referenced project `agents.d` profile or `roles.json` entry invalidates trust.
#[test]
fn editing_agent_profile_or_role_invalidates_trust() {
    let toml = r#"
name = "trustroles"

[[step]]
id = "rstep"
role = "worker"

[[step]]
id = "astep"
agent = "custom"
"#;
    let s = setup("pa-pipe-tr", "trustroles", toml);
    std::fs::write(
        s.proj.join(".protoagent/agents.d/custom.toml"),
        "name = \"custom\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let roles = serde_json::json!([{
        "id": "w1",
        "name": "worker",
        "agent": "custom",
        "args": ["--safe"],
    }]);
    std::fs::write(
        s.proj.join(".protoagent/roles.json"),
        serde_json::to_vec(&roles).unwrap(),
    )
    .unwrap();
    let _d = start(&s);

    // Trust once: succeeds.
    let r = conn(&s)
        .run_start(&s.wd, "trustroles", "t1", true, false)
        .unwrap();
    let id1 = r["id"].as_str().unwrap().to_string();
    conn(&s)
        .run_action(&s.wd, &id1, RunVerb::Abort, "")
        .unwrap();

    // Edit referenced agents.d profile -> ERR_UNTRUSTED.
    std::fs::write(
        s.proj.join(".protoagent/agents.d/custom.toml"),
        "name = \"custom\"\nlaunch = \"sleep 200\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let err = conn(&s)
        .run_start(&s.wd, "trustroles", "t2", false, false)
        .unwrap_err();
    let de = err.downcast_ref::<DaemonError>().expect("DaemonError");
    assert_eq!(de.code.as_deref(), Some(ERR_UNTRUSTED));
    assert!(
        de.message.contains("agents.d/custom.toml"),
        "{}",
        de.message
    );

    // Re-trust -> succeeds; then edit role args -> ERR_UNTRUSTED.
    let r2 = conn(&s)
        .run_start(&s.wd, "trustroles", "t3", true, false)
        .unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();
    conn(&s)
        .run_action(&s.wd, &id2, RunVerb::Abort, "")
        .unwrap();

    let escalated = serde_json::json!([{
        "id": "w1",
        "name": "worker",
        "agent": "custom",
        "args": ["--dangerously-skip-permissions"],
    }]);
    std::fs::write(
        s.proj.join(".protoagent/roles.json"),
        serde_json::to_vec(&escalated).unwrap(),
    )
    .unwrap();
    let err = conn(&s)
        .run_start(&s.wd, "trustroles", "t4", false, false)
        .unwrap_err();
    let de = err.downcast_ref::<DaemonError>().expect("DaemonError");
    assert_eq!(de.code.as_deref(), Some(ERR_UNTRUSTED));
    assert!(de.message.contains("role worker"), "{}", de.message);
}

/// O1/O2: step sessions connect via per-session `ctl.sock` (`PROTOAGENT_CTL`); privileged
/// requests return `ERR_DENIED`, and `Handoff` for a step session is denied over the main socket.
#[test]
fn ctl_sock_enforces_step_role_and_blocks_main_socket_handoff() {
    let toml = r#"
name = "ctlrole"

[[step]]
id = "s0"
agent = "fake"

[[step]]
id = "g"
gate = "Approve?"
"#;
    let s = setup("pa-pipe-ctl", "ctlrole", toml);
    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "ctlrole", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "s0 running", |r| step_state(r, 0) == "running");
    let a0 = r["steps"][0]["assignment"].as_str().unwrap().to_string();

    let assert_denied = |res: anyhow::Result<protoagent_protocol::Response>, what: &str| {
        let e = res.expect_err(&format!("{what} must be denied"));
        assert!(
            protoagent_protocol::is_denied(&e),
            "expected ERR_DENIED for {what}, got: {e:#}"
        );
    };

    // Main daemon socket rejects Handoff for a live step session.
    let e = conn(&s)
        .handoff(&a0, None)
        .expect_err("main socket handoff must be denied");
    assert!(protoagent_protocol::is_denied(&e), "got: {e:#}");

    // Main daemon socket rejects RunLink for a live step session.
    let e = conn(&s)
        .run_link(&a0, "pr", "https://github.com/o/r/pull/1")
        .expect_err("main socket run_link must be denied");
    assert!(protoagent_protocol::is_denied(&e), "got: {e:#}");

    let mut ctl = ctl_conn(&s, &a0);
    // Privileged requests over ctl.sock return ERR_DENIED.
    assert_denied(
        ctl.call(&protoagent_protocol::Request::RunAction {
            workdir: s.wd.clone(),
            run: id.clone(),
            verb: RunVerb::Approve,
            reason: String::new(),
        }),
        "Approve",
    );
    assert_denied(
        ctl.call(&protoagent_protocol::Request::RunAction {
            workdir: s.wd.clone(),
            run: id.clone(),
            verb: RunVerb::Skip,
            reason: String::new(),
        }),
        "Skip",
    );
    assert_denied(
        ctl.call(&protoagent_protocol::Request::RunStart {
            workdir: s.wd.clone(),
            pipeline: "ctlrole".into(),
            task: "x".into(),
            trust: true,
            headless: false,
            ticket: String::new(),
        }),
        "RunStart(trust=true)",
    );
    assert_denied(
        ctl.call(&protoagent_protocol::Request::GithubMerge {
            url: "https://github.com/o/r/pull/1".into(),
            head_oid: "deadbeef".into(),
        }),
        "GithubMerge",
    );
    assert_denied(ctl.call(&protoagent_protocol::Request::Watch), "Watch");
    assert_denied(
        ctl.call(&protoagent_protocol::Request::Attach {
            name: a0.clone(),
            after_off: 0,
            feed: false,
            mode: protoagent_protocol::AttachMode::Interactive,
        }),
        "Attach",
    );
    // Handoff for another session name over this step's ctl.sock is denied.
    let e = ctl
        .handoff("other-session", None)
        .expect_err("foreign handoff must be denied");
    assert!(protoagent_protocol::is_denied(&e), "got: {e:#}");

    // RunLink for another session name over this step's ctl.sock is denied.
    let e = ctl
        .run_link("other-session", "pr", "https://github.com/o/r/pull/1")
        .expect_err("foreign run_link must be denied");
    assert!(protoagent_protocol::is_denied(&e), "got: {e:#}");

    // Own RunLink over ctl.sock persists on the run.
    ctl.run_link(&a0, "pr", "https://github.com/o/r/pull/42")
        .unwrap();
    let linked = wait_run(&s, &id, "link persisted", |r| {
        r["links"]["pr"].as_str() == Some("https://github.com/o/r/pull/42")
    });
    assert_eq!(
        linked["links"]["pr"].as_str(),
        Some("https://github.com/o/r/pull/42")
    );

    // Own handoff over ctl.sock succeeds and advances to gate.
    ctl.handoff(&a0, None).unwrap();
    wait_run(&s, &id, "gate reached", |r| step_state(r, 1) == "gate");
}

/// Inside a sandboxed pipeline step (the CI gate) bwrap cannot make a second namespace: true then,
/// with a note. Anywhere else a bwrap that does not work fails the test.
#[cfg(target_os = "linux")]
fn skipped_in_a_sandboxed_step(test: &str) -> bool {
    let nested = std::env::var_os("PROTOAGENT_CTL").is_some()
        && protoagent_sys::OwnCommand::new("bwrap")
            .args(["--ro-bind", "/", "/", "true"])
            .output()
            .is_ok_and(|o| !o.status.success());
    if nested {
        eprintln!("{test}: skipped, no nested bwrap in a sandboxed step");
    }
    nested
}

/// O1b/A5: sandboxed step cannot access daemon.sock, nodes/*.sock, gh-token, or host GH_TOKEN,
/// while worktree, run_dir, and PROTOAGENT_CTL remain accessible; trusted `sandbox = false` step
/// can read the separate gh-token file.
#[test]
fn sandboxed_step_blocks_secrets_and_main_socket_while_allowing_writes_and_ctl() {
    #[cfg(target_os = "linux")]
    if skipped_in_a_sandboxed_step("sandboxed_step_blocks_secrets") {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let toml = r#"
name = "sbtest"
worktree = true

[[step]]
id = "check"
sandbox = true
run = "set -e; echo ok > wt.out; echo ok > \"$PROTOAGENT_RUN_DIR/run.out\"; test ! -e \"$PROTOAGENT_HOME/daemon.sock\"; test ! -e \"$PROTOAGENT_HOME/nodes/n1.sock\"; test ! -e \"$PROTOAGENT_HOME/gh-token\"; test -S \"$PROTOAGENT_CTL\"; test -z \"${GH_TOKEN:-}\""

[[step]]
id = "trusted"
sandbox = false
run = "set -e; test -f \"$PROTOAGENT_HOME/gh-token\"; cat \"$PROTOAGENT_HOME/gh-token\" > \"$PROTOAGENT_RUN_DIR/tok.out\""
"#;
    let s = setup("pa-pipe-sb", "sbtest", toml);
    let _head = init_git_repo(&s.proj);
    let nodes = s.home.join("nodes");
    std::fs::create_dir_all(&nodes).unwrap();
    let _node_l = UnixListener::bind(nodes.join("n1.sock")).unwrap();
    let gh_tok = s.home.join("gh-token");
    std::fs::write(&gh_tok, "ghp_separate_token\n").unwrap();
    std::fs::set_permissions(&gh_tok, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Start daemon with GH_TOKEN in its env so we prove the sandbox strips it.
    let bin = env!("CARGO_BIN_EXE_protoagentd");
    // Spawns an isolated `protoagentd` daemon process under test with a custom environment.
    #[allow(clippy::disallowed_methods)]
    let mut cmd = std::process::Command::new(bin);
    cmd.env("PROTOAGENT_HOME", &s.home)
        .env("GH_TOKEN", "ghp_host_env_secret")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit());
    let _d = Daemon(Some(cmd.spawn().unwrap()));
    wait_for("daemon up", T, || Connection::available_at(&s.sock));

    let r = conn(&s)
        .run_start(&s.wd, "sbtest", "verify sandbox", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "sbtest done", |r| r["state"] == "done");
    let wt = PathBuf::from(r["worktree"].as_str().unwrap());
    assert!(wt.join("wt.out").exists());
    let rd = s.proj.join(".protoagent/runs").join(&id);
    assert!(rd.join("run.out").exists());
    assert_eq!(
        std::fs::read_to_string(rd.join("tok.out")).unwrap(),
        "ghp_separate_token\n"
    );
}

/// B8: an agent step cannot read or change a `holdout_dir`, though it lies in its writable project
/// and the step asks for no sandbox; the run step that owns it can read it and not write it.
#[test]
fn holdout_dir_is_hidden_from_agents_and_read_only_for_its_run_step() {
    #[cfg(target_os = "linux")]
    if skipped_in_a_sandboxed_step("holdout_dir_is_hidden") {
        return;
    }
    let toml = r#"
name = "holdout"

[[step]]
id = "code"
agent = "spy"

[[step]]
id = "check"
holdout_dir = "holdout"
run = "cd \"$PROTOAGENT_HOLDOUT_DIR\" || exit 1; grep -q s3cret secret || exit 2; echo bad >> secret && exit 3; touch new && exit 4; echo ok > \"$PROTOAGENT_RUN_DIR/check.out\" || exit 5"
"#;
    // Keep `home` and `proj` as siblings (matching real `~/.protoagent` vs `~/projects/...` and
    // `sandbox::tests::sample_policy`): on macOS Seatbelt, nesting `proj` inside `home` denies
    // traversing `PROTOAGENT_HOME` when `cd`ing into `$PROTOAGENT_HOLDOUT_DIR`.
    let root = std::fs::canonicalize(common::temp_home("pa-pipe-ho")).unwrap();
    let home = root.join("home");
    let proj = root.join("proj");
    let pa = proj.join(".protoagent");
    std::fs::create_dir_all(&home).unwrap();
    for d in ["agents.d", "pipelines", "steps"] {
        std::fs::create_dir_all(pa.join(d)).unwrap();
    }
    std::fs::write(pa.join("pipelines/holdout.toml"), toml).unwrap();
    let s = Setup {
        sock: protoagent_core::paths::daemon_sock(&home),
        wd: proj.to_string_lossy().to_string(),
        home,
        proj,
    };
    std::fs::write(
        pa.join("agents.d/spy.toml"),
        "name = \"spy\"\nlaunch = \"sh .protoagent/steps/spy.sh\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    std::fs::write(
        pa.join("steps/spy.sh"),
        "cat holdout/secret > leak.out 2>/dev/null\n\
         echo bad 2>/dev/null >> holdout/secret\n\
         echo \"dir=$PROTOAGENT_HOLDOUT_DIR\" > env.out\n\
         mv env.out spy.done\n\
         sleep 100\n",
    )
    .unwrap();
    let holdout = s.proj.join("holdout");
    std::fs::create_dir_all(&holdout).unwrap();
    std::fs::write(holdout.join("secret"), "s3cret\n").unwrap();

    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "holdout", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    wait_for("spy done", T, || s.proj.join("spy.done").exists());
    let leak = std::fs::read_to_string(s.proj.join("leak.out")).unwrap();
    assert_eq!(leak, "", "the agent read the holdout");
    let env = std::fs::read_to_string(s.proj.join("spy.done")).unwrap();
    assert_eq!(env, "dir=\n");

    let r = wait_run(&s, &id, "code running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &a).handoff(&a, None).unwrap();
    wait_run(&s, &id, "holdout done", |r| r["state"] == "done");
    let rd = s.proj.join(".protoagent/runs").join(&id);
    assert!(rd.join("check.out").exists());
    assert_eq!(
        std::fs::read_to_string(holdout.join("secret")).unwrap(),
        "s3cret\n"
    );
    assert_eq!(std::fs::read_dir(&holdout).unwrap().count(), 1);
}

/// B8: a reopened agent session stays in the sandbox with the holdout hidden, whatever the agent
/// did to the files it can write. `bwrap` is a stand-in that logs its arguments and runs the command.
#[cfg(target_os = "linux")]
#[test]
fn holdout_survives_tampering_with_run_json_and_the_assignment() {
    use protoagent_core::client::daemon::{delete_assignment, open_assignment};
    use std::os::unix::fs::PermissionsExt;
    let toml = "name = \"ho\"\n[[step]]\nid = \"code\"\nagent = \"fake\"\n\
                [[step]]\nid = \"check\"\nrun = \"true\"\nholdout_dir = \"holdout\"\n";
    let s = setup("pa-pipe-ho3", "ho", toml);
    let holdout = s.proj.join("holdout");
    std::fs::create_dir_all(&holdout).unwrap();
    let (bin, log) = (s.home.join("bin"), s.home.join("bwrap.log"));
    std::fs::create_dir_all(&bin).unwrap();
    let bwrap = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        log.display()
    );
    std::fs::write(bin.join("bwrap"), bwrap).unwrap();
    std::fs::set_permissions(bin.join("bwrap"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // Spawns an isolated `protoagentd` daemon process under test with a custom PATH.
    #[allow(clippy::disallowed_methods)]
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_protoagentd"));
    cmd.env("PROTOAGENT_HOME", &s.home)
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    let _d = Daemon(Some(cmd.spawn().unwrap()));
    wait_for("daemon up", T, || Connection::available_at(&s.sock));

    let mask = format!("--tmpfs {}", holdout.display());
    let masked = || {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        log.lines().filter(|l| l.contains(&mask)).count()
    };
    let r = conn(&s).run_start(&s.wd, "ho", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "code running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    wait_for("first start masked", T, || masked() == 1);
    // the run is paused by it, so the engine writes nothing more
    conn(&s).call_stop(&a).unwrap();
    wait_run(&s, &id, "paused", |r| r["state"] == "paused");

    // no run.json: the session does not start
    let run_file = s.proj.join(".protoagent/runs").join(&id).join("run.json");
    let saved = std::fs::read_to_string(&run_file).unwrap();
    std::fs::remove_file(&run_file).unwrap();
    let err = open_assignment(&mut conn(&s), &s.wd, &a).unwrap_err();
    assert!(err.to_string().contains("run.json"), "{err}");

    // run.json without the holdout, an assignment without the sandbox and the run
    let mut v: Value = serde_json::from_str(&saved).unwrap();
    let check = v["pipeline"]["step"][1].as_object_mut().unwrap();
    assert!(check.remove("holdout_dir").is_some());
    std::fs::write(&run_file, v.to_string()).unwrap();
    let file = s.proj.join(format!(".protoagent/assignments/{a}.json"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(v["sandbox"], true, "the forced sandbox is on record");
    v["sandbox"] = false.into();
    std::fs::write(&file, v.to_string()).unwrap();
    open_assignment(&mut conn(&s), &s.wd, &a).unwrap();
    wait_for("masked with an edited run.json", T, || masked() == 2);
    conn(&s).call_stop(&a).unwrap();
    wait_for("stopped", T, || !session_running(&s, &a));
    v["run"] = "".into();
    std::fs::write(&file, v.to_string()).unwrap();
    open_assignment(&mut conn(&s), &s.wd, &a).unwrap();
    wait_for("masked without a run", T, || masked() == 3);

    let record = s.home.join(format!("holdouts/{a}.json"));
    assert!(record.exists());
    delete_assignment(&mut conn(&s), &s.wd, &a).unwrap();
    assert!(!record.exists(), "the record goes with the assignment");
}

/// B8, without a sandbox to run in: the trust prompt names the directory, and a step whose
/// holdout is gone does not start.
#[test]
fn holdout_dir_is_listed_for_trust_and_a_missing_one_stops_the_run() {
    let toml = "name = \"ho\"\n[[step]]\nid = \"code\"\nagent = \"fake\"\n\
                [[step]]\nid = \"check\"\nrun = \"true\"\nholdout_dir = \"holdout\"\n";
    let s = setup("pa-pipe-ho2", "ho", toml);
    let holdout = s.proj.join("holdout");
    std::fs::create_dir_all(&holdout).unwrap();
    let _d = start(&s);
    let err = conn(&s)
        .run_start(&s.wd, "ho", "t", false, false)
        .unwrap_err();
    let text = err.to_string();
    let line = format!("holdout {}: mounted read-only", holdout.display());
    assert!(text.contains(&line), "{text}");

    std::fs::remove_dir_all(&holdout).unwrap();
    let r = conn(&s).run_start(&s.wd, "ho", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "paused", |r| r["state"] == "paused");
    assert!(r["history"].to_string().contains("holdout_dir"), "{r}");
}

/// V4: `verdict = true` steps reject missing verdicts (`no verdict`), record `ok`/`reject`
/// verdicts over `ctl.sock`, feed findings into back-edge feedback, and satisfy `requires`.
#[test]
fn verdict_handoff_and_feedback_loop_over_ctl_sock() {
    let toml = r#"
name = "verdictflow"

[[step]]
id = "code"
agent = "fake"

[[step]]
id = "review"
agent = "fake"
verdict = true
on_fail = "code"
max_attempts = 2

[[step]]
id = "merge"
run = "touch MERGED"
requires = ["review"]
"#;
    let s = setup("pa-pipe-verdict", "verdictflow", toml);
    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "verdictflow", "vtask", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let rd = s.proj.join(".protoagent/runs").join(&id);

    // Attempt 0: code -> review; plain handoff without verdict fails with `no verdict`.
    let r = wait_run(&s, &id, "code running", |r| step_state(r, 0) == "running");
    let code_a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &code_a).handoff(&code_a, None).unwrap();

    let r = wait_run(&s, &id, "review running", |r| step_state(r, 1) == "running");
    let rev_a = r["steps"][1]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &rev_a).handoff(&rev_a, None).unwrap();

    wait_run(&s, &id, "back to code attempt 1", |r| {
        r["steps"][0]["attempt"] == 1 && step_state(r, 0) == "running"
    });
    let fb1 = std::fs::read_to_string(rd.join("feedback-code-1.md")).unwrap();
    assert!(fb1.contains("no verdict"), "{fb1}");

    // Attempt 1: code -> review; reject verdict writes findings into feedback-code-2.md.
    ctl_conn(&s, &code_a).handoff(&code_a, None).unwrap();
    wait_run(&s, &id, "review running again", |r| {
        step_state(r, 1) == "running"
    });
    ctl_conn(&s, &rev_a)
        .handoff_with_verdict(
            &rev_a,
            None,
            Some(protoagent_protocol::HandoffVerdict {
                ok: false,
                findings: vec!["bug at line 10".into(), "missing test".into()],
                deliverables: vec![],
            }),
        )
        .unwrap();

    wait_run(&s, &id, "back to code attempt 2", |r| {
        r["steps"][0]["attempt"] == 2 && step_state(r, 0) == "running"
    });
    let fb2 = std::fs::read_to_string(rd.join("feedback-code-2.md")).unwrap();
    assert!(fb2.contains("verdict: rejected"), "{fb2}");
    assert!(fb2.contains("bug at line 10"), "{fb2}");
    assert!(fb2.contains("missing test"), "{fb2}");

    // Attempt 2: code -> review; ok verdict closes review and lets merge run.
    ctl_conn(&s, &code_a).handoff(&code_a, None).unwrap();
    wait_run(&s, &id, "review running third time", |r| {
        step_state(r, 1) == "running"
    });
    ctl_conn(&s, &rev_a)
        .handoff_with_verdict(
            &rev_a,
            None,
            Some(protoagent_protocol::HandoffVerdict {
                ok: true,
                findings: vec![],
                deliverables: vec![],
            }),
        )
        .unwrap();

    let r = wait_run(&s, &id, "verdictflow done", |r| r["state"] == "done");
    assert_eq!(r["steps"][1]["verdict"]["ok"], true);
    assert!(s.proj.join("MERGED").exists());
}

/// After a loop-back the reopened review session gets the "do it again" message, not only the
/// verdict reminder.
#[test]
fn a_reopened_review_is_told_to_review_again() {
    let toml = r#"
name = "again"

[[step]]
id = "code"
agent = "fake"

[[step]]
id = "review"
agent = "reader"
verdict = true
on_fail = "code"
max_attempts = 2
"#;
    let s = setup("pa-pipe-again", "again", toml);
    std::fs::write(
        s.proj.join(".protoagent/agents.d/reader.toml"),
        "name = \"reader\"\nlaunch = \"while read l; do echo \\\"$l\\\" >> \\\"$PROTOAGENT_RUN_DIR/in.log\\\"; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "again", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let input = || {
        std::fs::read_to_string(s.proj.join(format!(".protoagent/runs/{id}/in.log")))
            .unwrap_or_default()
    };
    let stop = |a: &str| {
        conn(&s)
            .call(&protoagent_protocol::Request::Notify {
                name: a.into(),
                kind: protoagent_protocol::NotifyKind::Stop,
                message: String::new(),
                worker: false,
            })
            .unwrap();
    };

    let r = wait_run(&s, &id, "code running", |r| step_state(r, 0) == "running");
    let code = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &code).handoff(&code, None).unwrap();
    let r = wait_run(&s, &id, "review running", |r| step_state(r, 1) == "running");
    let review = r["steps"][1]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &review)
        .handoff_with_verdict(
            &review,
            None,
            Some(protoagent_protocol::HandoffVerdict {
                ok: false,
                findings: vec!["bug".into()],
                deliverables: vec![],
            }),
        )
        .unwrap();
    wait_run(&s, &id, "back to code", |r| {
        r["steps"][0]["attempt"] == 1 && step_state(r, 0) == "running"
    });
    stop(&review); // its turn ends after the verdict, as in a real session
    ctl_conn(&s, &code).handoff(&code, None).unwrap();
    wait_run(&s, &id, "review running again", |r| {
        step_state(r, 1) == "running"
    });
    wait_for("the message", T, || {
        input().contains("Do step `review` again")
    });
    std::thread::sleep(Duration::from_millis(2500));
    let got = input();
    assert!(
        !got.contains("Reminder:"),
        "no reminder in that turn: {got}"
    );
}

/// E2E: two parallel audit steps run concurrently and pass combined `{handoffs}` and `{findings}`
/// to the fan-in step in deterministic step order.
#[test]
fn parallel_group_runs_two_clients_and_aggregates_handoffs_and_findings() {
    let toml = r#"
name = "parflow"

[[step]]
id = "audit-a"
agent = "fake"
parallel = "audit"
join = "collect"
verdict = true
prompt = "Audit A"

[[step]]
id = "audit-b"
agent = "fake"
parallel = "audit"
join = "collect"
verdict = true
prompt = "Audit B"

[[step]]
id = "synth"
agent = "claude"
prompt = "Handoffs:\n{handoffs}\nFindings:\n{findings}"
"#;
    let s = setup("pa-pipe-par", "parflow", toml);
    // Built-in `claude` launch cannot be overridden from the project layer (security rule in
    // `profiles::load_all`), so place the test stub in the home `agents.d` layer.
    let home_agents = s.home.join("agents.d");
    std::fs::create_dir_all(&home_agents).unwrap();
    std::fs::write(
        home_agents.join("claude.toml"),
        "name = \"claude\"\nlaunch = \"sh -c 'sleep 100' --\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "parflow", "parallel audit", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let rd = s.proj.join(".protoagent/runs").join(&id);

    let r = wait_run(&s, &id, "both parallel running", |r| {
        step_state(r, 0) == "running" && step_state(r, 1) == "running"
    });
    let a0 = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    let a1 = r["steps"][1]["assignment"].as_str().unwrap().to_string();
    assert_ne!(a0, a1);

    // Finish step 1 first with reject -> step 2 must NOT start yet.
    std::fs::write(rd.join("handoff-audit-b.md"), "b summary\n").unwrap();
    ctl_conn(&s, &a1)
        .handoff_with_verdict(
            &a1,
            None,
            Some(protoagent_protocol::HandoffVerdict {
                ok: false,
                findings: vec!["b.rs:20 issue B".into()],
                deliverables: vec![],
            }),
        )
        .unwrap();
    let r = wait_run(&s, &id, "audit-b failed", |r| step_state(r, 1) == "failed");
    assert_eq!(step_state(&r, 2), "pending");

    // Finish step 0 second with reject -> fan-in step 2 starts with both handoffs & findings.
    std::fs::write(rd.join("handoff-audit-a.md"), "a summary\n").unwrap();
    ctl_conn(&s, &a0)
        .handoff_with_verdict(
            &a0,
            None,
            Some(protoagent_protocol::HandoffVerdict {
                ok: false,
                findings: vec!["a.rs:10 issue A".into()],
                deliverables: vec![],
            }),
        )
        .unwrap();
    let r = wait_run(&s, &id, "synth running", |r| step_state(r, 2) == "running");
    let synth_a = r["steps"][2]["assignment"].as_str().unwrap().to_string();
    let synth_saved = protoagent_core::store::read_assignment(&s.proj, &synth_a).unwrap();
    assert!(synth_saved.prompt.contains("handoff-audit-a.md"));
    assert!(synth_saved.prompt.contains("handoff-audit-b.md"));
    let pos_a = synth_saved.prompt.find("a.rs:10 issue A").unwrap();
    let pos_b = synth_saved.prompt.find("b.rs:20 issue B").unwrap();
    assert!(pos_a < pos_b, "deterministic step order required");

    ctl_conn(&s, &synth_a).handoff(&synth_a, None).unwrap();
    wait_run(&s, &id, "parflow done", |r| r["state"] == "done");
}

/// A `parallel` member that cannot be created fails alone, whether it comes first or second: the
/// other one runs, and the join resolves. A step on a node without a tunnel is such a member.
#[test]
fn a_parallel_member_that_cannot_be_created_does_not_stick_the_group() {
    let good = "[[step]]\nid = \"good\"\nagent = \"fake\"\nparallel = \"g\"\njoin = \"all_ok\"\n";
    let bad = "[[step]]\nid = \"bad\"\nrun = \"true\"\nnode = \"nowhere\"\nparallel = \"g\"\njoin = \"all_ok\"\n";
    let first = format!("name = \"first\"\n\n{bad}\n{good}");
    let second = format!("name = \"second\"\n\n{good}\n{bad}");
    let s = setup("pa-pipe-parfail", "first", &first);
    std::fs::write(s.proj.join(".protoagent/pipelines/second.toml"), second).unwrap();
    let _d = start(&s);
    for (name, bad, good) in [("first", 0, 1), ("second", 1, 0)] {
        let r = conn(&s).run_start(&s.wd, name, "t", true, false).unwrap();
        let id = r["id"].as_str().unwrap().to_string();
        let r = wait_run(&s, &id, "one failed, one running", |r| {
            step_state(r, bad) == "failed" && step_state(r, good) == "running"
        });
        assert_eq!(r["state"], "running", "{name}");
        let a = r["steps"][good]["assignment"].as_str().unwrap().to_string();
        ctl_conn(&s, &a).handoff(&a, None).unwrap();
        let r = wait_run(&s, &id, "the join", |r| r["state"] == "paused");
        assert_eq!(step_state(&r, good), "done", "{name}");
    }
}

/// `kill -9` of the daemon with a `parallel` group at work: every member of this machine gets its
/// session back, and one on another node is still polled there.
#[test]
fn every_parallel_member_survives_a_daemon_restart() {
    let toml = r#"
name = "parkill"

[[step]]
id = "a"
agent = "fake"
parallel = "g"

[[step]]
id = "b"
agent = "fake"
parallel = "g"

[[step]]
id = "c"
run = "true"
node = "mac"
parallel = "g"
"#;
    let s = setup("pa-pipe-parkill", "parkill", toml);
    let mut d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "parkill", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let before = wait_run(&s, &id, "the group at work", |r| {
        step_state(r, 0) == "running"
            && step_state(r, 1) == "running"
            && step_state(r, 2) == "failed"
    });
    d.kill9();
    // as if the node had taken its step; it is away now, which a step outlives for 2 min
    let sent = serde_json::json!({ "top": s.wd, "head": "", "snapshot": "", "applied": false });
    std::fs::create_dir_all(s.home.join("steps-sent")).unwrap();
    std::fs::write(s.home.join("steps-sent/t1.json"), sent.to_string()).unwrap();
    let path = run_json(&s, &id);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["steps"][2] = serde_json::json!({
        "attempt": 0, "state": "running", "assignment": "mac:t1",
        "since": v["steps"][0]["since"],
    });
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();

    let _d = start(&s);
    let assignment = |i: usize| before["steps"][i]["assignment"].as_str().unwrap();
    wait_for("both sessions up", T, || {
        session_running(&s, assignment(0)) && session_running(&s, assignment(1))
    });
    // a tick fails a step whose session is down
    std::thread::sleep(Duration::from_millis(2500));
    let r = run(&s, &id);
    for i in 0..3 {
        assert_eq!(step_state(&r, i), "running", "step {i}: {r}");
    }
    assert_eq!(r["steps"][1]["assignment"], assignment(1));
}

/// Each `parallel` member has its own reminders, one per turn, and closes from its own fresh
/// handoff file.
#[test]
fn every_parallel_member_gets_reminders_and_auto_handoff() {
    let toml = r#"
name = "paridle"

[[step]]
id = "a"
agent = "reader"
parallel = "g"

[[step]]
id = "b"
agent = "reader"
parallel = "g"
verdict = true

[[step]]
id = "c"
agent = "reader"
parallel = "g"
"#;
    let s = setup("pa-pipe-paridle", "paridle", toml);
    std::fs::write(
        s.proj.join(".protoagent/agents.d/reader.toml"),
        "name = \"reader\"\nlaunch = \"while read l; do echo \\\"$l\\\" >> \\\"$PROTOAGENT_RUN_DIR/in-$PROTOAGENT_STEP.log\\\"; done\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "paridle", "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let rd = s.proj.join(".protoagent/runs").join(&id);
    let r = wait_run(&s, &id, "all running", |r| {
        (0..3).all(|i| step_state(r, i) == "running")
    });
    let reminders = |step: &str| {
        std::fs::read_to_string(rd.join(format!("in-{step}.log")))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("Reminder:"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    std::fs::write(rd.join("handoff-c.md"), "done without calling cli\n").unwrap();
    for i in 0..3 {
        conn(&s)
            .call(&protoagent_protocol::Request::Notify {
                name: r["steps"][i]["assignment"].as_str().unwrap().into(),
                kind: protoagent_protocol::NotifyKind::Stop,
                message: String::new(),
                worker: false,
            })
            .unwrap();
    }
    wait_run(&s, &id, "c closes from its file", |r| {
        step_state(r, 2) == "done"
    });
    wait_for("a reminder for each", T, || {
        !reminders("a").is_empty() && !reminders("b").is_empty()
    });
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!((reminders("a").len(), reminders("b").len()), (1, 1));
    assert!(reminders("a")[0].contains("handoff-a.md"));
    assert!(reminders("b")[0].contains("--verdict ok"));
    let r = run(&s, &id);
    assert_eq!(
        (step_state(&r, 0), step_state(&r, 1)),
        ("running", "running")
    );
}

/// A finished run replays from its second step: the first keeps its work and its handoff, the
/// second and third run again. An unfinished range and a running run are refused with a reason.
#[test]
fn a_finished_run_replays_from_a_step() {
    let toml = r#"
name = "rep"

[[step]]
id = "a"
run = "echo a >> log; echo h > \"$PROTOAGENT_RUN_DIR/handoff-a.md\""

[[step]]
id = "b"
run = "echo b >> log; test ! -e \"$PROTOAGENT_RUN_DIR/handoff-b.md\" && echo h > \"$PROTOAGENT_RUN_DIR/handoff-b.md\""

[[step]]
id = "ok"
gate = "Ship it?"
"#;
    let s = setup("pa-pipe-replay", "rep", toml);
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "rep", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    wait_run(&s, &id, "gate", |r| step_state(r, 2) == "gate");
    let e = conn(&s).run_replay(&s.wd, &id, 1, "").unwrap_err();
    assert!(format!("{e:#}").contains("still running"), "{e:#}");
    conn(&s)
        .run_action(&s.wd, &id, RunVerb::Approve, "")
        .unwrap();
    wait_run(&s, &id, "done", |r| r["state"] == "done");

    let e = conn(&s).run_replay(&s.wd, &id, 9, "").unwrap_err();
    assert!(format!("{e:#}").contains("no step"), "{e:#}");
    conn(&s).run_replay(&s.wd, &id, 1, "").unwrap();
    // step b fails unless its old handoff was cleared
    wait_run(&s, &id, "gate again", |r| {
        r["state"] == "running" && step_state(r, 2) == "gate"
    });
    let log = std::fs::read_to_string(s.proj.join("log")).unwrap();
    assert_eq!(log, "a\nb\nb\n");
    let runs_json = std::fs::read_to_string(s.home.join("runs.json")).unwrap();
    assert!(runs_json.contains(&id), "the run is live again");
}

/// A replay from a paused run whose agent is still at work: the old session goes down first,
/// then the step opens again as a new process. The feedback file has the user's text.
#[test]
fn replay_of_a_live_step_stops_its_session_first() {
    let toml = "name = \"live\"\n\n[[step]]\nid = \"code\"\nagent = \"fake\"\n";
    let s = setup("pa-pipe-replay-live", "live", toml);
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "live", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    let pid = |s: &Setup| {
        let list = conn(s).list().unwrap();
        list.iter()
            .find(|x| x.name == a)
            .map(|x| x.pid)
            .unwrap_or(0)
    };
    let old = pid(&s);
    assert!(old > 0);
    conn(&s).run_action(&s.wd, &id, RunVerb::Pause, "").unwrap();
    wait_run(&s, &id, "paused", |r| r["state"] == "paused");
    conn(&s)
        .run_replay(&s.wd, &id, 0, "src/a.rs:3 leak")
        .unwrap();
    wait_run(&s, &id, "running again", |r| step_state(r, 0) == "running");
    let new = pid(&s);
    assert!(new > 0 && new != old, "{old} → {new}");
    let file = s
        .proj
        .join(".protoagent/runs")
        .join(&id)
        .join("feedback-code-1.md");
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("src/a.rs:3 leak"), "{text}");
}

/// The old session reports its last turn only as the end of the run stops it, after the replay was
/// asked for: that cost is in the total but not in the new `max_usd` allowance. What the replayed
/// step spends then trips the limit.
#[test]
fn a_late_cost_of_the_earlier_pass_does_not_trip_a_replay() {
    let toml = r#"
name = "late"
max_usd = 1.0

[[step]]
id = "code"
agent = "claude-fake"
headless = true
"#;
    let s = setup("pa-pipe-late", "late", toml);
    // the first line a headless session gets is `initialize`, not a message.
    // first process: $0.80, and $1.70 as it is stopped; the second goes on from there
    let agent = r#"say() { printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":%s,"num_turns":1,"duration_ms":5}\n' "$1"; }
prompt() { while read -r l; do case "$l" in *'"type":"user"'*) return ;; esac; done; }
if [ ! -e first ]; then
  touch first
  trap 'say 1.7; exit 0' TERM
  prompt
  say 0.8
  while :; do sleep 0.1; done
fi
prompt
say 2.2
while [ ! -e go ]; do sleep 0.1; done
say 3.0
exec sleep 100
"#;
    std::fs::write(s.proj.join("agent.sh"), agent).unwrap();
    std::fs::write(
        s.proj.join(".protoagent/agents.d/claude-fake.toml"),
        "name = \"claude-fake\"\nlaunch = \"sh agent.sh\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "late", "t", true, true).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let cost = |r: &Value| r["steps"][0]["spend"]["cost_usd"].as_f64().unwrap_or(0.0);
    let r = wait_run(&s, &id, "first cost", |r| cost(r) == 0.8);
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &a).handoff(&a, None).unwrap();
    wait_run(&s, &id, "done", |r| r["state"] == "done");
    conn(&s).run_replay(&s.wd, &id, 0, "").unwrap();

    let r = wait_run(&s, &id, "cost of the replay", |r| cost(r) > 2.1);
    assert_eq!(r["state"], "running", "{r}");
    assert!(
        (r["replay_base_usd"].as_f64().unwrap() - 1.7).abs() < 1e-9,
        "{r}"
    );
    assert!(r.get("replay_stale").is_none(), "{r}");
    std::fs::write(s.proj.join("go"), "").unwrap();
    let r = wait_run(&s, &id, "failed", |r| r["state"] == "failed");
    let last = r["history"].as_array().unwrap().last().unwrap();
    assert_eq!(last["detail"], "run cost $1.30 exceeded max_usd $1.00");
}

/// The step handed off in the middle of a turn and its session is still at work when the replay
/// opens the step again: that turn's cost belongs to the earlier pass.
#[test]
fn a_turn_that_outlives_a_replay_does_not_trip_it() {
    let toml = r#"
name = "alive"
max_usd = 1.0

[[step]]
id = "code"
agent = "claude-fake"
headless = true

[[step]]
id = "ok"
gate = "Ship it?"
"#;
    let s = setup("pa-pipe-alive", "alive", toml);
    let agent = r#"say() { printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":%s,"num_turns":1,"duration_ms":5}\n' "$1"; }
prompt() { while read -r l; do case "$l" in *'"type":"user"'*) return ;; esac; done; }
prompt
while [ ! -e go ]; do sleep 0.1; done
say 1.7
prompt
say 2.2
exec sleep 100
"#;
    std::fs::write(s.proj.join("agent.sh"), agent).unwrap();
    std::fs::write(
        s.proj.join(".protoagent/agents.d/claude-fake.toml"),
        "name = \"claude-fake\"\nlaunch = \"sh agent.sh\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "alive", "t", true, true).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "running", |r| step_state(r, 0) == "running");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &a).handoff(&a, None).unwrap();
    wait_run(&s, &id, "gate", |r| step_state(r, 1) == "gate");
    conn(&s).run_action(&s.wd, &id, RunVerb::Pause, "").unwrap();
    wait_run(&s, &id, "paused", |r| r["state"] == "paused");
    conn(&s).run_replay(&s.wd, &id, 0, "").unwrap();
    wait_run(&s, &id, "open again", |r| step_state(r, 0) == "running");
    std::fs::write(s.proj.join("go"), "").unwrap();
    let r = wait_run(&s, &id, "cost of the replay", |r| {
        r["steps"][0]["spend"]["cost_usd"].as_f64() > Some(2.1)
    });
    assert_eq!(r["state"], "running", "{r}");
    assert!(
        (r["replay_base_usd"].as_f64().unwrap() - 1.7).abs() < 1e-9,
        "{r}"
    );
}

/// The cost a headless step reports at the end of a turn lands in run.json and trips `max_usd`:
/// the run fails with the reason and its session stops.
#[test]
fn max_usd_stops_a_headless_run() {
    let toml = r#"
name = "budget"
max_usd = 1.0

[[step]]
id = "code"
agent = "claude-fake"
headless = true
"#;
    let s = setup("pa-pipe-budget", "budget", toml);
    let line = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":1.5,"num_turns":1,"duration_ms":5}"#;
    std::fs::write(
        s.proj.join("agent.sh"),
        format!("read -r _\nprintf '%s\\n' '{line}'\nexec sleep 100\n"),
    )
    .unwrap();
    // its own name: a project profile named like a builtin keeps the builtin's command, and the
    // test would start the real CLI
    std::fs::write(
        s.proj.join(".protoagent/agents.d/claude-fake.toml"),
        "name = \"claude-fake\"\nlaunch = \"sh agent.sh\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let _d = start(&s);
    let r = conn(&s)
        .run_start(&s.wd, "budget", "t", true, true)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let r = wait_run(&s, &id, "failed", |r| r["state"] == "failed");
    assert_eq!(r["steps"][0]["spend"]["cost_usd"], 1.5, "{r}");
    let last = r["history"].as_array().unwrap().last().unwrap();
    assert_eq!(last["detail"], "run cost $1.50 exceeded max_usd $1.00");
    let a = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    wait_for("the session stops", T, || !session_running(&s, &a));
}

/// Starts `pipeline` and waits until the run is done.
fn run_to_done(s: &Setup, pipeline: &str) -> Value {
    let r = conn(s)
        .run_start(&s.wd, pipeline, "t", true, false)
        .unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    wait_run(s, &id, "done", |r| r["state"] == "done")
}

fn cached_from(r: &Value, step: &str) -> Option<String> {
    let h = r["history"].as_array().unwrap().iter();
    h.filter(|h| h["step"] == step && h["event"] == "cached")
        .map(|h| h["detail"].as_str().unwrap().to_string())
        .next()
}

/// A `cacheable` step that passed is closed from the cache by the next run on the same tree,
/// without a session; a replay runs it, and so does an edited script.
#[test]
fn cacheable_step_is_reused_until_its_script_changes() {
    let toml = r#"
name = "cached"

[[step]]
id = "gate"
run = "sh .protoagent/steps/gate.sh"
cacheable = true

[[step]]
id = "end"
run = "true"
requires = ["gate"]
"#;
    let s = setup("pa-pipe-cache", "cached", toml);
    let pa = s.proj.join(".protoagent");
    // as written before the cache existed: git sees the cache file; `steps/` is out of the tree,
    // so the script below changes the key by its text alone
    std::fs::write(
        pa.join(".gitignore"),
        "/assignments/\n/runs/\n/steps/\n*.tmp.*\n",
    )
    .unwrap();
    let count = pa.join("runs/count");
    let script = format!("echo x >> {}\n", count.display());
    std::fs::write(pa.join("steps/gate.sh"), &script).unwrap();
    init_git_repo(&s.proj);
    let _d = start(&s);
    let ran = || std::fs::read_to_string(&count).unwrap().lines().count();

    let first = run_to_done(&s, "cached");
    assert_eq!(cached_from(&first, "gate"), None);
    assert!(pa.join("step-cache.json").exists());
    let first_id = first["id"].as_str().unwrap();

    let second = run_to_done(&s, "cached");
    let second_id = second["id"].as_str().unwrap();
    assert_eq!(
        first["tree"], second["tree"],
        "the cache is not in the tree"
    );
    assert_eq!(
        cached_from(&second, "gate"),
        Some(format!("from run {first_id}"))
    );
    assert_eq!(ran(), 1, "the script did not run again");
    assert!(second["steps"][0]["assignment"].is_null(), "{second}");
    assert_eq!(second["steps"][0]["tree"], second["tree"]);
    let gate = format!("cached·{}: gate", &second_id[..4]);
    assert_eq!(sessions_named(&s, second_id, &gate).0, 0, "no assignment");

    // the user asks for the step itself: it runs
    conn(&s).run_replay(&s.wd, second_id, 0, "").unwrap();
    wait_run(&s, second_id, "replayed", |r| {
        r["state"] == "done" && r["steps"][0]["assignment"].is_string()
    });
    assert_eq!(ran(), 2);

    std::fs::write(pa.join("steps/gate.sh"), format!("{script}# edited\n")).unwrap();
    let third = run_to_done(&s, "cached");
    assert_eq!(third["tree"], first["tree"]);
    assert_eq!(cached_from(&third, "gate"), None);
    assert_eq!(ran(), 3);
}

/// A return that changed no file does not run a `cacheable` gate again; the gate's unverified
/// checks stay with the reused pass and reach the later steps (a NUL in the report does not stop
/// them from starting), and a handoff sent after its step closed is refused.
#[test]
fn a_return_reuses_the_gate_and_keeps_its_unverified_checks() {
    let toml = r#"
name = "loop"

[[step]]
id = "code"
agent = "fake"

[[step]]
id = "gate"
run = "echo x >> .protoagent/runs/count; printf 'net:\\000skipped\\n' > \"$PROTOAGENT_RUN_DIR/unverified-gate.txt\""
cacheable = true

[[step]]
id = "review"
agent = "fake"
verdict = true
requires = ["gate"]
on_fail = "code"

[[step]]
id = "end"
run = "printf '%s' \"$PROTOAGENT_UNVERIFIED\" > \"$PROTOAGENT_RUN_DIR/seen\""
requires = ["gate", "review"]
"#;
    let s = setup("pa-pipe-loop-cache", "loop", toml);
    init_git_repo(&s.proj);
    let _d = start(&s);
    let r = conn(&s).run_start(&s.wd, "loop", "t", true, false).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    let verdict = |ok: bool| {
        Some(protoagent_protocol::HandoffVerdict {
            ok,
            findings: if ok { vec![] } else { vec!["bug".into()] },
            deliverables: vec![],
        })
    };
    let r = wait_run(&s, &id, "code running", |r| step_state(r, 0) == "running");
    let code = r["steps"][0]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &code).handoff(&code, None).unwrap();
    let r = wait_run(&s, &id, "review running", |r| step_state(r, 2) == "running");
    assert_eq!(r["steps"][1]["unverified"][0], "net: skipped");
    let review = r["steps"][2]["assignment"].as_str().unwrap().to_string();
    let mut ctl = ctl_conn(&s, &review);
    ctl.handoff_with_verdict(&review, None, verdict(false))
        .unwrap();
    wait_run(&s, &id, "back to code", |r| {
        r["steps"][0]["attempt"] == 1 && step_state(r, 0) == "running"
    });
    let late = ctl.handoff_with_verdict(&review, None, verdict(false));
    let late = format!("{:#}", late.expect_err("the review is not running"));
    assert!(late.contains("step `review` is not running"), "{late}");
    assert!(late.contains("at step `code`"), "{late}");

    ctl_conn(&s, &code).handoff(&code, None).unwrap();
    let r = wait_run(&s, &id, "review again", |r| step_state(r, 2) == "running");
    assert_eq!(cached_from(&r, "gate"), Some(format!("from run {id}")));
    assert_eq!(r["steps"][1]["unverified"][0], "net: skipped");
    ctl.handoff_with_verdict(&review, None, verdict(true))
        .unwrap();
    wait_run(&s, &id, "done", |r| r["state"] == "done");
    let count = std::fs::read_to_string(s.proj.join(".protoagent/runs/count")).unwrap();
    assert_eq!(count.lines().count(), 1, "the gate ran once");
    let seen = std::fs::read_to_string(s.proj.join(format!(".protoagent/runs/{id}/seen")));
    assert_eq!(seen.unwrap(), "gate: net: skipped");
}

/// A step that changes the tree is not cached: a hit would lose its changes.
#[test]
fn cacheable_step_that_edits_the_tree_runs_every_time() {
    let toml = r#"
name = "gen"

[[step]]
id = "gen"
run = "echo x >> out.txt"
cacheable = true
"#;
    let s = setup("pa-pipe-cache-gen", "gen", toml);
    init_git_repo(&s.proj);
    let _d = start(&s);
    for n in 1..=2 {
        assert_eq!(cached_from(&run_to_done(&s, "gen"), "gen"), None);
        let out = std::fs::read_to_string(s.proj.join("out.txt")).unwrap();
        assert_eq!(out.lines().count(), n);
    }
}

/// The cache works, and the tree stays known, with the `.gitignore` the daemon writes (it ignores
/// the cache file) and in a repository that ignores `.protoagent/` as a whole.
#[test]
fn cacheable_step_is_reused_when_git_ignores_the_cache_file() {
    let toml = r#"
name = "ign"

[[step]]
id = "gate"
run = "echo x >> .protoagent/runs/count"
cacheable = true
"#;
    for root_ignore in ["", ".protoagent/\n"] {
        let s = setup("pa-pipe-cache-ign", "ign", toml);
        std::fs::write(s.proj.join(".gitignore"), root_ignore).unwrap();
        init_git_repo(&s.proj);
        let _d = start(&s);
        let first = run_to_done(&s, "ign");
        let own = std::fs::read_to_string(s.proj.join(".protoagent/.gitignore")).unwrap();
        assert!(own.contains("/step-cache.json"), "{own}");
        let second = run_to_done(&s, "ign");
        assert!(!second["tree"].as_str().unwrap_or("").is_empty());
        assert_eq!(first["tree"], second["tree"]);
        let from = format!("from run {}", first["id"].as_str().unwrap());
        assert_eq!(cached_from(&second, "gate"), Some(from), "{root_ignore:?}");
        let count = std::fs::read_to_string(s.proj.join(".protoagent/runs/count")).unwrap();
        assert_eq!(count.lines().count(), 1);
    }
}

fn write_mock_acp_profile(
    proj: &std::path::Path,
    name: &str,
    script_path: &std::path::Path,
    extra_acp: &str,
) {
    let toml = format!(
        "name = \"{name}\"\nfamily = \"acp\"\nlaunch = \"python3 {script}\"\nsandbox = false\n\n[detect]\nkind = \"none\"\n\n[acp]\n{extra_acp}\n",
        script = script_path.display()
    );
    std::fs::write(
        proj.join(".protoagent/agents.d")
            .join(format!("{name}.toml")),
        toml,
    )
    .unwrap();
}

fn write_py(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    let full = format!("{}\n{body}", py_preamble());
    std::fs::write(&p, full).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
    }
    p
}

fn py_preamble() -> String {
    format!(
        r#"#!/usr/bin/env python3
import json, os, socket, struct, sys, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def _write_frame(sock, obj):
    body = json.dumps(obj).encode()
    sock.sendall(struct.pack("<IB", len(body), 0) + body)

def _recv_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise RuntimeError("socket closed")
        buf.extend(chunk)
    return bytes(buf)

def _read_frame(sock):
    length, _flags = struct.unpack("<IB", _recv_exact(sock, 5))
    return json.loads(_recv_exact(sock, length).decode())

def do_handoff(verdict=None):
    sock_path = os.environ["PROTOAGENT_CTL"]
    sess = os.environ["PROTOAGENT_SESSION"]
    req = {{"id": 1, "action": "handoff", "name": sess}}
    if verdict is not None:
        req["verdict"] = verdict
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.connect(sock_path)
        _write_frame(s, {{"proto": {proto}, "client": "mock-acp"}})
        ack = _read_frame(s)
        assert ack.get("ok") is not False, ack
        _write_frame(s, req)
        resp = _read_frame(s)
        assert resp.get("ok") is True, resp

def log_line(path, text):
    with open(path, "a") as f:
        f.write(text + "\n")
"#,
        proto = protoagent_protocol::PROTO_VERSION
    )
}

#[test]
fn wave3b_max_concurrent_agents_throttles_agent_without_starving_shell() {
    let toml = r#"
name = "conc"
max_concurrent_agents = 1

[[step]]
id = "a1"
agent = "fake"
headless = false
parallel = "g"

[[step]]
id = "sh1"
run = "echo ok > sh1-ran"
parallel = "g"

[[step]]
id = "a2"
agent = "fake"
headless = false
parallel = "g"
"#;
    let s = setup("w3b-conc", "conc", toml);
    let _d = start(&s);
    let started_run = conn(&s)
        .run_start(&s.wd, "conc", "test concurrency", true, false)
        .unwrap();
    let id = started_run["id"].as_str().unwrap().to_string();

    // First agent runs AND shell completes while second agent waits in `starting`.
    let mid = wait_run(&s, &id, "a1 running and sh1 done", |r| {
        step_state(r, 0) == "running" && step_state(r, 1) == "done"
    });
    assert_eq!(step_state(&mid, 2), "starting", "{mid}");
    assert!(s.proj.join("sh1-ran").exists());
    // Give the engine several ticks to prove a2 stays throttled.
    std::thread::sleep(Duration::from_millis(400));
    let still = run(&s, &id);
    assert_eq!(step_state(&still, 2), "starting", "{still}");

    // Hand off a1 -> a2 acquires the freed slot and runs to completion.
    let a1 = still["steps"][0]["assignment"]
        .as_str()
        .unwrap()
        .to_string();
    ctl_conn(&s, &a1).handoff(&a1, None).unwrap();
    let next = wait_run(&s, &id, "a2 running after a1 handoff", |r| {
        step_state(r, 2) == "running"
    });
    let a2 = next["steps"][2]["assignment"].as_str().unwrap().to_string();
    ctl_conn(&s, &a2).handoff(&a2, None).unwrap();
    let done = wait_run(&s, &id, "conc done", |r| r["state"] == "done");
    assert_eq!(done["state"], "done");
}

#[test]
fn wave3b_required_mcp_transports_fail_fast_preflight_and_post_initialize() {
    let toml_drop = r#"
name = "mcp-drop"
[[step]]
id = "s"
agent = "dropper"
required_mcp_transports = ["stdio"]
"#;
    let s = setup("w3b-mcp-drop", "mcp-drop", toml_drop);
    let noop_py = write_py(&s.home, "noop.py", "");
    write_mock_acp_profile(&s.proj, "dropper", &noop_py, "drops_mcp_servers = true\n");
    let _d = start(&s);
    let err = conn(&s)
        .run_start(&s.wd, "mcp-drop", "t", true, true)
        .expect_err("must reject drops_mcp_servers at run_start");
    assert!(err.to_string().contains("drops mcpServers"), "{err:#}");
    let runs_dir = s.proj.join(".protoagent/runs");
    assert!(
        !runs_dir.exists() || std::fs::read_dir(&runs_dir).unwrap().count() == 0,
        "must not create run_dir on preflight failure"
    );

    // Post-initialize check: profile does not declare supported_mcp_transports, so it passes
    // preflight, then mock advertises mcpCapabilities: { http: false }.
    let trace = s.home.join("mcp-trace.log");
    let py = write_py(
        &s.home,
        "no_http.py",
        &format!(
            r#"
TRACE = {trace:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    log_line(TRACE, str(method))
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"mcpCapabilities":{{"http":False}}}}}}}})
"#,
            trace = trace.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "no-http", &py, "");
    std::fs::write(
        s.proj.join(".protoagent/pipelines/mcp-init.toml"),
        "name = \"mcp-init\"\n[[step]]\nid = \"s\"\nagent = \"no-http\"\nrequired_mcp_transports = [\"http\"]\n",
    )
    .unwrap();
    let started = conn(&s)
        .run_start(&s.wd, "mcp-init", "t", true, true)
        .unwrap();
    let id = started["id"].as_str().unwrap().to_string();
    let paused = wait_run(&s, &id, "paused on mcp post-init", |r| {
        r["state"] == "paused"
    });
    let reason = paused["steps"][0]["reason"].as_str().unwrap_or("");
    assert!(reason.contains("protocol_fatal"), "{paused}");
    let traced = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        !traced.contains("session/new"),
        "must not open session: {traced}"
    );

    // Retry after post-initialize MCP block must re-pause cleanly with protocol_fatal (not hang).
    conn(&s).run_action(&s.wd, &id, RunVerb::Retry, "").unwrap();
    let paused_again = wait_run(&s, &id, "re-paused on mcp post-init retry", |r| {
        r["state"] == "paused"
            && r["history"]
                .as_array()
                .is_some_and(|h| h.iter().filter(|e| e["event"] == "paused").count() >= 2)
    });
    assert!(
        paused_again["steps"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("protocol_fatal"),
        "{paused_again}"
    );
    let traced = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(
        !traced.contains("session/new"),
        "retry must not open session: {traced}"
    );

    // Even if a stubborn MCP-blocked ACP process ignores stdin EOF and stays alive, Retry must
    // still re-pause cleanly via ProtocolFatal on the refused prompt instead of timing out.
    let stubborn_py = write_py(
        &s.home,
        "no_http_stubborn.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{"mcpCapabilities":{"http":False}}}})
        break
time.sleep(30)
"#,
    );
    write_mock_acp_profile(&s.proj, "no-http-stubborn", &stubborn_py, "");
    std::fs::write(
        s.proj.join(".protoagent/pipelines/mcp-stubborn.toml"),
        "name = \"mcp-stubborn\"\n[[step]]\nid = \"s\"\nagent = \"no-http-stubborn\"\nrequired_mcp_transports = [\"http\"]\n",
    )
    .unwrap();
    let started_s = conn(&s)
        .run_start(&s.wd, "mcp-stubborn", "t", true, true)
        .unwrap();
    let id_s = started_s["id"].as_str().unwrap().to_string();
    let p1 = wait_run(&s, &id_s, "stubborn paused on mcp post-init", |r| {
        r["state"] == "paused"
    });
    assert!(
        p1["steps"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("protocol_fatal"),
        "{p1}"
    );
    conn(&s)
        .run_action(&s.wd, &id_s, RunVerb::Retry, "")
        .unwrap();
    let p2 = wait_run(&s, &id_s, "stubborn re-paused on retry", |r| {
        r["state"] == "paused"
            && r["history"]
                .as_array()
                .is_some_and(|h| h.iter().filter(|e| e["event"] == "paused").count() >= 2)
    });
    assert!(
        p2["steps"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("protocol_fatal"),
        "{p2}"
    );
}

#[test]
fn wave3b_mock_acp_rate_limit_fallback_and_context_overflow() {
    let s = setup(
        "w3b-acp-err",
        "rl-ok",
        "name=\"rl-ok\"\n[[step]]\nid=\"s\"\nagent=\"rl\"\n",
    );
    // RateLimit: fails once with retry after 1s, then succeeds on retry.
    let rl_state = s.home.join("rl-count");
    let rl_py = write_py(
        &s.home,
        "rl.py",
        &format!(
            r#"
COUNT = {count:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"rl-1"}}}})
    elif method == "session/prompt":
        n = int(open(COUNT).read()) if os.path.exists(COUNT) else 0
        open(COUNT, "w").write(str(n + 1))
        if n == 0:
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32603,"message":"429 rate limit exceeded, retry after 1s"}}}})
        else:
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            count = rl_state.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "rl", &rl_py, "");

    // Always rate-limited -> exhausts retries and pauses bypassing on_fail.
    let rl_bad_py = write_py(
        &s.home,
        "rl_bad.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"rl-bad"}})
    elif method == "session/prompt":
        send({"jsonrpc":"2.0","id":mid,"error":{"code":-32603,"message":"429 rate limit exceeded, retry after 1s"}})
"#,
    );
    write_mock_acp_profile(&s.proj, "rl-bad", &rl_bad_py, "");

    // Overloaded primary + healthy fallback.
    let ov_py = write_py(
        &s.home,
        "ov.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"ov-1"}})
    elif method == "session/prompt":
        send({"jsonrpc":"2.0","id":mid,"error":{"code":-32603,"message":"503 overloaded"}})
"#,
    );
    let ok_py = write_py(
        &s.home,
        "ok.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"ok-1"}})
    elif method == "session/prompt":
        do_handoff()
        send({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}})
"#,
    );
    write_mock_acp_profile(&s.proj, "ov", &ov_py, "");
    write_mock_acp_profile(&s.proj, "ok-agent", &ok_py, "");

    // ContextOverflow with compact capability.
    let compact_flag = s.home.join("compacted");
    let ctx_compact_py = write_py(
        &s.home,
        "ctx_compact.py",
        &format!(
            r#"
FLAG = {flag:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"sessionCapabilities":{{"compaction":{{}}}}}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"cc-1"}}}})
    elif method == "session/compact":
        open(FLAG, "w").write("1")
        send({{"jsonrpc":"2.0","id":mid,"result":{{"beforeTokens":9000,"afterTokens":1000}}}})
    elif method == "session/prompt":
        if not os.path.exists(FLAG):
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32603,"message":"maximum context length exceeded"}}}})
        else:
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            flag = compact_flag.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "ctx-compact", &ctx_compact_py, "");

    // ContextOverflow without compact capability -> context-<step>.md restart stripping ThoughtDelta.
    let ctx_ho_py = write_py(
        &s.home,
        "ctx_ho.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"ch-1"}})
    elif method == "session/prompt":
        text = json.dumps(msg.get("params", {}))
        if "context-s.md" in text:
            do_handoff()
            send({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}})
        else:
            send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ch-1","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"SECRET_THOUGHT_XYZ"}}}})
            send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ch-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Partial work complete"}}}})
            send({"jsonrpc":"2.0","id":mid,"error":{"code":-32603,"message":"maximum context length exceeded"}})
"#,
    );
    write_mock_acp_profile(&s.proj, "ctx-ho", &ctx_ho_py, "");

    let pdir = s.proj.join(".protoagent/pipelines");
    std::fs::write(
        pdir.join("rl-bad.toml"),
        "name=\"rl-bad\"\n[[step]]\nid=\"p0\"\nrun=\"true\"\n[[step]]\nid=\"s\"\nagent=\"rl-bad\"\non_fail=\"p0\"\n",
    )
    .unwrap();
    std::fs::write(
        pdir.join("ov-fb.toml"),
        "name=\"ov-fb\"\n[[step]]\nid=\"s\"\nagent=\"ov\"\nfallback_agent=\"ok-agent\"\n",
    )
    .unwrap();
    std::fs::write(
        pdir.join("ov-pause.toml"),
        "name=\"ov-pause\"\n[[step]]\nid=\"p0\"\nrun=\"true\"\n[[step]]\nid=\"s\"\nagent=\"ov\"\non_fail=\"p0\"\n",
    )
    .unwrap();
    std::fs::write(
        pdir.join("ctx-compact.toml"),
        "name=\"ctx-compact\"\n[[step]]\nid=\"s\"\nagent=\"ctx-compact\"\n",
    )
    .unwrap();
    std::fs::write(
        pdir.join("ctx-ho.toml"),
        "name=\"ctx-ho\"\n[[step]]\nid=\"s\"\nagent=\"ctx-ho\"\n",
    )
    .unwrap();

    let _d = start(&s);

    // 1. RateLimit retry & success.
    let r = conn(&s).run_start(&s.wd, "rl-ok", "t", true, true).unwrap();
    let done = wait_run(&s, r["id"].as_str().unwrap(), "rl-ok done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done["steps"][0]["rate_limit_retries"], 1, "{done}");

    // 2. RateLimit exhaustion pauses bypassing on_fail.
    let r = conn(&s)
        .run_start(&s.wd, "rl-bad", "t", true, true)
        .unwrap();
    let paused = wait_run(&s, r["id"].as_str().unwrap(), "rl-bad paused", |r| {
        r["state"] == "paused"
    });
    assert_eq!(paused["cursor"], 1, "{paused}");
    assert_eq!(paused["steps"][1]["rate_limit_retries"], 3, "{paused}");

    // 3. ProviderOverloaded switches to fallback_agent.
    let r = conn(&s).run_start(&s.wd, "ov-fb", "t", true, true).unwrap();
    let done = wait_run(&s, r["id"].as_str().unwrap(), "ov-fb done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done["steps"][0]["fallback_used"], true, "{done}");

    // 4. ProviderOverloaded without fallback pauses bypassing on_fail.
    let r = conn(&s)
        .run_start(&s.wd, "ov-pause", "t", true, true)
        .unwrap();
    let paused = wait_run(&s, r["id"].as_str().unwrap(), "ov-pause paused", |r| {
        r["state"] == "paused"
    });
    assert_eq!(paused["cursor"], 1, "{paused}");

    // 5. ContextOverflow triggers session/compact.
    let r = conn(&s)
        .run_start(&s.wd, "ctx-compact", "t", true, true)
        .unwrap();
    let done = wait_run(&s, r["id"].as_str().unwrap(), "ctx-compact done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done["steps"][0]["overflow_recovered"], true, "{done}");
    assert!(compact_flag.exists());

    // 6. ContextOverflow without compact writes context-s.md (stripping ThoughtDelta) and restarts.
    let r = conn(&s)
        .run_start(&s.wd, "ctx-ho", "t", true, true)
        .unwrap();
    let rid = r["id"].as_str().unwrap().to_string();
    let done = wait_run(&s, &rid, "ctx-ho done", |r| r["state"] == "done");
    assert_eq!(done["steps"][0]["overflow_recovered"], true, "{done}");
    let cf = s
        .proj
        .join(".protoagent/runs")
        .join(&rid)
        .join("context-s.md");
    let body = std::fs::read_to_string(&cf).expect("context-s.md");
    assert!(body.contains("Partial work complete"), "{body}");
    assert!(!body.contains("SECRET_THOUGHT_XYZ"), "{body}");
}

#[test]
fn wave3b_mock_acp_auth_and_loop_aborted_bypass_on_fail() {
    let s = setup(
        "w3b-term",
        "auth",
        "name=\"auth\"\n[[step]]\nid=\"p0\"\nrun=\"true\"\n[[step]]\nid=\"s\"\nagent=\"auth-ag\"\non_fail=\"p0\"\n",
    );
    let auth_py = write_py(
        &s.home,
        "auth.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"au-1"}})
    elif method == "session/prompt":
        send({"jsonrpc":"2.0","id":mid,"error":{"code":-32000,"message":"unauthorized: please login"}})
"#,
    );
    let loop_py = write_py(
        &s.home,
        "loop.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"lp-1"}})
    elif method == "session/prompt":
        for i in range(4):
            send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"lp-1","update":{"sessionUpdate":"tool_call","toolCallId":f"t{i}","title":"cargo test","kind":"execute","rawInput":{"cmd":"cargo test"}}}})
            send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"lp-1","update":{"sessionUpdate":"tool_call_update","toolCallId":f"t{i}","status":"failed","rawOutput":"boom failed"}}})
        time.sleep(0.3)
        send({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"cancelled"}})
"#,
    );
    write_mock_acp_profile(&s.proj, "auth-ag", &auth_py, "");
    write_mock_acp_profile(&s.proj, "loop-ag", &loop_py, "");
    std::fs::write(
        s.proj.join(".protoagent/pipelines/loop.toml"),
        "name=\"loop\"\n[[step]]\nid=\"p0\"\nrun=\"true\"\n[[step]]\nid=\"s\"\nagent=\"loop-ag\"\non_fail=\"p0\"\n",
    )
    .unwrap();
    let _d = start(&s);

    let r = conn(&s).run_start(&s.wd, "auth", "t", true, true).unwrap();
    let paused = wait_run(&s, r["id"].as_str().unwrap(), "auth paused", |r| {
        r["state"] == "paused"
    });
    assert_eq!(paused["cursor"], 1, "{paused}");
    assert!(
        paused["steps"][1]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("auth:"),
        "{paused}"
    );

    let r = conn(&s).run_start(&s.wd, "loop", "t", true, true).unwrap();
    let paused = wait_run(&s, r["id"].as_str().unwrap(), "loop paused", |r| {
        r["state"] == "paused"
    });
    assert_eq!(paused["cursor"], 1, "{paused}");
    assert!(
        paused["steps"][1]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("loop_aborted"),
        "{paused}"
    );
}

#[test]
fn wave3b_cross_agent_portable_handoff_and_verdict_deliverables() {
    let toml = r#"
name = "ph"
[[step]]
id = "step1"
agent = "ag1"
verdict = true

[[step]]
id = "step2"
agent = "ag2"
context = "handoff:step1"
handoff_max_bytes = 512
"#;
    let s = setup("w3b-ph", "ph", toml);
    let sha = "a".repeat(64);
    let ag1_py = write_py(
        &s.home,
        "ag1.py",
        &format!(
            r#"
SHA = {sha:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"ag1-1"}}}})
    elif method == "session/prompt":
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"ag1-1","update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"INTERNAL_REASONING_999"}}}}}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"ag1-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"deliverable-content-" * 100}}}}}}}})
        do_handoff({{
            "ok": True,
            "findings": [],
            "deliverables": [{{
                "kind": "report",
                "label": "Audit summary",
                "path": "docs/audit.md",
                "summary": "All checks green",
                "sha256": SHA
            }}]
        }})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            sha = sha
        ),
    );
    let seen_file = s.home.join("ag2-prompt.txt");
    let ag2_py = write_py(
        &s.home,
        "ag2.py",
        &format!(
            r#"
SEEN = {seen:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"ag2-1"}}}})
    elif method == "session/prompt":
        open(SEEN, "w").write(json.dumps(msg.get("params", {{}})))
        do_handoff()
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            seen = seen_file.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "ag1", &ag1_py, "");
    write_mock_acp_profile(&s.proj, "ag2", &ag2_py, "");
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "ph", "Produce report", true, true)
        .unwrap();
    let rid = r["id"].as_str().unwrap().to_string();
    let done = wait_run(&s, &rid, "ph done", |r| r["state"] == "done");

    let ph = s
        .proj
        .join(".protoagent/runs")
        .join(&rid)
        .join("portable-handoff-step1.md");
    let bytes = std::fs::read(&ph).expect("portable-handoff-step1.md");
    assert!(bytes.len() <= 512, "len={}", bytes.len());
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("INTERNAL_REASONING_999"), "{text}");

    let prompt_seen = std::fs::read_to_string(&seen_file).expect("ag2 prompt");
    assert!(
        prompt_seen.contains("portable-handoff-step1.md"),
        "{prompt_seen}"
    );

    let delivs = done["steps"][0]["verdict"]["deliverables"]
        .as_array()
        .expect("deliverables persisted on run.json");
    assert_eq!(delivs.len(), 1);
    assert_eq!(delivs[0]["kind"], "report");
    assert_eq!(delivs[0]["label"], "Audit summary");
    assert_eq!(delivs[0]["path"], "docs/audit.md");
    assert_eq!(delivs[0]["summary"], "All checks green");
    assert_eq!(delivs[0]["sha256"], sha);
}

#[test]
fn wave3b_retry_after_auth_and_on_fail_after_tool_failure_reprompt_cleanly() {
    let s = setup(
        "w3b-retry",
        "auth-retry",
        "name=\"auth-retry\"\n[[step]]\nid=\"s\"\nagent=\"auth-once\"\n",
    );
    let auth_count = s.home.join("auth-count");
    let auth_py = write_py(
        &s.home,
        "auth_once.py",
        &format!(
            r#"
COUNT = {count:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"ao-1"}}}})
    elif method == "session/prompt":
        n = int(open(COUNT).read()) if os.path.exists(COUNT) else 0
        open(COUNT, "w").write(str(n + 1))
        if n == 0:
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32000,"message":"unauthorized: please login"}}}})
        else:
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            count = auth_count.to_string_lossy().to_string()
        ),
    );
    let tf_count = s.home.join("tf-count");
    let tf_py = write_py(
        &s.home,
        "tf_once.py",
        &format!(
            r#"
COUNT = {count:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"tf-1"}}}})
    elif method == "session/prompt":
        n = int(open(COUNT).read()) if os.path.exists(COUNT) else 0
        open(COUNT, "w").write(str(n + 1))
        if n == 0:
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32603,"message":"tool execution crashed"}}}})
        else:
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            count = tf_count.to_string_lossy().to_string()
        ),
    );
    let ok_py = write_py(
        &s.home,
        "ok_p0.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"p0-1"}})
    elif method == "session/prompt":
        do_handoff()
        send({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}})
"#,
    );
    write_mock_acp_profile(&s.proj, "auth-once", &auth_py, "");
    write_mock_acp_profile(&s.proj, "tf-once", &tf_py, "");
    write_mock_acp_profile(&s.proj, "ok-p0", &ok_py, "");
    std::fs::write(
        s.proj.join(".protoagent/pipelines/tf-loop.toml"),
        "name=\"tf-loop\"\n[[step]]\nid=\"p0\"\nagent=\"ok-p0\"\n[[step]]\nid=\"s\"\nagent=\"tf-once\"\non_fail=\"p0\"\n",
    )
    .unwrap();
    let _d = start(&s);

    let r = conn(&s)
        .run_start(&s.wd, "auth-retry", "t", true, true)
        .unwrap();
    let rid = r["id"].as_str().unwrap().to_string();
    wait_run(&s, &rid, "auth paused", |r| r["state"] == "paused");
    conn(&s)
        .run_action(&s.wd, &rid, RunVerb::Retry, "")
        .unwrap();
    let done = wait_run(&s, &rid, "auth-retry done", |r| r["state"] == "done");
    assert_eq!(done["state"], "done");
    assert_eq!(std::fs::read_to_string(&auth_count).unwrap(), "2");

    let r2 = conn(&s)
        .run_start(&s.wd, "tf-loop", "t", true, true)
        .unwrap();
    let rid2 = r2["id"].as_str().unwrap().to_string();
    let done2 = wait_run(&s, &rid2, "tf-loop done", |r| r["state"] == "done");
    assert_eq!(done2["steps"][0]["attempt"], 1, "{done2}");
    assert_eq!(std::fs::read_to_string(&tf_count).unwrap(), "2");

    // Replaying a paused live Auth session must not immediately re-fire the stale TurnError.
    std::fs::remove_file(&auth_count).unwrap();
    let r3 = conn(&s)
        .run_start(&s.wd, "auth-retry", "t", true, true)
        .unwrap();
    let rid3 = r3["id"].as_str().unwrap().to_string();
    wait_run(&s, &rid3, "auth paused before replay", |r| {
        r["state"] == "paused"
    });
    conn(&s)
        .run_replay(&s.wd, &rid3, 0, "after re-auth")
        .unwrap();
    let done3 = wait_run(&s, &rid3, "auth-replay done", |r| r["state"] == "done");
    assert_eq!(done3["state"], "done");
    assert_eq!(std::fs::read_to_string(&auth_count).unwrap(), "2");
    let history: Vec<&str> = done3["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["event"].as_str())
        .collect();
    assert_eq!(
        history.iter().filter(|&&e| e == "paused").count(),
        1,
        "{history:?}"
    );
    let replay_pos = history
        .iter()
        .position(|&e| e == "replayed")
        .expect("replayed event");
    let done_pos = history
        .iter()
        .position(|&e| e == "done")
        .expect("done event");
    assert!(replay_pos < done_pos, "{history:?}");
}

#[test]
fn wave3b_pre_drafted_handoff_waits_for_compact_and_set_model_barriers() {
    let s = setup(
        "w3b-barrier",
        "cmp",
        "name=\"cmp\"\n[[step]]\nid=\"s\"\nagent=\"cmp-ag\"\n",
    );
    let cmp_order = s.home.join("cmp-order.log");
    let cmp_py = write_py(
        &s.home,
        "cmp.py",
        &format!(
            r#"
ORDER = {order:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"sessionCapabilities":{{"compaction":{{}}}}}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"cb-1"}}}})
    elif method == "session/compact":
        time.sleep(0.2)
        log_line(ORDER, "compact_done")
        send({{"jsonrpc":"2.0","id":mid,"result":{{"beforeTokens":9000,"afterTokens":500}}}})
    elif method == "session/prompt":
        txt = json.dumps(msg.get("params", {{}}))
        if "compacted after overflow" in txt:
            log_line(ORDER, "prompt_after_compact")
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        else:
            run_dir = os.environ["PROTOAGENT_RUN_DIR"]
            open(os.path.join(run_dir, "handoff-s.md"), "w").write("draft before overflow\n")
            log_line(ORDER, "overflow")
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32603,"message":"maximum context length exceeded"}}}})
"#,
            order = cmp_order.to_string_lossy().to_string()
        ),
    );
    let mdl_order = s.home.join("mdl-order.log");
    let mdl_py = write_py(
        &s.home,
        "mdl.py",
        &format!(
            r#"
ORDER = {order:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"mb-1"}}}})
    elif method == "session/set_model":
        time.sleep(0.2)
        log_line(ORDER, "set_model:" + msg.get("params", {{}}).get("modelId", ""))
        send({{"jsonrpc":"2.0","id":mid,"result":{{}}}})
    elif method == "session/prompt":
        txt = json.dumps(msg.get("params", {{}}))
        if "Switched to fallback model" in txt:
            log_line(ORDER, "prompt_after_model")
            do_handoff()
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        else:
            run_dir = os.environ["PROTOAGENT_RUN_DIR"]
            open(os.path.join(run_dir, "handoff-s.md"), "w").write("draft before overload\n")
            log_line(ORDER, "overload")
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32603,"message":"503 overloaded"}}}})
"#,
            order = mdl_order.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "cmp-ag", &cmp_py, "");
    write_mock_acp_profile(&s.proj, "mdl-ag", &mdl_py, "");
    std::fs::write(
        s.proj.join(".protoagent/pipelines/mdl.toml"),
        "name=\"mdl\"\n[[step]]\nid=\"s\"\nagent=\"mdl-ag\"\nfallback_model=\"backup-m\"\n",
    )
    .unwrap();
    let _d = start(&s);

    let r1 = conn(&s).run_start(&s.wd, "cmp", "t", true, true).unwrap();
    let done1 = wait_run(&s, r1["id"].as_str().unwrap(), "cmp done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done1["steps"][0]["overflow_recovered"], true, "{done1}");
    let seq1 = std::fs::read_to_string(&cmp_order).unwrap();
    let lines1: Vec<&str> = seq1.lines().collect();
    assert_eq!(
        lines1,
        vec!["overflow", "compact_done", "prompt_after_compact"],
        "{seq1}"
    );

    let r2 = conn(&s).run_start(&s.wd, "mdl", "t", true, true).unwrap();
    let done2 = wait_run(&s, r2["id"].as_str().unwrap(), "mdl done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done2["steps"][0]["fallback_used"], true, "{done2}");
    let seq2 = std::fs::read_to_string(&mdl_order).unwrap();
    let lines2: Vec<&str> = seq2.lines().collect();
    assert_eq!(
        lines2,
        vec!["overload", "set_model:backup-m", "prompt_after_model"],
        "{seq2}"
    );
}

#[test]
fn wave3b_custom_acp_fallback_model_pipelines_list_codex_mcp_and_stream_json_handoff() {
    let s = setup(
        "w3b-misc",
        "fb-custom",
        "name=\"fb-custom\"\n[[step]]\nid=\"s\"\nagent=\"ov-ag\"\nheadless=true\nfallback_agent=\"fb-acp\"\nfallback_model=\"backup-m\"\n",
    );
    let ov_py = write_py(
        &s.home,
        "ov_misc.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentCapabilities":{}}})
    elif method == "session/new":
        send({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"ovm-1"}})
    elif method == "session/prompt":
        send({"jsonrpc":"2.0","id":mid,"error":{"code":-32603,"message":"503 overloaded"}})
"#,
    );
    let fb_trace = s.home.join("fb-models.log");
    let fb_py = write_py(
        &s.home,
        "fb_acp.py",
        &format!(
            r#"
TRACE = {trace:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"fbm-1"}}}})
    elif method == "session/set_model":
        log_line(TRACE, msg.get("params", {{}}).get("modelId", ""))
        send({{"jsonrpc":"2.0","id":mid,"result":{{}}}})
    elif method == "session/prompt":
        do_handoff()
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            trace = fb_trace.to_string_lossy().to_string()
        ),
    );
    let codex_trace = s.home.join("codex-trace.log");
    let codex_py = write_py(
        &s.home,
        "codex_mock.py",
        &format!(
            r#"
TRACE = {trace:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    log_line(TRACE, str(method))
    if method == "initialize":
        send({{"id":mid,"result":{{"version":"0.1.0"}}}})
"#,
            trace = codex_trace.to_string_lossy().to_string()
        ),
    );
    let sj_py = write_py(
        &s.home,
        "sj_mock.py",
        r#"
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    do_handoff()
    send({"type":"result","is_error":False,"num_turns":1,"total_cost_usd":0.0})
    break
"#,
    );
    let seen_sj = s.home.join("after-sj.txt");
    let after_sj_py = write_py(
        &s.home,
        "after_sj.py",
        &format!(
            r#"
SEEN = {seen:?}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    mid, method = msg.get("id"), msg.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}})
    elif method == "session/new":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"asj-1"}}}})
    elif method == "session/prompt":
        open(SEEN, "w").write(json.dumps(msg.get("params", {{}})))
        do_handoff()
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
            seen = seen_sj.to_string_lossy().to_string()
        ),
    );
    write_mock_acp_profile(&s.proj, "ov-ag", &ov_py, "");
    write_mock_acp_profile(&s.proj, "fb-acp", &fb_py, "");
    write_mock_acp_profile(&s.proj, "after-sj", &after_sj_py, "");
    std::fs::write(
        s.proj.join(".protoagent/agents.d/cdx-mock.toml"),
        format!(
            "name = \"cdx-mock\"\nfamily = \"codex\"\nlaunch = \"python3 {s}\"\nsandbox = false\n\n[detect]\nkind = \"none\"\n\n[acp]\ntransport = \"codex-app-server\"\n",
            s = codex_py.display()
        ),
    )
    .unwrap();
    std::fs::write(
        s.proj.join(".protoagent/agents.d/sj-mock.toml"),
        format!(
            "name = \"sj-mock\"\nfamily = \"claude\"\nlaunch = \"python3 {s}\"\nsandbox = false\n\n[detect]\nkind = \"none\"\n\n[acp]\ntransport = \"stream-json\"\n",
            s = sj_py.display()
        ),
    )
    .unwrap();
    let pdir = s.proj.join(".protoagent/pipelines");
    std::fs::write(
        pdir.join("cdx-mcp.toml"),
        "name=\"cdx-mcp\"\n[[step]]\nid=\"s\"\nagent=\"cdx-mock\"\nrequired_mcp_transports=[\"http\"]\n",
    )
    .unwrap();
    std::fs::write(
        pdir.join("sj-ho.toml"),
        "name=\"sj-ho\"\n[[step]]\nid=\"prev\"\nagent=\"sj-mock\"\n[[step]]\nid=\"next\"\nagent=\"after-sj\"\nprompt=\"H=[{handoff}]\"\n",
    )
    .unwrap();
    let _d = start(&s);

    // 1. `pipelines` lists custom family=acp with headless=true cleanly (no parse error).
    let listed = conn(&s).pipelines(&s.wd).unwrap();
    let fb_entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "fb-custom")
        .expect("fb-custom entry");
    assert!(fb_entry.get("error").is_none(), "{fb_entry}");

    // 2. Custom family=acp fallback_agent receives fallback_model via session/set_model.
    let r1 = conn(&s)
        .run_start(&s.wd, "fb-custom", "t", true, true)
        .unwrap();
    wait_run(&s, r1["id"].as_str().unwrap(), "fb-custom done", |r| {
        r["state"] == "done"
    });
    assert_eq!(
        std::fs::read_to_string(&fb_trace).unwrap().trim(),
        "backup-m"
    );

    // 3. Codex app-server transport enforces required_mcp_transports post-initialize.
    let r2 = conn(&s)
        .run_start(&s.wd, "cdx-mcp", "t", true, true)
        .unwrap();
    let paused = wait_run(&s, r2["id"].as_str().unwrap(), "cdx-mcp paused", |r| {
        r["state"] == "paused"
    });
    assert!(
        paused["steps"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("protocol_fatal"),
        "{paused}"
    );
    let ctraced = std::fs::read_to_string(&codex_trace).unwrap_or_default();
    assert!(!ctraced.contains("thread/start"), "{ctraced}");

    // 4. Stream-json headless step without handoff-prev.md renders `{handoff}` empty (H=[]).
    let r3 = conn(&s).run_start(&s.wd, "sj-ho", "t", true, true).unwrap();
    let done3 = wait_run(&s, r3["id"].as_str().unwrap(), "sj-ho done", |r| {
        r["state"] == "done"
    });
    assert_eq!(done3["steps"][0]["has_handoff"], false, "{done3}");
    let prompt_seen = std::fs::read_to_string(&seen_sj).expect("after-sj prompt");
    assert!(prompt_seen.contains("H=[]"), "{prompt_seen}");
}
