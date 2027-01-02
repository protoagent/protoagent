//! Tests for project configuration scanning, cross-reference resolution, and `.env.proto` writes.

use super::cache::{UserScanCache, USER_CACHE_MAX};
use super::edit::*;
use super::scan::*;
use super::*;
use crate::pipeline::{Pipeline, Step, StepKind};
use crate::roles::Role;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn temp_dir(prefix: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
fn project_config_discovers_all_categories_and_skill_bundles() {
    let proj = temp_dir("pa-cfg-proj");
    let home = temp_dir("pa-cfg-home");

    // Instructions
    write_file(
        &proj.join("CLAUDE.md"),
        "# Project Rules\nKeep it minimal.\n",
    );
    write_file(&proj.join("AGENTS.md"), "Shared rules for agents.\n");
    write_file(&proj.join(".claude/rules/rust.md"), "Use clippy.\n");
    write_file(&home.join(".claude/CLAUDE.md"), "Global claude rules.\n");

    // Multi-file skill bundle + skipped dirs + depth bound
    let skill = proj.join(".claude/skills/rust-engineer");
    write_file(
        &skill.join("SKILL.md"),
        "---\ndescription: Idiomatic Rust\nallowed-tools: [Bash, Read]\n---\n# Rust\n",
    );
    write_file(&skill.join("scripts/check.py"), "print('ok')\n");
    write_file(&skill.join("references/async.md"), "# Async\n");
    write_file(&skill.join("assets/logo.txt"), "logo");
    write_file(&skill.join(".git/HEAD"), "ref: refs/heads/main");
    write_file(&skill.join("__pycache__/x.pyc"), "bin");
    write_file(&skill.join("node_modules/pkg/index.js"), "js");
    write_file(&skill.join("a/b/c/d/e/too-deep.md"), "deep");

    // Command & Agent & user skill
    write_file(
        &proj.join(".claude/commands/review.md"),
        "---\ndescription: Code review\n---\nReview.\n",
    );
    write_file(
        &proj.join(".claude/agents/reviewer.md"),
        "---\ndescription: Code reviewer\n---\nReview.\n",
    );
    write_file(
        &home.join(".gemini/antigravity-cli/skills/global-helper/SKILL.md"),
        "---\ndescription: Global helper\n---\n",
    );

    // Hooks: protoagent, claude, codex
    let reflect_script = proj.join(".protoagent/hooks/reflect.py");
    write_file(&reflect_script, "print('reflect')\n");
    write_file(
        &proj.join(".protoagent/hooks/reflect.json"),
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"python3 \"$CLAUDE_PROJECT_DIR/.protoagent/hooks/reflect.py\""}]}]}}"#,
    );
    write_file(
        &proj.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"p1":true,"p2":false},"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo guard"}]}]}}"#,
    );
    write_file(
        &proj.join(".codex/config.toml"),
        "model = \"gpt-5-codex\"\nnotify = [\"notify-send\", \"done\"]\n",
    );

    // MCP manifest containing a secret env value (must NOT appear in summary!)
    write_file(
        &proj.join(".mcp.json"),
        r#"{"mcpServers":{"linear":{"command":"npx","env":{"API_KEY":"super_secret_mcp_token"}},"github":{"command":"gh"}}}"#,
    );

    // Profile TOML
    write_file(
        &proj.join(".protoagent/agents.d/budget-claude.toml"),
        "name = \"claude\"\n[budgets]\nmemory_high = \"3G\"\nmemory_max = \"4G\"\n",
    );

    // .env.proto with Linear + custom key
    write_file(
        &proj.join(".env.proto"),
        "# comment\nLINEAR_API_KEY=lin_secret_value\nCUSTOM_TOKEN=abc\n",
    );

    let cfg = scan_with_home(&proj, Some(&home), &[], &[]);

    // ProjectConfig is strictly project-scoped; user (~) entries live on NodeAgentConfig.
    assert!(cfg
        .instructions
        .iter()
        .any(|i| i.rel_path == "CLAUDE.md" && i.scope == ConfigScope::Project));
    assert!(cfg
        .instructions
        .iter()
        .any(|i| i.rel_path == ".claude/rules/rust.md"));
    assert!(cfg
        .instructions
        .iter()
        .all(|i| i.scope == ConfigScope::Project));
    assert!(cfg.skills.iter().all(|s| s.scope == ConfigScope::Project));
    assert!(cfg.hooks.iter().all(|h| h.scope == ConfigScope::Project));
    assert!(cfg
        .client_configs
        .iter()
        .all(|c| c.scope == ConfigScope::Project));

    // NodeAgentConfig collects all user (~) entries and per-client counts.
    write_file(
            &home.join(".protoagent/agents.d/claude-alt.toml"),
            "name = \"claude-alt\"\nfamily = \"claude\"\nlaunch = \"claude\"\n[detect]\nkind = \"none\"\n",
        );
    let probes = vec![
        ClientBinaryProbe {
            id: "claude".into(),
            installed: true,
            binary_path: Some("/usr/local/bin/claude".into()),
            version: Some("2.1.311".into()),
        },
        ClientBinaryProbe {
            id: "agy".into(),
            installed: true,
            binary_path: Some("/usr/local/bin/agy".into()),
            version: Some("0.14.2".into()),
        },
    ];
    let node_cfg = scan_node_config(&home, &probes);
    assert!(node_cfg
        .instructions
        .iter()
        .any(|i| i.rel_path == "~/.claude/CLAUDE.md" && i.scope == ConfigScope::User));
    assert!(node_cfg
        .skills
        .iter()
        .any(|s| s.name == "global-helper" && s.scope == ConfigScope::User && s.client == "agy"));
    assert!(node_cfg
        .client_configs
        .iter()
        .any(|c| c.name == "claude-alt.toml" && c.client == "claude"));
    let claude = node_cfg.clients.iter().find(|c| c.id == "claude").unwrap();
    assert!(claude.installed);
    assert_eq!(claude.version.as_deref(), Some("2.1.311"));
    assert_eq!(claude.instruction_count, 1);
    assert_eq!(claude.settings_count, 1);
    let agy = node_cfg.clients.iter().find(|c| c.id == "agy").unwrap();
    assert_eq!(agy.skill_count, 1);
    let opencode = node_cfg
        .clients
        .iter()
        .find(|c| c.id == "opencode")
        .unwrap();
    assert!(!opencode.installed);
    assert!(!opencode.config_exists);

    // Role referencing a user-home skill still resolves without a broken badge.
    let global_role = Role {
        id: "g1".into(),
        name: "Global".into(),
        agent: "agy".into(),
        prompt: "Run /global-helper".into(),
        ..Default::default()
    };
    let with_global = scan_with_home(&proj, Some(&home), &[global_role], &[]);
    assert!(with_global.role_refs["g1"]
        .iter()
        .any(|r| r.kind == EntityRefKind::Skill && r.label == "/global-helper" && !r.broken));

    // Multi-file skill bundle checks
    let rust_skill = cfg
        .skills
        .iter()
        .find(|s| s.name == "rust-engineer" && s.scope == ConfigScope::Project)
        .unwrap();
    assert_eq!(rust_skill.description, "Idiomatic Rust");
    assert_eq!(rust_skill.allowed_tools, ["Bash", "Read"]);
    let rels: Vec<_> = rust_skill
        .files
        .iter()
        .map(|f| f.rel_path.as_str())
        .collect();
    assert!(rels.contains(&"SKILL.md"));
    assert!(rels.contains(&"scripts/check.py"));
    assert!(rels.contains(&"references/async.md"));
    assert!(!rels
        .iter()
        .any(|r| r.contains(".git") || r.contains("__pycache__") || r.contains("node_modules")));
    assert!(!rels.iter().any(|r| r.contains("too-deep.md")));
    assert_eq!(rust_skill.files[0].kind, SkillFileKind::Entry);
    assert_eq!(rust_skill.files[1].kind, SkillFileKind::Script);

    // Hooks
    let reflect = cfg
        .hooks
        .iter()
        .find(|h| h.rel_path.ends_with("reflect.json"))
        .unwrap();
    assert_eq!(reflect.event, "Stop");
    assert_eq!(
        reflect.script_path.as_deref(),
        Some(reflect_script.to_string_lossy().as_ref())
    );
    assert!(cfg
        .hooks
        .iter()
        .any(|h| h.event == "PreToolUse" && h.matcher == "Bash"));
    assert!(cfg
        .hooks
        .iter()
        .any(|h| h.client == "codex" && h.event == "notify"));

    // MCP secret never leaks in summary
    let mcp = cfg
        .client_configs
        .iter()
        .find(|c| c.kind == ClientConfigKind::Mcp)
        .unwrap();
    assert_eq!(mcp.servers, ["github", "linear"]);
    let cfg_json = serde_json::to_string(&cfg).unwrap();
    assert!(!cfg_json.contains("super_secret_mcp_token"));
    assert!(!cfg_json.contains("lin_secret_value"));

    // Integrations
    let linear = cfg.integrations.iter().find(|i| i.id == "linear").unwrap();
    assert!(linear.configured);
    assert!(cfg.integrations.iter().all(|i| i.id != "jira"));
    let custom = cfg.integrations.iter().find(|i| i.id == "custom").unwrap();
    assert_eq!(custom.keys.len(), 1);
    assert_eq!(custom.keys[0].key, "CUSTOM_TOKEN");

    let _ = std::fs::remove_dir_all(&proj);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn project_config_set_project_secret_atomic_private_and_preserves_comments() {
    let proj = temp_dir("pa-cfg-secret");
    let env_path = proj.join(".env.proto");
    write_file(&env_path, "# keep me\nOTHER=1\n");

    let after_set = set_project_secret(&proj, "LINEAR_API_KEY", Some("lin_abc 123")).unwrap();
    assert!(
        after_set
            .iter()
            .find(|i| i.id == "linear")
            .unwrap()
            .configured
    );
    assert!(!serde_json::to_string(&after_set)
        .unwrap()
        .contains("lin_abc"));

    let mode = std::fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let raw = std::fs::read_to_string(&env_path).unwrap();
    assert!(raw.contains("# keep me"));
    assert!(raw.contains("OTHER=1"));
    assert!(raw.contains("LINEAR_API_KEY=\"lin_abc 123\""));

    // Update in place
    let _ = set_project_secret(&proj, "LINEAR_API_KEY", Some("lin_xyz")).unwrap();
    let raw2 = std::fs::read_to_string(&env_path).unwrap();
    assert_eq!(raw2.matches("LINEAR_API_KEY=").count(), 1);
    assert!(raw2.contains("LINEAR_API_KEY=lin_xyz"));

    // Reject bad inputs
    assert!(set_project_secret(&proj, "bad-key", Some("x")).is_err());
    assert!(set_project_secret(&proj, "1BAD", Some("x")).is_err());
    assert!(set_project_secret(&proj, "", Some("x")).is_err());
    assert!(set_project_secret(&proj, "GOOD", Some("line1\nline2")).is_err());
    assert!(set_project_secret(&proj, "GOOD", Some("")).is_err());

    // Clear
    let after_clear = set_project_secret(&proj, "LINEAR_API_KEY", None).unwrap();
    assert!(
        !after_clear
            .iter()
            .find(|i| i.id == "linear")
            .unwrap()
            .configured
    );
    let raw3 = std::fs::read_to_string(&env_path).unwrap();
    assert!(raw3.contains("# keep me"));
    assert!(raw3.contains("OTHER=1"));
    assert!(!raw3.contains("LINEAR_API_KEY"));

    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn resolve_refs_extracts_entities_flags_broken_and_used_by() {
    let proj = temp_dir("pa-cfg-refs");
    write_file(
        &proj.join(".claude/skills/issue-loop/SKILL.md"),
        "---\ndescription: loop\n---\n",
    );
    write_file(
        &proj.join(".protoagent/hooks/reflect.json"),
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo stop"}]}]}}"#,
    );

    let issue_role = Role {
        id: "r1".into(),
        name: "Issue Loop".into(),
        agent: "claude".into(),
        prompt: "/loop 15m /issue-loop".into(),
        args: vec![
            "--model".into(),
            "opus".into(),
            "--effort".into(),
            "medium".into(),
            "--settings".into(),
            ".protoagent/hooks/reflect.json".into(),
        ],
        worktree: true,
        ..Default::default()
    };
    let broken_role = Role {
        id: "r2".into(),
        name: "Release Check".into(),
        agent: "agy".into(),
        prompt: "/release-check".into(),
        args: vec!["--settings".into(), ".protoagent/hooks/missing.json".into()],
        ..Default::default()
    };
    let pipeline = Pipeline {
        name: "ship".into(),
        description: String::new(),
        worktree: false,
        max_minutes: 60,
        max_usd: None,
        max_concurrent_agents: None,
        steps: vec![Step {
            id: "fix".into(),
            kind: StepKind::Role { role: "r1".into() },
            timeout: None,
            on_fail: None,
            max_attempts: None,
            headless: false,
            requires: Vec::new(),
            verdict: false,
            sandbox: None,
            parallel: None,
            join: crate::pipeline::JoinPolicy::Collect,
            model: None,
            model_intent: None,
            effort: None,
            fallback_agent: None,
            fallback_model: None,
            context: None,
            handoff_max_bytes: None,
            cacheable: false,
            holdout_dir: None,
            node: None,
            required_mcp_transports: Vec::new(),
        }],
    };

    let cfg = scan_with_home(
        &proj,
        None,
        &[issue_role, broken_role],
        &[("ship".into(), Ok(pipeline))],
    );

    let r1 = &cfg.role_refs["r1"];
    assert!(r1
        .iter()
        .any(|r| r.kind == EntityRefKind::Skill && r.label == "/issue-loop" && !r.broken));
    assert!(
        !r1.iter().any(|r| r.label == "/loop"),
        "builtin /loop ignored"
    );
    assert!(r1
        .iter()
        .any(|r| r.kind == EntityRefKind::Hook && r.label == "hook: reflect.json" && !r.broken));
    assert!(r1
        .iter()
        .any(|r| r.kind == EntityRefKind::Model && r.label == "opus"));
    assert!(r1
        .iter()
        .any(|r| r.kind == EntityRefKind::Effort && r.label == "medium"));
    assert!(r1
        .iter()
        .any(|r| r.kind == EntityRefKind::Worktree && r.label == "worktree"));

    let r2 = &cfg.role_refs["r2"];
    assert!(r2
        .iter()
        .any(|r| r.broken && r.label == "/release-check · missing"));
    assert!(r2
        .iter()
        .any(|r| r.broken && r.label == "hook: missing.json · missing"));

    let pipe = &cfg.pipeline_refs["ship"];
    assert!(pipe
        .iter()
        .any(|r| r.kind == EntityRefKind::Role && r.label == "Issue Loop"));
    assert!(pipe
        .iter()
        .any(|r| r.kind == EntityRefKind::Skill && r.label == "/issue-loop"));
    assert!(pipe
        .iter()
        .any(|r| r.kind == EntityRefKind::Hook && r.label == "hook: reflect.json"));

    let skill = cfg.skills.iter().find(|s| s.name == "issue-loop").unwrap();
    assert_eq!(skill.used_by, ["Issue Loop", "pipeline: ship"]);
    let hook = cfg
        .hooks
        .iter()
        .find(|h| h.rel_path.ends_with("reflect.json"))
        .unwrap();
    assert_eq!(hook.used_by, ["Issue Loop", "pipeline: ship"]);

    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn user_scan_cache_hits_invalidates_on_sig_or_ttl_and_bounds_entries() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = temp_dir("pa-cfg-cache");
    let dir_rel = [".claude/skills"];
    let home_a = root.join("home-a");
    std::fs::create_dir_all(home_a.join(".claude/skills")).unwrap();

    let cache: UserScanCache<1, usize> = UserScanCache::new();
    let calls = AtomicUsize::new(0);
    let ttl = Duration::from_secs(5);

    // First call populates the cache; second call with same home and mtime hits.
    let v1 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
        calls.fetch_add(1, Ordering::Relaxed) + 1
    });
    let v2 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
        calls.fetch_add(1, Ordering::Relaxed) + 1
    });
    assert_eq!(v1, 1);
    assert_eq!(v2, 1);
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // Re-entering the cache lock inside `scan` succeeds (mutex was released before walking).
    let home_reentrant = root.join("home-reentrant");
    std::fs::create_dir_all(home_reentrant.join(".claude/skills")).unwrap();
    let v3 = cache.get_or_scan(&home_reentrant, &dir_rel, ttl, 16, |_| {
        assert!(
            cache.inner.try_lock().is_ok(),
            "cache mutex must not be held during scan"
        );
        calls.fetch_add(1, Ordering::Relaxed) + 1
    });
    assert_eq!(v3, 2);

    // Mutating the tracked directory (new skill subdir) invalidates even within TTL.
    // Force a distinct mtime so coarse filesystem clocks never mask the change.
    let skill_dir = home_a.join(".claude/skills");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::create_dir_all(skill_dir.join("new-skill")).unwrap();
    let v4 = cache.get_or_scan(&home_a, &dir_rel, ttl, 16, |_| {
        calls.fetch_add(1, Ordering::Relaxed) + 1
    });
    assert_eq!(v4, 3);

    // Short TTL expiration forces a rescan even without metadata changes.
    let short_ttl = Duration::from_millis(25);
    std::thread::sleep(Duration::from_millis(35));
    let v5 = cache.get_or_scan(&home_a, &dir_rel, short_ttl, 16, |_| {
        calls.fetch_add(1, Ordering::Relaxed) + 1
    });
    assert_eq!(v5, 4);

    // Bounded MAX = 16 evicts the oldest entry when a 17th home is inserted.
    let bounded: UserScanCache<1, usize> = UserScanCache::new();
    for i in 0..=USER_CACHE_MAX {
        let h = root.join(format!("bound-{i}"));
        bounded.get_or_scan(&h, &dir_rel, ttl, USER_CACHE_MAX, |_| i);
        let len = bounded.inner.lock().unwrap().as_ref().unwrap().len();
        assert!(len <= USER_CACHE_MAX, "cache exceeded max bound: {len}");
    }
    let first_evicted = !bounded
        .inner
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains_key(&root.join("bound-0"));
    assert!(first_evicted, "oldest entry should have been evicted");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn infer_profile_client_maps_profiles_and_fallbacks() {
    assert_eq!(infer_profile_client(r#"name = "claude-alt""#), "claude");
    assert_eq!(infer_profile_client(r#"name = "agy-fast""#), "agy");
    assert_eq!(infer_profile_client(r#"name = "codex""#), "codex");
    assert_eq!(infer_profile_client(r#"name = "opencode""#), "opencode");
    assert_eq!(infer_profile_client(r#"name = "shell""#), "shell");
    assert_eq!(infer_profile_client(r#"name = "custom""#), "protoagent");
    assert_eq!(
            infer_profile_client(
                "name = \"my-wrapper\"\nfamily = \"codex\"\nlaunch = \"codex\"\n[detect]\nkind = \"none\"\n"
            ),
            "codex"
        );
    assert_eq!(
        infer_profile_client("name = \"agy\"\nunknown_broken = [1, 2\n"),
        "protoagent"
    );
    assert_eq!(infer_profile_client("not = valid = toml"), "protoagent");
    assert_eq!(infer_profile_client("other = 123"), "protoagent");
    assert_eq!(
        infer_profile_client("name = \"claude\"\nfamily = 123\n"),
        "claude"
    );
}
