//! Project folder helpers for the Projects dialog: `~` expansion, folder name checks,
//! local folder listing, and creating a folder on disk.

/// Formats a local path with `~` when under `home`, leaving remote paths as-is.
pub(super) fn tilde_for(path: &str, node: &crate::NodeId) -> String {
    if !node.is_local() {
        return path.to_string();
    }
    let home = crate::home().to_string_lossy();
    if path == home.as_ref() {
        "~".to_string()
    } else if let Some(rest) = path
        .strip_prefix(home.as_ref())
        .and_then(|s| s.strip_prefix('/'))
    {
        format!("~/{rest}")
    } else {
        path.to_string()
    }
}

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

/// Checks a new subfolder name before creating it on disk.
pub(super) fn validate_folder_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Enter a folder name");
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Some("Folder name cannot contain slashes or dots");
    }
    None
}

/// Lists visible subdirectories of `raw` on the local machine, marking ones that already have
/// `.protoagent/project.json`.
pub(super) fn list_local_dirs(raw: &str) -> Result<protoagent_protocol::DirListing, String> {
    let expanded = expand_tilde(raw.trim());
    let target = if expanded.is_empty() {
        crate::home().to_path_buf()
    } else {
        std::path::PathBuf::from(expanded)
    };
    let resolved = std::fs::canonicalize(&target).unwrap_or(target);
    let mut dirs = Vec::new();
    let mut project_dirs = Vec::new();
    let entries = std::fs::read_dir(&resolved)
        .map_err(|e| format!("read directory {}: {e}", resolved.display()))?;
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if protoagent_core::store::project_exists(&path.to_string_lossy()) {
                project_dirs.push(name.clone());
            }
            dirs.push(name);
        }
    }
    dirs.sort_by_key(|d| d.to_lowercase());
    project_dirs.sort_by_key(|d| d.to_lowercase());
    let parent = resolved
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());
    Ok(protoagent_protocol::DirListing {
        path: resolved.to_string_lossy().to_string(),
        parent,
        dirs,
        project_dirs,
    })
}

/// Creates `parent/name` on the local machine and returns the resolved path.
pub(super) fn create_local_dir(parent: &str, name: &str) -> Result<String, String> {
    let name = name.trim();
    if let Some(err) = validate_folder_name(name) {
        return Err(err.to_string());
    }
    let expanded = expand_tilde(parent.trim());
    if expanded.is_empty() {
        return Err("Choose a parent folder".to_string());
    }
    let full = std::path::PathBuf::from(expanded).join(name);
    std::fs::create_dir_all(&full).map_err(|e| format!("create folder: {e}"))?;
    let resolved = std::fs::canonicalize(&full).unwrap_or(full);
    Ok(resolved.to_string_lossy().to_string())
}
