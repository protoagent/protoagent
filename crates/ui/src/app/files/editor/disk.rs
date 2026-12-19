//! A text tab and its file on disk: save, reload, external changes, the conflict and Git
//! diff overlays, revert.

use super::*;

impl App {
    /// `EditorMsg` variants of this module, routed here by `handle_editor`.
    pub(in crate::app::files) fn handle_editor_disk(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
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
                            doc.diff_view = Some(DiffOverlay::new(
                                format!("Diff: disk (-) vs unsaved buffer (+) · {name}"),
                                doc.syntax,
                                lines,
                                DiffViewMode::Unified,
                                true,
                            ));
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
                            doc.diff_view = Some(DiffOverlay::new(
                                format!("Git diff vs HEAD · {name}"),
                                doc.syntax,
                                parse_unified_diff(&git.unified),
                                DiffViewMode::Unified,
                                false,
                            ));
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
                    overlay.scroll_y = 0.0;
                    return iced::widget::operation::snap_to(
                        overlay.scroll_id.clone(),
                        iced::widget::scrollable::RelativeOffset::START,
                    );
                }
                Task::none()
            }
            EditorMsg::DiffScrolled {
                offset_y,
                viewport_h,
            } => {
                if let Some(overlay) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                    .and_then(|d| d.diff_view.as_mut())
                {
                    overlay.scroll_y = offset_y.max(0.0);
                    if viewport_h > 1.0 {
                        overlay.viewport_h = viewport_h;
                    }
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
}
