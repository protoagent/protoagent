//! One test: `nodes` reads PROTOAGENT_HOME, so parallel tests in this binary would share it.

use protoagent_core::client::nodes::{self, Node};

fn node(id: &str, host: &str) -> Node {
    Node {
        id: id.into(),
        host: host.into(),
        socket: "/home/u/.protoagent/daemon.sock".into(),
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

    nodes::add(node("a", "u@10.0.0.1")).unwrap();
    assert_eq!(nodes::list().unwrap(), [node("a", "u@10.0.0.1")]);
    assert_eq!(nodes::get("a").unwrap(), node("a", "u@10.0.0.1"));
    assert!(nodes::get("b").is_err());

    // neither the id nor the ssh host can be taken twice
    assert!(nodes::add(node("a", "u@10.0.0.2")).is_err());
    assert!(nodes::add(node("b", "u@10.0.0.1")).is_err());
    assert_eq!(nodes::list().unwrap(), [node("a", "u@10.0.0.1")]);

    // a tampered entry fails closed and stays for inspection
    let good = std::fs::read_to_string(&file).unwrap();
    let bad = good.replace("u@10.0.0.1", "-oProxyCommand=x");
    std::fs::write(&file, &bad).unwrap();
    assert!(nodes::list().is_err());
    assert!(nodes::add(node("c", "u@10.0.0.3")).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);

    // a file of another version is left alone
    std::fs::write(&file, r#"{"version":3,"nodes":[]}"#).unwrap();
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
