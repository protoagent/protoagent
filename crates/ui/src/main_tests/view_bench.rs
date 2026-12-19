use super::super::*;
use crate::data::{HomeCard, UiArtifact};

/// One project with `n` sessions and `per` PR artifacts each, its screen open.
fn big(n: usize, per: usize) -> App {
    let ids: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
    let assignments: Vec<Assignment> = ids
        .iter()
        .map(|id| Assignment {
            id: id.clone(),
            name: id.clone(),
            agent: "claude".into(),
            branch: format!("b-{id}"),
            ..Default::default()
        })
        .collect();
    let artifacts = (ids.iter())
        .flat_map(|id| {
            (0..per).map(move |j| UiArtifact {
                assign: id.clone(),
                kind: if j % 2 == 0 { "pr" } else { "link" }.into(),
                url: format!("https://github.com/o/r/pull/{j}"),
                ..Default::default()
            })
        })
        .collect();
    let mut app = App::default();
    let key = ProjectKey::local("/p");
    app.local_node().home.cards = vec![HomeCard {
        path: "/p".into(),
        assignments: assignments.clone(),
        ..Default::default()
    }];
    let mut state = ProjectState {
        path: "/p".into(),
        assignments,
        ..Default::default()
    };
    state.set_artifacts(artifacts);
    app.states.insert(key.clone(), state);
    app.screen = Screen::Project(key);
    app
}

/// 50 projects × 3 sessions = 150 sessions with populated `daemon_status`, `gh.cache`,
/// PR artifacts, split panes including a headless `Feed`, and an auxiliary OS window.
fn fleet_50x150() -> (App, ProjectKey, Vec<Assignment>) {
    use protoagent_core::github::{Checks, Entry, Review, State, Status as GhStatus, Viewer};
    use protoagent_protocol::{SessionInfo, Status};

    let mut app = App {
        restore: None,
        ..App::default()
    };
    let mut cards = Vec::with_capacity(50);
    let mut infos = Vec::with_capacity(150);
    let mut all_assignments = Vec::with_capacity(150);
    let mut first_project = ProjectKey::local("/p0");
    let mut sample_feed_key = None;
    let mut sample_aux_key = None;

    for p_idx in 0..50usize {
        let path = format!("/p{p_idx}");
        let key = ProjectKey::local(&path);
        if p_idx == 0 {
            first_project = key.clone();
        }
        let mut assignments = Vec::with_capacity(3);
        let mut artifacts = Vec::new();
        for s_idx in 0..3usize {
            let n = p_idx * 3 + s_idx;
            let id = format!("s{n}");
            let branch = format!("feat/{id}");
            let a = Assignment {
                id: id.clone(),
                name: format!("task-{n}"),
                agent: "claude".into(),
                workdir: path.clone(),
                branch: branch.clone(),
                headless: s_idx == 0,
                created_at: format!("2026-12-19T10:{:02}:{:02}Z", n / 60, n % 60),
                ..Default::default()
            };
            let (status, idle, waiting_since) = match n % 5 {
                0 => (Status::Running, false, String::new()),
                1 => (Status::Running, true, String::new()),
                2 => (Status::Running, false, "2026-12-19T12:00:00Z".to_string()),
                3 => (Status::Failed, false, String::new()),
                _ => (Status::Stopped, false, String::new()),
            };
            infos.push(SessionInfo {
                name: id.clone(),
                workdir: path.clone(),
                status,
                idle,
                waiting_since,
                peak_kb: 128_000,
                ..Default::default()
            });
            for j in 0..4usize {
                let url = format!("https://github.com/o/r{p_idx}/pull/{}", s_idx * 10 + j);
                artifacts.push(UiArtifact {
                    assign: id.clone(),
                    kind: "pr".into(),
                    url: url.clone(),
                    created: j == 0,
                    ..Default::default()
                });
                app.local_node().gh.cache.insert(
                    url.clone(),
                    Entry {
                        fetched_at: 1,
                        prs: vec![GhStatus {
                            state: if j % 2 == 0 {
                                State::Open
                            } else {
                                State::Merged
                            },
                            checks: Some(if n % 3 == 0 {
                                Checks::Fail
                            } else {
                                Checks::Pass
                            }),
                            review: Some(Review::Required),
                            title: format!("PR {n}-{j}"),
                            approvals: 0,
                            changes: 0,
                            number: (n * 10 + j) as u64,
                            url,
                            head_ref: branch.clone(),
                            author: "me".into(),
                            additions: 12,
                            deletions: 4,
                            updated_at: String::new(),
                            created_at: String::new(),
                            comments: 0,
                            review_requests: vec![],
                            reviews: vec![],
                            last_commit: String::new(),
                            mergeable: String::new(),
                            state_reason: String::new(),
                        }],
                        error: String::new(),
                    },
                );
            }
            if n == 0 {
                sample_feed_key = Some((key.clone(), key.session(&id)));
            }
            if n == 3 {
                sample_aux_key = Some((key.clone(), key.session(&id)));
            }
            all_assignments.push(a.clone());
            assignments.push(a);
        }
        cards.push(HomeCard {
            node: NodeId::local(),
            path: path.clone(),
            name: format!("proj-{p_idx}"),
            running: 2,
            waiting: 1,
            total: 3,
            assignments: assignments.clone(),
            ..Default::default()
        });
        let mut st = ProjectState {
            node: NodeId::local(),
            path,
            assignments,
            ..Default::default()
        };
        st.set_artifacts(artifacts);
        app.states.insert(key, st);
    }

    let sessions = std::sync::Arc::new(infos);
    let node = app.local_node();
    node.gh.viewer = Some(Viewer {
        login: "me".into(),
        source: "test".into(),
    });
    node.home.cards = cards;
    node.home.daemon_ok = true;
    node.sessions = std::sync::Arc::clone(&sessions);
    node.live.set_sessions(&sessions);
    for st in app.states.values_mut() {
        st.set_sessions(&sessions);
    }

    if let Some((pk, sk)) = sample_feed_key {
        app.ws.open(&pk, &sk, None);
        if let Some(t) = app.ws.terms.get(&sk) {
            let fixture = include_str!("../../../core/tests/fixtures/feed.jsonl");
            protoagent_ui_lib::termw::feed_chunks(&t.shared, fixture.as_bytes());
        }
        let aux_pk = ProjectKey::local("/p0");
        let aux_sk = aux_pk.session("s1");
        app.ws
            .open(&aux_pk, &aux_sk, Some(pane_grid::Axis::Vertical));
    }
    if let Some((pk, sk)) = sample_aux_key {
        let aux_id = iced::window::Id::unique();
        app.ws.open(&pk, &sk, Some(pane_grid::Axis::Vertical));
        if let Some((at, _)) = app.ws.locate(&sk) {
            let _ = app.window_opened_for_test(aux_id, at);
        }
    }

    (app, first_project, all_assignments)
}

/// Realistic 200-item headless feed with multi-line fenced code blocks, collapsed Edit/Write
/// tool cards (with and without `structuredPatch`), 3 opened diff cards (unified + split),
/// image Read tool calls, streaming partial Markdown, a pending permission card, and a draft.
fn headless_feed_200() -> (App, SessionKey) {
    let mut app = App {
        restore: None,
        ..App::default()
    };
    let pk = ProjectKey::local("/p-feed");
    let sk = pk.session("s-feed");
    let a = Assignment {
        id: "s-feed".into(),
        name: "feed-bench".into(),
        agent: "claude".into(),
        workdir: "/p-feed".into(),
        branch: "feat/feed-bench".into(),
        headless: true,
        ..Default::default()
    };
    app.local_node().home.cards = vec![HomeCard {
        path: "/p-feed".into(),
        assignments: vec![a.clone()],
        ..Default::default()
    }];
    let st = ProjectState {
        node: NodeId::local(),
        path: "/p-feed".into(),
        assignments: vec![a],
        ..Default::default()
    };
    app.states.insert(pk.clone(), st);
    app.ws.open(&pk, &sk, None);
    app.screen = Screen::Terminal;

    let mut lines = Vec::with_capacity(210);
    let mut toggled = Vec::new();
    let mut split_diffs = Vec::new();
    let mut tool_idx = 0usize;
    let langs = [
        (
            "rust",
            "pub fn compute(items: &[usize]) -> usize {\n    items.iter().filter(|x| **x > 0).map(|x| x * 2 + 1).sum()\n}\n#[derive(Debug, Clone)]\npub struct CacheEntry {\n    pub key: String,\n    pub value: Vec<u8>,\n}",
        ),
        (
            "python",
            "def process_batch(records: list[dict]) -> dict[str, int]:\n    counts: dict[str, int] = {}\n    for rec in records:\n        k = rec.get(\"kind\", \"unknown\")\n        counts[k] = counts.get(k, 0) + 1\n    return counts",
        ),
        (
            "bash",
            "cargo test --workspace --no-fail-fast\ngit status --short\ngit diff --stat origin/main...HEAD",
        ),
        (
            "json",
            "{\n  \"name\": \"protoagent\",\n  \"version\": \"0.1.0\",\n  \"features\": [\"feed\", \"diff\", \"markdown\"]\n}",
        ),
        (
            "diff",
            "@@ -10,4 +10,5 @@\n fn run() {\n-    let x = 1;\n+    let x = 2;\n+    let y = x * 3;\n }",
        ),
    ];

    for i in 0..199usize {
        let ev = match i % 5 {
            0 => serde_json::json!({
                "type": "user",
                "uuid": format!("u-{i}"),
                "message": { "content": format!("Please update module_{i} and add caching tests for @crates/ui/src/termw/shared.rs") }
            }),
            1 => {
                let (lang, code) = langs[(i / 5) % langs.len()];
                serde_json::json!({
                    "type": "assistant",
                    "message": {
                        "content": [{
                            "type": "text",
                            "text": format!("### Step {i}\n\nUpdated implementation with **cached** spans:\n\n```{lang}\n{code}\n```\n\n| Metric | Before | After |\n| --- | ---: | ---: |\n| Frame | 18ms | 0.4ms |\n")
                        }]
                    }
                })
            }
            2 => {
                tool_idx += 1;
                let tid = format!("edit-{tool_idx}");
                if tool_idx <= 3 {
                    toggled.push(tid.clone());
                    if tool_idx == 2 {
                        split_diffs.push(tid.clone());
                    }
                }
                let use_patch = !tool_idx.is_multiple_of(4);
                lines.push(
                    serde_json::json!({
                        "type": "assistant",
                        "message": {
                            "content": [{
                                "type": "tool_use",
                                "id": tid,
                                "name": "Edit",
                                "input": {
                                    "file_path": format!("crates/ui/src/module_{tool_idx}.rs"),
                                    "old_string": "pub fn run(x: usize) -> usize {\n    let y = compute_slow(x);\n    let z = format!(\"val={y}\");\n    log_value(&z);\n    y + 1\n}",
                                    "new_string": "pub fn run(x: usize, cache: &mut Cache) -> usize {\n    let y = cache.get_or_compute(x, compute_fast);\n    let z = format!(\"cached={y}\");\n    trace_value(&z);\n    y + 2\n}"
                                }
                            }]
                        }
                    })
                    .to_string(),
                );
                let mut res = serde_json::json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tid,
                            "content": "File updated successfully."
                        }]
                    }
                });
                if use_patch {
                    res["tool_use_result"] = serde_json::json!({
                        "structuredPatch": [{
                            "oldStart": 42,
                            "oldLines": 6,
                            "newStart": 42,
                            "newLines": 6,
                            "lines": [
                                " pub fn run(x: usize) -> usize {",
                                "-    let y = compute_slow(x);",
                                "-    let z = format!(\"val={y}\");",
                                "-    log_value(&z);",
                                "-    y + 1",
                                "+    let y = cache.get_or_compute(x, compute_fast);",
                                "+    let z = format!(\"cached={y}\");",
                                "+    trace_value(&z);",
                                "+    y + 2",
                                " }"
                            ]
                        }]
                    });
                }
                lines.push(res.to_string());
                continue;
            }
            3 => {
                tool_idx += 1;
                let tid = format!("write-{tool_idx}");
                lines.push(
                    serde_json::json!({
                        "type": "assistant",
                        "message": {
                            "content": [{
                                "type": "tool_use",
                                "id": tid,
                                "name": "Write",
                                "input": {
                                    "file_path": format!("crates/ui/src/gen_{tool_idx}.rs"),
                                    "content": "// generated helper\npub fn helper(v: i32) -> i32 {\n    let doubled = v * 2;\n    doubled + 1\n}\n"
                                }
                            }]
                        }
                    })
                    .to_string(),
                );
                serde_json::json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tid,
                            "content": "ok"
                        }]
                    }
                })
            }
            _ => {
                tool_idx += 1;
                let tid = format!("read-{tool_idx}");
                lines.push(
                    serde_json::json!({
                        "type": "assistant",
                        "message": {
                            "content": [{
                                "type": "tool_use",
                                "id": tid,
                                "name": "Read",
                                "input": {
                                    "file_path": format!("/nonexistent/screenshot_{tool_idx}.png")
                                }
                            }]
                        }
                    })
                    .to_string(),
                );
                serde_json::json!({
                    "type": "user",
                    "message": {
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tid,
                            "content": "image loaded"
                        }]
                    }
                })
            }
        };
        lines.push(ev.to_string());
    }
    // Streaming partial markdown delta
    lines.push(
        serde_json::json!({
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "delta": {
                    "type": "text_delta",
                    "text": "Streaming summary:\n\n```rust\nlet total = cache.len();\nprintln!(\"{total}\");\n```"
                }
            }
        })
        .to_string(),
    );
    // Pending Edit permission card
    lines.push(
        serde_json::json!({
            "type": "control_request",
            "request_id": "perm-bench-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": {
                    "file_path": "crates/ui/src/lib.rs",
                    "old_string": "pub fn version() -> &'static str {\n    \"0.1.0\"\n}",
                    "new_string": "pub fn version() -> &'static str {\n    \"0.2.0\"\n}"
                }
            }
        })
        .to_string(),
    );

    let ndjson = lines.join("\n") + "\n";
    if let Some(t) = app.ws.terms.get_mut(&sk) {
        protoagent_ui_lib::termw::feed_chunks(&t.shared, ndjson.as_bytes());
        for id in toggled {
            t.toggled.insert(id);
        }
        for id in split_diffs {
            t.split_diffs.insert(id);
        }
        t.set_draft("Follow-up prompt with @crates/ui/src/views/feed/mod.rs");
    }
    (app, sk)
}

/// `cargo test --release -p protoagent-ui --bin protoagent-ui view_bench -- --ignored --nocapture`
#[test]
#[ignore = "timing"]
fn view_cost() {
    for (n, per) in [(20, 10), (60, 25), (150, 40)] {
        let app = big(n, per);
        let time = |what: &str, f: &dyn Fn()| {
            f();
            let t = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            eprintln!(
                "{n:>4} sessions × {per:>2} artifacts  {what:<10} {:?}",
                t.elapsed() / 50
            );
        };
        time("view", &|| drop(app.view()));
        time("rail", &|| drop(app.rail_cards()));
        let node = NodeId::local();
        let a = &app.states[&ProjectKey::local("/p")].assignments;
        time("own_pr×n", &|| {
            for x in a {
                std::hint::black_box(app.own_pr(&node, x));
            }
        });
    }

    let (mut app, first_project, all_assignments) = fleet_50x150();
    let time = |what: &str, f: &dyn Fn()| {
        f();
        let t = std::time::Instant::now();
        for _ in 0..50 {
            f();
        }
        eprintln!("50p×150s {what:<20} {:?}", t.elapsed() / 50);
    };
    app.screen = Screen::Home;
    time("home view", &|| drop(app.view()));
    app.screen = Screen::Project(first_project);
    time("project view", &|| drop(app.view()));
    app.screen = Screen::Terminal;
    time("terminal+feed view", &|| drop(app.view()));
    time("rail_cards", &|| drop(app.rail_cards()));
    let node = NodeId::local();
    time("own_pr×150", &|| {
        for x in &all_assignments {
            std::hint::black_box(app.own_pr(&node, x));
        }
    });

    let (mut feed_app, sk) = headless_feed_200();
    let time_feed = |what: &str, a: &App| {
        let _ = a.view();
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(a.view());
        }
        eprintln!("200-item feed {what:<20} {:?}", t.elapsed() / 20);
    };
    time_feed("3 open diffs", &feed_app);
    if let Some(t) = feed_app.ws.terms.get_mut(&sk) {
        t.toggled.clear();
    }
    time_feed("all diffs collapsed", &feed_app);
}
