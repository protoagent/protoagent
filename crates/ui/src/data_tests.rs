use super::*;

#[test]
fn run_doc_filter_and_cap_work_for_remote_and_local() {
    for ok in [
        "task.md",
        "summary.md",
        "retro.md",
        "pr-body.md",
        "handoff-implement.md",
    ] {
        assert!(keep_run_doc(ok), "should keep {ok}");
    }
    for skip in ["run.json", "notes.txt", "handoff-implement.txt"] {
        assert!(!keep_run_doc(skip), "should skip {skip}");
    }
    let short = cap_run_doc(b"hello\nworld");
    assert_eq!(short, "hello\nworld");

    let many = (0..=RUN_DOC_MAX_LINES)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let capped = cap_run_doc(many.as_bytes());
    assert!(capped.ends_with("\n…(truncated)"));
}

#[test]
fn select_remote_runs_keeps_all_active_and_caps_finished_newest_first() {
    use protoagent_core::pipeline::{Run, RunState};
    let base: Run = serde_json::from_str(include_str!(
        "../../core/tests/fixtures/pipeline/run-running.json"
    ))
    .expect("run-running.json parses");
    let mut runs = Vec::new();
    for i in 0..(MAX_REMOTE_RUN_FILES + 5) {
        let mut r = base.clone();
        r.id = format!("fin-{i:02}");
        r.state = RunState::Done;
        r.created_at = format!("2026-12-25T10:{i:02}:00Z");
        runs.push(r);
    }
    let mut act = base;
    act.id = "active-1".into();
    act.state = RunState::Running;
    runs.push(act);

    let picked = select_remote_runs(&runs);
    assert_eq!(picked.len(), MAX_REMOTE_RUN_FILES + 1);
    assert_eq!(picked[0].id, "active-1");
    assert_eq!(picked[1].id, format!("fin-{:02}", MAX_REMOTE_RUN_FILES + 4));
    assert!(!picked.iter().any(|r| r.id == "fin-00"));
}

#[test]
fn artifacts_of_uses_the_index_and_falls_back_to_a_scan() {
    let art = |assign: &str, url: &str| UiArtifact {
        assign: assign.into(),
        url: url.into(),
        ..Default::default()
    };
    let urls = |p: &ProjectState, id| {
        p.artifacts_of(id)
            .map(|x| x.url.clone())
            .collect::<Vec<_>>()
    };
    let list = vec![art("a", "1"), art("b", "2"), art("a", "3")];
    let mut p = ProjectState::default();
    p.set_artifacts(list.clone());
    assert_eq!(urls(&p, "a"), ["1", "3"]);
    assert_eq!(urls(&p, "b"), ["2"]);
    assert!(urls(&p, "c").is_empty());
    // set directly, without the index: same answer
    let direct = ProjectState {
        artifacts: list,
        ..Default::default()
    };
    assert_eq!(urls(&direct, "a"), ["1", "3"]);
    // pushed after set_artifacts: the index is stale, the scan finds it
    p.artifacts.push(art("a", "4"));
    assert_eq!(urls(&p, "a"), ["1", "3", "4"]);
    assert!(urls(&ProjectState::default(), "a").is_empty());
}

#[test]
fn set_sessions_shares_one_list_and_keeps_peaks() {
    let list = std::sync::Arc::new(vec![SessionInfo {
        name: "a".into(),
        peak_kb: 7,
        ..Default::default()
    }]);
    let (mut p, mut q) = (ProjectState::default(), ProjectState::default());
    p.peaks.insert("a".into(), 9);
    q.assignments.push(protoagent_core::store::Assignment {
        id: "a".into(),
        ..Default::default()
    });
    let mut other = ProjectState::default();
    p.set_sessions(&list);
    q.set_sessions(&list);
    other.set_sessions(&list);
    assert!(
        other.peaks.is_empty(),
        "another project's session gets no peak"
    );
    assert!(
        std::sync::Arc::ptr_eq(&p.daemon_status, &list),
        "no copy per project"
    );
    assert!(std::sync::Arc::ptr_eq(&q.daemon_status, &list));
    assert_eq!((p.peaks["a"], q.peaks["a"]), (9, 7), "peaks only grow");
}

#[test]
fn ago_is_compact() {
    assert_eq!(ago(&protoagent_protocol::now_rfc3339()), "now");
    assert_eq!(ago("not a time"), "—");
}

// the session_state table lives in protoagent_ui_lib::model
#[test]
fn running_counts_what_the_rows_show() {
    let a = |id: &str| Assignment {
        id: id.into(),
        ..Default::default()
    };
    let info = |name: &str, idle| SessionInfo {
        name: name.into(),
        status: protoagent_protocol::Status::Running,
        idle,
        ..Default::default()
    };
    let list = [a("busy"), a("between-turns"), a("gone")];
    let daemon = [info("busy", false), info("between-turns", true)];
    assert_eq!(count_state(&list, &daemon, SessionState::Running), 1);
    assert_eq!(count_state(&list, &daemon, SessionState::Done), 1);
    assert_eq!(count_state(&list, &daemon, SessionState::Stopped), 1);
}

#[test]
fn dot_status_reads_the_daemon() {
    let a = Assignment {
        id: "a1".into(),
        ..Default::default()
    };
    let p = ProjectState {
        daemon_status: vec![SessionInfo {
            name: "a1".into(),
            status: protoagent_protocol::Status::Running,
            waiting_since: "2026-10-27T10:00:00Z".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    };
    assert_eq!(p.dot_status(&a), SessionState::Waiting);
    let mut p = ProjectState {
        review: ["a1".to_string()].into(),
        ..p
    };
    assert_eq!(
        p.dot_status(&a),
        SessionState::Waiting,
        "a question beats a PR"
    );
    let s = &mut std::sync::Arc::make_mut(&mut p.daemon_status)[0];
    s.idle = true;
    s.waiting_since.clear();
    assert_eq!(
        p.dot_status(&a),
        SessionState::Ready,
        "a finished turn does not"
    );
}

#[test]
fn a_closed_session_leaves_the_card() {
    let a = |id: &str, closed| Assignment {
        id: id.into(),
        closed,
        ..Default::default()
    };
    let moved = Assignment {
        moved_to: "mac".into(),
        ..a("moved", false)
    };
    let p = ProjectSummary {
        assignments: vec![a("open", false), a("shut", true), moved],
        disk_bytes: 12_345,
        has_config: true,
        has_tokens: true,
        ..Default::default()
    };
    let c = super::card(&NodeId::local(), p, &[]);
    let ids: Vec<&str> = c.assignments.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        (
            ids,
            c.total,
            c.history_count,
            c.disk_bytes,
            c.has_config,
            c.has_tokens
        ),
        (vec!["open"], 1, 2, 12_345, true, true),
        "a moved session leaves it too"
    );
}

fn card(path: &str, ids: &[&str]) -> HomeCard {
    HomeCard {
        path: path.into(),
        assignments: ids
            .iter()
            .map(|id| Assignment {
                id: (*id).into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn rail_order_pins_then_manual_then_new() {
    let cards = [
        card("/a", &[]),
        card("/b", &[]),
        card("/c", &[]),
        card("/d", &[]),
    ];
    // "/gone" was deleted: ignored; "/d" is unknown: last, after the manual order
    let order = ["/c", "/gone", "/b", "/a"].map(ProjectKey::local);
    let pinned = BTreeSet::from([ProjectKey::local("/a")]);
    let got: Vec<&str> = rail_order(&cards, &order, &pinned)
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(got, ["/a", "/c", "/b", "/d"]);
}

#[test]
fn flat_sessions_numbers_include_collapsed_projects() {
    let cards = [card("/a", &["a1", "a2"]), card("/b", &["b1", "b2", "b3"])];
    let refs: Vec<&HomeCard> = cards.iter().collect();
    // /a is collapsed in the rail, yet its sessions keep numbers 1–2 so /b stays at 3–5;
    // b3 was dragged to the top of /b
    let order = HashMap::from([(
        ProjectKey::local("/b"),
        vec!["b3".into(), "b1".into(), "b2".into()],
    )]);
    let got: Vec<&str> = flat_sessions(&refs, &order)
        .iter()
        .map(|(_, a)| a.id.as_str())
        .collect();
    assert_eq!(got, ["a1", "a2", "b3", "b1", "b2"]);
}

#[test]
fn state_from_sorts_closed_sessions_newest_first() {
    let mk = |id: &str, updated_at: &str, closed: bool| Assignment {
        id: id.into(),
        updated_at: updated_at.into(),
        closed,
        ..Default::default()
    };
    let snap = protoagent_core::project::ProjectSnapshot {
        path: "/p".into(),
        assignments: vec![
            mk("mid", "2026-12-15T09:00:00Z", true),
            mk("open", "2026-12-15T11:00:00Z", false),
            mk("old", "2026-12-14T08:00:00Z", true),
            mk("fresh", "2026-12-15T10:59:00Z", true),
        ],
        turns: HashMap::from([("s1".into(), 4)]),
        ..Default::default()
    };
    let st = state_from(&NodeId::local(), snap, false);
    let closed_ids: Vec<&str> = st.closed.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(closed_ids, ["fresh", "mid", "old"]);
    assert_eq!(st.assignments.len(), 1);
    assert_eq!(st.turns.get("s1"), Some(&4));
}

#[test]
fn info_of_uses_session_index_and_stays_in_sync_with_set_sessions() {
    let mk = |name: &str, peak_kb: u64| SessionInfo {
        name: name.into(),
        peak_kb,
        ..Default::default()
    };
    let list1 = std::sync::Arc::new(vec![mk("a", 10), mk("b", 20), mk("a", 99)]);
    let index1 = index_sessions(&list1);
    let (mut p, mut q) = (ProjectState::default(), ProjectState::default());
    p.set_sessions_with_index(&list1, &index1);
    q.set_sessions_with_index(&list1, &index1);

    assert!(std::sync::Arc::ptr_eq(&p.session_index, &q.session_index));
    assert_eq!(p.info_of("a").map(|s| s.peak_kb), Some(10));
    assert_eq!(p.info_of("b").map(|s| s.peak_kb), Some(20));
    assert!(p.info_of("missing").is_none());

    // Replacing the list reorders/removes entries and keeps lookups accurate.
    let list2 = std::sync::Arc::new(vec![mk("b", 30), mk("c", 40)]);
    p.set_sessions(&list2);
    assert!(p.info_of("a").is_none());
    assert_eq!(p.info_of("b").map(|s| s.peak_kb), Some(30));
    assert_eq!(p.info_of("c").map(|s| s.peak_kb), Some(40));

    // Direct mutation in tests invalidates the length guard and falls back cleanly.
    std::sync::Arc::make_mut(&mut p.daemon_status).push(mk("d", 50));
    assert_eq!(p.info_of("d").map(|s| s.peak_kb), Some(50));
}

#[test]
fn rail_order_and_ordered_preserve_first_match_and_unlisted() {
    let card = |path: &str| HomeCard {
        node: NodeId::local(),
        path: path.into(),
        ..Default::default()
    };
    let cards = [card("/a"), card("/b"), card("/c"), card("/d")];
    let pinned = BTreeSet::from([ProjectKey::local("/d")]);
    let order = vec![
        ProjectKey::local("/c"),
        ProjectKey::local("/b"),
        ProjectKey::local("/c"),
    ];
    let got_paths: Vec<&str> = rail_order(cards.iter(), &order, &pinned)
        .into_iter()
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(got_paths, ["/d", "/c", "/b", "/a"]);

    let mk = |id: &str| Assignment {
        id: id.into(),
        ..Default::default()
    };
    let list = [mk("a"), mk("b"), mk("c"), mk("d")];
    let ord = vec!["c".into(), "a".into(), "c".into()];
    let got_ids: Vec<&str> = ordered(&list, Some(&ord))
        .into_iter()
        .map(|a| a.id.as_str())
        .collect();
    assert_eq!(got_ids, ["b", "d", "c", "a"]);
}
