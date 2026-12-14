//! `FilesMsg` handler: `App::handle_files`.

use super::*;

impl App {
    pub(crate) fn handle_files(&mut self, msg: FilesMsg) -> Task<Msg> {
        match msg {
            FilesMsg::Toggle => {
                let files = SessionKey::files();
                if self.screen == crate::Screen::Terminal && self.ws.focused_key() == Some(&files) {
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
            FilesMsg::Close => {
                if self.files.editor.is_any_dirty() {
                    self.files.editor.confirm_close_all = true;
                    return Task::none();
                }
                self.files.editor.confirm_close_all = false;
                self.files.editor.blur_active();
                self.files.menu = None;
                self.files.drag = FileDrag::Idle;
                self.ws.close_session(&SessionKey::files());
                self.after_close()
            }
            FilesMsg::Navigate(path) => {
                self.files.menu = None;
                self.files.editor.blur_active();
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
                Task::batch([
                    self.fetch_dir(cwd, 0, false, true),
                    self.fetch_git_status(),
                ])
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
                self.files.editor.blur_active();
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
                self.files.editor.blur_active();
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
                let mode = if self.keys.shift_held {
                    SelectMode::Range
                } else if self.keys.cmd_held {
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
                // VS Code ergonomics: while editor tabs are open, single-clicking a regular file
                // in the Explorer sidebar opens it in the reusable preview tab (italic title).
                if self.files.editor.has_tabs() && !self.keys.shift_held && !self.keys.cmd_held {
                    let is_file = self
                        .files
                        .model
                        .find_entry(&path)
                        .is_some_and(|e| !e.is_dir_like());
                    if is_file {
                        return self.open_file_preview(path);
                    }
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
                self.open_file_in_editor(path, false)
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
                let ok = super::super::window::set_clipboard(text);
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
                let ok = super::super::window::set_clipboard_files(&paths);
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
            FilesMsg::PromptNewFile => {
                self.files.menu = None;
                self.files.editor.blur_active();
                self.files.inline = Some(InlineAction::NewFile {
                    name: String::new(),
                });
                Task::none()
            }
            FilesMsg::PromptNewFolder => {
                self.files.menu = None;
                self.files.editor.blur_active();
                self.files.inline = Some(InlineAction::NewFolder {
                    name: String::new(),
                });
                Task::none()
            }
            FilesMsg::PromptRename(path) => {
                self.files.menu = None;
                self.files.editor.blur_active();
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.files.inline = Some(InlineAction::Rename { path, name });
                Task::none()
            }
            FilesMsg::PromptDelete(path) => {
                self.files.menu = None;
                self.files.editor.blur_active();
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
                    Some(InlineAction::NewFile { name })
                    | Some(InlineAction::NewFolder { name })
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
                let node = self.files.node.clone();
                let d = Daemon::for_node(&node);
                match action {
                    InlineAction::NewFile { name } => {
                        let name = name.trim().to_string();
                        if name.is_empty()
                            || name.contains('/')
                            || name.contains('\\')
                            || name == "."
                            || name == ".."
                        {
                            self.push_event("invalid file name", None);
                            return Task::none();
                        }
                        let target = std::path::Path::new(&self.files.model.cwd)
                            .join(&name)
                            .to_string_lossy()
                            .into_owned();
                        perform(
                            move || {
                                if d.with_conn(|c| c.stat_file(&target)).is_ok() {
                                    return Err(format!("file already exists: {name}"));
                                }
                                match d.with_conn(|c| c.write_file(&target, b"", None)) {
                                    Ok(_) => Ok(target),
                                    Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                        Err(FilesError::UnsupportedDaemon.to_string())
                                    }
                                    Err(e) => Err(e.to_string()),
                                }
                            },
                            |res| Msg::Files(FilesMsg::FileCreated(res)),
                        )
                    }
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
                            |res| {
                                Msg::Files(FilesMsg::Mutated {
                                    res,
                                    effect: MutationEffect::None,
                                })
                            },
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
                        let eff = MutationEffect::Renamed {
                            node,
                            from: path.clone(),
                            to: to.clone(),
                        };
                        perform(
                            move || match d.with_conn(|c| c.rename_path(&path, &to)) {
                                Ok(()) => Ok(format!("renamed to {name}")),
                                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                    Err(FilesError::UnsupportedDaemon.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            },
                            move |res| Msg::Files(FilesMsg::Mutated { res, effect: eff }),
                        )
                    }
                    InlineAction::ConfirmDelete { path, name, is_dir } => {
                        self.files.model.selection.remove(&path);
                        let eff = MutationEffect::Deleted {
                            node,
                            path: path.clone(),
                        };
                        perform(
                            move || match d.with_conn(|c| c.delete_path(&path, is_dir)) {
                                Ok(()) => Ok(format!("deleted {name}")),
                                Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                    Err(FilesError::UnsupportedDaemon.to_string())
                                }
                                Err(e) => Err(e.to_string()),
                            },
                            move |res| Msg::Files(FilesMsg::Mutated { res, effect: eff }),
                        )
                    }
                }
            }
            FilesMsg::Mutated { res, effect } => match res {
                Ok(note) => {
                    match effect {
                        MutationEffect::None => {}
                        MutationEffect::Renamed { node, from, to } => {
                            self.files.editor.sync_renamed(&node, &from, &to);
                        }
                        MutationEffect::Deleted { node, path } => {
                            self.files.editor.mark_deleted(&node, &path);
                        }
                    }
                    self.push_event(&note, None);
                    let cwd = self.files.model.cwd.clone();
                    Task::batch([
                        self.fetch_dir(cwd, 0, false, true),
                        self.fetch_git_status(),
                    ])
                }
                Err(e) => {
                    self.push_event(&e, None);
                    Task::none()
                }
            },
            FilesMsg::FileCreated(res) => match res {
                Ok(path) => {
                    let name = std::path::Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.clone());
                    self.push_event(&format!("created file {name}"), None);
                    let cwd = self.files.model.cwd.clone();
                    let refresh = self.fetch_dir(cwd, 0, false, true);
                    let open = self.open_file_in_editor(path, true);
                    let git = self.fetch_git_status();
                    Task::batch([refresh, open, git])
                }
                Err(e) => {
                    self.push_event(&e, None);
                    Task::none()
                }
            },
            FilesMsg::OpenProjectSearch => {
                let mut tasks = Vec::new();
                let files = SessionKey::files();
                if self.screen != crate::Screen::Terminal || self.ws.focused_key() != Some(&files) {
                    let (node, path) = self.default_files_root();
                    tasks.push(self.open_files_at(node, path));
                }
                self.files.editor.blur_active();
                self.files.editor.sidebar_open = true;
                self.files.search.open = true;
                tasks.push(iced::widget::operation::focus(
                    self.files.search.input_id.clone(),
                ));
                Task::batch(tasks)
            }
            FilesMsg::CloseProjectSearch => {
                self.files.search.open = false;
                Task::none()
            }
            FilesMsg::SearchQuery(q) => {
                self.files.search.query = q;
                if self.files.search.query.trim().len() >= 2
                    || self.files.search.query.trim().is_empty()
                {
                    self.run_project_search()
                } else {
                    Task::none()
                }
            }
            FilesMsg::SearchToggleCase => {
                self.files.search.case_sensitive = !self.files.search.case_sensitive;
                if !self.files.search.query.trim().is_empty() {
                    self.run_project_search()
                } else {
                    Task::none()
                }
            }
            FilesMsg::SearchToggleRegex => {
                self.files.search.regex = !self.files.search.regex;
                if !self.files.search.query.trim().is_empty() {
                    self.run_project_search()
                } else {
                    Task::none()
                }
            }
            FilesMsg::SearchGlob(g) => {
                self.files.search.include_glob = g;
                if !self.files.search.query.trim().is_empty() {
                    self.run_project_search()
                } else {
                    Task::none()
                }
            }
            FilesMsg::SearchSubmit => self.run_project_search(),
            FilesMsg::ReplaceQuery(r) => {
                self.files.search.replace = r;
                self.files.search.confirm_replace = false;
                Task::none()
            }
            FilesMsg::ReplaceRequest => {
                if !self.files.search.query.trim().is_empty()
                    && !self.files.search.matches.is_empty()
                    && !self.files.search.replacing
                {
                    self.files.search.confirm_replace = true;
                }
                Task::none()
            }
            FilesMsg::ReplaceCancel => {
                self.files.search.confirm_replace = false;
                Task::none()
            }
            FilesMsg::ReplaceConfirm => self.run_project_replace(),
            FilesMsg::ReplaceDone(res) => {
                self.files.search.replacing = false;
                self.files.search.confirm_replace = false;
                match res {
                    Ok(r) => {
                        self.push_event(
                            &format!(
                                "replaced {} occurrences in {} files",
                                r.replacements, r.files_changed
                            ),
                            None,
                        );
                        let changed: HashSet<&str> =
                            r.changed_paths.iter().map(String::as_str).collect();
                        let mut reload_idxs = Vec::new();
                        let cur_node = self.files.node.clone();
                        for (idx, tab) in self.files.editor.tabs.iter_mut().enumerate() {
                            if tab.key.node == cur_node && changed.contains(tab.key.path.as_str()) {
                                if tab.is_dirty() {
                                    if let TabBody::Text(doc) = &mut tab.body {
                                        doc.conflict = Some(
                                            "File was modified on disk by Replace in Files".into(),
                                        );
                                    }
                                } else {
                                    reload_idxs.push(idx);
                                }
                            }
                        }
                        let mut tasks = Vec::new();
                        for idx in reload_idxs {
                            tasks.push(self.reload_tab(idx));
                        }
                        tasks.push(self.run_project_search());
                        tasks.push(self.fetch_git_status());
                        Task::batch(tasks)
                    }
                    Err(e) => {
                        self.files.search.error = Some(e.clone());
                        self.push_event(&format!("replace failed: {e}"), None);
                        Task::none()
                    }
                }
            }
            FilesMsg::SearchLoaded { gen, res } => {
                if gen != self.files.search.gen {
                    return Task::none();
                }
                self.files.search.loading = false;
                match res {
                    Ok(r) => {
                        self.files.search.matches = r.matches;
                        self.files.search.truncated = r.truncated;
                        self.files.search.error = None;
                    }
                    Err(e) => {
                        self.files.search.matches.clear();
                        self.files.search.truncated = false;
                        self.files.search.error = Some(e);
                    }
                }
                Task::none()
            }
            FilesMsg::ProjectFilesLoaded { node, root, res } => {
                // a slower answer for a root asked about before the current one
                if self.files.project_files_loading != Some((node.clone(), root.clone())) {
                    return Task::none();
                }
                self.files.project_files_loading = None;
                if let Ok(r) = res {
                    self.files.project_files = Some(ProjectFileIndex {
                        node,
                        root,
                        files: r.files,
                        truncated: r.truncated,
                    });
                    if self.palette.open {
                        let items = self.palette_items();
                        self.palette.update_items(&items);
                    }
                }
                Task::none()
            }
            FilesMsg::GitStatusLoaded { node, entries } => {
                if node == self.files.node {
                    self.files.git_status = entries;
                }
                Task::none()
            }
            FilesMsg::Editor(em) => self.handle_editor(em),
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
                        (super::helpers::decode_thumb(&raw), len)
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
}
