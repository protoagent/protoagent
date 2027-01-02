//! Offline golden conformance suite covering all 13 CLI capture fixtures and the Wave 0A/0B
//! control-plane contracts (zero subprocesses, `< 5 ms` target runtime).

use protoagent_core::acp::{
    select_permission_option, AcpAuthMatcher, AcpProfileCfg, LoadReconciler, TurnRecoveryState,
};
use protoagent_core::driver::acp::AcpDriver;
use protoagent_core::driver::codex_rpc::CodexAppServerDriver;
use protoagent_core::driver::common::{
    BlobSpillPolicy, DeltaCoalescer, LineSplitter, SplitEvent, TurnFingerprinter,
    LINE_SHRINK_TARGET,
};
use protoagent_core::driver::guard::{classify_turn_error, LoopDetector, LoopVerdict};
use protoagent_core::driver::pi_rpc::PiRpcDriver;
use protoagent_core::driver::{
    DriverAction, DriverCommand, DriverError, HostReply, SessionDriver, StartContext,
};
use protoagent_core::handoff::{build_handoff, HandoffOpts};
use protoagent_core::policy::{PermissionPolicy, PolicyContext, PolicyVerdict};
use protoagent_core::pricing::{normalize_inclusive_input_tokens, PricingCatalog, UsageAggregator};
use protoagent_protocol::events::{
    CanonicalEnvelope, CanonicalEvent, PermissionOption, TokenUsage, TurnErrorKind, UsageScope,
};
use protoagent_protocol::{BlobRef, PermissionDecision, PermissionScope, SessionControl};
use serde_json::{json, value::RawValue, Value};
use std::path::PathBuf;

const ALL_FIXTURES: [&str; 13] = [
    "agy", "auggie", "cline", "codex", "copilot", "cursor", "gemini", "goose", "kimi", "opencode",
    "pi", "qwen", "vibe",
];

fn load_fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acp")
        .join(format!("{name}.json"));
    let raw = std::fs::read_to_string(&path).expect("read fixture json");
    serde_json::from_str(&raw).expect("parse fixture json")
}

fn feed_json_line(driver: &mut AcpDriver, val: &Value, out: &mut Vec<DriverAction>) {
    let mut line = serde_json::to_vec(val).expect("serialize frame");
    line.push(b'\n');
    driver.on_stdout(&line, out);
}

#[test]
fn all_13_cli_fixtures_conform_offline() {
    let mut acp_count = 0usize;
    let mut non_acp_seen = Vec::new();

    for name in ALL_FIXTURES {
        let fx = load_fixture(name);
        assert_eq!(fx["agent"].as_str(), Some(name), "fixture agent mismatch");
        let transport = fx["transport"].as_str().unwrap_or("");

        match transport {
            "acp" => {
                acp_count += 1;
                let mut cfg = AcpProfileCfg::default();
                if name == "goose" {
                    cfg.auth_matchers.push(AcpAuthMatcher {
                        code: -32603,
                        contains: Some("GOOSE_PROVIDER".into()),
                    });
                }
                let mut drv = AcpDriver::new(cfg);
                let mut out = Vec::new();
                drv.on_start(
                    &StartContext {
                        cwd: PathBuf::from("/tmp/repo"),
                        now_ms: 1000,
                        ..StartContext::default()
                    },
                    &mut out,
                );
                assert_eq!(drv.protocol_state().negotiated_version(), None);

                let init_resp = &fx["init_response"];
                out.clear();
                feed_json_line(&mut drv, init_resp, &mut out);
                let negotiated = drv.protocol_state().negotiated_version();
                assert!(
                    matches!(negotiated, Some(1) | Some(2)),
                    "agent {name} failed to negotiate ACP version"
                );

                // Replay any recorded `session/new` response through the driver.
                if let Some(session_new) = fx.get("session_new_response") {
                    out.clear();
                    feed_json_line(&mut drv, session_new, &mut out);
                    let has_err = session_new.get("error").is_some();
                    if has_err {
                        if name == "goose" {
                            assert!(
                                out.iter().any(|a| matches!(
                                    a,
                                    DriverAction::EmitFeed {
                                        event: CanonicalEvent::AuthRequired { .. },
                                        ..
                                    }
                                )),
                                "goose auth fixture must emit AuthRequired"
                            );
                        } else {
                            let got_notice_or_auth = out.iter().any(|a| {
                                matches!(
                                    a,
                                    DriverAction::EmitFeed {
                                        event: CanonicalEvent::AuthRequired { .. }
                                            | CanonicalEvent::Notice { .. },
                                        ..
                                    }
                                )
                            });
                            assert!(
                                got_notice_or_auth,
                                "agent {name} error response produced no AuthRequired/Notice"
                            );
                        }
                    } else {
                        let got_init = out.iter().any(|a| {
                            matches!(
                                a,
                                DriverAction::EmitFeed {
                                    event: CanonicalEvent::Init { .. },
                                    ..
                                }
                            )
                        });
                        assert!(got_init, "agent {name} session/new produced no Init event");
                    }
                }
            }
            "codex_app_server" => {
                assert_eq!(name, "codex");
                assert_eq!(fx["has_jsonrpc_field"].as_bool(), Some(false));
                assert!(fx["init_response"].get("jsonrpc").is_none());
                assert!(fx["init_response"]["result"].is_object());

                let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
                let mut out = Vec::new();
                drv.on_start(
                    &StartContext {
                        cwd: PathBuf::from("/tmp/repo"),
                        now_ms: 1000,
                        ..StartContext::default()
                    },
                    &mut out,
                );
                let mut line = serde_json::to_vec(&fx["init_response"]).expect("serialize init");
                line.push(b'\n');
                out.clear();
                drv.on_stdout(&line, &mut out);
                let has_initialized = out.iter().any(|a| {
                    matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["method"] == "initialized" && v.get("jsonrpc").is_none()))
                });
                assert!(
                    has_initialized,
                    "codex driver must send initialized without jsonrpc"
                );
                let has_thread_start = out.iter().any(|a| {
                    matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["method"] == "thread/start" && v.get("jsonrpc").is_none()))
                });
                assert!(
                    has_thread_start,
                    "codex driver must send thread/start after initialized"
                );

                // Replay recorded notification from fixture (`remoteControl/status/changed`).
                if let Some(notes) = fx["account_read_response"]["notes"].as_array() {
                    for note in notes {
                        let mut nline = serde_json::to_vec(note).expect("serialize note");
                        nline.push(b'\n');
                        out.clear();
                        drv.on_stdout(&nline, &mut out);
                        assert!(out.iter().any(|a| matches!(
                            a,
                            DriverAction::EmitFeed {
                                event: CanonicalEvent::Ext { namespace, kind, .. },
                                ..
                            } if namespace == "codex" && kind == "remoteControl/status/changed"
                        )));
                    }
                }
                non_acp_seen.push(name);
            }
            "pi_rpc" => {
                assert_eq!(name, "pi");
                assert_eq!(
                    fx["get_state_response"]["response"]["command"].as_str(),
                    Some("get_state")
                );
                assert_eq!(
                    fx["get_state_response"]["response"]["success"].as_bool(),
                    Some(true)
                );

                let mut drv = PiRpcDriver::new(AcpProfileCfg::default());
                let mut out = Vec::new();
                drv.on_start(
                    &StartContext {
                        cwd: PathBuf::from("/tmp/repo"),
                        now_ms: 1000,
                        ..StartContext::default()
                    },
                    &mut out,
                );
                let get_state_id = out
                    .iter()
                    .find_map(|a| match a {
                        DriverAction::WriteStdin { bytes, .. } => {
                            let v: Value = serde_json::from_slice(bytes).ok()?;
                            (v["type"] == "get_state").then(|| v["id"].clone())
                        }
                        _ => None,
                    })
                    .expect("pi driver must emit get_state");
                let mut state_resp = fx["get_state_response"]["response"].clone();
                state_resp["id"] = get_state_id;
                out.clear();
                let mut line = serde_json::to_vec(&state_resp).expect("serialize get_state");
                line.push(b'\n');
                drv.on_stdout(&line, &mut out);
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::SessionId(sid) if sid == "sess-fixture-pi-001"
                )));
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::Init { agent_name, capabilities, .. },
                        ..
                    } if agent_name == "pi" && !capabilities.has_approval_gate
                )));
                let models_id = out
                    .iter()
                    .find_map(|a| match a {
                        DriverAction::WriteStdin { bytes, .. } => {
                            let v: Value = serde_json::from_slice(bytes).ok()?;
                            (v["type"] == "get_available_models").then(|| v["id"].clone())
                        }
                        _ => None,
                    })
                    .expect("pi driver must request get_available_models");
                let commands_id = out
                    .iter()
                    .find_map(|a| match a {
                        DriverAction::WriteStdin { bytes, .. } => {
                            let v: Value = serde_json::from_slice(bytes).ok()?;
                            (v["type"] == "get_commands").then(|| v["id"].clone())
                        }
                        _ => None,
                    })
                    .expect("pi driver must request get_commands");
                let mut models_resp = fx["get_available_models_response"]["response"].clone();
                models_resp["id"] = models_id;
                let mut cmds_resp = fx["get_commands_response"]["response"].clone();
                cmds_resp["id"] = commands_id;
                out.clear();
                for resp in [models_resp, cmds_resp] {
                    let mut b = serde_json::to_vec(&resp).expect("serialize pi probe response");
                    b.push(b'\n');
                    drv.on_stdout(&b, &mut out);
                }
                assert!(out.iter().any(|a| matches!(
                    a,
                    DriverAction::EmitFeed {
                        event: CanonicalEvent::CommandsUpdate { commands },
                        ..
                    } if commands.iter().any(|c| c.name == "llama")
                        && commands.iter().any(|c| c.name == "mcp")
                )));
                non_acp_seen.push(name);
            }
            other => panic!("unexpected transport {other} in fixture {name}"),
        }
    }

    assert_eq!(acp_count, 11);
    non_acp_seen.sort_unstable();
    assert_eq!(non_acp_seen, vec!["codex", "pi"]);
}

#[test]
fn canonical_envelope_manual_serde_and_unknown_skip() {
    // Out-of-order fields (`data` before `event`) with `scope_id` and `ts_ms`.
    let raw = r#"{"data":{"text":"hi","message_id":"m1"},"event":"text_delta","scope_id":"sub-1","ts_ms":1735480000000,"proto":"acp","v":1}"#;
    let env: CanonicalEnvelope = serde_json::from_str(raw).expect("decode out-of-order");
    assert_eq!(env.v, 1);
    assert_eq!(env.proto, "acp");
    assert_eq!(env.ts_ms, 1735480000000);
    assert_eq!(env.scope_id.as_deref(), Some("sub-1"));
    assert!(matches!(
        env.event,
        CanonicalEvent::TextDelta { ref text, .. } if text == "hi"
    ));

    // Lossless Ext preserves raw JSON payload without Value tree conversion.
    let ext = CanonicalEnvelope::acp(
        42,
        None,
        CanonicalEvent::Ext {
            namespace: "qwen".into(),
            kind: "a2ui".into(),
            payload: RawValue::from_string(r#"{"x":[1,2,3]}"#.into()).expect("raw json"),
        },
    );
    let encoded = serde_json::to_string(&ext).expect("encode ext");
    let decoded: CanonicalEnvelope = serde_json::from_str(&encoded).expect("decode ext");
    assert_eq!(decoded.scope_id, None);
    assert!(!encoded.contains("scope_id"));
    match decoded.event {
        CanonicalEvent::Ext {
            namespace,
            kind,
            payload,
        } => {
            assert_eq!(namespace, "qwen");
            assert_eq!(kind, "a2ui");
            assert_eq!(payload.get(), r#"{"x":[1,2,3]}"#);
        }
        other => panic!("expected Ext, got {other:?}"),
    }

    // Unknown event tags skip arbitrary nested data into Unknown.
    let unk = r#"{"v":1,"proto":"acp","ts_ms":99,"data":{"deep":{"arr":[1,2,3]}},"event":"future_v99_event"}"#;
    let unk_env: CanonicalEnvelope = serde_json::from_str(unk).expect("decode unknown");
    assert!(matches!(unk_env.event, CanonicalEvent::Unknown));
}

#[test]
fn line_splitter_delta_coalescer_and_blob_spill_policy() {
    let mut splitter = LineSplitter::new(128 * 1024);
    let mut split_out = Vec::new();
    let utf8_line = "ok\u{2028}\u{2029}—done\n";
    let bytes = utf8_line.as_bytes();
    splitter.push(&bytes[..bytes.len() - 3], &mut split_out);
    assert!(split_out.is_empty());
    splitter.push(&bytes[bytes.len() - 3..], &mut split_out);
    assert_eq!(
        split_out,
        vec![SplitEvent::Line("ok\u{2028}\u{2029}—done".into())]
    );

    split_out.clear();
    splitter.push(&vec![b'z'; 128 * 1024 + 5], &mut split_out);
    assert!(splitter.is_discarding());
    assert_eq!(split_out, vec![SplitEvent::Error(DriverError::LineTooLong)]);
    split_out.clear();
    splitter.push(b"tail\nafter\n", &mut split_out);
    assert!(!splitter.is_discarding());
    assert_eq!(split_out, vec![SplitEvent::Line("after".into())]);
    split_out.clear();
    splitter.push(&vec![b'w'; 80 * 1024], &mut split_out);
    splitter.push(b"\n", &mut split_out);
    assert!(splitter.capacity() <= LINE_SHRINK_TARGET);

    let mut coalescer = DeltaCoalescer::default();
    let mut events = Vec::new();
    coalescer.push(
        Some("s1".into()),
        CanonicalEvent::TextDelta {
            text: "a".into(),
            message_id: Some("m".into()),
        },
        &mut events,
    );
    coalescer.push(
        Some("s1".into()),
        CanonicalEvent::TextDelta {
            text: "b".into(),
            message_id: Some("m".into()),
        },
        &mut events,
    );
    coalescer.push(
        Some("s2".into()),
        CanonicalEvent::TextDelta {
            text: "c".into(),
            message_id: Some("m".into()),
        },
        &mut events,
    );
    coalescer.flush(&mut events);
    assert_eq!(events.len(), 2);

    let spill = BlobSpillPolicy::default();
    assert!(!spill.should_spill(256 * 1024));
    assert!(spill.should_spill(256 * 1024 + 1));
    let preview = spill.make_preview(&"é".repeat(5000));
    assert!(preview.len() <= spill.preview_bytes);
}

#[test]
fn load_reconciler_turn_replace_and_feed_reset() {
    let fp0 = TurnFingerprinter::fingerprint(0, "assistant", "hello world", &["t1"]);
    let fp1 = TurnFingerprinter::fingerprint(1, "assistant", "second turn", &["t2"]);
    let fp_alt = TurnFingerprinter::fingerprint(0, "assistant", "different", &[]);

    let partial = LoadReconciler::new(
        TurnRecoveryState {
            base_turn_idx: 0,
            turn_fingerprints: vec![fp0],
            in_progress_turn: true,
        },
        3,
    );
    let plan = partial.reconcile(&[fp0, fp1]);
    let ev = LoadReconciler::boundary_event(&plan);
    assert!(matches!(
        ev,
        Some(CanonicalEvent::TurnReplace { turn_idx: 1 })
    ));

    let diverged = LoadReconciler::new(
        TurnRecoveryState {
            base_turn_idx: 0,
            turn_fingerprints: vec![fp0],
            in_progress_turn: false,
        },
        7,
    );
    let plan2 = diverged.reconcile(&[fp_alt]);
    let ev2 = LoadReconciler::boundary_event(&plan2);
    assert!(matches!(
        ev2,
        Some(CanonicalEvent::FeedReset { epoch: 8, .. })
    ));
}

#[test]
fn acp_driver_v2_goose_auth_vibe_tick_auggie_numeric_and_races() {
    // V2 negotiation + ExtCommand round-trip + slow Vibe handshake tick + cancel/permission race.
    let mut cfg = AcpProfileCfg {
        handshake_timeout_ms: 5_000,
        ..AcpProfileCfg::default()
    };
    cfg.auth_matchers.push(AcpAuthMatcher {
        code: -32603,
        contains: Some("GOOSE_PROVIDER".into()),
    });
    let mut drv = AcpDriver::new(cfg);
    let mut out = Vec::new();
    drv.on_start(
        &StartContext {
            cwd: PathBuf::from("/tmp/ws"),
            now_ms: 0,
            ..StartContext::default()
        },
        &mut out,
    );
    // Slow 4.5s Vibe handshake must NOT time out before 5s.
    out.clear();
    drv.on_tick(4_500, &mut out);
    assert!(out.is_empty(), "handshake must not time out at 4.5s");

    // Negotiate protocolVersion = 2.
    feed_json_line(
        &mut drv,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "protocolVersion": 2, "agentInfo": { "name": "vibe", "version": "3.2.9" } }
        }),
        &mut out,
    );
    assert_eq!(drv.protocol_state().negotiated_version(), Some(2));
    feed_json_line(
        &mut drv,
        &json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "s-v2" } }),
        &mut out,
    );

    // ExtCommand wire round-trip (`AcpDriver` does not route vendor commands until Wave 4).
    let ext_cmd = SessionControl::ExtCommand {
        namespace: "auggie".into(),
        kind: "enhancePrompt".into(),
        payload: RawValue::from_string(r#"{"prompt":"hi"}"#.into()).expect("raw json"),
    };
    let ext_json = serde_json::to_string(&ext_cmd).expect("encode ExtCommand");
    let ext_decoded: SessionControl = serde_json::from_str(&ext_json).expect("decode ExtCommand");
    assert_eq!(ext_decoded, ext_cmd);
    assert_eq!(ext_decoded.to_legacy_claude(), Value::Null);
    out.clear();
    drv.on_command(
        DriverCommand::Control {
            control: ext_decoded,
        },
        &mut out,
    );

    // Permission request + cancel race keeps state clean.
    out.clear();
    feed_json_line(
        &mut drv,
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "tc1", "kind": "execute", "title": "Run", "rawInput": { "command": "ls" } },
                "options": [
                    { "optionId": "0", "kind": "allow_once", "name": "Allow once" },
                    { "optionId": "1", "kind": "reject_once", "name": "Reject once" }
                ]
            }
        }),
        &mut out,
    );
    drv.on_command(DriverCommand::Cancel, &mut out);
    drv.on_command(
        DriverCommand::Permission {
            request_id: "99".into(),
            decision: PermissionDecision::SelectOption {
                option_id: "0".into(),
            },
        },
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::PermissionResolved { request_id, outcome },
            ..
        } if request_id == "99" && outcome == "cancelled"
    )));

    // Auggie numeric optionId matched strictly by kind.
    let auggie_opts = vec![
        PermissionOption {
            option_id: "0".into(),
            name: "Allow".into(),
            kind: "allow_once".into(),
            scope: PermissionScope::Once,
        },
        PermissionOption {
            option_id: "1".into(),
            name: "Deny".into(),
            kind: "reject_once".into(),
            scope: PermissionScope::Once,
        },
    ];
    assert_eq!(
        select_permission_option(&auggie_opts, true).map(|o| o.option_id.as_str()),
        Some("0")
    );
    assert_eq!(
        select_permission_option(&auggie_opts, false).map(|o| o.option_id.as_str()),
        Some("1")
    );

    // BlobPersisted reply unblocks spilled tool update without panic.
    let mut out2 = Vec::new();
    let big = "x".repeat(300 * 1024);
    feed_json_line(
        &mut drv,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-big",
                    "status": "completed",
                    "content": [{ "type": "content", "content": { "type": "text", "text": big } }]
                }
            }
        }),
        &mut out2,
    );
    let id = out2
        .iter()
        .find_map(|a| match a {
            DriverAction::SpillBlob { spill_id, .. } => Some(*spill_id),
            _ => None,
        })
        .expect("expected SpillBlob action for > 256 KiB output");
    out2.clear();
    drv.on_host_reply(
        HostReply::BlobPersisted {
            spill_id: id,
            blob: BlobRef {
                sha256: "b".repeat(64),
                mime: "text/plain".into(),
                bytes: (300 * 1024) as u64,
                preview: "x".into(),
            },
        },
        &mut out2,
    );
    assert!(out2.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::ToolUpdate {
                output_blob: Some(_),
                ..
            },
            ..
        }
    )));

    // Goose `-32603` auth error fixture emits AuthRequired.
    let goose = load_fixture("goose");
    let mut gcfg = AcpProfileCfg::default();
    gcfg.auth_matchers.push(AcpAuthMatcher {
        code: -32603,
        contains: Some("GOOSE_PROVIDER".into()),
    });
    let mut gdrv = AcpDriver::new(gcfg);
    let mut gout = Vec::new();
    gdrv.on_start(&StartContext::default(), &mut gout);
    feed_json_line(&mut gdrv, &goose["init_response"], &mut gout);
    gout.clear();
    feed_json_line(&mut gdrv, &goose["session_new_response"], &mut gout);
    assert!(gout.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::AuthRequired { .. },
            ..
        }
    )));
}

#[test]
fn ai_control_plane_primitives_conform_together() {
    // PricingCatalog + TokenUsage + UsageScope.
    let uncached = normalize_inclusive_input_tokens(1_000_000, 600_000, 100_000);
    assert_eq!(uncached, 300_000);
    let mut usage = TokenUsage {
        uncached_input_tokens: uncached,
        cache_read_tokens: 600_000,
        cache_write_tokens: 100_000,
        output_tokens: 100_000,
        scope: UsageScope::TurnDelta,
        ..TokenUsage::default()
    };
    assert!((usage.cache_hit_ratio().unwrap_or(0.0) - 0.6).abs() < 1e-9);
    PricingCatalog::default().apply_estimate("gpt-5-codex", &mut usage);
    assert!(usage.cost_estimated);
    let mut agg = UsageAggregator::new();
    agg.record(&usage);
    agg.record(&usage);
    assert_eq!(agg.total().output_tokens, 200_000);

    // PermissionPolicy.
    let opts = vec![
        PermissionOption {
            option_id: "always".into(),
            name: "Always".into(),
            kind: "allow_always".into(),
            scope: PermissionScope::WorkspacePersistent,
        },
        PermissionOption {
            option_id: "once".into(),
            name: "Once".into(),
            kind: "allow_once".into(),
            scope: PermissionScope::Once,
        },
    ];
    let ctx = PolicyContext {
        cwd: PathBuf::from("/repo"),
        allowed_paths: Vec::new(),
        unattended: true,
        max_auto_scope: PermissionScope::WorkspacePersistent,
        bypass: false,
    };
    assert_eq!(
        PermissionPolicy::evaluate(
            "execute",
            "Status",
            &json!({ "command": "git status" }),
            &opts,
            &ctx
        ),
        PolicyVerdict::AutoAllow {
            option_id: "once".into()
        }
    );
    assert_eq!(
        PermissionPolicy::evaluate("execute", "Run", &json!({}), &opts, &ctx),
        PolicyVerdict::AskHuman
    );
    assert!(matches!(
        PermissionPolicy::evaluate(
            "execute",
            "Force",
            &json!({ "command": "git push --force" }),
            &opts,
            &ctx
        ),
        PolicyVerdict::AutoDeny { .. }
    ));

    // LoopDetector + TurnErrorKind.
    let mut detector = LoopDetector::new();
    assert_eq!(
        detector.record_tool_outcome("execute", "cargo test", true, "err", false),
        LoopVerdict::Continue
    );
    assert_eq!(
        detector.record_tool_outcome("execute", "cargo test", true, "err", false),
        LoopVerdict::Continue
    );
    assert!(matches!(
        detector.record_tool_outcome("execute", "cargo test", true, "err", false),
        LoopVerdict::SoftNotice { .. }
    ));
    assert_eq!(
        classify_turn_error(Some(-32603), "GOOSE_PROVIDER missing", None),
        TurnErrorKind::Auth
    );

    // PortableHandoff strips ThoughtDelta and enforces max_bytes.
    let events = vec![
        CanonicalEnvelope::acp(
            1,
            None,
            CanonicalEvent::ThoughtDelta {
                text: "PRIVATE_CHAIN_OF_THOUGHT".into(),
                message_id: None,
            },
        ),
        CanonicalEnvelope::acp(
            2,
            None,
            CanonicalEvent::TextDelta {
                text: "Done fixing bug.".into(),
                message_id: Some("m1".into()),
            },
        ),
    ];
    let handoff = build_handoff(
        &events,
        &HandoffOpts {
            goal: "Fix bug".into(),
            max_bytes: 128,
            ..HandoffOpts::default()
        },
    );
    let rendered = handoff.render();
    assert!(!rendered.contains("PRIVATE_CHAIN_OF_THOUGHT"));
    assert!(rendered.len() <= 128);
}

#[test]
fn codex_app_server_driver_full_conformance() {
    let mut drv = CodexAppServerDriver::new(AcpProfileCfg::default());
    let mut out = Vec::new();
    drv.on_start(
        &StartContext {
            cwd: PathBuf::from("/tmp/repo"),
            fork_from: Some("thr-base".into()),
            fork_at: Some("turn-3".into()),
            now_ms: 0,
            ..StartContext::default()
        },
        &mut out,
    );
    let feed = |d: &mut CodexAppServerDriver, v: Value, o: &mut Vec<DriverAction>| {
        let mut b = serde_json::to_vec(&v).expect("encode json");
        b.push(b'\n');
        d.on_stdout(&b, o);
    };
    feed(
        &mut drv,
        json!({ "id": 1, "result": { "userAgent": "codex/0.180.0 (linux)" } }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::WriteStdin { bytes, .. }
            if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                v["method"] == "thread/fork"
                    && v["params"]["threadId"] == "thr-base"
                    && v["params"]["lastTurnId"] == "turn-3"
                    && v.get("jsonrpc").is_none()
            })
    )));
    out.clear();
    feed(
        &mut drv,
        json!({ "id": 2, "result": { "thread": { "id": "thr-forked", "model": "gpt-5-codex" } } }),
        &mut out,
    );
    assert_eq!(drv.thread_id(), Some("thr-forked"));

    // Start a turn, confirm tagged sandboxPolicy object, confirm turn/started, steer with expectedTurnId.
    out.clear();
    drv.on_command(
        DriverCommand::Prompt {
            text: "implement feature".into(),
            images: vec![],
        },
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::WriteStdin { bytes, .. }
            if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                v["method"] == "turn/start"
                    && v["params"]["sandboxPolicy"] == json!({ "type": "workspaceWrite" })
                    && v["params"]["input"][0]["type"] == "text"
            })
    )));
    feed(
        &mut drv,
        json!({ "method": "turn/started", "params": { "threadId": "thr-forked", "turn": { "id": "t-10" } } }),
        &mut out,
    );
    out.clear();
    drv.on_command(
        DriverCommand::Control {
            control: SessionControl::Steer {
                text: "keep it compact".into(),
            },
        },
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::WriteStdin { bytes, .. }
            if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                v["method"] == "turn/steer" && v["params"]["expectedTurnId"] == "t-10"
            })
    )));

    // Stream delta, diff, patchUpdated (changes[{path,diff,kind}]), plan, compaction,
    // usage subtraction (incl. cacheWriteInputTokens) + PricingCatalog + UsageAggregator.
    out.clear();
    for note in [
        json!({ "method": "item/agentMessage/delta", "params": { "itemId": "m1", "delta": "Working." } }),
        json!({ "method": "turn/diff/updated", "params": { "turnId": "t-10", "diff": "+fn ok() {}" } }),
        json!({
            "method": "item/fileChange/patchUpdated",
            "params": {
                "itemId": "fc-1",
                "changes": [{ "path": "src/lib.rs", "diff": "+pub fn x() {}", "kind": "update" }]
            }
        }),
        json!({ "method": "turn/plan/updated", "params": { "plan": [{ "step": "Code", "status": "completed" }] } }),
        json!({ "method": "thread/compacted", "params": { "beforeTokens": 5000, "afterTokens": 1200 } }),
        json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": { "inputTokens": 2000, "cachedInputTokens": 1200, "cacheWriteInputTokens": 300, "outputTokens": 100 },
                    "modelContextWindow": 128000
                }
            }
        }),
    ] {
        feed(&mut drv, note, &mut out);
    }
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::ToolUpdate { id, patch: Some(p), .. },
            ..
        } if id == "fc-1" && p == "+pub fn x() {}"
    )));
    let mut agg = UsageAggregator::new();
    let catalog = PricingCatalog::default();
    for a in &out {
        if let DriverAction::EmitFeed {
            event: CanonicalEvent::Usage(u),
            ..
        } = a
        {
            let mut copy = u.clone();
            assert_eq!(copy.uncached_input_tokens, 500);
            assert_eq!(copy.cache_write_tokens, 300);
            catalog.apply_estimate("gpt-5-codex", &mut copy);
            assert!(copy.cost_estimated);
            agg.record(&copy);
        }
    }
    assert_eq!(agg.total().uncached_input_tokens, 500);
    assert_eq!(agg.total().cache_read_tokens, 1200);
    assert_eq!(agg.total().cache_write_tokens, 300);

    // Approval + requestUserInput + serverRequest/resolved + turn end cancels leftover request.
    out.clear();
    feed(
        &mut drv,
        json!({ "id": 50, "method": "item/commandExecution/requestApproval", "params": { "itemId": "c1", "command": ["ls"] } }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "id": 51, "method": "item/tool/requestUserInput", "params": { "questions": [{ "id": "q1", "question": "Name?" }] } }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "method": "serverRequest/resolved", "params": { "requestId": 50, "outcome": "accept" } }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::PermissionResolved { request_id, outcome },
            ..
        } if request_id == "50" && outcome == "accept"
    )));
    out.clear();
    feed(
        &mut drv,
        json!({ "method": "turn/completed", "params": { "turn": { "status": "completed" } } }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::WriteStdin { bytes, .. }
            if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["id"] == 51 && v["result"]["answers"] == json!({}))
    )));
}

#[test]
fn generic_acp_profiles_and_fixtures_conform() {
    use protoagent_core::profiles::Profile;

    let run_fixture = |name: &str| {
        let prof = Profile::builtin(name).expect("builtin profile");
        let cfg = prof.acp.expect("acp cfg");
        let fx = load_fixture(name);
        let mut drv = AcpDriver::new(cfg);
        let mut out = Vec::new();
        drv.on_start(
            &StartContext {
                cwd: PathBuf::from("/tmp/repo"),
                now_ms: 0,
                ..StartContext::default()
            },
            &mut out,
        );
        (drv, fx)
    };

    // 1. Cline: absent sessionCapabilities/mcpCapabilities, -32000 emits AuthRequired with
    // init auth_methods, and Authenticate retries session/new.
    {
        let (mut drv, fx) = run_fixture("cline");
        let mut out = Vec::new();
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired {
                    auth_methods,
                    terminal_cmd,
                    ..
                },
                ..
            } if auth_methods.len() == 3
                && auth_methods[0].id == "cline"
                && terminal_cmd.as_deref() == Some("cline auth")
        )));
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Authenticate {
                    method_id: "cline".into(),
                },
            },
            &mut out,
        );
        let auth_id = out
            .iter()
            .find_map(|a| match a {
                DriverAction::WriteStdin { bytes, .. } => {
                    let v: Value = serde_json::from_slice(bytes).ok()?;
                    (v["method"] == "authenticate").then(|| v["id"].as_u64())?
                }
                _ => None,
            })
            .expect("authenticate RPC");
        out.clear();
        feed_json_line(
            &mut drv,
            &json!({ "jsonrpc": "2.0", "id": auth_id, "result": {} }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes)
                    .is_ok_and(|v| v["method"] == "session/new")
        )));
    }

    // 2. Vibe: 15s handshake timeout tolerates 14s cold start, full session caps, `thinking` effort.
    {
        let (mut drv, fx) = run_fixture("vibe");
        let mut out = Vec::new();
        drv.on_tick(14_000, &mut out);
        assert!(out.is_empty(), "vibe must not time out at 14s");
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired {
                    auth_methods,
                    terminal_cmd,
                    ..
                },
                ..
            } if auth_methods.iter().any(|m| m.id == "browser-auth")
                && terminal_cmd.as_deref() == Some("vibe")
        )));
        // After ready, caps expose fork/resume/list and `thinking` config option maps SetEffort.
        out.clear();
        feed_json_line(
            &mut drv,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": { "sessionId": "v1", "configOptions": [] }
            }),
            &mut out,
        );
        // Re-run with fresh session/new returning `thinking`.
        let (mut drv2, fx2) = run_fixture("vibe");
        let mut out2 = Vec::new();
        feed_json_line(&mut drv2, &fx2["init_response"], &mut out2);
        out2.clear();
        feed_json_line(
            &mut drv2,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": {
                    "sessionId": "v-ok",
                    "configOptions": [{ "id": "thinking", "category": "thinking", "currentValue": "low", "options": [] }]
                }
            }),
            &mut out2,
        );
        assert!(out2.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init { capabilities, .. },
                ..
            } if capabilities.can_fork
                && capabilities.can_resume
                && capabilities.can_list
                && capabilities.mcp_http
                && !capabilities.mcp_sse
        )));
        out2.clear();
        drv2.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "high".into(),
                },
            },
            &mut out2,
        );
        assert!(out2.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                    v["method"] == "session/set_config_option"
                        && v["params"]["configId"] == "thinking"
                        && v["params"]["value"] == "high"
                })
        )));
    }

    // 3. Goose: -32603 with GOOSE_PROVIDER in `data` surfaces AuthRequired + goose configure hint.
    {
        let (mut drv, fx) = run_fixture("goose");
        let mut out = Vec::new();
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired {
                    message,
                    auth_methods,
                    terminal_cmd,
                },
                ..
            } if message.contains("GOOSE_PROVIDER")
                && auth_methods.iter().any(|m| m.id == "goose-provider")
                && terminal_cmd.as_deref() == Some("goose configure")
        )));
    }

    // 4. Copilot: URI mode labels normalized, notifications replayed, `_meta.steering` enables
    // `_session/steering` RPC with `{sessionId, prompt: [{type:"text", text}]}`.
    {
        let (mut drv, fx) = run_fixture("copilot");
        let mut out = Vec::new();
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Init {
                    capabilities,
                    config_options,
                    ..
                },
                ..
            } if capabilities.can_steer
                && config_options.iter().any(|o| {
                    o.id == "mode"
                        && o.choices.iter().any(|c| {
                            c.label == "Agent"
                                && c.value == "https://agentclientprotocol.com/protocol/session-modes#agent"
                        })
                })
        )));
        for note in fx["session_new_notifications"].as_array().expect("notes") {
            out.clear();
            feed_json_line(&mut drv, note, &mut out);
            assert!(
                !out.is_empty(),
                "copilot notification produced no event: {note}"
            );
        }
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::ConfigUpdate { .. },
                ..
            }
        )));
        out.clear();
        drv.on_command(
            DriverCommand::Control {
                control: SessionControl::Steer {
                    text: "stop early".into(),
                },
            },
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                    v["id"].is_u64()
                        && v["method"] == "_session/steering"
                        && v["params"]["prompt"] == json!([{ "type": "text", "text": "stop early" }])
                })
        )));
    }

    // 5. Auggie: sparse promptCapabilities (`image: true`, no `audio`), `notice`, numeric optionIds.
    {
        let (mut drv, fx) = run_fixture("auggie");
        let mut out = Vec::new();
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired {
                    auth_methods,
                    terminal_cmd,
                    ..
                },
                ..
            } if auth_methods.iter().any(|m| m.id == "auggie-browser-login")
                && terminal_cmd.as_deref() == Some("auggie auth login")
        )));
        out.clear();
        feed_json_line(
            &mut drv,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": { "sessionUpdate": "notice", "severity": "warning", "title": "Heads up" }
                }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Notice { severity, message },
                ..
            } if severity == "warning" && message == "Heads up"
        )));
        let opts = vec![
            PermissionOption {
                option_id: "0".into(),
                name: "Allow once".into(),
                kind: "allow_once".into(),
                scope: PermissionScope::Once,
            },
            PermissionOption {
                option_id: "1".into(),
                name: "Reject once".into(),
                kind: "reject_once".into(),
                scope: PermissionScope::Once,
            },
        ];
        assert_eq!(
            select_permission_option(&opts, true).map(|o| o.option_id.as_str()),
            Some("0")
        );
    }

    // 6. Qwen: terminal authMethod on -32000, `reasoning_effort` SetEffort, `a2ui` Ext event.
    {
        let (mut drv, fx) = run_fixture("qwen");
        let mut out = Vec::new();
        feed_json_line(&mut drv, &fx["init_response"], &mut out);
        out.clear();
        feed_json_line(&mut drv, &fx["session_new_response"], &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::AuthRequired {
                    auth_methods,
                    terminal_cmd,
                    ..
                },
                ..
            } if auth_methods.iter().any(|m| m.id == "openai" && m.kind.as_deref() == Some("terminal"))
                && terminal_cmd.as_deref() == Some("qwen --auth-type=openai")
        )));
        out.clear();
        feed_json_line(
            &mut drv,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "config_option_update",
                        "configOptions": [{ "id": "reasoning_effort", "category": "reasoning_effort", "currentValue": "low", "options": [] }]
                    }
                }
            }),
            &mut out,
        );
        feed_json_line(
            &mut drv,
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": { "sessionUpdate": "a2ui", "component": "card" }
                }
            }),
            &mut out,
        );
        assert!(out.iter().any(|a| matches!(
            a,
            DriverAction::EmitFeed {
                event: CanonicalEvent::Ext { namespace, kind, .. },
                ..
            } if namespace == "qwen" && kind == "a2ui"
        )));
        let (mut drv2, fx2) = run_fixture("qwen");
        let mut out2 = Vec::new();
        feed_json_line(&mut drv2, &fx2["init_response"], &mut out2);
        feed_json_line(
            &mut drv2,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": {
                    "sessionId": "q-ok",
                    "configOptions": [{ "id": "reasoning_effort", "category": "reasoning_effort", "currentValue": "low", "options": [] }]
                }
            }),
            &mut out2,
        );
        out2.clear();
        drv2.on_command(
            DriverCommand::Control {
                control: SessionControl::SetEffort {
                    effort: "max".into(),
                },
            },
            &mut out2,
        );
        assert!(out2.iter().any(|a| matches!(
            a,
            DriverAction::WriteStdin { bytes, .. }
                if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
                    v["method"] == "session/set_config_option"
                        && v["params"]["configId"] == "reasoning_effort"
                        && v["params"]["value"] == "max"
                })
        )));
    }
}

#[test]
fn pi_rpc_driver_full_conformance() {
    let mut drv = PiRpcDriver::new(AcpProfileCfg::default());
    let mut out = Vec::new();
    let feed = |d: &mut PiRpcDriver, v: Value, o: &mut Vec<DriverAction>| {
        let mut b = serde_json::to_vec(&v).expect("encode json");
        b.push(b'\n');
        d.on_stdout(&b, o);
    };
    drv.on_start(
        &StartContext {
            cwd: PathBuf::from("/tmp/repo"),
            now_ms: 0,
            ..StartContext::default()
        },
        &mut out,
    );
    let gs_id = out
        .iter()
        .find_map(|a| match a {
            DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice::<Value>(bytes)
                .ok()?
                .get("id")?
                .as_str()
                .map(str::to_string),
            _ => None,
        })
        .expect("get_state id");
    out.clear();
    feed(
        &mut drv,
        json!({
            "id": gs_id,
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": { "sessionId": "pi-conf-1", "thinkingLevel": "off" }
        }),
        &mut out,
    );

    // Prompt + strict LF U+2028/U+2029 delta + agent_end ignored until agent_settled.
    out.clear();
    drv.on_command(
        DriverCommand::Prompt {
            text: "check".into(),
            images: vec![],
        },
        &mut out,
    );
    let pid = out
        .iter()
        .find_map(|a| match a {
            DriverAction::WriteStdin { bytes, .. } => {
                let v: Value = serde_json::from_slice(bytes).ok()?;
                (v["type"] == "prompt")
                    .then(|| v["id"].as_str().map(str::to_string))
                    .flatten()
            }
            _ => None,
        })
        .expect("prompt id");
    out.clear();
    feed(
        &mut drv,
        json!({ "id": pid, "type": "response", "command": "prompt", "success": true, "data": { "disposition": "started" } }),
        &mut out,
    );
    feed(&mut drv, json!({ "type": "agent_start" }), &mut out);
    drv.on_stdout(
        "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"x\u{2028}y\u{2029}z\"}}\n".as_bytes(),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "type": "agent_end", "willRetry": false }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(
        a,
        DriverAction::EmitFeed {
            event: CanonicalEvent::TextDelta { text, .. },
            ..
        } if text == "x\u{2028}y\u{2029}z"
    )));
    assert!(!out.iter().any(|a| matches!(
        a,
        DriverAction::Turn(protoagent_core::driver::TurnSignal::Ended { .. })
    )));

    // extension_ui_request: confirm, select, input, notify.
    feed(
        &mut drv,
        json!({ "type": "extension_ui_request", "id": "c1", "method": "confirm", "title": "Proceed" }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "type": "extension_ui_request", "id": "s1", "method": "select", "title": "Pick", "options": ["a", "b"] }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "type": "extension_ui_request", "id": "i1", "method": "input", "title": "Name" }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "type": "extension_ui_request", "method": "notify", "message": "info msg" }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(a, DriverAction::EmitFeed { event: CanonicalEvent::PermissionRequest { request_id, .. }, .. } if request_id == "c1")));
    assert!(out.iter().any(|a| matches!(a, DriverAction::EmitFeed { event: CanonicalEvent::ElicitationRequest { request_id, .. }, .. } if request_id == "s1")));
    assert!(out.iter().any(|a| matches!(a, DriverAction::EmitFeed { event: CanonicalEvent::ElicitationRequest { request_id, .. }, .. } if request_id == "i1")));

    // Cancel clears pending dialogs and emits abort; unknown frame maps to Ext; agent_settled ends turn.
    out.clear();
    drv.on_command(DriverCommand::Cancel, &mut out);
    assert!(out.iter().any(|a| matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["type"] == "abort"))));
    assert!(out.iter().any(|a| matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["id"] == "c1" && v["cancelled"] == true))));
    assert!(out.iter().any(|a| matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["id"] == "s1" && v["cancelled"] == true))));
    assert!(out.iter().any(|a| matches!(a, DriverAction::WriteStdin { bytes, .. } if serde_json::from_slice::<Value>(bytes).is_ok_and(|v| v["id"] == "i1" && v["cancelled"] == true))));

    out.clear();
    feed(
        &mut drv,
        json!({ "type": "vendor_extra", "k": 1 }),
        &mut out,
    );
    feed(
        &mut drv,
        json!({ "type": "agent_settled", "aborted": true }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(a, DriverAction::EmitFeed { event: CanonicalEvent::Ext { namespace, kind, .. }, .. } if namespace == "pi" && kind == "vendor_extra")));
    assert!(out.iter().any(|a| matches!(a, DriverAction::Turn(protoagent_core::driver::TurnSignal::Ended { stop_reason }) if stop_reason == "cancelled")));

    // Prompt with disposition "handled" ends turn immediately.
    out.clear();
    drv.on_command(
        DriverCommand::Prompt {
            text: "/clear".into(),
            images: vec![],
        },
        &mut out,
    );
    let pid2 = out
        .iter()
        .find_map(|a| match a {
            DriverAction::WriteStdin { bytes, .. } => {
                let v: Value = serde_json::from_slice(bytes).ok()?;
                (v["type"] == "prompt")
                    .then(|| v["id"].as_str().map(str::to_string))
                    .flatten()
            }
            _ => None,
        })
        .expect("second prompt id");
    out.clear();
    feed(
        &mut drv,
        json!({ "id": pid2, "type": "response", "command": "prompt", "success": true, "data": { "disposition": "handled" } }),
        &mut out,
    );
    assert!(out.iter().any(|a| matches!(a, DriverAction::Turn(protoagent_core::driver::TurnSignal::Ended { stop_reason }) if stop_reason == "end_turn")));
}
