//! Pure file browser state model (no `iced`, no IO): bounded directory LRU cache,
//! generation-guarded async loading, sorting, filtering, multi-selection, tree flattening,
//! and Miller column chain management.

use protoagent_protocol::{FileEntry, FileListing};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::Path;
use thiserror::Error;

/// Maximum directories retained in [`DirCache`] before least-recently-used eviction.
pub const MAX_CACHED_DIRS: usize = 64;

/// Maximum nesting depth rendered in [`ViewMode::Tree`] to guard against symlink/mount loops.
pub const MAX_TREE_DEPTH: u16 = 32;

/// Monotonic generation counter assigned to each directory load; stale replies are dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadGen(pub u64);

/// Display mode of the file browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Table,
    Tree,
    Grid,
    Columns,
}

impl ViewMode {
    pub const ALL: [Self; 4] = [Self::Table, Self::Tree, Self::Grid, Self::Columns];

    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "Table",
            Self::Tree => "Tree",
            Self::Grid => "Grid",
            Self::Columns => "Columns",
        }
    }
}

/// Column used for sorting directory entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Ext,
    Size,
    Modified,
}

/// Active sort specification shared across all view modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortSpec {
    pub by: SortBy,
    pub asc: bool,
    pub dirs_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self {
            by: SortBy::Name,
            asc: true,
            dirs_first: true,
        }
    }
}

impl SortSpec {
    /// Toggles direction when clicking the active column, or switches to `by` with its
    /// natural initial direction (ascending for Name/Ext, descending for Size/Modified).
    pub fn toggle(&mut self, by: SortBy) {
        if self.by == by {
            self.asc = !self.asc;
        } else {
            self.by = by;
            self.asc = matches!(by, SortBy::Name | SortBy::Ext);
        }
    }

    pub fn cmp_entries(&self, a: &FileEntry, b: &FileEntry) -> std::cmp::Ordering {
        let dir_ord = if self.dirs_first {
            (!a.is_dir_like()).cmp(&(!b.is_dir_like()))
        } else {
            std::cmp::Ordering::Equal
        };
        if dir_ord != std::cmp::Ordering::Equal {
            return dir_ord;
        }
        let primary = match self.by {
            SortBy::Name => a
                .name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name)),
            SortBy::Ext => a
                .ext
                .cmp(&b.ext)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortBy::Size => a.size.cmp(&b.size),
            SortBy::Modified => a.mtime_ms.cmp(&b.mtime_ms),
        };
        let ordered = if self.asc { primary } else { primary.reverse() };
        ordered.then_with(|| a.name.cmp(&b.name))
    }
}

/// Typed errors surfaced by file browser operations.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FilesError {
    #[error("daemon on this node does not support file browsing yet — restart it")]
    UnsupportedDaemon,
    #[error("action is available for local nodes only")]
    LocalOnly,
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("{0}")]
    Daemon(String),
}

/// One cached directory listing, possibly accumulated across multiple pagination pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedDir {
    pub parent: Option<String>,
    pub entries: Vec<FileEntry>,
    pub total: u32,
    pub truncated: bool,
}

impl CachedDir {
    pub fn from_listing(listing: FileListing) -> Self {
        Self {
            parent: listing.parent,
            entries: listing.entries,
            total: listing.total,
            truncated: listing.truncated,
        }
    }

    /// Appends a subsequent pagination page, skipping duplicates by path.
    pub fn append_page(&mut self, listing: FileListing) {
        let existing: BTreeSet<String> = self.entries.iter().map(|e| e.path.clone()).collect();
        for entry in listing.entries {
            if !existing.contains(&entry.path) {
                self.entries.push(entry);
            }
        }
        self.total = listing.total;
        self.truncated = listing.truncated;
        if self.parent.is_none() {
            self.parent = listing.parent;
        }
    }
}

/// Loading state of a single directory path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirState {
    Loading(LoadGen),
    Ready(CachedDir),
    Failed(FilesError),
}

/// Bounded LRU cache of directory listings keyed by absolute directory path.
#[derive(Debug, Clone)]
pub struct DirCache {
    cap: usize,
    map: HashMap<String, DirState>,
    order: VecDeque<String>,
}

impl Default for DirCache {
    fn default() -> Self {
        Self::with_capacity(MAX_CACHED_DIRS)
    }
}

impl DirCache {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&self, path: &str) -> Option<&DirState> {
        self.map.get(path)
    }

    pub fn get_ready(&self, path: &str) -> Option<&CachedDir> {
        match self.map.get(path) {
            Some(DirState::Ready(dir)) => Some(dir),
            _ => None,
        }
    }

    pub fn get_ready_mut(&mut self, path: &str) -> Option<&mut CachedDir> {
        match self.map.get_mut(path) {
            Some(DirState::Ready(dir)) => Some(dir),
            _ => None,
        }
    }

    pub fn insert(&mut self, path: String, state: DirState) {
        if !self.map.contains_key(&path) {
            while self.map.len() >= self.cap {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.map.remove(&oldest);
            }
            self.order.push_back(path.clone());
        } else {
            self.touch(&path);
        }
        self.map.insert(path, state);
    }

    pub fn touch(&mut self, path: &str) {
        if let Some(pos) = self.order.iter().position(|p| p == path) {
            if let Some(key) = self.order.remove(pos) {
                self.order.push_back(key);
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Selection modifier when clicking an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectMode {
    Single,
    Toggle,
    Range,
}

/// One flattened row for [`ViewMode::Tree`], borrowing its [`FileEntry`] from [`DirCache`].
#[derive(Debug, Clone, Copy)]
pub struct TreeRow<'a> {
    pub entry: &'a FileEntry,
    pub depth: u16,
    pub expanded: bool,
    pub loading: bool,
}

/// One clickable segment in the breadcrumb bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breadcrumb {
    pub label: String,
    pub path: String,
}

/// Pure file browser model shared across all 4 view modes.
#[derive(Debug, Clone)]
pub struct FileBrowserModel {
    pub root: String,
    pub cwd: String,
    pub view: ViewMode,
    pub sort: SortSpec,
    pub show_hidden: bool,
    pub filter: String,
    pub selection: BTreeSet<String>,
    pub anchor: Option<String>,
    pub expanded: BTreeSet<String>,
    pub columns: Vec<String>,
    pub cache: DirCache,
    next_gen: u64,
    pending_gens: HashMap<String, LoadGen>,
}

impl FileBrowserModel {
    pub fn new(root: impl Into<String>) -> Self {
        let root = normalize_path(root.into());
        let cwd = root.clone();
        let columns = vec![cwd.clone()];
        Self {
            root,
            cwd,
            view: ViewMode::Table,
            sort: SortSpec::default(),
            show_hidden: false,
            filter: String::new(),
            selection: BTreeSet::new(),
            anchor: None,
            expanded: BTreeSet::new(),
            columns,
            cache: DirCache::default(),
            next_gen: 1,
            pending_gens: HashMap::new(),
        }
    }

    fn alloc_gen(&mut self) -> LoadGen {
        let g = LoadGen(self.next_gen);
        self.next_gen = self.next_gen.saturating_add(1);
        g
    }

    /// Marks `path` for loading and returns its generation token.
    /// If `force` is false and `path` is already `Ready`, keeps the cached data visible while
    /// refreshing in the background.
    pub fn begin_load(&mut self, path: &str, force_loading_state: bool) -> LoadGen {
        let g = self.alloc_gen();
        self.pending_gens.insert(path.to_string(), g);
        if force_loading_state || self.cache.get_ready(path).is_none() {
            self.cache.insert(path.to_string(), DirState::Loading(g));
        }
        g
    }

    /// Applies a `ListFiles` reply if `gen` still matches the latest request for `path`.
    /// Returns `true` when applied, `false` when dropped as stale.
    pub fn apply_listing(
        &mut self,
        path: &str,
        gen: LoadGen,
        append: bool,
        listing: FileListing,
    ) -> bool {
        if self.pending_gens.get(path).copied() != Some(gen) {
            return false;
        }
        self.pending_gens.remove(path);
        if append {
            if let Some(dir) = self.cache.get_ready_mut(path) {
                dir.append_page(listing);
                return true;
            }
        }
        self.cache.insert(
            path.to_string(),
            DirState::Ready(CachedDir::from_listing(listing)),
        );
        true
    }

    /// Applies a load error if `gen` still matches the latest request for `path`.
    pub fn apply_error(&mut self, path: &str, gen: LoadGen, err: FilesError) -> bool {
        if self.pending_gens.get(path).copied() != Some(gen) {
            return false;
        }
        self.pending_gens.remove(path);
        self.cache.insert(path.to_string(), DirState::Failed(err));
        true
    }

    /// Switches `cwd` to `path`, clears selection, and rebuilds the Miller column chain.
    pub fn navigate(&mut self, path: impl Into<String>) {
        let target = normalize_path(path.into());
        self.cwd = target;
        self.selection.clear();
        self.anchor = None;
        self.rebuild_columns();
    }

    /// Computes the parent directory of `cwd`, if any.
    pub fn parent_of_cwd(&self) -> Option<String> {
        if let Some(dir) = self.cache.get_ready(&self.cwd) {
            if dir.parent.is_some() {
                return dir.parent.clone();
            }
        }
        Path::new(&self.cwd)
            .parent()
            .map(|p| normalize_path(p.to_string_lossy().into_owned()))
            .filter(|p| p != &self.cwd)
    }

    /// Rebuilds the Miller column chain from `root` down to `cwd` (or from `/` if outside `root`).
    pub fn rebuild_columns(&mut self) {
        self.columns = build_column_chain(&self.root, &self.cwd);
    }

    /// Opens a directory from column `col_idx` in Miller columns mode, truncating columns to
    /// the right and setting `cwd` to `path`.
    pub fn open_in_column(&mut self, col_idx: usize, path: impl Into<String>) {
        let target = normalize_path(path.into());
        let keep = (col_idx + 1).min(self.columns.len());
        self.columns.truncate(keep);
        if self.columns.last().map(String::as_str) != Some(target.as_str()) {
            self.columns.push(target.clone());
        }
        self.cwd = target;
        self.selection.clear();
        self.anchor = None;
    }

    /// Toggles expansion of a directory in [`ViewMode::Tree`].
    /// Returns `true` if the directory is now expanded and not yet cached as `Ready`.
    pub fn toggle_expand(&mut self, path: &str) -> bool {
        if self.expanded.remove(path) {
            false
        } else {
            self.expanded.insert(path.to_string());
            self.cache.get_ready(path).is_none()
        }
    }

    /// Returns filtered and sorted entries for `dir`, borrowing directly from [`DirCache`].
    pub fn visible_entries<'a>(&'a self, dir: &str) -> Vec<&'a FileEntry> {
        let Some(cached) = self.cache.get_ready(dir) else {
            return Vec::new();
        };
        let needle = self.filter.trim().to_lowercase();
        let mut out: Vec<&FileEntry> = cached
            .entries
            .iter()
            .filter(|e| self.show_hidden || !e.hidden)
            .filter(|e| needle.is_empty() || e.name.to_lowercase().contains(&needle))
            .collect();
        out.sort_by(|a, b| self.sort.cmp_entries(a, b));
        out
    }

    /// Flattens `cwd` and any expanded subdirectories into ordered [`TreeRow`] items.
    pub fn tree_rows(&self) -> Vec<TreeRow<'_>> {
        let mut out = Vec::new();
        let mut visited = BTreeSet::new();
        self.collect_tree(&self.cwd, 0, &mut visited, &mut out);
        out
    }

    fn collect_tree<'a>(
        &'a self,
        dir: &'a str,
        depth: u16,
        visited: &mut BTreeSet<&'a str>,
        out: &mut Vec<TreeRow<'a>>,
    ) {
        if depth >= MAX_TREE_DEPTH || !visited.insert(dir) {
            return;
        }
        for entry in self.visible_entries(dir) {
            let expanded = entry.is_dir_like() && self.expanded.contains(&entry.path);
            let loading =
                expanded && matches!(self.cache.get(&entry.path), Some(DirState::Loading(_)));
            out.push(TreeRow {
                entry,
                depth,
                expanded,
                loading,
            });
            if expanded {
                self.collect_tree(&entry.path, depth + 1, visited, out);
            }
        }
    }

    /// Updates selection according to `mode` using the currently visible order of paths.
    pub fn select(&mut self, path: &str, mode: SelectMode, visible_order: &[String]) {
        match mode {
            SelectMode::Single => {
                self.selection.clear();
                self.selection.insert(path.to_string());
                self.anchor = Some(path.to_string());
            }
            SelectMode::Toggle => {
                if !self.selection.remove(path) {
                    self.selection.insert(path.to_string());
                    self.anchor = Some(path.to_string());
                }
            }
            SelectMode::Range => {
                let anchor_idx = self
                    .anchor
                    .as_deref()
                    .and_then(|a| visible_order.iter().position(|p| p == a));
                let target_idx = visible_order.iter().position(|p| p == path);
                if let (Some(a), Some(b)) = (anchor_idx, target_idx) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    self.selection.clear();
                    for p in &visible_order[lo..=hi] {
                        self.selection.insert(p.clone());
                    }
                } else {
                    self.select(path, SelectMode::Single, visible_order);
                }
            }
        }
    }

    /// Paths to act on for a drag or context menu triggered on `target`:
    /// if `target` is already part of `selection`, returns all selected paths; otherwise `[target]`.
    pub fn action_paths(&self, target: &str) -> Vec<String> {
        if self.selection.contains(target) && !self.selection.is_empty() {
            self.selection.iter().cloned().collect()
        } else {
            vec![target.to_string()]
        }
    }

    /// Clickable breadcrumb segments from `/` (or `root` when `cwd` is inside `root`) to `cwd`.
    pub fn breadcrumbs(&self) -> Vec<Breadcrumb> {
        let mut out = Vec::new();
        let chain = build_column_chain(&self.root, &self.cwd);
        for (idx, p) in chain.into_iter().enumerate() {
            let label = if p == "/" {
                "/".to_string()
            } else if idx == 0 && p == self.root {
                Path::new(&p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.clone())
            } else {
                Path::new(&p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.clone())
            };
            out.push(Breadcrumb { label, path: p });
        }
        out
    }

    /// Looks up a single [`FileEntry`] by absolute path across cached directories.
    pub fn find_entry(&self, path: &str) -> Option<&FileEntry> {
        let parent = Path::new(path)
            .parent()
            .map(|p| normalize_path(p.to_string_lossy().into_owned()))?;
        self.cache
            .get_ready(&parent)?
            .entries
            .iter()
            .find(|e| e.path == path)
    }
}

/// Maximum file size opened in the built-in text editor (matches `Request::WriteFile` limit).
pub const MAX_EDIT_FILE_BYTES: u64 = protoagent_protocol::MAX_WRITE_FILE as u64;

/// Maximum image file size decoded for full-size preview in the viewer.
pub const MAX_IMAGE_VIEW_BYTES: u64 = 10 * 1024 * 1024;

/// Page size (64 KiB) for read-only paged viewing of files larger than [`MAX_EDIT_FILE_BYTES`].
pub const LARGE_FILE_PAGE_BYTES: u32 = 64 * 1024;

/// Display mode for Markdown files inside the built-in viewer/editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MdMode {
    #[default]
    Preview,
    Split,
    Source,
}

impl MdMode {
    pub const ALL: [Self; 3] = [Self::Preview, Self::Split, Self::Source];

    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "Preview",
            Self::Split => "Split",
            Self::Source => "Source",
        }
    }
}

/// True for image extensions that `protoagent-ui` can decode for thumbnails/previews.
pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp"
    )
}

/// True for Markdown extensions that get the rendered preview / split editor.
pub fn is_markdown_ext(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx")
}

/// Maps a file path's filename or extension to a `syntect` / `two-face` syntax token.
pub fn syntax_for_path(path: &str) -> &'static str {
    let p = Path::new(path);
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name == "dockerfile" || name.starts_with("dockerfile.") {
        return "dockerfile";
    }
    if matches!(name.as_str(), "makefile" | "gnumakefile" | "justfile") {
        return "makefile";
    }
    if name == "cmakelists.txt" {
        return "cmake";
    }
    if name == "cargo.lock" {
        return "toml";
    }
    if name == "flake.lock" {
        return "json";
    }
    if name == ".env"
        || name.starts_with(".env.")
        || matches!(
            name.as_str(),
            ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".zprofile"
        )
    {
        return "sh";
    }
    if matches!(
        name.as_str(),
        ".gitignore" | ".dockerignore" | ".editorconfig"
    ) {
        return "ini";
    }
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => "rs",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" | "jsonc" | "jsonl" => "json",
        "md" | "markdown" | "mdx" => "md",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "ts" | "mts" | "cts" => "ts",
        "tsx" => "tsx",
        "py" | "pyi" => "py",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => "cpp",
        "java" => "java",
        "kt" | "kts" => "kt",
        "swift" => "swift",
        "rb" => "rb",
        "php" => "php",
        "sh" | "bash" | "zsh" | "fish" => "sh",
        "sql" => "sql",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" => "scss",
        "xml" | "svg" | "plist" => "xml",
        "ini" | "cfg" | "conf" | "properties" => "ini",
        "nix" => "nix",
        "lua" => "lua",
        "zig" => "zig",
        "diff" | "patch" => "diff",
        "graphql" | "gql" => "graphql",
        "proto" => "proto",
        "tf" | "hcl" => "hcl",
        "cmake" => "cmake",
        "dockerfile" => "dockerfile",
        _ => "txt",
    }
}

/// Heuristic binary check: NUL byte within the first 8 KiB.
pub fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    sample.contains(&0)
}

/// Resolves a Markdown relative link or image target against `base_file`'s directory.
/// Returns `None` for external URLs (`http://`, `https://`, `mailto:`, `data:`) or anchors (`#...`).
pub fn resolve_relative_path(base_file: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty()
        || href.starts_with('#')
        || href.starts_with("http://")
        || href.starts_with("https://")
        || href.starts_with("mailto:")
        || href.starts_with("data:")
    {
        return None;
    }
    let clean = href.split(['#', '?']).next().unwrap_or(href);
    if clean.is_empty() {
        return None;
    }
    let joined = if let Some(rest) = clean.strip_prefix("file://") {
        std::path::PathBuf::from(rest)
    } else if clean.starts_with('/') {
        std::path::PathBuf::from(clean)
    } else {
        Path::new(base_file).parent()?.join(clean)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::RootDir => parts.clear(),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(s) => {
                parts.push(s.to_string_lossy().into_owned());
            }
            std::path::Component::Prefix(_) => {}
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn normalize_path(mut p: String) -> String {
    while p.len() > 1 && p.ends_with('/') {
        p.pop();
    }
    if p.is_empty() {
        "/".to_string()
    } else {
        p
    }
}

fn build_column_chain(root: &str, cwd: &str) -> Vec<String> {
    let root_p = Path::new(root);
    let cwd_p = Path::new(cwd);
    if let Ok(rel) = cwd_p.strip_prefix(root_p) {
        let mut chain = vec![normalize_path(root.to_string())];
        let mut cur = root_p.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            chain.push(normalize_path(cur.to_string_lossy().into_owned()));
        }
        return chain;
    }
    let mut chain = Vec::new();
    let mut cur = std::path::PathBuf::new();
    for comp in cwd_p.components() {
        cur.push(comp);
        chain.push(normalize_path(cur.to_string_lossy().into_owned()));
    }
    if chain.is_empty() {
        chain.push("/".to_string());
    }
    chain
}

#[cfg(test)]
mod tests {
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
}
