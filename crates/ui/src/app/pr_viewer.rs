//! Built-in PR Viewer workspace tab state and handlers: opens PRs right in the workspace
//! (`Workspace` / `pane_grid`, movable to any split or OS window), loads full GraphQL overview,
//! per-file diffs (local git fast-path → REST fallback) into [`PrecomputedDiff`], CI job logs,
//! interactive review mutations (`PrAction`), and direct Agent Bridge actions.

use crate::Daemon;
use crate::*;
use protoagent_core::github::{CiLog, PrAction, PrFileDiff, PrOverview, PrThread};
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::components::{MdDoc, PrecomputedDiff};
use protoagent_ui_lib::diff_model::{is_generated_or_lockfile, parse_unified_diff, DiffViewMode};
use protoagent_ui_lib::files_model::syntax_for_path;
use protoagent_ui_lib::termw::input::paste_bytes;
use std::collections::HashMap;

const JOB_LOG_LINES: u32 = 300;
const SEND_LOG_LINES: u32 = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrViewerTab {
    #[default]
    Overview,
    Files,
    Checks,
    Commits,
}

impl PrViewerTab {
    pub const ALL: [Self; 4] = [Self::Overview, Self::Files, Self::Checks, Self::Commits];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Files => "Files",
            Self::Checks => "Checks",
            Self::Commits => "Commits",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum FileDiffLoad {
    #[default]
    Idle,
    Loading,
    Loaded {
        diff: PrecomputedDiff,
        source: String,
        truncated: bool,
    },
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub enum JobLogLoad {
    #[default]
    Idle,
    Loading,
    Loaded(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub struct PrTabState {
    pub key: PrKey,
    pub url: String,
    /// Optional linked agent session (when opened from a session, inspector, or PR screen).
    pub session: Option<SessionKey>,
    /// Optional project/worktree path on `key.node` for local git fast-path and "Edit in Files".
    pub workdir: String,
    pub tab: PrViewerTab,
    pub loading: bool,
    pub error: Option<String>,
    pub overview: Option<PrOverview>,
    /// Pre-parsed Markdown of `overview.body` (parsed once on load, never in `view()`).
    pub body_doc: Option<MdDoc>,
    /// Pre-parsed Markdown of comments and review thread replies, keyed by comment id.
    pub comment_docs: HashMap<String, MdDoc>,
    pub file_filter: String,
    pub selected_file: Option<String>,
    pub diff_mode: DiffViewMode,
    pub diffs: HashMap<String, FileDiffLoad>,
    pub diff_scroll_y: f32,
    pub diff_viewport_h: f32,
    pub sidebar_open: bool,
    pub selected_check: Option<usize>,
    pub job_logs: HashMap<u64, JobLogLoad>,
    /// Interactive review & composer drafts.
    pub comment_draft: String,
    pub review_open: bool,
    pub review_draft: String,
    pub thread_drafts: HashMap<String, String>,
    pub inline_open: bool,
    pub inline_line: String,
    pub inline_draft: String,
    pub busy_action: bool,
}

impl PrTabState {
    fn new(key: PrKey, url: String, session: Option<SessionKey>, workdir: String) -> Self {
        Self {
            key,
            url,
            session,
            workdir,
            tab: PrViewerTab::Overview,
            loading: true,
            error: None,
            overview: None,
            body_doc: None,
            comment_docs: HashMap::new(),
            file_filter: String::new(),
            selected_file: None,
            diff_mode: DiffViewMode::Unified,
            diffs: HashMap::new(),
            diff_scroll_y: 0.0,
            diff_viewport_h: 800.0,
            sidebar_open: true,
            selected_check: None,
            job_logs: HashMap::new(),
            comment_draft: String::new(),
            review_open: false,
            review_draft: String::new(),
            thread_drafts: HashMap::new(),
            inline_open: false,
            inline_line: String::new(),
            inline_draft: String::new(),
            busy_action: false,
        }
    }

    pub fn tab_title(&self) -> String {
        match &self.overview {
            Some(ov) if !ov.title.is_empty() => format!("PR #{} · {}", ov.number, ov.title),
            _ => self.key.short_label(),
        }
    }
}

#[derive(Debug, Default)]
pub struct PrViewerUi {
    pub open: HashMap<PrKey, PrTabState>,
}

#[derive(Debug, Clone)]
pub enum PrViewerMsg {
    /// Open a PR right here in the workspace (focuses existing tab if already open).
    Open {
        node: NodeId,
        url: String,
        session: Option<SessionKey>,
        workdir: String,
    },
    Refresh(PrKey),
    OverviewLoaded(PrKey, Box<Result<PrOverview, String>>),
    SetTab(PrKey, PrViewerTab),
    FilterFiles(PrKey, String),
    SelectFile(PrKey, String),
    ForceLoadFile(PrKey, String),
    FileDiffLoaded(PrKey, String, Result<PrFileDiff, String>),
    SetDiffMode(PrKey, DiffViewMode),
    DiffScrolled(PrKey, f32, f32),
    ToggleSidebar(PrKey),
    OpenFileInEditor(PrKey, String),
    SelectCheck(PrKey, usize),
    JobLogLoaded(PrKey, u64, Result<CiLog, String>),
    SendJobLog(PrKey, u64),
    PopOut(PrKey),
    // Phase 2: Interactive review & lifecycle actions
    CommentDraft(PrKey, String),
    SubmitComment(PrKey),
    ToggleReview(PrKey),
    ReviewDraft(PrKey, String),
    SubmitReview(PrKey, String),
    ThreadDraft(PrKey, String, String),
    ReplyThread(PrKey, String),
    ToggleResolveThread(PrKey, String, bool),
    ToggleFileViewed(PrKey, String, bool),
    ToggleInlineComposer(PrKey),
    InlineLine(PrKey, String),
    InlineDraft(PrKey, String),
    SubmitInlineComment(PrKey),
    SetDraft(PrKey, bool),
    UpdateBranch(PrKey),
    RerunFailedChecks(PrKey, u64),
    ActionDone(PrKey, String, Result<(), String>),
    // Phase 2: Agent Bridge
    SendThreadToAgent(PrKey, String),
    SendUnresolvedToAgent(PrKey),
    SendFileToAgent(PrKey, String),
}

impl App {
    /// Resolves a local/remote checkout path for a PR's node + optional session (used for local
    /// git fast-path and "Edit in Files").
    pub(crate) fn pr_workdir_for(&self, node: &NodeId, session: Option<&SessionKey>) -> String {
        if let Some(s) = session {
            if let Some((p, a)) = self.find(s) {
                if !a.worktree.is_empty() {
                    return a.worktree.clone();
                }
                return p.path.clone();
            }
        }
        if let Some((proj, _)) = &self.selected {
            if &proj.node == node {
                return proj.path.clone();
            }
        }
        self.states
            .keys()
            .find(|p| &p.node == node)
            .map(|p| p.path.clone())
            .unwrap_or_default()
    }

    pub(crate) fn handle_pr_viewer(&mut self, msg: PrViewerMsg) -> Task<Msg> {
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
                    st.diffs.clear();
                    st.job_logs.clear();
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
                        if st.tab == PrViewerTab::Files {
                            if let Some(path) = st.selected_file.clone() {
                                return self.maybe_fetch_pr_file_diff(key, path, false);
                            }
                        }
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
            PrViewerMsg::SelectFile(key, path) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.selected_file = Some(path.clone());
                    st.diff_scroll_y = 0.0;
                    st.inline_open = false;
                }
                return self.maybe_fetch_pr_file_diff(key, path, false);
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
                st.diffs.insert(path, load);
            }
            PrViewerMsg::SetDiffMode(key, mode) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.diff_mode = mode;
                    st.diff_scroll_y = 0.0;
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
                    crate::app::EditorMsg::OpenOn { node, path: full },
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
                    st.job_logs.insert(job_id, load);
                }
            }
            PrViewerMsg::SendJobLog(key, job_id) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let url = st.url.clone();
                let d = Daemon::for_node(&session.node);
                let sid = session.id.clone();
                return perform(
                    move || send_specific_job_log(&d, &url, job_id, &sid),
                    move |r| Msg::Done(r, Some(session)),
                );
            }
            PrViewerMsg::PopOut(key) => {
                let tab_key = SessionKey::pr(&key);
                if let Some((at, _)) = self.ws.locate(&tab_key) {
                    return self.move_to_new_window(at);
                }
            }

            // ── Phase 2: Interactive review & lifecycle mutations ──
            PrViewerMsg::CommentDraft(key, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.comment_draft = text;
                }
            }
            PrViewerMsg::SubmitComment(key) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st.comment_draft.trim().to_string();
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if body.is_empty() || st.busy_action {
                    return Task::none();
                }
                st.comment_draft.clear();
                return self.run_pr_action(
                    key,
                    "comment posted",
                    PrAction::AddComment { pr_id, body },
                );
            }
            PrViewerMsg::ToggleReview(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.review_open = !st.review_open;
                }
            }
            PrViewerMsg::ReviewDraft(key, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.review_draft = text;
                }
            }
            PrViewerMsg::SubmitReview(key, event) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st.review_draft.trim().to_string();
                if event != "APPROVE" && body.is_empty() {
                    self.push_event(
                        "review comment is required for Comment / Request changes",
                        None,
                    );
                    return Task::none();
                }
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if st.busy_action {
                    return Task::none();
                }
                st.review_draft.clear();
                st.review_open = false;
                let label = format!(
                    "review submitted ({})",
                    event.to_lowercase().replace('_', " ")
                );
                return self.run_pr_action(
                    key,
                    &label,
                    PrAction::SubmitReview { pr_id, event, body },
                );
            }
            PrViewerMsg::ThreadDraft(key, thread_id, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.thread_drafts.insert(thread_id, text);
                }
            }
            PrViewerMsg::ReplyThread(key, thread_id) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st
                    .thread_drafts
                    .get(&thread_id)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if body.is_empty() || st.busy_action {
                    return Task::none();
                }
                st.thread_drafts.remove(&thread_id);
                return self.run_pr_action(
                    key,
                    "reply posted",
                    PrAction::ReplyThread { thread_id, body },
                );
            }
            PrViewerMsg::ToggleResolveThread(key, thread_id, resolved) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    if let Some(ov) = &mut st.overview {
                        if let Some(th) = ov.threads.iter_mut().find(|t| t.id == thread_id) {
                            th.is_resolved = resolved;
                        }
                    }
                }
                let label = if resolved {
                    "thread resolved"
                } else {
                    "thread unresolved"
                };
                return self.run_pr_action(
                    key,
                    label,
                    PrAction::ResolveThread {
                        thread_id,
                        resolved,
                    },
                );
            }
            PrViewerMsg::ToggleFileViewed(key, path, viewed) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let Some(ov) = &mut st.overview else {
                    return Task::none();
                };
                let pr_id = ov.id.clone();
                if let Some(f) = ov.files.iter_mut().find(|f| f.path == path) {
                    f.viewed = viewed;
                }
                let label = if viewed {
                    "file marked viewed"
                } else {
                    "file unmarked"
                };
                return self.run_pr_action(
                    key,
                    label,
                    PrAction::MarkFileViewed {
                        pr_id,
                        path,
                        viewed,
                    },
                );
            }
            PrViewerMsg::ToggleInlineComposer(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.inline_open = !st.inline_open;
                }
            }
            PrViewerMsg::InlineLine(key, s) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.inline_line = s;
                }
            }
            PrViewerMsg::InlineDraft(key, s) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.inline_draft = s;
                }
            }
            PrViewerMsg::SubmitInlineComment(key) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let Ok(line) = st.inline_line.trim().parse::<u32>() else {
                    self.push_event("enter a valid line number", None);
                    return Task::none();
                };
                let body = st.inline_draft.trim().to_string();
                let Some(path) = st.selected_file.clone() else {
                    return Task::none();
                };
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if body.is_empty() || line == 0 || st.busy_action {
                    return Task::none();
                }
                st.inline_draft.clear();
                st.inline_line.clear();
                st.inline_open = false;
                return self.run_pr_action(
                    key,
                    "inline comment posted",
                    PrAction::AddInlineComment {
                        pr_id,
                        path,
                        line,
                        side: "RIGHT".into(),
                        body,
                    },
                );
            }
            PrViewerMsg::SetDraft(key, draft) => {
                let Some(pr_id) = self
                    .pr_viewer
                    .open
                    .get(&key)
                    .and_then(|s| s.overview.as_ref())
                    .map(|o| o.id.clone())
                else {
                    return Task::none();
                };
                let label = if draft {
                    "converted to draft"
                } else {
                    "marked ready for review"
                };
                return self.run_pr_action(key, label, PrAction::SetDraft { pr_id, draft });
            }
            PrViewerMsg::UpdateBranch(key) => {
                let Some((pr_id, head_oid)) = self
                    .pr_viewer
                    .open
                    .get(&key)
                    .and_then(|s| s.overview.as_ref())
                    .map(|o| (o.id.clone(), o.head_oid.clone()))
                else {
                    return Task::none();
                };
                return self.run_pr_action(
                    key,
                    "branch updated",
                    PrAction::UpdateBranch {
                        pr_id,
                        expected_head_oid: head_oid,
                    },
                );
            }
            PrViewerMsg::RerunFailedChecks(key, run_id) => {
                return self.run_pr_action(
                    key,
                    "re-running failed CI jobs",
                    PrAction::RerunFailedChecks { run_id },
                );
            }
            PrViewerMsg::ActionDone(key, label, res) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.busy_action = false;
                }
                match res {
                    Ok(()) => {
                        self.push_event(&format!("{}: {label}", key.short_label()), None);
                        return self.fetch_pr_overview(key);
                    }
                    Err(e) => {
                        self.push_event(&format!("PR action failed: {e}"), None);
                    }
                }
            }

            // ── Phase 2: Agent Bridge ──
            PrViewerMsg::SendThreadToAgent(key, thread_id) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let Some(th) = st
                    .overview
                    .as_ref()
                    .and_then(|o| o.threads.iter().find(|t| t.id == thread_id))
                else {
                    return Task::none();
                };
                let prompt = format_threads_for_agent(&st.url, &[th]);
                return self.send_prompt_to_session(session, prompt, "sent review thread to agent");
            }
            PrViewerMsg::SendUnresolvedToAgent(key) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let threads: Vec<&PrThread> = st
                    .overview
                    .as_ref()
                    .map(|o| o.threads.iter().filter(|t| !t.is_resolved).collect())
                    .unwrap_or_default();
                if threads.is_empty() {
                    self.push_event("no unresolved review threads to send", None);
                    return Task::none();
                }
                let prompt = format_threads_for_agent(&st.url, &threads);
                let label = format!("sent {} unresolved thread(s) to agent", threads.len());
                return self.send_prompt_to_session(session, prompt, &label);
            }
            PrViewerMsg::SendFileToAgent(key, path) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let prompt = format!(
                    "Please review and check `{path}` in {} for any bugs, edge cases, or missing tests.\n",
                    st.url
                );
                return self.send_prompt_to_session(
                    session,
                    prompt,
                    &format!("sent {path} to agent"),
                );
            }
        }
        Task::none()
    }

    fn run_pr_action(&mut self, key: PrKey, label: &str, action: PrAction) -> Task<Msg> {
        let Some(st) = self.pr_viewer.open.get_mut(&key) else {
            return Task::none();
        };
        st.busy_action = true;
        let url = st.url.clone();
        let d = Daemon::for_node(&key.node);
        let label = label.to_string();
        perform(
            move || {
                call(&d, |c| {
                    protoagent_core::client::daemon::github_pr_action(c, &url, &action)
                })
            },
            move |r| Msg::PrViewer(PrViewerMsg::ActionDone(key, label, r)),
        )
    }

    fn send_prompt_to_session(
        &mut self,
        session: SessionKey,
        text: String,
        ok_msg: &str,
    ) -> Task<Msg> {
        if self
            .find(&session)
            .is_some_and(|(p, a)| p.dot_status(a) == data::SessionState::Waiting)
        {
            self.push_event(
                "the session is waiting for an answer: prompt not sent",
                None,
            );
            return Task::none();
        }
        let d = Daemon::for_node(&session.node);
        let sid = session.id.clone();
        let ok = ok_msg.to_string();
        perform(
            move || {
                d.with_conn(|conn| {
                    conn.input(&sid, &paste_bytes(&text, true))?;
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    conn.input(&sid, b"\r")?;
                    Ok(())
                })
                .map_err(|e| format!("{e:#}"))?;
                Ok(ok)
            },
            move |r| Msg::Done(r, Some(session)),
        )
    }

    fn fetch_pr_overview(&mut self, key: PrKey) -> Task<Msg> {
        let Some(st) = self.pr_viewer.open.get(&key) else {
            return Task::none();
        };
        let url = st.url.clone();
        let d = Daemon::for_node(&key.node);
        perform(
            move || {
                call(&d, |c| {
                    protoagent_core::client::daemon::github_pr_overview(c, &url)
                })
            },
            move |r| Msg::PrViewer(PrViewerMsg::OverviewLoaded(key, Box::new(r))),
        )
    }

    fn maybe_fetch_pr_file_diff(&mut self, key: PrKey, path: String, force: bool) -> Task<Msg> {
        let Some(st) = self.pr_viewer.open.get_mut(&key) else {
            return Task::none();
        };
        if !force && is_generated_or_lockfile(&path) && !st.diffs.contains_key(&path) {
            return Task::none();
        }
        if matches!(
            st.diffs.get(&path),
            Some(FileDiffLoad::Loading | FileDiffLoad::Loaded { .. })
        ) {
            return Task::none();
        }
        let Some(ov) = &st.overview else {
            return Task::none();
        };
        let (url, base_oid, head_oid, workdir) = (
            st.url.clone(),
            ov.base_oid.clone(),
            ov.head_oid.clone(),
            st.workdir.clone(),
        );
        st.diffs.insert(path.clone(), FileDiffLoad::Loading);
        let d = Daemon::for_node(&key.node);
        let p_req = path.clone();
        perform(
            move || {
                call(&d, |c| {
                    protoagent_core::client::daemon::github_pr_file_diff(
                        c, &url, &p_req, &base_oid, &head_oid, &workdir,
                    )
                })
            },
            move |r| Msg::PrViewer(PrViewerMsg::FileDiffLoaded(key, path, r)),
        )
    }

    fn maybe_fetch_check_log(&mut self, key: PrKey, idx: usize) -> Task<Msg> {
        let Some(st) = self.pr_viewer.open.get_mut(&key) else {
            return Task::none();
        };
        let Some(job_id) = st
            .overview
            .as_ref()
            .and_then(|ov| ov.checks.get(idx))
            .and_then(|c| c.job_id)
        else {
            return Task::none();
        };
        if matches!(
            st.job_logs.get(&job_id),
            Some(JobLogLoad::Loading | JobLogLoad::Loaded(_))
        ) {
            return Task::none();
        }
        let url = st.url.clone();
        st.job_logs.insert(job_id, JobLogLoad::Loading);
        let d = Daemon::for_node(&key.node);
        perform(
            move || {
                call(&d, |c| {
                    protoagent_core::client::daemon::github_job_log(c, &url, job_id, JOB_LOG_LINES)
                })
            },
            move |r| Msg::PrViewer(PrViewerMsg::JobLogLoaded(key, job_id, r)),
        )
    }
}

/// Formats one or more PR review threads as a clean Markdown prompt for an agent session.
pub(crate) fn format_threads_for_agent(url: &str, threads: &[&PrThread]) -> String {
    let mut out = format!("Please address the following review feedback on {url}:\n\n");
    for (i, th) in threads.iter().enumerate() {
        let loc = match th.line {
            Some(l) => format!("{}:{l}", th.path),
            None => th.path.clone(),
        };
        out.push_str(&format!("{}. `{loc}`\n", i + 1));
        for c in &th.comments {
            let body = c.body.trim().replace('\n', "\n   ");
            out.push_str(&format!("   - @{}: {body}\n", c.author));
        }
        out.push('\n');
    }
    out
}

fn call<T>(d: &Daemon, f: impl FnOnce(&mut Connection) -> anyhow::Result<T>) -> Result<T, String> {
    d.with_conn(f).map_err(|e| format!("{e:#}"))
}

fn send_specific_job_log(d: &Daemon, url: &str, job_id: u64, sid: &str) -> Result<String, String> {
    let CiLog { job, tail } = call(d, |c| {
        protoagent_core::client::daemon::github_job_log(c, url, job_id, SEND_LOG_LINES)
    })?;
    let text = format!("CI job {job} failed on {url}. Last lines of its log:\n{tail}\n");
    d.with_conn(|conn| {
        conn.input(sid, &paste_bytes(&text, true))?;
        std::thread::sleep(std::time::Duration::from_millis(200));
        conn.input(sid, b"\r")?;
        Ok(())
    })
    .map_err(|e| format!("{e:#}"))?;
    Ok(format!("sent CI log of job {job} to the agent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::{PrComment, PrFileEntry, State};

    #[test]
    fn pr_key_roundtrips_through_session_key() {
        let key = PrKey::from_url(NodeId::local(), "https://github.com/o/r/pull/637")
            .expect("valid PR url");
        let sk = SessionKey::pr(&key);
        assert!(sk.is_pr());
        assert!(sk.is_tool_tab());
        assert!(!sk.is_files());
        assert_eq!(sk.pr_key(), Some(key));
    }

    #[test]
    fn format_threads_for_agent_includes_locations_and_authors() {
        let th = PrThread {
            id: "T1".into(),
            path: "src/lib.rs".into(),
            line: Some(42),
            is_resolved: false,
            is_outdated: false,
            comments: vec![PrComment {
                id: "C1".into(),
                author: "bob".into(),
                body: "Handle empty input".into(),
                created_at: String::new(),
            }],
        };
        let prompt = format_threads_for_agent("https://github.com/o/r/pull/1", &[&th]);
        assert!(prompt.contains("`src/lib.rs:42`"));
        assert!(prompt.contains("@bob: Handle empty input"));
    }

    #[test]
    fn opening_and_closing_pr_tab_stays_in_workspace_without_terminal() {
        let mut app = App::default();
        let url = "https://github.com/o/r/pull/42".to_string();
        let _ = app.handle_pr_viewer(PrViewerMsg::Open {
            node: NodeId::local(),
            url: url.clone(),
            session: None,
            workdir: "/repo".into(),
        });
        assert_eq!(app.screen, Screen::Terminal);
        let key = PrKey::from_url(NodeId::local(), &url).unwrap();
        let tab = SessionKey::pr(&key);
        assert!(app.ws.locate(&tab).is_some());
        assert!(app.ws.terms.is_empty(), "PR tab has no terminal");
        assert!(app.pr_viewer.open.contains_key(&key));

        let ov = PrOverview {
            id: "PR_42".into(),
            number: 42,
            url,
            title: "Test PR".into(),
            body: "Hello **world**".into(),
            state: State::Open,
            is_draft: false,
            mergeable: "MERGEABLE".into(),
            review_decision: "APPROVED".into(),
            author: "mike".into(),
            head_ref: "feat/x".into(),
            base_ref: "main".into(),
            head_oid: "aaaaaaa".into(),
            base_oid: "bbbbbbb".into(),
            additions: 2,
            deletions: 1,
            changed_files: 1,
            created_at: String::new(),
            updated_at: String::new(),
            merged_at: String::new(),
            merge_method: Some("SQUASH".into()),
            labels: Vec::new(),
            reviews: Vec::new(),
            comments: Vec::new(),
            threads: vec![PrThread {
                id: "T1".into(),
                path: "src/lib.rs".into(),
                line: Some(1),
                is_resolved: false,
                is_outdated: false,
                comments: Vec::new(),
            }],
            files: vec![PrFileEntry {
                path: "src/lib.rs".into(),
                change_type: "MODIFIED".into(),
                additions: 2,
                deletions: 1,
                viewed: false,
            }],
            commits: Vec::new(),
            checks: Vec::new(),
        };
        let _ = app.handle_pr_viewer(PrViewerMsg::OverviewLoaded(key.clone(), Box::new(Ok(ov))));
        let st = &app.pr_viewer.open[&key];
        assert!(st.body_doc.is_some());
        assert_eq!(st.selected_file.as_deref(), Some("src/lib.rs"));

        // Optimistic file-viewed and resolve-thread state updates
        let _ = app.handle_pr_viewer(PrViewerMsg::ToggleFileViewed(
            key.clone(),
            "src/lib.rs".into(),
            true,
        ));
        assert!(app.pr_viewer.open[&key].overview.as_ref().unwrap().files[0].viewed);
        let _ = app.handle_pr_viewer(PrViewerMsg::ToggleResolveThread(
            key.clone(),
            "T1".into(),
            true,
        ));
        assert!(app.pr_viewer.open[&key].overview.as_ref().unwrap().threads[0].is_resolved);

        let diff = PrFileDiff {
            path: "src/lib.rs".into(),
            unified: "@@ -1,2 +1,2 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n".into(),
            source: "local_git".into(),
            truncated: false,
        };
        let _ = app.handle_pr_viewer(PrViewerMsg::FileDiffLoaded(
            key.clone(),
            "src/lib.rs".into(),
            Ok(diff),
        ));
        match app.pr_viewer.open[&key].diffs.get("src/lib.rs") {
            Some(FileDiffLoad::Loaded { diff, source, .. }) => {
                assert_eq!(source, "local_git");
                assert_eq!((diff.added, diff.removed), (1, 1));
            }
            other => panic!("expected loaded diff, got {other:?}"),
        }

        let _ = app.handle_panes(PaneMsg::Close(Some(tab.clone())));
        assert!(app.ws.locate(&tab).is_none());
        assert!(!app.pr_viewer.open.contains_key(&key));
    }
}
