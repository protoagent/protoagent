use super::*;

#[test]
fn counts_agents_most_first_ties_by_name() {
    let got = count_agents(["shell", "claude", "agy", "claude", "agy", "claude"].into_iter());
    let want = [("claude", 3), ("agy", 2), ("shell", 1)].map(|(a, n)| (a.to_string(), n));
    assert_eq!(got, want);
}

#[test]
fn summary_lists_running_then_agents() {
    let load = NodeLoad {
        reachable: true,
        halted: false,
        running: 3,
        agents: vec![("claude".into(), 10), ("agy".into(), 5)],
    };
    assert_eq!(load.summary(), "3 running · 10 claude · 5 agy");
}

#[test]
fn validate_and_create_project_on_disk() {
    assert!(validate_new_project("", "demo").is_some());
    assert!(validate_new_project("/tmp", "").is_some());
    assert!(validate_new_project("/tmp", "a/b").is_some());
    assert!(validate_new_project("/tmp", "..").is_some());
    assert!(validate_new_project("/tmp", "demo").is_none());

    let tmp = std::env::temp_dir().join(format!("protoagent-proj-create-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let target = tmp.join("billing-service");
    let key = create_project_on_disk(&target, "billing-service", "Billing API", true)
        .expect("project creates");
    assert_eq!(key.path, target.to_string_lossy());
    assert!(target.join(".protoagent").is_dir());
    assert!(target.join(".git").is_dir());
    let _ = std::fs::remove_dir_all(&tmp);
}
