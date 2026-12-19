//! Link and file artifacts as readable rows: a title from the URL or path, where it comes
//! from, and a neutral badge (host initial or file extension).

use super::*;

/// What a link or file row shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Preview {
    pub title: String,
    /// host, repo or directory
    pub source: String,
    /// "G" for a host, "md" for a file
    pub badge: String,
    /// the title is an identifier (file name, hash): mono
    pub mono: bool,
}

/// A link (`http…`) or a file (`file://…`) artifact; None for anything else.
pub(super) fn describe(url: &str, project: &str) -> Option<Preview> {
    if let Some(path) = url.strip_prefix("file://") {
        return Some(file(path, project));
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.strip_prefix("www.").unwrap_or(host);
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let badge = host
        .chars()
        .next()
        .map_or(String::new(), |c| c.to_uppercase().collect());
    if host == "github.com" && segs.len() >= 2 {
        let repo = format!("{}/{}", segs[0], segs[1]);
        let (title, mono) = match segs.get(2..).unwrap_or_default() {
            ["commit", sha, ..] => (format!("Commit {}", &sha[..sha.len().min(7)]), false),
            ["actions", "runs", id, ..] => (format!("Actions run {id}"), false),
            ["blob" | "tree", _, .., last] => (last.to_string(), true),
            ["compare", spec, ..] => (format!("Compare {spec}"), false),
            [] => (repo.clone(), true),
            other => (words(other.last().copied().unwrap_or_default()), false),
        };
        return Some(Preview {
            title,
            source: repo,
            badge,
            mono,
        });
    }
    let title = match segs.as_slice() {
        [] => host.to_string(),
        [.., kind, n] if n.bytes().all(|b| b.is_ascii_digit()) => {
            // "issues" → "Issue"; "status" and "address" stay
            let one = match kind.strip_suffix('s') {
                Some(k) if !k.ends_with('s') && !k.ends_with('u') => k,
                _ => kind,
            };
            format!("{} #{n}", words(one))
        }
        [.., last] => words(last),
    };
    Some(Preview {
        title,
        source: host.to_string(),
        badge,
        mono: false,
    })
}

/// A file: its name, and its directory relative to the project or `~`.
fn file(path: &str, project: &str) -> Preview {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 4)
        .unwrap_or("");
    let source = place(dir, project);
    Preview {
        title: name.to_string(),
        source,
        badge: if ext.is_empty() {
            "—".into()
        } else {
            ext.into()
        },
        mono: true,
    }
}

/// Where a directory is, read by a person: Claude's scratchpad, a worktree by its name, the
/// project, or `~`.
fn place(dir: &str, project: &str) -> String {
    if dir.starts_with("/tmp/claude-") {
        if let Some(i) = dir.find("/scratchpad") {
            return dir[i + 1..].to_string();
        }
    }
    for mark in ["/.claude/worktrees/", "/.worktrees/"] {
        if let Some(i) = dir.find(mark) {
            let rest = &dir[i + mark.len()..];
            let (name, inner) = rest.split_once('/').unwrap_or((rest, ""));
            return match inner {
                "" => name.to_string(),
                _ => format!("{name} · {inner}"),
            };
        }
    }
    match dir.strip_prefix(project) {
        Some("") => ".".into(),
        Some(r) if r.starts_with('/') => format!(".{r}"),
        _ => super::super::tilde(dir),
    }
}

/// "22525-memory-leak-idle-sessions" → "Memory leak idle sessions".
fn words(seg: &str) -> String {
    let seg = seg.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-');
    let s: String = seg
        .chars()
        .map(|c| if c == '-' || c == '_' { ' ' } else { c })
        .collect();
    let mut c = s.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn ext_tint(ext: &str) -> Option<iced::Color> {
    match ext.to_ascii_lowercase().as_str() {
        "md" | "mdx" | "txt" | "rst" => Some(EXT_DOC),
        "rs" => Some(EXT_RUST),
        "ts" | "tsx" | "js" | "jsx" | "py" | "go" => Some(EXT_CODE),
        "json" | "toml" | "yaml" | "yml" | "sql" => Some(EXT_DATA),
        "sh" | "bash" | "zsh" | "nix" => Some(EXT_SHELL),
        "png" | "jpg" | "svg" | "webp" | "pdf" => Some(EXT_MEDIA),
        _ => None,
    }
}

/// A link or file as a row: a badge (the site's icon, else the host's initial or the file's
/// extension), the title, and where it comes from. A site icon sits on a borderless tile; a dark
/// silhouette (GitHub's octocat) gets a softened light tile (`FAVICON_LIGHT`), and file
/// extensions carry a subtle category tint.
pub(super) fn row<'a>(
    v: &Preview,
    icon: Option<&crate::app::favicon::Icon>,
    url: &str,
    node: &crate::NodeId,
) -> El<'a> {
    let is_file = url.starts_with("file://");
    let (inner, bg): (El<'a>, iced::Color) = match icon {
        Some(i) => (
            iced::widget::image(i.handle.clone())
                .width(ICON_S)
                .height(ICON_S)
                .into(),
            if i.dark { FAVICON_LIGHT } else { OVERLAY },
        ),
        None if is_file => match ext_tint(&v.badge) {
            Some(tc) => (
                t(v.badge.clone(), T_CAP, tc).font(MONO).into(),
                iced::Color { a: 0.12, ..tc },
            ),
            None => (t(v.badge.clone(), T_CAP, FG_2).font(MONO).into(), OVERLAY),
        },
        None => (semi(v.badge.clone(), T_CAP, FG_2).into(), OVERLAY),
    };
    let badge = boxed(
        container(inner).center_x(BADGE).center_y(BADGE),
        bg,
        iced::Color::TRANSPARENT,
        R_M,
    );
    let font = if v.mono { MONO } else { SANS };
    list_row_w(
        BADGE,
        badge.into(),
        fit(v.title.clone(), T_BODY, FG, font),
        Some(fit(v.source.clone(), T_META, FG_3, MONO)),
        // a node's file is not on this machine: fetched over ssh, no folder to show
        match is_file && !node.is_local() {
            true => space::horizontal().width(0).into(),
            false => folder_btn(url),
        },
        artifact_open_msg(node, url),
    )
}

/// Parses a `#L<1-based>` (or `#L<start>-L<end>`) fragment into a 0-based editor line index.
fn parse_file_url_line(url: &str) -> Option<usize> {
    let frag = url.split_once('#')?.1;
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    let end = rest.bytes().take_while(u8::is_ascii_digit).count();
    let one_based: usize = rest[..end].parse().ok()?;
    one_based.checked_sub(1)
}

/// Routes text file artifacts (`file://...`) to the built-in editor in an auxiliary window;
/// non-text files and web URLs open via the OS handler.
fn artifact_open_msg(node: &crate::NodeId, url: &str) -> Msg {
    if let Some(path) = protoagent_core::extract::file_url_path(url) {
        if protoagent_ui_lib::files_model::is_text_artifact_path(&path) {
            return Msg::Files(crate::FilesMsg::Editor(
                crate::app::EditorMsg::OpenInWindow {
                    node: node.clone(),
                    path,
                    line: parse_file_url_line(url),
                },
            ));
        }
    }
    Msg::Window(WindowMsg::open_on(node, url.to_string()))
}

/// A file artifact: a button that opens its folder in the file manager.
fn folder_btn<'a>(url: &str) -> El<'a> {
    let dir = url
        .strip_prefix("file://")
        .and_then(|f| std::path::Path::new(f).parent());
    match dir {
        Some(d) => icon_btn_s(
            ICON_FOLDER,
            Kind::Quiet,
            Msg::Window(WindowMsg::OpenUrl(format!("file://{}", d.display()))),
        )
        .into(),
        None => space::horizontal().width(0).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_reads_links_and_files() {
        let d = |u: &str| describe(u, "/home/mike/p").map(|p| (p.title, p.source, p.badge));
        let s = |a: &str, b: &str, c: &str| Some((a.into(), b.into(), c.into()));
        assert_eq!(
            d("https://github.com/Cancore-io/CAEF/commit/5278ea83f"),
            s("Commit 5278ea8", "Cancore-io/CAEF", "G")
        );
        assert_eq!(
            d("https://github.com/o/r/actions/runs/42"),
            s("Actions run 42", "o/r", "G")
        );
        assert_eq!(
            d("https://claudeissues.com/issue/22525-memory-leak-idle"),
            s("Memory leak idle", "claudeissues.com", "C")
        );
        assert_eq!(
            d("https://upd.dev/warpdotdev/warp/issues/8569"),
            s("Issue #8569", "upd.dev", "U")
        );
        assert_eq!(
            d("file:///home/mike/p/.claude/agents/coder.md"),
            s("coder.md", "./.claude/agents", "md")
        );
        assert_eq!(
            d("file:///tmp/claude-1000/-home-p/0dd5/scratchpad/tl/a.md").map(|x| x.1),
            Some("scratchpad/tl".into())
        );
        assert_eq!(
            d("file:///home/mike/p/CAEF/.worktrees/can-1/scripts/lib/x.sh").map(|x| x.1),
            Some("can-1 · scripts/lib".into())
        );
        assert_eq!(
            d("https://x.com/a/status/188").map(|x| x.0),
            Some("Status #188".into())
        );
        assert_eq!(d("todo: x"), None);
    }

    #[test]
    fn parse_file_url_line_extracts_zero_based_line() {
        assert_eq!(parse_file_url_line("file:///a/b.rs#L1"), Some(0));
        assert_eq!(parse_file_url_line("file:///a/b.rs#L42"), Some(41));
        assert_eq!(parse_file_url_line("file:///a/b.rs#L15-L20"), Some(14));
        assert_eq!(parse_file_url_line("file:///a/b.rs#L0"), None);
        assert_eq!(parse_file_url_line("file:///a/b.rs"), None);
    }

    #[test]
    fn artifact_open_msg_routes_text_files_to_editor_window() {
        let local = crate::NodeId::local();
        let remote = crate::NodeId::new("gpu");

        assert!(matches!(
            artifact_open_msg(&local, "file:///work/src/main.rs#L12"),
            Msg::Files(crate::FilesMsg::Editor(crate::app::EditorMsg::OpenInWindow {
                node,
                path,
                line: Some(11),
            })) if node.is_local() && path == "/work/src/main.rs"
        ));

        assert!(matches!(
            artifact_open_msg(&remote, "file:///srv/docs/README.md"),
            Msg::Files(crate::FilesMsg::Editor(crate::app::EditorMsg::OpenInWindow {
                node,
                path,
                line: None,
            })) if node == remote && path == "/srv/docs/README.md"
        ));

        assert!(matches!(
            artifact_open_msg(&local, "file:///work/report.pdf"),
            Msg::Window(WindowMsg::OpenUrl(p)) if p == "/work/report.pdf"
        ));

        assert!(matches!(
            artifact_open_msg(&remote, "file:///srv/shot.png"),
            Msg::Window(WindowMsg::OpenRemote(n, p)) if n == remote && p == "/srv/shot.png"
        ));

        assert!(matches!(
            artifact_open_msg(&local, "https://github.com/o/r"),
            Msg::Window(WindowMsg::OpenUrl(u)) if u == "https://github.com/o/r"
        ));
    }
}
