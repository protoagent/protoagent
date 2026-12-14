//! File browser state: thumbnails, inline prompts, drag state, `FilesUi` and `FilesMsg`.

use super::*;

/// Cached inline text preview for the currently selected file in Columns mode.
#[derive(Debug, Clone)]
pub struct TextPreview {
    pub key: ThumbKey,
    pub lines: Vec<String>,
    pub truncated: bool,
}

/// Inline prompt bar active inside the file browser (create file/folder, rename, or delete).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineAction {
    NewFile {
        name: String,
    },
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

/// Side effect applied to open editor tabs after a successful filesystem mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationEffect {
    None,
    Renamed {
        node: NodeId,
        from: String,
        to: String,
    },
    Deleted {
        node: NodeId,
        path: String,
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

/// Cached recursive project file list for project-wide Quick Open (`Ctrl+P`).
#[derive(Debug, Clone)]
pub struct ProjectFileIndex {
    pub node: NodeId,
    pub root: String,
    pub files: Vec<String>,
    pub truncated: bool,
}

/// Sidebar project-wide text search (`Ctrl+Shift+F`) backed by `Request::SearchFiles`.
#[derive(Debug, Clone)]
pub struct ProjectSearch {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub include_glob: String,
    pub replace: String,
    pub confirm_replace: bool,
    pub replacing: bool,
    pub loading: bool,
    pub matches: Vec<protoagent_protocol::FileSearchMatch>,
    pub truncated: bool,
    pub error: Option<String>,
    pub gen: u64,
    pub input_id: iced::widget::Id,
}

impl Default for ProjectSearch {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            case_sensitive: false,
            regex: false,
            include_glob: String::new(),
            replace: String::new(),
            confirm_replace: false,
            replacing: false,
            loading: false,
            matches: Vec::new(),
            truncated: false,
            error: None,
            gen: 0,
            input_id: iced::widget::Id::unique(),
        }
    }
}

/// Complete file browser UI state owned by [`App`].
#[derive(Debug)]
pub struct FilesUi {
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
    /// Open file tabs, code editor, Markdown preview, and divider drag state.
    pub editor: EditorTabs,
    /// Cached recursive project files for Quick Open.
    pub project_files: Option<ProjectFileIndex>,
    /// the `(node, root)` whose index is being loaded; an answer for another is dropped
    pub project_files_loading: Option<(NodeId, String)>,
    /// Project-wide full-text search state (`Ctrl+Shift+F`).
    pub search: ProjectSearch,
    /// Working-tree git status badges keyed by absolute file path for the current repo.
    pub git_status: HashMap<String, protoagent_protocol::GitFileStatus>,
    pub(super) git_status_in_flight: bool,
    pub(super) git_status_tick: u8,
    pub(super) last_click: Option<(String, std::time::Instant)>,
}

impl Default for FilesUi {
    fn default() -> Self {
        let root = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
        Self {
            node: NodeId::local(),
            model: FileBrowserModel::new(root),
            drag: FileDrag::Idle,
            menu: None,
            thumbs: ThumbCache::default(),
            preview: None,
            inline: None,
            editor: EditorTabs::default(),
            project_files: None,
            project_files_loading: None,
            search: ProjectSearch::default(),
            git_status: HashMap::new(),
            git_status_in_flight: false,
            git_status_tick: 0,
            last_click: None,
        }
    }
}

/// File browser messages, `Msg::Files`.
#[derive(Debug, Clone)]
pub enum FilesMsg {
    /// opens the browser's workspace tab, or closes it when it is shown and focused
    Toggle,
    OpenAt(NodeId, String),
    /// opens the browser's tab on a node, at its default folder
    OpenNode(NodeId),
    /// closes the browser's tab
    Close,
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
    PromptNewFile,
    PromptNewFolder,
    PromptRename(String),
    PromptDelete(String),
    InlineInput(String),
    InlineSubmit,
    InlineCancel,
    Mutated {
        res: Result<String, String>,
        effect: MutationEffect,
    },
    FileCreated(Result<String, String>),
    /// Opens the project-wide text search sidebar (`Ctrl+Shift+F`).
    OpenProjectSearch,
    CloseProjectSearch,
    SearchQuery(String),
    SearchToggleCase,
    SearchToggleRegex,
    SearchGlob(String),
    SearchSubmit,
    ReplaceQuery(String),
    ReplaceRequest,
    ReplaceConfirm,
    ReplaceCancel,
    ReplaceDone(Result<protoagent_protocol::ReplaceFilesResult, String>),
    SearchLoaded {
        gen: u64,
        res: Result<protoagent_protocol::SearchFilesResult, String>,
    },
    ProjectFilesLoaded {
        node: NodeId,
        root: String,
        res: Result<protoagent_protocol::FindFilesResult, String>,
    },
    /// Background `GitRepoStatus` update for the current browser root.
    GitStatusLoaded {
        node: NodeId,
        entries: HashMap<String, protoagent_protocol::GitFileStatus>,
    },
    Editor(EditorMsg),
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
