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
