//! Integration test verifying `Request::AgentCatalog` returns node-local cached models
//! and project custom agents without invoking external CLIs.

mod common;

use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::AgentKind;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn agent_catalog_serves_node_local_cache_and_custom_agents() {
    let home = common::temp_home("pa-agent-catalog");
    let cache_dir = home.join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cache_json = serde_json::json!({
        "version": 3,
        "updated_at": now,
        "models": [
            {
                "id": "gemini-4-node-local",
                "label": "NodeLocal",
                "efforts": ["low", "high"]
            }
        ]
    });
    std::fs::write(
        cache_dir.join("agy-models.json"),
        serde_json::to_vec(&cache_json).unwrap(),
    )
    .unwrap();

    let proj = home.join("proj");
    let agents_dir = proj.join(".gemini/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(agents_dir.join("node-reviewer.md"), "# reviewer\n").unwrap();

    let sock = home.join("daemon.sock");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    common::listen(&manager, &sock);

    let mut conn = Connection::connect_to(&sock).unwrap();
    let catalogs = conn
        .agent_catalog(Some(proj.to_str().unwrap()), false)
        .unwrap()
        .expect("daemon advertises cap::AGENT_CATALOG");
    let agy = catalogs
        .iter()
        .find(|c| c.kind == AgentKind::Agy)
        .expect("Agy catalog present");
    assert_eq!(agy.models.len(), 1);
    assert_eq!(agy.models[0].id, "gemini-4-node-local");
    assert_eq!(agy.models[0].label, "NodeLocal");
    assert_eq!(agy.models[0].efforts, vec!["low", "high"]);
    assert!(
        agy.custom_agents.iter().any(|a| a == "node-reviewer"),
        "expected project custom agent in {:?}",
        agy.custom_agents
    );

    let _ = std::fs::remove_dir_all(&home);
}
