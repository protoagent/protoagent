//! Opening and reading a PR tab: the overview, the file tree and diffs (text and image),
//! checks and job logs, the tab's view state.

use super::*;

impl App {
    pub(in crate::app) fn handle_pr_browse(&mut self, msg: PrViewerMsg) -> Task<Msg> {
        match msg {
            PrViewerMsg::Open {
                node,
                url,
                session,
                workdir,
            } => {
                let Some(key) = PrKey::from_url(node.clone(), &url) else {
                    return Task::done(Msg::Window(WindowMsg::OpenUrl(url)));
                };
                let workdir = if workdir.is_empty() {
                    self.pr_workdir_for(&node, session.as_ref())
                } else {
                    workdir
                };
                self.set_overlay(Overlay::Closed);
                let tab_key = SessionKey::pr(&key);
                self.ws.open(&ProjectKey::local(""), &tab_key, None);
                self.screen = Screen::Terminal;

                let needs_fetch = match self.pr_viewer.open.get_mut(&key) {
                    Some(st) => {
                        if st.session.is_none() {
                            st.session = session;
                        }
                        if st.workdir.is_empty() {
                            st.workdir = workdir;
                        }
                        st.overview.is_none() && !st.loading
                    }
                    None => {
                        self.pr_viewer.open.insert(
                            key.clone(),
                            PrTabState::new(key.clone(), url.clone(), session, workdir),
                        );
                        true
                    }
                };
                if needs_fetch {
                    return self.fetch_pr_overview(key);
                }
            }
            PrViewerMsg::Refresh(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.loading = true;
                    st.error = None;
                    st.clear_diffs();
                    st.clear_job_logs();
                }
                return self.fetch_pr_overview(key);
            }
            PrViewerMsg::OverviewLoaded(key, res) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                st.loading = false;
                match *res {
                    Ok(ov) => {
                        st.error = None;
                        st.body_doc = (!ov.body.trim().is_empty()).then(|| MdDoc::parse(&ov.body));
                        st.comment_docs.clear();
                        for c in &ov.comments {
                            if !c.body.trim().is_empty() {
                                st.comment_docs.insert(c.id.clone(), MdDoc::parse(&c.body));
                            }
                        }
                        for rv in &ov.reviews {
                            if !rv.body.trim().is_empty() {
                                st.comment_docs
                                    .insert(rv.id.clone(), MdDoc::parse(&rv.body));
                            }
                        }
                        for th in &ov.threads {
                            for c in &th.comments {
                                if !c.body.trim().is_empty() {
                                    st.comment_docs.insert(c.id.clone(), MdDoc::parse(&c.body));
                                }
                            }
                        }
                        let first_file = ov
                            .files
                            .iter()
                            .find(|f| !is_generated_or_lockfile(&f.path))
                            .or_else(|| ov.files.first())
                            .map(|f| f.path.clone());
                        if st.selected_file.is_none() {
                            st.selected_file = first_file;
                        }
                        st.overview = Some(ov);
                        let auto_file = (st.tab == PrViewerTab::Files)
                            .then(|| st.selected_file.clone())
                            .flatten();
                        let avatar_task = self.avatar_poll();
                        if let Some(path) = auto_file {
                            return Task::batch([
                                avatar_task,
                                self.maybe_fetch_pr_file_diff(key, path, false),
                            ]);
                        }
                        return avatar_task;
                    }
                    Err(e) => {
                        st.error = Some(e);
                    }
                }
            }
            PrViewerMsg::SetTab(key, tab) => {
                let mut auto_file = None;
                let mut auto_check = None;
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.tab = tab;
                    if tab == PrViewerTab::Files {
                        auto_file = st.selected_file.clone();
                    } else if tab == PrViewerTab::Checks && st.selected_check.is_none() {
                        if let Some(ov) = &st.overview {
                            let idx = ov
                                .checks
                                .iter()
                                .position(|c| {
                                    matches!(
                                        c.conclusion.as_str(),
                                        "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE"
                                    )
                                })
                                .or_else(|| (!ov.checks.is_empty()).then_some(0));
                            st.selected_check = idx;
                            auto_check = idx;
                        }
                    }
                }
                if let Some(path) = auto_file {
                    return self.maybe_fetch_pr_file_diff(key, path, false);
                }
                if let Some(idx) = auto_check {
                    return self.maybe_fetch_check_log(key, idx);
                }
            }
            PrViewerMsg::FilterFiles(key, q) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.file_filter = q;
                }
            }
            PrViewerMsg::ToggleDir(key, dir) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    if !st.collapsed_dirs.remove(&dir) {
                        st.collapsed_dirs.insert(dir);
                    }
                }
            }
            PrViewerMsg::SelectFile(key, path) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.selected_file = Some(path.clone());
                    st.diff_scroll_y = 0.0;
                    st.inline_target = None;
                }
                return self.maybe_fetch_pr_file_diff(key, path, false);
            }
            PrViewerMsg::StepSelection(key, delta) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(ov) = &st.overview else {
                    return Task::none();
                };
                match st.tab {
                    PrViewerTab::Files if !ov.files.is_empty() => {
                        let cur = st
                            .selected_file
                            .as_deref()
                            .and_then(|p| ov.files.iter().position(|f| f.path == p))
                            .unwrap_or(0);
                        let next =
                            (cur as i32 + delta).clamp(0, ov.files.len() as i32 - 1) as usize;
                        let path = ov.files[next].path.clone();
                        return self.handle_pr_viewer(PrViewerMsg::SelectFile(key, path));
                    }
                    PrViewerTab::Checks if !ov.checks.is_empty() => {
                        let cur = st.selected_check.unwrap_or(0);
                        let next =
                            (cur as i32 + delta).clamp(0, ov.checks.len() as i32 - 1) as usize;
                        return self.handle_pr_viewer(PrViewerMsg::SelectCheck(key, next));
                    }
                    _ => {}
                }
            }
            PrViewerMsg::ForceLoadFile(key, path) => {
                return self.maybe_fetch_pr_file_diff(key, path, true);
            }
            PrViewerMsg::FileDiffLoaded(key, path, res) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let load = match res {
                    Ok(d) => {
                        let lines = parse_unified_diff(&d.unified);
                        let lang = syntax_for_path(&path);
                        let diff = PrecomputedDiff::new(lines, lang);
                        FileDiffLoad::Loaded {
                            diff,
                            source: d.source,
                            truncated: d.truncated,
                        }
                    }
                    Err(e) => FileDiffLoad::Error(e),
                };
                st.insert_diff(path, load);
            }
            PrViewerMsg::ImageDiffLoaded(key, path, res) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let decode = |b64: Option<String>| -> Option<ImageHandle> {
                    let raw = base64::engine::general_purpose::STANDARD
                        .decode(b64?)
                        .ok()?;
                    Some(ImageHandle::from_bytes(raw))
                };
                let load = match res {
                    Ok(img) => FileDiffLoad::ImageLoaded {
                        base: decode(img.base_b64),
                        head: decode(img.head_b64),
                    },
                    Err(e) => FileDiffLoad::Error(e),
                };
                st.insert_diff(path, load);
            }
            PrViewerMsg::SetDiffMode(key, mode) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.diff_mode = mode;
                    st.diff_scroll_y = 0.0;
                }
            }
            PrViewerMsg::SetImageMode(key, mode) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.image_mode = mode;
                }
            }
            PrViewerMsg::ToggleIgnoreWs(key) => {
                let mut reload = None;
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.ignore_ws = !st.ignore_ws;
                    st.clear_diffs();
                    st.diff_scroll_y = 0.0;
                    reload = st.selected_file.clone();
                }
                if let Some(path) = reload {
                    return self.maybe_fetch_pr_file_diff(key, path, true);
                }
            }
            PrViewerMsg::ToggleFullContext(key) => {
                let mut reload = None;
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.full_context = !st.full_context;
                    st.clear_diffs();
                    st.diff_scroll_y = 0.0;
                    reload = st.selected_file.clone();
                }
                if let Some(path) = reload {
                    return self.maybe_fetch_pr_file_diff(key, path, true);
                }
            }
            PrViewerMsg::SetCommitScope(key, commit_idx) => {
                let mut reload = None;
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.commit_scope = commit_idx.and_then(|i| {
                        let ov = st.overview.as_ref()?;
                        let c = ov.commits.get(i)?;
                        let prev = if i == 0 {
                            ov.base_oid.clone()
                        } else {
                            ov.commits[i - 1].oid.clone()
                        };
                        Some((prev, c.oid.clone(), c.short_oid.clone()))
                    });
                    st.clear_diffs();
                    st.diff_scroll_y = 0.0;
                    if commit_idx.is_some() {
                        st.tab = PrViewerTab::Files;
                    }
                    reload = st.selected_file.clone();
                }
                if let Some(path) = reload {
                    return self.maybe_fetch_pr_file_diff(key, path, false);
                }
            }
            PrViewerMsg::DiffScrolled(key, offset_y, viewport_h) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.diff_scroll_y = offset_y;
                    st.diff_viewport_h = viewport_h;
                }
            }
            PrViewerMsg::ToggleSidebar(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.sidebar_open = !st.sidebar_open;
                }
            }
            PrViewerMsg::ToggleOverviewSidebar(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.overview_sidebar_open = !st.overview_sidebar_open;
                }
            }
            PrViewerMsg::OpenFileInEditor(key, rel_path) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                if st.workdir.is_empty() {
                    self.push_event("no local checkout path for this PR", None);
                    return Task::none();
                }
                let full = format!("{}/{}", st.workdir.trim_end_matches('/'), rel_path);
                let node = key.node.clone();
                return Task::done(Msg::Files(FilesMsg::Editor(
                    crate::app::EditorMsg::OpenOn {
                        node,
                        path: full,
                        line: None,
                    },
                )));
            }
            PrViewerMsg::SelectCheck(key, idx) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.selected_check = Some(idx);
                }
                return self.maybe_fetch_check_log(key, idx);
            }
            PrViewerMsg::JobLogLoaded(key, job_id, res) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    let load = match res {
                        Ok(log) => JobLogLoad::Loaded(log.tail),
                        Err(e) => JobLogLoad::Error(e),
                    };
                    st.insert_job_log(job_id, load);
                }
            }
            PrViewerMsg::PopOut(key) => {
                let tab_key = SessionKey::pr(&key);
                if let Some((at, _)) = self.ws.locate(&tab_key) {
                    return self.move_to_new_window(at);
                }
            }
            _ => unreachable!("routed by handle_pr_viewer"),
        }
        Task::none()
    }
}
