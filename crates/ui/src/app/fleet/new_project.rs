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
    protoagent_core::store::list_dirs(crate::home(), raw).map_err(|e| format!("{e:#}"))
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
    match std::fs::create_dir(&full) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err("folder already exists".to_string());
        }
        Err(e) => return Err(format!("create folder: {e}")),
    }
    let resolved = std::fs::canonicalize(&full).unwrap_or(full);
    Ok(resolved.to_string_lossy().to_string())
}
