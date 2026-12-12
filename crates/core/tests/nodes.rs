use protoagent_core::client::nodes::{self, Node};

fn node(id: &str, host: &str) -> Node {
    Node {
        id: id.into(),
        host: host.into(),
        socket: "/home/u/.protoagent/daemon.sock".into(),
        ..Default::default()
    }
}

#[test]
fn nodes_file_lifecycle() {
    let home = std::env::temp_dir().join(format!("protoagent-nodes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let file = home.join("nodes.json");

    assert!(nodes::list(&home).unwrap().is_empty());
    assert!(!nodes::remove(&home, "a").unwrap());

    nodes::add(&home, node("a", "u@10.0.0.1")).unwrap();
    assert_eq!(nodes::list(&home).unwrap(), [node("a", "u@10.0.0.1")]);
    assert_eq!(nodes::get(&home, "a").unwrap(), node("a", "u@10.0.0.1"));
    assert!(nodes::get(&home, "b").is_err());

    // neither the id nor the ssh host can be taken twice
    assert!(nodes::add(&home, node("a", "u@10.0.0.2")).is_err());
    assert!(nodes::add(&home, node("b", "u@10.0.0.1")).is_err());
    assert_eq!(nodes::list(&home).unwrap(), [node("a", "u@10.0.0.1")]);

    // rename keeps the host and refuses a taken or bad id
    nodes::add(&home, node("b", "u@10.0.0.2")).unwrap();
    assert!(nodes::rename(&home, "a", "b").is_err());
    assert!(nodes::rename(&home, "a", "a b").is_err());
    assert!(nodes::rename(&home, "x", "y").is_err());
    nodes::rename(&home, "b", "home-server").unwrap();
    assert_eq!(
        nodes::list(&home).unwrap(),
        [node("a", "u@10.0.0.1"), node("home-server", "u@10.0.0.2")]
    );
    assert!(nodes::remove(&home, "home-server").unwrap());

    // name and icon are looks: the link (id, host, socket) stays, empty clears them
    nodes::set_look(&home, "a", " GPU box ", "server").unwrap();
    let a = nodes::get(&home, "a").unwrap();
    assert_eq!((a.label.as_str(), a.icon.as_str()), ("GPU box", "server"));
    assert!(a.same_link(&node("a", "u@10.0.0.1")));
    assert!(nodes::set_look(&home, "x", "y", "").is_err());
    nodes::set_look(&home, "a", "", "").unwrap();
    assert_eq!(nodes::list(&home).unwrap(), [node("a", "u@10.0.0.1")]);
    assert!(!std::fs::read_to_string(&file).unwrap().contains("label"));

    // this machine's look lives beside the nodes and survives their writes
    nodes::set_look(&home, nodes::LOCAL, "Laptop", "laptop").unwrap();
    nodes::add(&home, node("c", "u@10.0.0.3")).unwrap();
    assert!(nodes::remove(&home, "c").unwrap());
    let l = nodes::local_look(&home);
    assert_eq!((l.label.as_str(), l.icon.as_str()), ("Laptop", "laptop"));
    assert_eq!(nodes::list(&home).unwrap(), [node("a", "u@10.0.0.1")]);
    nodes::set_look(&home, nodes::LOCAL, "", "").unwrap();
    assert_eq!(nodes::local_look(&home), nodes::Look::default());

    // a tampered entry fails closed and stays for inspection
    let good = std::fs::read_to_string(&file).unwrap();
    let bad = good.replace("u@10.0.0.1", "-oProxyCommand=x");
    std::fs::write(&file, &bad).unwrap();
    assert!(nodes::list(&home).is_err());
    assert!(nodes::add(&home, node("c", "u@10.0.0.3")).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);

    // a file of another version is left alone
    std::fs::write(&file, r#"{"version":3,"nodes":[]}"#).unwrap();
    assert!(nodes::list(&home).is_err());
    assert!(file.exists());

    // a torn file goes aside
    std::fs::write(&file, "{").unwrap();
    assert!(nodes::list(&home).unwrap().is_empty());
    assert!(home.join("nodes.json.bad").exists());

    std::fs::write(&file, good).unwrap();
    assert!(nodes::remove(&home, "a").unwrap());
    assert!(nodes::list(&home).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&home);
}
