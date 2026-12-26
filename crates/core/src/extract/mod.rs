//! Artifact extraction from PTY output streams and agent transcripts.
//!
//! Splits extraction into three submodules:
//! - `pty`: live PTY stream scanning (`Extractor`, ANSI stripping, OSC 8/9/99/777/7501).
//! - `transcript`: shell/`gh`/MCP parsing, [`ArtifactSink`], and [`TranscriptParser`].
//! - `merge`: incremental [`Transcript`] scanning, subagent discovery, and artifact merging.

mod merge;
mod pty;
#[cfg(test)]
mod tests;
mod transcript;

pub(crate) use merge::agy_artifact_files;
pub use merge::{transcript_artifacts, transcript_files, Transcript, TranscriptFormat};
pub use pty::{
    history_marker, strip_ansi, Extractor, FeedSignals, Osc7501, OscNotify, OscState, OscStatus,
    OSC7501_REPLY,
};
pub(crate) use transcript::{pr_step_from_shell, shell_commands};
pub use transcript::{ArtifactSink, McpGithubCall, TranscriptParser};

use serde::{Deserialize, Serialize};

/// Artifact extracted from an agent's output stream.
#[derive(Debug, Clone, Hash, Serialize, Deserialize)]
pub struct Artifact {
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub first_seen: String,
    pub last_seen: String,
    pub count: u32,
    /// link came from a terminal hyperlink (OSC 8), not plain text
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hyper: bool,
    /// the session opened this PR itself (seen in its transcript)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
    /// the transcript proves the session worked with it, whatever GitHub says to this token
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proven: bool,
}

pub(crate) const PR_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/\d+"#;
pub(crate) const ISSUE_RE: &str =
    r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+"#;
pub(crate) const MAX_ARTIFACTS: usize = 500;
/// Lazy pruning threshold: avoid sorting 500+ artifacts on every single push past the cap.
pub(crate) const PRUNE_AT_ARTIFACTS: usize = MAX_ARTIFACTS + MAX_ARTIFACTS / 4;

/// Plain-text links (before OSC 8) are junk: concatenated words, examples from output.
/// Only terminal hyperlinks remain.
fn tidy(arts: Vec<Artifact>) -> (Vec<Artifact>, bool) {
    let n = arts.len();
    let out: Vec<Artifact> = arts
        .into_iter()
        .filter(|a| !a.url.starts_with("http") || (a.hyper && link_ok(&a.url)))
        .collect();
    let changed = out.len() != n;
    (out, changed)
}

/// pr / issue / link — by URL shape.
fn link_kind(url: &str) -> &'static str {
    static RE: std::sync::OnceLock<[(&str, regex::Regex); 2]> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        [
            ("pr", regex::Regex::new(PR_RE).expect("static regex")),
            ("issue", regex::Regex::new(ISSUE_RE).expect("static regex")),
        ]
    });
    re.iter()
        .find(|(_, r)| r.is_match(url))
        .map_or("link", |(k, _)| k)
}

/// `https://github.com/o/r/pull/7[/files|#x|?y]` → (kind, the URL without the tail). A URL
/// that is not exactly this shape (`/pull/new/x`, `/pull/7abc`, `/pull/0`) is no PR.
pub(crate) fn gh_target(url: &str) -> Option<(&'static str, String)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"^(https://github\.com/[A-Za-z0-9_-][A-Za-z0-9_.-]*/[A-Za-z0-9_.-]*[A-Za-z0-9_-]/(pull|issues)/[1-9]\d*)(?:[/#?].*)?$",
        )
        .expect("static regex")
    });
    let c = re.captures(url)?;
    let kind = if &c[2] == "pull" { "pr" } else { "issue" };
    Some((kind, c[1].to_string()))
}

/// A link worth showing: a real host, no ellipsis from a shortened quote, no sample host,
/// and a claude.ai session link with its whole id.
fn link_ok(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let tld = host.rsplit('.').next().unwrap_or("");
    if !host.contains('.') || tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false; // `https://github`, `127.0.0.1`
    }
    if url.contains('…') || url.contains("...") {
        return false;
    }
    if host.split('.').any(|l| l == "example" || l == "localhost") || host == "x.io" {
        return false;
    }
    match path.strip_prefix("code/session_") {
        Some(id) if host == "claude.ai" => {
            id.len() >= 20 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => true,
    }
}

/// File endings `Read` / `read_file` shows as an image.
const IMAGE_EXT: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

pub(crate) fn is_image_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    IMAGE_EXT.iter().any(|e| lower.ends_with(e))
}

/// Expands a file token from an agent's final answer (`file://...`, `/...`, or `~/...`)
/// into an absolute path string.
fn expand_answer_path(token: &str, home: Option<&str>) -> Option<String> {
    if let Some(p) = file_url_path(token) {
        Some(p)
    } else if token.starts_with('/') {
        Some(token.to_string())
    } else if let Some(rest) = token.strip_prefix("~/") {
        let h = home?.trim_end_matches('/');
        if h.is_empty() {
            return None;
        }
        Some(format!("{h}/{rest}"))
    } else {
        None
    }
}

/// Extracts an absolute path from a `file://` URL (`file:///path/to/file#L10-L20` or
/// `file://localhost/path/to/file`), dropping any `#fragment` or `?query` and percent-decoding.
pub fn file_url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = rest.split(['#', '?']).next().unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    Some(percent_decode(path))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
