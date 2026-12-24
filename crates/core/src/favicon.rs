//! Site icons for link artifacts: `https://<host>/favicon.ico`, else the `<link rel="icon">`
//! of the host's home page, asked of the site itself (no third-party icon service). Kept in
//! `<home>/favicons/<host>`; an empty file marks a host without an icon, asked again after
//! `MISS_TTL`. Blocking: call off the UI thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// A host with no icon is asked again after a day.
const MISS_TTL: Duration = Duration::from_secs(24 * 3600);
/// Bigger answers are not icons.
const MAX_BYTES: u64 = 512 * 1024;

fn path(home: &Path, host: &str) -> Option<PathBuf> {
    // the host names a file: letters, digits, '.', '-' only
    let ok = !host.is_empty()
        && !host.starts_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then(|| home.join("favicons").join(host))
}

/// Normalizes a GitHub login for cache lookup and avatar URL fetching (`linear[bot]` → `linear`).
pub fn avatar_key(login: &str) -> Option<String> {
    let trimmed = login.trim();
    let base = trimmed.strip_suffix("[bot]").unwrap_or(trimmed);
    let norm = base.to_ascii_lowercase();
    let ok = !norm.is_empty()
        && norm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then_some(norm)
}

fn avatar_path(home: &Path, login: &str) -> Option<PathBuf> {
    let key = avatar_key(login)?;
    Some(home.join("avatars").join(key))
}

/// GitHub avatar PNG bytes for `login` (64 px), from `<home>/avatars/<login>` or the network;
/// None when unreachable or missing. An empty cache file marks a miss until `MISS_TTL` expires.
pub fn github_avatar(home: &Path, login: &str) -> Option<Vec<u8>> {
    let key = avatar_key(login)?;
    let file = avatar_path(home, &key)?;
    if let Ok(meta) = std::fs::metadata(&file) {
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age < MISS_TTL);
        if meta.len() > 0 {
            return std::fs::read(&file).ok();
        }
        if fresh {
            return None;
        }
    }
    let url = format!("https://github.com/{key}.png?size=64");
    let got = body(&url)
        .filter(|(kind, b)| !b.is_empty() && !kind.starts_with("text/"))
        .map(|(_, b)| b);
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = crate::paths::atomic_write(&file, got.as_deref().unwrap_or_default());
    got
}

/// The icon of `host` as the site serves it (ICO, PNG, …), from the disk cache or the
/// network; None when the site has none or is unreachable.
pub fn get(home: &Path, host: &str) -> Option<Vec<u8>> {
    let file = path(home, host)?;
    if let Ok(meta) = std::fs::metadata(&file) {
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age < MISS_TTL);
        if meta.len() > 0 {
            return std::fs::read(&file).ok();
        }
        if fresh {
            return None;
        }
    }
    let got = fetch(host);
    // a write failure only means asking again next time
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = crate::paths::atomic_write(&file, got.as_deref().unwrap_or_default());
    got
}

fn agent() -> &'static ureq::Agent {
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .user_agent("protoagent")
            .build()
            .into()
    });
    &AGENT
}

/// The body of a 200 answer up to `MAX_BYTES`, with its content type.
fn body(url: &str) -> Option<(String, Vec<u8>)> {
    let mut resp = agent().get(url).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let kind = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_BYTES)
        .read_to_vec()
        .ok()?;
    Some((kind, bytes))
}

fn fetch(host: &str) -> Option<Vec<u8>> {
    let icon =
        |url: &str| body(url).filter(|(kind, b)| !b.is_empty() && !kind.starts_with("text/"));
    if let Some((_, b)) = icon(&format!("https://{host}/favicon.ico")) {
        return Some(b);
    }
    let (_, html) = body(&format!("https://{host}/"))?;
    let href = icon_href(&String::from_utf8_lossy(&html))?;
    icon(&absolute(host, &href)).map(|(_, b)| b)
}

/// The `href` of the first `<link rel="…icon…">` of a page; SVG icons are skipped (not drawn
/// as images).
pub fn icon_href(html: &str) -> Option<String> {
    static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?is)<link\b[^>]*>").expect("static regex compiles")
    });
    static ATTR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?is)\b(rel|href)\s*=\s*["']([^"']*)["']"#)
            .expect("static regex compiles")
    });
    LINK.find_iter(html).find_map(|tag| {
        let (mut rel, mut href) = ("", "");
        for c in ATTR.captures_iter(tag.as_str()) {
            let v = c.get(2).map_or("", |m| m.as_str());
            match c[1].to_ascii_lowercase().as_str() {
                "rel" => rel = v,
                _ => href = v,
            }
        }
        let is_icon = rel
            .split_ascii_whitespace()
            .any(|r| r.eq_ignore_ascii_case("icon") || r.eq_ignore_ascii_case("apple-touch-icon"));
        (is_icon && !href.is_empty() && !href.to_ascii_lowercase().ends_with(".svg"))
            .then(|| href.replace("&amp;", "&"))
    })
}

fn absolute(host: &str, href: &str) -> String {
    if href.starts_with("https://") || href.starts_with("http://") {
        href.to_string()
    } else if let Some(rest) = href.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        format!("https://{host}/{}", href.trim_start_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_href_takes_the_first_raster_icon() {
        let html = r#"<head><link rel="stylesheet" href="a.css">
            <link rel="icon" type="image/svg+xml" href="/i.svg">
            <LINK HREF="/static/fav.png?v=1&amp;x=2" REL="shortcut icon"></head>"#;
        assert_eq!(icon_href(html).as_deref(), Some("/static/fav.png?v=1&x=2"));
        assert_eq!(icon_href("<link rel=\"stylesheet\" href=\"a\">"), None);
    }

    #[test]
    fn absolute_resolves_relative_hrefs() {
        assert_eq!(absolute("a.io", "/f.png"), "https://a.io/f.png");
        assert_eq!(absolute("a.io", "//cdn.io/f.png"), "https://cdn.io/f.png");
        assert_eq!(absolute("a.io", "https://b.io/f"), "https://b.io/f");
    }

    #[test]
    fn a_host_that_is_not_a_file_name_is_refused() {
        let home = Path::new("/h");
        assert!(path(home, "../etc").is_none());
        assert!(path(home, "a/b").is_none());
        assert_eq!(
            path(home, "github.com"),
            Some(PathBuf::from("/h/favicons/github.com"))
        );
    }

    #[test]
    fn avatar_key_and_path_normalize_and_reject_traversal() {
        let home = Path::new("/h");
        assert_eq!(avatar_key("MikeShukshin").as_deref(), Some("mikeshukshin"));
        assert_eq!(avatar_key("linear[bot]").as_deref(), Some("linear"));
        assert_eq!(avatar_key("my_org-1").as_deref(), Some("my_org-1"));
        assert!(avatar_key("").is_none());
        assert!(avatar_key("../etc").is_none());
        assert!(avatar_key("a/b").is_none());
        assert!(avatar_key("foo.bar").is_none());
        assert_eq!(
            avatar_path(home, "linear[bot]"),
            Some(PathBuf::from("/h/avatars/linear"))
        );
    }
}
