use super::*;
use protoagent_protocol::FileKind;

fn file(dir: &str, name: &str, size: u64, mtime_ms: i64) -> FileEntry {
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    FileEntry {
        name: name.into(),
        path: format!("{dir}/{name}"),
        kind: FileKind::File,
        size,
        mode: 0o100644,
        mtime_ms,
        ext,
        hidden: name.starts_with('.'),
        symlink_target: None,
        symlink_broken: None,
        symlink_is_dir: None,
    }
}

fn dir_entry(parent: &str, name: &str) -> FileEntry {
    FileEntry {
        name: name.into(),
        path: format!("{parent}/{name}"),
        kind: FileKind::Dir,
        size: 0,
        mode: 0o040755,
        mtime_ms: 100,
        ext: String::new(),
        hidden: name.starts_with('.'),
        symlink_target: None,
        symlink_broken: None,
        symlink_is_dir: None,
    }
}

fn listing(path: &str, entries: Vec<FileEntry>, total: u32, truncated: bool) -> FileListing {
    FileListing {
        path: path.into(),
        parent: Path::new(path).parent().map(|p| p.to_string_lossy().into()),
        entries,
        total,
        truncated,
    }
}

#[test]
fn stale_generation_responses_are_dropped() {
    let mut m = FileBrowserModel::new("/proj");
    let g1 = m.begin_load("/proj", true);
    let g2 = m.begin_load("/proj", true);
    assert!(!m.apply_listing("/proj", g1, false, listing("/proj", vec![], 0, false)));
    assert!(m.apply_listing(
        "/proj",
        g2,
        false,
        listing("/proj", vec![file("/proj", "a.rs", 10, 1)], 1, false)
    ));
    assert_eq!(m.visible_entries("/proj").len(), 1);
}

#[test]
fn sorting_filtering_and_hidden_toggle() {
    let mut m = FileBrowserModel::new("/proj");
    let g = m.begin_load("/proj", true);
    m.apply_listing(
        "/proj",
        g,
        false,
        listing(
            "/proj",
            vec![
                file("/proj", "z.txt", 50, 200),
                file("/proj", "a.rs", 500, 100),
                file("/proj", ".env", 10, 300),
                dir_entry("/proj", "src"),
            ],
            4,
            false,
        ),
    );
    // default: dirs first, hidden excluded, name asc
    let names: Vec<&str> = m
        .visible_entries("/proj")
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["src", "a.rs", "z.txt"]);

    m.show_hidden = true;
    let names: Vec<&str> = m
        .visible_entries("/proj")
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["src", ".env", "a.rs", "z.txt"]);

    // sort by size desc (default on switch to Size)
    m.sort.toggle(SortBy::Size);
    let names: Vec<&str> = m
        .visible_entries("/proj")
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["src", "a.rs", "z.txt", ".env"]);

    // filter substring
    m.filter = "RS".into();
    let names: Vec<&str> = m
        .visible_entries("/proj")
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["a.rs"]);
}

#[test]
fn selection_single_toggle_and_range() {
    let mut m = FileBrowserModel::new("/proj");
    let order: Vec<String> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| format!("/proj/{n}"))
        .collect();
    m.select("/proj/b", SelectMode::Single, &order);
    assert_eq!(m.action_paths("/proj/b"), vec!["/proj/b"]);

    m.select("/proj/d", SelectMode::Range, &order);
    assert_eq!(
        m.action_paths("/proj/c"),
        vec!["/proj/b", "/proj/c", "/proj/d"]
    );

    m.select("/proj/c", SelectMode::Toggle, &order);
    assert_eq!(m.action_paths("/proj/b"), vec!["/proj/b", "/proj/d"]);
    // acting on an unselected item targets only that item
    assert_eq!(m.action_paths("/proj/a"), vec!["/proj/a"]);
}

#[test]
fn tree_rows_expand_and_flatten_with_depth() {
    let mut m = FileBrowserModel::new("/proj");
    let g1 = m.begin_load("/proj", true);
    m.apply_listing(
        "/proj",
        g1,
        false,
        listing(
            "/proj",
            vec![
                dir_entry("/proj", "src"),
                file("/proj", "Cargo.toml", 20, 1),
            ],
            2,
            false,
        ),
    );
    assert!(m.toggle_expand("/proj/src"));
    let g2 = m.begin_load("/proj/src", true);
    m.apply_listing(
        "/proj/src",
        g2,
        false,
        listing(
            "/proj/src",
            vec![file("/proj/src", "lib.rs", 30, 1)],
            1,
            false,
        ),
    );
    let rows: Vec<(&str, u16)> = m
        .tree_rows()
        .iter()
        .map(|r| (r.entry.name.as_str(), r.depth))
        .collect();
    assert_eq!(rows, vec![("src", 0), ("lib.rs", 1), ("Cargo.toml", 0)]);
}

#[test]
fn dir_cache_evicts_lru_entries() {
    let mut cache = DirCache::with_capacity(2);
    cache.insert("/a".into(), DirState::Loading(LoadGen(1)));
    cache.insert("/b".into(), DirState::Loading(LoadGen(2)));
    cache.touch("/a");
    cache.insert("/c".into(), DirState::Loading(LoadGen(3)));
    assert!(cache.get("/a").is_some());
    assert!(cache.get("/b").is_none());
    assert!(cache.get("/c").is_some());
}

#[test]
fn columns_and_breadcrumbs_track_root_and_outside_paths() {
    let mut m = FileBrowserModel::new("/home/u/proj");
    m.navigate("/home/u/proj/crates/ui");
    assert_eq!(
        m.columns,
        vec![
            "/home/u/proj",
            "/home/u/proj/crates",
            "/home/u/proj/crates/ui"
        ]
    );
    let crumbs = m.breadcrumbs();
    let labels: Vec<&str> = crumbs.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, vec!["proj", "crates", "ui"]);

    // navigating above root switches chain to filesystem root
    m.navigate("/etc/ssh");
    assert_eq!(m.columns, vec!["/", "/etc", "/etc/ssh"]);
}

#[test]
fn append_page_deduplicates_and_updates_truncated() {
    let mut m = FileBrowserModel::new("/proj");
    let g1 = m.begin_load("/proj", true);
    m.apply_listing(
        "/proj",
        g1,
        false,
        listing("/proj", vec![file("/proj", "a.rs", 1, 1)], 2, true),
    );
    let g2 = m.begin_load("/proj", false);
    m.apply_listing(
        "/proj",
        g2,
        true,
        listing(
            "/proj",
            vec![file("/proj", "a.rs", 1, 1), file("/proj", "b.rs", 2, 2)],
            2,
            false,
        ),
    );
    let dir = m.cache.get_ready("/proj").unwrap();
    assert_eq!(dir.entries.len(), 2);
    assert!(!dir.truncated);
}

#[test]
fn syntax_binary_and_relative_path_helpers() {
    assert_eq!(syntax_for_path("/repo/Cargo.toml"), "toml");
    assert_eq!(syntax_for_path("/repo/Cargo.lock"), "toml");
    assert_eq!(syntax_for_path("/repo/Dockerfile"), "dockerfile");
    assert_eq!(syntax_for_path("/repo/Dockerfile.prod"), "dockerfile");
    assert_eq!(syntax_for_path("/repo/.env.local"), "sh");
    assert_eq!(syntax_for_path("/repo/config.yaml"), "yaml");
    assert_eq!(syntax_for_path("/repo/app.tsx"), "tsx");
    assert_eq!(syntax_for_path("/repo/flake.nix"), "nix");
    assert_eq!(syntax_for_path("/repo/README.md"), "md");
    assert_eq!(syntax_for_path("/repo/notes.unknown"), "txt");

    assert!(is_markdown_ext("md"));
    assert!(is_markdown_ext("MDX"));
    assert!(!is_markdown_ext("rs"));

    assert!(!looks_binary(b"hello world\nutf8 text"));
    assert!(looks_binary(b"png\x00binary"));

    assert_eq!(
        resolve_relative_path("/work/docs/README.md", "./arch.png"),
        Some("/work/docs/arch.png".into())
    );
    assert_eq!(
        resolve_relative_path("/work/docs/README.md", "../Cargo.toml#L10"),
        Some("/work/Cargo.toml".into())
    );
    assert_eq!(
        resolve_relative_path("/work/docs/README.md", "https://example.com"),
        None
    );
    assert_eq!(
        resolve_relative_path("/work/docs/README.md", "#section"),
        None
    );
}

#[test]
fn text_artifact_path_classification() {
    for p in [
        "/repo/src/main.rs",
        "/repo/web/app.ts",
        "/repo/README.md",
        "/repo/Cargo.toml",
        "/repo/config.json",
        "/repo/.env",
        "/repo/.env.local",
        "/repo/notes.txt",
        "/repo/run.log",
        "/repo/Makefile",
        "/repo/README",
        "/repo/Dockerfile",
    ] {
        assert!(is_text_artifact_path(p), "expected text artifact: {p}");
    }
    for p in [
        "/repo/report.pdf",
        "/repo/shot.png",
        "/repo/photo.jpg",
        "/repo/diagram.svg",
        "/repo/archive.zip",
        "/repo/demo.mp4",
        "/repo/target/release/mybin",
    ] {
        assert!(!is_text_artifact_path(p), "expected non-text artifact: {p}");
    }
}
