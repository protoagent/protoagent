//! File browser helpers: opening the tab, directory fetches, selection paste, previews and thumbnails.

use super::*;

impl App {
    /// Opens the browser's workspace tab (a tab of the focused group, or comes forward when
    /// open) on `node` at `path`, and shows the workspace.
    pub(super) fn open_files_at(&mut self, node: NodeId, path: String) -> Task<Msg> {
        let files = SessionKey::files();
        self.ws.open(&ProjectKey::local(""), &files, None);
        self.screen = crate::Screen::Terminal;
        let switched_node = self.files.node != node;
        self.files.menu = None;
        self.files.drag = FileDrag::Idle;
        self.files.editor.return_to = None;
        self.files.editor.sidebar_open = true;
        self.files.search.open = false;
        if switched_node {
            self.files.node = node;
            self.files.model = FileBrowserModel::new(path);
            self.files.thumbs.clear();
            self.files.project_files = None;
            self.files.project_files_loading = None;
            self.files.git_status.clear();
        } else {
            self.files.model.root = path.clone();
            self.files.model.navigate(path);
        }
        let cwd = self.files.model.cwd.clone();
        let node = self.files.node.clone();
        let root = self.files.model.root.clone();
        Task::batch([
            self.fetch_dir(cwd, 0, false, false),
            self.ensure_project_files(node, root),
            self.fetch_git_status(),
        ])
    }

    /// Fetches working-tree git status badges (`M`/`A`/`U`/`D`/`R`) for the current browser root.
    pub(crate) fn fetch_git_status(&mut self) -> Task<Msg> {
        if self.files.git_status_in_flight {
            return Task::none();
        }
        self.files.git_status_in_flight = true;
        let node = self.files.node.clone();
        let root = self.files.model.root.clone();
        let d = Daemon::for_node(&node);
        perform(
            move || {
                d.with_conn(|c| c.git_repo_status(&root))
                    .map(|r| r.entries.into_iter().collect::<HashMap<_, _>>())
                    .unwrap_or_default()
            },
            move |entries| Msg::Files(FilesMsg::GitStatusLoaded { node, entries }),
        )
    }

    /// Periodically refreshes working-tree git status badges while the Files tab is visible
    /// (every 3 daemon ticks ≈ 6 s) so edits made by agents in terminals show up automatically.
    pub(crate) fn tick_git_status(&mut self) -> Task<Msg> {
        self.files.git_status_tick = self.files.git_status_tick.wrapping_add(1);
        if !self.files.git_status_tick.is_multiple_of(3) {
            return Task::none();
        }
        self.fetch_git_status()
    }

    /// Loads recursive project file paths for Quick Open if not already cached for `(node, root)`.
    pub(crate) fn ensure_project_files(&mut self, node: NodeId, root: String) -> Task<Msg> {
        let same = self
            .files
            .project_files
            .as_ref()
            .is_some_and(|p| p.node == node && p.root == root);
        let want = Some((node.clone(), root.clone()));
        if same || self.files.project_files_loading == want {
            return Task::none();
        }
        self.files.project_files_loading = want;
        let d = Daemon::for_node(&node);
        let req_root = root.clone();
        perform(
            move || {
                d.with_conn(|c| c.find_files(&req_root, 0))
                    .map_err(|e| e.to_string())
            },
            move |res| Msg::Files(FilesMsg::ProjectFilesLoaded { node, root, res }),
        )
    }

    /// Runs `Request::SearchFiles` across the current browser root directory.
    pub(super) fn run_project_search(&mut self) -> Task<Msg> {
        let query = self.files.search.query.trim().to_string();
        self.files.search.gen = self.files.search.gen.saturating_add(1);
        let gen = self.files.search.gen;
        if query.is_empty() {
            self.files.search.loading = false;
            self.files.search.matches.clear();
            self.files.search.truncated = false;
            self.files.search.error = None;
            return Task::none();
        }
        self.files.search.loading = true;
        self.files.search.error = None;
        self.files.search.confirm_replace = false;
        let node = self.files.node.clone();
        let root = self.files.model.root.clone();
        let case_sensitive = self.files.search.case_sensitive;
        let regex = self.files.search.regex;
        let include_glob = self.files.search.include_glob.clone();
        let d = Daemon::for_node(&node);
        perform(
            move || {
                d.with_conn(|c| {
                    c.search_files_opts(&root, &query, case_sensitive, regex, &include_glob, 0)
                })
                .map_err(|e| e.to_string())
            },
            move |res| Msg::Files(FilesMsg::SearchLoaded { gen, res }),
        )
    }

    /// Runs atomic `Request::ReplaceInFiles` across the current browser root directory.
    pub(super) fn run_project_replace(&mut self) -> Task<Msg> {
        let query = self.files.search.query.trim().to_string();
        if query.is_empty() {
            return Task::none();
        }
        self.files.search.replacing = true;
        self.files.search.confirm_replace = false;
        self.files.search.error = None;
        let node = self.files.node.clone();
        let root = self.files.model.root.clone();
        let replacement = self.files.search.replace.clone();
        let case_sensitive = self.files.search.case_sensitive;
        let regex = self.files.search.regex;
        let include_glob = self.files.search.include_glob.clone();
        let d = Daemon::for_node(&node);
        perform(
            move || {
                d.with_conn(|c| {
                    c.replace_in_files(
                        &root,
                        &query,
                        &replacement,
                        case_sensitive,
                        regex,
                        &include_glob,
                        Vec::new(),
                    )
                })
                .map_err(|e| e.to_string())
            },
            |res| Msg::Files(FilesMsg::ReplaceDone(res)),
        )
    }

    /// Where the browser opens on a node: its current project there, else its first project on
    /// the rail, else the home folder (local) or `/` (a remote node's home is not known here).
    pub(super) fn node_files_root(&self, node: &NodeId) -> String {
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

    pub(crate) fn default_files_root(&self) -> (NodeId, String) {
        if let Some(p) = self.current_project() {
            return (p.node, p.path);
        }
        if let Some(t) = self.ws.focused() {
            return (t.project.node.clone(), t.project.path.clone());
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
        (NodeId::local(), home)
    }

    pub(super) fn fetch_dir(
        &mut self,
        path: String,
        offset: u32,
        append: bool,
        force: bool,
    ) -> Task<Msg> {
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

    pub(super) fn ensure_columns_loaded(&mut self) -> Task<Msg> {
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

    pub(super) fn visible_paths_for_selection(&self) -> Vec<String> {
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

    pub(super) fn paste_paths_into_session(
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
                .map(|p| super::super::term::quote_path(p))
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

    pub(super) fn request_selected_preview(&mut self) -> Task<Msg> {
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

    pub(super) fn request_visible_thumbs(&mut self) -> Task<Msg> {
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
pub(super) fn decode_thumb(raw: &[u8]) -> Option<ImageHandle> {
    let img = image::load_from_memory(raw).ok()?;
    let thumb = img.thumbnail(96, 96).to_rgba8();
    let (w, h) = thumb.dimensions();
    Some(ImageHandle::from_rgba(w, h, thumb.into_raw()))
}
