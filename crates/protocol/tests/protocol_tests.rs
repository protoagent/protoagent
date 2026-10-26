use protoagent_protocol::{read_frame, write_frame, Request, WireRequest, MAX_FRAME};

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
    })
    .unwrap();
    assert_eq!(v["after_off"], 12345);
    assert!(
        v.get("after_gen").is_none(),
        "the unused field is gone from the wire"
    );
    // an older client still sending it is understood
    let old: Request =
        serde_json::from_str(r#"{"action":"attach","name":"s","after_gen":0,"after_off":7}"#)
            .unwrap();
    assert!(matches!(old, Request::Attach { after_off: 7, .. }));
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
    ] {
        assert!(f(k), "{k}");
    }
    for k in [
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_USE_BEDROCK",
        "PATH",
        "HOME",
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
