//! Reading through the protocol: `projects` and `project` answer from the daemon's files, so a
//! client needs no access to them (M6 stage 2). A real daemon on a temp socket.
//! Separate file: PROTOAGENT_HOME is process-global.

use protoagent_core::daemon::{new_assignment, project, projects};
use protoagent_core::roles::{self, Role};
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::NewAssignment;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

#[test]
fn projects_are_read_through_the_daemon() {
    let home = std::env::temp_dir().join(format!("pa-proj-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let m = Arc::clone(&manager);
            std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
        }
    });
    let proj = home.join("proj");
    let agents = proj.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("probe.toml"),
        "name = \"probe\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    let wd = std::fs::canonicalize(&proj)
        .unwrap()
        .to_string_lossy()
        .to_string();
    protoagent_core::store::project_init(&wd, "Proj", "a test").unwrap();
    let mut conn = Connection::connect().unwrap();
    let spec = NewAssignment {
        name: "job".into(),
        agent: "probe".into(),
        ..Default::default()
    };
    let a = new_assignment(&mut conn, &wd, spec, false, None).unwrap();
    roles::save(
        &wd,
        Role {
            name: "reviewer".into(),
            agent: "probe".into(),
            ..Default::default()
        },
    )
    .unwrap();

    // not opened yet: only General
    let list = projects(&mut conn).unwrap();
    assert!(list[0].general);
    assert!(!list.iter().any(|p| p.path == wd));

    // a plain read does not touch the recents, an open does
    let snap = project(&mut conn, &wd, false).unwrap();
    assert!(!projects(&mut conn).unwrap().iter().any(|p| p.path == wd));
    assert_eq!(snap.path, wd);
    assert_eq!(snap.info.name, "Proj");
    assert_eq!(snap.assignments.len(), 1);
    assert_eq!(snap.assignments[0].id, a.id);
    assert!(snap.data_bytes.contains_key(&a.id));
    assert_eq!(snap.roles.len(), 1);
    assert_eq!(snap.roles[0].name, "reviewer");
    assert!(snap.profiles.iter().any(|p| p.name == "probe"));

    project(&mut conn, &wd, true).unwrap();
    let list = projects(&mut conn).unwrap();
    let card = list.iter().find(|p| p.path == wd).expect("opened project");
    assert!(!card.general);
    assert_eq!(card.name, "Proj");
    assert_eq!(card.description, "a test");
    assert!(!card.last_opened.is_empty());
    assert_eq!(card.assignments[0].id, a.id);

    // the folder must be a project
    let bare = home.join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    assert!(project(&mut conn, bare.to_str().unwrap(), false).is_err());
    // the connection survives an error answer
    assert!(projects(&mut conn).is_ok());

    let _ = std::fs::remove_dir_all(&home);
}
