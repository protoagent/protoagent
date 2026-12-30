//! Built-in file viewer & code editor tabs inside the Files workspace tab:
//! - `iced_code_editor::CodeEditor` (syntax highlighting via `two-face`, line numbers, search &
//!   replace, folding, undo/redo, multi-cursor, live JSON/TOML/YAML diagnostics)
//! - Interactive Markdown preview & Split mode (`components::markdown`: GFM tables, clickable
//!   tasklist checkboxes, heading outline, `#anchor` jumps, proportional scroll sync, relative
//!   images loaded via daemon)
//! - Full-size image viewer & paged read-only viewer for large files (> 2 MiB)
//! - Optimistic-locked atomic saves via `Request::WriteFile`, external `mtime_ms` auto-reload on
//!   focus/tab switch, rename/delete tab sync, resizable splits, and dirty-close guards.

use super::diff::{parse_unified_diff, unified_diff_lines, DiffOverlay, DiffViewMode};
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
use protoagent_ui_lib::components::{MdDoc, MdImage};
use protoagent_ui_lib::files_model::{
    is_image_ext, is_markdown_ext, looks_binary, resolve_relative_path, syntax_for_path,
    FilesError, LoadGen, MdMode, LARGE_FILE_PAGE_BYTES, MAX_EDIT_FILE_BYTES, MAX_IMAGE_VIEW_BYTES,
};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Delay before running background `MdDoc::parse` after a content-mutating keystroke.
const MD_PREVIEW_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(180);

mod disk;
mod edit;
mod load;
mod tabs;
mod view;
// the areas share their helpers through here (`use super::*` in each)
use edit::*;
use load::*;
#[cfg(test)]
pub(crate) use load::{align_large_page, should_try_worktree_fallback};
#[cfg(test)]
pub(crate) use view::split_link_path_and_line;

/// Maximum open file tabs retained at once (oldest clean tab is evicted when exceeded).
pub(in crate::app::files) const MAX_OPEN_TABS: usize = 16;

/// Serializes unit tests that rely on `iced_code_editor`'s process-global focused editor ID.
#[cfg(test)]
pub(crate) static EDITOR_FOCUS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquires [`EDITOR_FOCUS_TEST_LOCK`], recovering gracefully if an earlier test panicked.
#[cfg(test)]
pub(crate) fn lock_editor_focus() -> std::sync::MutexGuard<'static, ()> {
    EDITOR_FOCUS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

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
    /// Monotonic generation counter guarding debounced off-UI-thread Markdown parses.
    md_parse_gen: u64,
    /// Shared mirror of `md_parse_gen` so superseded debounced tasks skip `spawn_blocking`.
    md_parse_latest: Arc<AtomicU64>,
    /// Decoded relative/local images (raster or SVG) referenced inside a Markdown preview.
    pub md_images: HashMap<String, Option<MdImage>>,
    md_images_in_flight: HashSet<String>,
    /// Live config validation diagnostics (JSON / TOML / YAML).
    config_diagnostics: Vec<Diagnostic>,
    /// Diagnostics published by the attached local LSP server.
    lsp_diagnostics: Vec<Diagnostic>,
    /// Merged view of config + LSP diagnostics rendered in the editor and Problems drawer.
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
    /// Workspace root associated with `lsp_server` for reference-tracked server shutdown.
    pub lsp_root: Option<String>,
    /// Hover tooltip & completion menu state for the attached local LSP server.
    pub lsp_overlay: LspOverlayState,
    /// Per-tab font size override (logical px, `11.0..=22.0`); `None` follows `prefs.editor.font_size`.
    pub font_override: Option<f32>,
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
        apply_prefs_to_editor(&mut editor, prefs, None);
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
            md_parse_gen: 0,
            md_parse_latest: Arc::new(AtomicU64::new(0)),
            md_images: HashMap::new(),
            md_images_in_flight: HashSet::new(),
            config_diagnostics: diagnostics.clone(),
            lsp_diagnostics: Vec::new(),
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
            lsp_root: None,
            lsp_overlay: LspOverlayState::new(),
            font_override: None,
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
        apply_prefs_to_editor(&mut self.editor, prefs, self.font_override);
    }

    pub fn is_dirty(&self) -> bool {
        self.editor.is_modified()
    }

    /// Gives this `CodeEditor` full keyboard focus (focused editor ID and canvas focus flag).
    ///
    /// `CodeEditor::request_focus()` alone only updates the focused ID; sending
    /// `CodeMsg::CanvasFocusGained` unlocks `has_canvas_focus` so typing works immediately.
    pub fn focus_editor(&mut self) {
        self.editor.request_focus();
        let _ = self.editor.update(&CodeMsg::CanvasFocusGained);
    }

    /// Recomputes the merged diagnostics list from config + LSP sources and pushes it to the editor.
    fn recompute_diagnostics(&mut self) {
        let mut merged =
            Vec::with_capacity(self.config_diagnostics.len() + self.lsp_diagnostics.len());
        merged.extend(self.config_diagnostics.iter().cloned());
        merged.extend(self.lsp_diagnostics.iter().cloned());
        self.editor.set_diagnostics(merged.clone());
        self.diagnostics = merged;
    }

    /// Current Markdown preview parse generation (incremented on scheduled edits and sync parses).
    pub fn md_parse_gen(&self) -> u64 {
        self.md_parse_gen
    }

    /// Re-runs live config diagnostics against an already-fetched buffer snapshot.
    pub(in crate::app::files) fn refresh_diagnostics_from(&mut self, path: &str, content: &str) {
        self.config_diagnostics = validate_config(path, content);
        self.recompute_diagnostics();
    }

    /// Re-runs live config diagnostics and updates `CodeEditor` underlines.
    pub fn refresh_diagnostics(&mut self, path: &str) {
        let content = self.editor.content();
        self.refresh_diagnostics_from(path, &content);
    }

    /// Replaces the LSP diagnostics for this tab without clobbering config diagnostics.
    pub fn set_lsp_diagnostics(&mut self, diags: Vec<Diagnostic>) {
        self.lsp_diagnostics = diags;
        self.recompute_diagnostics();
    }

    /// Detaches any attached LSP client and clears transient hover/completion overlays.
    pub fn detach_lsp(&mut self) {
        if self.lsp_server.is_some() || self.lsp_root.is_some() {
            self.editor.detach_lsp();
            self.lsp_server = None;
            self.lsp_root = None;
            self.lsp_overlay.clear_hover();
            self.lsp_overlay.clear_completions();
        }
    }

    /// Advances the Markdown parse generation and mirrors it to the shared atomic so any earlier
    /// in-flight debounced task is cancelled before parsing or ignored on completion.
    fn bump_md_parse_gen(&mut self) -> u64 {
        self.md_parse_gen = self.md_parse_gen.wrapping_add(1);
        self.md_parse_latest
            .store(self.md_parse_gen, Ordering::Release);
        self.md_parse_gen
    }

    /// Re-parses `md_doc` synchronously if this is a Markdown file with a visible preview and the
    /// buffer changed (used for explicit one-shot actions: mode switch, task toggle, image paste,
    /// rename). Cancels any older in-flight debounced parse.
    fn sync_markdown_preview(&mut self) -> bool {
        if !self.is_markdown || self.md_mode == MdMode::Source {
            return false;
        }
        let current = self.editor.content();
        self.bump_md_parse_gen();
        if current == self.md_rendered_src && self.md_doc.is_some() {
            return false;
        }
        self.md_doc = Some(MdDoc::parse(&current));
        self.md_rendered_src = current;
        true
    }

    /// Schedules a debounced background `MdDoc::parse` for `content`, discarding superseded edits
    /// both before `spawn_blocking` (via `md_parse_latest`) and on arrival (via `md_parse_gen`).
    pub(in crate::app::files) fn schedule_markdown_preview(
        &mut self,
        key: FileTabKey,
        content: String,
    ) -> Task<Msg> {
        if !self.is_markdown || self.md_mode == MdMode::Source {
            return Task::none();
        }
        if content == self.md_rendered_src && self.md_doc.is_some() {
            return Task::none();
        }
        let gen = self.bump_md_parse_gen();
        let latest = Arc::clone(&self.md_parse_latest);
        Task::perform(
            async move {
                tokio::time::sleep(MD_PREVIEW_DEBOUNCE).await;
                if latest.load(Ordering::Acquire) != gen {
                    return None;
                }
                tokio::task::spawn_blocking(move || {
                    let doc = MdDoc::parse(&content);
                    (content, doc)
                })
                .await
                .ok()
            },
            move |res| match res {
                Some((src, doc)) => Msg::Files(FilesMsg::Editor(EditorMsg::MdPreviewParsed {
                    key,
                    gen,
                    src,
                    doc,
                })),
                None => Msg::Noop,
            },
        )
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
    Svg {
        handle: iced::widget::svg::Handle,
        size: u64,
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
    /// Restored word-wrap override to apply once async loading completes.
    pub restored_wrap: Option<bool>,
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
    Svg {
        bytes: Vec<u8>,
        size: u64,
    },
    Unsupported {
        reason: String,
        size: u64,
    },
    /// Path turned out to be a directory (e.g. clicked from a Markdown link): navigate Explorer.
    Directory(String),
    /// Original path was inside a deleted worktree; loaded from the fallback project path.
    Remapped {
        path: String,
        file: Box<LoadedFile>,
    },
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

/// Where `EditorMsg::GoBack` returns after opening a file directly from another view.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnTarget {
    pub label: String,
    pub dest: ReturnDest,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReturnDest {
    Screen(crate::Screen),
    WorkspaceTab(SessionKey),
}

/// Editor tab manager owned by [`crate::app::FilesUi`].
#[derive(Debug)]
pub struct EditorTabs {
    pub tabs: Vec<OpenFileTab>,
    pub active: Option<usize>,
    /// Whether the file explorer list stays visible beside the editor pane.
    pub sidebar_open: bool,
    /// Origin view to return to via `EditorMsg::GoBack` when a file was opened directly.
    pub return_to: Option<ReturnTarget>,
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
    /// Whether the collapsible Problems drawer is open at the bottom of the editor pane.
    pub problems_open: bool,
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
            return_to: None,
            sidebar_w: DEFAULT_SIDEBAR_W,
            md_split_ratio: DEFAULT_SPLIT_RATIO,
            dragging_divider: None,
            drag_last_x: None,
            tab_menu: None,
            confirm_close: None,
            confirm_close_all: false,
            problems_open: false,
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
                        doc.detach_lsp();
                    }
                    doc.is_markdown = is_markdown_ext(&ext);
                    doc.deleted_on_disk = false;
                    doc.refresh_diagnostics(&np);
                    doc.sync_markdown_preview();
                }
            }
        }
        self.prune_unused_lsp_servers();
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
                let (line, col, wrap) = t
                    .text_doc()
                    .map(|d| {
                        let (l, c) = d.editor.cursor_position();
                        (l, c, Some(d.editor.wrap_enabled()))
                    })
                    .unwrap_or((0, 0, None));
                crate::persist::SavedFileTab {
                    path: t.key.path.clone(),
                    node: if t.key.node.is_local() {
                        String::new()
                    } else {
                        t.key.node.as_str().to_string()
                    },
                    md_mode,
                    preview: t.preview,
                    line,
                    col,
                    wrap,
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

    /// Drops any running LSP server no longer referenced by an open editor tab.
    pub fn prune_unused_lsp_servers(&mut self) {
        let active: HashSet<(&str, &str)> = self
            .tabs
            .iter()
            .filter_map(OpenFileTab::text_doc)
            .filter_map(|doc| Some((doc.lsp_root.as_deref()?, doc.lsp_server?)))
            .collect();
        self.lsp.retain_active(&active);
    }

    /// Detaches LSP clients from all open tabs and shuts down every running server.
    pub fn shutdown_lsp(&mut self) {
        for tab in &mut self.tabs {
            if let TabBody::Text(doc) = &mut tab.body {
                doc.detach_lsp();
            }
        }
        self.lsp.shutdown_all();
    }

    /// Closes every open editor tab, detaching LSP clients and shutting down all servers.
    pub fn close_all_tabs(&mut self) {
        self.shutdown_lsp();
        self.tabs.clear();
        self.active = None;
        self.tab_menu = None;
        self.confirm_close = None;
        self.confirm_close_all = false;
        self.sidebar_open = true;
    }

    /// Closes all unmodified tabs except `keep` (dirty tabs stay open to avoid data loss).
    pub fn close_other_tabs(&mut self, keep: usize) {
        if keep >= self.tabs.len() {
            return;
        }
        let keep_key = self.tabs[keep].key.clone();
        for tab in &mut self.tabs {
            if tab.key != keep_key && !tab.is_dirty() {
                if let TabBody::Text(doc) = &mut tab.body {
                    doc.detach_lsp();
                }
            }
        }
        self.tabs.retain(|t| t.key == keep_key || t.is_dirty());
        self.active = self.tabs.iter().position(|t| t.key == keep_key).or(Some(0));
        self.tab_menu = None;
        self.confirm_close = None;
        self.prune_unused_lsp_servers();
    }

    /// Closes every unmodified tab.
    pub fn close_saved_tabs(&mut self) {
        let active_key = self.active_tab().map(|t| t.key.clone());
        for tab in &mut self.tabs {
            if !tab.is_dirty() {
                if let TabBody::Text(doc) = &mut tab.body {
                    doc.detach_lsp();
                }
            }
        }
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
        self.prune_unused_lsp_servers();
    }

    /// Removes tab `idx` and keeps `active` valid.
    pub fn remove_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        if let TabBody::Text(doc) = &mut self.tabs[idx].body {
            doc.editor.lose_focus();
            doc.detach_lsp();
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
        self.prune_unused_lsp_servers();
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

    /// Inserts `tab` immediately after the active tab (or at the end when none is active)
    /// and activates it.
    pub(in crate::app::files) fn insert_tab_after_active(&mut self, tab: OpenFileTab) {
        let insert_at = self
            .active
            .map_or(self.tabs.len(), |i| (i + 1).min(self.tabs.len()));
        self.tabs.insert(insert_at, tab);
        self.active = Some(insert_at);
    }
}

/// Parses a `#L<1-based>` (or `#L<start>-L<end>`) fragment into a 0-based editor line index.
pub(in crate::app::files) fn parse_file_url_line(url: &str) -> Option<usize> {
    let frag = url.split_once('#')?.1;
    let rest = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l'))?;
    let end = rest.bytes().take_while(u8::is_ascii_digit).count();
    let one_based: usize = rest[..end].parse().ok()?;
    one_based.checked_sub(1)
}

/// Routes text file links/artifacts (`file://...`) to the built-in editor tab; non-text
/// files and web URLs open via the OS handler.
pub(crate) fn open_url_msg(node: &NodeId, url: &str) -> Msg {
    if let Some(path) = protoagent_core::extract::file_url_path(url) {
        if protoagent_ui_lib::files_model::is_text_artifact_path(&path) {
            return Msg::Files(FilesMsg::Editor(EditorMsg::OpenOn {
                node: node.clone(),
                path,
                line: parse_file_url_line(url),
            }));
        }
    }
    Msg::Window(WindowMsg::open_on(node, url.to_string()))
}

/// Messages for the built-in file viewer & editor (`FilesMsg::Editor`).
#[derive(Debug, Clone)]
pub enum EditorMsg {
    /// Opens `path` on the browser's current node (`edit = true` opens Markdown in Split mode).
    Open {
        path: String,
        edit: bool,
    },
    /// Opens `path` on `node` in the `Files` workspace tab (inserted beside the selected
    /// tab when newly opened in `Win::Main`, or activating/raising its existing tab or
    /// auxiliary window), optionally jumping to 0-based `line`.
    OpenOn {
        node: NodeId,
        path: String,
        line: Option<usize>,
    },
    /// Opens `path` into the reusable preview tab (italic title); pins if already open.
    OpenPreview(String),
    /// Opens `path` and jumps cursor to 0-based `(line, col)`.
    OpenAtLine {
        path: String,
        line: usize,
        col: usize,
    },
    /// Explicitly opens `path` on `node` with the OS default application (or remote download).
    OpenExternal {
        node: NodeId,
        path: String,
    },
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
    GoBack,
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
    /// Switches a standalone `.svg` preview tab into the editable XML code editor.
    EditSvgSource,
    Event(CodeMsg),
    /// Reads the system clipboard and dispatches `CodeMsg::Paste` (used for non-Latin `Ctrl+V`).
    PasteClipboard,
    /// Pastes a clipboard image into `assets/paste-<ms>.png` beside the active Markdown file
    /// and inserts a relative `![image](...)` link (`Ctrl+Shift+V`).
    PasteMdImage,
    /// Result of saving a pasted Markdown clipboard image via the daemon.
    MdImagePasted {
        key: FileTabKey,
        res: Result<String, String>,
    },
    /// Toggles the collapsible Problems drawer at the bottom of the editor pane.
    ToggleProblems,
    /// Interaction with the local LSP hover / completion overlay.
    LspOverlay(LspOverlayMessage),
    /// Requests LSP completions at the cursor (`Ctrl+Space`).
    LspRequestCompletion,
    /// Requests LSP Go to Definition at the cursor (`F12`).
    LspGotoDefinition,
    /// Wake notification emitted immediately when a local LSP server pushes an event.
    LspWake,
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
    /// Switches the active diff overlay between Unified and side-by-side Split views.
    SetDiffMode(DiffViewMode),
    /// Updates the virtualized diff overlay viewport scroll offset and height.
    DiffScrolled {
        offset_y: f32,
        viewport_h: f32,
    },
    /// Completion of a debounced off-UI-thread `MdDoc::parse` for a Markdown tab.
    MdPreviewParsed {
        key: FileTabKey,
        gen: u64,
        src: String,
        doc: MdDoc,
    },
    /// Opens inline confirmation to revert the active tracked file to `HEAD`.
    RequestRevert,
    /// Executes `Request::GitRevertFile` for the active tracked file.
    ConfirmRevert,
    /// Cancels the inline revert confirmation.
    CancelRevert,
    /// Result of background `Request::GitRevertFile`.
    Reverted {
        key: FileTabKey,
        res: Result<(), String>,
    },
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
    /// Routes an `EditorMsg` to the handler of its area (`tabs`, `load`, `edit`, `view`).
    pub(crate) fn handle_editor(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
            EditorMsg::Open { .. }
            | EditorMsg::OpenOn { .. }
            | EditorMsg::OpenPreview(..)
            | EditorMsg::OpenAtLine { .. }
            | EditorMsg::OpenExternal { .. }
            | EditorMsg::SelectTab(..)
            | EditorMsg::PinTab(..)
            | EditorMsg::TabMenu(..)
            | EditorMsg::MoveTab(..)
            | EditorMsg::CloseOtherTabs(..)
            | EditorMsg::CloseSavedTabs
            | EditorMsg::CycleTab(..)
            | EditorMsg::CloseTab(..)
            | EditorMsg::ConfirmDiscard(..)
            | EditorMsg::ConfirmSaveAndClose(..)
            | EditorMsg::CancelClose
            | EditorMsg::ConfirmCloseWorkspace
            | EditorMsg::CancelCloseWorkspace
            | EditorMsg::ToggleSidebar
            | EditorMsg::GoBack
            | EditorMsg::DividerDrag(..)
            | EditorMsg::DividerMove(..) => self.handle_editor_tabs(msg),
            EditorMsg::Loaded { .. }
            | EditorMsg::LargePage(..)
            | EditorMsg::LargePageLoaded { .. }
            | EditorMsg::LargeSearchQuery(..)
            | EditorMsg::LargeSearchSubmit
            | EditorMsg::LargeSearchLoaded { .. }
            | EditorMsg::EditSvgSource => self.handle_editor_load(msg),
            EditorMsg::PasteClipboard
            | EditorMsg::PasteMdImage
            | EditorMsg::MdImagePasted { .. }
            | EditorMsg::ToggleProblems
            | EditorMsg::LspOverlay(..)
            | EditorMsg::LspRequestCompletion
            | EditorMsg::LspGotoDefinition
            | EditorMsg::LspWake
            | EditorMsg::Event(..)
            | EditorMsg::MdPreviewParsed { .. } => self.handle_editor_edit(msg),
            EditorMsg::Save { .. }
            | EditorMsg::Saved { .. }
            | EditorMsg::Reload
            | EditorMsg::ExternalChecked { .. }
            | EditorMsg::GitDiffLoaded { .. }
            | EditorMsg::ShowConflictDiff
            | EditorMsg::ConflictDiffLoaded { .. }
            | EditorMsg::ShowGitDiff
            | EditorMsg::SetDiffMode(_)
            | EditorMsg::DiffScrolled { .. }
            | EditorMsg::RequestRevert
            | EditorMsg::ConfirmRevert
            | EditorMsg::CancelRevert
            | EditorMsg::Reverted { .. }
            | EditorMsg::CloseDiff => self.handle_editor_disk(msg),
            EditorMsg::SetMdMode(..)
            | EditorMsg::CycleMdMode
            | EditorMsg::SetOutline(..)
            | EditorMsg::JumpToLine(..)
            | EditorMsg::ToggleMdTask(..)
            | EditorMsg::ToggleWrap
            | EditorMsg::ToggleVim
            | EditorMsg::Format
            | EditorMsg::OpenSearch
            | EditorMsg::MdLink(..)
            | EditorMsg::MdCopyCode(..)
            | EditorMsg::MdImageLoaded { .. } => self.handle_editor_view(msg),
        }
    }
}
