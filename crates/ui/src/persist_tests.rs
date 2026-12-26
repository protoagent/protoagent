use super::*;

#[test]
fn launch_args_by_agent() {
    let o = LaunchOpts {
        perm: Perm::AcceptEdits,
        model: "opus".into(),
        extra_args: " --add-dir  ../shared ".into(),
        ..Default::default()
    };
    assert_eq!(
        o.args("claude"),
        [
            "--permission-mode",
            "acceptEdits",
            "--model",
            "opus",
            "--add-dir",
            "../shared"
        ]
    );
    assert_eq!(
        o.args("agy"),
        [
            "--mode",
            "accept-edits",
            "--model",
            "opus",
            "--add-dir",
            "../shared"
        ]
    );
    assert_eq!(o.args("opencode"), ["--add-dir", "../shared"]);
    let ask = LaunchOpts {
        perm: Perm::Ask,
        ..Default::default()
    };
    assert!(ask.args("claude").is_empty());
}

#[test]
fn role_args_round_trip_through_the_editor() {
    for perm in [Perm::Ask, Perm::AcceptEdits, Perm::DontAsk, Perm::Bypass] {
        let o = LaunchOpts {
            perm,
            model: "opus".into(),
            effort: "high".into(),
            extra_args: "--add-dir ../shared --permission-mode plan".into(),
            ..Default::default()
        };
        assert_eq!(LaunchOpts::from_args(&o.args("claude"), "claude"), o);
        let bare = LaunchOpts {
            no_settings: true,
            ..o.clone()
        };
        assert_eq!(LaunchOpts::from_args(&bare.args("claude"), "claude"), bare);
        if perm != Perm::DontAsk {
            assert_eq!(LaunchOpts::from_args(&o.args("agy"), "agy"), o);
            assert_eq!(LaunchOpts::from_args(&o.args("codex"), "codex"), o);
        }
    }
    // codex takes effort as a config override
    let codex = LaunchOpts {
        perm: Perm::Bypass,
        effort: "high".into(),
        ..Default::default()
    };
    assert_eq!(
        codex.args("codex"),
        [
            "--dangerously-bypass-approvals-and-sandbox",
            "-c",
            "model_reasoning_effort=high"
        ]
    );
    // agy supports auto mode, sandbox, and custom --agent; claude falls back safely
    let agy_auto = LaunchOpts {
        perm: Perm::Auto,
        sandbox: true,
        custom_agent: "reviewer".into(),
        model: "gemini-4-neon".into(),
        ..Default::default()
    };
    assert_eq!(
        agy_auto.args("agy"),
        [
            "--mode",
            "auto",
            "--sandbox",
            "--agent",
            "reviewer",
            "--model",
            "gemini-4-neon"
        ]
    );
    assert_eq!(
        LaunchOpts::from_args(&agy_auto.args("agy"), "agy"),
        agy_auto
    );
    assert_eq!(
        agy_auto.args("claude"),
        [
            "--permission-mode",
            "acceptEdits",
            "--model",
            "gemini-4-neon"
        ]
    );
    // no flags: the agent asks, it does not inherit the bypass default
    assert_eq!(LaunchOpts::from_args(&[], "claude").perm, Perm::Ask);
    // another agent's flags are not claude's settings
    let args = ["--model".to_string(), "x".to_string()];
    let o = LaunchOpts::from_args(&args, "opencode");
    assert_eq!(o.args("opencode"), args);
}

#[test]
fn sanitize_for_agent_drops_foreign_and_legacy_models() {
    let mut o = LaunchOpts {
        model: "opus".into(),
        effort: "low".into(),
        ..Default::default()
    };
    o.sanitize_for_agent("agy");
    assert_eq!(o.model, "");
    assert_eq!(o.effort, "");

    o.model = "Gemini 4 Neon".into();
    o.sanitize_for_agent("agy");
    assert_eq!(o.model, "");

    o.model = "gemini-4-neon".into();
    o.effort = "low".into();
    o.sanitize_for_agent("agy");
    assert_eq!(o.model, "gemini-4-neon");
    assert_eq!(o.effort, "low");

    let no_model_agy = LaunchOpts {
        model: String::new(),
        effort: "low".into(),
        ..Default::default()
    };
    assert!(!no_model_agy.args("agy").iter().any(|a| a == "--effort"));

    let with_model_agy = LaunchOpts {
        model: "gemini-4-neon".into(),
        effort: "low".into(),
        ..Default::default()
    };
    let with_model_args = with_model_agy.args("agy");
    assert!(with_model_args
        .windows(4)
        .any(|w| w == ["--model", "gemini-4-neon", "--effort", "low"]));

    let mut orch_agy = LaunchOpts {
        model: "gemini-pro-orchestrator-neon".into(),
        effort: "low".into(),
        orchestrator_planner: "gemini-4-neon-high".into(),
        orchestrator_executor: "gemini-4-hydrogen-medium".into(),
        ..Default::default()
    };
    orch_agy.sanitize_for_agent("agy");
    assert_eq!(orch_agy.model, "gemini-pro-orchestrator-neon");
    assert_eq!(orch_agy.effort, "");
    assert_eq!(orch_agy.orchestrator_planner, "gemini-4-neon-high");
    assert_eq!(orch_agy.orchestrator_executor, "gemini-4-hydrogen-medium");
    let orch_args = orch_agy.args("agy");
    assert!(!orch_args.iter().any(|a| a == "--effort"));
    assert!(orch_args
        .windows(2)
        .any(|w| w == ["--model", "gemini-pro-orchestrator-neon"]));
    let parsed_orch = LaunchOpts::from_args(&orch_args, "agy");
    assert_eq!(parsed_orch.model, "gemini-pro-orchestrator-neon");
    assert_eq!(parsed_orch.orchestrator_planner, "gemini-4-neon-high");
    assert_eq!(
        parsed_orch.orchestrator_executor,
        "gemini-4-hydrogen-medium"
    );
    assert!(parsed_orch.extra_args.is_empty());

    orch_agy.model = "gemini-4-neon".into();
    orch_agy.sanitize_for_agent("agy");
    assert_eq!(orch_agy.orchestrator_planner, "");
    assert_eq!(orch_agy.orchestrator_executor, "");

    let multi_key = LaunchOpts::from_args(
        &[
            "--model".into(),
            "gemini-pro-orchestrator-neon".into(),
            "--settings".into(),
            r#"{"orchestrator":{"planner":"gemini-4-neon-high"},"theme":"dark"}"#.into(),
        ],
        "agy",
    );
    assert_eq!(multi_key.orchestrator_planner, "gemini-4-neon-high");
    assert_eq!(multi_key.extra_args, r#"--settings {"theme":"dark"}"#);

    o.model = "claude-opus-5-5".into();
    o.sanitize_for_agent("agy");
    assert_eq!(o.model, "claude-opus-5-5");

    o.model = "gemini-4-neon".into();
    o.sanitize_for_agent("claude");
    assert_eq!(o.model, "");

    o.model = "opus".into();
    o.effort = "max".into();
    o.sanitize_for_agent("codex");
    assert_eq!(o.model, "");
    assert_eq!(o.effort, "");
}

#[test]
fn launch_opts_read_the_old_bypass_field() {
    let read = |s| serde_json::from_str::<LaunchOpts>(s).unwrap().perm;
    assert_eq!(read(r#"{"bypass":true}"#), Perm::Bypass);
    assert_eq!(read(r#"{"bypass":false}"#), Perm::Ask);
    assert_eq!(read(r#"{"perm":"accept_edits"}"#), Perm::AcceptEdits);
    assert_eq!(read("{}"), Perm::Bypass);
}

#[test]
fn ui_state_without_seen_ready() {
    let ui: UiState = serde_json::from_str(r#"{"rail_open":false}"#).expect("old ui.json");
    assert!(ui.seen_ready.is_empty());
    assert!(!ui.rail_open);
}

#[test]
fn ui_state_roundtrip_and_defaults() {
    let s = UiState {
        screen: SavedScreen::Terminal {
            path: "/p".into(),
            id: "a1".into(),
        },
        prefs: Prefs {
            keys: crate::keys_table::KeysConfig {
                preset: "linux".into(),
                bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let back: UiState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(back, s);
    // no overrides — no `keys` in the file
    let plain = serde_json::to_string(&UiState::default()).unwrap();
    assert!(!plain.contains("\"keys\""), "{plain}");
    // old/empty file → defaults, not an error
    let empty: UiState = serde_json::from_str("{}").unwrap();
    assert!(empty.rail_open && !empty.prefs.notify && empty.screen == SavedScreen::Home);
    assert_eq!(empty, UiState::default());
}

/// `prefs` is flattened: a ui.json from before `Prefs` (flat keys) reads the same and
/// writes the same keys back.
#[test]
fn ui_state_prefs_keep_flat_keys() {
    let old = r#"{"screen":{"kind":"home"},"rail_open":false,"scale":1.15,"term_font":18.0,
        "ctrl_scroll":20,"density":"Compact","desktop_notify":true,"option_as_meta":false,
        "keys":{"preset":"linux","bind":{"new_terminal":["Ctrl+N"]}}}"#;
    let ui: UiState = serde_json::from_str(old).expect("old ui.json");
    let want = Prefs {
        scale: 1.15,
        term_font: 18.0,
        feed_font: default_feed_font(),
        feed_width: default_feed_width(),
        ctrl_scroll: 20,
        scrollback: default_scrollback(),
        density: protoagent_ui_lib::theme::Density::Compact,
        notify: true,
        option_as_meta: false,
        pr_viewer_mod: "alt".to_string(),
        confirm_delete: true,
        hide_empty: false,
        // a ui.json from before the setting has summaries on
        summaries: true,
        headless_steps: true,
        rail_details: true,
        cpu_warn: 25.0,
        ram_warn: 1.0,
        remote_cache_dir: String::new(),
        remote_cache_days: 1,
        keys: crate::keys_table::KeysConfig {
            preset: "linux".into(),
            bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
            ..Default::default()
        },
        editor: EditorPrefs::default(),
    };
    assert_eq!(ui.prefs, want);
    assert!(!ui.rail_open);
    let json = serde_json::to_value(&ui).unwrap();
    let obj = json.as_object().unwrap();
    for k in [
        "scale",
        "term_font",
        "ctrl_scroll",
        "density",
        "desktop_notify",
        "option_as_meta",
        "keys",
    ] {
        assert!(obj.contains_key(k), "{k} missing in {json}");
    }
    assert!(
        !obj.contains_key("prefs") && !obj.contains_key("notify"),
        "{json}"
    );
    let back: UiState = serde_json::from_value(json).unwrap();
    assert_eq!(back, ui);
    // a default file has exactly the keys written before `Prefs` (no `keys`)
    let plain = serde_json::to_value(UiState::default()).unwrap();
    let mut got: Vec<&str> = plain
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    got.sort_unstable();
    assert_eq!(
        got,
        [
            "active_tab",
            "collapsed",
            "ctrl_scroll",
            "density",
            "desktop_notify",
            "folded_nodes",
            "insp_w",
            "inspector_open",
            "launch",
            "new_agent",
            "option_as_meta",
            "order",
            "pinned",
            "project_order",
            "rail_open",
            "rail_w",
            "scale",
            "screen",
            "seen_ready",
            "tab_colors",
            "tabs",
            "term_font",
        ]
    );
    // a partial file: the missing prefs get their own defaults
    let ui: UiState = serde_json::from_str(r#"{"desktop_notify":true}"#).unwrap();
    assert_eq!(
        ui.prefs,
        Prefs {
            notify: true,
            ..Prefs::default()
        }
    );
    // confirm_delete defaults to true (omitted above) and persists when turned off
    let no_confirm: UiState = serde_json::from_str(r#"{"confirm_delete":false}"#).unwrap();
    assert!(!no_confirm.prefs.confirm_delete);
    let no_confirm_json = serde_json::to_value(&no_confirm).unwrap();
    assert_eq!(
        no_confirm_json.get("confirm_delete"),
        Some(&serde_json::Value::Bool(false))
    );
}

#[test]
fn scrollback_defaults_roundtrips_and_clamps() {
    assert_eq!(Prefs::default().scrollback, 10_000);

    // Old ui.json without scrollback deserializes to 10_000 and omits default on save.
    let old: UiState = serde_json::from_str(r#"{"scale":1.0}"#).expect("old ui.json");
    assert_eq!(old.prefs.scrollback, 10_000);
    let old_json = serde_json::to_value(&old).unwrap();
    assert!(old_json.get("scrollback").is_none());

    // Custom in-range value roundtrips cleanly.
    let custom: UiState = serde_json::from_str(r#"{"scrollback":25000}"#).unwrap();
    assert_eq!(custom.prefs.scrollback, 25_000);
    let custom_json = serde_json::to_value(&custom).unwrap();
    assert_eq!(
        custom_json.get("scrollback"),
        Some(&serde_json::json!(25_000))
    );
    let roundtrip: UiState = serde_json::from_value(custom_json).unwrap();
    assert_eq!(roundtrip.prefs.scrollback, 25_000);

    // Out-of-range values clamp to 500..=100_000 on sanitized().
    for raw in [0, 100, 499] {
        let p = Prefs {
            scrollback: raw,
            ..Prefs::default()
        }
        .sanitized();
        assert_eq!(p.scrollback, 500, "raw={raw}");
    }
    for raw in [500, 10_000, 100_000] {
        let p = Prefs {
            scrollback: raw,
            ..Prefs::default()
        }
        .sanitized();
        assert_eq!(p.scrollback, raw, "raw={raw}");
    }
    for raw in [100_001, 999_999] {
        let p = Prefs {
            scrollback: raw,
            ..Prefs::default()
        }
        .sanitized();
        assert_eq!(p.scrollback, 100_000, "raw={raw}");
    }
}
