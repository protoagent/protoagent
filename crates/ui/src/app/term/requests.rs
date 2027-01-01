//! Requests behind the feed: a control request to the headless agent, the project file
//! list for `@file` completion (local walk or remote suggestions) and their replies parsed.

use super::*;

/// Fetches a spilled blob chunk via `Request::BlobGet` on the node daemon.
pub(in crate::app) fn blob_get(
    session: SessionKey,
    sha256: String,
    offset: u64,
    limit: u32,
) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    let sha_req = sha256.clone();
    perform(
        move || d.with_conn(|c| c.blob_get(&id, &sha_req, offset, limit)),
        move |r| {
            Msg::Term(TermMsg::FeedBlobLoaded {
                session,
                sha256,
                offset,
                result: r.map_err(|e| format!("{e:#}")),
            })
        },
    )
}

/// Uploads an image attachment via `Request::BlobPut` on the node daemon.
pub(in crate::app) fn blob_put(session: SessionKey, mime: String, data_b64: String) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || d.with_conn(|c| c.blob_put(&id, &mime, &data_b64)),
        move |r| {
            Msg::Term(TermMsg::FeedBlobUploaded {
                session,
                result: r.map_err(|e| format!("{e:#}")),
            })
        },
    )
}

/// A semantic control request to a headless session's agent; its reply comes back as `done`.
pub(in crate::app) fn control(
    session: SessionKey,
    request: protoagent_protocol::SessionControl,
    done: impl FnOnce(SessionKey, Result<serde_json::Value, String>) -> TermMsg + Send + 'static,
) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    let id = session.id.clone();
    perform(
        move || d.with_conn(|c| c.session_control(&id, request)),
        move |r| Msg::Term(done(session, r.map_err(|e| format!("{e:#}")))),
    )
}

/// Lists up to 500 project-relative file paths for `@file` completion in the headless composer.
pub(in crate::app) fn load_project_files(session: SessionKey, project_path: String) -> Task<Msg> {
    perform(
        move || list_files(&project_path),
        move |files| Msg::Term(TermMsg::FeedFilesLoaded(session, files)),
    )
}

pub(in crate::app) fn list_files(root: &str) -> Vec<String> {
    const LIMIT: usize = 500;
    if let Ok(out) = std::process::Command::new("git")
        .args([
            "-C",
            root,
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut files: Vec<String> = s
                .lines()
                .filter(|l| !l.is_empty())
                .take(LIMIT)
                .map(str::to_string)
                .collect();
            files.sort();
            return files;
        }
    }
    let mut files = Vec::new();
    let base = std::path::Path::new(root);
    walk_dir(base, base, 0, LIMIT, &mut files);
    files.sort();
    files
}

pub(in crate::app) fn walk_dir(
    root: &std::path::Path,
    dir: &std::path::Path,
    depth: usize,
    limit: usize,
    out: &mut Vec<String>,
) {
    if depth > 6 || out.len() >= limit {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if out.len() >= limit {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "target" | "node_modules" | ".next" | "dist" | "build"
        ) {
            continue;
        }
        if path.is_dir() {
            walk_dir(root, &path, depth + 1, limit, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Fallback for remote `@file` completion when the remote daemon/CLI doesn't support `file_suggestions`.
pub(in crate::app) fn load_remote_files_fallback(
    session: SessionKey,
    project_path: String,
) -> Task<Msg> {
    let d = Daemon::for_node(&session.node);
    perform(
        move || {
            d.with_conn(|c| c.find_files(&project_path, 400))
                .map(|res| res.files)
                .unwrap_or_default()
        },
        move |files| Msg::Term(TermMsg::FeedFilesLoaded(session, files)),
    )
}

/// Extract MCP server names and statuses from an `mcp_status` control response.
pub(in crate::app) fn extract_mcp_servers(
    v: &serde_json::Value,
) -> Vec<protoagent_core::feed::McpServer> {
    let arr = v["servers"]
        .as_array()
        .or_else(|| v["mcpServers"].as_array())
        .or_else(|| v["mcp_servers"].as_array())
        .or_else(|| v.as_array());
    let mut out = Vec::new();
    for item in arr.into_iter().flatten() {
        let name = item["name"].as_str().unwrap_or_default();
        if !name.is_empty() {
            let status = item["status"]
                .as_str()
                .or_else(|| item["state"].as_str())
                .unwrap_or("unknown");
            out.push(protoagent_core::feed::McpServer {
                name: name.to_string(),
                status: status.to_string(),
            });
        }
    }
    out
}

/// Extract relative file paths from a `file_suggestions` control response.
pub(in crate::app) fn extract_file_suggestions(v: &serde_json::Value) -> Vec<String> {
    let arr = v["suggestions"]
        .as_array()
        .or_else(|| v["files"].as_array())
        .or_else(|| v.as_array());
    let mut out = Vec::new();
    for item in arr.into_iter().flatten() {
        let p = item
            .as_str()
            .or_else(|| item["path"].as_str())
            .or_else(|| item["filePath"].as_str())
            .or_else(|| item["relativePath"].as_str());
        if let Some(s) = p {
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
    }
    out
}
