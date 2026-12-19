//! Editing a text tab: editor events, clipboard and markdown image paste, LSP.

use super::*;

/// Classifies whether an `iced_code_editor::Message` can mutate document text.
/// Lists every known variant in `iced-code-editor 0.7.1`; unknown future variants (`#[non_exhaustive]`)
/// conservatively return `true` so preview/diagnostics never go silently stale.
pub(in crate::app::files) fn is_content_mutating_code_msg(ev: &CodeMsg) -> bool {
    match ev {
        CodeMsg::CharacterInput(_)
        | CodeMsg::VimKey(_)
        | CodeMsg::Backspace
        | CodeMsg::Delete
        | CodeMsg::Enter
        | CodeMsg::Tab
        | CodeMsg::Backtab
        | CodeMsg::Cut
        | CodeMsg::Paste(_)
        | CodeMsg::DeleteSelection
        | CodeMsg::DeleteWordBack
        | CodeMsg::DeleteWordForward
        | CodeMsg::Undo
        | CodeMsg::Redo
        | CodeMsg::ReplaceNext
        | CodeMsg::ReplaceAll
        | CodeMsg::ImeCommit(_)
        | CodeMsg::MoveLineUp
        | CodeMsg::MoveLineDown
        | CodeMsg::DuplicateLineUp
        | CodeMsg::DuplicateLineDown
        | CodeMsg::ToggleComment
        | CodeMsg::CommandPaletteSelected(_)
        | CodeMsg::SubmitCommandPalette => true,
        CodeMsg::ToggleVimMode
        | CodeMsg::WriteRequested
        | CodeMsg::ArrowKey(..)
        | CodeMsg::MouseClick(_)
        | CodeMsg::MouseDrag(_)
        | CodeMsg::MouseHover(_)
        | CodeMsg::MouseRelease
        | CodeMsg::SelectionAutoScroll(_)
        | CodeMsg::DoubleClick(_)
        | CodeMsg::TripleClick(_)
        | CodeMsg::ContextMenuRequested(_)
        | CodeMsg::CustomContextMenuAction(_)
        | CodeMsg::RevealInFileManager
        | CodeMsg::Copy
        | CodeMsg::SelectAll
        | CodeMsg::Tick
        | CodeMsg::PageUp(_)
        | CodeMsg::PageDown(_)
        | CodeMsg::Home(_)
        | CodeMsg::End(_)
        | CodeMsg::CtrlHome
        | CodeMsg::CtrlEnd
        | CodeMsg::WordLeft(_)
        | CodeMsg::WordRight(_)
        | CodeMsg::GotoPosition(..)
        | CodeMsg::OpenGotoLine
        | CodeMsg::CloseGotoLine
        | CodeMsg::GotoLineChanged(_)
        | CodeMsg::SubmitGotoLine
        | CodeMsg::OpenCommandPalette
        | CodeMsg::CloseCommandPalette
        | CodeMsg::CommandPaletteChanged(_)
        | CodeMsg::CommandPaletteNavigate(_)
        | CodeMsg::CommandPaletteAction(_)
        | CodeMsg::Scrolled(_)
        | CodeMsg::HorizontalScrolled(_)
        | CodeMsg::OpenSearch
        | CodeMsg::OpenSearchReplace
        | CodeMsg::CloseSearch
        | CodeMsg::SearchQueryChanged(_)
        | CodeMsg::ReplaceQueryChanged(_)
        | CodeMsg::ToggleCaseSensitive
        | CodeMsg::ToggleWholeWord
        | CodeMsg::ToggleSearchRegex
        | CodeMsg::ToggleSearchMultiline
        | CodeMsg::ToggleSearchReplace
        | CodeMsg::SearchInputAction(_)
        | CodeMsg::ReplaceInputAction(_)
        | CodeMsg::SelectAllSearchMatches
        | CodeMsg::FindNext
        | CodeMsg::FindPrevious
        | CodeMsg::SearchDialogTab
        | CodeMsg::SearchDialogShiftTab
        | CodeMsg::CanvasFocusGained
        | CodeMsg::CanvasFocusLost
        | CodeMsg::JumpClick(_)
        | CodeMsg::ImeOpened
        | CodeMsg::ImePreedit(..)
        | CodeMsg::ImeClosed
        | CodeMsg::AltClick(_)
        | CodeMsg::ShiftClick(_)
        | CodeMsg::AddCursorAbove
        | CodeMsg::AddCursorBelow
        | CodeMsg::SelectNextOccurrence
        | CodeMsg::ToggleFold(_)
        | CodeMsg::ToggleFoldAtCursor
        | CodeMsg::FoldAll
        | CodeMsg::UnfoldAll
        | CodeMsg::StickyScrollJump(_) => false,
        // `iced_code_editor::Message` is `#[non_exhaustive]`; treat unknown future variants as
        // potentially mutating so preview/diagnostics stay accurate on crate upgrades.
        _ => true,
    }
}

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
            EditorMsg::MdPreviewParsed { key, gen, src, doc } => {
                let Some(idx) = self.files.editor.find_tab(&key) else {
                    return Task::none();
                };
                let applied = if let TabBody::Text(tab_doc) = &mut self.files.editor.tabs[idx].body
                {
                    if tab_doc.md_parse_gen == gen
                        && tab_doc.is_markdown
                        && tab_doc.md_mode != MdMode::Source
                    {
                        tab_doc.md_doc = Some(doc);
                        tab_doc.md_rendered_src = src;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if applied {
                    return self.request_md_images(idx);
                }
                Task::none()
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
                let check_edits = is_content_mutating_code_msg(&ev);
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                let mut tasks = Vec::new();
                if let Some(tab) = self.files.editor.tabs.get_mut(idx) {
                    let tab_key = &tab.key;
                    if let TabBody::Text(doc) = &mut tab.body {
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
                            let content = doc.editor.content();
                            doc.refresh_diagnostics_from(&tab_key.path, &content);
                            if doc.is_markdown && doc.md_mode != MdMode::Source {
                                tasks.push(doc.schedule_markdown_preview(tab_key.clone(), content));
                            }
                        }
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
                if self.prefs.editor.lsp_enabled {
                    tasks.push(self.pump_lsp_events());
                }
                Task::batch(tasks)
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
