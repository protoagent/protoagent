use super::*;

/// The browser's tab in a group beside a session's: the rail's Files row shows its group.
#[test]
fn files_browser_split() {
    let mut app = live(Screen::Home);
    let (p, s) = busiest(&app);
    let _ = app.handle(Msg::Session(SessionMsg::OpenTerminal {
        project: p.clone(),
        session: s.clone(),
    }));
    for t in app.ws.terms.values_mut() {
        t.conn = termworker::Conn::Connected;
    }
    let (pane, _) = app.ws.locate(&s).expect("s is open");
    let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
    let files = SessionKey::files();
    assert_eq!(app.screen, Screen::Terminal);
    assert!(
        !app.ws.terms.contains_key(&files),
        "the browser's tab has no terminal"
    );
    // into its own group on the right, like any tab
    let _ = app.handle(Msg::Pane(PaneMsg::TabPress(pane, 1)));
    let _ = app.handle(Msg::Pane(PaneMsg::Drop(
        pane,
        crate::workspace::Zone::Right,
    )));
    assert_eq!(
        app.ws.all_panes().len(),
        2,
        "the browser has a group of its own"
    );
    files_listing(&mut app);
    check("files-browser-split", &app);
}

/// The browser's tab alone, with a fleet: a Files row under each node in the rail, the
/// shown node's selected, and the node picker in the toolbar.
#[test]
fn files_screen() {
    use protoagent_core::client::nodes::{Node, NodeState};
    let mut app = live(Screen::Home);
    app.fl.fleet.nodes.push(fleet::Remote {
        node: Node {
            id: "gpu".into(),
            host: "192.168.31.63".into(),
            socket: "/s".into(),
            ..Default::default()
        },
        state: NodeState::Connected,
        latency_ms: 0,
        machine: None,
        seen: 0,
        busy: false,
        last_polled: None,
        last_machine_rev: None,
    });
    app.nodes.entry(NodeId::new("gpu")).or_default();
    let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
    files_listing(&mut app);
    check("files-screen", &app);
}

/// Closing the browser's tab leaves the workspace; it is saved and restored like a tab.
#[test]
fn files_tab_closes_and_restores() {
    let mut app = live(Screen::Home);
    let _ = app.handle(Msg::Files(FilesMsg::Toggle));
    let files = SessionKey::files();
    assert!(app.ws.locate(&files).is_some());
    let saved = app.ws.save();
    let mut again = crate::Workspace::default();
    again.restore(&saved, 0, |_, _, _| false, || workspace::Win::Main);
    assert!(
        again.locate(&files).is_some(),
        "restored without a valid session"
    );
    let _ = app.handle(Msg::Files(FilesMsg::Toggle));
    assert!(app.ws.locate(&files).is_none());
    assert_ne!(app.screen, Screen::Terminal);
}

/// A loaded listing of `/work/protoagent` with `Cargo.toml` selected.
fn files_listing(app: &mut App) {
    use protoagent_protocol::{FileEntry, FileKind, FileListing};
    app.files.model = protoagent_ui_lib::files_model::FileBrowserModel::new("/work/protoagent");
    let g = app.files.model.begin_load("/work/protoagent", true);
    app.files.model.apply_listing(
        "/work/protoagent",
        g,
        false,
        FileListing {
            path: "/work/protoagent".into(),
            parent: Some("/work".into()),
            total: 5,
            truncated: false,
            entries: vec![
                FileEntry {
                    name: "crates".into(),
                    path: "/work/protoagent/crates".into(),
                    kind: FileKind::Dir,
                    size: 0,
                    mode: 0o040755,
                    mtime_ms: 1_765_400_000_000,
                    ext: String::new(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
                FileEntry {
                    name: "Cargo.toml".into(),
                    path: "/work/protoagent/Cargo.toml".into(),
                    kind: FileKind::File,
                    size: 916,
                    mode: 0o100644,
                    mtime_ms: 1_765_410_000_000,
                    ext: "toml".into(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
                FileEntry {
                    name: "README.md".into(),
                    path: "/work/protoagent/README.md".into(),
                    kind: FileKind::File,
                    size: 12_905,
                    mode: 0o100644,
                    mtime_ms: 1_765_420_000_000,
                    ext: "md".into(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
                FileEntry {
                    name: "logo.png".into(),
                    path: "/work/protoagent/logo.png".into(),
                    kind: FileKind::File,
                    size: 48_128,
                    mode: 0o100644,
                    mtime_ms: 1_765_430_000_000,
                    ext: "png".into(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
                FileEntry {
                    name: "current".into(),
                    path: "/work/protoagent/current".into(),
                    kind: FileKind::Symlink,
                    size: 12,
                    mode: 0o120777,
                    mtime_ms: 1_765_440_000_000,
                    ext: String::new(),
                    hidden: false,
                    symlink_target: Some("crates/ui".into()),
                    symlink_broken: Some(false),
                    symlink_is_dir: Some(true),
                },
            ],
        },
    );
    app.files
        .model
        .selection
        .insert("/work/protoagent/Cargo.toml".into());
}

/// Opening code and Markdown files inside the Files tab: edit tracking, dirty-close guard,
/// live Markdown split preview, and visual snapshot.
#[test]
fn files_editor_tabs_dirty_guard_and_markdown_split() {
    use crate::app::{EditorMsg, TabBody};
    use protoagent_ui_lib::files_model::MdMode;
    let _focus = crate::app::lock_editor_focus();

    let mut app = live(Screen::Home);
    let _ = app.handle(Msg::Files(FilesMsg::OpenNode(NodeId::local())));
    files_listing(&mut app);

    let _ = app.handle(Msg::Files(FilesMsg::OpenEntry(
        "/work/protoagent/Cargo.toml".into(),
    )));
    assert_eq!(app.files.editor.tabs.len(), 1);
    let key = app.files.editor.tabs[0].key.clone();
    let gen = app.files.editor.tabs[0].gen;
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
        key,
        gen,
        edit: false,
        res: Ok(crate::app::LoadedFile::Text {
            text: "[workspace]\nmembers = [\"crates/*\"]\n".into(),
            mtime_ms: Some(1_765_400_000_000),
            size: 33,
            can_write: true,
        }),
    })));
    assert!(!app.files.editor.tabs[0].is_dirty());

    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Event(
        iced_code_editor::Message::Paste("# comment\n".into()),
    ))));
    assert!(app.files.editor.tabs[0].is_dirty());
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::CloseTab(0))));
    assert_eq!(app.files.editor.confirm_close, Some(0));
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::CancelClose)));

    let _ = app.handle(Msg::Files(FilesMsg::OpenEntry(
        "/work/protoagent/README.md".into(),
    )));
    let md_key = app.files.editor.tabs[1].key.clone();
    let md_gen = app.files.editor.tabs[1].gen;
    let md_src = "# protoagent\n\nBuilt-in **editor** and `Markdown` preview.\n\n- [x] Syntax highlighting\n- [ ] Ship release\n\n| Feature | Status |\n| --- | --- |\n| Syntax | Ready |\n| Tables | Ready |\n\n```toml\n[package]\nname = \"protoagent\"\n```\n";
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
        key: md_key,
        gen: md_gen,
        edit: true,
        res: Ok(crate::app::LoadedFile::Text {
            text: md_src.into(),
            mtime_ms: Some(1_765_400_000_000),
            size: md_src.len() as u64,
            can_write: true,
        }),
    })));
    if let TabBody::Text(doc) = &app.files.editor.tabs[1].body {
        assert!(doc.is_markdown);
        assert_eq!(doc.md_mode, MdMode::Split);
        assert!(doc.md_doc.is_some());
    } else {
        panic!("expected Text tab body for README.md");
    }

    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Event(
        iced_code_editor::Message::Paste("## Live\n\n".into()),
    ))));
    let pending_md = app.files.editor.tabs[1].text_doc().map(|doc| {
        let key = app.files.editor.tabs[1].key.clone();
        let gen = doc.md_parse_gen();
        let src = doc.editor.content();
        (key, gen, src)
    });
    if let Some((key, gen, src)) = pending_md {
        let parsed = protoagent_ui_lib::components::MdDoc::parse(&src);
        let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::MdPreviewParsed {
            key,
            gen,
            src,
            doc: parsed,
        })));
    }
    if let TabBody::Text(doc) = &app.files.editor.tabs[1].body {
        let md = doc.md_doc.as_ref().expect("md_doc populated");
        assert!(matches!(
            md.blocks.first(),
            Some(protoagent_ui_lib::components::markdown::MdBlock::Heading { level: 2, .. })
        ));
    }

    check("files-editor-markdown-split", &app);

    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmDiscard(1))));
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::ConfirmDiscard(0))));
    assert!(!app.files.editor.has_tabs());
}

/// Opening a skill from Config shows the file viewer in Preview with `<- Config`, `Edit`,
/// a YAML frontmatter metadata card, and no file browser sidebar.
#[test]
fn files_open_skill_viewer() {
    use crate::app::{ConfigMsg, EditorMsg};
    use protoagent_ui_lib::files_model::MdMode;
    let _focus = crate::app::lock_editor_focus();

    let mut app = live(Screen::Home);
    let (proj_key, _) = busiest(&app);
    let _ = app.handle(Msg::Config(ConfigMsg::Open(proj_key)));
    app.layout.inspector_open = false;

    let path = "/work/protoagent/.claude/skills/rust-engineer/SKILL.md".to_string();
    let _ = app.handle(Msg::Config(ConfigMsg::OpenFile(
        NodeId::local(),
        path.clone(),
    )));
    assert!(!app.files.editor.sidebar_open);
    assert_eq!(
        app.files
            .editor
            .return_to
            .as_ref()
            .map(|r| r.label.as_str()),
        Some("Config")
    );
    let tab = app.files.editor.active_tab().expect("skill tab open");
    let key = tab.key.clone();
    let gen = tab.gen;
    let src = "---\nname: rust-engineer\ndescription: Writes, reviews, and debugs idiomatic Rust code for protoagent.\nlicense: MIT\n---\n\n# Rust Engineer\n\nSenior Rust engineer writing, reviewing, and debugging idiomatic Rust.\n\n## protoagent Rules\n\n- **Crate boundaries (`ARCH-01`):** `sys <- protocol <- core <- {daemon, cli, ui}`.\n- **Concurrency (`ARCH-02`):** `core` is synchronous (no `tokio`).\n";
    let _ = app.handle(Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
        key,
        gen,
        edit: false,
        res: Ok(crate::app::LoadedFile::Text {
            text: src.into(),
            mtime_ms: Some(1_765_400_000_000),
            size: src.len() as u64,
            can_write: true,
        }),
    })));
    assert_eq!(
        app.files
            .editor
            .active_tab()
            .and_then(|t| t.text_doc())
            .map(|d| d.md_mode),
        Some(MdMode::Preview)
    );
    check("files-open-skill-viewer", &app);
}
