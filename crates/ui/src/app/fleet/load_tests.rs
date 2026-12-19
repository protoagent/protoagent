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
fn validate_and_create_local_dir_and_list() {
    assert!(validate_folder_name("").is_some());
    assert!(validate_folder_name("a/b").is_some());
    assert!(validate_folder_name("..").is_some());
    assert!(validate_folder_name("demo").is_none());

    let tmp = std::env::temp_dir().join(format!("protoagent-proj-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let created =
        create_local_dir(&tmp.to_string_lossy(), "billing-service").expect("folder creates");
    assert!(std::path::Path::new(&created).is_dir());
    assert!(!std::path::Path::new(&created).join(".protoagent").exists());
    assert!(create_local_dir(&tmp.to_string_lossy(), "billing-service").is_err());

    let proj_dir = tmp.join("existing-proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    protoagent_core::store::project_init(&proj_dir.to_string_lossy(), "existing-proj", "").unwrap();

    let listing = list_local_dirs(&tmp.to_string_lossy()).expect("list_local_dirs");
    assert_eq!(listing.dirs, vec!["billing-service", "existing-proj"]);
    assert_eq!(listing.project_dirs, vec!["existing-proj"]);
    let _ = std::fs::remove_dir_all(&tmp);
}
