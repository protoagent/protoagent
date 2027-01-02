//! Integration tests for `Request::IntakeStatus` and `Request::IntakeAction` over real Unix
//! sockets, including step `ctl.sock` (`ClientRole::Step`) denial and symlink-escape guards.

mod common;

use protoagent_core::pipeline::{
    self, trust, waves, HistoryItem, Pipeline, Run, RunState, Step, StepRun, StepSpend, StepState,
};
use protoagent_core::store;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::{is_denied, now_rfc3339, IntakeActionKind, IntakeState};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn setup(tag: &str) -> (Cleanup, PathBuf, PathBuf, Arc<Manager>, PathBuf) {
    let root = common::temp_home(tag);
    let home = root.join("home");
    let wd = root.join("proj");
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::fs::create_dir_all(&wd).unwrap();
    let wd = std::fs::canonicalize(&wd).unwrap();
    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);
    (Cleanup(root), home, wd, manager, sock)
}

fn write_run(wd: &Path, run: &Run) {
    let dir = wd.join(".protoagent/runs").join(&run.id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("run.json"),
        serde_json::to_vec_pretty(run).unwrap(),
    )
    .unwrap();
}

fn step_spec(id: &str) -> Step {
    pipeline::parse(
        &format!("name = \"t\"\n[[step]]\nid = \"{id}\"\nrun = \"true\"\n"),
        &[],
    )
    .expect("parse step")
    .steps
    .remove(0)
}

fn base_run(id: &str, ticket: &str, state: RunState, created_at: &str) -> Run {
    Run {
        v: 1,
        id: id.into(),
        pipeline: Pipeline {
            name: "feature-wave-draft".into(),
            description: String::new(),
            worktree: true,
            max_minutes: 60,
            max_usd: None,
            max_concurrent_agents: None,
            steps: vec![step_spec("impl"), step_spec("audit")],
        },
        roles: vec![],
        workdir: String::new(),
        worktree: String::new(),
        branch: String::new(),
        base: String::new(),
        tree: String::new(),
        state,
        cursor: 0,
        steps: vec![StepRun::default(), StepRun::default()],
        history: vec![],
        created_at: created_at.into(),
        now: String::new(),
        held_secs: 0,
        held_since: String::new(),
        headless: true,
        replay_base_usd: 0.0,
        replay_stale: vec![],
        ticket: ticket.into(),
        links: Default::default(),
    }
}

#[test]
fn intake_status_reports_unconfigured_blocked_paused_breaker_and_active_states() {
    let (_c, home, wd, _manager, sock) = setup("pa-intake-status");
    let wd_str = wd.to_string_lossy().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();

    // 1. Neither triggers.toml nor wave packs -> Unconfigured with no findings.
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Unconfigured);
    assert!(!st.has_triggers_file);
    assert!(st.findings.is_empty());
    assert!(st.packs.is_empty());

    // 2. Add triggers.toml and pipeline (untrusted, not in recent.json) -> Blocked.
    std::fs::create_dir_all(wd.join(".protoagent/pipelines")).unwrap();
    std::fs::write(
        wd.join(".protoagent/pipelines/feature-wave-draft.toml"),
        "name = \"feature-wave-draft\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        wd.join(".protoagent/triggers.toml"),
        "[limits]\nmax_concurrent_runs = 2\nmax_consecutive_failures = 1\ndaily_max_usd = 10.0\n\
         [[trigger]]\nid = \"waves\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"feature-wave-draft\"\n",
    )
    .unwrap();
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Blocked);
    assert!(st.has_triggers_file);
    let codes: Vec<&str> = st.findings.iter().map(|f| f.code.as_str()).collect();
    assert!(codes.contains(&"triggers_untrusted"), "{codes:?}");
    assert!(codes.contains(&"pipeline_untrusted"), "{codes:?}");
    assert!(codes.contains(&"not_in_recent"), "{codes:?}");

    // 3. Trust triggers + pipeline and add to recent.json -> Active.
    trust::trust_triggers(&home, &trust::snapshot_triggers(&wd).unwrap()).unwrap();
    trust::trust(&home, &trust::snapshot(&wd, "feature-wave-draft").unwrap()).unwrap();
    store::recent_add(&home, &wd_str, &Default::default()).unwrap();
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Active);
    assert!(st.findings.is_empty(), "{:?}", st.findings);

    // 4. Add a queued wave pack with enriched done + failed runs, PR link, and reports.
    let pack_dir = wd.join(".protoagent/changes/epic-a");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("wave-1.md"), "# feat: first wave\nbody\n").unwrap();
    std::fs::write(pack_dir.join("wave-2.md"), "feat: second wave\n").unwrap();
    waves::write_queue_entry(
        &pack_dir,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 100,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .unwrap();

    let now = now_rfc3339();
    let day = &now[..10];
    let t1 = format!("{day}T00:00:00+00:00");
    let t2 = format!("{day}T00:00:01+00:00");
    let mut r1 = base_run("r1", "wave:epic-a/wave-1", RunState::Done, &t1);
    r1.now = t1.clone();
    r1.steps[0].state = StepState::Done {
        assignment: Some("a1".into()),
        ended_at: t1.clone(),
    };
    r1.steps[0].spend = StepSpend {
        cost_usd: 1.5,
        ..Default::default()
    };
    r1.steps[1].state = StepState::Done {
        assignment: Some("a2".into()),
        ended_at: t1.clone(),
    };
    r1.links
        .insert("pr".into(), "https://github.com/org/repo/pull/999".into());
    r1.history.push(HistoryItem {
        at: t1.clone(),
        step: "audit".into(),
        attempt: 0,
        event: "handoff".into(),
        detail: String::new(),
        spent: StepSpend::default(),
    });
    write_run(&wd, &r1);
    std::fs::write(wd.join(".protoagent/runs/r1/summary.md"), "# Summary\n").unwrap();
    std::fs::write(wd.join(".protoagent/runs/r1/retro.md"), "# Retro\n").unwrap();

    let mut r2 = base_run("r2", "wave:epic-a/wave-2", RunState::Failed, &t2);
    r2.cursor = 1;
    r2.steps[0].state = StepState::Done {
        assignment: Some("a3".into()),
        ended_at: t2.clone(),
    };
    r2.steps[1].state = StepState::Failed {
        assignment: None,
        reason: "gate exit 1".into(),
    };
    r2.steps[1].spend = StepSpend {
        cost_usd: 0.75,
        ..Default::default()
    };
    r2.history.push(HistoryItem {
        at: t2,
        step: "audit".into(),
        attempt: 0,
        event: "failed".into(),
        detail: "gate exit 1".into(),
        spent: StepSpend::default(),
    });
    write_run(&wd, &r2);

    // Breaker trips because last settled run (r2) failed and max_consecutive_failures = 1.
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Breaker);
    assert!(st.breaker_tripped);
    assert_eq!(st.consecutive_failures, 1);
    assert_eq!(st.daily_spent_micro_usd, 2_250_000);
    assert_eq!(st.daily_max_micro_usd, Some(10_000_000));
    assert_eq!(st.packs.len(), 1);
    let pack = &st.packs[0];
    assert_eq!(pack.slug, "epic-a");
    assert_eq!(pack.state, "failed");
    assert_eq!(
        (pack.done_waves, pack.total_waves, pack.pr_count),
        (1, 2, 1)
    );
    assert!((pack.total_cost_usd - 2.25).abs() < 1e-6);
    assert_eq!(pack.waves[0].title, "feat: first wave");
    assert_eq!(pack.waves[0].pr_label.as_deref(), Some("#999"));
    assert!(pack.waves[0].has_summary && pack.waves[0].has_retro);
    assert_eq!(pack.waves[1].current_step.as_deref(), Some("audit"));
    assert_eq!(
        pack.waves[1].error_note.as_deref(),
        Some("audit: gate exit 1")
    );
    assert_eq!(pack.waves[1].steps.len(), 2);

    // 5. PAUSE overrides breaker/active into Paused.
    conn.intake_action(&wd_str, IntakeActionKind::PauseIntake)
        .unwrap();
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Paused);
    assert!(st.paused);
    conn.intake_action(&wd_str, IntakeActionKind::ResumeIntake)
        .unwrap();
    assert!(!wd.join(".protoagent/PAUSE").exists());
}

#[test]
fn intake_action_mutates_pause_and_packs_safely_and_rejects_escapes() {
    let (_c, _home, wd, manager, sock) = setup("pa-intake-action");
    let wd_str = wd.to_string_lossy().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();

    let pack_dir = wd.join(".protoagent/changes/epic-b");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("spec.md"), "# Spec\n").unwrap();
    std::fs::write(pack_dir.join("wave-1.md"), "feat: one\n").unwrap();
    waves::write_queue_entry(
        &pack_dir,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 100,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .unwrap();

    let g0 = manager.reg.projects_gen();
    conn.intake_action(&wd_str, IntakeActionKind::PauseIntake)
        .unwrap();
    assert!(wd.join(".protoagent/PAUSE").is_file());
    assert!(manager.reg.projects_gen() > g0);

    let g1 = manager.reg.projects_gen();
    conn.intake_action(
        &wd_str,
        IntakeActionKind::PausePack {
            slug: "epic-b".into(),
        },
    )
    .unwrap();
    let entry: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(pack_dir.join("queue.json")).unwrap()).unwrap();
    assert!(entry.paused);
    assert!(manager.reg.projects_gen() > g1);

    conn.intake_action(
        &wd_str,
        IntakeActionKind::ResumePack {
            slug: "epic-b".into(),
        },
    )
    .unwrap();
    let entry: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(pack_dir.join("queue.json")).unwrap()).unwrap();
    assert!(!entry.paused);

    // Invalid slugs and symlink escapes are rejected without touching files.
    assert!(conn
        .intake_action(
            &wd_str,
            IntakeActionKind::PausePack {
                slug: "../evil".into(),
            },
        )
        .is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = wd.parent().unwrap().join("outside-queue.json");
        std::fs::write(&outside, r#"{"v":1,"enqueued_at":1}"#).unwrap();
        let sym_pack = wd.join(".protoagent/changes/sym");
        std::fs::create_dir_all(&sym_pack).unwrap();
        symlink(&outside, sym_pack.join("queue.json")).unwrap();
        assert!(conn
            .intake_action(&wd_str, IntakeActionKind::RemovePack { slug: "sym".into() },)
            .is_err());
        assert!(outside.exists(), "outside file must not be removed");
    }

    // RemovePack removes only queue.json, leaving spec.md and wave-1.md intact.
    conn.intake_action(
        &wd_str,
        IntakeActionKind::RemovePack {
            slug: "epic-b".into(),
        },
    )
    .unwrap();
    assert!(!pack_dir.join("queue.json").exists());
    assert!(pack_dir.join("spec.md").exists());
    assert!(pack_dir.join("wave-1.md").exists());
}

#[test]
fn intake_action_is_denied_on_step_ctl_socket() {
    struct DaemonGuard(std::process::Child);
    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            let _ = protoagent_sys::send_sigterm(self.0.id() as i32);
            let _ = self.0.wait();
        }
    }

    let root = common::temp_home("pa-intake-ctl");
    let _c = Cleanup(root.clone());
    let home = root.join("home");
    let wd = root.join("proj");
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::fs::create_dir_all(home.join("agents.d")).unwrap();
    std::fs::create_dir_all(wd.join(".protoagent/pipelines")).unwrap();
    let wd = std::fs::canonicalize(&wd).unwrap();
    let wd_str = wd.to_string_lossy().to_string();
    store::project_init(&wd_str, "proj", "").unwrap();
    std::fs::write(
        home.join("agents.d/fake.toml"),
        "name = \"fake\"\nlaunch = \"sleep 30\"\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    std::fs::write(
        wd.join(".protoagent/pipelines/ctlpipe.toml"),
        "name = \"ctlpipe\"\nworktree = false\n[[step]]\nid = \"s0\"\nagent = \"fake\"\n",
    )
    .unwrap();

    let pack_dir = wd.join(".protoagent/changes/epic-c");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("wave-1.md"), "feat: one\n").unwrap();
    waves::write_queue_entry(
        &pack_dir,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 100,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .unwrap();

    let _daemon = DaemonGuard(common::spawn_daemon(&home));
    let sock = home.join("daemon.sock");
    let timeout = std::time::Duration::from_secs(15);
    common::wait_for("daemon up", timeout, || Connection::available_at(&sock));

    let mut main_conn = Connection::connect_to(&sock).unwrap();
    let started = main_conn
        .run_start(&wd_str, "ctlpipe", "t", true, false)
        .unwrap();
    let run_id = started["id"].as_str().unwrap().to_string();
    let mut assignment = String::new();
    common::wait_for("s0 running", timeout, || {
        let Ok(runs) = main_conn.runs(&wd_str) else {
            return false;
        };
        let Some(r) = runs
            .as_array()
            .and_then(|a| a.iter().find(|r| r["id"] == run_id))
        else {
            return false;
        };
        if r["steps"][0]["state"] == "running" {
            if let Some(a) = r["steps"][0]["assignment"].as_str() {
                assignment = a.to_string();
                return true;
            }
        }
        false
    });

    let ctl_sock = home.join("ctl").join(format!("{assignment}.sock"));
    common::wait_for("ctl socket ready", timeout, || {
        Connection::available_at(&ctl_sock)
    });
    let mut ctl_conn = Connection::connect_to(&ctl_sock).unwrap();

    for action in [
        IntakeActionKind::PauseIntake,
        IntakeActionKind::ResumeIntake,
        IntakeActionKind::PausePack {
            slug: "epic-c".into(),
        },
        IntakeActionKind::ResumePack {
            slug: "epic-c".into(),
        },
        IntakeActionKind::RemovePack {
            slug: "epic-c".into(),
        },
    ] {
        let err = ctl_conn.intake_action(&wd_str, action.clone()).unwrap_err();
        assert!(
            is_denied(&err),
            "{action:?}: expected ERR_DENIED, got {err:#}"
        );
    }
    let err = ctl_conn.intake_status(&wd_str).unwrap_err();
    assert!(
        is_denied(&err),
        "expected ERR_DENIED for intake_status, got {err:#}"
    );

    // Nothing on disk was modified by the denied step socket requests.
    assert!(!wd.join(".protoagent/PAUSE").exists());
    let entry: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(pack_dir.join("queue.json")).unwrap()).unwrap();
    assert!(!entry.paused);
}

#[test]
fn intake_status_blocks_queued_packs_without_local_waves_trigger() {
    let (_c, home, wd, _manager, sock) = setup("pa-intake-no-lw");
    let wd_str = wd.to_string_lossy().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();

    std::fs::create_dir_all(wd.join(".protoagent/pipelines")).unwrap();
    std::fs::write(
        wd.join(".protoagent/pipelines/p.toml"),
        "name = \"p\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n",
    )
    .unwrap();
    std::fs::write(
        wd.join(".protoagent/triggers.toml"),
        "[[trigger]]\nid = \"gh\"\nsource = \"github_issues\"\ninterval = \"30s\"\npipeline = \"p\"\n",
    )
    .unwrap();
    trust::trust_triggers(&home, &trust::snapshot_triggers(&wd).unwrap()).unwrap();
    trust::trust(&home, &trust::snapshot(&wd, "p").unwrap()).unwrap();
    store::recent_add(&home, &wd_str, &Default::default()).unwrap();

    // Without queued packs, github_issues-only config stays Active.
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.state, IntakeState::Active);
    assert!(st.findings.is_empty(), "{:?}", st.findings);

    // Once a pack is queued without a local_waves trigger, status flips to Blocked.
    let pack_dir = wd.join(".protoagent/changes/epic-deadend");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("wave-1.md"), "feat: stalled\n").unwrap();
    waves::write_queue_entry(
        &pack_dir,
        &waves::QueueEntry {
            v: 1,
            enqueued_at: 100,
            priority: 0,
            paused: false,
            from_wave: 1,
            labels: vec![],
        },
    )
    .unwrap();
    let st = conn.intake_status(&wd_str).unwrap().expect("status");
    assert_eq!(st.packs.len(), 1);
    assert_eq!(st.state, IntakeState::Blocked);
    assert!(
        st.findings
            .iter()
            .any(|f| f.code == "no_local_waves_trigger"),
        "expected no_local_waves_trigger finding, got {:?}",
        st.findings
    );
}

#[test]
fn intake_action_handles_multi_dir_drafts_errors_ambiguity_and_symlink_pack_dirs() {
    let (_c, _home, wd, _manager, sock) = setup("pa-intake-multidir");
    let wd_str = wd.to_string_lossy().to_string();
    let mut conn = Connection::connect_to(&sock).unwrap();

    std::fs::create_dir_all(wd.join(".protoagent")).unwrap();
    std::fs::write(
        wd.join(".protoagent/triggers.toml"),
        "[[trigger]]\nid = \"a\"\nsource = \"local_waves\"\ninterval = \"30s\"\ndir = \"waves-a\"\npipeline = \"p\"\n\
         [[trigger]]\nid = \"b\"\nsource = \"local_waves\"\ninterval = \"30s\"\ndir = \"waves-b\"\npipeline = \"p\"\n",
    )
    .unwrap();

    let draft_a = wd.join("waves-a/epic-m");
    let queued_b = wd.join("waves-b/epic-m");
    std::fs::create_dir_all(&draft_a).unwrap();
    std::fs::create_dir_all(&queued_b).unwrap();
    std::fs::write(draft_a.join("wave-1.md"), "feat: draft\n").unwrap();
    std::fs::write(queued_b.join("wave-1.md"), "feat: queued\n").unwrap();
    let entry = waves::QueueEntry {
        v: 1,
        enqueued_at: 100,
        priority: 0,
        paused: false,
        from_wave: 1,
        labels: vec![],
    };
    waves::write_queue_entry(&queued_b, &entry).unwrap();

    // 1. Draft in waves-a must not shadow queued pack in waves-b.
    conn.intake_action(
        &wd_str,
        IntakeActionKind::PausePack {
            slug: "epic-m".into(),
        },
    )
    .unwrap();
    let got_b: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(queued_b.join("queue.json")).unwrap()).unwrap();
    assert!(got_b.paused);
    assert!(!draft_a.join("queue.json").exists());

    // 2. Error in waves-a (escaping symlink) must not block acting on waves-b.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = wd.parent().unwrap().join("outside-waves");
        std::fs::create_dir_all(&outside).unwrap();
        let waves_a = wd.join("waves-a");
        std::fs::remove_dir_all(&waves_a).unwrap();
        symlink(&outside, &waves_a).unwrap();
        conn.intake_action(
            &wd_str,
            IntakeActionKind::ResumePack {
                slug: "epic-m".into(),
            },
        )
        .unwrap();
        let got_b: waves::QueueEntry =
            serde_json::from_slice(&std::fs::read(queued_b.join("queue.json")).unwrap()).unwrap();
        assert!(!got_b.paused);
        std::fs::remove_file(&waves_a).unwrap();
        std::fs::create_dir_all(&draft_a).unwrap();
    }

    // 3. Queued in both waves-a and waves-b is refused as ambiguous without modifying either.
    waves::write_queue_entry(&draft_a, &entry).unwrap();
    let err = conn
        .intake_action(
            &wd_str,
            IntakeActionKind::PausePack {
                slug: "epic-m".into(),
            },
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("ambiguous")
            || (err.to_string().contains("waves-a") && err.to_string().contains("waves-b")),
        "{err:#}"
    );
    let a_after: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(draft_a.join("queue.json")).unwrap()).unwrap();
    let b_after: waves::QueueEntry =
        serde_json::from_slice(&std::fs::read(queued_b.join("queue.json")).unwrap()).unwrap();
    assert!(!a_after.paused && !b_after.paused);

    // 4. Intra-waves symlinked pack_dir must not allow RemovePack to delete target queue.json.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_pack = wd.join("waves-b/real-pack");
        std::fs::create_dir_all(&real_pack).unwrap();
        std::fs::write(real_pack.join("wave-1.md"), "feat: real\n").unwrap();
        waves::write_queue_entry(&real_pack, &entry).unwrap();
        symlink(&real_pack, wd.join("waves-b/alias-pack")).unwrap();
        let err = conn
            .intake_action(
                &wd_str,
                IntakeActionKind::RemovePack {
                    slug: "alias-pack".into(),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains("symlinked"), "{err:#}");
        assert!(real_pack.join("queue.json").exists());
    }

    // 5. Draft-only pack reports "is not queued".
    let draft_only = wd.join("waves-b/draft-only");
    std::fs::create_dir_all(&draft_only).unwrap();
    let err = conn
        .intake_action(
            &wd_str,
            IntakeActionKind::PausePack {
                slug: "draft-only".into(),
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("is not queued"), "{err:#}");
}
