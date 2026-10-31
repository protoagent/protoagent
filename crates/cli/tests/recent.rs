//! The UI lists projects from recent.json: `init` must put the project there.

use std::process::Command;

#[test]
fn init_adds_the_project_to_recent() {
    let dir = std::env::temp_dir().join(format!("pa-recent-{}", std::process::id()));
    let (home, project) = (dir.join("home"), dir.join("proj"));
    std::fs::create_dir_all(&project).unwrap();
    let st = Command::new(env!("CARGO_BIN_EXE_protoagent"))
        .args(["init", "--name", "demo"])
        .current_dir(&project)
        .env("PROTOAGENT_HOME", &home)
        .status()
        .unwrap();
    assert!(st.success());
    let recent = std::fs::read_to_string(home.join("recent.json")).unwrap();
    let want = project.canonicalize().unwrap();
    assert!(recent.contains(want.to_str().unwrap()), "{recent}");
    std::fs::remove_dir_all(&dir).unwrap();
}
