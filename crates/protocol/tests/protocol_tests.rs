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
    let v = serde_json::to_value(Request::Attach {
        name: "s".into(),
        after_off: 12345,
        feed: true,
    })
    .unwrap();
    assert_eq!(v["after_off"], 12345);
    assert_eq!(v["feed"], true);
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
