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
    wait_for(what, T, || ok(&run(s, id)));
    run(s, id)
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
run = "test $(wc -l < count) -ge 2"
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
        .run_start(&s.wd, "flow", "do it", false)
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

    let r = conn(&s).run_start(&s.wd, "flow", "do it", true).unwrap();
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
    conn(&s).handoff(&plan, None).unwrap();
    conn(&s).handoff(&plan, None).unwrap();

    // fix → check fails (one line) → back to fix → check passes → gate
    let r = wait_run(&s, &id, "gate", |r| step_state(r, 3) == "gate");
    assert_eq!(
        std::fs::read_to_string(s.proj.join("count")).unwrap(),
        "x\nx\n"
    );
    assert_eq!(r["steps"][1]["attempt"], 1);
    let feedback = std::fs::read_to_string(dir.join("feedback-fix-1.md")).unwrap();
    assert!(feedback.contains("exit code 1"), "{feedback}");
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
    let r2 = conn(&s).run_start(&s.wd, "flow", "again", false).unwrap();
    let id2 = r2["id"].as_str().unwrap().to_string();
    let r2 = wait_run(&s, &id2, "plan running", |r| step_state(r, 0) == "running");
    let plan2 = r2["steps"][0]["assignment"].as_str().unwrap().to_string();
    conn(&s).handoff(&plan2, Some("no access".into())).unwrap();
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
    let r = conn(&s).run_start(&s.wd, "slow", "t", true).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    wait_run(&s, &id, "a running", |r| step_state(r, 0) == "running");
    d.kill9();

    let _d = start(&s);
    let r = wait_run(&s, &id, "done after restart", |r| r["state"] == "done");
    let log = std::fs::read_to_string(s.proj.join("log")).unwrap();
    assert!(log.ends_with("a\nb\n"), "{log}");
    assert_eq!(step_state(&r, 1), "done");
    let runs_json = std::fs::read_to_string(s.home.join("runs.json")).unwrap();
    assert!(!runs_json.contains(&id), "{runs_json}");
}
