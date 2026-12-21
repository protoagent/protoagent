//! Loading files into tabs: text, images and binaries, paged views of large files
//! with their search, and the external-change check.

use super::*;

impl App {
    /// `EditorMsg` variants of this module, routed here by `handle_editor`.
    pub(in crate::app::files) fn handle_editor_load(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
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
                let (key, res) = match res {
                    Ok(LoadedFile::Remapped { path, file }) => {
                        let new_key = FileTabKey {
                            node: key.node.clone(),
                            path: path.clone(),
                        };
                        if let Some(existing) = self.files.editor.find_tab(&new_key) {
                            if existing != idx {
                                let was_active = self.files.editor.active == Some(idx);
                                let was_preview = self.files.editor.tabs[idx].preview;
                                let jump = self.files.editor.tabs[idx].pending_jump.take();
                                self.files.editor.remove_tab(idx);
                                let Some(target) = self.files.editor.find_tab(&new_key) else {
                                    return Task::none();
                                };
                                if !was_preview {
                                    self.files.editor.tabs[target].preview = false;
                                }
                                if !was_active {
                                    if let Some(pos) = jump {
                                        self.files.editor.tabs[target].pending_jump = Some(pos);
                                    }
                                    return Task::none();
                                }
                                self.files.editor.blur_active();
                                self.files.editor.active = Some(target);
                                let mut jump_task = Task::none();
                                if let Some((line, col)) = jump {
                                    if let TabBody::Text(doc) =
                                        &mut self.files.editor.tabs[target].body
                                    {
                                        if doc.is_markdown && doc.md_mode == MdMode::Preview {
                                            doc.md_mode = MdMode::Split;
                                        }
                                        doc.focus_editor();
                                        jump_task = doc
                                            .editor
                                            .update(&CodeMsg::GotoPosition(line, col))
                                            .map(|m| {
                                                Msg::Files(FilesMsg::Editor(EditorMsg::Event(m)))
                                            });
                                    } else {
                                        self.files.editor.tabs[target].pending_jump =
                                            Some((line, col));
                                    }
                                } else if let TabBody::Text(doc) =
                                    &mut self.files.editor.tabs[target].body
                                {
                                    if edit && doc.is_markdown && doc.md_mode == MdMode::Preview {
                                        doc.md_mode = MdMode::Split;
                                    }
                                    if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                                        doc.focus_editor();
                                    }
                                }
                                return Task::batch([self.check_active_tab_external(), jump_task]);
                            }
                        }
                        self.files.editor.tabs[idx].key = new_key.clone();
                        self.files.editor.tabs[idx].name = std::path::Path::new(&path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or(path);
                        (new_key, Ok(*file))
                    }
                    other => (key, other),
                };
                match res {
                    Ok(LoadedFile::Text {
                        text,
                        mtime_ms,
                        size,
                        can_write,
                    }) => {
                        let forced_md = self.files.editor.tabs[idx].restored_md_mode.take();
                        let forced_wrap = self.files.editor.tabs[idx].restored_wrap.take();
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
                        if let Some(w) = forced_wrap {
                            doc.editor.set_wrap_enabled(w);
                        }
                        doc.editor
                            .set_reveal_in_file_manager_enabled(key.node.is_local());
                        if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                            doc.focus_editor();
                        }
                        self.files.editor.tabs[idx].body = TabBody::Text(Box::new(doc));
                        self.attach_lsp_for_tab(idx);
                        let mut tasks = vec![self.request_md_images(idx), self.fetch_git_diff(key)];
                        if let Some((line, col)) = self.files.editor.tabs[idx].pending_jump.take() {
                            if let TabBody::Text(doc) = &mut self.files.editor.tabs[idx].body {
                                if doc.is_markdown && doc.md_mode == MdMode::Preview {
                                    doc.md_mode = MdMode::Split;
                                }
                                doc.focus_editor();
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
                    Ok(LoadedFile::Svg { bytes, size }) => {
                        self.files.editor.tabs[idx].body = TabBody::Svg {
                            handle: iced::widget::svg::Handle::from_memory(bytes),
                            size,
                        };
                    }
                    Ok(LoadedFile::Unsupported { reason, size }) => {
                        self.files.editor.tabs[idx].body = TabBody::Unsupported { reason, size };
                    }
                    Ok(LoadedFile::Directory(dir_path)) => {
                        self.files.editor.remove_tab(idx);
                        self.files.editor.sidebar_open = true;
                        self.files.search.open = false;
                        return self.handle_files(FilesMsg::Navigate(dir_path));
                    }
                    Ok(LoadedFile::Remapped { .. }) => {
                        unreachable!("Remapped is unwrapped before body dispatch")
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
            EditorMsg::EditSvgSource => {
                let Some(idx) = self.files.editor.active else {
                    return Task::none();
                };
                if !matches!(self.files.editor.tabs[idx].body, TabBody::Svg { .. }) {
                    return Task::none();
                }
                let key = self.files.editor.tabs[idx].key.clone();
                let gen = self.files.editor.alloc_gen();
                self.files.editor.tabs[idx].gen = gen;
                self.files.editor.tabs[idx].body = TabBody::Loading;
                self.fetch_file_for_tab(key, gen, true)
            }
            _ => unreachable!("handle_editor routes only this module's variants"),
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

    pub(in crate::app::files) fn reload_tab(&mut self, idx: usize) -> Task<Msg> {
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

    pub(in crate::app::files) fn worktree_fallbacks_for(
        &self,
        node: &NodeId,
        path: &str,
    ) -> Vec<protoagent_core::project::WorktreeFallback> {
        let mut projects: std::collections::BTreeMap<&str, Vec<&str>> =
            std::collections::BTreeMap::new();
        for (pk, state) in &self.states {
            if pk.node != *node {
                continue;
            }
            let entry = projects.entry(pk.path.as_str()).or_default();
            for a in &state.assignments {
                if !a.worktree.is_empty() {
                    entry.push(a.worktree.as_str());
                }
            }
        }
        if let Some(nv) = self.nodes.get(node) {
            for p in &nv.home.cards {
                projects.entry(p.path.as_str()).or_default();
            }
        }
        let mut ordered: Vec<(&str, Vec<&str>)> = projects.into_iter().collect();
        ordered.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

        let mut out: Vec<protoagent_core::project::WorktreeFallback> = Vec::new();
        let mut push_unique = |cand: Option<protoagent_core::project::WorktreeFallback>| {
            if let Some(fb) = cand {
                if !out.iter().any(|existing| existing.path == fb.path) {
                    out.push(fb);
                }
            }
        };
        for (proj_path, mut worktrees) in ordered {
            push_unique(protoagent_core::project::worktree_fallback_path(
                path, proj_path, None,
            ));
            worktrees.sort_unstable();
            worktrees.dedup();
            for wt in worktrees {
                push_unique(protoagent_core::project::worktree_fallback_path(
                    path,
                    proj_path,
                    Some(wt),
                ));
            }
        }
        out
    }

    pub(in crate::app::files) fn fetch_file_for_tab(
        &self,
        key: FileTabKey,
        gen: LoadGen,
        edit: bool,
    ) -> Task<Msg> {
        let d = Daemon::for_node(&key.node);
        let mut req_path = key.path.clone();
        let fallbacks = self.worktree_fallbacks_for(&key.node, &req_path);

        perform(
            move || {
                let mut remapped: Option<String> = None;
                let (meta, can_write) = match d.with_conn(|c| {
                    let can_write = c.supports_write_file();
                    match c.stat_file(&req_path) {
                        Ok(m) => Ok((Some(m), can_write)),
                        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                            Ok((None, can_write))
                        }
                        Err(orig_err) => {
                            if should_try_worktree_fallback(&orig_err) {
                                for fb in &fallbacks {
                                    if worktree_root_exists_or_unreadable(c, &fb.worktree_root) {
                                        continue;
                                    }
                                    if let Ok(m) = c.stat_file(&fb.path) {
                                        remapped = Some(fb.path.clone());
                                        return Ok((Some(m), can_write));
                                    }
                                }
                            }
                            Err(orig_err)
                        }
                    }
                }) {
                    Ok(pair) => pair,
                    Err(e) => return Err(FilesError::Daemon(e.to_string())),
                };
                if let Some(ref fb) = remapped {
                    req_path = fb.clone();
                }
                let ext = std::path::Path::new(&req_path)
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                let image_candidate = is_image_ext(&ext);
                let svg_candidate = !edit && ext == "svg";
                let wrap = |file: LoadedFile| -> LoadedFile {
                    match remapped.as_ref() {
                        Some(path) => LoadedFile::Remapped {
                            path: path.clone(),
                            file: Box::new(file),
                        },
                        None => file,
                    }
                };
                if let Some(m) = meta.as_ref() {
                    if m.is_dir_like() {
                        return Ok(wrap(LoadedFile::Directory(req_path)));
                    }
                    if image_candidate && m.size > MAX_IMAGE_VIEW_BYTES {
                        return Ok(wrap(LoadedFile::Unsupported {
                            reason: format!(
                                "Image is too large for the built-in viewer ({})",
                                protoagent_protocol::format_size(m.size)
                            ),
                            size: m.size,
                        }));
                    }
                    // Large text files (> 2 MiB): open in read-only paged mode (64 KiB pages)
                    if !image_candidate && m.size > MAX_EDIT_FILE_BYTES {
                        return open_large_or_binary(&d, &req_path, m.size).map(wrap);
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
                            return open_large_or_binary(&d, &req_path, size).map(wrap);
                        }
                        return Ok(wrap(LoadedFile::Unsupported {
                            reason: format!(
                                "File exceeds built-in viewer limit ({})",
                                protoagent_protocol::format_size(max_bytes)
                            ),
                            size,
                        }));
                    }
                    Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                        return Err(FilesError::UnsupportedDaemon);
                    }
                    Err(e) => return Err(FilesError::Daemon(e.to_string())),
                };

                let size = meta.as_ref().map_or(bytes.len() as u64, |m| m.size);
                if image_candidate {
                    return Ok(wrap(LoadedFile::Image { bytes, size }));
                }
                if svg_candidate {
                    return Ok(wrap(LoadedFile::Svg { bytes, size }));
                }
                if looks_binary(&bytes) {
                    return Ok(wrap(LoadedFile::Unsupported {
                        reason: "Binary file — cannot edit as text".into(),
                        size,
                    }));
                }
                match String::from_utf8(bytes) {
                    Ok(text) => Ok(wrap(LoadedFile::Text {
                        text,
                        mtime_ms: meta.map(|m| m.mtime_ms),
                        size,
                        can_write,
                    })),
                    Err(_) => Ok(wrap(LoadedFile::Unsupported {
                        reason: "Non-UTF-8 file — cannot edit safely as UTF-8 text".into(),
                        size,
                    })),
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
}

/// Probes the first 64 KiB page of a large file: opens in read-only paged mode for UTF-8 text,
/// or falls back to `Unsupported` for binary files.
pub(in crate::app::files) fn open_large_or_binary(
    d: &Daemon,
    path: &str,
    size: u64,
) -> Result<LoadedFile, FilesError> {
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

pub(in crate::app::files) fn read_large_page(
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

/// Reads a file from `d` chunk by chunk, returning `Ok(None)` if it exceeds `max_bytes`.
pub(in crate::app::files) fn read_capped(
    d: &Daemon,
    path: &str,
    max_bytes: u64,
) -> anyhow::Result<Option<Vec<u8>>> {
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

pub(in crate::app::files) fn decode_full_image(raw: &[u8]) -> Option<(ImageHandle, u32, u32)> {
    let img = image::load_from_memory(raw).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((ImageHandle::from_rgba(w, h, rgba.into_raw()), w, h))
}

/// Returns `true` when a `stat_file` failure looks like a missing path rather than a
/// permission error or transport failure. Matches `"stat "` so both older daemons (which drop
/// the OS cause) and newer daemons (which send the full chain) are handled.
pub(crate) fn should_try_worktree_fallback(err: &anyhow::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("stat ") && !msg.contains("permission denied")
}

/// Returns `true` when `root` still exists, is unreadable (`permission denied`), or cannot be
/// checked due to a transport error — preventing false remaps onto `main`.
fn worktree_root_exists_or_unreadable(
    c: &mut protoagent_protocol::client::Connection,
    root: &str,
) -> bool {
    match c.stat_file(root) {
        Ok(_) => true,
        Err(e) => {
            let msg = e.to_string().to_ascii_lowercase();
            msg.contains("permission denied") || !msg.contains("stat ")
        }
    }
}
