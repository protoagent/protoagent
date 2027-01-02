use protoagent_protocol::{
    read_frame, write_frame, AgentKind, Request, SessionInfo, WireRequest, MAX_FRAME,
};

#[test]
fn frame_roundtrip_small() {
    let mut buf = Vec::new();
    write_frame(&mut buf, b"hello", false).unwrap();
    let (bin, payload) = read_frame(&mut buf.as_slice()).unwrap();
    assert!(!bin);
    assert_eq!(payload, b"hello");
}

#[test]
fn frame_roundtrip_binary_large() {
    let data = vec![0xABu8; 300 * 1024];
    let mut buf = Vec::new();
    write_frame(&mut buf, &data, true).unwrap();
    let (bin, payload) = read_frame(&mut buf.as_slice()).unwrap();
    assert!(bin);
    assert_eq!(payload.len(), data.len());
}

#[test]
fn frame_too_large_rejected() {
    let mut buf = Vec::new();
    let big = vec![0u8; (MAX_FRAME + 1) as usize];
    assert!(write_frame(&mut buf, &big, false).is_err());
}

/// A payload whose length wraps in `u32` (4 GiB + 5 reads as 5) is rejected too, and nothing
/// reaches the stream. The zeroed buffer is allocated lazily and never touched.
#[test]
#[cfg(target_pointer_width = "64")]
fn frame_whose_length_wraps_u32_is_rejected() {
    let mut buf = Vec::new();
    let huge = vec![0u8; u32::MAX as usize + 6];
    let r = write_frame(&mut buf, &huge, true);
    assert!(
        matches!(r, Err(protoagent_protocol::FrameError::TooLarge(u32::MAX))),
        "{r:?}"
    );
    assert!(buf.is_empty());
}

#[test]
fn wire_request_flatten_parse() {
    let line = r#"{"id":7,"action":"stop","name":"x"}"#;
    let wire: WireRequest = serde_json::from_str(line).unwrap();
    assert_eq!(wire.id, 7);
    match wire.action {
        Request::Stop { name } => assert_eq!(name, "x"),
        _ => panic!("wrong action"),
    }
}

#[test]
fn attach_cursor_params_serialize() {
    use protoagent_protocol::AttachMode;
    let v = serde_json::to_value(Request::Attach {
        name: "s".into(),
        after_off: 12345,
        feed: true,
        mode: AttachMode::Interactive,
    })
    .unwrap();
    assert_eq!(v["after_off"], 12345);
    assert_eq!(v["feed"], true);
    assert!(
        v.get("mode").is_none(),
        "interactive mode is omitted on the wire for older daemons"
    );
    assert!(
        v.get("after_gen").is_none(),
        "the unused field is gone from the wire"
    );
    // an older client still sending it is understood
    let old: Request =
        serde_json::from_str(r#"{"action":"attach","name":"s","after_gen":0,"after_off":7}"#)
            .unwrap();
    assert!(matches!(
        old,
        Request::Attach {
            after_off: 7,
            feed: false,
            mode: AttachMode::Interactive,
            ..
        }
    ));

    let ro = serde_json::to_value(Request::Attach {
        name: "s".into(),
        after_off: 0,
        feed: false,
        mode: AttachMode::ReadOnly,
    })
    .unwrap();
    assert_eq!(ro["mode"], "read_only");
    let ro_back: Request = serde_json::from_value(ro).unwrap();
    assert!(matches!(
        ro_back,
        Request::Attach {
            mode: AttachMode::ReadOnly,
            ..
        }
    ));

    let follow = serde_json::to_value(Request::Attach {
        name: "s".into(),
        after_off: 0,
        feed: false,
        mode: AttachMode::Follow,
    })
    .unwrap();
    assert_eq!(follow["mode"], "follow");
    let follow_back: Request = serde_json::from_value(follow).unwrap();
    assert!(matches!(
        follow_back,
        Request::Attach {
            mode: AttachMode::Follow,
            ..
        }
    ));
}

#[test]
fn foreign_session_markers() {
    use protoagent_protocol::is_foreign_session_var as f;
    for k in [
        "CLAUDECODE",
        "CLAUDE_CODE_CHILD_SESSION",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "CLAUDE_CODE_ENTRYPOINT",
        "AI_AGENT",
        "TERM_PROGRAM",
        "WARP_CLIENT_VERSION",
        "ANTIGRAVITY_AGENT",
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_LS_ADDRESS",
        "CODEX_THREAD_ID",
    ] {
        assert!(f(k), "{k}");
    }
    for k in [
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_USE_BEDROCK",
        "PATH",
        "HOME",
        "TERM",
    ] {
        assert!(!f(k), "{k}");
    }
}

#[test]
fn session_status_keeps_its_wire_strings() {
    use protoagent_protocol::{SessionInfo, Status};
    // what every daemon so far has sent
    let info: SessionInfo =
        serde_json::from_str(r#"{"id":"1","name":"a","cmd":"c","workdir":"/","status":"running"}"#)
            .unwrap();
    assert_eq!(info.status, Status::Running);
    assert_eq!(serde_json::to_value(Status::Failed).unwrap(), "failed");
    // a status a newer daemon may add must not break the whole list
    let info: SessionInfo = serde_json::from_str(
        r#"{"id":"1","name":"a","cmd":"c","workdir":"/","status":"oom-killed"}"#,
    )
    .unwrap();
    assert_eq!(info.status, Status::Stopped);
}

#[test]
fn waiting_fields_are_optional_on_the_wire() {
    use protoagent_protocol::SessionInfo;
    // an old daemon does not send them
    let old = r#"{"id":"1","name":"a","cmd":"c","workdir":"/","status":"running"}"#;
    let info: SessionInfo = serde_json::from_str(old).unwrap();
    assert!(info.waiting_since.is_empty() && info.waiting_msg.is_empty());
    // not waiting: nothing extra is sent to old clients
    let v = serde_json::to_value(&info).unwrap();
    assert!(v.get("waiting_since").is_none() && v.get("waiting_msg").is_none());

    let new = r#"{"id":"1","name":"a","cmd":"c","workdir":"/","status":"running",
        "waiting_since":"2026-10-27T10:00:00+00:00","waiting_msg":"needs approval"}"#;
    let info: SessionInfo = serde_json::from_str(new).unwrap();
    assert_eq!(info.waiting_since, "2026-10-27T10:00:00+00:00");
    assert_eq!(info.waiting_msg, "needs approval");
}

#[test]
fn notify_request_wire_shape() {
    use protoagent_protocol::NotifyKind;
    let v = serde_json::to_value(Request::Notify {
        name: "ab12".into(),
        kind: NotifyKind::Wait,
        message: String::new(),
        worker: false,
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "notify", "name": "ab12", "kind": "wait"})
    );
    let w: WireRequest =
        serde_json::from_str(r#"{"id":3,"action":"notify","name":"x","kind":"clear"}"#).unwrap();
    assert!(matches!(
        w.action,
        Request::Notify { kind: NotifyKind::Clear, ref message, .. } if message.is_empty()
    ));
}

#[test]
fn hook_request_wire_shape() {
    let v = serde_json::to_value(Request::Hook {
        name: "ab12".into(),
        raw: "{}".into(),
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "hook", "name": "ab12", "raw": "{}"})
    );
}

#[test]
fn project_read_requests_wire_shape() {
    let v = serde_json::to_value(Request::Projects).unwrap();
    assert_eq!(v, serde_json::json!({"action": "projects"}));
    let v = serde_json::to_value(Request::Project {
        workdir: "/w".into(),
        open: false,
        summarize: false,
    })
    .unwrap();
    assert_eq!(v, serde_json::json!({"action": "project", "workdir": "/w"}));
    let v = serde_json::to_value(Request::Project {
        workdir: "/w".into(),
        open: false,
        summarize: true,
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "project", "workdir": "/w", "summarize": true})
    );
    let w: WireRequest =
        serde_json::from_str(r#"{"id":4,"action":"project","workdir":"/w","open":true}"#).unwrap();
    assert!(matches!(w.action, Request::Project { open: true, .. }));
    let v = serde_json::to_value(Request::Assignments {
        workdir: "/w".into(),
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "assignments", "workdir": "/w"})
    );
}

#[test]
fn assignment_order_wire_shape() {
    let v = serde_json::to_value(Request::AssignmentOrder {
        workdir: "/w".into(),
        ids: vec!["b".into(), "a".into()],
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "assignment_order", "workdir": "/w", "ids": ["b", "a"]})
    );
}

#[test]
fn project_forget_wire_shape() {
    let v = serde_json::to_value(Request::ProjectForget {
        workdir: "/w".into(),
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "project_forget", "workdir": "/w"})
    );
}

#[test]
fn machine_wire_shape() {
    let v = serde_json::to_value(Request::Machine).unwrap();
    assert_eq!(v, serde_json::json!({"action": "machine"}));
    let m = protoagent_protocol::Machine {
        cpu_pct: 12.5,
        cores: 8,
        mem_used: 1,
        mem_total: 2,
        disk_used: 3,
        disk_total: 4,
        disk_path: "/h".into(),
        load1: 0.5,
        uptime_s: 60,
        agents: 2,
    };
    let v = serde_json::to_value(&m).unwrap();
    assert_eq!(
        v,
        serde_json::json!({"cpu_pct": 12.5, "cores": 8, "mem_used": 1, "mem_total": 2,
            "disk_used": 3, "disk_total": 4, "disk_path": "/h", "load1": 0.5,
            "uptime_s": 60, "agents": 2})
    );
    assert_eq!(
        serde_json::from_value::<protoagent_protocol::Machine>(v).unwrap(),
        m
    );
}

#[test]
fn linear_request_wire_shape() {
    let v = serde_json::to_value(Request::Linear {
        items: vec![protoagent_protocol::LinearItem {
            dir: "/p".into(),
            url: "https://linear.app/w/issue/CAN-1".into(),
        }],
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "linear",
            "items": [{"dir": "/p", "url": "https://linear.app/w/issue/CAN-1"}]})
    );
    let w: WireRequest = serde_json::from_str(r#"{"id":5,"action":"linear"}"#).unwrap();
    assert!(matches!(w.action, Request::Linear { ref items } if items.is_empty()));
}

#[test]
fn github_requests_wire_shape() {
    let v = serde_json::to_value(Request::Github {
        urls: vec!["https://github.com/o/r/pull/1".into()],
        heads: vec![protoagent_protocol::GithubHead {
            cwd: "/w".into(),
            branch: "feat/x".into(),
        }],
        focused: true,
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "github", "urls": ["https://github.com/o/r/pull/1"],
            "heads": [{"cwd": "/w", "branch": "feat/x"}], "focused": true})
    );
    // every field may be left out
    let w: WireRequest = serde_json::from_str(r#"{"id":5,"action":"github"}"#).unwrap();
    assert!(
        matches!(w.action, Request::Github { ref urls, focused: false, .. } if urls.is_empty())
    );
    let v = serde_json::to_value(Request::GithubMerge {
        url: "u".into(),
        head_oid: "abc".into(),
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "github_merge", "url": "u", "head_oid": "abc"})
    );
    let v = serde_json::to_value(Request::GithubCiLog {
        url: "u".into(),
        lines: 150,
    })
    .unwrap();
    assert_eq!(
        v,
        serde_json::json!({"action": "github_ci_log", "url": "u", "lines": 150})
    );
    let v = serde_json::to_value(Request::GithubPr { url: "u".into() }).unwrap();
    assert_eq!(v, serde_json::json!({"action": "github_pr", "url": "u"}));
}

#[test]
fn session_cwd_falls_back_to_workdir() {
    // sessions.json written before `cwd` existed
    let old: SessionInfo = serde_json::from_str(
        r#"{"id":"i","name":"n","cmd":"c","workdir":"/p","status":"running"}"#,
    )
    .expect("old session reads");
    assert_eq!(old.cwd(), "/p");
    let wt = SessionInfo {
        cwd: "/p/.wt/x".into(),
        ..old
    };
    assert_eq!(wt.cwd(), "/p/.wt/x");
    assert!(serde_json::to_string(&SessionInfo::default())
        .expect("json")
        .find("cwd")
        .is_none());
}

#[test]
fn session_info_agent_kind_wire_roundtrip_and_backcompat() {
    // Older daemon JSON without `agent_kind` deserializes to None.
    let old: SessionInfo = serde_json::from_str(
        r#"{"id":"i","name":"n","cmd":"c","workdir":"/p","status":"running"}"#,
    )
    .expect("old session without agent_kind");
    assert_eq!(old.agent_kind, None);
    let old_out = serde_json::to_string(&old).expect("serialize none");
    assert!(
        !old_out.contains("agent_kind"),
        "None agent_kind must be omitted on wire: {old_out}"
    );

    // Known AgentKind round-trips cleanly as kebab-case.
    let with_kind = SessionInfo {
        agent_kind: Some(AgentKind::Claude),
        ..old
    };
    let json = serde_json::to_string(&with_kind).expect("serialize some");
    assert!(json.contains(r#""agent_kind":"claude""#), "got {json}");
    let back: SessionInfo = serde_json::from_str(&json).expect("deserialize some");
    assert_eq!(back.agent_kind, Some(AgentKind::Claude));

    // Unknown future wire value degrades lossily to Generic instead of failing.
    let future: SessionInfo = serde_json::from_str(
        r#"{"id":"i","name":"n","cmd":"c","workdir":"/p","status":"running","agent_kind":"future-agent"}"#,
    )
    .expect("future agent_kind should not fail deserialization");
    assert_eq!(future.agent_kind, Some(AgentKind::Generic));
}

#[test]
fn semantic_permission_and_control_wire_roundtrip() {
    use protoagent_protocol::{cap, PermissionDecision, SessionControl};

    assert!(cap::ALL.contains(&cap::SEMANTIC_CONTROL));

    let allow = PermissionDecision::Allow {
        updated_input: Some(serde_json::json!({"command": "ls"})),
        remember: Some(serde_json::json!([{"type": "setMode", "mode": "acceptEdits"}])),
    };
    let req_perm = Request::SessionPermission {
        name: "s1".into(),
        request_id: "r1".into(),
        decision: allow.clone(),
    };
    let val = serde_json::to_value(&req_perm).expect("serialize session_permission");
    assert_eq!(val["action"], "session_permission");
    assert_eq!(val["decision"]["decision"], "allow");
    let back: Request = serde_json::from_value(val).expect("deserialize session_permission");
    assert!(matches!(back, Request::SessionPermission { decision, .. } if decision == allow));

    assert_eq!(
        allow.to_legacy_claude(),
        serde_json::json!({
            "behavior": "allow",
            "updatedInput": {"command": "ls"},
            "updatedPermissions": [{"type": "setMode", "mode": "acceptEdits"}],
        })
    );

    let deny = PermissionDecision::Deny {
        message: "stopped".into(),
        interrupt: true,
    };
    assert_eq!(
        deny.to_legacy_claude(),
        serde_json::json!({"behavior": "deny", "message": "stopped", "interrupt": true})
    );

    let controls = [
        (
            SessionControl::Interrupt,
            serde_json::json!({"subtype": "interrupt"}),
        ),
        (
            SessionControl::Initialize,
            serde_json::json!({"subtype": "initialize"}),
        ),
        (
            SessionControl::SetModel {
                model: "opus".into(),
            },
            serde_json::json!({"subtype": "set_model", "model": "opus"}),
        ),
        (
            SessionControl::SetEffort {
                effort: "high".into(),
            },
            serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "high"}}),
        ),
        (
            SessionControl::SetPermissionMode {
                mode: "plan".into(),
            },
            serde_json::json!({"subtype": "set_permission_mode", "mode": "plan"}),
        ),
        (
            SessionControl::GetContextUsage,
            serde_json::json!({"subtype": "get_context_usage"}),
        ),
        (
            SessionControl::RewindFiles {
                user_message_id: "u1".into(),
                dry_run: true,
            },
            serde_json::json!({"subtype": "rewind_files", "user_message_id": "u1", "dry_run": true}),
        ),
        (
            SessionControl::FileSuggestions {
                query: "src".into(),
            },
            serde_json::json!({"subtype": "file_suggestions", "query": "src"}),
        ),
        (
            SessionControl::SetMaxThinkingTokens {
                max_thinking_tokens: Some(4096),
            },
            serde_json::json!({"subtype": "set_max_thinking_tokens", "max_thinking_tokens": 4096}),
        ),
        (
            SessionControl::McpStatus,
            serde_json::json!({"subtype": "mcp_status"}),
        ),
        (
            SessionControl::StopTask {
                task_id: "t1".into(),
            },
            serde_json::json!({"subtype": "stop_task", "task_id": "t1"}),
        ),
    ];

    for (ctrl, legacy) in controls {
        let req = Request::SessionControl {
            name: "s1".into(),
            control: ctrl.clone(),
        };
        let encoded = serde_json::to_value(&req).expect("serialize session_control");
        assert_eq!(encoded["action"], "session_control");
        let decoded: Request =
            serde_json::from_value(encoded).expect("deserialize session_control");
        assert!(matches!(decoded, Request::SessionControl { control, .. } if control == ctrl));
        assert_eq!(ctrl.to_legacy_claude(), legacy);
    }
}

#[test]
fn semantic_requests_fall_back_to_legacy_on_unknown_request_and_missing_cap() {
    use protoagent_protocol::{
        client::Connection, read_json, write_json, Hello, HelloAck, PermissionDecision, Response,
        SessionControl, PROTO_VERSION,
    };
    use std::os::unix::net::UnixListener;

    fn run_mock(
        caps: Option<Vec<String>>,
        reject_semantic: bool,
    ) -> (std::path::PathBuf, std::thread::JoinHandle<Vec<String>>) {
        let sock = std::env::temp_dir().join(format!(
            "pa-semantic-fallback-{}-{}-{}.sock",
            std::process::id(),
            caps.is_some() as u8,
            reject_semantic as u8
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind mock daemon");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _hello: Hello = read_json(&mut stream).expect("hello");
            write_json(
                &mut stream,
                &HelloAck {
                    proto: PROTO_VERSION,
                    server: "mock-old".into(),
                    caps,
                },
            )
            .expect("hello ack");
            let mut actions = Vec::new();
            for _ in 0..(if reject_semantic { 4 } else { 2 }) {
                let req: serde_json::Value = read_json(&mut stream).expect("request");
                let id = req["id"].as_u64().unwrap_or(0);
                let action = req["action"].as_str().unwrap_or_default().to_string();
                actions.push(action.clone());
                if reject_semantic
                    && matches!(action.as_str(), "session_permission" | "session_control")
                {
                    write_json(
                        &mut stream,
                        &Response {
                            id,
                            ok: false,
                            error: Some(format!(
                                "bad request: unknown variant `{action}`, expected `list`"
                            )),
                            code: None,
                            data: None,
                        },
                    )
                    .expect("unknown err");
                } else {
                    write_json(
                        &mut stream,
                        &Response {
                            id,
                            ok: true,
                            error: None,
                            code: None,
                            data: Some(serde_json::json!({"ok": true})),
                        },
                    )
                    .expect("ok");
                }
            }
            actions
        });
        (sock, handle)
    }

    // Case 1: older daemon advertises caps without `semantic_control` -> sends legacy directly.
    let (sock1, h1) = run_mock(Some(vec![]), false);
    let mut c1 = Connection::connect_to(&sock1).expect("connect1");
    c1.session_permission(
        "s1",
        "r1",
        PermissionDecision::Deny {
            message: "no".into(),
            interrupt: false,
        },
    )
    .expect("perm fallback via caps");
    c1.session_control("s1", SessionControl::Interrupt)
        .expect("ctrl fallback via caps");
    drop(c1);
    let seen1 = h1.join().expect("join1");
    let _ = std::fs::remove_file(&sock1);
    assert_eq!(seen1, vec!["answer_permission", "control"]);

    // Case 2: daemon reports `caps: None` -> tries semantic, falls back on `unknown request`.
    let (sock2, h2) = run_mock(None, true);
    let mut c2 = Connection::connect_to(&sock2).expect("connect2");
    c2.session_permission(
        "s1",
        "r1",
        PermissionDecision::Deny {
            message: "no".into(),
            interrupt: false,
        },
    )
    .expect("perm fallback via unknown request");
    c2.session_control("s1", SessionControl::Interrupt)
        .expect("ctrl fallback via unknown request");
    drop(c2);
    let seen2 = h2.join().expect("join2");
    let _ = std::fs::remove_file(&sock2);
    assert_eq!(
        seen2,
        vec![
            "session_permission",
            "answer_permission",
            "session_control",
            "control",
        ]
    );
}

#[test]
fn agent_catalog_wire_roundtrip_and_old_daemon_fallback() {
    use protoagent_protocol::client::Connection;
    use protoagent_protocol::{
        read_json, write_json, AgentCatalog, AgentKind, CatalogModel, Hello, HelloAck, Response,
        PROTO_VERSION,
    };
    use std::os::unix::net::UnixListener;

    let req = Request::AgentCatalog {
        workdir: Some("/work/app".into()),
        refresh: true,
    };
    let req_json = serde_json::to_value(&req).unwrap();
    assert_eq!(
        req_json,
        serde_json::json!({
            "action": "agent_catalog",
            "workdir": "/work/app",
            "refresh": true
        })
    );
    let back: Request = serde_json::from_value(req_json).unwrap();
    assert!(matches!(
        back,
        Request::AgentCatalog { workdir: Some(ref w), refresh: true } if w == "/work/app"
    ));

    // Defaults when omitted on the wire.
    let minimal: Request = serde_json::from_value(serde_json::json!({
        "action": "agent_catalog"
    }))
    .unwrap();
    assert!(matches!(
        minimal,
        Request::AgentCatalog {
            workdir: None,
            refresh: false
        }
    ));

    let catalog = vec![AgentCatalog {
        kind: AgentKind::Agy,
        models: vec![CatalogModel {
            id: "gemini-4-neon".into(),
            label: "Neon".into(),
            efforts: vec!["low".into(), "high".into()],
        }],
        custom_agents: vec!["reviewer".into()],
    }];
    let encoded = serde_json::to_value(&catalog).unwrap();
    let decoded: Vec<AgentCatalog> = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, catalog);

    let run_mock = |caps: Option<Vec<String>>| {
        let sock = std::env::temp_dir().join(format!(
            "pa-cat-mock-{}-{}.sock",
            std::process::id(),
            caps.is_some() as u8
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind mock daemon");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _hello: Hello = read_json(&mut stream).expect("hello");
            let has_caps = caps.is_some();
            write_json(
                &mut stream,
                &HelloAck {
                    proto: PROTO_VERSION,
                    server: "mock-old".into(),
                    caps,
                },
            )
            .expect("hello ack");
            if !has_caps {
                let req: serde_json::Value = read_json(&mut stream).expect("request");
                let id = req["id"].as_u64().unwrap_or(0);
                write_json(
                    &mut stream,
                    &Response {
                        id,
                        ok: false,
                        error: Some(
                            "bad request: unknown variant `agent_catalog`, expected `list`".into(),
                        ),
                        code: None,
                        data: None,
                    },
                )
                .expect("unknown err");
            }
        });
        (sock, handle)
    };

    // Older daemon advertising caps without `agent_catalog` returns Ok(None) without sending.
    let (sock1, h1) = run_mock(Some(vec![]));
    let mut c1 = Connection::connect_to(&sock1).expect("connect1");
    assert_eq!(c1.agent_catalog(None, false).unwrap(), None);
    drop(c1);
    h1.join().unwrap();
    let _ = std::fs::remove_file(&sock1);

    // Older daemon with `caps: None` returns Ok(None) on `unknown variant`.
    let (sock2, h2) = run_mock(None);
    let mut c2 = Connection::connect_to(&sock2).expect("connect2");
    assert_eq!(c2.agent_catalog(Some("/p"), false).unwrap(), None);
    drop(c2);
    h2.join().unwrap();
    let _ = std::fs::remove_file(&sock2);
}

#[test]
fn read_file_stops_at_size_without_trailing_empty_request() {
    use protoagent_protocol::client::Connection;
    use protoagent_protocol::{
        read_json, write_json, FileChunk, Hello, HelloAck, Response, PROTO_VERSION, READ_CHUNK,
    };
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let run_case = |data: Vec<u8>, expected_calls: usize| {
        let sock =
            std::env::temp_dir().join(format!("pa-rf-{}-{}.sock", std::process::id(), data.len()));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = Arc::clone(&calls);
        let data_srv = data.clone();
        let h = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let hello: Hello = read_json(&mut stream).expect("hello");
            assert_eq!(hello.client, "ui/test-rf");
            write_json(
                &mut stream,
                &HelloAck {
                    proto: PROTO_VERSION,
                    server: "mock".into(),
                    caps: Some(vec![]),
                },
            )
            .expect("ack");
            while let Ok((_, payload)) = read_frame(&mut stream) {
                let req = WireRequest::from_slice(&payload).expect("wire req");
                calls_srv.fetch_add(1, Ordering::SeqCst);
                let Request::ReadFile { offset, len, .. } = req.action else {
                    panic!("unexpected req: {:?}", req.action);
                };
                let start = (offset as usize).min(data_srv.len());
                let end = start.saturating_add(len as usize).min(data_srv.len());
                let chunk = FileChunk::new(data_srv.len() as u64, &data_srv[start..end]);
                write_json(
                    &mut stream,
                    &Response {
                        id: req.id,
                        ok: true,
                        error: None,
                        code: None,
                        data: Some(serde_json::to_value(chunk).unwrap()),
                    },
                )
                .expect("chunk");
            }
        });

        let mut conn = Connection::connect_to_as(&sock, "ui/test-rf").expect("connect");
        let mut out = Vec::new();
        let written = conn.read_file("/f", &mut out).expect("read_file");
        assert_eq!(written as usize, data.len());
        assert_eq!(out, data);
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
        drop(conn);
        h.join().unwrap();
        let _ = std::fs::remove_file(&sock);
    };

    run_case(Vec::new(), 1);
    run_case(b"hello".to_vec(), 1);
    run_case(vec![b'x'; READ_CHUNK as usize + 5], 2);
}

#[test]
fn read_frame_into_handles_partial_reads_and_max_frame_boundary() {
    use protoagent_protocol::{read_frame_into, FrameError};
    use std::io::Read;

    struct SlowReader {
        data: Vec<u8>,
        pos: usize,
        step: usize,
    }
    impl Read for SlowReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = self.data.len().saturating_sub(self.pos);
            let n = left.min(self.step).min(buf.len());
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    let mut wire = Vec::new();
    write_frame(&mut wire, b"abc", true).unwrap();
    write_frame(&mut wire, b"hello world", false).unwrap();
    let mut r = SlowReader {
        data: wire,
        pos: 0,
        step: 2,
    };
    let mut buf = Vec::new();
    assert!(read_frame_into(&mut r, &mut buf).unwrap());
    assert_eq!(buf, b"abc");
    assert!(!read_frame_into(&mut r, &mut buf).unwrap());
    assert_eq!(buf, b"hello world");

    let mut too_big = Vec::new();
    too_big.extend_from_slice(&(MAX_FRAME + 1).to_le_bytes());
    too_big.push(0);
    assert!(matches!(
        read_frame_into(&mut too_big.as_slice(), &mut buf),
        Err(FrameError::TooLarge(_))
    ));
}

#[test]
fn acp_wire_types_and_requests_roundtrip() {
    use protoagent_protocol::{
        cap, BlobRef, HeadlessTransport, PermissionDecision, PermissionScope, SessionControl,
    };

    assert!(cap::ALL.contains(&cap::ACP));
    assert_eq!(AgentKind::from_wire_lossy("acp"), AgentKind::Acp);
    assert_eq!(AgentKind::Acp.config_client_name(), "acp");
    assert!(AgentKind::Acp.caps().headless);
    assert!(AgentKind::Acp.caps().control_requests);
    assert!(!AgentKind::Acp.caps().echoes_input);
    assert!(!AgentKind::Acp.caps().has_transcript);
    assert!(!AgentKind::Acp.caps().movable);
    assert!(AgentKind::Acp.caps().supports_model);
    assert!(AgentKind::Acp.caps().supports_effort);
    assert!(!AgentKind::Acp.caps().default_bypass);

    for t in [
        HeadlessTransport::StreamJson,
        HeadlessTransport::Acp,
        HeadlessTransport::CodexAppServer,
        HeadlessTransport::PiRpc,
    ] {
        let j = serde_json::to_string(&t).expect("serialize transport");
        let b: HeadlessTransport = serde_json::from_str(&j).expect("deserialize transport");
        assert_eq!(b, t);
    }

    let scope = PermissionScope::CommandPrefix;
    let sj = serde_json::to_string(&scope).expect("serialize scope");
    assert_eq!(sj, r#""command_prefix""#);
    assert_eq!(
        serde_json::from_str::<PermissionScope>(&sj).expect("deserialize scope"),
        scope
    );

    let sel = PermissionDecision::SelectOption {
        option_id: "0".into(),
    };
    let val = serde_json::to_value(&sel).expect("serialize select_option");
    assert_eq!(
        val,
        serde_json::json!({"decision": "select_option", "option_id": "0"})
    );
    assert_eq!(sel.to_legacy_claude(), serde_json::Value::Null);
    assert_eq!(
        serde_json::from_value::<PermissionDecision>(val).expect("deserialize select_option"),
        sel
    );

    let raw_payload =
        serde_json::value::RawValue::from_string(r#"{"x":1}"#.into()).expect("valid raw json");
    let new_controls = [
        SessionControl::SetConfigOption {
            config_id: "model".into(),
            value: serde_json::json!("sonnet"),
        },
        SessionControl::Steer {
            text: "focus on tests".into(),
        },
        SessionControl::Compact,
        SessionControl::Authenticate {
            method_id: "oauth".into(),
        },
        SessionControl::ElicitationReply {
            request_id: "e1".into(),
            action: "accept".into(),
            content: Some(serde_json::json!({"ok": true})),
        },
        SessionControl::ExtCommand {
            namespace: "qwen".into(),
            kind: "a2ui".into(),
            payload: raw_payload,
        },
    ];
    for ctrl in new_controls {
        assert_eq!(ctrl.to_legacy_claude(), serde_json::Value::Null);
        let j = serde_json::to_string(&ctrl).expect("serialize control");
        let back: SessionControl = serde_json::from_str(&j).expect("deserialize control");
        assert_eq!(back, ctrl);

        let req = Request::SessionControl {
            name: "s1".into(),
            control: ctrl.clone(),
        };
        let rj = serde_json::to_string(&req).expect("serialize request");
        let rback: Request = serde_json::from_str(&rj).expect("deserialize request");
        assert!(matches!(rback, Request::SessionControl { control, .. } if control == ctrl));
    }

    let blob = BlobRef {
        sha256: "deadbeef".into(),
        mime: "image/png".into(),
        bytes: 4096,
        preview: "[png]".into(),
    };
    let prompt_req = Request::SessionPrompt {
        name: "s1".into(),
        text: "describe".into(),
        images: vec![blob.clone()],
    };
    let v = serde_json::to_value(&prompt_req).expect("serialize session_prompt");
    assert_eq!(v["action"], "session_prompt");
    assert_eq!(v["images"][0]["sha256"], "deadbeef");
    assert!(matches!(
        serde_json::from_value::<Request>(v).expect("deserialize session_prompt"),
        Request::SessionPrompt { name, text, images }
            if name == "s1" && text == "describe" && images == vec![blob]
    ));

    let put_req = Request::BlobPut {
        session: "s1".into(),
        mime: "text/plain".into(),
        data_b64: "aGVsbG8=".into(),
    };
    let v = serde_json::to_value(&put_req).expect("serialize blob_put");
    assert_eq!(
        v,
        serde_json::json!({"action": "blob_put", "session": "s1", "mime": "text/plain", "data_b64": "aGVsbG8="})
    );
    assert!(matches!(
        serde_json::from_value::<Request>(v).expect("deserialize blob_put"),
        Request::BlobPut { .. }
    ));

    let get_req = Request::BlobGet {
        session: "s1".into(),
        sha256: "abcd".into(),
        offset: 128,
        limit: 1024,
    };
    let v = serde_json::to_value(&get_req).expect("serialize blob_get");
    assert_eq!(
        v,
        serde_json::json!({"action": "blob_get", "session": "s1", "sha256": "abcd", "offset": 128, "limit": 1024})
    );
    assert!(matches!(
        serde_json::from_value::<Request>(v).expect("deserialize blob_get"),
        Request::BlobGet { .. }
    ));
}

#[test]
fn acp_only_variants_refuse_legacy_null_fallback() {
    use protoagent_protocol::{
        client::Connection, is_unsupported, read_json, write_json, Hello, HelloAck,
        PermissionDecision, Response, SessionControl, PROTO_VERSION,
    };
    use std::os::unix::net::UnixListener;

    let sock = std::env::temp_dir().join(format!("pa-acp-null-guard-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).expect("bind mock daemon");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _hello: Hello = read_json(&mut stream).expect("hello");
        write_json(
            &mut stream,
            &HelloAck {
                proto: PROTO_VERSION,
                server: "mock-old".into(),
                caps: Some(vec![]), // lacks SEMANTIC_CONTROL
            },
        )
        .expect("hello ack");
        // On legacy fallback without SEMANTIC_CONTROL, nothing should be sent for ACP-only variants.
        // We send a health probe next to confirm the socket stayed clean.
        let req: serde_json::Value = read_json(&mut stream).expect("health probe");
        let id = req["id"].as_u64().unwrap_or(0);
        assert_eq!(req["action"], "health");
        write_json(
            &mut stream,
            &Response {
                id,
                ok: true,
                error: None,
                code: None,
                data: None,
            },
        )
        .expect("health ok");
    });

    let mut conn = Connection::connect_to(&sock).expect("connect");
    let perm_err = conn
        .session_permission(
            "s1",
            "r1",
            PermissionDecision::SelectOption {
                option_id: "0".into(),
            },
        )
        .expect_err("select_option must not fall back to null");
    assert!(is_unsupported(&perm_err), "got: {perm_err:?}");

    let ctrl_err = conn
        .session_control("s1", SessionControl::Compact)
        .expect_err("compact must not fall back to null");
    assert!(is_unsupported(&ctrl_err), "got: {ctrl_err:?}");

    conn.call(&Request::Health)
        .expect("socket stays clean after refusals");
    handle.join().expect("mock daemon");
    let _ = std::fs::remove_file(&sock);
}

#[test]
fn session_prompt_or_fallback_sends_legacy_line_when_unsupported_or_old() {
    use protoagent_protocol::{
        cap, client::Connection, read_json, write_json, Hello, HelloAck, Response, ERR_UNSUPPORTED,
        PROTO_VERSION,
    };
    use std::os::unix::net::UnixListener;

    let legacy = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n";

    // Case 1: daemon lacks `cap::ACP` (e.g. v0.8.30).
    let sock1 = std::env::temp_dir().join(format!("pa-acp-fb-old-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock1);
    let listener1 = UnixListener::bind(&sock1).expect("bind mock old");
    let h1 = std::thread::spawn(move || {
        let (mut stream, _) = listener1.accept().expect("accept");
        let _hello: Hello = read_json(&mut stream).expect("hello");
        write_json(
            &mut stream,
            &HelloAck {
                proto: PROTO_VERSION,
                server: "mock-v0.8.30".into(),
                caps: Some(vec![]),
            },
        )
        .expect("hello ack");
        let req: serde_json::Value = read_json(&mut stream).expect("input req");
        assert_eq!(req["action"], "input");
        let raw: Vec<u8> = serde_json::from_value(req["data"].clone()).expect("byte array data");
        assert_eq!(raw, legacy.as_bytes());
        write_json(
            &mut stream,
            &Response {
                id: req["id"].as_u64().unwrap_or(0),
                ok: true,
                error: None,
                code: None,
                data: None,
            },
        )
        .expect("ok");
    });
    let mut c1 = Connection::connect_to(&sock1).expect("connect old");
    c1.session_prompt_or_fallback("s1", "hi", vec![], Some(legacy))
        .expect("fallback succeeds on old daemon");
    h1.join().expect("mock old");
    let _ = std::fs::remove_file(&sock1);

    // Case 2: daemon advertises `cap::ACP` but returns `ERR_UNSUPPORTED` (e.g. v0.8.31).
    let sock2 = std::env::temp_dir().join(format!("pa-acp-fb-unsup-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock2);
    let listener2 = UnixListener::bind(&sock2).expect("bind mock unsup");
    let h2 = std::thread::spawn(move || {
        let (mut stream, _) = listener2.accept().expect("accept");
        let _hello: Hello = read_json(&mut stream).expect("hello");
        write_json(
            &mut stream,
            &HelloAck {
                proto: PROTO_VERSION,
                server: "mock-v0.8.31".into(),
                caps: Some(vec![cap::ACP.into()]),
            },
        )
        .expect("hello ack");
        let sp: serde_json::Value = read_json(&mut stream).expect("session_prompt");
        assert_eq!(sp["action"], "session_prompt");
        write_json(
            &mut stream,
            &Response {
                id: sp["id"].as_u64().unwrap_or(0),
                ok: false,
                error: Some("not implemented yet".into()),
                code: Some(ERR_UNSUPPORTED.into()),
                data: None,
            },
        )
        .expect("unsupported");
        let req: serde_json::Value = read_json(&mut stream).expect("fallback input");
        assert_eq!(req["action"], "input");
        let raw: Vec<u8> = serde_json::from_value(req["data"].clone()).expect("byte array data");
        assert_eq!(raw, legacy.as_bytes());
        write_json(
            &mut stream,
            &Response {
                id: req["id"].as_u64().unwrap_or(0),
                ok: true,
                error: None,
                code: None,
                data: None,
            },
        )
        .expect("ok");
    });
    let mut c2 = Connection::connect_to(&sock2).expect("connect unsup");
    c2.session_prompt_or_fallback("s1", "hi", vec![], Some(legacy))
        .expect("fallback succeeds on ERR_UNSUPPORTED daemon");
    h2.join().expect("mock unsup");
    let _ = std::fs::remove_file(&sock2);
}

#[test]
fn move_plan_handoff_fallback_wire_compat() {
    use protoagent_protocol::MovePlan;

    let native = MovePlan {
        agent_session_id: "sid-1".into(),
        remote: "git@example.com:o/r.git".into(),
        branch: "pa/fix".into(),
        dirty: false,
        bytes: 42,
        handoff_fallback: false,
    };
    let native_json = serde_json::to_value(&native).expect("serialize native MovePlan");
    assert!(
        native_json.get("handoff_fallback").is_none(),
        "handoff_fallback=false must be omitted for wire compatibility"
    );
    let legacy: MovePlan =
        serde_json::from_value(native_json).expect("deserialize legacy MovePlan");
    assert!(!legacy.handoff_fallback);

    let fallback = MovePlan {
        handoff_fallback: true,
        ..native
    };
    let fb_json = serde_json::to_value(&fallback).expect("serialize fallback MovePlan");
    assert_eq!(fb_json["handoff_fallback"], serde_json::json!(true));
    let decoded: MovePlan = serde_json::from_value(fb_json).expect("deserialize fallback MovePlan");
    assert!(decoded.handoff_fallback);
}

#[test]
fn health_runtime_metrics_wire_shape_and_backcompat() {
    use protoagent_protocol::{Health, RuntimeMetrics};

    // Legacy Health JSON without `runtime` deserializes to None.
    let old: Health = serde_json::from_str(
        r#"{"pid":42,"budget_mode":"none","sessions":3,"zombies":0,"daemon_rss_kb":1024}"#,
    )
    .expect("legacy health");
    assert_eq!(old.runtime, None);
    let old_val = serde_json::to_value(&old).expect("serialize legacy health");
    assert!(
        old_val.get("runtime").is_none(),
        "runtime: None must be omitted on the wire: {old_val}"
    );

    // Partial `runtime` object defaults missing fields to zero.
    let partial: Health = serde_json::from_str(
        r#"{"pid":42,"budget_mode":"none","sessions":3,"zombies":0,"daemon_rss_kb":1024,"runtime":{}}"#,
    )
    .expect("partial runtime");
    assert_eq!(partial.runtime, Some(RuntimeMetrics::default()));

    // Full RuntimeMetrics encodes all 7 fields and round-trips cleanly.
    let metrics = RuntimeMetrics {
        num_workers: 4,
        num_alive_tasks: 12,
        global_queue_depth: 2,
        rpc_fast_queue_depth: 1,
        rpc_fast_in_flight: 3,
        rpc_io_queue_depth: 5,
        rpc_io_in_flight: 6,
    };
    let full = Health {
        runtime: Some(metrics.clone()),
        ..old
    };
    let val = serde_json::to_value(&full).expect("serialize full health");
    assert_eq!(
        val["runtime"],
        serde_json::json!({
            "num_workers": 4,
            "num_alive_tasks": 12,
            "global_queue_depth": 2,
            "rpc_fast_queue_depth": 1,
            "rpc_fast_in_flight": 3,
            "rpc_io_queue_depth": 5,
            "rpc_io_in_flight": 6
        })
    );
    let roundtrip: Health = serde_json::from_value(val).expect("deserialize full health");
    assert_eq!(roundtrip.runtime, Some(metrics));
}

#[test]
fn is_sigint_exit_matches_negative_and_posix_codes() {
    use protoagent_protocol::is_sigint_exit;

    assert!(is_sigint_exit(-2));
    assert!(is_sigint_exit(130));
    for code in [0, 1, 2, -1, -9, -15, 129, 137, 143, i32::MIN, i32::MAX] {
        assert!(!is_sigint_exit(code), "unexpected SIGINT match for {code}");
    }
}

#[test]
fn exit_signal_name_maps_universal_posix_signals_only() {
    use protoagent_protocol::{exit_signal_name, EXIT_UNKNOWN};

    let universal = [
        (1, "SIGHUP"),
        (2, "SIGINT"),
        (3, "SIGQUIT"),
        (4, "SIGILL"),
        (6, "SIGABRT"),
        (8, "SIGFPE"),
        (9, "SIGKILL"),
        (11, "SIGSEGV"),
        (13, "SIGPIPE"),
        (14, "SIGALRM"),
        (15, "SIGTERM"),
    ];
    for (sig, name) in universal {
        if sig >= 2 {
            assert_eq!(exit_signal_name(-sig), Some(name), "neg -{sig}");
        }
        assert_eq!(
            exit_signal_name(128 + sig),
            Some(name),
            "posix {}",
            128 + sig
        );
    }
    assert_eq!(exit_signal_name(-1), None, "sentinel -1 is not SIGHUP");
    assert_eq!(exit_signal_name(EXIT_UNKNOWN), None);
    for unknown in [
        -1,
        -5,
        -7,
        -10,
        -12,
        -16,
        -99,
        i32::MIN,
        133,
        135,
        138,
        140,
        0,
        1,
        127,
        128,
        144,
        255,
        i32::MAX,
    ] {
        assert_eq!(exit_signal_name(unknown), None, "code {unknown}");
    }
}

#[test]
fn format_exit_reason_handles_signals_unknown_negative_and_numeric_codes() {
    use protoagent_protocol::format_exit_reason;

    assert_eq!(format_exit_reason(-1), "-1");
    assert_eq!(format_exit_reason(129), "SIGHUP");
    assert_eq!(format_exit_reason(-2), "SIGINT");
    assert_eq!(format_exit_reason(130), "SIGINT");
    assert_eq!(format_exit_reason(-9), "SIGKILL");
    assert_eq!(format_exit_reason(137), "SIGKILL");
    assert_eq!(format_exit_reason(-11), "SIGSEGV");
    assert_eq!(format_exit_reason(139), "SIGSEGV");
    assert_eq!(format_exit_reason(-15), "SIGTERM");
    assert_eq!(format_exit_reason(143), "SIGTERM");
    assert_eq!(format_exit_reason(-5), "signal 5");
    assert_eq!(format_exit_reason(-42), "signal 42");
    assert_eq!(format_exit_reason(i32::MIN), "signal 2147483648");
    assert_eq!(format_exit_reason(0), "0");
    assert_eq!(format_exit_reason(1), "1");
    assert_eq!(format_exit_reason(101), "101");
    assert_eq!(format_exit_reason(128), "128");
    assert_eq!(format_exit_reason(133), "133");
    assert_eq!(format_exit_reason(144), "144");
    assert_eq!(format_exit_reason(255), "255");
}
