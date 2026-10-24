use protoagent_core::extract::Extractor;
use protoagent_core::profiles::{load_all, Profile};
use protoagent_core::store::{project_init, Assignment, Store};
use std::path::PathBuf;

fn temp_home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pa-core-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn builtin_profiles_valid() {
    for name in ["claude", "opencode"] {
        let p = Profile::builtin(name).unwrap();
        p.validate().unwrap();
    }
}

#[test]
fn extract_strip_and_artifacts() {
    let home = temp_home("extract");
    let path = home.join("a.extracted.json");
    let mut ex = Extractor::load(
        path.clone(),
        &protoagent_core::profiles::ExtractCfg::default(),
    )
    .unwrap();

    // ANSI-мусор + URL + дубль
    ex.feed(b"\x1b[32msee \x1b[0mhttps://github.com/o/r/pull/7 \x1b[1m!\r\n");
    ex.feed(b"https://github.com/o/r/pull/7 again\r\n");
    ex.flush().unwrap();

    let arts = Extractor::load_artifacts(path);
    let pr: Vec<_> = arts.iter().filter(|a| a.text.contains("/pull/7")).collect();
    assert_eq!(pr.len(), 1, "дедуп: {arts:?}");
    assert!(pr[0].count >= 2);
    assert!(!pr[0].text.contains("\x1b"), "ANSI не вычищен");
}

#[test]
fn detect_file_glob_new_file() {
    let home = temp_home("detect");
    let cfg_dir = home.join("claude-config");
    let proj = home.join("work");
    std::fs::create_dir_all(&proj).unwrap();

    let profile = Profile {
        name: "claude".into(),
        launch: "true".into(),
        resume: String::new(),
        detect: protoagent_core::profiles::DetectCfg {
            kind: "file-glob".into(),
            db: String::new(),
            dir: format!("{}/projects/{{dir_dash}}", cfg_dir.to_string_lossy()),
            pattern: "*.jsonl".into(),
        },
        ..Default::default()
    };

    let marker = protoagent_core::detect::snapshot(&profile, &proj.to_string_lossy());
    assert_eq!(marker.time, 0); // пусто до запуска

    // агент создаёт jsonl
    let d = cfg_dir.join("projects").join("-tmp-…");
    let _ = d; // dir зависит от кодирования workdir — считаем через encode
    let enc = protoagent_core::paths::claude_encode_path(&proj.to_string_lossy());
    let d = cfg_dir.join("projects").join(enc);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("session-abc.jsonl"), b"{}\n").unwrap();

    let dbg = std::path::PathBuf::from(profile.detect.dir.replace(
        "{dir_dash}",
        &protoagent_core::paths::claude_encode_path(&proj.to_string_lossy()),
    ));
    println!("[dbg] claude_dir = {}", dbg.display());
    println!("[dbg] exists = {}", dbg.is_dir());
    if let Ok(list) = std::fs::read_dir(&dbg) {
        for e in list.flatten() {
            println!("[dbg] file: {}", e.path().display());
        }
    }
    let id = protoagent_core::detect::discover(
        &profile,
        &proj.to_string_lossy(),
        &marker,
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(id, "session-abc");
}

fn assignment_crud_and_index() {
    let home = temp_home("crud");
    std::env::set_var("PROTOAGENT_HOME", &home);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    project_init(&proj.to_string_lossy(), "demo", "").unwrap();
    let store = Store::open(&proj.to_string_lossy()).unwrap();

    let a = Assignment {
        id: "deadbeef".into(),
        name: "t1".into(),
        agent: "claude".into(),
        agent_session_id: String::new(),
        workdir: proj.to_string_lossy().to_string(),
        status: "created".into(),
        adhoc: false,
        created_at: "t".into(),
        updated_at: String::new(),
        last_opened_at: String::new(),
    };
    store.save(&a).unwrap();
    assert!(store.name_taken("t1"));
    let got = store.get("t1").unwrap();
    assert_eq!(got.id, "deadbeef");

    // индекс получил запись
    let idx_path = home.join("index.json");
    let idx: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&idx_path).unwrap()).unwrap();
    assert_eq!(idx["assignments"].as_array().unwrap().len(), 1);

    // обновление — дедуп в индексе
    let mut a2 = a.clone();
    a2.status = "running".into();
    store.save(&a2).unwrap();
    let idx: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&idx_path).unwrap()).unwrap();
    assert_eq!(idx["assignments"].as_array().unwrap().len(), 1);
    assert_eq!(idx["assignments"][0]["status"], "running");

    store.delete("t1").unwrap();
    let idx: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&idx_path).unwrap()).unwrap();
    assert_eq!(idx["assignments"].as_array().unwrap().len(), 0);
}

fn reconcile_drops_stale_entries() {
    let home = temp_home("reconcile");
    std::env::set_var("PROTOAGENT_HOME", &home);
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    project_init(&proj.to_string_lossy(), "p", "").unwrap();
    let store = Store::open(&proj.to_string_lossy()).unwrap();
    let mut a = Assignment {
        id: "cafe01".into(),
        name: "x".into(),
        agent: "claude".into(),
        agent_session_id: String::new(),
        workdir: proj.to_string_lossy().to_string(),
        status: "idle".into(),
        adhoc: false,
        created_at: "t".into(),
        updated_at: "t".into(),
        last_opened_at: String::new(),
    };
    store.save(&a).unwrap();

    // файл задания удалён вручную → sync должен выбросить запись
    std::fs::remove_file(proj.join(".protoagent/assignments/cafe01.json")).unwrap();
    let (kept, dropped) = protoagent_core::store::index_reconcile().unwrap();
    assert_eq!(dropped, 1);
    assert_eq!(kept, 0);
    let _ = a;
}

fn profile_layers_override_builtin() {
    let home = temp_home("profiles");
    std::env::set_var("PROTOAGENT_HOME", &home);
    std::fs::create_dir_all(home.join("agents.d")).unwrap();
    std::fs::write(
        home.join("agents.d/claude.toml"),
        r#"name = "claude"
launch = "claude --model opus"
resume = "claude --resume {session_id}"

[detect]
kind = "file-glob"
dir = "{claude_dir}/{dir_dash}"
pattern = "*.jsonl"
"#,
    )
    .unwrap();

    let (profiles, warnings) = load_all(None);
    assert!(warnings.is_empty(), "{warnings:?}");
    let claude = profiles.iter().find(|p| p.name == "claude").unwrap();
    assert_eq!(claude.launch, "claude --model opus"); // переопределён
    assert_eq!(claude.resume, "claude --resume {session_id}");

    // builtin opencode не тронут
    let oc = profiles.iter().find(|p| p.name == "opencode").unwrap();
    assert_eq!(oc.launch, "opencode");
}

#[test]
fn env_scenarios_sequential() {
    // тесты делят process-env, поэтому env-сценарии идут строго последовательно
    assignment_crud_and_index();
    reconcile_drops_stale_entries();
    profile_layers_override_builtin();
}
