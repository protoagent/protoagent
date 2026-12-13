//! Built-in file viewer & code editor tabs inside the Files workspace tab:
//! - `iced_code_editor::CodeEditor` (syntax highlighting via `two-face`, line numbers, search &
//!   replace, folding, undo/redo, multi-cursor, live JSON/TOML/YAML diagnostics)
//! - Interactive Markdown preview & Split mode (`components::markdown`: GFM tables, clickable
//!   tasklist checkboxes, heading outline, `#anchor` jumps, proportional scroll sync, relative
//!   images loaded via daemon)
//! - Full-size image viewer & paged read-only viewer for large files (> 2 MiB)
//! - Optimistic-locked atomic saves via `Request::WriteFile`, external `mtime_ms` auto-reload on
//!   focus/tab switch, rename/delete tab sync, resizable splits, and dirty-close guards.

use super::diff::{parse_unified_diff, unified_diff_rows, DiffOverlay};
use super::lsp::{file_uri_to_path, LspHub};
use super::validate::{format_config, validate_config};
use super::*;
use iced::widget::image::Handle as ImageHandle;
use iced_code_editor::{
    CodeEditor, Diagnostic, IndentStyle, LspEvent, LspOverlayMessage, LspOverlayState,
    Message as CodeMsg, VirtualText,
};
use protoagent_protocol::{FileEntry, GitFileDiffResult, GitLineKind, READ_CHUNK};
use protoagent_ui_lib::components::markdown::toggle_task_in_source;
use protoagent_ui_lib::components::MdDoc;
use protoagent_ui_lib::files_model::{
    is_image_ext, is_markdown_ext, looks_binary, resolve_relative_path, syntax_for_path,
    FilesError, LoadGen, MdMode, LARGE_FILE_PAGE_BYTES, MAX_EDIT_FILE_BYTES, MAX_IMAGE_VIEW_BYTES,
};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Maximum open file tabs retained at once (oldest clean tab is evicted when exceeded).
const MAX_OPEN_TABS: usize = 16;

/// Default width of the Explorer sidebar when editor tabs are open.
pub const DEFAULT_SIDEBAR_W: f32 = 280.0;
/// Minimum Explorer sidebar width when dragging the divider.
pub const MIN_SIDEBAR_W: f32 = 180.0;
/// Maximum Explorer sidebar width when dragging the divider.
pub const MAX_SIDEBAR_W: f32 = 520.0;
/// Default split ratio (left code editor share) in Markdown Split mode.
pub const DEFAULT_SPLIT_RATIO: f32 = 0.5;

/// Identity of an open file tab across fleet nodes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileTabKey {
    pub node: NodeId,
    pub path: String,
}

/// Which divider inside the Files tab is currently being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorDivider {
    Sidebar,
    MdSplit,
}

/// State of an editable text or Markdown file tab.
pub struct TextDoc {
    pub editor: CodeEditor,
    pub syntax: &'static str,
    pub is_markdown: bool,
    pub md_mode: MdMode,
    pub md_doc: Option<MdDoc>,
    /// Scrollable ID for proportional Split scroll synchronization.
    pub md_scroll_id: iced::widget::Id,
    /// Whether the Markdown headings outline popover is open.
    pub outline_open: bool,
    /// Text snapshot that `md_doc` was last parsed from, avoiding redundant reparses.
    md_rendered_src: String,
    /// Decoded relative/local images referenced inside a Markdown preview.
    pub md_images: HashMap<String, Option<ImageHandle>>,
    md_images_in_flight: HashSet<String>,
    /// Live config validation diagnostics (JSON / TOML / YAML).
    pub diagnostics: Vec<Diagnostic>,
    pub mtime_ms: Option<i64>,
    pub size: u64,
    pub saving: bool,
    /// hash of the text a save in flight writes: the tab is clean after it only if unchanged
    pub saving_hash: Option<u64>,
    pub can_write: bool,
    pub conflict: Option<String>,
    pub deleted_on_disk: bool,
    pub save_error: Option<String>,
    /// Working-tree git diff vs `HEAD` for gutter/virtual markers and diff overlay.
    pub git_diff: Option<GitFileDiffResult>,
    /// Active inline diff overlay (conflict with disk or git diff vs `HEAD`).
    pub diff_view: Option<DiffOverlay>,
    /// Attached local LSP server name (e.g. `"rust-analyzer"`), if active.
    pub lsp_server: Option<&'static str>,
    /// Hover tooltip & completion menu state for the attached local LSP server.
    pub lsp_overlay: LspOverlayState,
}

impl std::fmt::Debug for TextDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextDoc")
            .field("syntax", &self.syntax)
            .field("is_markdown", &self.is_markdown)
            .field("md_mode", &self.md_mode)
            .field("modified", &self.editor.is_modified())
            .field("diagnostics", &self.diagnostics.len())
            .field("mtime_ms", &self.mtime_ms)
            .field("size", &self.size)
            .field("saving", &self.saving)
            .field("deleted_on_disk", &self.deleted_on_disk)
            .finish()
    }
}

struct TextDocInit<'a> {
    path: &'a str,
    text: &'a str,
    mtime_ms: Option<i64>,
    size: u64,
    edit: bool,
    can_write: bool,
    prefs: &'a crate::persist::EditorPrefs,
    forced_md_mode: Option<MdMode>,
}

impl TextDoc {
    fn new(init: TextDocInit<'_>) -> Self {
        let TextDocInit {
            path,
            text,
            mtime_ms,
            size,
            edit,
            can_write,
            prefs,
            forced_md_mode,
        } = init;
        let ext = std::path::Path::new(path)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let is_markdown = is_markdown_ext(&ext);
        let syntax = syntax_for_path(path);
        let mut editor = CodeEditor::new(text, syntax);
        editor.set_theme(theme::code_editor_style());
        editor.set_font(theme::MONO);
        editor.set_line_numbers_enabled(true);
        editor.set_search_replace_enabled(true);
        editor.set_folding_enabled(true);
        editor.set_bracket_match_highlight_enabled(true);
        editor.set_auto_indent_enabled(true);
        editor.set_auto_close_brackets(true);
        editor.set_diagnostics_enabled(true);
        editor.set_virtual_text_enabled(true);
        editor.set_wrap_enabled(is_markdown);
        editor.set_vim_enabled(prefs.vim_default);
        apply_prefs_to_editor(&mut editor, prefs);
        editor.mark_saved();

        let diagnostics = validate_config(path, text);
        editor.set_diagnostics(diagnostics.clone());

        let md_mode = if is_markdown {
            if let Some(m) = forced_md_mode {
                m
            } else if edit {
                MdMode::Split
            } else {
                match prefs.md_default.as_str() {
                    "split" => MdMode::Split,
                    "source" => MdMode::Source,
                    _ => MdMode::Preview,
                }
            }
        } else {
            MdMode::Source
        };
        let (md_doc, md_rendered_src) = if is_markdown {
            (Some(MdDoc::parse(text)), text.to_string())
        } else {
            (None, String::new())
        };

        Self {
            editor,
            syntax,
            is_markdown,
            md_mode,
            md_doc,
            md_scroll_id: iced::widget::Id::unique(),
            outline_open: false,
            md_rendered_src,
            md_images: HashMap::new(),
            md_images_in_flight: HashSet::new(),
            diagnostics,
            mtime_ms,
            size,
            saving: false,
            saving_hash: None,
            can_write,
            conflict: None,
            deleted_on_disk: false,
            save_error: None,
            git_diff: None,
            diff_view: None,
            lsp_server: None,
            lsp_overlay: LspOverlayState::new(),
        }
    }

    /// Updates subtle end-of-line virtual markers for git working-tree changes against `HEAD`.
    pub fn apply_git_markers(&mut self) {
        let Some(diff) = &self.git_diff else {
            self.editor.clear_virtual_text("git");
            return;
        };
        if !diff.tracked || diff.lines.is_empty() {
            self.editor.clear_virtual_text("git");
            return;
        }
        let items: Vec<VirtualText> = diff
            .lines
            .iter()
            .take(500)
            .map(|c| {
                let (marker, color) = match c.kind {
                    GitLineKind::Added => ("  +", theme::POS),
                    GitLineKind::Modified => ("  ~", theme::MD_LINK),
                    GitLineKind::Deleted => ("  -", theme::NEG),
                };
                VirtualText {
                    line: c.line.saturating_sub(1) as usize,
                    column: usize::MAX,
                    text: marker.to_string(),
                    color,
                }
            })
            .collect();
        self.editor.set_virtual_text("git", items);
    }

    /// Re-applies live [`crate::persist::EditorPrefs`] to this editor instance.
    pub fn apply_prefs(&mut self, prefs: &crate::persist::EditorPrefs) {
        apply_prefs_to_editor(&mut self.editor, prefs);
    }

    pub fn is_dirty(&self) -> bool {
        self.editor.is_modified()
    }

    /// Re-runs live config diagnostics and updates `CodeEditor` underlines.
    pub fn refresh_diagnostics(&mut self, path: &str) {
        let content = self.editor.content();
        let diags = validate_config(path, &content);
        self.editor.set_diagnostics(diags.clone());
        self.diagnostics = diags;
    }

    /// Re-parses `md_doc` if this is a Markdown file with a visible preview and the buffer changed.
    fn sync_markdown_preview(&mut self) -> bool {
        if !self.is_markdown || self.md_mode == MdMode::Source {
            return false;
        }
        let current = self.editor.content();
        if current == self.md_rendered_src && self.md_doc.is_some() {
            return false;
        }
        self.md_doc = Some(MdDoc::parse(&current));
        self.md_rendered_src = current;
        true
    }
}

/// Content state of one open file tab.
#[derive(Debug)]
pub enum TabBody {
    Loading,
    Text(Box<TextDoc>),
    /// Read-only paged view of a large text file (> 2 MiB) loaded one 64 KiB page at a time.
    LargeText {
        text: String,
        offset: u64,
        total_size: u64,
        page_len: usize,
        loading_page: bool,
        search_query: String,
        search_loading: bool,
        search_matches: Vec<protoagent_protocol::FileSearchMatch>,
        search_error: Option<String>,
    },
    Image {
        handle: ImageHandle,
        size: u64,
        width: u32,
        height: u32,
    },
    Unsupported {
        reason: String,
        size: u64,
    },
    Error(String),
}

/// One open file tab inside the Files viewer/editor pane.
#[derive(Debug)]
pub struct OpenFileTab {
    pub key: FileTabKey,
    pub name: String,
    pub gen: LoadGen,
    pub body: TabBody,
    /// Single-click preview tab (italic title; replaced by the next preview click until pinned
    /// or edited).
    pub preview: bool,
    /// Restored Markdown mode to apply once async loading completes.
    pub restored_md_mode: Option<MdMode>,
    /// Deferred `(0-based line, 0-based col)` jump applied as soon as the file finishes loading.
    pub pending_jump: Option<(usize, usize)>,
}

impl OpenFileTab {
    pub fn is_dirty(&self) -> bool {
        matches!(&self.body, TabBody::Text(d) if d.is_dirty())
    }

    pub fn text_doc(&self) -> Option<&TextDoc> {
        match &self.body {
            TabBody::Text(d) => Some(d),
            _ => None,
        }
    }

    pub fn text_doc_mut(&mut self) -> Option<&mut TextDoc> {
        match &mut self.body {
            TabBody::Text(d) => Some(d),
            _ => None,
        }
    }
}

/// Result payload returned from the async file reader task.
#[derive(Debug, Clone)]
pub enum LoadedFile {
    Text {
        text: String,
        mtime_ms: Option<i64>,
        size: u64,
        can_write: bool,
    },
    LargeText {
        text: String,
        offset: u64,
        total_size: u64,
        page_len: usize,
    },
    Image {
        bytes: Vec<u8>,
        size: u64,
    },
    Unsupported {
        reason: String,
        size: u64,
    },
    /// Path turned out to be a directory (e.g. clicked from a Markdown link): navigate Explorer.
    Directory(String),
}

/// Typed save failure distinguishing optimistic-lock conflicts from general daemon errors.
#[derive(Debug, Clone)]
pub enum SaveError {
    Conflict(String),
    UnsupportedDaemon,
    Other(String),
}

/// Outcome of a background `StatFile` check for external edits.
#[derive(Debug, Clone)]
pub enum ExternalStat {
    Entry(FileEntry),
    Missing,
    Error,
}

/// Editor tab manager owned by [`crate::app::FilesUi`].
#[derive(Debug)]
pub struct EditorTabs {
    pub tabs: Vec<OpenFileTab>,
    pub active: Option<usize>,
    /// Whether the file explorer list stays visible beside the editor pane.
    pub sidebar_open: bool,
    /// Width (px) of the Explorer sidebar when editor tabs are open; persisted in `ui.json`.
    pub sidebar_w: f32,
    /// Left pane share (0.25..0.75) in Markdown Split mode.
    pub md_split_ratio: f32,
    /// Active divider drag inside the Files tab, if any.
    pub dragging_divider: Option<EditorDivider>,
    /// Last pointer X used for relative divider drag updates.
    drag_last_x: Option<f32>,
    /// Tab index whose right-click context menu is currently open.
    pub tab_menu: Option<usize>,
    /// Tab index waiting for unsaved-changes close confirmation.
    pub confirm_close: Option<usize>,
    /// Confirmation guard when closing the entire `Files` workspace tab while tabs are dirty.
    pub confirm_close_all: bool,
    /// Optional local-node LSP server manager (`prefs.editor.lsp_enabled`).
    pub lsp: LspHub,
    ext_check_in_flight: bool,
    next_gen: u64,
}

impl Default for EditorTabs {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            sidebar_open: true,
            sidebar_w: DEFAULT_SIDEBAR_W,
            md_split_ratio: DEFAULT_SPLIT_RATIO,
            dragging_divider: None,
            drag_last_x: None,
            tab_menu: None,
            confirm_close: None,
            confirm_close_all: false,
            lsp: LspHub::default(),
            ext_check_in_flight: false,
            next_gen: 1,
        }
    }
}

impl EditorTabs {
    fn alloc_gen(&mut self) -> LoadGen {
        let g = LoadGen(self.next_gen);
        self.next_gen = self.next_gen.saturating_add(1);
        g
    }

    pub fn has_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }

    pub fn is_any_dirty(&self) -> bool {
        self.tabs.iter().any(OpenFileTab::is_dirty)
    }

    pub fn active_tab(&self) -> Option<&OpenFileTab> {
        self.active.and_then(|i| self.tabs.get(i))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut OpenFileTab> {
        self.active.and_then(|i| self.tabs.get_mut(i))
    }

    pub fn active_path_on(&self, node: &NodeId) -> Option<&str> {
        self.active_tab()
            .filter(|t| &t.key.node == node)
            .map(|t| t.key.path.as_str())
    }

    pub fn find_tab(&self, key: &FileTabKey) -> Option<usize> {
        self.tabs.iter().position(|t| &t.key == key)
    }

    /// True while the active code editor canvas or one of its dialogs holds keyboard focus.
    pub fn has_editor_focus(&self) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        let TabBody::Text(doc) = &tab.body else {
            return false;
        };
        if doc.is_markdown && doc.md_mode == MdMode::Preview {
            return false;
        }
        doc.editor.is_focused() || doc.editor.is_dialog_open()
    }

    /// Drops canvas focus from the active editor (called when interacting with sibling UI).
    pub fn blur_active(&mut self) {
        if let Some(tab) = self.active_tab_mut() {
            if let TabBody::Text(doc) = &mut tab.body {
                doc.editor.lose_focus();
                doc.outline_open = false;
            }
        }
    }

    /// Cycles active tab by `delta` (+1 next, -1 previous), wrapping around.
    pub fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len();
        if n <= 1 {
            return;
        }
        self.blur_active();
        let cur = self.active.unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(n as isize) as usize;
        self.active = Some(next);
        self.confirm_close = None;
    }

    /// Updates any open tab matching `(node, from)` (or nested inside a renamed directory) to `to`.
    pub fn sync_renamed(&mut self, node: &NodeId, from: &str, to: &str) {
        let from_prefix = format!("{from}/");
        for tab in &mut self.tabs {
            if &tab.key.node != node {
                continue;
            }
            let new_path = if tab.key.path == from {
                Some(to.to_string())
            } else {
                tab.key
                    .path
                    .strip_prefix(&from_prefix)
                    .map(|rest| format!("{to}/{rest}"))
            };
            if let Some(np) = new_path {
                tab.key.path = np.clone();
                tab.name = std::path::Path::new(&np)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| np.clone());
                if let TabBody::Text(doc) = &mut tab.body {
                    let ext = std::path::Path::new(&np)
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    let syn = syntax_for_path(&np);
                    if syn != doc.syntax {
                        doc.syntax = syn;
                        doc.editor.set_syntax(syn);
                    }
                    doc.is_markdown = is_markdown_ext(&ext);
                    doc.deleted_on_disk = false;
                    doc.refresh_diagnostics(&np);
                    doc.sync_markdown_preview();
                }
            }
        }
    }

    /// Marks any open tab whose file (or parent directory) was deleted from disk.
    pub fn mark_deleted(&mut self, node: &NodeId, deleted: &str) {
        let prefix = format!("{deleted}/");
        for tab in &mut self.tabs {
            if &tab.key.node != node {
                continue;
            }
            if tab.key.path == deleted || tab.key.path.starts_with(&prefix) {
                if let TabBody::Text(doc) = &mut tab.body {
                    doc.deleted_on_disk = true;
                    doc.mtime_ms = None;
                }
            }
        }
    }

    /// Serializes open file tabs for `ui.json` persistence.
    pub fn saved_tabs(&self) -> Vec<crate::persist::SavedFileTab> {
        self.tabs
            .iter()
            .map(|t| {
                let md_mode = t
                    .text_doc()
                    .filter(|d| d.is_markdown)
                    .map(|d| match d.md_mode {
                        MdMode::Preview => "preview",
                        MdMode::Split => "split",
                        MdMode::Source => "source",
                    })
                    .unwrap_or("")
                    .to_string();
                crate::persist::SavedFileTab {
                    path: t.key.path.clone(),
                    node: if t.key.node.is_local() {
                        String::new()
                    } else {
                        t.key.node.as_str().to_string()
                    },
                    md_mode,
                    preview: t.preview,
                }
            })
            .collect()
    }

    /// Pins a preview tab so subsequent single-clicks open in a new preview tab instead.
    pub fn pin_tab(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.preview = false;
        }
    }

    /// Moves tab `idx` left (`delta < 0`) or right (`delta > 0`) by one position.
    pub fn move_tab(&mut self, idx: usize, delta: isize) {
        let len = self.tabs.len();
        if idx >= len || len <= 1 {
            return;
        }
        let target = (idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        if target == idx {
            return;
        }
        let tab = self.tabs.remove(idx);
        self.tabs.insert(target, tab);
        self.active = self.active.map(|a| {
            if a == idx {
                target
            } else if idx < target && a > idx && a <= target {
                a - 1
            } else if target < idx && a >= target && a < idx {
                a + 1
            } else {
                a
            }
        });
        self.tab_menu = None;
    }

    /// Closes all unmodified tabs except `keep` (dirty tabs stay open to avoid data loss).
    pub fn close_other_tabs(&mut self, keep: usize) {
        if keep >= self.tabs.len() {
            return;
        }
        let keep_key = self.tabs[keep].key.clone();
        self.tabs.retain(|t| t.key == keep_key || t.is_dirty());
        self.active = self.tabs.iter().position(|t| t.key == keep_key).or(Some(0));
        self.tab_menu = None;
        self.confirm_close = None;
    }

    /// Closes every unmodified tab.
    pub fn close_saved_tabs(&mut self) {
        let active_key = self.active_tab().map(|t| t.key.clone());
        self.tabs.retain(OpenFileTab::is_dirty);
        self.tab_menu = None;
        self.confirm_close = None;
        if self.tabs.is_empty() {
            self.active = None;
            self.sidebar_open = true;
            self.confirm_close_all = false;
        } else {
            self.active = active_key
                .and_then(|k| self.tabs.iter().position(|t| t.key == k))
                .or(Some(0));
        }
    }

    /// Removes tab `idx` and keeps `active` valid.
    pub fn remove_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if let TabBody::Text(doc) = &mut self.tabs[idx].body {
            doc.editor.lose_focus();
        }
        self.tabs.remove(idx);
        self.tab_menu = None;
        self.confirm_close = None;
        if self.tabs.is_empty() {
            self.active = None;
            self.sidebar_open = true;
            self.confirm_close_all = false;
        } else {
            let next = match self.active {
                Some(a) if a > idx => a - 1,
                Some(a) if a >= self.tabs.len() => self.tabs.len() - 1,
                Some(a) => a,
                None => 0,
            };
            self.active = Some(next);
        }
    }

    /// Evicts the oldest unmodified non-active tab when at capacity.
    fn evict_if_full(&mut self) {
        if self.tabs.len() < MAX_OPEN_TABS {
            return;
        }
        if let Some(victim) = self
            .tabs
            .iter()
            .enumerate()
            .find(|(i, t)| Some(*i) != self.active && !t.is_dirty())
            .map(|(i, _)| i)
        {
            self.remove_tab(victim);
        }
    }
}

/// Messages for the built-in file viewer & editor (`FilesMsg::Editor`).
#[derive(Debug, Clone)]
pub enum EditorMsg {
    /// Opens `path` on the browser's current node (`edit = true` opens Markdown in Split mode).
    Open {
        path: String,
        edit: bool,
    },
    /// Opens `path` on `node` (Quick Open: the project's node, not the browser's).
    OpenOn {
        node: NodeId,
        path: String,
    },
    /// Opens `path` into the reusable preview tab (italic title); pins if already open.
    OpenPreview(String),
    /// Opens `path` and jumps cursor to 0-based `(line, col)`.
    OpenAtLine {
        path: String,
        line: usize,
        col: usize,
    },
    /// Explicitly opens `path` with the OS default application (or remote download).
    OpenExternal(String),
    SelectTab(usize),
    PinTab(usize),
    TabMenu(Option<usize>),
    MoveTab(usize, isize),
    CloseOtherTabs(usize),
    CloseSavedTabs,
    CycleTab(isize),
    CloseTab(usize),
    ConfirmDiscard(usize),
    ConfirmSaveAndClose(usize),
    CancelClose,
    ConfirmCloseWorkspace,
    CancelCloseWorkspace,
    ToggleSidebar,
    /// Starts or ends dragging one of the internal split dividers.
    DividerDrag(Option<EditorDivider>),
    /// Pointer move while dragging an internal divider.
    DividerMove(iced::Point),
    Loaded {
        key: FileTabKey,
        gen: LoadGen,
        edit: bool,
        res: Result<LoadedFile, FilesError>,
    },
    /// Loads a different 64 KiB page of an open `TabBody::LargeText` file.
    LargePage(u64),
    LargePageLoaded {
        key: FileTabKey,
        res: Result<(u64, String, u64, usize), String>,
    },
    /// In-file search inside a `TabBody::LargeText` (>2 MiB) file via streaming `SearchFiles`.
    LargeSearchQuery(String),
    LargeSearchSubmit,
    LargeSearchLoaded {
        key: FileTabKey,
        res: Result<protoagent_protocol::SearchFilesResult, String>,
    },
    Event(CodeMsg),
    /// Reads the system clipboard and dispatches `CodeMsg::Paste` (used for non-Latin `Ctrl+V`).
    PasteClipboard,
    /// Interaction with the local LSP hover / completion overlay.
    LspOverlay(LspOverlayMessage),
    /// Requests LSP completions at the cursor (`Ctrl+Space`).
    LspRequestCompletion,
    /// Requests LSP Go to Definition at the cursor (`F12`).
    LspGotoDefinition,
    Save {
        force: bool,
    },
    Saved {
        key: FileTabKey,
        close_after: bool,
        res: Result<FileEntry, SaveError>,
    },
    Reload,
    /// Result of background `StatFile` external-change check.
    ExternalChecked {
        key: FileTabKey,
        stat: ExternalStat,
    },
    /// Background `GitFileDiff` result for an open text tab.
    GitDiffLoaded {
        key: FileTabKey,
        diff: Option<GitFileDiffResult>,
    },
    /// Opens an inline diff comparing the current unsaved buffer with the file on disk.
    ShowConflictDiff,
    ConflictDiffLoaded {
        key: FileTabKey,
        disk: Result<String, String>,
    },
    /// Toggles the inline Git diff view (`git diff HEAD -- <file>`) for the active tab.
    ShowGitDiff,
    CloseDiff,
    SetMdMode(MdMode),
    CycleMdMode,
    SetOutline(bool),
    JumpToLine(usize),
    ToggleMdTask(Range<usize>),
    ToggleWrap,
    ToggleVim,
    /// Formats the active JSON / TOML document (preserves undo history and cursor).
    Format,
    OpenSearch,
    MdLink(String),
    MdCopyCode(String),
    MdImageLoaded {
        key: FileTabKey,
        url: String,
        bytes: Option<Vec<u8>>,
    },
}

impl App {
    pub(crate) fn handle_editor(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
            EditorMsg::Open { path, edit } => self.open_file_in_editor(path, edit),
            EditorMsg::OpenOn { node, path } => self.open_file_on(node, path, false),
            EditorMsg::OpenPreview(path) => self.open_file_preview(path),
            EditorMsg::OpenAtLine { path, line, col } => self.open_file_at_line(path, line, col),
            EditorMsg::OpenExternal(path) => self.open_file_externally(path),
            EditorMsg::SelectTab(idx) => {
                if idx < self.files.editor.tabs.len() {
                    self.focus_files_workspace_tab();
                    self.files.editor.blur_active();
                    self.files.editor.active = Some(idx);
                    self.files.editor.tab_menu = None;
                    self.files.editor.confirm_close = None;
                    return self.check_active_tab_external();
                }
                Task::none()
            }
            EditorMsg::PinTab(idx) => {
                self.files.editor.pin_tab(idx);
                self.files.editor.tab_menu = None;
                Task::none()
            }
            EditorMsg::TabMenu(menu) => {
                self.files.editor.tab_menu = menu;
                Task::none()
            }
            EditorMsg::MoveTab(idx, delta) => {
                self.files.editor.move_tab(idx, delta);
                Task::none()
            }
            EditorMsg::CloseOtherTabs(keep) => {
                self.files.editor.close_other_tabs(keep);
                Task::none()
            }
            EditorMsg::CloseSavedTabs => {
                self.files.editor.close_saved_tabs();
                Task::none()
            }
            EditorMsg::CycleTab(delta) => {
                self.files.editor.cycle_tab(delta);
                self.check_active_tab_external()
            }
            EditorMsg::CloseTab(idx) => {
                let Some(tab) = self.files.editor.tabs.get(idx) else {
                    return Task::none();
                };
                if tab.is_dirty() {
                    self.files.editor.active = Some(idx);
                    self.files.editor.confirm_close = Some(idx);
                } else {
                    self.files.editor.remove_tab(idx);
                }
                Task::none()
            }
            EditorMsg::ConfirmDiscard(idx) => {
                self.files.editor.remove_tab(idx);
                Task::none()
            }
            EditorMsg::ConfirmSaveAndClose(idx) => {
                if idx < self.files.editor.tabs.len() {
                    self.files.editor.active = Some(idx);
                    self.files.editor.confirm_close = None;
                    return self.save_active_tab(false, true);
                }
                Task::none()
            }
            EditorMsg::CancelClose => {
                self.files.editor.confirm_close = None;
                Task::none()
            }
            EditorMsg::ConfirmCloseWorkspace => {
                self.files.editor.confirm_close_all = false;
                self.files.editor.tabs.clear();
                self.files.editor.active = None;
                self.files.editor.confirm_close = None;
                self.files.menu = None;
                self.files.drag = FileDrag::Idle;
                self.ws.close_session(&SessionKey::files());
                self.after_close()
            }
            EditorMsg::CancelCloseWorkspace => {
                self.files.editor.confirm_close_all = false;
                Task::none()
            }
            EditorMsg::ToggleSidebar => {
                self.files.editor.sidebar_open = !self.files.editor.sidebar_open;
                Task::none()
            }
            EditorMsg::DividerDrag(which) => {
                self.files.editor.dragging_divider = which;
                self.files.editor.drag_last_x = None;
                Task::none()
            }
            EditorMsg::DividerMove(pt) => {
                let Some(div) = self.files.editor.dragging_divider else {
                    return Task::none();
                };
                let prev = self.files.editor.drag_last_x.replace(pt.x);
                let Some(prev_x) = prev else {
                    return Task::none();
                };
                let dx = pt.x - prev_x;
                match div {
                    EditorDivider::Sidebar => {
                        self.files.editor.sidebar_w =
                            (self.files.editor.sidebar_w + dx).clamp(MIN_SIDEBAR_W, MAX_SIDEBAR_W);
                    }
                    EditorDivider::MdSplit => {
                        let avail = self.editor_pane_width().max(320.0);
                        self.files.editor.md_split_ratio =
                            (self.files.editor.md_split_ratio + dx / avail).clamp(0.25, 0.75);
                    }
                }
                Task::none()
            }
            EditorMsg::Loaded {
                key,
                gen,
                edit,
                res,
            } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                if self.files.editor.tabs[idx].gen != gen {
                    return Task::none();
                }
                match res {
                    Ok(LoadedFile::Text {
                        text,
                        mtime_ms,
                        size,
                        can_write,
                    }) => {
                        let forced_md = self.files.editor.tabs[idx].restored_md_mode.take();
                        let mut doc = TextDoc::new(TextDocInit {
                            path: &key.path,
                            text: &text,
                            mtime_ms,
                            size,
                            edit,
                            can_write,
                            prefs: &self.prefs.editor,
                            forced_md_mode: forced_md,
                        });
                        doc.editor
                            .set_reveal_in_file_manager_enabled(key.node.is_local());
                        if !doc.is_markdown || edit {
                            doc.editor.request_focus();
                        }
                        self.files.editor.tabs[idx].body = TabBody::Text(Box::new(doc));
                        self.attach_lsp_for_tab(idx);
                        let mut tasks = vec![self.request_md_images(idx), self.fetch_git_diff(key)];
                        if let Some((line, col)) = self.files.editor.tabs[idx].pending_jump.take() {
                            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                                if doc.is_markdown && doc.md_mode == MdMode::Preview {
                                    doc.md_mode = MdMode::Split;
                                }
                                doc.editor.request_focus();
                                tasks.push(
                                    doc.editor
                                        .update(&CodeMsg::GotoPosition(line, col))
                                        .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m)))),
                                );
                            }
                        }
                        return Task::batch(tasks);
                    }
                    Ok(LoadedFile::LargeText {
                        text,
                        offset,
                        total_size,
                        page_len,
                    }) => {
                        self.files.editor.tabs[idx].body = TabBody::LargeText {
                            text,
                            offset,
                            total_size,
                            page_len,
                            loading_page: false,
                            search_query: String::new(),
                            search_loading: false,
                            search_matches: Vec::new(),
                            search_error: None,
                        };
                    }
                    Ok(LoadedFile::Image { bytes, size }) => match decode_full_image(&bytes) {
                        Some((handle, width, height)) => {
                            self.files.editor.tabs[idx].body = TabBody::Image {
                                handle,
                                size,
                                width,
                                height,
                            };
                        }
                        None => {
                            self.files.editor.tabs[idx].body = TabBody::Unsupported {
                                reason: "Could not decode image format".into(),
                                size,
                            };
                        }
                    },
                    Ok(LoadedFile::Unsupported { reason, size }) => {
                        self.files.editor.tabs[idx].body = TabBody::Unsupported { reason, size };
                    }
                    Ok(LoadedFile::Directory(dir_path)) => {
                        self.files.editor.remove_tab(idx);
                        self.files.editor.sidebar_open = true;
                        self.files.search.open = false;
                        return self.handle_files(FilesMsg::Navigate(dir_path));
                    }
                    Err(e) => {
                        self.files.editor.tabs[idx].body = TabBody::Error(e.to_string());
                    }
                }
                Task::none()
            }
            EditorMsg::LargePage(offset) => {
                let Some(tab) = self.files.editor.active_tab_mut() else {
                    return Task::none();
                };
                let key = tab.key.clone();
                if let TabBody::LargeText {
                    loading_page,
                    total_size,
                    ..
                } = &mut tab.body
                {
                    if *loading_page {
                        return Task::none();
                    }
                    let clamped = offset.min(total_size.saturating_sub(1));
                    *loading_page = true;
                    let d = Daemon::for_node(&key.node);
                    let req_path = key.path.clone();
                    return perform(
                        move || read_large_page(&d, &req_path, clamped),
                        move |res| {
                            Msg::Files(FilesMsg::Editor(EditorMsg::LargePageLoaded { key, res }))
                        },
                    );
                }
                Task::none()
            }
            EditorMsg::LargePageLoaded { key, res } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                match res {
                    Ok((aligned_offset, text, total_size, page_len)) => {
                        if let TabBody::LargeText {
                            text: cur_text,
                            offset: cur_off,
                            total_size: cur_total,
                            page_len: cur_len,
                            loading_page,
                            ..
                        } = &mut self.files.editor.tabs[idx].body
                        {
                            *cur_text = text;
                            *cur_off = aligned_offset;
                            *cur_total = total_size;
                            *cur_len = page_len;
                            *loading_page = false;
                        }
                    }
                    Err(e) => {
                        if let TabBody::LargeText { loading_page, .. } =
                            &mut self.files.editor.tabs[idx].body
                        {
                            *loading_page = false;
                        }
                        self.push_event(&format!("read page failed: {e}"), None);
                    }
                }
                Task::none()
            }
            EditorMsg::LargeSearchQuery(q) => {
                if let Some(TabBody::LargeText { search_query, .. }) =
                    self.files.editor.active_tab_mut().map(|t| &mut t.body)
                {
                    *search_query = q;
                }
                Task::none()
            }
            EditorMsg::LargeSearchSubmit => {
                let Some(tab) = self.files.editor.active_tab_mut() else {
                    return Task::none();
                };
                let key = tab.key.clone();
                let query = match &mut tab.body {
                    TabBody::LargeText {
                        search_query,
                        search_loading,
                        search_matches,
                        search_error,
                        ..
                    } => {
                        let q = search_query.trim().to_string();
                        if q.is_empty() {
                            *search_loading = false;
                            search_matches.clear();
                            *search_error = None;
                            return Task::none();
                        }
                        *search_loading = true;
                        *search_error = None;
                        q
                    }
                    _ => return Task::none(),
                };
                let d = Daemon::for_node(&key.node);
                let req_path = key.path.clone();
                perform(
                    move || {
                        d.with_conn(|c| c.search_files(&req_path, &query, false, 100))
                            .map_err(|e| e.to_string())
                    },
                    move |res| {
                        Msg::Files(FilesMsg::Editor(EditorMsg::LargeSearchLoaded { key, res }))
                    },
                )
            }
            EditorMsg::LargeSearchLoaded { key, res } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                if let TabBody::LargeText {
                    search_loading,
                    search_matches,
                    search_error,
                    ..
                } = &mut self.files.editor.tabs[idx].body
                {
                    *search_loading = false;
                    match res {
                        Ok(r) => {
                            *search_matches = r.matches;
                            *search_error = None;
                        }
                        Err(e) => {
                            search_matches.clear();
                            *search_error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            EditorMsg::PasteClipboard => {
                let text = arboard::Clipboard::new()
                    .and_then(|mut cb| cb.get_text())
                    .ok();
                match text {
                    Some(s) if !s.is_empty() => {
                        self.handle_editor(EditorMsg::Event(CodeMsg::Paste(s)))
                    }
                    _ => Task::none(),
                }
            }
            EditorMsg::LspOverlay(omsg) => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                let mut insert_text: Option<String> = None;
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    match omsg {
                        LspOverlayMessage::HoverEntered => {
                            doc.lsp_overlay.hover_interactive = true;
                        }
                        LspOverlayMessage::HoverExited => {
                            doc.lsp_overlay.clear_hover();
                        }
                        LspOverlayMessage::CompletionClosed => {
                            doc.lsp_overlay.clear_completions();
                        }
                        LspOverlayMessage::CompletionNavigateUp => {
                            doc.lsp_overlay.navigate(-1);
                        }
                        LspOverlayMessage::CompletionNavigateDown => {
                            doc.lsp_overlay.navigate(1);
                        }
                        LspOverlayMessage::CompletionSelected(i) => {
                            if let Some(item) = doc.lsp_overlay.completion_items.get(i).cloned() {
                                insert_text = Some(item);
                            }
                            doc.lsp_overlay.clear_completions();
                        }
                        LspOverlayMessage::CompletionConfirm => {
                            if let Some(item) = doc.lsp_overlay.selected_item().map(str::to_string)
                            {
                                insert_text = Some(item);
                            }
                            doc.lsp_overlay.clear_completions();
                        }
                    }
                }
                if let Some(text) = insert_text {
                    return self.handle_editor(EditorMsg::Event(CodeMsg::Paste(text)));
                }
                Task::none()
            }
            EditorMsg::LspRequestCompletion => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    if doc.lsp_server.is_some() {
                        doc.editor.lsp_request_completion();
                    }
                }
                self.pump_lsp_events()
            }
            EditorMsg::LspGotoDefinition => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    if doc.lsp_server.is_some() {
                        doc.editor.lsp_request_definition();
                    }
                }
                self.pump_lsp_events()
            }
            EditorMsg::Event(ev) => {
                if matches!(ev, CodeMsg::WriteRequested) {
                    return self.save_active_tab(false, false);
                }
                if matches!(ev, CodeMsg::RevealInFileManager) {
                    if let Some(tab) = self.files.editor.active_tab() {
                        let p = tab.key.path.clone();
                        return self.handle_files(FilesMsg::Reveal(p));
                    }
                    return Task::none();
                }
                let scroll_sync = match &ev {
                    CodeMsg::Scrolled(vp) => Some((vp.absolute_offset().y, vp.relative_offset().y)),
                    _ => None,
                };
                let check_edits = !matches!(
                    ev,
                    CodeMsg::MouseHover(_)
                        | CodeMsg::Scrolled(_)
                        | CodeMsg::HorizontalScrolled(_)
                        | CodeMsg::Tick
                );
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                let path = self.files.editor.tabs[idx].key.path.clone();
                let mut tasks = Vec::new();
                let mut need_md_images = false;
                if let Some(TabBody::Text(doc)) =
                    self.files.editor.tabs.get_mut(idx).map(|t| &mut t.body)
                {
                    if let CodeMsg::MouseHover(pt) = ev {
                        if doc.lsp_server.is_some() {
                            doc.lsp_overlay.set_hover_position(pt);
                            doc.editor.lsp_request_hover_at(pt);
                        }
                    }
                    tasks.push(
                        doc.editor
                            .update(&ev)
                            .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m)))),
                    );
                    if let Some((abs_y, rel_y)) = scroll_sync {
                        if doc.is_markdown && doc.md_mode == MdMode::Split {
                            let target_y = if let Some(md) = &doc.md_doc {
                                let lh = doc.editor.line_height().max(1.0);
                                let top_line = (abs_y / lh).max(0.0) as usize;
                                md.scroll_fraction_for_line(top_line)
                            } else {
                                rel_y.clamp(0.0, 1.0)
                            };
                            tasks.push(iced::widget::operation::snap_to(
                                doc.md_scroll_id.clone(),
                                iced::widget::scrollable::RelativeOffset {
                                    x: 0.0,
                                    y: target_y,
                                },
                            ));
                        }
                    }
                    if check_edits {
                        doc.refresh_diagnostics(&path);
                        need_md_images = doc.sync_markdown_preview();
                    }
                }
                if self
                    .files
                    .editor
                    .tabs
                    .get(idx)
                    .is_some_and(OpenFileTab::is_dirty)
                {
                    self.files.editor.tabs[idx].preview = false;
                }
                if need_md_images {
                    tasks.push(self.request_md_images(idx));
                }
                if self.prefs.editor.lsp_enabled {
                    tasks.push(self.pump_lsp_events());
                }
                Task::batch(tasks)
            }
            EditorMsg::Save { force } => self.save_active_tab(force, false),
            EditorMsg::Saved {
                key,
                close_after,
                res,
            } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                let name = self.files.editor.tabs[idx].name.clone();
                let mut unchanged = true;
                match res {
                    Ok(entry) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            doc.saving = false;
                            // text typed while the write was in flight is not on disk
                            unchanged =
                                doc.saving_hash.take() == Some(text_hash(&doc.editor.content()));
                            doc.conflict = None;
                            doc.diff_view = None;
                            doc.deleted_on_disk = false;
                            doc.save_error = None;
                            doc.mtime_ms = Some(entry.mtime_ms);
                            doc.size = entry.size;
                            if unchanged {
                                doc.editor.mark_saved();
                            }
                            if doc.lsp_server.is_some() {
                                doc.editor.lsp_did_save();
                            }
                        }
                        self.push_event(&format!("saved {name}"), None);
                        if close_after && unchanged {
                            self.files.editor.remove_tab(idx);
                        }
                        let mut tasks = Vec::new();
                        if !close_after {
                            tasks.push(self.fetch_git_diff(key.clone()));
                        }
                        let cwd = self.files.model.cwd.clone();
                        if std::path::Path::new(&key.path)
                            .parent()
                            .is_some_and(|p| p.to_string_lossy() == cwd)
                        {
                            tasks.push(self.handle_files(FilesMsg::Refresh));
                        }
                        return Task::batch(tasks);
                    }
                    Err(SaveError::Conflict(msg)) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            doc.saving = false;
                            doc.conflict = Some(msg);
                            doc.save_error = None;
                        }
                        self.push_event(&format!("save conflict on {name}"), None);
                    }
                    Err(SaveError::UnsupportedDaemon) => {
                        let msg =
                            "daemon on this node does not support saving files yet — restart it"
                                .to_string();
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            doc.saving = false;
                            doc.save_error = Some(msg.clone());
                        }
                        self.push_event(&msg, None);
                    }
                    Err(SaveError::Other(msg)) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            doc.saving = false;
                            doc.save_error = Some(msg.clone());
                        }
                        self.push_event(&format!("save failed: {msg}"), None);
                    }
                }
                Task::none()
            }
            EditorMsg::Reload => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                self.reload_tab(idx)
            }
            EditorMsg::ExternalChecked { key, stat } => {
                self.files.editor.ext_check_in_flight = false;
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                let name = self.files.editor.tabs[idx].name.clone();
                let mut auto_reload = false;
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    if doc.saving {
                        return Task::none();
                    }
                    match stat {
                        ExternalStat::Missing => {
                            doc.deleted_on_disk = true;
                            doc.mtime_ms = None;
                        }
                        ExternalStat::Entry(entry) => {
                            doc.deleted_on_disk = false;
                            if doc.mtime_ms.is_some_and(|m| m != entry.mtime_ms) {
                                if !doc.is_dirty() {
                                    auto_reload = true;
                                } else {
                                    doc.conflict = Some(
                                        "File was modified on disk while you have unsaved edits"
                                            .into(),
                                    );
                                }
                            }
                        }
                        ExternalStat::Error => {}
                    }
                }
                if auto_reload {
                    self.push_event(&format!("reloaded {name} (changed on disk)"), None);
                    return self.reload_tab(idx);
                }
                Task::none()
            }
            EditorMsg::GitDiffLoaded { key, diff } => {
                if let Some(idx) = self.files.editor.find_tab(&key) {
                    if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                        doc.git_diff = diff;
                        doc.apply_git_markers();
                    }
                }
                Task::none()
            }
            EditorMsg::ShowConflictDiff => {
                let Some(tab) = self.files.editor.active_tab() else {
                    return Task::none();
                };
                if !matches!(tab.body, TabBody::Text(_)) {
                    return Task::none();
                }
                let key = tab.key.clone();
                let d = Daemon::for_node(&key.node);
                let req_path = key.path.clone();
                perform(
                    move || match read_capped(&d, &req_path, MAX_EDIT_FILE_BYTES) {
                        Ok(Some(bytes)) => String::from_utf8(bytes)
                            .map_err(|_| "disk copy is not valid UTF-8".into()),
                        Ok(None) => Err("disk copy exceeds 2 MiB diff limit".into()),
                        Err(e) => Err(e.to_string()),
                    },
                    move |disk| {
                        Msg::Files(FilesMsg::Editor(EditorMsg::ConflictDiffLoaded {
                            key,
                            disk,
                        }))
                    },
                )
            }
            EditorMsg::ConflictDiffLoaded { key, disk } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                let name = self.files.editor.tabs[idx].name.clone();
                match disk {
                    Ok(disk_text) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            let buf = doc.editor.content();
                            let rows = unified_diff_rows(&disk_text, &buf, 3);
                            doc.diff_view = Some(DiffOverlay {
                                title: format!("Diff: disk (-) vs unsaved buffer (+) · {name}"),
                                rows,
                                is_conflict: true,
                            });
                        }
                    }
                    Err(e) => {
                        self.push_event(&format!("diff failed: {e}"), None);
                    }
                }
                Task::none()
            }
            EditorMsg::ShowGitDiff => {
                let Some(tab) = self.files.editor.active_tab_mut() else {
                    return Task::none();
                };
                let name = tab.name.clone();
                if let TabBody::Text(doc) = &mut tab.body {
                    if doc.diff_view.as_ref().is_some_and(|d| !d.is_conflict) {
                        doc.diff_view = None;
                    } else if let Some(git) = &doc.git_diff {
                        if !git.unified.is_empty() {
                            doc.diff_view = Some(DiffOverlay {
                                title: format!("Git diff vs HEAD · {name}"),
                                rows: parse_unified_diff(&git.unified),
                                is_conflict: false,
                            });
                        }
                    }
                }
                Task::none()
            }
            EditorMsg::CloseDiff => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    doc.diff_view = None;
                }
                Task::none()
            }
            EditorMsg::SetMdMode(mode) => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    doc.md_mode = mode;
                    doc.outline_open = false;
                    if mode == MdMode::Preview {
                        doc.editor.lose_focus();
                    } else {
                        doc.editor.request_focus();
                    }
                    if doc.sync_markdown_preview() {
                        return self.request_md_images(idx);
                    }
                }
                Task::none()
            }
            EditorMsg::CycleMdMode => {
                let next = self
                    .files
                    .editor
                    .active_tab()
                    .and_then(OpenFileTab::text_doc)
                    .filter(|d| d.is_markdown)
                    .map(|d| match d.md_mode {
                        MdMode::Preview => MdMode::Split,
                        MdMode::Split => MdMode::Source,
                        MdMode::Source => MdMode::Preview,
                    });
                match next {
                    Some(m) => self.handle_editor(EditorMsg::SetMdMode(m)),
                    None => Task::none(),
                }
            }
            EditorMsg::SetOutline(open) => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    doc.outline_open = open;
                }
                Task::none()
            }
            EditorMsg::JumpToLine(line) => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    doc.outline_open = false;
                    if doc.is_markdown && doc.md_mode == MdMode::Preview {
                        doc.md_mode = MdMode::Split;
                    }
                    let frac = doc
                        .md_doc
                        .as_ref()
                        .map(|md| md.scroll_fraction_for_line(line))
                        .unwrap_or_else(|| {
                            let total_lines = doc.editor.content().lines().count().max(1);
                            (line as f32 / total_lines as f32).clamp(0.0, 1.0)
                        });
                    let t1 = doc
                        .editor
                        .update(&CodeMsg::GotoPosition(line, 0))
                        .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                    let t2 = iced::widget::operation::snap_to(
                        doc.md_scroll_id.clone(),
                        iced::widget::scrollable::RelativeOffset { x: 0.0, y: frac },
                    );
                    doc.editor.request_focus();
                    return Task::batch([t1, t2]);
                }
                Task::none()
            }
            EditorMsg::ToggleMdTask(range) => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    let cur = doc.editor.content();
                    if let Some(updated) = toggle_task_in_source(&cur, &range) {
                        let (line, col) = doc.editor.cursor_position();
                        // Select all + paste keeps undo/redo history and dirty tracking intact.
                        let t_sel = doc
                            .editor
                            .update(&CodeMsg::SelectAll)
                            .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                        let t_paste = doc
                            .editor
                            .update(&CodeMsg::Paste(updated))
                            .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                        let t_cur = doc
                            .editor
                            .set_cursor(line, col)
                            .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                        doc.sync_markdown_preview();
                        return Task::batch([t_sel, t_paste, t_cur]);
                    }
                }
                Task::none()
            }
            EditorMsg::ToggleWrap => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    let next = !doc.editor.wrap_enabled();
                    doc.editor.set_wrap_enabled(next);
                }
                Task::none()
            }
            EditorMsg::ToggleVim => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    let next = !doc.editor.vim_enabled();
                    doc.editor.set_vim_enabled(next);
                }
                Task::none()
            }
            EditorMsg::Format => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                let path = self.files.editor.tabs[idx].key.path.clone();
                let current = match &self.files.editor.tabs[idx].body {
                    TabBody::Text(doc) => doc.editor.content(),
                    _ => return Task::none(),
                };
                let Some(res) = format_config(&path, &current) else {
                    return Task::none();
                };
                match res {
                    Ok(formatted) => {
                        if formatted == current {
                            return Task::none();
                        }
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            let (line, col) = doc.editor.cursor_position();
                            let t_sel = doc
                                .editor
                                .update(&CodeMsg::SelectAll)
                                .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                            let t_paste = doc
                                .editor
                                .update(&CodeMsg::Paste(formatted))
                                .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                            let t_cur = doc
                                .editor
                                .set_cursor(line, col)
                                .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                            doc.refresh_diagnostics(&path);
                            self.push_event("formatted document", None);
                            return Task::batch([t_sel, t_paste, t_cur]);
                        }
                    }
                    Err(e) => {
                        self.push_event(&format!("format failed: {e}"), None);
                    }
                }
                Task::none()
            }
            EditorMsg::OpenSearch => {
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    if doc.is_markdown && doc.md_mode == MdMode::Preview {
                        doc.md_mode = MdMode::Split;
                    }
                    doc.editor.request_focus();
                    return doc
                        .editor
                        .update(&CodeMsg::OpenSearch)
                        .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                }
                Task::none()
            }
            EditorMsg::MdLink(href) => {
                if href.starts_with("http://") || href.starts_with("https://") {
                    return self.handle(Msg::Window(WindowMsg::OpenUrl(href)));
                }
                if href.starts_with('#') {
                    if let Some(line) = self
                        .files
                        .editor
                        .active_tab()
                        .and_then(OpenFileTab::text_doc)
                        .and_then(|d| d.md_doc.as_ref())
                        .and_then(|md| md.line_for_anchor(&href))
                    {
                        return self.handle_editor(EditorMsg::JumpToLine(line));
                    }
                    return Task::none();
                }
                let Some(base) = self.files.editor.active_tab().map(|t| t.key.path.clone()) else {
                    return Task::none();
                };
                let (link_path, line_opt) = split_link_path_and_line(&href);
                if let Some(target) = resolve_relative_path(&base, link_path) {
                    if link_path.ends_with('/') {
                        self.files.editor.sidebar_open = true;
                        self.files.search.open = false;
                        return self.handle_files(FilesMsg::Navigate(target));
                    }
                    if let Some(line_1based) = line_opt {
                        return self.open_file_at_line(target, line_1based.saturating_sub(1), 0);
                    }
                    return self.open_file_in_editor(target, false);
                }
                Task::none()
            }
            EditorMsg::MdCopyCode(code) => {
                let ok = super::super::window::set_clipboard(code);
                let note = if ok {
                    "code block copied"
                } else {
                    "clipboard unavailable"
                };
                self.push_event(note, None);
                Task::none()
            }
            EditorMsg::MdImageLoaded { key, url, bytes } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                    doc.md_images_in_flight.remove(&url);
                    let handle = bytes.and_then(|b| decode_full_image(&b).map(|(h, _, _)| h));
                    doc.md_images.insert(url, handle);
                }
                Task::none()
            }
        }
    }

    /// Estimates the current width of the editor pane (for proportional split dragging).
    fn editor_pane_width(&self) -> f32 {
        let l = &self.layout;
        let side = |open: bool, w: f32| if open { w } else { 0.0 };
        let centre = l.window_w - side(l.rail_open, l.rail_w) - side(l.inspector_open, l.insp_w);
        let groups = self.ws.panes_in(crate::workspace::Win::Main).len().max(1);
        let pane_w = centre / groups as f32;
        if self.files.editor.sidebar_open {
            pane_w - self.files.editor.sidebar_w
        } else {
            pane_w
        }
    }

    /// Fires a lightweight `StatFile` check for the active open text tab (called on window focus,
    /// tab switches, and periodic ticks while visible so external edits by AI agents auto-reload
    /// or surface a conflict banner).
    pub(crate) fn check_active_tab_external(&mut self) -> Task<Msg> {
        if self.files.editor.ext_check_in_flight {
            return Task::none();
        }
        let key = {
            let Some(tab) = self.files.editor.active_tab() else {
                return Task::none();
            };
            if !matches!(tab.body, TabBody::Text(_)) {
                return Task::none();
            }
            tab.key.clone()
        };
        self.files.editor.ext_check_in_flight = true;
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();
        perform(
            move || match d.with_conn(|c| c.stat_file(&req_path)) {
                Ok(entry) => ExternalStat::Entry(entry),
                Err(e) if e.to_string().to_lowercase().contains("no such file") => {
                    ExternalStat::Missing
                }
                Err(_) => ExternalStat::Error,
            },
            move |stat| Msg::Files(FilesMsg::Editor(EditorMsg::ExternalChecked { key, stat })),
        )
    }

    /// Fetches working-tree git diff markers (`HEAD` vs working file) in the background.
    fn fetch_git_diff(&self, key: FileTabKey) -> Task<Msg> {
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();
        perform(
            move || d.with_conn(|c| c.git_file_diff(&req_path)).ok(),
            move |diff| Msg::Files(FilesMsg::Editor(EditorMsg::GitDiffLoaded { key, diff })),
        )
    }

    fn reload_tab(&mut self, idx: usize) -> Task<Msg> {
        let Some(tab) = self.files.editor.tabs.get(idx) else {
            return Task::none();
        };
        let key = tab.key.clone();
        let edit = tab.text_doc().is_some_and(|d| d.md_mode != MdMode::Preview);
        let gen = self.files.editor.alloc_gen();
        self.files.editor.tabs[idx].gen = gen;
        self.files.editor.tabs[idx].body = TabBody::Loading;
        self.fetch_file_for_tab(key, gen, edit)
    }

    /// Brings the Files workspace tab forward on `Screen::Terminal` (used by Quick Open and
    /// file-open actions triggered while another screen or terminal tab is active).
    fn focus_files_workspace_tab(&mut self) {
        let files = SessionKey::files();
        if self.screen != crate::Screen::Terminal || self.ws.focused_key() != Some(&files) {
            self.ws.open(&ProjectKey::local(""), &files, None);
            self.screen = crate::Screen::Terminal;
        }
    }

    /// Applies live [`crate::persist::EditorPrefs`] changes to every open `CodeEditor` tab,
    /// attaching or detaching optional local LSP servers when `lsp_enabled` changes.
    pub(crate) fn apply_editor_prefs(&mut self) {
        let lsp_on = self.prefs.editor.lsp_enabled;
        for tab in &mut self.files.editor.tabs {
            if let TabBody::Text(doc) = &mut tab.body {
                doc.apply_prefs(&self.prefs.editor);
                if !lsp_on && doc.lsp_server.is_some() {
                    doc.editor.detach_lsp();
                    doc.lsp_server = None;
                    doc.lsp_overlay.clear_hover();
                    doc.lsp_overlay.clear_completions();
                }
            }
        }
        if !lsp_on {
            self.files.editor.lsp.shutdown_all();
        } else {
            let n = self.files.editor.tabs.len();
            for i in 0..n {
                self.attach_lsp_for_tab(i);
            }
        }
    }

    /// Attaches a local LSP process to tab `idx` when `prefs.editor.lsp_enabled` is on and the
    /// file lives on the local node with a supported language server installed.
    fn attach_lsp_for_tab(&mut self, idx: usize) {
        if !self.prefs.editor.lsp_enabled {
            return;
        }
        let Some(tab) = self.files.editor.tabs.get(idx) else {
            return;
        };
        if !tab.key.node.is_local() {
            return;
        }
        let already = tab.text_doc().is_some_and(|d| d.lsp_server.is_some());
        if already || !matches!(tab.body, TabBody::Text(_)) {
            return;
        }
        let path = tab.key.path.clone();
        let root = self.files.model.root.clone();
        if let Some((client, doc_info, server_key)) =
            self.files.editor.lsp.ensure_for_file(&root, &path)
        {
            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                doc.editor.set_lsp_enabled(true);
                doc.editor.attach_lsp(client, doc_info);
                doc.lsp_server = Some(server_key);
            }
        }
    }

    /// Drains non-blocking `LspEvent` notifications from all running local LSP servers.
    pub(crate) fn pump_lsp_events(&mut self) -> Task<Msg> {
        let events = self.files.editor.lsp.drain_events();
        if events.is_empty() {
            return Task::none();
        }
        let mut tasks = Vec::new();
        for ev in events {
            match ev {
                LspEvent::Diagnostics { uri, diagnostics } => {
                    if let Some(path) = file_uri_to_path(&uri) {
                        let key = FileTabKey {
                            node: NodeId::local(),
                            path: path.clone(),
                        };
                        if let Some(idx) = self.files.editor.find_tab(&key) {
                            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                                let mut merged = validate_config(&path, &doc.editor.content());
                                merged.extend(diagnostics);
                                doc.editor.set_diagnostics(merged.clone());
                                doc.diagnostics = merged;
                            }
                        }
                    }
                }
                LspEvent::Hover { text } => {
                    if let Some(doc) = self
                        .files
                        .editor
                        .active_tab_mut()
                        .and_then(OpenFileTab::text_doc_mut)
                    {
                        if text.trim().is_empty() {
                            doc.lsp_overlay.clear_hover();
                        } else {
                            doc.lsp_overlay.show_hover(text);
                        }
                    }
                }
                LspEvent::Completion { items } => {
                    if let Some(doc) = self
                        .files
                        .editor
                        .active_tab_mut()
                        .and_then(OpenFileTab::text_doc_mut)
                    {
                        if items.is_empty() {
                            doc.lsp_overlay.clear_completions();
                        } else {
                            let (line, col) = doc.editor.cursor_position();
                            let x = 64.0 + (col as f32) * doc.editor.char_width();
                            let y = ((line + 1) as f32) * doc.editor.line_height()
                                - doc.editor.viewport_scroll();
                            doc.lsp_overlay
                                .set_completions(items, iced::Point::new(x.max(48.0), y.max(24.0)));
                        }
                    }
                }
                LspEvent::Definition { uri, range } => {
                    if let Some(path) = file_uri_to_path(&uri) {
                        tasks.push(self.open_file_at_line(
                            path,
                            range.start.line as usize,
                            range.start.character as usize,
                        ));
                    }
                }
                LspEvent::Formatting { uri, edits } => {
                    if let Some(path) = file_uri_to_path(&uri) {
                        let key = FileTabKey {
                            node: NodeId::local(),
                            path,
                        };
                        if let Some(idx) = self.files.editor.find_tab(&key) {
                            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                                doc.editor.apply_lsp_text_edits(&edits);
                            }
                        }
                    }
                }
                LspEvent::Progress { .. } | LspEvent::Log { .. } => {}
            }
        }
        Task::batch(tasks)
    }

    /// Restores previously open file tabs from `ui.json` without hijacking the active screen.
    pub(crate) fn restore_file_tabs(
        &mut self,
        saved: &[crate::persist::SavedFileTab],
        active: usize,
    ) -> Task<Msg> {
        let mut tasks = Vec::new();
        for item in saved.iter().take(MAX_OPEN_TABS) {
            let node = if item.node.is_empty() {
                NodeId::local()
            } else {
                NodeId::new(&item.node)
            };
            if node.is_local() && !std::path::Path::new(&item.path).is_file() {
                continue;
            }
            let key = FileTabKey {
                node,
                path: item.path.clone(),
            };
            if self.files.editor.find_tab(&key).is_some() {
                continue;
            }
            let gen = self.files.editor.alloc_gen();
            let name = std::path::Path::new(&item.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.path.clone());
            let restored_md_mode = match item.md_mode.as_str() {
                "preview" => Some(MdMode::Preview),
                "split" => Some(MdMode::Split),
                "source" => Some(MdMode::Source),
                _ => None,
            };
            let edit = matches!(restored_md_mode, Some(MdMode::Split | MdMode::Source));
            self.files.editor.tabs.push(OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: item.preview,
                restored_md_mode,
                pending_jump: None,
            });
            tasks.push(self.fetch_file_for_tab(key, gen, edit));
        }
        if !self.files.editor.tabs.is_empty() {
            self.files.editor.active = Some(active.min(self.files.editor.tabs.len() - 1));
        }
        Task::batch(tasks)
    }

    pub(crate) fn open_file_in_editor(&mut self, path: String, edit: bool) -> Task<Msg> {
        let node = self.files.node.clone();
        self.open_file_on(node, path, edit)
    }

    /// `open_file_in_editor` for a file on `node`.
    pub(crate) fn open_file_on(&mut self, node: NodeId, path: String, edit: bool) -> Task<Msg> {
        self.focus_files_workspace_tab();
        let key = FileTabKey {
            node,
            path: path.clone(),
        };
        if let Some(existing) = self.files.editor.find_tab(&key) {
            self.files.editor.blur_active();
            self.files.editor.tabs[existing].preview = false;
            self.files.editor.active = Some(existing);
            if edit {
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[existing].body {
                    if doc.is_markdown && doc.md_mode == MdMode::Preview {
                        doc.md_mode = MdMode::Split;
                    }
                    doc.editor.request_focus();
                }
            }
            return self.check_active_tab_external();
        }
        self.files.editor.blur_active();
        self.files.editor.evict_if_full();
        let gen = self.files.editor.alloc_gen();
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        self.files.editor.tabs.push(OpenFileTab {
            key: key.clone(),
            name,
            gen,
            body: TabBody::Loading,
            preview: false,
            restored_md_mode: None,
            pending_jump: None,
        });
        self.files.editor.active = Some(self.files.editor.tabs.len() - 1);
        self.fetch_file_for_tab(key, gen, edit)
    }

    /// Opens `path` into the single reusable preview tab (italic title); if already open,
    /// activates that tab without duplicating it.
    pub(crate) fn open_file_preview(&mut self, path: String) -> Task<Msg> {
        self.focus_files_workspace_tab();
        let key = FileTabKey {
            node: self.files.node.clone(),
            path: path.clone(),
        };
        if let Some(existing) = self.files.editor.find_tab(&key) {
            self.files.editor.blur_active();
            self.files.editor.active = Some(existing);
            return self.check_active_tab_external();
        }
        self.files.editor.blur_active();
        let gen = self.files.editor.alloc_gen();
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        if let Some(prev_idx) = self
            .files
            .editor
            .tabs
            .iter()
            .position(|t| t.preview && !t.is_dirty())
        {
            self.files.editor.tabs[prev_idx] = OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: true,
                restored_md_mode: None,
                pending_jump: None,
            };
            self.files.editor.active = Some(prev_idx);
        } else {
            self.files.editor.evict_if_full();
            self.files.editor.tabs.push(OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: true,
                restored_md_mode: None,
                pending_jump: None,
            });
            self.files.editor.active = Some(self.files.editor.tabs.len() - 1);
        }
        self.fetch_file_for_tab(key, gen, false)
    }

    /// Opens `path` (or activates its existing tab) and jumps the cursor to 0-based `(line, col)`.
    pub(crate) fn open_file_at_line(&mut self, path: String, line: usize, col: usize) -> Task<Msg> {
        let task = self.open_file_in_editor(path, true);
        let Some(idx) = self.files.editor.active else {
            return task;
        };
        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
            if doc.is_markdown && doc.md_mode == MdMode::Preview {
                doc.md_mode = MdMode::Split;
            }
            doc.editor.request_focus();
            let jump = doc
                .editor
                .update(&CodeMsg::GotoPosition(line, col))
                .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
            return Task::batch([task, jump]);
        }
        self.files.editor.tabs[idx].pending_jump = Some((line, col));
        task
    }

    pub(crate) fn open_file_externally(&mut self, path: String) -> Task<Msg> {
        self.files.menu = None;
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

    fn fetch_file_for_tab(&self, key: FileTabKey, gen: LoadGen, edit: bool) -> Task<Msg> {
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();
        let ext = std::path::Path::new(&req_path)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let image_candidate = is_image_ext(&ext);

        perform(
            move || {
                let (meta, can_write) = match d.with_conn(|c| {
                    let can_write = c.supports_write_file();
                    match c.stat_file(&req_path) {
                        Ok(m) => Ok((Some(m), can_write)),
                        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                            Ok((None, can_write))
                        }
                        Err(e) => Err(e),
                    }
                }) {
                    Ok(pair) => pair,
                    Err(e) => return Err(FilesError::Daemon(e.to_string())),
                };
                if let Some(m) = meta.as_ref() {
                    if m.is_dir_like() {
                        return Ok(LoadedFile::Directory(req_path));
                    }
                    if image_candidate && m.size > MAX_IMAGE_VIEW_BYTES {
                        return Ok(LoadedFile::Unsupported {
                            reason: format!(
                                "Image is too large for the built-in viewer ({})",
                                protoagent_protocol::format_size(m.size)
                            ),
                            size: m.size,
                        });
                    }
                    // Large text files (> 2 MiB): open in read-only paged mode (64 KiB pages)
                    if !image_candidate && m.size > MAX_EDIT_FILE_BYTES {
                        return open_large_or_binary(&d, &req_path, m.size);
                    }
                }

                let max_bytes = if image_candidate {
                    MAX_IMAGE_VIEW_BYTES
                } else {
                    MAX_EDIT_FILE_BYTES
                };
                let bytes = match read_capped(&d, &req_path, max_bytes) {
                    Ok(Some(b)) => b,
                    Ok(None) => {
                        let size = meta.as_ref().map_or(max_bytes + 1, |m| m.size);
                        if !image_candidate {
                            return open_large_or_binary(&d, &req_path, size);
                        }
                        return Ok(LoadedFile::Unsupported {
                            reason: format!(
                                "File exceeds built-in viewer limit ({})",
                                protoagent_protocol::format_size(max_bytes)
                            ),
                            size,
                        });
                    }
                    Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                        return Err(FilesError::UnsupportedDaemon);
                    }
                    Err(e) => return Err(FilesError::Daemon(e.to_string())),
                };

                let size = meta.as_ref().map_or(bytes.len() as u64, |m| m.size);
                if image_candidate {
                    return Ok(LoadedFile::Image { bytes, size });
                }
                if looks_binary(&bytes) {
                    return Ok(LoadedFile::Unsupported {
                        reason: "Binary file — cannot edit as text".into(),
                        size,
                    });
                }
                match String::from_utf8(bytes) {
                    Ok(text) => Ok(LoadedFile::Text {
                        text,
                        mtime_ms: meta.map(|m| m.mtime_ms),
                        size,
                        can_write,
                    }),
                    Err(_) => Ok(LoadedFile::Unsupported {
                        reason: "Non-UTF-8 file — cannot edit safely as UTF-8 text".into(),
                        size,
                    }),
                }
            },
            move |res| {
                Msg::Files(FilesMsg::Editor(EditorMsg::Loaded {
                    key,
                    gen,
                    edit,
                    res,
                }))
            },
        )
    }

    fn save_active_tab(&mut self, force: bool, close_after: bool) -> Task<Msg> {
        let Some(tab) = self.files.editor.active_tab_mut() else {
            return Task::none();
        };
        let key = tab.key.clone();
        let TabBody::Text(doc) = &mut tab.body else {
            return Task::none();
        };
        if doc.saving {
            return Task::none();
        }
        if !doc.can_write {
            let msg =
                "daemon on this node does not support saving files yet — restart it".to_string();
            doc.save_error = Some(msg.clone());
            self.push_event(&msg, None);
            return Task::none();
        }
        let content = doc.editor.content();
        let expected_mtime = if force || doc.deleted_on_disk {
            None
        } else {
            doc.mtime_ms
        };
        doc.saving = true;
        doc.saving_hash = Some(text_hash(&content));
        doc.save_error = None;
        if force {
            doc.conflict = None;
        }
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();

        perform(
            move || match d
                .with_conn(|c| c.write_file(&req_path, content.as_bytes(), expected_mtime))
            {
                Ok(entry) => Ok(entry),
                Err(e) if protoagent_protocol::is_conflict(&e) => {
                    Err(SaveError::Conflict(e.to_string()))
                }
                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                    Err(SaveError::UnsupportedDaemon)
                }
                Err(e) => Err(SaveError::Other(e.to_string())),
            },
            move |res| {
                Msg::Files(FilesMsg::Editor(EditorMsg::Saved {
                    key,
                    close_after,
                    res,
                }))
            },
        )
    }

    /// Queues daemon `ReadFile` loads for relative local/remote images referenced by a Markdown doc.
    fn request_md_images(&mut self, idx: usize) -> Task<Msg> {
        let Some(tab) = self.files.editor.tabs.get_mut(idx) else {
            return Task::none();
        };
        let key = tab.key.clone();
        let TabBody::Text(doc) = &mut tab.body else {
            return Task::none();
        };
        let Some(md) = &doc.md_doc else {
            return Task::none();
        };
        let mut to_fetch: Vec<(String, String)> = Vec::new();
        for url in &md.images {
            if doc.md_images.contains_key(url) || doc.md_images_in_flight.contains(url) {
                continue;
            }
            if let Some(resolved) = resolve_relative_path(&key.path, url) {
                doc.md_images_in_flight.insert(url.clone());
                to_fetch.push((url.clone(), resolved));
            }
        }
        let tasks: Vec<Task<Msg>> = to_fetch
            .into_iter()
            .map(|(url, resolved)| {
                let d = Daemon::for_node(&key.node);
                let key_c = key.clone();
                perform(
                    move || {
                        read_capped(&d, &resolved, MAX_IMAGE_VIEW_BYTES)
                            .ok()
                            .flatten()
                    },
                    move |bytes| {
                        Msg::Files(FilesMsg::Editor(EditorMsg::MdImageLoaded {
                            key: key_c,
                            url,
                            bytes,
                        }))
                    },
                )
            })
            .collect();
        Task::batch(tasks)
    }
}

/// Probes the first 64 KiB page of a large file: opens in read-only paged mode for UTF-8 text,
/// or falls back to `Unsupported` for binary files.
fn open_large_or_binary(d: &Daemon, path: &str, size: u64) -> Result<LoadedFile, FilesError> {
    let chunk = d
        .with_conn(|c| {
            let resp = c.call(&protoagent_protocol::Request::ReadFile {
                path: path.into(),
                offset: 0,
                len: LARGE_FILE_PAGE_BYTES,
            })?;
            let chunk: protoagent_protocol::FileChunk = serde_json::from_value(
                resp.data
                    .ok_or_else(|| anyhow::anyhow!("empty ReadFile reply"))?,
            )?;
            let bytes = chunk.bytes()?;
            Ok((bytes, chunk.size))
        })
        .map_err(|e| {
            if protoagent_protocol::is_unknown_request(&e) {
                FilesError::UnsupportedDaemon
            } else {
                FilesError::Daemon(e.to_string())
            }
        })?;
    let (bytes, total) = chunk;
    if looks_binary(&bytes) {
        return Ok(LoadedFile::Unsupported {
            reason: format!(
                "Binary file ({})",
                protoagent_protocol::format_size(total.max(size))
            ),
            size: total.max(size),
        });
    }
    let total_size = total.max(size);
    let (aligned_off, text, page_len) = align_large_page(&bytes, 0, total_size, true);
    Ok(LoadedFile::LargeText {
        text,
        offset: aligned_off,
        total_size,
        page_len,
    })
}

fn read_large_page(
    d: &Daemon,
    path: &str,
    offset: u64,
) -> Result<(u64, String, u64, usize), String> {
    // one byte before `offset` tells whether the page starts on a line of its own
    let before = u64::from(offset > 0);
    d.with_conn(|c| {
        let resp = c.call(&protoagent_protocol::Request::ReadFile {
            path: path.into(),
            offset: offset - before,
            len: LARGE_FILE_PAGE_BYTES + before as u32,
        })?;
        let chunk: protoagent_protocol::FileChunk = serde_json::from_value(
            resp.data
                .ok_or_else(|| anyhow::anyhow!("empty ReadFile reply"))?,
        )?;
        let bytes = chunk.bytes()?;
        let (line_start, bytes) = match bytes.split_first() {
            Some((b, rest)) if before == 1 => (*b == b'\n', rest),
            _ => (true, &bytes[..]),
        };
        let (aligned_off, text, page_len) = align_large_page(bytes, offset, chunk.size, line_start);
        Ok((aligned_off, text, chunk.size, page_len))
    })
    .map_err(|e| e.to_string())
}

/// Aligns a raw 64 KiB slice to clean newline and UTF-8 character boundaries so paged large-file
/// viewing never splits a line or multi-byte codepoint across page edges. `line_start`: the byte
/// before `offset` is a newline (or there is none), so the first line is whole and stays.
pub(crate) fn align_large_page(
    bytes: &[u8],
    offset: u64,
    total_size: u64,
    line_start: bool,
) -> (u64, String, usize) {
    if bytes.is_empty() {
        return (offset, String::new(), 0);
    }
    let mut start = 0usize;
    let mut end = bytes.len();

    // When starting mid-file, skip any partial first line (bounded to 2 KiB so very long
    // minified lines still display cleanly) and ensure we start on a UTF-8 lead byte.
    if offset > 0 && !line_start {
        let probe = end.min(2048);
        if let Some(nl) = bytes[..probe].iter().position(|&b| b == b'\n') {
            if nl + 1 < end {
                start = nl + 1;
            }
        } else {
            while start < end && (bytes[start] & 0xC0) == 0x80 {
                start += 1;
            }
        }
    }

    // When more bytes follow, trim back to the last newline (within 2 KiB) or a valid UTF-8 boundary.
    let at_eof = offset.saturating_add(bytes.len() as u64) >= total_size;
    if !at_eof && end > start {
        let min_pos = end.saturating_sub(2048).max(start);
        if let Some(rel) = bytes[min_pos..end].iter().rposition(|&b| b == b'\n') {
            let cut = min_pos + rel + 1;
            if cut > start {
                end = cut;
            }
        } else {
            // Trim trailing incomplete UTF-8 sequence (at most 3 bytes).
            let mut trim = end;
            let floor = end.saturating_sub(4).max(start);
            while trim > floor && std::str::from_utf8(&bytes[start..trim]).is_err() {
                trim -= 1;
            }
            if trim > start {
                end = trim;
            }
        }
    }

    let slice = &bytes[start..end];
    let text = String::from_utf8_lossy(slice).into_owned();
    (offset.saturating_add(start as u64), text, slice.len())
}

/// Splits a Markdown relative href into `(path_part, Option<1-based line number>)`.
/// Supports `file.rs#L42`, `file.rs#L42-L50`, and `file.rs:42`.
pub(crate) fn split_link_path_and_line(href: &str) -> (&str, Option<usize>) {
    if let Some((p, frag)) = href.split_once('#') {
        let line = frag
            .strip_prefix('L')
            .or_else(|| frag.strip_prefix('l'))
            .and_then(|s| s.split('-').next())
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0);
        return (p, line);
    }
    if let Some((p, tail)) = href.rsplit_once(':') {
        if !p.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(n) = tail.parse::<usize>() {
                if n > 0 {
                    return (p, Some(n));
                }
            }
        }
    }
    (href, None)
}

/// Reads a file from `d` chunk by chunk, returning `Ok(None)` if it exceeds `max_bytes`.
fn read_capped(d: &Daemon, path: &str, max_bytes: u64) -> anyhow::Result<Option<Vec<u8>>> {
    d.with_conn(|c| {
        let mut buf = Vec::new();
        let mut offset = 0u64;
        loop {
            let resp = c.call(&protoagent_protocol::Request::ReadFile {
                path: path.into(),
                offset,
                len: READ_CHUNK,
            })?;
            let chunk: protoagent_protocol::FileChunk = serde_json::from_value(
                resp.data
                    .ok_or_else(|| anyhow::anyhow!("empty ReadFile reply"))?,
            )?;
            if chunk.size > max_bytes {
                return Ok(None);
            }
            let bytes = chunk.bytes()?;
            if bytes.is_empty() {
                break;
            }
            if (buf.len() as u64).saturating_add(bytes.len() as u64) > max_bytes {
                return Ok(None);
            }
            buf.extend_from_slice(&bytes);
            offset += bytes.len() as u64;
            if offset >= chunk.size {
                break;
            }
        }
        Ok(Some(buf))
    })
}

fn apply_prefs_to_editor(editor: &mut CodeEditor, prefs: &crate::persist::EditorPrefs) {
    editor.set_font_size(prefs.font_size.clamp(11.0, 22.0), true);
    let indent = match prefs.indent.as_str() {
        "spaces_2" => IndentStyle::Spaces(2),
        "tabs" => IndentStyle::Tab,
        _ => IndentStyle::Spaces(4),
    };
    editor.set_indent_style(indent);
    editor.set_show_whitespace(prefs.show_whitespace);
    editor.set_show_indent_guides(prefs.indent_guides);
    editor.set_sticky_scroll_enabled(prefs.sticky_scroll);
    editor.set_bracket_pair_colorization_enabled(prefs.rainbow_brackets);
}

fn decode_full_image(raw: &[u8]) -> Option<(ImageHandle, u32, u32)> {
    let img = image::load_from_memory(raw).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((ImageHandle::from_rgba(w, h, rgba.into_raw()), w, h))
}

/// A cheap fingerprint of a buffer's text, to tell whether it changed since a save began.
fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}
