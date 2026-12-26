//! Architecture guard ensuring transcript, watchdog, storage, and config-dir resolution
//! route through `AgentBackend` / `AgentKind` helpers instead of branching on `AgentKind::*`.

use std::path::{Path, PathBuf};

const VARIANTS: &[&str] = &[
    "AgentKind::Claude",
    "AgentKind::Agy",
    "AgentKind::Codex",
    "AgentKind::Opencode",
    "AgentKind::Generic",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/core sits two levels below repo root")
        .to_path_buf()
}

/// Returns non-test, comment-stripped source lines from `src`.
/// All guarded files place their unit test module at the bottom under `#[cfg(test)]\nmod tests`.
fn non_test_code_lines(src: &str) -> Vec<(usize, String)> {
    let cutoff = src
        .find("#[cfg(test)]\nmod tests")
        .or_else(|| src.find("#[cfg(test)]\r\nmod tests"))
        .unwrap_or(src.len());
    src[..cutoff]
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                return None;
            }
            let code = line.split("//").next().unwrap_or_default();
            Some((idx + 1, code.to_string()))
        })
        .collect()
}

#[test]
fn guarded_files_do_not_branch_on_agent_kind_variants() {
    let root = repo_root();

    // These modules must not mention any AgentKind variant in non-test code at all.
    for rel in [
        "crates/daemon/src/manager/watchdog.rs",
        "crates/core/src/storage.rs",
        "crates/core/src/project_config.rs",
    ] {
        let path = root.join(rel);
        let src = std::fs::read_to_string(&path).expect("read guarded source file");
        for (lineno, line) in non_test_code_lines(&src) {
            for variant in VARIANTS {
                assert!(
                    !line.contains(variant),
                    "{rel}:{lineno} references {variant} directly; dispatch through AgentBackend or AgentKind helpers instead:\n  {line}"
                );
            }
        }
    }

    // project.rs keeps the Claude-only `cached_artifacts` wrapper passing `AgentKind::Claude`,
    // but must not match/branch on AgentKind variants for transcript or storage dispatch.
    let project_rel = "crates/core/src/project.rs";
    let project_src = std::fs::read_to_string(root.join(project_rel)).expect("read project.rs");
    for (lineno, line) in non_test_code_lines(&project_src) {
        if line.contains("match ") && line.contains("AgentKind") {
            panic!(
                "{project_rel}:{lineno} matches on AgentKind directly; dispatch through AgentBackend instead:\n  {line}"
            );
        }
        for variant in VARIANTS {
            if line.contains(variant) && (line.contains("=>") || line.contains('|')) {
                panic!(
                    "{project_rel}:{lineno} branches on {variant} directly; dispatch through AgentBackend instead:\n  {line}"
                );
            }
        }
    }
}
