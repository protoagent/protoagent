//! One test: `nodes` reads PROTOAGENT_HOME, so parallel tests in this binary would share it.

use protoagent_core::nodes::{self, Node};

fn node(id: &str, host: &str, fp: &str) -> Node {
    Node {
        id: id.into(),
        host: host.into(),
        port: 7601,
        fingerprint: fp.repeat(32),
    }
}

#[test]
fn nodes_file_lifecycle() {
    let home = std::env::temp_dir().join(format!("protoagent-nodes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::env::set_var("PROTOAGENT_HOME", &home);
    let file = home.join("nodes.json");

    assert!(nodes::list().unwrap().is_empty());
    assert!(!nodes::remove("a").unwrap());

    nodes::add(node("a", "10.0.0.1", "AB")).unwrap();
    assert_eq!(nodes::list().unwrap(), [node("a", "10.0.0.1", "ab")]);

    // the pin cannot be replaced: not by id, not by address under a new id
    assert!(nodes::add(node("a", "10.0.0.2", "cd")).is_err());
    assert!(nodes::add(node("b", "10.0.0.1", "cd")).is_err());
    assert_eq!(nodes::list().unwrap(), [node("a", "10.0.0.1", "ab")]);

    // a tampered pin fails closed and stays for inspection
    let good = std::fs::read_to_string(&file).unwrap();
    let bad = good.replace("abab", "zzzz");
    std::fs::write(&file, &bad).unwrap();
    assert!(nodes::list().is_err());
    assert!(nodes::add(node("c", "10.0.0.3", "cd")).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);

    // a file from a newer build is left alone
    std::fs::write(&file, r#"{"version":2,"nodes":[]}"#).unwrap();
    assert!(nodes::list().is_err());
    assert!(file.exists());

    // a torn file goes aside
    std::fs::write(&file, "{").unwrap();
    assert!(nodes::list().unwrap().is_empty());
    assert!(home.join("nodes.json.bad").exists());

    std::fs::write(&file, good).unwrap();
    assert!(nodes::remove("a").unwrap());
    assert!(nodes::list().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&home);
}
