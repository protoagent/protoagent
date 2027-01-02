use super::*;

/// The terminal pane's header alone: the grid is a wgpu shader the snapshots cannot draw.
#[test]
fn pane_head() {
    let mut app = live(Screen::Terminal);
    let (p, s) = busiest(&app);
    let mut t = workspace::TermScreen::new(p, s.clone());
    t.conn = termworker::Conn::Connected;
    app.ws.terms.insert(s.clone(), t);
    check_el(
        "pane-head",
        (1000.0, 48.0),
        views::terminal::pane_head(&app, &s),
    );
}

/// Colour-tagged terminal pane header: 28px state mark, 3px left tag bar, 7% tint, project & node chips.
#[test]
fn pane_head_tagged() {
    let mut app = live(Screen::Terminal);
    let (p, s) = busiest(&app);
    let mut t = workspace::TermScreen::new(p, s.clone());
    t.conn = termworker::Conn::Connected;
    app.ws.terms.insert(s.clone(), t);
    app.rail.tab_colors.insert(s.clone(), 3); // blue
    check_el(
        "pane-head-tagged",
        (1000.0, 48.0),
        views::terminal::pane_head(&app, &s),
    );
}

/// Exited terminal pane headers (Variant C): stopped with SIGINT, stopped cleanly, failed with
/// SIGKILL, and failed with exit code 1 stacked at 680px width.
#[test]
fn pane_head_exited() {
    let mut app = live(Screen::Terminal);
    let (p, _) = busiest(&app);
    let finished_at = "2026-11-11T10:34:58+00:00";
    let cases = [
        (
            "exited-sigint",
            "Fix auth middleware",
            protoagent_protocol::Status::Stopped,
            "stopped",
            -2,
        ),
        (
            "exited-clean",
            "Review PR #412",
            protoagent_protocol::Status::Stopped,
            "stopped",
            0,
        ),
        (
            "exited-sigkill",
            "Build workspace",
            protoagent_protocol::Status::Failed,
            "failed",
            -9,
        ),
        (
            "exited-code1",
            "Run integration suite",
            protoagent_protocol::Status::Failed,
            "failed",
            1,
        ),
    ];
    let mut keys = Vec::with_capacity(cases.len());
    for (id, name, status, conn_status, code) in cases {
        let key = p.session(id);
        if let Some(st) = app.states.get_mut(&p) {
            st.assignments.push(protoagent_core::store::Assignment {
                id: id.into(),
                name: name.into(),
                agent: "claude".into(),
                ..Default::default()
            });
        }
        if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
            let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
            ds.retain(|i| i.name != id);
            ds.push(protoagent_protocol::SessionInfo {
                name: id.into(),
                assignment_id: Some(id.into()),
                status,
                exit_code: code,
                finished_at: finished_at.into(),
                ..Default::default()
            });
        }
        let mut t = workspace::TermScreen::new(p.clone(), key.clone());
        t.conn = termworker::Conn::Exited {
            status: conn_status.into(),
            code,
        };
        app.ws.terms.insert(key.clone(), t);
        keys.push(key);
    }
    if let Some(node) = app.nodes.get(&NodeId::local()) {
        let ds = node.live.daemon_status.clone();
        if let Some(st) = app.states.get_mut(&p) {
            st.daemon_status = ds;
        }
    }
    let rows = iced::widget::column(keys.iter().map(|k| views::terminal::pane_head(&app, k)))
        .spacing(theme::SP2);
    let content = iced::widget::container(rows)
        .width(iced::Length::Fill)
        .height(iced::Length::Fill)
        .style(|_| protoagent_ui_lib::components::surface(theme::DEPTH, theme::DEPTH, 0.0));
    check_el("pane-head-exited", (680.0, 216.0), content.into());
}

fn rich_feed_screen() -> workspace::TermScreen {
    let mut t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("s1"));
    let edit = r###"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","permissionMode":"default","slash_commands":["compact","clear","review","plan","cost","help"],"skills":["design","rust-engineer"]}
{"type":"user","uuid":"u1","message":{"role":"user","content":"/review @crates/ui/src/views/feed.rs — show the last commit and check the diff"}}
{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Inspecting Cargo.toml diff and checking the Rust render path in crates/ui/src/views/feed.rs."}]}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t8","name":"Bash","input":{"command":"git show --stat HEAD | head -n 20"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t8","type":"tool_result","content":"commit 36e772a\n Cargo.toml | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)","is_error":false}]}}
{"type":"result","subtype":"success","total_cost_usd":0.01,"usage":{"input_tokens":2,"cache_read_input_tokens":17000,"cache_creation_input_tokens":800},"modelUsage":{"claude-sonnet-5-5":{"contextWindow":1000000}}}
{"type":"assistant","message":{"content":[{"type":"text","text":"## Last commit\n\nThe version is bumped in `Cargo.toml`, see **36e772a**:\n\n| File | Change | Status |\n|:---|---:|:---:|\n| `Cargo.toml` | `+1 −1` | **ok** |\n| `Cargo.lock` | `+1 −1` | **ok** |\n\n```rust\npub fn greet(name: &str) -> String {\n    // Return a greeting for the user\n    format!(\"Hello, {name}!\")\n}\n```\n\n- `Cargo.lock` changes the same way\n- nothing else is *touched*\n\n> Untracked files are not in `git diff`."}]}}
{"type":"user","uuid":"u2","message":{"role":"user","content":"Apply the edit to @crates/ui/src/main.rs"}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t9","name":"Edit","input":{"file_path":"/work/crates/ui/src/main.rs","old_string":"fn main() {\n    let app = App::new();\n}","new_string":"fn main() {\n    let app = App::with_theme();\n    println!(\"ready\");\n}"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t9","type":"tool_result","content":"Updated /work/crates/ui/src/main.rs","is_error":false}]},"tool_use_result":{"structuredPatch":[{"oldStart":140,"newStart":140,"lines":[" fn main() {","-    let app = App::new();","+    let app = App::with_theme();","+    println!(\"ready\");"," }"]}]}}
{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"t9b","input":{"file_path":"/work/crates/ui/src/main.rs","old_string":"fn main() {\n    let app = App::new();\n}","new_string":"fn main() {\n    let app = App::with_theme();\n    println!(\"ready\");\n}"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}
{"type":"control_request","request_id":"r10","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"t10","input":{"questions":[{"question":"Which test runner?","header":"Runner","multiSelect":false,"options":[{"label":"cargo test","description":"std"},{"label":"nextest","description":"faster"}]}]}}}
"###;
    let fixture = include_str!("../../../../core/tests/fixtures/feed.jsonl");
    protoagent_ui_lib::termw::feed_chunks(&t.shared, fixture.as_bytes());
    protoagent_ui_lib::termw::feed_chunks(&t.shared, edit.as_bytes());
    let writing = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Applying the edit once you approve it…"}}}
"#;
    protoagent_ui_lib::termw::feed_chunks(&t.shared, writing.as_bytes());
    t.toggled.insert("t8".into());
    t.toggled.insert("t9".into());
    t.queued.push(crate::workspace::QueuedMessage {
        id: 1,
        text: "Then run the tests.".into(),
        at: usize::MAX,
    });
    t.rewind = Some((
        "u1".into(),
        Some(
            serde_json::json!({"canRewind": true, "filesChanged": ["/work/Cargo.toml"],
                "insertions": 1, "deletions": 1}),
        ),
    ));
    t.picks.insert(
        "r10".into(),
        [(
            "Which test runner?".to_string(),
            vec!["nextest".to_string()],
        )]
        .into(),
    );
    t.files = vec![
        "crates/ui/src/views/feed/mod.rs".into(),
        "crates/ui/src/views/feed/diff.rs".into(),
        "crates/ui/src/views/feed/composer.rs".into(),
        "crates/ui/src/theme.rs".into(),
        "crates/core/src/feed.rs".into(),
    ];
    t
}

/// A headless Claude session's feed: messages, real GFM table, syntax-highlighted code and Bash,
/// unified diffs with real file line numbers and word-diff, permission cards, and composer.
#[test]
fn feed_pane() {
    let t = rich_feed_screen();
    check_el(
        "feed-pane",
        (900.0, 1400.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Claude,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// The headless feed's composer with an open `/` slash-command popover, `@file` highlight,
/// and an attached clipboard image chip.
#[test]
fn feed_composer() {
    let mut t = rich_feed_screen();
    t.mode = Some("bypassPermissions".into());
    t.models.push(workspace::ModelOpt {
        value: "sonnet".into(),
        resolved: "claude-sonnet-5-5".into(),
        label: "Sonnet 5.5".into(),
        effort_levels: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
        sub_roles: &[],
    });
    t.effort = Some("high".into());
    t.commands.push(workspace::SlashCmd {
        name: "rust-engineer".into(),
        description: "Writes, reviews, and debugs idiomatic Rust code with memory safety and zero-cost abstractions. Implements ownership patterns, manages lifetimes, and builds async applications.".into(),
        argument_hint: String::new(),
    });
    t.set_draft("Inspect @crates/ui/src/theme.rs then /r");
    t.attachments.push(workspace::AttachedFile {
        label: "1280×720 PNG".into(),
        payload: workspace::AttachmentPayload::Inline {
            media_type: "image/png".into(),
            base64: String::new(),
        },
        size_bytes: 42 * 1024,
        is_image: true,
    });
    check_el(
        "feed-composer",
        (900.0, 560.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Claude,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// Focus View live activity group (expanded), subagent progress, Split diff, Plan Mode review card,
/// and static live streaming phase line.
#[test]
fn feed_focus_plan() {
    let mut t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("s2"));
    let stream = r####"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","permissionMode":"plan","slash_commands":["compact","plan","review"],"mcp_servers":[{"name":"github","status":"connected"},{"name":"linear","status":"failed"}]}
{"type":"user","uuid":"u1","message":{"role":"user","content":"Audit @crates/ui/src/views/feed/mod.rs and propose a plan"}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"crates/ui/src/theme.rs"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"r1","type":"tool_result","content":"ok","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"r2","name":"Read","input":{"file_path":"crates/ui/src/views/feed/mod.rs"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"r2","type":"tool_result","content":"ok","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"g1","name":"Grep","input":{"pattern":"tool_diff_card"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"g1","type":"tool_result","content":"ok","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"ag1","name":"Agent","input":{"description":"Check diff layout across split panes"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"s1","name":"Grep","input":{"pattern":"split_diff"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"s2","name":"Read","input":{"file_path":"crates/ui/src/views/feed/diff.rs"}}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"/work/crates/ui/src/main.rs","old_string":"fn main() {\n    let app = App::new();\n}","new_string":"fn main() {\n    let app = App::with_theme();\n    println!(\"ready\");\n}"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"e1","type":"tool_result","content":"ok","is_error":false}]},"tool_use_result":{"structuredPatch":[{"oldStart":140,"newStart":140,"lines":[" fn main() {","-    let app = App::new();","+    let app = App::with_theme();","+    println!(\"ready\");"," }"]}]}}
{"type":"control_request","request_id":"plan1","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","tool_use_id":"tp1","input":{"plan":"### Implementation Plan\n\n1. Group consecutive `Read`/`Grep`/`Glob` calls in **Focus View**\n2. Add side-by-side **Split** diff toggle on file edit cards\n3. Render `ExitPlanMode` as a reviewable Markdown card"},"permission_suggestions":[{"type":"setMode","mode":"acceptEdits","destination":"session"}]}}
{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"thinking_delta","estimated_tokens":1250}}}
{"type":"prompt_suggestion","suggestion":"Run cargo test -p protoagent-ui next"}
"####;
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    t.toggled.insert("act-r1".into());
    t.toggled.insert("e1".into());
    t.split_diffs.insert("e1".into());
    check_el(
        "feed-focus-plan",
        (900.0, 1200.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Claude,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// Reproduces the user's scenario: multiple subagents (done, running, failed) whose inline
/// `Agent` cards have scrolled away above a long assistant reply and turn cost line.
#[test]
fn feed_subagents() {
    let t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("sa1"));
    let stream = r####"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","permissionMode":"acceptEdits","slash_commands":["compact","plan","review"],"mcp_servers":[{"name":"github","status":"connected"},{"name":"linear","status":"connected"},{"name":"docs","status":"connected"},{"name":"ci","status":"connected"}]}
{"type":"user","uuid":"u1","message":{"role":"user","content":"Проведи ретро запуска feature-wave и почини оба найденных бага"}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"ag1","name":"Agent","input":{"description":"Retrospective analysis"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"a1s1","name":"Read","input":{"file_path":"crates/core/src/pipeline.rs"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"a1s2","name":"Grep","input":{"pattern":"retro_mode"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"a1s3","name":"Bash","input":{"command":"cargo test -p protoagent-daemon"}}]}}
{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"a1s4","name":"Edit","input":{"file_path":"crates/daemon/src/retro.rs"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"ag1","type":"tool_result","content":"ok","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"ag2","name":"Agent","input":{"description":"Fix parallel pipeline steps","run_in_background":true}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"ag2","type":"tool_result","content":"Async agent launched successfully.\nagentId: a7f2c1","is_error":false}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"a7f2c1"}}
{"type":"assistant","parent_tool_use_id":"ag2","message":{"content":[{"type":"tool_use","id":"a2s1","name":"Grep","input":{"pattern":"parallel_steps"}}]}}
{"type":"assistant","parent_tool_use_id":"ag2","message":{"content":[{"type":"tool_use","id":"a2s2","name":"Read","input":{"file_path":"crates/daemon/src/pipeline.rs"}}]}}
{"type":"system","subtype":"task_progress","task_id":"a7f2c1","last_tool_name":"Edit","description":"crates/daemon/src/pipeline.rs"}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"ag3","name":"Agent","input":{"description":"Verify CI checks"}}]}}
{"type":"assistant","parent_tool_use_id":"ag3","message":{"content":[{"type":"tool_use","id":"a3s1","name":"Bash","input":{"command":"cargo clippy --workspace -- -D warnings"}}]}}
{"type":"assistant","parent_tool_use_id":"ag3","message":{"content":[{"type":"tool_use","id":"a3s2","name":"Read","input":{"file_path":"target/ci.log"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"ag3","type":"tool_result","content":"error: test failed","is_error":true}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Ретро-агент закончил. Проверяю его изменения, прежде чем открывать PR."}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"git diff --stat origin/main"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"b1","type":"tool_result","content":" 2 files changed, 18 insertions(+), 4 deletions(-)","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"b2","name":"Bash","input":{"command":"git push -u origin fix/retro-auto-mode"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"b2","type":"tool_result","content":"Branch pushed","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Первый пункт готов: открыл PR #941, ретро-сессии будут запускать Claude в режиме `auto`. Тесты UI прошли: 640 успешно, 0 упало. Живую ретро-сессию в новом режиме не запускали.\n\n**Учтите перед слиянием:**\n\n- **Меньше контроля:** часть команд в ретро будет выполняться без вашего подтверждения.\n- **Старый Claude CLI:** версия, которая не знает режима `auto`, не запустится. Ваша его поддерживает.\n- **Если `auto` недоступен для аккаунта или модели:** по документации сессия стартует в ручном режиме, и запросов станет больше, чем сейчас. На практике это не проверяли.\n\nНовый режим заработает после слияния и обновления приложения, и только для новых ретро.\n\nВторой субагент ещё чинит параллельные шаги. Когда закончит, проверю его изменения и открою второй PR поверх #939."}]}}
{"type":"result","subtype":"success","total_cost_usd":5.866}
"####;
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    check_el(
        "feed-subagents",
        (900.0, 900.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Claude,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// An `agy` headless session: expanded Focus View activity group containing `read_file`,
/// `grep_search`, `run_command` with Bash highlighting, and `edit_file` with rich diff + Open file
/// + Split toggle, plus Markdown answer and the `agy` composer (read-only mode/model badges + Stop).
#[test]
fn feed_agy() {
    let mut t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("agy1"));
    let st = ["DO", "NE"].concat();
    let stream = r####"{"event":"init","conversation_id":"c1","init":{"cwd":"/work","model":"gemini-3-pro","permission_mode":"accept-edits"}}
{"event":"user","message":{"content":"Fix @crates/core/src/feed.rs and run tests"}}
{"event":"step_update","step_update":{"step_index":1,"state":"__ST__","step_type":"tool","tool_name":"read_file","tool_info":{"parameters":{"Path":"/work/crates/core/src/feed.rs"}}}}
{"event":"step_update","step_update":{"step_index":2,"state":"__ST__","step_type":"tool","tool_name":"grep_search","tool_info":{"parameters":{"Query":"diff_lines","SearchPath":"/work/crates/core"}}}}
{"event":"step_update","step_update":{"step_index":3,"state":"__ST__","step_type":"tool","tool_name":"edit_file","tool_info":{"parameters":{"Path":"/work/crates/core/src/feed.rs","Target":"\"Edit\" => vec![pair(input)],","Replacement":"\"Edit\" | \"edit_file\" => vec![pair(input)],"}}}}
{"event":"step_update","step_update":{"step_index":4,"state":"__ST__","step_type":"tool","tool_name":"run_command","tool_info":{"parameters":{"CommandLine":"cargo test -p protoagent-core --lib"},"output":"test result: ok. 137 passed; 0 failed"}}}
{"event":"step_update","step_update":{"step_index":5,"state":"__ST__","step_type":"agent_response","text_delta":"Updated `diff_lines` for `edit_file` and verified all 137 core tests pass."}}
{"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":24500,"context_window":1000000}}}
"####
    .replace("__ST__", &st);
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    t.toggled.insert("act-step-1".into());
    t.toggled.insert("step-3".into());
    t.toggled.insert("step-4".into());
    check_el(
        "feed-agy",
        (900.0, 720.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Agy,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// Design review snapshot for ACP feed cards: Plan, Compaction divider, LoopDetector warning,
/// Permission with dynamic options + `PermissionScope::WorkspacePersistent`, Elicitation,
/// AuthRequired, and the docked usage/cache/cost pill.
#[test]
fn feed_acp_cards() {
    use protoagent_protocol::control::PermissionScope;
    use protoagent_protocol::events::{
        AuthMethod, CanonicalEnvelope, CanonicalEvent, PermissionOption, PlanEntry, TokenUsage,
    };

    let t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("acp1"));
    let envs = vec![
        CanonicalEvent::User {
            text: "Upgrade auth flow and verify ACP host callbacks".into(),
            attachments: vec![],
        },
        CanonicalEvent::Plan {
            entries: vec![
                PlanEntry {
                    content: "Audit token refresh lifecycle".into(),
                    status: "completed".into(),
                    priority: None,
                },
                PlanEntry {
                    content: "Add strict allowlist for fs/read_text_file".into(),
                    status: "completed".into(),
                    priority: None,
                },
                PlanEntry {
                    content: "Update integration tests for expiry edge case".into(),
                    status: "in_progress".into(),
                    priority: Some("high".into()),
                },
                PlanEntry {
                    content: "Run cargo clippy and ci.sh".into(),
                    status: "pending".into(),
                    priority: None,
                },
            ],
        },
        CanonicalEvent::Compaction {
            before_tokens: Some(184_000),
            after_tokens: Some(42_100),
            summary: None,
        },
        CanonicalEvent::Notice {
            severity: "warn".into(),
            message: "Loop guard: 3 identical failing cargo test calls detected".into(),
        },
        CanonicalEvent::PermissionRequest {
            request_id: "perm-acp-1".into(),
            tool_call_id: "tc-1".into(),
            title: "Run command".into(),
            kind: "execute".into(),
            input: serde_json::json!({ "command": "cargo test -p protoagent-daemon --test inv_acp" }),
            patch: None,
            patch_blob: None,
            options: vec![
                PermissionOption {
                    option_id: "0".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                    scope: PermissionScope::Once,
                },
                PermissionOption {
                    option_id: "1".into(),
                    name: "Always allow".into(),
                    kind: "allow_always".into(),
                    scope: PermissionScope::WorkspacePersistent,
                },
                PermissionOption {
                    option_id: "2".into(),
                    name: "Reject".into(),
                    kind: "reject_once".into(),
                    scope: PermissionScope::Once,
                },
            ],
        },
        CanonicalEvent::ElicitationRequest {
            request_id: "el-1".into(),
            message: "Select target region for the sandbox smoke test".into(),
            schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "region": { "type": "string", "description": "us-east-1 or eu-central-1" },
                    "timeout_s": { "type": "integer", "description": "default 30" }
                }
            }),
        },
        CanonicalEvent::AuthRequired {
            message: "Goose provider is not configured yet (GOOSE_PROVIDER missing).".into(),
            auth_methods: vec![
                AuthMethod {
                    id: "terminal".into(),
                    name: "Run goose configure".into(),
                    description: None,
                    kind: Some("terminal".into()),
                },
                AuthMethod {
                    id: "env".into(),
                    name: "Use API key".into(),
                    description: None,
                    kind: None,
                },
            ],
            terminal_cmd: Some("goose configure".into()),
        },
        CanonicalEvent::TurnEnd {
            stop_reason: "end_turn".into(),
            error: None,
            error_kind: None,
            usage: Some(TokenUsage {
                cost_usd: Some(0.142),
                ..Default::default()
            }),
        },
    ];
    let mut stream = String::new();
    for event in envs {
        let env = CanonicalEnvelope {
            v: 1,
            proto: "acp".into(),
            ts_ms: 1_735_480_000_000,
            scope_id: None,
            event,
        };
        stream.push_str(&serde_json::to_string(&env).expect("serialize envelope"));
        stream.push('\n');
    }
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    check_el(
        "feed-acp-cards",
        (900.0, 1280.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Acp,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// Text-rich feed response showcasing the unified Markdown typography (headings, links,
/// inline code pills, bullet lists, task checkboxes, and blockquote).
#[test]
fn feed_typography() {
    let t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("agy-typo"));
    let md = "\
Linear: https://linear.app/cancore/issue/BUG-1972

## Summary

- Ticket: `BUG-1972`
- Why: mainnet swap fb2299ba (EVM-EVM, Base): taker locked 10.5525 USDT with the right hashlock but receiver `0x9c711c25...e19a` instead of maker `0x617b...884c` (= `swap.sender`). The counter receiver came from `order.initiator.ethAddress`, which goes stale once the maker re-links a wallet.

## What

- EVM-EVM: `assertEvmCounterLockable` takes the counter receiver from `swap.sender` — the address the backend pays the counter claim to (`counter-claim-runner.ts:235`).
- Safety net kept on the chosen receiver: not an EVM address -> refused before the wallet popup.

## Quality Gates Checklist (`CONTRIBUTING.md`)

- [x] Comments: why-only in English (CAN-2777) — no \"what the code does\" comments
- [x] File size (LOC): `npm run loc:check` passed
- [x] Type safety (no any): `npm run any:check` passed
- [ ] Local stand verification: ~ waived: n/a — logic proven by unit tests

> Visual proof waived: guard-only change in `counter-lock-guards.ts`.";

    let st = ["DO", "NE"].concat();
    let events = [
        serde_json::json!({
            "event": "init",
            "conversation_id": "c1",
            "init": {"cwd": "/work", "model": "gemini-3-pro", "permission_mode": "accept-edits"}
        }),
        serde_json::json!({
            "event": "user",
            "message": {"content": "Summarize the fix for BUG-1972"}
        }),
        serde_json::json!({
            "event": "step_update",
            "step_update": {"step_index": 1, "state": st, "step_type": "agent_response", "text_delta": md}
        }),
        serde_json::json!({
            "event": "result",
            "result": {"status": "SUCCESS", "usage": {"input_tokens": 12400, "context_window": 1000000}}
        }),
    ];
    let stream = events
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    check_el(
        "feed-typography",
        (900.0, 960.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Agy,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// Russian + Latin feed response reproducing mixed fonts, bright links, and inline code pills.
#[test]
fn feed_typography_ru() {
    let t = workspace::TermScreen::new(ProjectKey::local("/p"), SessionKey::local("agy-typo-ru"));
    let md = "\
Воспроизвёл баг в изолированном worktree `protoagent-design-skill-tray`: у раскрытого блока файлов в [config_rows.rs](file:///work/config_rows.rs) был полноширинный фон `CANVAS` без рамки и скругления — на **последнем** скилле он буквально растворялся в фоне страницы.

Поскольку `config_rows.rs` общий, фикс автоматически исправит и экран проекта, и вкладку `Agents` на ноде.

### Лист сравнения и рендеры

- **Крупный лист (2×2):** [skill-tray-variants.png](file:///work/skill-tray-variants.png) (*открыт через `xdg-open`*)
- Полные экраны (`1440×900` @2x, `theme::tests` — 5/5 зелёные):
  - **Before:** [tray-before-tiny-skia.png](file:///work/tray-before-tiny-skia.png)
  - **A (`CANVAS` + рамка `LINE` внутри `RAISED`):** [tray-var-a-tiny-skia.png](file:///work/tray-var-a-tiny-skia.png)
  - **B (`BTN_BG` мягкий тинт + рамка `LINE` внутри `RAISED`):** [tray-var-b-tiny-skia.png](file:///work/tray-var-b-tiny-skia.png)
  - **C (`DEPTH` тёмный колодец + рамка `LINE` внутри `RAISED`):** [tray-var-c-tiny-skia.png](file:///work/tray-var-c-tiny-skia.png)
- Проверка стилей: ~~зачёркнутый~~, ***жирный курсив*** и ссылка на [`style.rs`](file:///work/style.rs).";

    let st = ["DO", "NE"].concat();
    let events = [
        serde_json::json!({
            "event": "init",
            "conversation_id": "c1",
            "init": {"cwd": "/work", "model": "gemini-3-pro", "permission_mode": "accept-edits"}
        }),
        serde_json::json!({
            "event": "user",
            "message": {"content": "Проверь типографику"}
        }),
        serde_json::json!({
            "event": "step_update",
            "step_update": {"step_index": 1, "state": st, "step_type": "agent_response", "text_delta": md}
        }),
        serde_json::json!({
            "event": "result",
            "result": {"status": "SUCCESS", "usage": {"input_tokens": 12400, "context_window": 1000000}}
        }),
    ];
    let stream = events
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    check_el(
        "feed-typography-ru",
        (860.0, 680.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Agy,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// An `agy` session with both a settled multi-step turn and an actively running turn,
/// reproducing how mixed tool calls (reads, commands, edits, planning) fragment the feed.
#[test]
fn feed_activity() {
    let t = workspace::TermScreen::new(ProjectKey::local("/work"), SessionKey::local("agy-act"));
    let st = ["DO", "NE"].concat();
    let lines_n = |n: usize| {
        (1..=n)
            .map(|i| format!("match {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tool = |idx: usize, state: &str, name: &str, params: serde_json::Value, output: &str| {
        serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_index": idx,
                "state": state,
                "step_type": "tool",
                "tool_name": name,
                "tool_info": {
                    "parameters": params,
                    "output": output
                }
            }
        })
    };
    let events = vec![
        serde_json::json!({
            "event": "init",
            "conversation_id": "c-act",
            "init": {"cwd": "/work", "model": "gemini-3-pro", "permission_mode": "always-proceed"}
        }),
        serde_json::json!({
            "event": "user",
            "message": {"content": "Audit node agent config views, update the spec, and fix config scan paths."}
        }),
        serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_index": 1,
                "state": st,
                "step_type": "thinking",
                "text": "Scanning UI screens and project_config helpers before drafting the spec."
            }
        }),
        tool(
            2,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/views/project/config.rs"}),
            "ok",
        ),
        tool(
            3,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/views/fleet/node.rs"}),
            "ok",
        ),
        tool(
            4,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/core/src/project_config.rs"}),
            "ok",
        ),
        tool(
            5,
            &st,
            "run_command",
            serde_json::json!({"CommandLine": r#"grep -rn "enum Screen\|enum ProjectTab\|OpenOn" crates/ui/src/"#}),
            &lines_n(14),
        ),
        tool(
            6,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/main_tests/snapshots/screens.rs"}),
            "ok",
        ),
        tool(
            7,
            &st,
            "run_command",
            serde_json::json!({"CommandLine": r#"grep -rn "fn scan_" crates/core/src/project_config.rs"#}),
            &lines_n(13),
        ),
        tool(8, &st, "exit_plan_mode", serde_json::json!({}), "ok"),
        tool(
            9,
            &st,
            "update_steps",
            serde_json::json!({"description": "3 steps updated"}),
            "ok",
        ),
        tool(
            10,
            &st,
            "edit_file",
            serde_json::json!({
                "Path": "/work/crates/ui/src/views/project/config.rs",
                "Target": "fn scan_root(path: &Path) -> Vec<PathBuf> {\n    Vec::new()\n}",
                "Replacement": "fn scan_root(path: &Path) -> Vec<PathBuf> {\n    let cfg = path.join(\".protoagent\");\n    vec![cfg, path.join(\".claude\")]\n}"
            }),
            "updated",
        ),
        tool(
            11,
            &st,
            "write_file",
            serde_json::json!({
                "Path": "/work/.protoagent/changes/node-agent-config/spec.md",
                "Content": "# Node Agent Config\n\n- Show binary availability per node\n- Reuse project config view layout\n"
            }),
            "written",
        ),
        serde_json::json!({
            "event": "step_update",
            "step_update": {
                "step_index": 12,
                "state": st,
                "step_type": "agent_response",
                "text_delta": "Updated `config.rs` and wrote the initial `spec.md`. Ready for the test pass."
            }
        }),
        serde_json::json!({
            "event": "result",
            "result": {"status": "SUCCESS", "usage": {"input_tokens": 31200, "context_window": 1000000}}
        }),
        serde_json::json!({
            "event": "user",
            "message": {"content": "Run the UI snapshot suite and check for any regressions in feed views."}
        }),
        tool(
            20,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/views/feed/mod.rs"}),
            "ok",
        ),
        tool(
            21,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/views/feed/explore.rs"}),
            "ok",
        ),
        tool(
            22,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/views/feed/tool.rs"}),
            "ok",
        ),
        tool(
            23,
            &st,
            "run_command",
            serde_json::json!({"CommandLine": r#"grep -rn "is_read_only_tool\|explore_group" crates/ui/src/"#}),
            &lines_n(7),
        ),
        tool(
            24,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/main_tests/snapshots/terminal.rs"}),
            "ok",
        ),
        tool(
            25,
            &st,
            "run_command",
            serde_json::json!({"CommandLine": r#"grep -rn "feed_agy\|feed_focus_plan" crates/ui/src/"#}),
            &lines_n(11),
        ),
        tool(
            26,
            &st,
            "read_file",
            serde_json::json!({"Path": "/work/crates/ui/src/theme.rs"}),
            "ok",
        ),
        tool(
            27,
            &st,
            "update_steps",
            serde_json::json!({"description": "Verify feed snapshots"}),
            "ok",
        ),
        tool(
            28,
            "ACTIVE",
            "run_command",
            serde_json::json!({"CommandLine": "cargo test -p protoagent-ui --bin protoagent-ui snapshots"}),
            "",
        ),
    ];
    let stream = events
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    protoagent_ui_lib::termw::feed_chunks(&t.shared, stream.as_bytes());
    check_el(
        "feed-activity",
        (900.0, 960.0),
        views::feed::feed_pane(
            &t,
            true,
            protoagent_core::agent::AgentKind::Agy,
            &views::feed::ComposerDefaults::default(),
            views::feed::FeedLook {
                font: crate::persist::default_feed_font(),
                width: crate::persist::default_feed_width(),
            },
            &crate::keys_table::Keymap::linux(),
            false,
        ),
    );
}

/// The rail's session menu: Open on top.
#[test]
fn rail_menu() {
    let mut app = live(Screen::Home);
    let (_, s) = busiest(&app);
    app.rail.row_menu = Some((s, app::MenuAt::Rail));
    check("rail-menu", &app);
}

/// Two sessions side by side: the second opened beside the first.
#[test]
fn terminal_split() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let others: Vec<SessionKey> = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .filter(|k| *k != s)
        .take(3)
        .collect();
    assert_eq!(others.len(), 3, "the busiest project has four sessions");
    // left group: three tabs, the first shown; right group: one
    for k in [&s, &others[0], &others[1]] {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    let (pane, _) = app.ws.locate(&s).expect("s is open");
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p,
        session: others[2].clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    check("terminal-split", &app);
}

/// A tab dragged over the right group's bottom edge: the half it will take is shaded.
#[test]
fn terminal_drop() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let other = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .find(|k| *k != s)
        .expect("the busiest project has two sessions");
    for k in [&s, &other] {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    let (pane, _) = app.ws.locate(&s).expect("s is open");
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p,
        session: other.clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    let (right, _) = app.ws.locate(&other).expect("other is open");
    let bottom = workspace::Zone::Bottom;
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
    let _ = app.handle(Msg::Pane(PaneMsg::DropHover(right, bottom)));
    // the ghost follows the cursor over the right group's lower half
    let main = iced::window::Id::unique();
    app.os.main = Some(main);
    let _ = app.handle(Msg::Pane(PaneMsg::Pointer(
        main,
        iced::Point::new(820.0, 600.0),
    )));
    check("terminal-drop", &app);
    // released there: s leaves the left group, which closes, and sits under other
    let _ = app.handle(Msg::Pane(PaneMsg::Drop(right, bottom)));
    assert_eq!(app.ws.focused_key(), Some(&s));
    assert_eq!(
        app.ws.area(workspace::Win::Main).map(|g| g.grid.len()),
        Some(2)
    );
    assert!(app.dragged().is_none() && app.tab_drag.over.is_none());
}

/// A rail session dropped on a group's centre opens there as a tab.
#[test]
fn rail_session_drops_into_a_group() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let other = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .find(|k| *k != s)
        .expect("the busiest project has two sessions");
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: p,
        session: s.clone(),
    }));
    let (pane, _) = app.ws.locate(&s).expect("s is open");
    let _ = app.handle(Msg::Drag(DragMsg::SessPress(other.clone())));
    let _ = app.handle(Msg::Pane(PaneMsg::Drop(pane, workspace::Zone::Center)));
    assert_eq!(app.ws.locate(&other), Some((pane, 1)));
    assert_eq!(app.ws.focused_key(), Some(&other));
    assert!(app.rail.drag.sess.is_none());
}

/// A rail click previews (dim name, replaced by the next click); the rail marks open
/// sessions with their group's number; a tab's right-click menu.
#[test]
fn terminal_preview() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let others: Vec<SessionKey> = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .filter(|k| *k != s)
        .take(3)
        .collect();
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: s.clone(),
    }));
    for k in [&others[0], &others[1]] {
        let _ = app.handle(Msg::Session(SessionMsg::Preview {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    assert!(
        app.ws.locate(&others[0]).is_none(),
        "the second click replaced the first"
    );
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p,
        session: others[2].clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    let (pane, i) = app.ws.locate(&others[1]).expect("previewed");
    let _ = app.handle(Msg::Pane(PaneMsg::Clicked(pane)));
    let _ = app.handle(Msg::Pane(PaneMsg::TabMenu(Some((pane, i)))));
    check("terminal-preview", &app);
}

/// Many tabs in a narrow group: the names shrink to share the strip, the active tab stays in
/// view; waiting tabs, shown or hidden, are marked.
#[test]
fn terminal_tabs_many() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let keys: Vec<SessionKey> = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .take(6)
        .collect();
    for k in &keys[..5] {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p.clone(),
        session: keys[5].clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    // a hidden tab (0) and a shown inactive one (3) wait for the user
    if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
        let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
        for k in [&keys[0], &keys[3]] {
            ds.retain(|i| i.name != k.id);
            ds.push(protoagent_protocol::SessionInfo {
                name: k.id.clone(),
                assignment_id: Some(k.id.clone()),
                status: protoagent_protocol::Status::Running,
                waiting_since: "2026-11-28T11:55:00Z".into(),
                idle: true,
                ..Default::default()
            });
        }
        // the project's copy comes from the same daemon watch (`set_sessions`)
        let ds = node.live.daemon_status.clone();
        if let Some(st) = app.states.get_mut(&p) {
            st.daemon_status = ds;
        }
    }
    // folded, the project shows its groups' marks in the header
    let _ = app.handle(Msg::Session(SessionMsg::ToggleProject(p.clone())));
    check("terminal-tabs-many", &app);
}

/// A group moved to its own OS window: the window shows its groups only, the main window
/// keeps the rest.
#[test]
fn group_window() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let other = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .find(|k| *k != s)
        .expect("a second session");
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: s.clone(),
    }));
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p,
        session: other.clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    // what `WindowMsg::Opened` does once the OS window is there
    let id = iced::window::Id::unique();
    let (at, _) = app.ws.locate(&other).expect("other is open");
    let _ = app.handle(Msg::Pane(PaneMsg::ToNewWindow(at)));
    let _ = app.window_opened_for_test(id, at);
    let win = workspace::Win::Os(id);
    assert_eq!(app.ws.locate(&other).map(|(at, _)| at.win), Some(win));
    assert_eq!(app.ws.panes_in(workspace::Win::Main).len(), 1);
    check_el(
        "group-window",
        (900.0, 640.0),
        views::window_view(&app, win),
    );
}

/// Split panes with matching colour tags on neighbouring rail rows: Pane 1 shows `keys[0]`
/// (pink) with hidden tabs `keys[1]` (pink) and `keys[2]` (lavender); Pane 2 is focused and
/// shows `keys[3]` (lavender); `keys[4]` (lavender) is closed and `keys[5]` is untagged.
#[test]
fn rail_shown_split() {
    let mut app = live(Screen::Home);
    let (p, _) = busiest(&app);
    let card = app
        .rail_cards()
        .into_iter()
        .find(|c| c.key() == p)
        .expect("busiest project card");
    let keys: Vec<SessionKey> = data::ordered(&card.assignments, app.rail.order.get(&p))
        .into_iter()
        .map(|a| p.session(&a.id))
        .take(6)
        .collect();
    assert_eq!(keys.len(), 6, "the busiest project has six sessions");
    for k in &keys[..3] {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    let (pane, _) = app.ws.locate(&keys[0]).expect("keys[0] is open");
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 0)));
    let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
        project: p,
        session: keys[3].clone(),
        axis: pane_grid::Axis::Vertical,
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    for (k, tag) in keys[..5].iter().zip([4u8, 4, 5, 5, 5]) {
        app.rail.tab_colors.insert(k.clone(), tag);
    }
    check("rail-shown-split", &app);
}

/// Terminal tab strip with colour tags: three consecutive same-coloured tabs (middle active),
/// another tag colour, an inactive waiting tagged tab (wait top line over tag tint), and an
/// untagged tab. Rendered on both focused (`OVERLAY`) and unfocused (`CANVAS`) title bars to
/// confirm opaque compositing keeps tint hues identical.
#[test]
fn tab_strip_tags() {
    let mut app = live(Screen::Terminal);
    let (p, _) = busiest(&app);
    let keys: Vec<SessionKey> = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .take(6)
        .collect();
    assert_eq!(keys.len(), 6, "fixture has at least 6 sessions");
    for k in &keys {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
    }
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    let (at, _) = app.ws.locate(&keys[0]).expect("group is open");
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(at, 1)));
    // 3 consecutive pink tabs (middle active), blue (from daemon SessionInfo.color),
    // green (waiting), untagged
    app.rail.tab_colors.insert(keys[0].clone(), 4);
    app.rail.tab_colors.insert(keys[1].clone(), 4);
    app.rail.tab_colors.insert(keys[2].clone(), 4);
    app.rail.tab_colors.insert(keys[4].clone(), 1);
    if let Some(node) = app.nodes.get_mut(&NodeId::local()) {
        let ds = std::sync::Arc::make_mut(&mut node.live.daemon_status);
        ds.retain(|i| i.name != keys[3].id && i.name != keys[4].id);
        ds.push(protoagent_protocol::SessionInfo {
            name: keys[3].id.clone(),
            assignment_id: Some(keys[3].id.clone()),
            status: protoagent_protocol::Status::Running,
            color: Some(3),
            ..Default::default()
        });
        ds.push(protoagent_protocol::SessionInfo {
            name: keys[4].id.clone(),
            assignment_id: Some(keys[4].id.clone()),
            status: protoagent_protocol::Status::Running,
            waiting_since: "2026-11-28T11:55:00Z".into(),
            idle: true,
            ..Default::default()
        });
        let ds = node.live.daemon_status.clone();
        if let Some(st) = app.states.get_mut(&p) {
            st.daemon_status = ds;
        }
    }
    let grp = app.ws.get(at).expect("group exists");
    let focused_bar =
        iced::widget::container(views::terminal::tab_strip(&app, at, grp, true, 1000.0))
            .style(|_| protoagent_ui_lib::components::surface(theme::OVERLAY, theme::LINE_2, 0.0));
    let unfocused_bar =
        iced::widget::container(views::terminal::tab_strip(&app, at, grp, false, 1000.0))
            .style(|_| protoagent_ui_lib::components::surface(theme::CANVAS, theme::LINE, 0.0));
    let el = iced::widget::column![focused_bar, unfocused_bar].spacing(theme::SP2);
    check_el("tab-strip-tags", (1000.0, 80.0), el.into());
}

/// Overflowing colour-tagged tabs straddling both edges of a narrow strip (in normal, lifted,
/// and departing drag states) and non-overflowing tabs must neither paint outside the strip
/// bounds nor accept clicks over the margins, while keeping counters and visible tabs clickable.
#[test]
fn overflowing_colored_tabs_do_not_bleed_outside_strip() {
    if std::env::var_os("ICED_TEST_BACKEND").is_none() {
        std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
    }
    let strip_w = 360.0f32;
    let margin_w = 200.0f32;
    let bar_h = 34.0f32;
    let total_w = margin_w + strip_w + margin_w;

    fn build(
        app: &App,
        at: workspace::At,
        strip_w: f32,
        margin_w: f32,
        bar_h: f32,
    ) -> iced::Element<'_, Msg> {
        let grp = app.ws.get(at).expect("group exists");
        let margin = || {
            iced::widget::container(iced::widget::space::horizontal())
                .width(margin_w)
                .height(bar_h)
                .style(|_| iced::widget::container::Style {
                    background: Some(theme::DEPTH.into()),
                    ..Default::default()
                })
        };
        let strip_box =
            iced::widget::container(views::terminal::tab_strip(app, at, grp, true, strip_w))
                .width(strip_w)
                .height(bar_h);
        iced::widget::row![margin(), strip_box, margin()].into()
    }

    let settings = || iced::Settings {
        fonts: fonts(),
        default_font: theme::SANS,
        ..Default::default()
    };

    let assert_no_bleed = |tag: &str, app: &App, at: workspace::At| {
        let mut ui = iced_test::Simulator::with_size(
            settings(),
            (total_w, bar_h),
            build(app, at, strip_w, margin_w, bar_h),
        );
        let shot = ui.snapshot(&iced::Theme::Dark).expect("snapshot renders");
        let tmp_dir =
            std::env::temp_dir().join(format!("protoagent-tab-clip-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        shot.matches_image(tmp_dir.join("strip"))
            .expect("clip check render is written");
        let out_png = std::fs::read_dir(&tmp_dir)
            .expect("read temp dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|ext| ext == "png"))
            .expect("rendered png exists");

        let file = std::fs::File::open(&out_png).expect("rendered png opens");
        let decoder = png::Decoder::new(std::io::BufReader::new(file));
        let mut reader = decoder.read_info().expect("png header parses");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("png frame decodes");
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let pixels = &buf[..info.buffer_size()];
        let to_u8 = |c: f32| (c * 255.0).round() as u8;
        let depth = [
            to_u8(theme::DEPTH.r),
            to_u8(theme::DEPTH.g),
            to_u8(theme::DEPTH.b),
            0xff,
        ];
        let width = info.width as usize;
        let height = info.height as usize;
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert_eq!(info.line_size, width * 4);
        let scale = info.width as f32 / total_w;
        assert!(scale >= 1.0 && scale.is_finite());

        let pink_inactive = theme::tab_tag_bg(4, false).expect("pink tag");
        let target_r = to_u8(pink_inactive.r);
        let target_g = to_u8(pink_inactive.g);
        let target_b = to_u8(pink_inactive.b);
        let left_edge = (margin_w * scale).round() as usize;
        let right_edge = ((margin_w + strip_w) * scale).round() as usize;
        let mut saw_pink_inside = false;

        for y in 0..height {
            for x in 0..width {
                let off = y * info.line_size + x * 4;
                let px = [
                    pixels[off],
                    pixels[off + 1],
                    pixels[off + 2],
                    pixels[off + 3],
                ];
                if x < left_edge || x >= right_edge {
                    assert_eq!(px, depth, "{tag}: tab bled outside strip at ({x}, {y})");
                } else if px[0].abs_diff(target_r) <= 2
                    && px[1].abs_diff(target_g) <= 2
                    && px[2].abs_diff(target_b) <= 2
                {
                    saw_pink_inside = true;
                }
            }
        }
        assert!(
            saw_pink_inside,
            "{tag}: expected pink tinted tabs to render inside the strip"
        );
    };

    let click_at = |app: &App, at: workspace::At, x: f32, y: f32| -> Vec<Msg> {
        let mut sim = iced_test::Simulator::with_size(
            settings(),
            (total_w, bar_h),
            build(app, at, strip_w, margin_w, bar_h),
        );
        sim.point_at(iced::Point::new(x, y));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.into_messages().collect()
    };
    let has_tab_press = |msgs: &[Msg]| {
        msgs.iter()
            .any(|m| matches!(m, Msg::Pane(PaneMsg::TabPress(..))))
    };
    let has_activate_tab = |msgs: &[Msg]| {
        msgs.iter()
            .any(|m| matches!(m, Msg::Pane(PaneMsg::ActivateTab(..))))
    };

    // 1. Overflowing mid-scroll strip: tabs straddle both edges, counters stay clickable.
    let mut app = live(Screen::Terminal);
    let (p, _) = busiest(&app);
    let keys: Vec<SessionKey> = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .take(6)
        .collect();
    assert_eq!(keys.len(), 6, "fixture has at least 6 sessions");
    for k in &keys {
        let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
        app.rail.tab_colors.insert(k.clone(), 4);
    }
    let (at, _) = app.ws.locate(&keys[0]).expect("group is open");
    let _ = app.handle(Msg::Pane(PaneMsg::ActivateTab(at, 0)));
    let mid_lay = strip::Layout {
        name: 48.0,
        edges: (0..=6).map(|i| i as f32 * 130.0).collect(),
        width: strip_w,
    };
    app.strips.scroll(at, &mid_lay, 0, 200.0, |_| true);

    assert_no_bleed("overflow-normal", &app, at);
    assert!(
        !has_tab_press(&click_at(&app, at, 150.0, 17.0)),
        "click in left margin must not hit scrolled-off tab"
    );
    assert!(
        !has_tab_press(&click_at(&app, at, 610.0, 17.0)),
        "click in right margin must not hit scrolled-off tab"
    );
    assert!(
        has_activate_tab(&click_at(&app, at, margin_w + 14.0, 17.0)),
        "left overflow counter must remain clickable (proves left overflow)"
    );
    assert!(
        has_activate_tab(&click_at(&app, at, margin_w + strip_w - 14.0, 17.0)),
        "right overflow counter must remain clickable (proves right overflow)"
    );
    assert!(
        has_tab_press(&click_at(&app, at, 380.0, 17.0)),
        "click inside strip must hit visible tab"
    );

    // 2. Drag visual states (`Lifted` and `Departing`) on the overflowing coloured strip.
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(at, 2)));
    app.strips.scroll(at, &mid_lay, 2, 200.0, |_| true);
    let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
        pane: at,
        layout: std::sync::Arc::new(mid_lay.clone()),
        offset: 200.0,
        local_x: 120.0,
        layout_gen: app.tab_drag.layout_gen,
    }));
    assert_eq!(app.tab_drag.in_strip(), Some(at));
    assert_no_bleed("overflow-lifted", &app, at);

    let extra = (app.states[&p].assignments.iter())
        .map(|a| p.session(&a.id))
        .nth(6);
    if let Some(extra_key) = extra {
        let _ = app.handle(Msg::Session(SessionMsg::OpenBeside {
            project: p.clone(),
            session: extra_key.clone(),
            axis: pane_grid::Axis::Vertical,
        }));
        let (other_pane, _) = app.ws.locate(&extra_key).expect("second group is open");
        let _ = app.handle(Msg::Pane(PaneMsg::TabPress(at, 2)));
        app.strips.scroll(at, &mid_lay, 2, 200.0, |_| true);
        let _ = app.handle(Msg::Pane(PaneMsg::StripDrag {
            pane: other_pane,
            layout: std::sync::Arc::new(strip::Layout {
                name: 48.0,
                edges: vec![0.0, 130.0],
                width: strip_w,
            }),
            offset: 0.0,
            local_x: 65.0,
            layout_gen: app.tab_drag.layout_gen,
        }));
        assert_eq!(app.tab_drag.in_strip(), Some(other_pane));
        assert_no_bleed("overflow-departing", &app, at);
    }

    // 3. Non-overflowing branch (`clip(tabs).offset_x(0.0)`): no bleed and proper click masking.
    let mut short = live(Screen::Terminal);
    for k in &keys[..2] {
        let _ = short.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
        short.rail.tab_colors.insert(k.clone(), 4);
    }
    let (short_at, _) = short.ws.locate(&keys[0]).expect("group is open");
    let _ = short.handle(Msg::Pane(PaneMsg::ActivateTab(short_at, 1)));
    assert_no_bleed("non-overflow", &short, short_at);
    assert!(
        !has_tab_press(&click_at(&short, short_at, 150.0, 17.0)),
        "click in left margin must not hit tab in non-overflowing strip"
    );
    assert!(
        !has_tab_press(&click_at(&short, short_at, 610.0, 17.0)),
        "click in right margin must not hit tab in non-overflowing strip"
    );
    assert!(
        has_tab_press(&click_at(&short, short_at, margin_w + 40.0, 17.0)),
        "click on visible tab 0 must emit TabPress"
    );

    // 4. Virtualized large strip (50 coloured tabs): zero bleed and clickable counters/tabs.
    let mut many = live(Screen::Terminal);
    let many_keys: Vec<SessionKey> = (0..50).map(|i| p.session(format!("virt-{i}"))).collect();
    for k in &many_keys {
        let _ = many.handle(Msg::Session(SessionMsg::OpenTerminal {
            project: p.clone(),
            session: k.clone(),
        }));
        many.rail.tab_colors.insert(k.clone(), 4);
    }
    let (many_at, _) = many.ws.locate(&many_keys[0]).expect("many group is open");
    let _ = many.handle(Msg::Pane(PaneMsg::ActivateTab(many_at, 0)));
    let many_lay = strip::Layout {
        name: 48.0,
        edges: (0..=50).map(|i| i as f32 * 130.0).collect(),
        width: strip_w,
    };
    many.strips.scroll(many_at, &many_lay, 0, 2600.0, |_| true);
    assert_no_bleed("overflow-50-virt", &many, many_at);
    assert!(
        !has_tab_press(&click_at(&many, many_at, 150.0, 17.0)),
        "virtualized strip masks left margin"
    );
    assert!(
        !has_tab_press(&click_at(&many, many_at, 610.0, 17.0)),
        "virtualized strip masks right margin"
    );
    assert!(
        has_activate_tab(&click_at(&many, many_at, margin_w + 14.0, 17.0)),
        "virtualized strip left counter stays clickable"
    );
    assert!(
        has_activate_tab(&click_at(&many, many_at, margin_w + strip_w - 14.0, 17.0)),
        "virtualized strip right counter stays clickable"
    );
    assert!(
        has_tab_press(&click_at(&many, many_at, 380.0, 17.0)),
        "virtualized strip visible tab stays clickable"
    );
}
