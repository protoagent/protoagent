//! Pipeline steps on another node (`Step.node`): two real `protoagentd` on two homes; the second
//! one's socket is what an SSH tunnel would give the first at `nodes/gpu.sock`. No SSH.

mod common;

use common::{spawn_daemon, wait_for};
use protoagent_protocol::client::Connection;
use protoagent_protocol::{HandoffVerdict, Request, RunVerb};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

const T: Duration = Duration::from_secs(40);
const NOT_CONNECTED: &str = "node `gpu` tunnel is not connected";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = protoagent_sys::OwnCommand::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One machine: a daemon home with a clone of the project in it.
struct Node {
    home: PathBuf,
    proj: PathBuf,
    daemon: Option<Child>,
}

impl Node {
    fn sock(&self) -> PathBuf {
        protoagent_core::paths::daemon_sock(&self.home)
    }

    fn start(&mut self) {
        self.daemon = Some(spawn_daemon(&self.home));
        wait_for("daemon up", T, || Connection::available_at(&self.sock()));
    }

    fn kill9(&mut self) {
        if let Some(mut c) = self.daemon.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn conn(&self) -> Connection {
        Connection::connect_to(&self.sock()).unwrap()
    }

    fn wd(&self) -> &str {
        self.proj.to_str().unwrap()
    }

    fn runs(&self) -> Vec<Value> {
        let v = self.conn().runs(self.wd()).unwrap();
        v.as_array().unwrap().clone()
    }

    /// Waits until the only run is `ok`.
    fn wait_run(&self, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        let deadline = std::time::Instant::now() + T;
        while std::time::Instant::now() < deadline {
            last = self.runs().into_iter().next().unwrap_or_default();
            if ok(&last) {
                return last;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out: {what}; last run: {last:#}");
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(mut c) = self.daemon.take() {
            // SIGTERM: the daemon stops its sessions before it exits
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(c.id() as i32),
                nix::sys::signal::SIGTERM,
            );
            let _ = c.wait();
        }
    }
}

struct Fleet {
    here: Node,
    gpu: Node,
    root: PathBuf,
}

impl Fleet {
    /// Both daemons up, no tunnel yet. `step` is the pipeline after its `name`.
    fn new(tag: &str, steps: &str) -> Self {
        let root = std::fs::canonicalize(common::temp_home(tag)).unwrap();
        let origin = root.join("origin.git");
        let seed = root.join("seed");
        git(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        std::fs::create_dir_all(seed.join(".protoagent/agents.d")).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("kept"), "1\n").unwrap();
        std::fs::write(seed.join("gone"), "1\n").unwrap();
        std::fs::write(
            seed.join(".protoagent/agents.d/fake.toml"),
            "name = \"fake\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
        )
        .unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-q", "-m", "init"]);
        git(&seed, &["push", "-q", origin.to_str().unwrap(), "main"]);
        let node = |name: &str| {
            let home = root.join(name);
            std::fs::create_dir_all(home.join("logs")).unwrap();
            let proj = home.join("proj");
            git(
                &root,
                &[
                    "clone",
                    "-q",
                    origin.to_str().unwrap(),
                    proj.to_str().unwrap(),
                ],
            );
            let mut n = Node {
                home,
                proj,
                daemon: None,
            };
            protoagent_core::store::project_init(n.wd(), "proj", "").unwrap();
            n.start();
            // among its recents: that is how a node finds the project of a step
            n.conn()
                .call(&Request::Project {
                    workdir: n.wd().into(),
                    open: true,
                    summarize: false,
                })
                .unwrap();
            n
        };
        let (here, gpu) = (node("here"), node("gpu"));
        let dir = here.proj.join(".protoagent/pipelines");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("p.toml"), format!("name = \"p\"\n{steps}")).unwrap();
        Self { here, gpu, root }
    }

    fn connect(&self) {
        let nodes = self.here.home.join("nodes");
        std::fs::create_dir_all(&nodes).unwrap();
        let _ = std::fs::remove_file(nodes.join("gpu.sock"));
        std::os::unix::fs::symlink(self.gpu.sock(), nodes.join("gpu.sock")).unwrap();
    }

    fn run_start(&self) -> String {
        let v = (self.here.conn())
            .run_start(self.here.wd(), "p", "the task", true, true)
            .unwrap();
        v["id"].as_str().unwrap().to_string()
    }

    fn act(&self, run: &str, verb: RunVerb) {
        let mut c = self.here.conn();
        c.run_action(self.here.wd(), run, verb, "").unwrap();
    }

    /// Closes the agent step that works on the node, as its agent would.
    fn handoff_there(&self, text: &str, verdict: Option<HandoffVerdict>) {
        let r = self.gpu.wait_run("the step on the node", |r| {
            r["steps"][0]["state"] == "running"
        });
        let id = r["pipeline"]["step"][0]["id"].as_str().unwrap();
        let dir = self.gpu.proj.join(".protoagent/runs");
        let dir = dir.join(r["id"].as_str().unwrap());
        std::fs::write(dir.join(format!("handoff-{id}.md")), text).unwrap();
        let session = r["steps"][0]["assignment"].as_str().unwrap();
        let ctl = self.gpu.home.join("ctl").join(format!("{session}.sock"));
        wait_for("ctl.sock up", T, || Connection::available_at(&ctl));
        let mut c = Connection::connect_to(&ctl).unwrap();
        c.handoff_with_verdict(session, None, verdict).unwrap();
    }

    /// Nothing of a finished step is left on either machine.
    fn assert_clean(&self) {
        wait_for("the node forgets the step", T, || {
            self.gpu.runs().is_empty()
                && files(&self.gpu.home.join("steps-received")) == 0
                && files(&self.here.home.join("steps-sent")) == 0
        });
        for n in [&self.here, &self.gpu] {
            assert_eq!(git(&n.proj, &["for-each-ref", "refs/protoagent"]), "");
            assert_eq!(files(&n.home.join("moves")), 0);
        }
        assert_eq!(git(&self.gpu.proj, &["branch", "--list", "pa/*"]), "");
        assert_eq!(files(&self.gpu.home.join("proj-wt")), 0);
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

fn reason(r: &Value, step: usize) -> &str {
    r["steps"][step]["reason"].as_str().unwrap_or("")
}

#[test]
fn a_step_waits_for_the_user_while_the_tunnel_is_down() {
    let f = Fleet::new(
        "pa-node-down",
        "[[step]]\nid = \"t\"\nrun = \"echo ran > here\"\nnode = \"gpu\"\n",
    );
    let id = f.run_start();
    let r = f.here.wait_run("paused", |r| r["state"] == "paused");
    assert_eq!(r["steps"][0]["state"], "failed");
    assert_eq!(reason(&r, 0), NOT_CONNECTED);
    assert!(
        !f.here.proj.join("here").exists(),
        "never runs here instead"
    );

    // a socket file nobody listens on, as a killed ssh leaves it
    let nodes = f.here.home.join("nodes");
    std::fs::create_dir_all(&nodes).unwrap();
    drop(std::os::unix::net::UnixListener::bind(nodes.join("gpu.sock")).unwrap());
    f.act(&id, RunVerb::Retry);
    let failed = |r: &Value| {
        let h = r["history"].as_array().unwrap();
        r["state"] == "paused" && h.iter().filter(|h| h["event"] == "failed").count() == 2
    };
    let r = f.here.wait_run("paused again", failed);
    assert_eq!(reason(&r, 0), NOT_CONNECTED);

    f.connect();
    f.act(&id, RunVerb::Retry);
    f.here.wait_run("done", |r| r["state"] == "done");
    assert_eq!(
        std::fs::read_to_string(f.here.proj.join("here")).unwrap(),
        "ran\n"
    );
    f.assert_clean();
}

#[test]
fn a_run_step_works_on_the_transferred_tree_and_its_result_comes_back() {
    let script = r#"
set -e
test "$(cat kept)" = 2; test "$(cat ahead)" = a; test "$(cat new)" = n
test ! -e .env.proto; test -z "$(git log --format=%s | grep pipeline)"
test "$(git status --porcelain | grep -c .)" = 2
test "$(cat "$PROTOAGENT_TASK")" = "the task"
echo "mac: not run" > "$PROTOAGENT_RUN_DIR/unverified-$PROTOAGENT_STEP.txt"
echo "from the node" > "$PROTOAGENT_RUN_DIR/handoff-$PROTOAGENT_STEP.md"
rm gone; echo 3 > kept; printf '\000\001' > bin
git add bin; git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m "made there"
pwd > where
"#;
    let steps = format!(
        "[[step]]\nid = \"t\"\nrun = '''{script}'''\nnode = \"gpu\"\n\
         [[step]]\nid = \"after\"\nrun = \"cat where\"\nrequires = [\"t\"]\n"
    );
    let f = Fleet::new("pa-node-run", &steps);
    f.connect();
    let p = &f.here.proj;
    std::fs::write(p.join("ahead"), "a\n").unwrap();
    git(p, &["add", "ahead"]);
    git(p, &["commit", "-q", "-m", "ahead of origin"]);
    std::fs::write(p.join("kept"), "2\n").unwrap();
    std::fs::write(p.join("new"), "n\n").unwrap();
    std::fs::write(p.join(".env.proto"), "LINEAR_API_KEY=s3cret\n").unwrap();
    // of the test's own files only these two are changes
    let exclude = ".env.proto\n.protoagent/\n";
    std::fs::write(p.join(".git/info/exclude"), exclude).unwrap();
    std::fs::write(f.gpu.proj.join(".git/info/exclude"), exclude).unwrap();
    let before = git(p, &["rev-parse", "HEAD"]);

    let id = f.run_start();
    let r = f.here.wait_run("over", |r| {
        r["state"] == "done" || r["state"] == "paused" || r["state"] == "failed"
    });
    assert_eq!(r["state"], "done", "{r:#}");
    assert!(r["steps"][0]["assignment"]
        .as_str()
        .unwrap()
        .starts_with("gpu:"));
    assert_eq!(r["steps"][0]["unverified"][0], "mac: not run");
    assert_eq!(
        r["steps"][0]["tree"], r["tree"],
        "fingerprint of the result"
    );

    let read = |n: &str| std::fs::read(p.join(n)).unwrap();
    assert_eq!(
        (read("kept"), read("new")),
        (b"3\n".to_vec(), b"n\n".to_vec())
    );
    assert_eq!(read("bin"), b"\x00\x01");
    assert!(!p.join("gone").exists());
    let at = String::from_utf8(read("where")).unwrap();
    assert!(Path::new(at.trim()).starts_with(&f.gpu.home), "{at}");
    // its commit continues the branch; the rest is as uncommitted as it was there
    assert_eq!(git(p, &["log", "-1", "--format=%s"]), "made there");
    assert_eq!(git(p, &["rev-parse", "HEAD^"]), before);
    assert_eq!(git(p, &["show", "--format=", "--name-only", "HEAD"]), "bin");
    let handoff = p.join(format!(".protoagent/runs/{id}/handoff-t.md"));
    assert_eq!(std::fs::read_to_string(handoff).unwrap(), "from the node\n");
    assert_eq!(read(".env.proto"), b"LINEAR_API_KEY=s3cret\n");
    f.assert_clean();
}

/// Output of a failed step feeds the return, the next pass is a new session there, and a verdict
/// arrives. The asking daemon dies in the middle: the step goes on and is found again.
#[test]
fn an_agent_step_survives_a_restart_and_gets_the_feedback() {
    let steps = "\
[[step]]\nid = \"code\"\nagent = \"fake\"\nnode = \"gpu\"\n\
[[step]]\nid = \"test\"\nrun = \"echo broken-$(cat .n); echo x >> .n; exit $(grep -c '^$' .n)\"\n\
node = \"gpu\"\non_fail = \"code\"\n\
[[step]]\nid = \"review\"\nagent = \"fake\"\nnode = \"gpu\"\nverdict = true\n";
    let mut f = Fleet::new("pa-node-agent", steps);
    f.connect();
    std::fs::write(f.here.proj.join(".n"), "\n").unwrap();
    let id = f.run_start();
    let running = |i: usize| move |r: &Value| r["steps"][i]["state"] == "running";
    let first = f.here.wait_run("code runs", running(0));
    let first = first["steps"][0]["assignment"].clone();

    f.here.kill9();
    f.here.start();
    f.handoff_there("first", None);
    let returned = |r: &Value| r["steps"][0]["attempt"] == 1 && running(0)(r);
    let r = f.here.wait_run("back to code", returned);
    assert_ne!(r["steps"][0]["assignment"], first);
    let run_dir = f.here.proj.join(".protoagent/runs").join(&id);
    let feedback = std::fs::read_to_string(run_dir.join("feedback-code-1.md")).unwrap();
    assert!(feedback.contains("exit code 1"), "{feedback}");
    assert!(feedback.contains("broken-"), "{feedback}");
    let there = f.gpu.wait_run("code there", |r| {
        r["steps"][0]["attempt"] == 1 && running(0)(r)
    });
    let there = f
        .gpu
        .proj
        .join(".protoagent/runs")
        .join(there["id"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(there.join("feedback-code-1.md")).unwrap(),
        feedback
    );
    // the fix: the next test passes
    std::fs::write(f.here.proj.join(".n"), "x\n").unwrap();
    f.handoff_there("second", None);
    f.here.wait_run("review", running(2));
    assert_eq!(
        std::fs::read_to_string(run_dir.join("handoff-code.md")).unwrap(),
        "second"
    );
    let no = HandoffVerdict {
        ok: false,
        findings: vec!["a.rs:1 leak".into()],
        deliverables: vec![],
    };
    f.handoff_there("no", Some(no));
    let r = f.here.wait_run("rejected", |r| r["state"] == "paused");
    assert_eq!(r["steps"][2]["verdict"]["findings"][0], "a.rs:1 leak");
    assert!(reason(&r, 2).contains("a.rs:1 leak"), "{r:#}");
    f.assert_clean();
}

/// Work that never came back is only on the node: an abort keeps it there.
#[test]
fn an_aborted_step_stops_there_and_keeps_its_worktree() {
    let f = Fleet::new(
        "pa-node-abort",
        "[[step]]\nid = \"t\"\nrun = \"echo half > half; sleep 100\"\nnode = \"gpu\"\n",
    );
    f.connect();
    let id = f.run_start();
    f.here
        .wait_run("runs", |r| r["steps"][0]["state"] == "running");
    let there = f
        .gpu
        .wait_run("runs there", |r| r["steps"][0]["state"] == "running");
    let half = Path::new(there["worktree"].as_str().unwrap()).join("half");
    wait_for("half the work", T, || half.exists());
    f.act(&id, RunVerb::Abort);
    f.gpu.wait_run("aborted there", |r| r["state"] == "aborted");
    wait_for("its session stops", T, || {
        let list = f.gpu.conn().list().unwrap();
        list.iter()
            .all(|s| s.status != protoagent_protocol::Status::Running)
    });
    assert!(half.exists());
    wait_for("forgotten here", T, || {
        files(&f.here.home.join("steps-sent")) == 0
    });
}

/// Another git process holds the index of the checkout when the result arrives: the step waits,
/// and the node's commit still ends up on the branch.
#[test]
fn a_result_waits_for_a_locked_index() {
    let f = Fleet::new(
        "pa-node-lock",
        "[[step]]\nid = \"t\"\nnode = \"gpu\"\nrun = '''echo new > made; git add made; \
         git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m there'''\n",
    );
    f.connect();
    let lock = f.here.proj.join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    f.run_start();
    let made = f.here.proj.join("made");
    wait_for("the files arrive", T, || made.exists());
    // longer than the pause between two polls, so that a repeat meets the lock too
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(f.here.runs()[0]["steps"][0]["state"], "running");
    std::fs::remove_file(&lock).unwrap();
    f.here.wait_run("done", |r| r["state"] == "done");
    assert_eq!(git(&f.here.proj, &["log", "-1", "--format=%s"]), "there");
    f.assert_clean();
}

/// A file changed on both sides: nothing is overwritten, and the node keeps its version.
#[test]
fn a_result_that_conflicts_pauses_the_run() {
    let f = Fleet::new(
        "pa-node-conflict",
        "[[step]]\nid = \"t\"\nrun = \"while [ ! -e ../go ]; do sleep 0.1; done; echo there > kept\"\nnode = \"gpu\"\n",
    );
    f.connect();
    f.run_start();
    f.here
        .wait_run("runs", |r| r["steps"][0]["state"] == "running");
    std::fs::write(f.here.proj.join("kept"), "here\n").unwrap();
    std::fs::write(f.gpu.home.join("proj-wt/go"), "").unwrap();
    let r = f.here.wait_run("paused", |r| r["state"] == "paused");
    assert!(reason(&r, 0).contains("do not apply"), "{r:#}");
    assert_eq!(
        std::fs::read_to_string(f.here.proj.join("kept")).unwrap(),
        "here\n"
    );
    let there = &f.gpu.runs()[0];
    let kept = Path::new(there["worktree"].as_str().unwrap()).join("kept");
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "there\n");
}
