//! How a text tab shows: Markdown modes, outline, links, task checkboxes and images,
//! wrap, Vim, find and formatting.

use super::*;

impl App {
    /// `EditorMsg` variants of this module, routed here by `handle_editor`.
    pub(in crate::app::files) fn handle_editor_view(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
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
                        doc.focus_editor();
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
                    doc.focus_editor();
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
                    if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                        doc.focus_editor();
                    }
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
                    if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                        doc.focus_editor();
                    }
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
                    doc.focus_editor();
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
                let ok = crate::app::window::set_clipboard(code);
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
                    let img = bytes.and_then(|b| decode_md_image(&url, b));
                    doc.md_images.insert(url, img);
                }
                Task::none()
            }
            _ => unreachable!("handle_editor routes only this module's variants"),
        }
    }

    /// Queues daemon `ReadFile` loads for relative local/remote images referenced by a Markdown doc.
    pub(in crate::app::files) fn request_md_images(&mut self, idx: usize) -> Task<Msg> {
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

/// Decodes an image referenced by a Markdown document, supporting both vector `.svg` files
/// and standard raster formats.
fn decode_md_image(url: &str, bytes: Vec<u8>) -> Option<MdImage> {
    let path_only = url.split(['?', '#']).next().unwrap_or(url);
    let is_svg_ext = path_only
        .rsplit('.')
        .next()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if is_svg_ext || looks_like_svg(&bytes) {
        return Some(MdImage::Svg(iced::widget::svg::Handle::from_memory(bytes)));
    }
    decode_full_image(&bytes).map(|(h, _, _)| MdImage::Raster(h))
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)]).unwrap_or("");
    let trimmed = head.trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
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
