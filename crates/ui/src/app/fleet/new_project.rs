//! Project folder helpers for the Projects dialog: `~` expansion, the parent and name check,
//! and creating the folder on disk.

use super::*;

/// Expands a leading `~` or `~/` to the user's home directory.
pub(crate) fn expand_tilde(path: &str) -> String {
    if path == "~" {
        crate::home().to_string_lossy().to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        crate::home().join(rest).to_string_lossy().to_string()
    } else {
        path.to_string()
    }
}

/// Checks the parent path and folder name before creating a new project on disk.
pub(crate) fn validate_new_project(parent: &str, name: &str) -> Option<&'static str> {
    if parent.is_empty() {
        return Some("Choose a parent folder");
    }
    if name.is_empty() {
        return Some("Enter a project name");
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Some("Folder name cannot contain slashes or dots");
    }
    None
}

pub(super) fn create_project_on_disk(
    full: &std::path::Path,
    name: &str,
    desc: &str,
    init_git: bool,
) -> Result<ProjectKey, String> {
    std::fs::create_dir_all(full).map_err(|e| format!("create folder: {e}"))?;
    if init_git && !full.join(".git").exists() {
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(full)
            .output()
            .map_err(|e| format!("git init: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("git init failed: {err}"));
        }
    }
    let path_str = full.to_string_lossy().to_string();
    protoagent_core::store::project_init(&path_str, name, desc)
        .map_err(|e| format!("initialize project: {e:#}"))?;
    Ok(ProjectKey::local(path_str))
}
