//! File browser orchestration: daemon `ListFiles` / `ReadFile` tasks, `FilesDock`,
//! clipboard / OS open actions, bounded thumbnail LRU cache, and `FileDrag` to session panes.

use crate::app::layout::FilesDock;
use crate::workspace::At;
use crate::*;
use iced::widget::image::Handle as ImageHandle;
use protoagent_protocol::{FileListing, LIST_FILES_LIMIT};
use protoagent_ui_lib::files_model::{
    is_image_ext, FileBrowserModel, FilesError, LoadGen, SelectMode, SortBy, ViewMode,
};
use std::collections::{HashMap, HashSet, VecDeque};

/// Minimum cursor travel (logical pixels) before a press promotes into an active file drag.
const DRAG_THRESHOLD_PX: f32 = 6.0;
/// Maximum double-click interval (ms) to open a file or enter a directory.
const DOUBLE_CLICK_MS: u128 = 420;
/// Maximum decoded thumbnail bytes retained in memory.
const MAX_THUMB_BYTES: usize = 32 * 1024 * 1024;
/// Maximum source file size read for automatic grid thumbnails (keeps SSH tunnels fast).
const MAX_FILE_FOR_THUMB: u64 = 2 * 1024 * 1024;
/// Maximum concurrent thumbnail loads in flight.
const MAX_THUMB_IN_FLIGHT: usize = 4;
/// Maximum bytes read for an inline text preview in Columns mode.
const MAX_TEXT_PREVIEW_BYTES: u32 = 16 * 1024;
/// Maximum lines displayed in the inline text preview.
const MAX_TEXT_PREVIEW_LINES: usize = 24;

/// Cached inline text preview for the currently selected file in Columns mode.
#[derive(Debug, Clone)]
pub struct TextPreview {
    pub key: ThumbKey,
    pub lines: Vec<String>,
    pub truncated: bool,
}

/// Inline prompt bar active inside the file browser (create folder, rename, or confirm delete).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineAction {
    NewFolder {
        name: String,
    },
    Rename {
        path: String,
        name: String,
    },
    ConfirmDelete {
        path: String,
        name: String,
        is_dir: bool,
    },
}

/// Cache key for image thumbnails: invalidated automatically when `mtime_ms` changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub node: NodeId,
    pub path: String,
    pub mtime_ms: i64,
}

/// Bounded LRU cache of decoded image handles for [`ViewMode::Grid`].
#[derive(Debug, Default)]
pub struct ThumbCache {
    map: HashMap<ThumbKey, (Option<ImageHandle>, usize)>,
    order: VecDeque<ThumbKey>,
    bytes: usize,
    in_flight: HashSet<ThumbKey>,
}

impl ThumbCache {
    pub fn get(&self, key: &ThumbKey) -> Option<&Option<ImageHandle>> {
        self.map.get(key).map(|(h, _)| h)
    }

    pub fn is_pending(&self, key: &ThumbKey) -> bool {
        self.in_flight.contains(key)
    }

    pub fn can_start(&self) -> bool {
        self.in_flight.len() < MAX_THUMB_IN_FLIGHT
    }

    pub fn mark_in_flight(&mut self, key: ThumbKey) {
        self.in_flight.insert(key);
    }

    pub fn insert(&mut self, key: ThumbKey, handle: Option<ImageHandle>, byte_len: usize) {
        self.in_flight.remove(&key);
        if let Some((_, old_len)) = self.map.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old_len);
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.bytes.saturating_add(byte_len) > MAX_THUMB_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some((_, len)) = self.map.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(len);
            }
        }
        self.bytes = self.bytes.saturating_add(byte_len);
        self.order.push_back(key.clone());
        self.map.insert(key, (handle, byte_len));
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
        self.in_flight.clear();
    }
}

/// Drag-and-drop state machine for dragging files from the browser onto a terminal pane.
#[derive(Debug, Clone, Default)]
pub enum FileDrag {
    #[default]
    Idle,
    Pending {
        origin: Option<iced::Point>,
        node: NodeId,
        paths: Vec<String>,
    },
    Active {
        at: iced::Point,
        node: NodeId,
        paths: Vec<String>,
        over: Option<At>,
    },
}

impl FileDrag {
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

/// Complete file browser UI state owned by [`App`].
#[derive(Debug)]
pub struct FilesUi {
    pub dock: FilesDock,
    /// the screen `Screen::Files` returns to when closed
    pub back: crate::Screen,
    pub node: NodeId,
    pub model: FileBrowserModel,
    pub drag: FileDrag,
    /// Absolute path whose row context menu is open, if any.
    pub menu: Option<String>,
    pub thumbs: ThumbCache,
    /// Inline text preview of the selected file in `ViewMode::Columns`.
    pub preview: Option<TextPreview>,
    /// Active inline create/rename/delete prompt bar, if any.
    pub inline: Option<InlineAction>,
    last_click: Option<(String, std::time::Instant)>,
}

impl Default for FilesUi {
    fn default() -> Self {
        let root = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
        Self {
            dock: FilesDock::Closed,
            back: crate::Screen::Home,
            node: NodeId::local(),
            model: FileBrowserModel::new(root),
            drag: FileDrag::Idle,
            menu: None,
            thumbs: ThumbCache::default(),
            preview: None,
            inline: None,
            last_click: None,
        }
    }
}

/// File browser messages, `Msg::Files`.
#[derive(Debug, Clone)]
pub enum FilesMsg {
    /// opens `Screen::Files`, or leaves it when it is open
    Toggle,
    OpenAt(NodeId, String),
    /// opens `Screen::Files` on a node, at its default folder
    OpenNode(NodeId),
    /// the Split dock becomes `Screen::Files`
    Expand,
    /// leaves `Screen::Files`, or hides the Split dock
    Close,
    SetDock(FilesDock),
    Navigate(String),
    Up,
    Refresh,
    LoadMore,
    SetView(ViewMode),
    Sort(SortBy),
    ToggleHidden,
    Filter(String),
    ToggleExpand(String),
    OpenColumn(usize, String),
    RowPress(String),
    /// Moves keyboard selection by `delta` rows (-1 up, +1 down) in visible order.
    Step(isize),
    /// Opens the currently selected entry (directory or file).
    OpenSelected,
    OpenEntry(String),
    Reveal(String),
    CopyPath(String),
    CopyFile(String),
    InsertIntoSession(String),
    Menu(Option<String>),
    PromptNewFolder,
    PromptRename(String),
    PromptDelete(String),
    InlineInput(String),
    InlineSubmit,
    InlineCancel,
    Mutated(Result<String, String>),
    Loaded {
        node: NodeId,
        path: String,
        gen: LoadGen,
        append: bool,
        res: Result<FileListing, FilesError>,
    },
    ThumbLoaded {
        key: ThumbKey,
        bytes: Option<Vec<u8>>,
    },
    PreviewLoaded {
        key: ThumbKey,
        text: Option<String>,
    },
    Pointer(iced::Point),
    DropHover(At),
    DropLeave(At),
    DropOnPane(At),
    CancelDrag,
}

impl App {
    pub(crate) fn handle_files(&mut self, msg: FilesMsg) -> Task<Msg> {
        match msg {
            FilesMsg::Toggle => {
                if self.screen == crate::Screen::Files {
                    return self.handle_files(FilesMsg::Close);
                }
                let (node, path) = self.default_files_root();
                self.open_files_at(node, path)
            }
            FilesMsg::OpenAt(node, path) => self.open_files_at(node, path),
            FilesMsg::OpenNode(node) => {
                let path = self.node_files_root(&node);
                self.open_files_at(node, path)
            }
            FilesMsg::Expand => {
                self.files.dock = FilesDock::Closed;
                self.enter_files_screen();
                Task::none()
            }
            FilesMsg::Close => {
                if self.screen == crate::Screen::Files {
                    self.screen = std::mem::take(&mut self.files.back);
                } else {
                    self.files.dock = FilesDock::Closed;
                }
                self.files.menu = None;
                self.files.drag = FileDrag::Idle;
                Task::none()
            }
            FilesMsg::SetDock(dock) => {
                // docking beside the workspace leaves the Files screen
                if dock == FilesDock::Split && self.screen == crate::Screen::Files {
                    self.screen = std::mem::take(&mut self.files.back);
                }
                self.files.dock = dock;
                if dock == FilesDock::Closed {
                    self.files.menu = None;
                    self.files.drag = FileDrag::Idle;
                }
                Task::none()
            }
            FilesMsg::Navigate(path) => {
                self.files.menu = None;
                self.files.model.navigate(path);
                let cwd = self.files.model.cwd.clone();
                let mut tasks = vec![self.fetch_dir(cwd, 0, false, false)];
                if self.files.model.view == ViewMode::Columns {
                    tasks.push(self.ensure_columns_loaded());
                }
                Task::batch(tasks)
            }
            FilesMsg::Up => {
                let Some(parent) = self.files.model.parent_of_cwd() else {
                    return Task::none();
                };
                self.handle_files(FilesMsg::Navigate(parent))
            }
            FilesMsg::Refresh => {
                self.files.menu = None;
                let cwd = self.files.model.cwd.clone();
                self.fetch_dir(cwd, 0, false, true)
            }
            FilesMsg::LoadMore => {
                let cwd = self.files.model.cwd.clone();
                let offset = self
                    .files
                    .model
                    .cache
                    .get_ready(&cwd)
                    .map_or(0, |d| d.entries.len() as u32);
                self.fetch_dir(cwd, offset, true, false)
            }
            FilesMsg::SetView(view) => {
                self.files.menu = None;
                self.files.model.view = view;
                match view {
                    ViewMode::Columns => {
                        self.files.model.rebuild_columns();
                        self.ensure_columns_loaded()
                    }
                    ViewMode::Grid => self.request_visible_thumbs(),
                    ViewMode::Table | ViewMode::Tree => Task::none(),
                }
            }
            FilesMsg::Sort(by) => {
                self.files.model.sort.toggle(by);
                Task::none()
            }
            FilesMsg::ToggleHidden => {
                self.files.model.show_hidden = !self.files.model.show_hidden;
                Task::none()
            }
            FilesMsg::Filter(q) => {
                self.files.model.filter = q;
                Task::none()
            }
            FilesMsg::ToggleExpand(path) => {
                if self.files.model.toggle_expand(&path) {
                    self.fetch_dir(path, 0, false, true)
                } else {
                    Task::none()
                }
            }
            FilesMsg::OpenColumn(col_idx, path) => {
                self.files.menu = None;
                self.files.model.open_in_column(col_idx, path);
                let cwd = self.files.model.cwd.clone();
                self.fetch_dir(cwd, 0, false, false)
            }
            FilesMsg::RowPress(path) => {
                self.files.menu = None;
                let now = std::time::Instant::now();
                let is_double = self.files.last_click.as_ref().is_some_and(|(p, t)| {
                    p == &path && now.duration_since(*t).as_millis() <= DOUBLE_CLICK_MS
                });
                if is_double {
                    self.files.last_click = None;
                    self.files.drag = FileDrag::Idle;
                    return self.handle_files(FilesMsg::OpenEntry(path));
                }
                self.files.last_click = Some((path.clone(), now));

                let order = self.visible_paths_for_selection();
                let mode = if self.shift_held {
                    SelectMode::Range
                } else if self.cmd_held {
                    SelectMode::Toggle
                } else {
                    SelectMode::Single
                };
                self.files.model.select(&path, mode, &order);

                let drag_paths = self.files.model.action_paths(&path);
                self.files.drag = FileDrag::Pending {
                    origin: None,
                    node: self.files.node.clone(),
                    paths: drag_paths,
                };
                if self.files.model.view == ViewMode::Columns {
                    return self.request_selected_preview();
                }
                Task::none()
            }
            FilesMsg::Step(delta) => {
                let order = self.visible_paths_for_selection();
                if order.is_empty() {
                    return Task::none();
                }
                let cur = self
                    .files
                    .model
                    .anchor
                    .as_deref()
                    .or_else(|| self.files.model.selection.iter().next().map(String::as_str))
                    .and_then(|p| order.iter().position(|x| x == p));
                let next_idx = match cur {
                    None => {
                        if delta < 0 {
                            order.len() - 1
                        } else {
                            0
                        }
                    }
                    Some(i) => (i as isize + delta).clamp(0, (order.len() - 1) as isize) as usize,
                };
                let next_path = order[next_idx].clone();
                self.files
                    .model
                    .select(&next_path, SelectMode::Single, &order);
                if self.files.model.view == ViewMode::Columns {
                    return self.request_selected_preview();
                }
                Task::none()
            }
            FilesMsg::OpenSelected => {
                let Some(path) = self
                    .files
                    .model
                    .anchor
                    .clone()
                    .or_else(|| self.files.model.selection.iter().next().cloned())
                else {
                    return Task::none();
                };
                self.handle_files(FilesMsg::OpenEntry(path))
            }
            FilesMsg::OpenEntry(path) => {
                self.files.menu = None;
                if let Some(entry) = self.files.model.find_entry(&path) {
                    if entry.is_dir_like() {
                        return self.handle_files(FilesMsg::Navigate(path));
                    }
                }
                if self.files.node.is_local() {
                    if let Err(e) = protoagent_sys::open_path(&path) {
                        self.push_event(&format!("open failed: {e}"), None);
                    }
                    Task::none()
                } else {
                    self.handle(Msg::Window(WindowMsg::OpenRemote(
                        self.files.node.clone(),
                        path,
                    )))
                }
            }
            FilesMsg::Reveal(path) => {
                self.files.menu = None;
                if !self.files.node.is_local() {
                    self.push_event(&FilesError::LocalOnly.to_string(), None);
                    return Task::none();
                }
                if let Err(e) = protoagent_sys::reveal_path(&path) {
                    self.push_event(&format!("reveal failed: {e}"), None);
                }
                Task::none()
            }
            FilesMsg::CopyPath(path) => {
                self.files.menu = None;
                let paths = self.files.model.action_paths(&path);
                let text = paths.join("\n");
                let ok = super::window::set_clipboard(text);
                let note = if ok {
                    if paths.len() > 1 {
                        format!("copied {} paths", paths.len())
                    } else {
                        "path copied".into()
                    }
                } else {
                    "clipboard unavailable".into()
                };
                self.push_event(&note, None);
                Task::none()
            }
            FilesMsg::CopyFile(path) => {
                self.files.menu = None;
                if !self.files.node.is_local() {
                    self.push_event(&FilesError::LocalOnly.to_string(), None);
                    return Task::none();
                }
                let paths: Vec<std::path::PathBuf> = self
                    .files
                    .model
                    .action_paths(&path)
                    .into_iter()
                    .map(std::path::PathBuf::from)
                    .collect();
                let ok = super::window::set_clipboard_files(&paths);
                let note = if ok {
                    if paths.len() > 1 {
                        format!("copied {} files to clipboard", paths.len())
                    } else {
                        "file copied to clipboard".into()
                    }
                } else {
                    "clipboard file copy unavailable".into()
                };
                self.push_event(&note, None);
                Task::none()
            }
            FilesMsg::InsertIntoSession(path) => {
                self.files.menu = None;
                let Some(t) = self.ws.focused() else {
                    self.push_event("no active session to insert path into", None);
                    return Task::none();
                };
                let target_session = t.session.clone();
                let paths = self.files.model.action_paths(&path);
                self.paste_paths_into_session(&target_session, &self.files.node.clone(), &paths);
                Task::none()
            }
            FilesMsg::Menu(target) => {
                self.files.menu = target;
                Task::none()
            }
            FilesMsg::PromptNewFolder => {
                self.files.menu = None;
                self.files.inline = Some(InlineAction::NewFolder {
                    name: String::new(),
                });
                Task::none()
            }
            FilesMsg::PromptRename(path) => {
                self.files.menu = None;
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.files.inline = Some(InlineAction::Rename { path, name });
                Task::none()
            }
            FilesMsg::PromptDelete(path) => {
                self.files.menu = None;
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone());
                let is_dir = self
                    .files
                    .model
                    .find_entry(&path)
                    .is_some_and(|e| e.kind == protoagent_protocol::FileKind::Dir);
                self.files.inline = Some(InlineAction::ConfirmDelete { path, name, is_dir });
                Task::none()
            }
            FilesMsg::InlineInput(s) => {
                match &mut self.files.inline {
                    Some(InlineAction::NewFolder { name })
                    | Some(InlineAction::Rename { name, .. }) => *name = s,
                    _ => {}
                }
                Task::none()
            }
            FilesMsg::InlineCancel => {
                self.files.inline = None;
                Task::none()
            }
            FilesMsg::InlineSubmit => {
                let Some(action) = self.files.inline.take() else {
                    return Task::none();
                };
                let d = Daemon::for_node(&self.files.node);
                match action {
                    InlineAction::NewFolder { name } => {
                        let name = name.trim().to_string();
                        if name.is_empty()
                            || name.contains('/')
                            || name.contains('\\')
                            || name == "."
                            || name == ".."
                        {
                            self.push_event("invalid folder name", None);
                            return Task::none();
                        }
                        let target = std::path::Path::new(&self.files.model.cwd)
                            .join(&name)
                            .to_string_lossy()
                            .into_owned();
                        perform(
                            move || match d.with_conn(|c| c.create_dir(&target)) {
                                Ok(()) => Ok(format!("created folder {name}")),
                                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                    Err(FilesError::UnsupportedDaemon.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            },
                            |res| Msg::Files(FilesMsg::Mutated(res)),
                        )
                    }
                    InlineAction::Rename { path, name } => {
                        let name = name.trim().to_string();
                        if name.is_empty()
                            || name.contains('/')
                            || name.contains('\\')
                            || name == "."
                            || name == ".."
                        {
                            self.push_event("invalid name", None);
                            return Task::none();
                        }
                        let Some(parent) = std::path::Path::new(&path).parent() else {
                            return Task::none();
                        };
                        let to = parent.join(&name).to_string_lossy().into_owned();
                        if to == path {
                            return Task::none();
                        }
                        perform(
                            move || match d.with_conn(|c| c.rename_path(&path, &to)) {
                                Ok(()) => Ok(format!("renamed to {name}")),
                                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                    Err(FilesError::UnsupportedDaemon.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            },
                            |res| Msg::Files(FilesMsg::Mutated(res)),
                        )
                    }
                    InlineAction::ConfirmDelete { path, name, is_dir } => {
                        self.files.model.selection.remove(&path);
                        perform(
                            move || match d.with_conn(|c| c.delete_path(&path, is_dir)) {
                                Ok(()) => Ok(format!("deleted {name}")),
                                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                    Err(FilesError::UnsupportedDaemon.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            },
                            |res| Msg::Files(FilesMsg::Mutated(res)),
                        )
                    }
                }
            }
            FilesMsg::Mutated(res) => match res {
                Ok(note) => {
                    self.push_event(&note, None);
                    let cwd = self.files.model.cwd.clone();
                    self.fetch_dir(cwd, 0, false, true)
                }
                Err(e) => {
                    self.push_event(&e, None);
                    Task::none()
                }
            },
            FilesMsg::Loaded {
                node,
                path,
                gen,
                append,
                res,
            } => {
                if node != self.files.node {
                    return Task::none();
                }
                match res {
                    Ok(listing) => {
                        let applied = self.files.model.apply_listing(&path, gen, append, listing);
                        if applied && self.files.model.view == ViewMode::Grid {
                            return self.request_visible_thumbs();
                        }
                    }
                    Err(err) => {
                        self.files.model.apply_error(&path, gen, err);
                    }
                }
                Task::none()
            }
            FilesMsg::ThumbLoaded { key, bytes } => {
                let (handle, len) = match bytes {
                    Some(raw) => {
                        let len = raw.len();
                        (decode_thumb(&raw), len)
                    }
                    None => (None, 0),
                };
                self.files.thumbs.insert(key, handle, len);
                if self.files.model.view == ViewMode::Grid {
                    return self.request_visible_thumbs();
                }
                Task::none()
            }
            FilesMsg::PreviewLoaded { key, text } => {
                // ignore stale previews if selection moved away
                let still_selected = self
                    .files
                    .model
                    .selection
                    .iter()
                    .next()
                    .is_some_and(|p| p == &key.path)
                    && self.files.node == key.node;
                if !still_selected {
                    return Task::none();
                }
                self.files.preview = text.map(|s| {
                    let all: Vec<&str> = s.lines().collect();
                    let truncated = all.len() > MAX_TEXT_PREVIEW_LINES;
                    let lines = all
                        .into_iter()
                        .take(MAX_TEXT_PREVIEW_LINES)
                        .map(|l| l.chars().take(120).collect())
                        .collect();
                    TextPreview {
                        key,
                        lines,
                        truncated,
                    }
                });
                Task::none()
            }
            FilesMsg::Pointer(pos) => {
                match &mut self.files.drag {
                    FileDrag::Idle => {}
                    FileDrag::Pending {
                        origin,
                        node,
                        paths,
                    } => match origin {
                        None => *origin = Some(pos),
                        Some(start) => {
                            let dx = pos.x - start.x;
                            let dy = pos.y - start.y;
                            if dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
                                let node = node.clone();
                                let paths = paths.clone();
                                self.files.drag = FileDrag::Active {
                                    at: pos,
                                    node,
                                    paths,
                                    over: None,
                                };
                            }
                        }
                    },
                    FileDrag::Active { at, .. } => *at = pos,
                }
                Task::none()
            }
            FilesMsg::DropHover(pane) => {
                if let FileDrag::Active { over, .. } = &mut self.files.drag {
                    *over = Some(pane);
                }
                Task::none()
            }
            FilesMsg::DropLeave(pane) => {
                if let FileDrag::Active { over, .. } = &mut self.files.drag {
                    if *over == Some(pane) {
                        *over = None;
                    }
                }
                Task::none()
            }
            FilesMsg::DropOnPane(pane) => {
                let drag = std::mem::replace(&mut self.files.drag, FileDrag::Idle);
                let FileDrag::Active { node, paths, .. } = drag else {
                    return Task::none();
                };
                let Some(session) = self.ws.get(pane).and_then(|g| g.key()).cloned() else {
                    return Task::none();
                };
                self.paste_paths_into_session(&session, &node, &paths);
                Task::none()
            }
            FilesMsg::CancelDrag => {
                self.files.drag = FileDrag::Idle;
                Task::none()
            }
        }
    }

    /// Shows `Screen::Files`, remembering the screen to go back to.
    fn enter_files_screen(&mut self) {
        if self.screen != crate::Screen::Files {
            self.files.back = std::mem::replace(&mut self.screen, crate::Screen::Files);
        }
    }

    /// Opens `Screen::Files` on `node` at `path`; the Split dock closes, the screen has the browser.
    fn open_files_at(&mut self, node: NodeId, path: String) -> Task<Msg> {
        let switched_node = self.files.node != node;
        self.enter_files_screen();
        self.files.dock = FilesDock::Closed;
        self.files.menu = None;
        self.files.drag = FileDrag::Idle;
        if switched_node {
            self.files.node = node;
            self.files.model = FileBrowserModel::new(path);
            self.files.thumbs.clear();
        } else {
            self.files.model.root = path.clone();
            self.files.model.navigate(path);
        }
        let cwd = self.files.model.cwd.clone();
        self.fetch_dir(cwd, 0, false, false)
    }

    /// Where the browser opens on a node: its current project there, else its first project on
    /// the rail, else the home folder (local) or `/` (a remote node's home is not known here).
    fn node_files_root(&self, node: &NodeId) -> String {
        if let Some(p) = self.current_project().filter(|p| p.node == *node) {
            return p.path;
        }
        if let Some(c) = self.rail_cards().into_iter().find(|c| c.node == *node) {
            return c.key().path;
        }
        match node.is_local() {
            true => std::env::var("HOME").unwrap_or_else(|_| "/".to_string()),
            false => "/".to_string(),
        }
    }

    fn default_files_root(&self) -> (NodeId, String) {
        if let Some(p) = self.current_project() {
            return (p.node, p.path);
        }
        if let Some(t) = self.ws.focused() {
            return (t.project.node.clone(), t.project.path.clone());
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
        (NodeId::local(), home)
    }

    fn fetch_dir(&mut self, path: String, offset: u32, append: bool, force: bool) -> Task<Msg> {
        let gen = self.files.model.begin_load(&path, force);
        let node = self.files.node.clone();
        let d = Daemon::for_node(&node);
        let req_path = path.clone();
        perform(
            move || match d.with_conn(|c| c.list_files(&req_path, offset, LIST_FILES_LIMIT)) {
                Ok(listing) => Ok(listing),
                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                    Err(FilesError::UnsupportedDaemon)
                }
                Err(e) => {
                    let msg = e.to_string();
                    if msg.to_lowercase().contains("permission denied") {
                        Err(FilesError::PermissionDenied(req_path))
                    } else {
                        Err(FilesError::Daemon(msg))
                    }
                }
            },
            move |res| {
                Msg::Files(FilesMsg::Loaded {
                    node,
                    path,
                    gen,
                    append,
                    res,
                })
            },
        )
    }

    fn ensure_columns_loaded(&mut self) -> Task<Msg> {
        let missing: Vec<String> = self
            .files
            .model
            .columns
            .iter()
            .filter(|p| self.files.model.cache.get_ready(p).is_none())
            .cloned()
            .collect();
        let tasks: Vec<Task<Msg>> = missing
            .into_iter()
            .map(|p| self.fetch_dir(p, 0, false, false))
            .collect();
        Task::batch(tasks)
    }

    fn visible_paths_for_selection(&self) -> Vec<String> {
        match self.files.model.view {
            ViewMode::Tree => self
                .files
                .model
                .tree_rows()
                .into_iter()
                .map(|r| r.entry.path.clone())
                .collect(),
            ViewMode::Table | ViewMode::Grid | ViewMode::Columns => self
                .files
                .model
                .visible_entries(&self.files.model.cwd)
                .into_iter()
                .map(|e| e.path.clone())
                .collect(),
        }
    }

    fn paste_paths_into_session(
        &mut self,
        session: &SessionKey,
        file_node: &NodeId,
        paths: &[String],
    ) {
        if paths.is_empty() {
            return;
        }
        if session.node != *file_node {
            self.push_event(
                "file is on a different node than the target session",
                Some(session.clone()),
            );
            return;
        }
        let Some(t) = self.ws.terms.get(session) else {
            return;
        };
        let bracketed = t.shared.lock().unwrap().bracketed_paste();
        let text = format!(
            "{} ",
            paths
                .iter()
                .map(|p| super::term::quote_path(p))
                .collect::<Vec<_>>()
                .join(" ")
        );
        term_cmd(session, TermCmd::Input(paste_bytes(&text, bracketed)));
        let note = if paths.len() > 1 {
            format!("inserted {} paths into session", paths.len())
        } else {
            "inserted path into session".into()
        };
        self.push_event(&note, Some(session.clone()));
    }

    fn request_selected_preview(&mut self) -> Task<Msg> {
        let Some(sel_path) = self.files.model.selection.iter().next().cloned() else {
            self.files.preview = None;
            return Task::none();
        };
        let Some(entry) = self.files.model.find_entry(&sel_path).cloned() else {
            return Task::none();
        };
        if entry.is_dir_like() || entry.size == 0 || is_image_ext(&entry.ext) {
            self.files.preview = None;
            return Task::none();
        }
        let key = ThumbKey {
            node: self.files.node.clone(),
            path: entry.path.clone(),
            mtime_ms: entry.mtime_ms,
        };
        if self.files.preview.as_ref().is_some_and(|p| p.key == key) {
            return Task::none();
        }
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();
        perform(
            move || {
                let req = protoagent_protocol::Request::ReadFile {
                    path: req_path,
                    offset: 0,
                    len: MAX_TEXT_PREVIEW_BYTES,
                };
                let resp = d.with_conn(|c| c.call(&req)).ok()?;
                let chunk: protoagent_protocol::FileChunk =
                    serde_json::from_value(resp.data?).ok()?;
                let bytes = chunk.bytes().ok()?;
                if bytes.contains(&0) {
                    return None;
                }
                String::from_utf8(bytes).ok()
            },
            move |text| Msg::Files(FilesMsg::PreviewLoaded { key, text }),
        )
    }

    fn request_visible_thumbs(&mut self) -> Task<Msg> {
        if !self.files.thumbs.can_start() {
            return Task::none();
        }
        let node = self.files.node.clone();
        let candidates: Vec<ThumbKey> = self
            .files
            .model
            .visible_entries(&self.files.model.cwd)
            .into_iter()
            .filter(|e| !e.is_dir_like() && e.size > 0 && e.size <= MAX_FILE_FOR_THUMB)
            .filter(|e| is_image_ext(&e.ext))
            .map(|e| ThumbKey {
                node: node.clone(),
                path: e.path.clone(),
                mtime_ms: e.mtime_ms,
            })
            .filter(|k| self.files.thumbs.get(k).is_none() && !self.files.thumbs.is_pending(k))
            .collect();

        let mut tasks = Vec::new();
        for key in candidates {
            if !self.files.thumbs.can_start() {
                break;
            }
            self.files.thumbs.mark_in_flight(key.clone());
            let d = Daemon::for_node(&key.node);
            let req_path = key.path.clone();
            tasks.push(perform(
                move || {
                    let mut buf = Vec::new();
                    match d.with_conn(|c| c.read_file(&req_path, &mut buf)) {
                        Ok(_) => Some(buf),
                        Err(_) => None,
                    }
                },
                move |bytes| Msg::Files(FilesMsg::ThumbLoaded { key, bytes }),
            ));
        }
        Task::batch(tasks)
    }
}

/// Decodes raw image bytes into a downscaled RGBA handle for Grid thumbnails.
fn decode_thumb(raw: &[u8]) -> Option<ImageHandle> {
    let img = image::load_from_memory(raw).ok()?;
    let thumb = img.thumbnail(96, 96).to_rgba8();
    let (w, h) = thumb.dimensions();
    Some(ImageHandle::from_rgba(w, h, thumb.into_raw()))
}

#[cfg(test)]
mod tests {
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
}
