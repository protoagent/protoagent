//! The intake loop against mock queues and claims: `Manager` is real, its engine is not started,
//! so a run stays `running` until the test rewrites its `run.json`.

use super::*;
use std::sync::Mutex;

/// 2026-12-28T12:00:00Z
const NOW: u64 = 1_798_459_200;
/// The interval of [`setup`]'s trigger.
const STEP: u64 = 30;

#[derive(Default)]
struct Queue {
    items: Mutex<Vec<WorkItem>>,
    polls: Mutex<usize>,
}

impl TriggerSource for Queue {
    fn poll(&self, _: &PollCtx<'_>, _: &TriggerSpec) -> anyhow::Result<Vec<WorkItem>> {
        *self.polls.lock().unwrap() += 1;
        Ok(self.items.lock().unwrap().clone())
    }
}

/// Refuses the keys in `taken`; records every claim.
#[derive(Default)]
struct Claims {
    taken: Vec<String>,
    asked: Mutex<Vec<String>>,
}

impl ClaimStrategy for Claims {
    fn claim(&self, _: &Path, item: &WorkItem) -> anyhow::Result<bool> {
        self.asked.lock().unwrap().push(item.key.clone());
        Ok(!self.taken.contains(&item.key))
    }
}

struct Setup {
    root: PathBuf,
    wd: PathBuf,
    m: Manager,
    queue: Queue,
    claims: Claims,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn temp(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("pa-intake-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::canonicalize(&root).expect("canonical")
}

/// A recent project with trusted pipelines `p` and `fix`, trusted triggers and a queue of
/// `items` issues.
fn setup(tag: &str, limits: &str, trigger: &str, items: u64) -> Setup {
    let root = temp(tag);
    let (home, wd) = (root.join("home"), root.join("proj"));
    std::fs::create_dir_all(wd.join(".protoagent/pipelines")).expect("mkdir");
    std::fs::create_dir_all(&home).expect("mkdir");
    for name in ["p", "fix"] {
        std::fs::write(
            wd.join(format!(".protoagent/pipelines/{name}.toml")),
            format!("name = \"{name}\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n"),
        )
        .expect("write");
        let snap = trust::snapshot(&wd, name).expect("snapshot");
        trust::trust(&home, &snap).expect("trust");
    }
    std::fs::write(
        triggers::file(&wd),
        format!(
            "[limits]\n{limits}\n[[trigger]]\nid = \"t\"\nsource = \"github_issues\"\n\
             interval = \"{STEP}s\"\npipeline = \"p\"\n{trigger}\n"
        ),
    )
    .expect("write");
    let snap = trust::snapshot_triggers(&wd).expect("snapshot");
    trust::trust_triggers(&home, &snap).expect("trust");
    protoagent_core::store::recent_add(&home, &wd.to_string_lossy(), &Default::default())
        .expect("recent");
    let s = Setup {
        m: Manager::new(home, 0),
        root,
        wd,
        queue: Queue::default(),
        claims: Claims::default(),
    };
    *s.queue.items.lock().unwrap() = (1..=items).map(item).collect();
    s
}

fn item(n: u64) -> WorkItem {
    WorkItem {
        key: format!("#{n}"),
        title: format!("title {n}"),
        body: "body".into(),
        url: format!("https://github.com/o/r/issues/{n}"),
        labels: vec![],
        branch_hint: format!("pa/issue-{n}"),
        raw_task: false,
    }
}

impl Setup {
    /// Runs `f` with an intake over the mocks.
    fn intake(&self, f: impl FnOnce(&mut Intake<'_>)) {
        let source = |_| &self.queue as &dyn TriggerSource;
        let claim = |_| &self.claims as &dyn ClaimStrategy;
        f(&mut Intake::new(&self.m, &source, &claim));
    }

    fn runs(&self) -> Vec<Run> {
        project_runs(&self.wd)
    }

    /// The issue numbers that got a run, sorted.
    fn started(&self) -> Vec<String> {
        let mut v: Vec<String> = (self.runs().iter())
            .filter_map(|r| Some(r.ticket.rsplit_once('/')?.1.to_string()))
            .collect();
        v.sort();
        v
    }

    /// Rewrites every running run as the engine would leave it.
    fn finish(&self, state: RunState, at: u64, usd: f64) {
        for mut r in self.runs() {
            if r.state != RunState::Running {
                continue;
            }
            r.state = state;
            r.steps[0].spend.cost_usd = usd;
            r.created_at = rfc3339(at);
            r.history.clear();
            let path = self.wd.join(".protoagent/runs").join(&r.id);
            let json = serde_json::to_vec(&r).expect("json");
            std::fs::write(path.join("run.json"), json).expect("write");
        }
    }
}

/// `unix` on 2026-12-27 or 2026-12-28.
fn rfc3339(unix: u64) -> String {
    let (day, s) = ((unix - (NOW - 43_200 - 86_400)) / 86_400, unix % 86_400);
    let at = format!(
        "2026-12-{}T{:02}:{:02}:{:02}Z",
        27 + day,
        s / 3600,
        s / 60 % 60,
        s % 60
    );
    assert_eq!(secs(&at), Some(unix as i64));
    at
}

#[test]
fn starts_a_run_with_its_ticket_once() {
    let s = setup("once", "", "route_by_label = { bug = \"fix\" }", 1);
    s.queue.items.lock().unwrap()[0].labels = vec!["x".into(), "bug".into()];
    s.intake(|i| {
        i.tick(NOW);
        i.tick(NOW + STEP - 1);
        assert_eq!(*s.queue.polls.lock().unwrap(), 1, "not due yet");
        s.finish(RunState::Done, NOW, 0.0);
        i.tick(NOW + STEP);
        assert_eq!(*s.queue.polls.lock().unwrap(), 2);
    });
    // a restarted daemon knows it from run.json
    s.intake(|i| i.tick(NOW + 2 * STEP));
    let runs = s.runs();
    assert_eq!(runs.len(), 1, "still in the queue, not started again");
    assert_eq!(runs[0].ticket, "https://github.com/o/r/issues/1");
    assert!(
        runs[0].headless,
        "triggers start runs in headless mode by default"
    );
    assert_eq!(runs[0].pipeline.name, "fix", "routed by label");
    let task = s.wd.join(".protoagent/runs").join(&runs[0].id);
    let task = std::fs::read_to_string(task.join("task.md")).expect("task");
    assert!(task.starts_with("#1 title 1\n"), "{task}");
}

#[test]
fn untrusted_triggers_are_skipped() {
    let s = setup("untrusted", "", "", 1);
    let file = triggers::file(&s.wd);
    let trusted = std::fs::read_to_string(&file).expect("read");
    s.intake(|i| {
        std::fs::write(&file, format!("{trusted}# edited\n")).expect("write");
        i.tick(NOW);
        assert_eq!(*s.queue.polls.lock().unwrap(), 0);
        assert!(s.runs().is_empty());
        std::fs::write(&file, &trusted).expect("write");
        i.tick(NOW + 1);
        assert_eq!(s.started(), ["1"]);
    });
}

#[test]
fn an_untrusted_pipeline_is_not_claimed_for() {
    let s = setup("pipeline", "", "", 1);
    let p = s.wd.join(".protoagent/pipelines/p.toml");
    let text = std::fs::read_to_string(&p).expect("read");
    std::fs::write(&p, text.replace("\"true\"", "\"false\"")).expect("write");
    s.intake(|i| i.tick(NOW));
    assert!(s.claims.asked.lock().unwrap().is_empty());
    assert!(s.runs().is_empty());
}

#[test]
fn halt_and_pause_stop_intake() {
    let s = setup("halt", "", "", 1);
    let halted = protoagent_core::paths::halted_file(&s.m.reg.home);
    s.intake(|i| {
        for file in [halted, s.wd.join(".protoagent/PAUSE")] {
            std::fs::write(&file, "").expect("write");
            i.tick(NOW);
            assert_eq!(*s.queue.polls.lock().unwrap(), 0, "{}", file.display());
            std::fs::remove_file(&file).expect("remove");
        }
        i.tick(NOW);
        assert_eq!(s.started(), ["1"]);
    });
}

#[test]
fn max_concurrent_runs_is_respected() {
    let s = setup("concurrent", "max_concurrent_runs = 2", "", 4);
    s.intake(|i| {
        i.tick(NOW);
        assert_eq!(s.started(), ["1", "2"], "the oldest first");
        i.tick(NOW + STEP);
        assert_eq!(s.runs().len(), 2);
        assert_eq!(*s.queue.polls.lock().unwrap(), 1, "no slot, no request");
        s.finish(RunState::Done, NOW, 0.0);
        i.tick(NOW + 2 * STEP);
        assert_eq!(s.started(), ["1", "2", "3", "4"]);
    });
}

#[test]
fn serial_starts_the_next_item_after_the_previous_run() {
    let s = setup("serial", "max_concurrent_runs = 5", "serial = true", 2);
    s.intake(|i| {
        i.tick(NOW);
        i.tick(NOW + STEP);
        assert_eq!(s.started(), ["1"]);
        s.finish(RunState::Done, NOW, 0.0);
        i.tick(NOW + 2 * STEP);
        assert_eq!(s.started(), ["1", "2"]);
    });
}

#[test]
fn daily_budget_stops_intake_until_the_next_utc_day() {
    let limits = "max_concurrent_runs = 1\ndaily_max_usd = 5.0";
    let s = setup("budget", limits, "", 3);
    s.intake(|i| {
        i.tick(NOW);
        s.finish(RunState::Done, NOW, 4.99);
        i.tick(NOW + STEP);
        assert_eq!(s.started(), ["1", "2"], "under the limit");
        s.finish(RunState::Done, NOW, 0.01);
        i.tick(NOW + 2 * STEP);
        assert_eq!(s.runs().len(), 2, "the limit is reached");
        i.tick(NOW + 86_400);
        assert_eq!(s.started(), ["1", "2", "3"]);
    });
}

#[test]
fn tokens_without_a_cost_are_priced_by_the_step_model() {
    let s = setup("pricing", "", "", 1);
    s.intake(|i| {
        i.tick(NOW);
        let mut runs = s.runs();
        runs[0].steps[0].spend.output = 1_000_000;
        assert_eq!(spent_today(&s.m.reg.home, &runs, NOW), 0);
        runs[0].pipeline.steps[0].model = Some("gpt-5-codex".into());
        assert_eq!(spent_today(&s.m.reg.home, &runs, NOW), 10_000_000);
    });
}

#[test]
fn consecutive_failures_trip_the_breaker() {
    let limits = "max_concurrent_runs = 1\nmax_consecutive_failures = 2";
    let s = setup("breaker", limits, "", 9);
    s.intake(|i| {
        let ends = [RunState::Failed, RunState::Done, RunState::Failed];
        for (n, state) in (0u64..).zip(ends) {
            i.tick(NOW + n * STEP);
            s.finish(state, NOW + n, 0.0);
        }
        i.tick(NOW + 3 * STEP);
        assert_eq!(s.runs().len(), 4, "a success in between resets the count");
        s.finish(RunState::Failed, NOW + 3, 0.0);
        i.tick(NOW + 4 * STEP);
        assert_eq!(s.runs().len(), 4, "two failures in a row");
    });
}

#[test]
fn an_item_claimed_elsewhere_is_skipped() {
    let mut s = setup("declined", "", "claim = \"branch\"", 2);
    s.claims.taken = vec!["#1".into()];
    s.intake(|i| {
        i.tick(NOW);
        i.tick(NOW + STEP);
    });
    assert_eq!(s.started(), ["2"]);
    assert_eq!(*s.claims.asked.lock().unwrap(), ["#1", "#2"], "asked once");
}

#[test]
fn cron_fires_once_per_slot() {
    let s = setup("cron", "", "", 0);
    let spec = |schedule: &str| TriggerSpec {
        source: TriggerKind::Cron,
        schedule: Some(schedule.into()),
        ..trust::snapshot_triggers(&s.wd)
            .map(|t| triggers::parse(&t.toml).expect("valid").triggers.remove(0))
            .expect("snapshot")
    };
    let resume = AtomicU64::new(0);
    let poll = |since, now| {
        let ctx = PollCtx {
            manager: &s.m,
            workdir: &s.wd,
            runs: &[],
            since,
            now,
            github_resume: &resume,
        };
        CronSource.poll(&ctx, &spec("0 12 * * *")).expect("poll")
    };
    assert!(poll(NOW - 60, NOW - 1).is_empty());
    let due = poll(NOW - 60, NOW + 5);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].branch_hint, format!("pa/cron-t-{NOW}"));
    assert!(poll(NOW + 5, NOW + 60).is_empty());
}

#[test]
fn a_branch_is_claimed_by_one_push() {
    let root = temp("claim");
    let git = |dir: &Path, args: &[&str]| {
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let all: Vec<&str> = (id.into_iter())
            .chain(["-c", "commit.gpgsign=false"])
            .chain(args.iter().copied())
            .collect();
        crate::assignments::git(dir, &all).expect("git")
    };
    let (origin, wd) = (root.join("origin"), root.join("wd"));
    std::fs::create_dir_all(&origin).expect("mkdir");
    std::fs::create_dir_all(&wd).expect("mkdir");
    git(&origin, &["init", "-q", "--bare"]);
    git(&wd, &["init", "-q", "-b", "main"]);
    git(&wd, &["remote", "add", "origin", &origin.to_string_lossy()]);
    git(&wd, &["commit", "-q", "--allow-empty", "-m", "one"]);
    assert!(GitBranchClaim.claim(&wd, &item(1)).is_err(), "no base yet");
    git(&wd, &["push", "-q", "origin", "main"]);
    let base = git(&wd, &["rev-parse", "HEAD"]);
    // local work is not published by a claim
    git(&wd, &["commit", "-q", "--allow-empty", "-m", "local"]);

    git(&wd, &["config", "push.followTags", "true"]);
    git(&wd, &["tag", "-a", "v9", "-m", "local", &base]);

    assert!(GitBranchClaim.claim(&wd, &item(1)).expect("claim"));
    assert_eq!(git(&origin, &["rev-parse", "pa/issue-1"]), base);
    assert_eq!(git(&origin, &["tag"]), "", "a local tag was published");
    // the same commit: a plain push would say "up to date" and succeed
    assert!(!GitBranchClaim.claim(&wd, &item(1)).expect("claim"));
    // an ancestor: a plain push would fast-forward it
    git(&wd, &["push", "-q", "origin", "main"]);
    assert!(!GitBranchClaim.claim(&wd, &item(1)).expect("claim"));
    assert_eq!(git(&origin, &["rev-parse", "pa/issue-1"]), base);

    git(&wd, &["remote", "set-url", "origin", "/nonexistent"]);
    let e = GitBranchClaim.claim(&wd, &item(2)).expect_err("no remote");
    assert!(e.to_string().contains("nonexistent"), "{e:#}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_stuck_command_is_killed_with_its_children() {
    let root = temp("stuck");
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "touch started; (sleep 1; touch survived) & wait"])
        .current_dir(&root);
    let e = output_within(&mut cmd, Duration::from_millis(300)).expect_err("times out");
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert!(root.join("started").exists());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!root.join("survived").exists(), "a child outlived the kill");
    let _ = std::fs::remove_dir_all(&root);
}

fn setup_local_waves(tag: &str, limits: &str, trigger: &str) -> Setup {
    let root = temp(tag);
    let (home, wd) = (root.join("home"), root.join("proj"));
    std::fs::create_dir_all(wd.join(".protoagent/pipelines")).expect("mkdir");
    std::fs::create_dir_all(&home).expect("mkdir");
    for name in ["p", "fix"] {
        std::fs::write(
            wd.join(format!(".protoagent/pipelines/{name}.toml")),
            format!("name = \"{name}\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n"),
        )
        .expect("write");
        let snap = trust::snapshot(&wd, name).expect("snapshot");
        trust::trust(&home, &snap).expect("trust");
    }
    std::fs::write(
        triggers::file(&wd),
        format!(
            "[limits]\n{limits}\n[[trigger]]\nid = \"waves\"\nsource = \"local_waves\"\n\
             interval = \"{STEP}s\"\npipeline = \"p\"\n{trigger}\n"
        ),
    )
    .expect("write");
    let snap = trust::snapshot_triggers(&wd).expect("snapshot");
    trust::trust_triggers(&home, &snap).expect("trust");
    protoagent_core::store::recent_add(&home, &wd.to_string_lossy(), &Default::default())
        .expect("recent");
    Setup {
        m: Manager::new(home, 0),
        root,
        wd,
        queue: Queue::default(),
        claims: Claims::default(),
    }
}

fn write_pack(wd: &Path, slug: &str, entry: &waves::QueueEntry, files: &[(&str, &str)]) -> PathBuf {
    let dir = wd.join(waves::DEFAULT_DIR).join(slug);
    std::fs::create_dir_all(&dir).expect("mkdir");
    for (name, body) in files {
        std::fs::write(dir.join(name), body).expect("write");
    }
    waves::write_queue_entry(&dir, entry).expect("write queue");
    dir
}

#[test]
fn local_waves_runs_waves_sequentially_and_preserves_raw_task() {
    let s = setup_local_waves("lw-seq", "max_concurrent_runs = 2", "");
    let w1 = "feat(core): wave one\n\nClose C1.\n";
    let w2 = "feat(core): wave two\n\nClose C2.\n";
    write_pack(
        &s.wd,
        "alpha",
        &waves::QueueEntry {
            v: 1,
            enqueued_at: NOW,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
        &[("wave-1.md", w1), ("wave-2.md", w2)],
    );
    let source = |kind| source_for(kind);
    let claim = |mode| claim_for(mode);
    let mut intake = Intake::new(&s.m, &source, &claim);
    intake.tick(NOW);
    let runs = s.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].ticket, "wave:alpha/wave-1");
    let task_path =
        s.wd.join(".protoagent/runs")
            .join(&runs[0].id)
            .join("task.md");
    assert_eq!(std::fs::read_to_string(task_path).expect("task"), w1);

    // While wave-1 is Running, wave-2 does not start.
    intake.tick(NOW + STEP);
    assert_eq!(s.runs().len(), 1);

    // While wave-1 is Paused or Failed, wave-2 still does not start.
    for state in [RunState::Paused, RunState::Failed] {
        let mut r = s.runs().remove(0);
        r.state = state;
        let path = s.wd.join(".protoagent/runs").join(&r.id).join("run.json");
        std::fs::write(path, serde_json::to_vec(&r).expect("json")).expect("write");
        intake.tick(NOW + 2 * STEP);
        assert_eq!(s.runs().len(), 1, "{state:?}");
    }

    // Once wave-1 is Done, wave-2 starts with raw contents.
    let mut r = s.runs().remove(0);
    r.state = RunState::Done;
    let path = s.wd.join(".protoagent/runs").join(&r.id).join("run.json");
    std::fs::write(path, serde_json::to_vec(&r).expect("json")).expect("write");
    intake.tick(NOW + 3 * STEP);
    let runs = s.runs();
    assert_eq!(runs.len(), 2);
    let r2 = runs
        .iter()
        .find(|r| r.ticket == "wave:alpha/wave-2")
        .expect("wave-2 run");
    let task2_path = s.wd.join(".protoagent/runs").join(&r2.id).join("task.md");
    assert_eq!(std::fs::read_to_string(task2_path).expect("task"), w2);

    // After restart (fresh Intake), completed waves are not restarted.
    s.finish(RunState::Done, NOW + 3 * STEP, 0.0);
    let mut fresh = Intake::new(&s.m, &source, &claim);
    fresh.tick(NOW + 4 * STEP);
    assert_eq!(s.runs().len(), 2);
}

#[test]
fn local_waves_respects_priority_paused_labels_and_parallel_epics() {
    let s = setup_local_waves(
        "lw-prio",
        "max_concurrent_runs = 2",
        "route_by_label = { approve = \"fix\" }",
    );
    write_pack(
        &s.wd,
        "paused-epic",
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 1,
            priority: -10,
            paused: true,
            from_wave: 1,
            labels: vec![],
        },
        &[("wave-1.md", "feat: paused\n")],
    );
    write_pack(
        &s.wd,
        "later-low",
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 100,
            priority: 1,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
        &[("wave-1.md", "feat: low\n")],
    );
    write_pack(
        &s.wd,
        "urgent",
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 200,
            priority: -1,
            paused: false,
            from_wave: 1,
            labels: vec!["approve".into()],
        },
        &[("wave-1.md", "feat: urgent\n")],
    );
    write_pack(
        &s.wd,
        "fifo-first",
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 50,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
        &[("wave-1.md", "feat: fifo\n")],
    );

    let source = |kind| source_for(kind);
    let claim = |mode| claim_for(mode);
    let mut intake = Intake::new(&s.m, &source, &claim);
    intake.tick(NOW);
    let runs = s.runs();
    assert_eq!(runs.len(), 2, "two independent epics run in parallel");
    let urgent = runs
        .iter()
        .find(|r| r.ticket == "wave:urgent/wave-1")
        .expect("urgent started");
    assert_eq!(urgent.pipeline.name, "fix", "routed by label");
    let fifo = runs
        .iter()
        .find(|r| r.ticket == "wave:fifo-first/wave-1")
        .expect("fifo-first started before later-low");
    assert_eq!(fifo.pipeline.name, "p");
}

#[cfg(unix)]
#[test]
fn local_waves_rejects_symlink_escape() {
    use std::os::unix::fs::symlink;
    let s = setup_local_waves("lw-symlink", "max_concurrent_runs = 2", "");
    let secret = s.root.join("outside.md");
    std::fs::write(&secret, "secret\n").expect("write");
    let dir = s.wd.join(waves::DEFAULT_DIR).join("escape");
    std::fs::create_dir_all(&dir).expect("mkdir");
    symlink(&secret, dir.join("wave-1.md")).expect("symlink");
    waves::write_queue_entry(
        &dir,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: NOW,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .expect("write queue");

    let source = |kind| source_for(kind);
    let claim = |mode| claim_for(mode);
    let mut intake = Intake::new(&s.m, &source, &claim);
    intake.tick(NOW);
    assert!(s.runs().is_empty(), "escaping symlink must not start a run");
}

#[cfg(unix)]
#[test]
fn local_waves_rejects_waves_dir_symlink_outside_workdir() {
    use std::os::unix::fs::symlink;
    let s = setup_local_waves("lw-dir-symlink", "max_concurrent_runs = 2", "");
    let outside = s.root.join("outside-changes");
    let pack = outside.join("alpha");
    std::fs::create_dir_all(&pack).expect("mkdir");
    std::fs::write(pack.join("wave-1.md"), "feat: escape\n").expect("write");
    waves::write_queue_entry(
        &pack,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: NOW,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .expect("write queue");
    symlink(&outside, s.wd.join(waves::DEFAULT_DIR)).expect("symlink");

    let source = |kind| source_for(kind);
    let claim = |mode| claim_for(mode);
    let mut intake = Intake::new(&s.m, &source, &claim);
    intake.tick(NOW);
    assert!(
        s.runs().is_empty(),
        "waves dir symlink outside workdir must not start a run"
    );
}

#[test]
fn intake_telemetry_populates_last_note_and_last_polled_at() {
    let s = setup(
        "telemetry",
        "max_concurrent_runs = 1\nmax_consecutive_failures = 1",
        "",
        1,
    );
    s.intake(|i| {
        i.tick(NOW);
        s.finish(RunState::Failed, NOW, 0.0);
        i.tick(NOW + STEP);
    });
    let st =
        s.m.intake_status(&s.wd.to_string_lossy())
            .expect("intake_status");
    assert_eq!(st.state, IntakeState::Breaker);
    assert!(st.breaker_tripped);
    assert_eq!(st.last_tick_at, Some(NOW + STEP));
    assert_eq!(st.triggers.len(), 1);
    assert_eq!(st.triggers[0].last_polled_at, Some(NOW + STEP));
    assert!(
        st.last_note
            .as_deref()
            .is_some_and(|n| n.contains("failed runs in a row")),
        "{:?}",
        st.last_note
    );
    assert!(
        st.triggers[0]
            .last_note
            .as_deref()
            .is_some_and(|n| n.contains("failed runs in a row")),
        "{:?}",
        st.triggers[0].last_note
    );

    // Untrusted triggers.toml populates project-level note too.
    let file = triggers::file(&s.wd);
    let orig = std::fs::read_to_string(&file).expect("read");
    std::fs::write(&file, format!("{orig}# tampered\n")).expect("write");
    s.intake(|i| i.tick(NOW + 2 * STEP));
    let st2 =
        s.m.intake_status(&s.wd.to_string_lossy())
            .expect("intake_status");
    assert_eq!(st2.state, IntakeState::Blocked);
    assert!(
        st2.last_note
            .as_deref()
            .is_some_and(|n| n.contains("not trusted")),
        "{:?}",
        st2.last_note
    );
}
