//! Editing a text tab: editor events, clipboard, LSP, saving, reload and the conflict
//! and Git diff overlays.

use super::*;

impl App {
    /// `EditorMsg` variants of this module, routed here by `handle_editor`.
    pub(in crate::app::files) fn handle_editor_edit(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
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
            EditorMsg::PasteMdImage => {
                let Some(tab) = self.files.editor.active_tab() else {
                    return Task::none();
                };
                if !tab.text_doc().is_some_and(|d| d.is_markdown) {
                    return self.handle_editor(EditorMsg::PasteClipboard);
                }
                let img = arboard::Clipboard::new()
                    .and_then(|mut cb| cb.get_image())
                    .ok();
                let Some(img) = img else {
                    return self.handle_editor(EditorMsg::PasteClipboard);
                };
                let key = tab.key.clone();
                let Some(parent) = std::path::Path::new(&key.path)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                else {
                    return Task::none();
                };
                let width = img.width as u32;
                let height = img.height as u32;
                let rgba = img.bytes.into_owned();
                let d = Daemon::for_node(&key.node);
                perform(
                    move || {
                        let png_bytes = encode_rgba_png(width, height, &rgba)?;
                        let ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|t| t.as_millis())
                            .unwrap_or(0);
                        let name = format!("paste-{ms}.png");
                        let assets_dir = format!("{}/assets", parent.trim_end_matches('/'));
                        let abs_path = format!("{assets_dir}/{name}");
                        let _ = d.with_conn(|c| c.create_dir(&assets_dir));
                        d.with_conn(|c| c.write_file(&abs_path, &png_bytes, None))
                            .map_err(|e| e.to_string())?;
                        Ok(format!("./assets/{name}"))
                    },
                    move |res| Msg::Files(FilesMsg::Editor(EditorMsg::MdImagePasted { key, res })),
                )
            }
            EditorMsg::MdImagePasted { key, res } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                match res {
                    Ok(rel) => {
                        let snippet = format!("![image]({rel})");
                        let mut tasks = Vec::new();
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            tasks.push(
                                doc.editor
                                    .update(&CodeMsg::Paste(snippet))
                                    .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m)))),
                            );
                            doc.sync_markdown_preview();
                        }
                        tasks.push(self.request_md_images(idx));
                        self.push_event(&format!("pasted image {rel}"), None);
                        Task::batch(tasks)
                    }
                    Err(e) => {
                        self.push_event(&format!("image paste failed: {e}"), None);
                        Task::none()
                    }
                }
            }
            EditorMsg::ToggleProblems => {
                self.files.editor.problems_open = !self.files.editor.problems_open;
                Task::none()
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
                    } else if let CodeMsg::MouseClick(pt) = ev {
                        if self.keys.cmd_held && doc.lsp_server.is_some() {
                            doc.editor.lsp_request_definition_at(pt);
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
                        tasks.push(self.fetch_git_status());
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
                            let lines = unified_diff_lines(&disk_text, &buf, 3);
                            doc.diff_view = Some(DiffOverlay {
                                title: format!("Diff: disk (-) vs unsaved buffer (+) · {name}"),
                                lang: doc.syntax,
                                lines,
                                mode: DiffViewMode::Unified,
                                is_conflict: true,
                                confirm_revert: false,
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
                                lang: doc.syntax,
                                lines: parse_unified_diff(&git.unified),
                                mode: DiffViewMode::Unified,
                                is_conflict: false,
                                confirm_revert: false,
                            });
                        }
                    }
                }
                Task::none()
            }
            EditorMsg::SetDiffMode(mode) => {
                if let Some(overlay) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                    .and_then(|d| d.diff_view.as_mut())
                {
                    overlay.mode = mode;
                }
                Task::none()
            }
            EditorMsg::RequestRevert => {
                if let Some(overlay) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                    .and_then(|d| d.diff_view.as_mut())
                    .filter(|o| !o.is_conflict)
                {
                    overlay.confirm_revert = true;
                }
                Task::none()
            }
            EditorMsg::CancelRevert => {
                if let Some(overlay) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                    .and_then(|d| d.diff_view.as_mut())
                {
                    overlay.confirm_revert = false;
                }
                Task::none()
            }
            EditorMsg::ConfirmRevert => {
                let Some(tab) = self.files.editor.active_tab() else {
                    return Task::none();
                };
                let key = tab.key.clone();
                let path = key.path.clone();
                let d = Daemon::for_node(&key.node);
                perform(
                    move || {
                        d.with_conn(|c| c.git_revert_file(&path))
                            .map_err(|e| e.to_string())
                    },
                    move |res| Msg::Files(FilesMsg::Editor(EditorMsg::Reverted { key, res })),
                )
            }
            EditorMsg::Reverted { key, res } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                let name = self.files.editor.tabs[idx].name.clone();
                match res {
                    Ok(()) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            doc.diff_view = None;
                        }
                        self.push_event(&format!("reverted {name} to HEAD"), None);
                        Task::batch([self.reload_tab(idx), self.fetch_git_status()])
                    }
                    Err(e) => {
                        if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                            if let Some(ov) = &mut doc.diff_view {
                                ov.confirm_revert = false;
                            }
                        }
                        self.push_event(&format!("revert failed: {e}"), None);
                        Task::none()
                    }
                }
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
            _ => unreachable!("handle_editor routes only this module's variants"),
        }
    }

    /// Fetches working-tree git diff markers (`HEAD` vs working file) in the background.
    pub(in crate::app::files) fn fetch_git_diff(&self, key: FileTabKey) -> Task<Msg> {
        let d = Daemon::for_node(&key.node);
        let req_path = key.path.clone();
        perform(
            move || d.with_conn(|c| c.git_file_diff(&req_path)).ok(),
            move |diff| Msg::Files(FilesMsg::Editor(EditorMsg::GitDiffLoaded { key, diff })),
        )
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
    pub(in crate::app::files) fn attach_lsp_for_tab(&mut self, idx: usize) {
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
                            path,
                        };
                        if let Some(idx) = self.files.editor.find_tab(&key) {
                            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                                doc.set_lsp_diagnostics(diagnostics);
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
                LspEvent::Progress {
                    token,
                    server_key,
                    title,
                    message,
                    percentage,
                    done,
                } => {
                    self.files
                        .editor
                        .lsp
                        .update_progress(server_key, token, title, message, percentage, done);
                }
                LspEvent::Log { .. } => {}
            }
        }
        Task::batch(tasks)
    }

    pub(in crate::app::files) fn save_active_tab(
        &mut self,
        force: bool,
        close_after: bool,
    ) -> Task<Msg> {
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
}

pub(in crate::app::files) fn apply_prefs_to_editor(
    editor: &mut CodeEditor,
    prefs: &crate::persist::EditorPrefs,
) {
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

/// A cheap fingerprint of a buffer's text, to tell whether it changed since a save began.
pub(in crate::app::files) fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Encodes raw RGBA8 pixels from the system clipboard into PNG bytes.
fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("clipboard image is empty".into());
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected {
        return Err("clipboard image buffer truncated".into());
    }
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("png header: {e}"))?;
        writer
            .write_image_data(&rgba[..expected])
            .map_err(|e| format!("png write: {e}"))?;
    }
    Ok(buf)
}
