//! File browser unit tests.

use super::*;

#[test]
fn thumb_cache_evicts_by_byte_budget() {
    let mut c = ThumbCache::default();
    let k1 = ThumbKey {
        node: NodeId::local(),
        path: "/a.png".into(),
        mtime_ms: 1,
    };
    let k2 = ThumbKey {
        node: NodeId::local(),
        path: "/b.png".into(),
        mtime_ms: 1,
    };
    c.insert(k1.clone(), None, MAX_THUMB_BYTES / 2 + 10);
    c.insert(k2.clone(), None, MAX_THUMB_BYTES / 2 + 10);
    assert!(c.get(&k1).is_none());
    assert!(c.get(&k2).is_some());
}

#[test]
fn file_drag_promotes_only_past_threshold() {
    let mut app = App::default();
    app.files.drag = FileDrag::Pending {
        origin: None,
        node: NodeId::local(),
        paths: vec!["/tmp/a.rs".into()],
    };
    let _ = app.handle_files(FilesMsg::Pointer(iced::Point::new(10.0, 10.0)));
    assert!(!app.files.drag.is_active());
    let _ = app.handle_files(FilesMsg::Pointer(iced::Point::new(13.0, 12.0)));
    assert!(!app.files.drag.is_active());
    let _ = app.handle_files(FilesMsg::Pointer(iced::Point::new(20.0, 10.0)));
    assert!(app.files.drag.is_active());
    let _ = app.handle_files(FilesMsg::CancelDrag);
    assert!(app.files.drag.is_idle());
}

#[test]
fn step_moves_selection_across_visible_entries() {
    use protoagent_protocol::{FileEntry, FileKind, FileListing};
    let mut app = App::default();
    app.files.model = FileBrowserModel::new("/proj");
    let g = app.files.model.begin_load("/proj", true);
    app.files.model.apply_listing(
        "/proj",
        g,
        false,
        FileListing {
            path: "/proj".into(),
            parent: Some("/".into()),
            total: 2,
            truncated: false,
            entries: vec![
                FileEntry {
                    name: "a.rs".into(),
                    path: "/proj/a.rs".into(),
                    kind: FileKind::File,
                    size: 10,
                    mode: 0o100644,
                    mtime_ms: 1,
                    ext: "rs".into(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
                FileEntry {
                    name: "b.rs".into(),
                    path: "/proj/b.rs".into(),
                    kind: FileKind::File,
                    size: 20,
                    mode: 0o100644,
                    mtime_ms: 2,
                    ext: "rs".into(),
                    hidden: false,
                    symlink_target: None,
                    symlink_broken: None,
                    symlink_is_dir: None,
                },
            ],
        },
    );
    let _ = app.handle_files(FilesMsg::Step(1));
    assert!(app.files.model.selection.contains("/proj/a.rs"));
    let _ = app.handle_files(FilesMsg::Step(1));
    assert!(app.files.model.selection.contains("/proj/b.rs"));
    assert!(!app.files.model.selection.contains("/proj/a.rs"));
    let _ = app.handle_files(FilesMsg::Step(-1));
    assert!(app.files.model.selection.contains("/proj/a.rs"));
}

fn load_text_tab(
    _focus: &std::sync::MutexGuard<'static, ()>,
    app: &mut App,
    path: &str,
    text: &str,
    edit: bool,
) {
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Open {
        path: path.into(),
        edit,
    }));
    let idx = app.files.editor.active.expect("tab opened");
    let key = app.files.editor.tabs[idx].key.clone();
    let gen = app.files.editor.tabs[idx].gen;
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key,
        gen,
        edit,
        res: Ok(LoadedFile::Text {
            text: text.into(),
            mtime_ms: Some(1_700_000_000_000),
            size: text.len() as u64,
            can_write: true,
        }),
    }));
}

#[test]
fn editor_divider_clamps_sidebar_and_split_ratio() {
    let mut app = App::default();
    app.layout.window_w = 1440.0;

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerDrag(Some(
        EditorDivider::Sidebar,
    ))));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerMove(iced::Point::new(
        300.0, 0.0,
    ))));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerMove(iced::Point::new(
        350.0, 0.0,
    ))));
    assert!((app.files.editor.sidebar_w - 330.0).abs() < 0.5);

    // Extreme drag clamps cleanly to [MIN_SIDEBAR_W, MAX_SIDEBAR_W]
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerMove(iced::Point::new(
        2000.0, 0.0,
    ))));
    assert!((app.files.editor.sidebar_w - MAX_SIDEBAR_W).abs() < 0.5);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerDrag(None)));
    assert_eq!(app.files.editor.dragging_divider, None);

    // Split ratio clamps to [0.25, 0.75]
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerDrag(Some(
        EditorDivider::MdSplit,
    ))));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerMove(iced::Point::new(
        500.0, 0.0,
    ))));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DividerMove(iced::Point::new(
        5000.0, 0.0,
    ))));
    assert!((app.files.editor.md_split_ratio - 0.75).abs() < 0.01);
}

#[test]
fn editor_syncs_rename_delete_external_conflict_and_dirty_workspace_close() {
    let _focus = lock_editor_focus();
    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/proj/cfg.json", "{\"a\": }", false);

    // Live JSON validation attaches a diagnostic immediately
    let doc = app.files.editor.tabs[0].text_doc().expect("text doc");
    assert_eq!(doc.diagnostics.len(), 1);

    // Renaming updates path, display name, syntax, and diagnostics
    let _ = app.handle_files(FilesMsg::Mutated {
        res: Ok("renamed".into()),
        effect: MutationEffect::Renamed {
            node: NodeId::local(),
            from: "/proj/cfg.json".into(),
            to: "/proj/notes.txt".into(),
        },
    });
    assert_eq!(app.files.editor.tabs[0].key.path, "/proj/notes.txt");
    assert_eq!(app.files.editor.tabs[0].name, "notes.txt");
    assert!(app.files.editor.tabs[0]
        .text_doc()
        .expect("doc")
        .diagnostics
        .is_empty());

    // Edit makes tab dirty -> closing Files workspace asks confirmation
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(
        iced_code_editor::Message::Paste("hello".into()),
    )));
    assert!(app.files.editor.is_any_dirty());
    let _ = app.handle_files(FilesMsg::Close);
    assert!(app.files.editor.confirm_close_all);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CancelCloseWorkspace));
    assert!(!app.files.editor.confirm_close_all);

    // External stat change on a dirty tab surfaces the conflict banner immediately
    let key = app.files.editor.tabs[0].key.clone();
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ExternalChecked {
        key: key.clone(),
        stat: ExternalStat::Entry(protoagent_protocol::FileEntry {
            name: "notes.txt".into(),
            path: "/proj/notes.txt".into(),
            kind: protoagent_protocol::FileKind::File,
            size: 10,
            mode: 0o100644,
            mtime_ms: 1_700_000_099_000,
            ext: "txt".into(),
            hidden: false,
            symlink_target: None,
            symlink_broken: None,
            symlink_is_dir: None,
        }),
    }));
    assert!(app.files.editor.tabs[0]
        .text_doc()
        .expect("doc")
        .conflict
        .is_some());

    // Deleting on disk marks the open tab as deleted
    let _ = app.handle_files(FilesMsg::Mutated {
        res: Ok("deleted".into()),
        effect: MutationEffect::Deleted {
            node: NodeId::local(),
            path: "/proj/notes.txt".into(),
        },
    });
    assert!(
        app.files.editor.tabs[0]
            .text_doc()
            .expect("doc")
            .deleted_on_disk
    );
}

#[test]
fn markdown_task_checkbox_toggle_and_tab_cycling_and_quick_open() {
    use protoagent_ui_lib::components::markdown::MdBlock;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/proj/a.rs", "fn main() {}\n", false);
    load_text_tab(
        &_focus,
        &mut app,
        "/proj/TODO.md",
        "# Plan\n\n- [ ] Ship editor\n- [x] Done\n",
        true,
    );
    assert_eq!(app.files.editor.active, Some(1));

    // Toggle the first task checkbox directly from rendered Markdown
    let task_range = {
        let md = app.files.editor.tabs[1]
            .text_doc()
            .and_then(|d| d.md_doc.as_ref())
            .expect("parsed md");
        let MdBlock::List { items, .. } = &md.blocks[1] else {
            panic!("expected list block");
        };
        items[0].task_range.clone().expect("task range")
    };
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ToggleMdTask(task_range)));
    let doc = app.files.editor.tabs[1].text_doc().expect("md doc");
    assert!(doc.is_dirty());
    assert!(doc.editor.content().contains("- [x] Ship editor"));

    // CycleTab wraps across open tabs
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CycleTab(1)));
    assert_eq!(app.files.editor.active, Some(0));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CycleTab(-1)));
    assert_eq!(app.files.editor.active, Some(1));

    // Command palette Quick Open surfaces open tabs under "Files" and focuses the Files tab
    let items = app.palette_items();
    assert!(items
        .iter()
        .any(|i| i.section == "Files" && i.label.contains("TODO.md")));

    app.screen = crate::Screen::Home;
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::SelectTab(0)));
    assert_eq!(app.screen, crate::Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
}

#[test]
fn git_diff_markers_conflict_diff_and_readonly_daemon_guard() {
    use protoagent_protocol::{GitFileDiffResult, GitLineChange, GitLineKind};
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(
        &_focus,
        &mut app,
        "/proj/lib.rs",
        "fn a() {}\nfn b() {}\n",
        false,
    );
    let key = app.files.editor.tabs[0].key.clone();

    // 1. GitDiffLoaded installs virtual text markers and toggles Git diff overlay
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::GitDiffLoaded {
        key: key.clone(),
        diff: Some(GitFileDiffResult {
            tracked: true,
            lines: vec![GitLineChange {
                line: 2,
                kind: GitLineKind::Modified,
            }],
            added: 0,
            modified: 1,
            deleted: 0,
            unified: "@@ -2,1 +2,1 @@\n-fn b() {}\n+fn b2() {}\n".into(),
            ..Default::default()
        }),
    }));
    let doc = app.files.editor.tabs[0].text_doc().unwrap();
    assert_eq!(doc.editor.virtual_text("git").len(), 1);
    assert_eq!(doc.editor.virtual_text("git")[0].line, 1);

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ShowGitDiff));
    let overlay = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .diff_view
        .as_ref()
        .expect("git diff overlay opened");
    assert!(!overlay.is_conflict);
    assert_eq!(overlay.mode, DiffViewMode::Unified);
    assert!(overlay.precomputed.lines.iter().any(|r| r.line.sign == '+'));

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::SetDiffMode(
        DiffViewMode::Split,
    )));
    assert_eq!(
        app.files.editor.tabs[0]
            .text_doc()
            .unwrap()
            .diff_view
            .as_ref()
            .unwrap()
            .mode,
        DiffViewMode::Split
    );

    // 2. ConflictDiffLoaded computes disk-vs-buffer diff overlay with word emphasis
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ConflictDiffLoaded {
        key: key.clone(),
        disk: Ok("fn a() {}\nfn disk_version() {}\n".into()),
    }));
    let overlay = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .diff_view
        .as_ref()
        .expect("conflict diff overlay");
    assert!(overlay.is_conflict);
    assert!(overlay
        .precomputed
        .lines
        .iter()
        .any(|r| r.line.text == "fn disk_version() {}"));

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseDiff));
    assert!(app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .diff_view
        .is_none());

    // 3. When daemon lacks write_file capability, Save fails locally without starting a write
    app.files.editor.tabs[0].text_doc_mut().unwrap().can_write = false;
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Save { force: false }));
    let doc = app.files.editor.tabs[0].text_doc().unwrap();
    assert!(!doc.saving);
    assert!(doc.save_error.is_some());
}

#[test]
fn project_quick_open_and_global_search_jump_to_line() {
    use protoagent_protocol::{FileSearchMatch, FindFilesResult, SearchFilesResult};
    let _focus = lock_editor_focus();

    let mut app = App::default();
    let _ = app.ensure_project_files(NodeId::local(), "/proj".into());
    let _ = app.handle_files(FilesMsg::ProjectFilesLoaded {
        node: NodeId::local(),
        root: "/proj".into(),
        res: Ok(FindFilesResult {
            root: "/proj".into(),
            files: vec!["src/main.rs".into(), "crates/ui/src/app.rs".into()],
            truncated: false,
        }),
    });

    app.palette.query = "ui app".into();
    let items = app.palette_items();
    assert!(items
        .iter()
        .any(|i| i.section == "Files" && i.label == "File: crates/ui/src/app.rs"));
    assert!(!items
        .iter()
        .any(|i| i.section == "Files" && i.label == "File: src/main.rs"));

    // Open project search & deliver hits
    let _ = app.handle_files(FilesMsg::OpenProjectSearch);
    assert!(app.files.search.open);
    let gen = app.files.search.gen;
    let _ = app.handle_files(FilesMsg::SearchLoaded {
        gen,
        res: Ok(SearchFilesResult {
            matches: vec![FileSearchMatch {
                path: "/proj/src/main.rs".into(),
                line: 3,
                col: 4,
                offset: 20,
                text: "    let target = 42;".into(),
            }],
            truncated: false,
        }),
    });
    assert_eq!(app.files.search.matches.len(), 1);

    // OpenAtLine sets pending_jump until Loaded completes, then moves cursor to (line, col)
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenAtLine {
        path: "/proj/src/main.rs".into(),
        line: 2,
        col: 4,
    }));
    let tab = app.files.editor.active_tab().unwrap();
    assert_eq!(tab.pending_jump, Some((2, 4)));
    let key = tab.key.clone();
    let tgen = tab.gen;
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key,
        gen: tgen,
        edit: true,
        res: Ok(LoadedFile::Text {
            text: "fn a() {}\nfn b() {}\n    let target = 42;\n".into(),
            mtime_ms: Some(1),
            size: 42,
            can_write: true,
        }),
    }));
    let tab = app.files.editor.active_tab().unwrap();
    assert_eq!(tab.pending_jump, None);
    let (ln, col) = tab.text_doc().unwrap().editor.cursor_position();
    assert_eq!((ln, col), (2, 4));
}

#[test]
fn preview_tab_replaces_and_pins_and_tab_ergonomics_and_prefs_persist() {
    let mut app = App::default();

    // Opening in preview creates one preview tab; next preview replaces it
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenPreview("/p/a.rs".into())));
    assert_eq!(app.files.editor.tabs.len(), 1);
    assert!(app.files.editor.tabs[0].preview);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenPreview("/p/b.rs".into())));
    assert_eq!(app.files.editor.tabs.len(), 1);
    assert_eq!(app.files.editor.tabs[0].key.path, "/p/b.rs");
    assert!(app.files.editor.tabs[0].preview);

    // Pinning keeps it so the next preview opens a second tab
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::PinTab(0)));
    assert!(!app.files.editor.tabs[0].preview);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenPreview("/p/c.rs".into())));
    assert_eq!(app.files.editor.tabs.len(), 2);

    // MoveTab reorders tabs and tracks active index
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::MoveTab(1, -1)));
    assert_eq!(app.files.editor.tabs[0].key.path, "/p/c.rs");
    assert_eq!(app.files.editor.active, Some(0));

    // CloseOtherTabs keeps only target (and any dirty tabs)
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseOtherTabs(0)));
    assert_eq!(app.files.editor.tabs.len(), 1);
    assert_eq!(app.files.editor.tabs[0].key.path, "/p/c.rs");

    // EditorPrefs round-trip through ui_state and apply live to open CodeEditor
    let _focus = lock_editor_focus();
    load_text_tab(&_focus, &mut app, "/p/d.rs", "fn d() {}\n", false);
    let _ = app.update(Msg::Pref(crate::persist::PrefMsg::SetEditorFont(15.5)));
    let _ = app.update(Msg::Pref(crate::persist::PrefMsg::SetEditorIndent(
        "spaces_2".into(),
    )));
    let _ = app.update(Msg::Pref(crate::persist::PrefMsg::ToggleEditorStickyScroll));
    let doc = app.files.editor.active_tab().unwrap().text_doc().unwrap();
    assert!((doc.editor.font_size() - 15.5).abs() < 0.05);
    assert_eq!(
        doc.editor.indent_style(),
        iced_code_editor::IndentStyle::Spaces(2)
    );
    assert!(doc.editor.sticky_scroll_enabled());

    let ui = app.ui_state();
    assert_eq!(ui.files_tabs.len(), 2);
    assert_eq!(ui.prefs.editor.indent, "spaces_2");
}

#[test]
fn stage_f_markdown_scroll_links_large_page_alignment_and_russian_shortcuts() {
    use iced::keyboard::{Key, Modifiers};
    use protoagent_ui_lib::components::MdDoc;

    // 1. Weighted Markdown scroll fraction advances monotonically across tall blocks
    let md = MdDoc::parse(
        "# Title\n\n![hero](a.png)\n\n```rust\nfn a() {}\nfn b() {}\nfn c() {}\n```\n\n## End\n\nlast line\n",
    );
    let f0 = md.scroll_fraction_for_line(0);
    let f_mid = md.scroll_fraction_for_line(5);
    let f_end = md.scroll_fraction_for_line(md.total_lines);
    assert_eq!(f0, 0.0);
    assert!(f_mid > 0.3 && f_mid < 0.95, "f_mid={f_mid}");
    assert_eq!(f_end, 1.0);

    // 2. Smart link line parser handles #L42, #L10-L20, and :42
    assert_eq!(
        split_link_path_and_line("src/lib.rs#L42"),
        ("src/lib.rs", Some(42))
    );
    assert_eq!(
        split_link_path_and_line("src/lib.rs#L10-L20"),
        ("src/lib.rs", Some(10))
    );
    assert_eq!(
        split_link_path_and_line("src/lib.rs:7"),
        ("src/lib.rs", Some(7))
    );
    assert_eq!(split_link_path_and_line("docs/"), ("docs/", None));

    // 3. Large-file page alignment trims partial first/last lines and split UTF-8 bytes
    let raw = b"artial\nfirst complete\n\xd0\x9f\xd1\x80\xd0\xb8\xd0\xb2\xd0\xb5\xd1\x82\ntrail";
    let (off, text, len) = align_large_page(raw, 100, 10_000, false);
    assert_eq!(off, 107);
    assert_eq!(text, "first complete\nПривет\n");
    assert_eq!(len, text.len());
    // a page that starts right after a newline (Next, a search hit) keeps its first line
    let (off, text, _) = align_large_page(b"hit line\nnext\ntrail", 100, 10_000, true);
    assert_eq!(off, 100);
    assert_eq!(text, "hit line\nnext\n");

    // 4. Russian-layout Ctrl shortcuts translate cleanly while ASCII keys stay None
    let ru_save = crate::app::keys::non_latin_editor_shortcut(
        &Key::Character("ы".into()),
        Some(&Key::Character("s".into())),
        Modifiers::CTRL,
    );
    assert!(matches!(
        ru_save,
        Some(Msg::Files(FilesMsg::Editor(EditorMsg::Save {
            force: false
        })))
    ));
    let ru_paste = crate::app::keys::non_latin_editor_shortcut(
        &Key::Character("м".into()),
        Some(&Key::Character("v".into())),
        Modifiers::CTRL,
    );
    assert!(matches!(
        ru_paste,
        Some(Msg::Files(FilesMsg::Editor(EditorMsg::PasteClipboard)))
    ));
    let ru_redo = crate::app::keys::non_latin_editor_shortcut(
        &Key::Character("Я".into()),
        Some(&Key::Character("z".into())),
        Modifiers::CTRL | Modifiers::SHIFT,
    );
    assert!(matches!(
        ru_redo,
        Some(Msg::Files(FilesMsg::Editor(EditorMsg::Event(
            iced_code_editor::Message::Redo
        ))))
    ));
    // English ASCII key returns None so CodeEditor handles it directly without double-firing
    assert!(crate::app::keys::non_latin_editor_shortcut(
        &Key::Character("c".into()),
        Some(&Key::Character("c".into())),
        Modifiers::CTRL,
    )
    .is_none());
}

/// The index answer for the asked-about root, delivered as `ensure_project_files` asks for it.
fn load_index(app: &mut App, node: NodeId, root: &str, files: Vec<String>) {
    let _ = app.ensure_project_files(node.clone(), root.into());
    let _ = app.handle_files(FilesMsg::ProjectFilesLoaded {
        node,
        root: root.into(),
        res: Ok(protoagent_protocol::FindFilesResult {
            root: root.into(),
            files,
            truncated: false,
        }),
    });
}

/// Quick Open filters the index by the query being typed, not the one before it: a file past
/// the first 80 still shows.
#[test]
fn quick_open_filters_by_the_new_query() {
    let mut app = App::default();
    let mut files: Vec<String> = (0..200).map(|i| format!("src/f{i}.rs")).collect();
    files.push("crates/daemon/src/fs.rs".into());
    load_index(&mut app, NodeId::local(), "/proj", files);
    let _ = app.handle(Msg::Palette(PaletteMsg::Open));
    let _ = app.handle(Msg::Palette(PaletteMsg::Query("fs.rs".into())));
    assert!(
        (app.palette.shown.iter()).any(|i| i.label == "File: crates/daemon/src/fs.rs"),
        "the match past the first 80 files is listed"
    );
}

/// A slower index answer for a root asked about earlier does not replace the current one,
/// and a picked entry opens on the index's node.
#[test]
fn quick_open_keeps_the_index_of_the_current_root() {
    let mut app = App::default();
    let gpu = NodeId::new("gpu");
    let _ = app.ensure_project_files(NodeId::local(), "/old".into());
    load_index(&mut app, gpu.clone(), "/proj", vec!["a.rs".into()]);
    let _ = app.handle_files(FilesMsg::ProjectFilesLoaded {
        node: NodeId::local(),
        root: "/old".into(),
        res: Ok(protoagent_protocol::FindFilesResult {
            root: "/old".into(),
            files: vec!["stale.rs".into()],
            truncated: false,
        }),
    });
    let index = app.files.project_files.as_ref().expect("indexed");
    assert_eq!(
        (index.node.clone(), index.root.as_str()),
        (gpu.clone(), "/proj")
    );

    app.palette.query = "a.rs".into();
    let item = (app.palette_items().into_iter())
        .find(|i| i.label == "File: a.rs")
        .expect("listed");
    let _ = app.handle(item.msg);
    assert_eq!(
        app.files.editor.tabs[0].key.node, gpu,
        "opened on the index's node"
    );
}

/// Text typed while a save is in flight is not on disk: the tab stays dirty after the
/// answer, and a save-and-close keeps it open.
#[test]
fn typing_during_a_save_keeps_the_tab_dirty() {
    let _focus = lock_editor_focus();
    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/proj/a.rs", "fn a() {}\n", false);
    let key = app.files.editor.tabs[0].key.clone();
    let saved = |close_after| {
        FilesMsg::Editor(EditorMsg::Saved {
            key: key.clone(),
            close_after,
            res: Ok(protoagent_protocol::FileEntry {
                name: "a.rs".into(),
                path: "/proj/a.rs".into(),
                kind: protoagent_protocol::FileKind::File,
                size: 12,
                mode: 0o100644,
                mtime_ms: 1_700_000_000_001,
                ext: "rs".into(),
                hidden: false,
                symlink_target: None,
                symlink_broken: None,
                symlink_is_dir: None,
            }),
        })
    };
    let type_text = |app: &mut App| {
        let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(
            iced_code_editor::Message::Paste("// more\n".into()),
        )));
    };

    type_text(&mut app);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Save { force: false }));
    type_text(&mut app);
    let _ = app.handle_files(saved(true));
    assert_eq!(app.files.editor.tabs.len(), 1, "not closed");
    assert!(
        app.files.editor.tabs[0].is_dirty(),
        "the later text is unsaved"
    );

    // a save with nothing typed meanwhile leaves the tab clean
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Save { force: false }));
    let _ = app.handle_files(saved(false));
    assert!(!app.files.editor.tabs[0].is_dirty());
}

#[test]
fn open_file_tab_with_line_switches_markdown_preview_to_split() {
    use protoagent_ui_lib::files_model::MdMode;
    let _focus = lock_editor_focus();
    let mut app = App::default();
    load_text_tab(
        &_focus,
        &mut app,
        "/proj/README.md",
        "# Title\n\nline 3\nline 4\n",
        false,
    );
    assert_eq!(
        app.files.editor.tabs[0].text_doc().map(|d| d.md_mode),
        Some(MdMode::Preview)
    );

    let _ = app.open_file_tab(
        NodeId::local(),
        "/proj/README.md".into(),
        true,
        Some((2, 0)),
    );
    assert_eq!(
        app.files.editor.tabs[0].text_doc().map(|d| d.md_mode),
        Some(MdMode::Split)
    );
}

#[test]
fn cursor_move_code_msg_skips_diagnostics_and_md_parse() {
    use iced_code_editor::{ArrowDirection, Message as CodeMsg};
    use protoagent_ui_lib::files_model::MdMode;
    let _focus_guard = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(
        &_focus_guard,
        &mut app,
        "/proj/README.md",
        "# Initial\n\nhello\n",
        true,
    );
    let doc = app.files.editor.tabs[0].text_doc().unwrap();
    assert_eq!(doc.md_mode, MdMode::Split);
    let gen0 = doc.md_parse_gen();
    let doc0 = doc.md_doc.clone();

    let non_mutating = [
        CodeMsg::ArrowKey(ArrowDirection::Right, false),
        CodeMsg::ArrowKey(ArrowDirection::Down, true),
        CodeMsg::MouseClick(iced::Point::new(10.0, 10.0)),
        CodeMsg::Home(false),
        CodeMsg::End(false),
        CodeMsg::SelectAll,
        CodeMsg::Copy,
        CodeMsg::CanvasFocusGained,
        CodeMsg::Tick,
    ];
    for ev in non_mutating {
        let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(ev)));
    }
    let doc = app.files.editor.tabs[0].text_doc().unwrap();
    assert_eq!(
        doc.md_parse_gen(),
        gen0,
        "cursor/selection/focus CodeMsg events must not schedule MdDoc::parse"
    );
    assert_eq!(doc.md_doc, doc0);

    // Content-mutating events schedule a debounced parse (incrementing md_parse_gen).
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::CharacterInput(
        '!',
    ))));
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_parse_gen(),
        gen0 + 1
    );
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::Paste(
        " more".into(),
    ))));
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_parse_gen(),
        gen0 + 2
    );
}

#[test]
fn stale_debounced_md_preview_parse_is_ignored() {
    use iced_code_editor::Message as CodeMsg;
    use protoagent_ui_lib::components::MdDoc;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/proj/notes.md", "# First\n", true);
    let key = app.files.editor.tabs[0].key.clone();

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::Paste(
        "# Second\n".into(),
    ))));
    let gen1 = app.files.editor.tabs[0].text_doc().unwrap().md_parse_gen();
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::Paste(
        "# Third\n".into(),
    ))));
    let gen2 = app.files.editor.tabs[0].text_doc().unwrap().md_parse_gen();
    assert!(gen2 > gen1);

    // Stale completion for gen1 must be discarded.
    let stale_src = "# Stale\n".to_string();
    let stale_doc = MdDoc::parse(&stale_src);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::MdPreviewParsed {
        key: key.clone(),
        gen: gen1,
        src: stale_src,
        doc: stale_doc,
    }));
    let cur = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .md_doc
        .as_ref()
        .unwrap();
    assert_eq!(cur.outline()[0].text, "First");

    // Current completion for gen2 applies.
    let fresh_src = "# Fresh\n".to_string();
    let fresh_doc = MdDoc::parse(&fresh_src);
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::MdPreviewParsed {
        key,
        gen: gen2,
        src: fresh_src,
        doc: fresh_doc,
    }));
    let updated = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .md_doc
        .as_ref()
        .unwrap();
    assert_eq!(updated.outline()[0].text, "Fresh");
}

#[test]
fn diff_overlay_precomputes_once_and_resets_scroll_on_mode_switch() {
    let _focus = lock_editor_focus();
    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/proj/lib.rs", "fn a() {}\n", true);
    let key = app.files.editor.tabs[0].key.clone();

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ConflictDiffLoaded {
        key,
        disk: Ok("fn old() {}\n".into()),
    }));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::DiffScrolled {
        offset_y: 240.0,
        viewport_h: 500.0,
    }));
    let ov = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .diff_view
        .as_ref()
        .unwrap();
    assert_eq!(ov.scroll_y, 240.0);
    assert_eq!(ov.viewport_h, 500.0);
    assert!(!ov.precomputed.is_empty());
    assert!(!ov.precomputed.split.is_empty());
    let lines_before = ov.precomputed.lines.len();
    let split_before = ov.precomputed.split.len();

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::SetDiffMode(
        DiffViewMode::Split,
    )));
    let ov = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .diff_view
        .as_ref()
        .unwrap();
    assert_eq!(ov.mode, DiffViewMode::Split);
    assert_eq!(ov.scroll_y, 0.0);
    assert_eq!(ov.viewport_h, 500.0);
    assert_eq!(ov.precomputed.lines.len(), lines_before);
    assert_eq!(ov.precomputed.split.len(), split_before);
}

#[test]
fn closing_last_tab_shuts_down_workspace_lsp_and_keeps_other_workspaces() {
    use std::sync::atomic::Ordering;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/ws-a/src/a1.rs", "fn a1() {}\n", false);
    load_text_tab(&_focus, &mut app, "/ws-a/src/a2.rs", "fn a2() {}\n", false);
    load_text_tab(&_focus, &mut app, "/ws-b/src/b1.rs", "fn b1() {}\n", false);

    let (dropped_a, _tx_a) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-a", "rust-analyzer");
    let (dropped_b, _tx_b) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-b", "rust-analyzer");
    for (idx, root) in [(0, "/ws-a"), (1, "/ws-a"), (2, "/ws-b")] {
        let doc = app.files.editor.tabs[idx].text_doc_mut().unwrap();
        doc.lsp_root = Some(root.into());
        doc.lsp_server = Some("rust-analyzer");
    }
    assert_eq!(app.files.editor.lsp.active_server_count(), 2);

    // Closing the first tab of /ws-a keeps its server alive because a2.rs still uses it.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseTab(0)));
    assert!(!dropped_a.load(Ordering::Acquire));
    assert!(!dropped_b.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 2);

    // Closing the last tab of /ws-a drops its server while keeping /ws-b alive.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseTab(0)));
    assert!(dropped_a.load(Ordering::Acquire));
    assert!(!dropped_b.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 1);

    // ConfirmCloseWorkspace clears remaining tabs and shuts down /ws-b too.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ConfirmCloseWorkspace));
    assert!(dropped_b.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 0);
}

#[test]
fn close_other_and_close_saved_tabs_prune_unused_lsp_servers() {
    use std::sync::atomic::Ordering;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/ws-a/a.rs", "fn a() {}\n", false);
    load_text_tab(&_focus, &mut app, "/ws-b/b.rs", "fn b() {}\n", false);
    let (dropped_a, _tx_a) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-a", "rust-analyzer");
    let (dropped_b, _tx_b) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-b", "rust-analyzer");
    for (idx, root) in [(0, "/ws-a"), (1, "/ws-b")] {
        let doc = app.files.editor.tabs[idx].text_doc_mut().unwrap();
        doc.lsp_root = Some(root.into());
        doc.lsp_server = Some("rust-analyzer");
    }

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseOtherTabs(1)));
    assert!(dropped_a.load(Ordering::Acquire));
    assert!(!dropped_b.load(Ordering::Acquire));

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::CloseSavedTabs));
    assert!(dropped_b.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 0);
}

#[test]
fn window_close_and_restart_shutdown_all_lsp_servers() {
    use std::sync::atomic::Ordering;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/ws-a/main.rs", "fn main() {}\n", false);
    let (dropped, _tx) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-a", "rust-analyzer");
    {
        let doc = app.files.editor.tabs[0].text_doc_mut().unwrap();
        doc.lsp_root = Some("/ws-a".into());
        doc.lsp_server = Some("rust-analyzer");
    }

    let _ = app.handle(Msg::Window(crate::WindowMsg::Close));
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 0);
    assert!(app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .lsp_server
        .is_none());

    // Also verify the shared shutdown_before_exit path used by RestartUi and Shot.
    let (dropped2, _tx2) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-c", "rust-analyzer");
    {
        let doc = app.files.editor.tabs[0].text_doc_mut().unwrap();
        doc.lsp_root = Some("/ws-c".into());
        doc.lsp_server = Some("rust-analyzer");
    }
    app.shutdown_before_exit();
    assert!(dropped2.load(Ordering::Acquire));
    assert_eq!(app.files.editor.lsp.active_server_count(), 0);
}

#[test]
fn lsp_events_deliver_asynchronously_without_tick() {
    use iced_code_editor::LspEvent;
    let _focus = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(&_focus, &mut app, "/ws-a/main.rs", "fn main() {}\n", false);
    let (_dropped, tx) = app
        .files
        .editor
        .lsp
        .insert_dummy_server("/ws-a", "rust-analyzer");
    {
        let doc = app.files.editor.tabs[0].text_doc_mut().unwrap();
        doc.lsp_root = Some("/ws-a".into());
        doc.lsp_server = Some("rust-analyzer");
    }
    let handle = app.files.editor.lsp.subscription_handle();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let notified = handle.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        tx.send(LspEvent::Hover {
            text: "fn main()".into(),
        })
        .unwrap();
        tx.send(LspEvent::Diagnostics {
            uri: "file:///ws-a/main.rs".into(),
            diagnostics: Vec::new(),
        })
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(200), notified)
            .await
            .expect("LspEvent must wake async subscription without 2 s Tick");
    });

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::LspWake));
    let doc = app.files.editor.tabs[0].text_doc().unwrap();
    assert!(doc.lsp_overlay.hover_visible);
    assert!(doc
        .lsp_overlay
        .hover_text
        .as_deref()
        .is_some_and(|s| s.contains("fn main()")));
}

#[test]
fn open_on_sidebar_visibility_depends_on_origin() {
    let mut app = App::default();
    let p = ProjectKey {
        node: NodeId::local(),
        path: "/proj".into(),
    };
    app.screen = Screen::Project(p);
    assert!(app.files.editor.sidebar_open);
    app.files.search.open = true;

    // Opening a file from outside Files hides the browser sidebar and search.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenOn {
        node: NodeId::local(),
        path: "/proj/a.rs".into(),
        line: None,
    }));
    assert!(!app.files.editor.sidebar_open);
    assert!(!app.files.search.open);

    // Explicitly opening the file browser reveals the sidebar again.
    let _ = app.handle_files(FilesMsg::OpenAt(NodeId::local(), "/proj".into()));
    assert!(app.files.editor.sidebar_open);

    // Opening another file while already focused in Files preserves sidebar_open.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenOn {
        node: NodeId::local(),
        path: "/proj/b.rs".into(),
        line: None,
    }));
    assert!(app.files.editor.sidebar_open);
}

#[test]
fn md_mode_switch_to_source_gives_immediate_typing_focus() {
    use iced_code_editor::Message as CodeMsg;
    use protoagent_ui_lib::files_model::MdMode;
    let _focus_guard = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(
        &_focus_guard,
        &mut app,
        "/proj/SKILL.md",
        "# Skill\n",
        false,
    );
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_mode,
        MdMode::Preview
    );

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::SetMdMode(MdMode::Source)));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::CharacterInput(
        'a',
    ))));
    let content = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .editor
        .content();
    assert!(
        content.starts_with('a'),
        "typing after switching Preview -> Source must mutate buffer immediately, got {content:?}"
    );
}

#[test]
fn toggle_vim_restores_focus_after_canvas_focus_lost() {
    use iced_code_editor::Message as CodeMsg;
    let _focus_guard = lock_editor_focus();

    let mut app = App::default();
    app.prefs.editor.vim_default = true;
    load_text_tab(&_focus_guard, &mut app, "/proj/SKILL.md", "# Skill\n", true);
    assert!(app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .editor
        .vim_enabled());

    // Simulate clicking the Vim pill outside the canvas.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::CanvasFocusLost)));
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::ToggleVim));
    assert!(!app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .editor
        .vim_enabled());

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::CharacterInput(
        'a',
    ))));
    let content = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .editor
        .content();
    assert!(
        content.starts_with('a'),
        "typing after toggling Vim off must mutate buffer immediately, got {content:?}"
    );
}

#[test]
fn go_back_returns_to_origin() {
    use crate::app::ConfigMsg;

    // 1. Project Config tab -> OpenFile -> GoBack restores :config:<path> and keeps file tab open.
    let mut app = App::default();
    let p = ProjectKey {
        node: NodeId::local(),
        path: "/proj".into(),
    };
    let cfg_tab = SessionKey::config(&p);
    let _ = app.handle_config(ConfigMsg::Open(p.clone()));
    let skill = "/proj/.claude/skills/rust-engineer/SKILL.md".to_string();

    let _ = app.handle_config(ConfigMsg::OpenFile(NodeId::local(), skill.clone()));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
    assert!(!app.files.editor.sidebar_open);
    assert_eq!(
        app.files
            .editor
            .return_to
            .as_ref()
            .map(|r| r.label.as_str()),
        Some("Config")
    );

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::GoBack));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&cfg_tab));
    assert!(app.files.editor.return_to.is_none());
    assert_eq!(
        app.files.editor.active_tab().map(|t| t.key.path.as_str()),
        Some(skill.as_str()),
        "GoBack must keep the file tab open so edits are never lost"
    );

    // 2. Session workspace tab -> OpenOn -> GoBack reactivates the session tab.
    let sess = p.session("s1");
    app.ws.open(&p, &sess, None);
    app.screen = Screen::Terminal;
    assert_eq!(app.ws.focused_key(), Some(&sess));

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenOn {
        node: NodeId::local(),
        path: "/proj/Cargo.toml".into(),
        line: None,
    }));
    assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
    assert_eq!(
        app.files
            .editor
            .return_to
            .as_ref()
            .map(|r| r.label.as_str()),
        Some("Session")
    );

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::GoBack));
    assert_eq!(app.screen, Screen::Terminal);
    assert_eq!(app.ws.focused_key(), Some(&sess));
    assert_eq!(app.files.editor.tabs.len(), 2);
}

#[test]
fn preview_edit_button_focuses_editor() {
    use iced_code_editor::Message as CodeMsg;
    use protoagent_ui_lib::files_model::MdMode;
    let _focus_guard = lock_editor_focus();

    let mut app = App::default();
    load_text_tab(
        &_focus_guard,
        &mut app,
        "/proj/SKILL.md",
        "---\nname: demo\n---\n\n# Demo\n",
        false,
    );
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_mode,
        MdMode::Preview
    );

    // Exact message emitted by the toolbar `Edit` button in clean Preview mode.
    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::SetMdMode(MdMode::Source)));
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_mode,
        MdMode::Source
    );

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Event(CodeMsg::CharacterInput(
        'x',
    ))));
    let content = app.files.editor.tabs[0]
        .text_doc()
        .unwrap()
        .editor
        .content();
    assert!(
        content.starts_with('x'),
        "typing right after clicking Edit in Preview must mutate buffer immediately, got {content:?}"
    );
}

#[test]
fn return_to_handles_os_window_and_stale_targets() {
    let mut app = App::default();
    let p = ProjectKey::local("/proj");
    app.screen = Screen::Project(p.clone());
    app.set_project_tab(p.clone(), ProjectTab::Roles);

    // Direct open sets return_to to Project(Roles).
    let _ = app.open_file_on(NodeId::local(), "/proj/a.rs".into(), false);
    assert!(app.valid_return_target().is_some());

    // While Files lives in Win::Os(_), open_file_on must not record a stale return_to.
    let win_id = iced::window::Id::unique();
    let _ = app.open_tab_window_for_test(win_id, SessionKey::files());
    app.screen = Screen::Home;
    let _ = app.open_file_on(NodeId::local(), "/proj/c.rs".into(), false);
    assert!(app.files.editor.return_to.is_none());

    // Move Files back to Win::Main; origin workspace tab closed -> valid_return_target() is None.
    app.ws.merge_into_main(workspace::Win::Os(win_id));
    let sess = p.session("s1");
    app.ws.open(&p, &sess, None);
    app.screen = Screen::Terminal;
    let _ = app.open_file_on(NodeId::local(), "/proj/d.rs".into(), false);
    assert_eq!(
        app.valid_return_target().map(|r| r.label.as_str()),
        Some("Session")
    );
    app.ws.close_session(&sess);
    assert!(app.valid_return_target().is_none());

    // Forgetting the originating project clears return_to.
    app.screen = Screen::Project(p.clone());
    app.set_project_tab(p.clone(), ProjectTab::Roles);
    let _ = app.open_file_on(NodeId::local(), "/proj/e.rs".into(), false);
    assert!(app.valid_return_target().is_some());
    let _ = app.handle_nav(NavMsg::Forget(p));
    assert!(app.files.editor.return_to.is_none());
}

#[test]
fn open_on_opens_files_tab_beside_selected_tab_in_main_window() {
    let mut app = App::default();
    let p = ProjectKey::local("/proj");
    let s1 = p.session("s1");
    let s2 = p.session("s2");
    app.ws.open(&p, &s1, None);
    app.ws.open(&p, &s2, None);
    app.screen = Screen::Terminal;
    let (at, _) = app.ws.locate(&s1).expect("s1 open");
    app.ws.activate(at, 0);

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenOn {
        node: NodeId::local(),
        path: "/proj/SPEC.md".into(),
        line: Some(11),
    }));

    assert!(
        app.os.open.is_empty(),
        "must not spawn an auxiliary OS window"
    );
    let (files_at, files_idx) = app.ws.locate(&SessionKey::files()).expect("files open");
    assert_eq!(files_at.win, workspace::Win::Main);
    assert_eq!(files_idx, 1);
    let grp_tabs = &app.ws.get(files_at).expect("group exists").tabs;
    assert_eq!(grp_tabs, &[s1, SessionKey::files(), s2]);
    assert!(!app.files.editor.sidebar_open);
    assert_eq!(
        app.valid_return_target().map(|r| r.label.as_str()),
        Some("Session")
    );
    assert_eq!(
        app.files.editor.active_tab().and_then(|t| t.pending_jump),
        Some((11, 0))
    );

    // Inner file tabs also open immediately after the currently active file tab.
    let _ = app.open_file_tab(NodeId::local(), "/proj/b.rs".into(), false, None);
    app.files.editor.active = Some(0); // /proj/SPEC.md
    let _ = app.open_file_tab(NodeId::local(), "/proj/c.rs".into(), false, None);
    let paths: Vec<&str> = app
        .files
        .editor
        .tabs
        .iter()
        .map(|t| t.key.path.as_str())
        .collect();
    assert_eq!(paths, ["/proj/SPEC.md", "/proj/c.rs", "/proj/b.rs"]);
    assert_eq!(app.files.editor.active, Some(1));

    // Preview tabs also insert immediately after the currently active file tab.
    app.files.editor.active = Some(0); // /proj/SPEC.md
    let _ = app.open_file_preview("/proj/d.md".into());
    let paths: Vec<&str> = app
        .files
        .editor
        .tabs
        .iter()
        .map(|t| t.key.path.as_str())
        .collect();
    assert_eq!(
        paths,
        ["/proj/SPEC.md", "/proj/d.md", "/proj/c.rs", "/proj/b.rs"]
    );
    assert_eq!(app.files.editor.active, Some(1));
    assert!(app.files.editor.tabs[1].preview);
}

#[test]
fn parse_file_url_line_extracts_zero_based_line() {
    use super::editor::parse_file_url_line;
    assert_eq!(parse_file_url_line("file:///a/b.rs#L1"), Some(0));
    assert_eq!(parse_file_url_line("file:///a/b.rs#L42"), Some(41));
    assert_eq!(parse_file_url_line("file:///a/b.rs#L15-L20"), Some(14));
    assert_eq!(parse_file_url_line("file:///a/b.rs#L0"), None);
    assert_eq!(parse_file_url_line("file:///a/b.rs"), None);
}

#[test]
fn open_url_msg_routes_text_files_to_editor_tab() {
    let local = NodeId::local();
    let remote = NodeId::new("gpu");

    assert!(matches!(
        open_url_msg(&local, "file:///work/src/main.rs#L12"),
        Msg::Files(FilesMsg::Editor(EditorMsg::OpenOn {
            node,
            path,
            line: Some(11),
        })) if node.is_local() && path == "/work/src/main.rs"
    ));

    assert!(matches!(
        open_url_msg(&remote, "file:///srv/docs/README.md"),
        Msg::Files(FilesMsg::Editor(EditorMsg::OpenOn {
            node,
            path,
            line: None,
        })) if node == remote && path == "/srv/docs/README.md"
    ));

    assert!(matches!(
        open_url_msg(&local, "file:///work/report.pdf"),
        Msg::Window(WindowMsg::OpenUrl(p)) if p == "/work/report.pdf"
    ));

    assert!(matches!(
        open_url_msg(&remote, "file:///srv/shot.png"),
        Msg::Window(WindowMsg::OpenRemote(n, p)) if n == remote && p == "/srv/shot.png"
    ));

    assert!(matches!(
        open_url_msg(&local, "https://github.com/o/r"),
        Msg::Window(WindowMsg::OpenUrl(u)) if u == "https://github.com/o/r"
    ));
}

#[test]
fn open_file_tab_inserts_beside_active_after_eviction_at_capacity() {
    use super::editor::MAX_OPEN_TABS;
    let mut app = App::default();
    for i in 0..MAX_OPEN_TABS {
        let _ = app.open_file_tab(NodeId::local(), format!("/proj/f{i}.rs"), false, None);
    }
    assert_eq!(app.files.editor.tabs.len(), MAX_OPEN_TABS);

    app.files.editor.active = Some(2); // /proj/f2.rs
    let _ = app.open_file_tab(NodeId::local(), "/proj/new.rs".into(), false, None);

    assert_eq!(app.files.editor.tabs.len(), MAX_OPEN_TABS);
    assert_eq!(app.files.editor.tabs[0].key.path, "/proj/f1.rs");
    assert_eq!(app.files.editor.tabs[1].key.path, "/proj/f2.rs");
    assert_eq!(app.files.editor.tabs[2].key.path, "/proj/new.rs");
    assert_eq!(app.files.editor.active, Some(2));
}

#[test]
fn open_on_when_files_is_in_os_window_keeps_main_screen_and_updates_title() {
    let mut app = App::default();
    let proj = ProjectKey::local("/proj");
    let term = SessionKey::local("s1");
    app.ws.open(&proj, &term, None);
    let _ = app.open_file_tab(NodeId::local(), "/proj/a.rs".into(), false, None);
    let win_id = iced::window::Id::unique();
    let _ = app.open_tab_window_for_test(win_id, SessionKey::files());
    app.screen = Screen::Home;

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenOn {
        node: NodeId::local(),
        path: "/proj/b.md".into(),
        line: Some(3),
    }));

    assert_eq!(app.screen, Screen::Home);
    assert!(app.files.editor.return_to.is_none());
    assert_eq!(
        app.ws.locate(&SessionKey::files()).map(|(at, _)| at.win),
        Some(workspace::Win::Os(win_id))
    );
    assert_eq!(app.window_title(win_id), "b.md — protoagent");
    assert_eq!(
        app.files.editor.active_tab().and_then(|t| t.pending_jump),
        Some((3, 0))
    );
}

#[test]
fn loaded_remapped_updates_tab_key_and_loads_text() {
    let _focus_guard = lock_editor_focus();
    let mut app = App::default();
    let stale_path = "/home/mike/projects/protoagent-wt/.claude/skills/s/SKILL.md";
    let real_path = "/home/mike/projects/protoagent/.claude/skills/s/SKILL.md";
    let _ = app.open_file_tab(NodeId::local(), stale_path.into(), false, None);
    let key = app.files.editor.tabs[0].key.clone();
    let gen = app.files.editor.tabs[0].gen;

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key,
        gen,
        edit: false,
        res: Ok(LoadedFile::Remapped {
            path: real_path.into(),
            file: Box::new(LoadedFile::Text {
                text: "# Real skill\n".into(),
                mtime_ms: Some(10),
                size: 13,
                can_write: true,
            }),
        }),
    }));

    assert_eq!(app.files.editor.tabs.len(), 1);
    assert_eq!(app.files.editor.tabs[0].key.path, real_path);
    assert_eq!(app.files.editor.tabs[0].name, "SKILL.md");
    assert_eq!(
        app.files.editor.tabs[0]
            .text_doc()
            .unwrap()
            .editor
            .content(),
        "# Real skill\n"
    );
}

#[test]
fn loaded_remapped_deduplicates_existing_tab() {
    let _focus_guard = lock_editor_focus();
    let mut app = App::default();
    let real_path = "/home/mike/projects/protoagent/.claude/skills/s/SKILL.md";
    let stale_path = "/home/mike/projects/protoagent-wt/.claude/skills/s/SKILL.md";

    load_text_tab(&_focus_guard, &mut app, real_path, "# Existing\n", false);
    let _ = app.open_file_tab(NodeId::local(), stale_path.into(), false, Some((2, 0)));
    assert_eq!(app.files.editor.tabs.len(), 2);
    let stale_key = app.files.editor.tabs[1].key.clone();
    let stale_gen = app.files.editor.tabs[1].gen;

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key: stale_key,
        gen: stale_gen,
        edit: false,
        res: Ok(LoadedFile::Remapped {
            path: real_path.into(),
            file: Box::new(LoadedFile::Text {
                text: "# Duplicate\n".into(),
                mtime_ms: Some(10),
                size: 12,
                can_write: true,
            }),
        }),
    }));

    assert_eq!(app.files.editor.tabs.len(), 1);
    assert_eq!(app.files.editor.active, Some(0));
    assert_eq!(app.files.editor.tabs[0].key.path, real_path);
    assert_eq!(
        app.files.editor.tabs[0]
            .text_doc()
            .unwrap()
            .editor
            .content(),
        "# Existing\n"
    );
}

#[test]
fn worktree_fallbacks_for_scopes_to_node_and_orders_deterministically() {
    let mut app = App::default();
    let remote = NodeId::new("alf");
    let short_pk = ProjectKey {
        node: remote.clone(),
        path: "/home/mike/projects/proto".into(),
    };
    let long_pk = ProjectKey {
        node: remote.clone(),
        path: "/home/mike/projects/proto-app".into(),
    };
    app.states.insert(
        short_pk.clone(),
        ProjectState {
            node: remote.clone(),
            path: short_pk.path.clone(),
            ..Default::default()
        },
    );
    app.states.insert(
        long_pk.clone(),
        ProjectState {
            node: remote.clone(),
            path: long_pk.path.clone(),
            ..Default::default()
        },
    );

    let wt_skill = "/home/mike/projects/proto-app-wt/.claude/skills/pr-merger/SKILL.md";
    let got_remote = app.worktree_fallbacks_for(&remote, wt_skill);
    assert_eq!(
        got_remote,
        vec![
            protoagent_core::project::WorktreeFallback {
                path: "/home/mike/projects/proto-app/.claude/skills/pr-merger/SKILL.md".into(),
                worktree_root: "/home/mike/projects/proto-app-wt".into(),
            },
            protoagent_core::project::WorktreeFallback {
                path: "/home/mike/projects/proto/.claude/skills/pr-merger/SKILL.md".into(),
                worktree_root: "/home/mike/projects/proto-app-wt".into(),
            },
        ]
    );

    let got_local = app.worktree_fallbacks_for(&NodeId::local(), wt_skill);
    assert!(
        got_local.is_empty(),
        "must not match another node: {got_local:?}"
    );
}

#[test]
fn loaded_remapped_dedup_does_not_steal_active_tab_when_loading_in_background() {
    let _focus_guard = lock_editor_focus();
    let mut app = App::default();
    let real_path = "/home/mike/projects/protoagent/.claude/skills/s/SKILL.md";
    let stale_path = "/home/mike/projects/protoagent-wt/.claude/skills/s/SKILL.md";
    let other_path = "/home/mike/projects/protoagent/src/main.rs";

    load_text_tab(&_focus_guard, &mut app, real_path, "# Existing\n", false);
    let _ = app.open_file_tab(NodeId::local(), stale_path.into(), false, Some((2, 0)));
    let stale_key = app.files.editor.tabs[1].key.clone();
    let stale_gen = app.files.editor.tabs[1].gen;
    load_text_tab(&_focus_guard, &mut app, other_path, "fn main() {}\n", true);
    assert_eq!(app.files.editor.tabs.len(), 3);
    assert_eq!(app.files.editor.active, Some(2));

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key: stale_key,
        gen: stale_gen,
        edit: false,
        res: Ok(LoadedFile::Remapped {
            path: real_path.into(),
            file: Box::new(LoadedFile::Text {
                text: "# Duplicate\n".into(),
                mtime_ms: Some(10),
                size: 12,
                can_write: true,
            }),
        }),
    }));

    assert_eq!(app.files.editor.tabs.len(), 2);
    assert_eq!(app.files.editor.active, Some(1));
    assert_eq!(app.files.editor.tabs[1].key.path, other_path);
    assert_eq!(app.files.editor.tabs[0].pending_jump, Some((2, 0)));
}

#[test]
fn loaded_remapped_dedup_pins_preview_and_honors_edit_mode() {
    use protoagent_ui_lib::files_model::MdMode;
    let _focus_guard = lock_editor_focus();
    let mut app = App::default();
    let real_path = "/home/mike/projects/protoagent/.claude/skills/s/SKILL.md";
    let stale_path = "/home/mike/projects/protoagent-wt/.claude/skills/s/SKILL.md";

    load_text_tab(&_focus_guard, &mut app, real_path, "# Existing\n", false);
    app.files.editor.tabs[0].preview = true;
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_mode,
        MdMode::Preview
    );

    let _ = app.open_file_tab(NodeId::local(), stale_path.into(), true, None);
    let stale_key = app.files.editor.tabs[1].key.clone();
    let stale_gen = app.files.editor.tabs[1].gen;

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::Loaded {
        key: stale_key,
        gen: stale_gen,
        edit: true,
        res: Ok(LoadedFile::Remapped {
            path: real_path.into(),
            file: Box::new(LoadedFile::Text {
                text: "# Duplicate\n".into(),
                mtime_ms: Some(10),
                size: 12,
                can_write: true,
            }),
        }),
    }));

    assert_eq!(app.files.editor.tabs.len(), 1);
    assert_eq!(app.files.editor.active, Some(0));
    assert!(!app.files.editor.tabs[0].preview);
    assert_eq!(
        app.files.editor.tabs[0].text_doc().unwrap().md_mode,
        MdMode::Split
    );
}

#[test]
fn open_external_uses_message_node_instead_of_browser_node() {
    let mut app = App::default();
    app.files.node = NodeId::local();
    let remote = NodeId::new("alf");
    let path = "/home/mike/projects/protoagent/README.md".to_string();

    let _ = app.handle_files(FilesMsg::Editor(EditorMsg::OpenExternal {
        node: remote.clone(),
        path: path.clone(),
    }));

    assert!(
        app.events
            .iter()
            .any(|e| e.text.contains(&format!("fetching {path} from {remote}"))),
        "expected remote fetch event, got: {:?}",
        app.events
    );
}

#[test]
fn should_try_worktree_fallback_distinguishes_stat_errors() {
    use super::editor::should_try_worktree_fallback;

    assert!(should_try_worktree_fallback(&anyhow::anyhow!(
        "stat /proj-wt/README.md"
    )));
    assert!(should_try_worktree_fallback(&anyhow::anyhow!(
        "stat /proj-wt/README.md: No such file or directory (os error 2)"
    )));
    assert!(!should_try_worktree_fallback(&anyhow::anyhow!(
        "stat /proj-wt/README.md: Permission denied (os error 13)"
    )));
    assert!(!should_try_worktree_fallback(&anyhow::anyhow!(
        "connection reset by peer"
    )));
}
