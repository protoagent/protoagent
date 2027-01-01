//! Built-in PR Viewer workspace tab state and handlers: opens PRs right in the workspace
//! (`Workspace` / `pane_grid`, movable to any split or OS window), loads full GraphQL overview,
//! per-file diffs (local git fast-path → REST fallback) into [`PrecomputedDiff`], Image Diffs,
//! CI job logs, interactive review mutations with Pending Review batching, and Headless/PTY
//! Agent Bridge actions.

use crate::Daemon;
use crate::*;
use base64::Engine as _;
use iced::widget::image::Handle as ImageHandle;
use protoagent_core::agent::AgentKind;
use protoagent_core::github::{
    CiLog, PendingThread, PrAction, PrFileDiff, PrImageDiff, PrOverview, PrThread,
};
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::components::{MdDoc, PrecomputedDiff};
use protoagent_ui_lib::diff_model::{is_generated_or_lockfile, parse_unified_diff, DiffViewMode};
use protoagent_ui_lib::files_model::{is_image_ext, syntax_for_path};
use protoagent_ui_lib::termw::input::paste_bytes;
use std::collections::{HashMap, HashSet};

mod agent;
mod browse;
mod review;

const JOB_LOG_LINES: u32 = 300;
const SEND_LOG_LINES: u32 = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrViewerTab {
    #[default]
    Overview,
    Files,
    Checks,
    Commits,
    Status,
}

impl PrViewerTab {
    pub const ALL: [Self; 5] = [
        Self::Overview,
        Self::Commits,
        Self::Checks,
        Self::Files,
        Self::Status,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Files => "Files",
            Self::Checks => "Checks",
            Self::Commits => "Commits",
            Self::Status => "Status",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageDiffMode {
    #[default]
    SideBySide,
    Before,
    After,
}

impl ImageDiffMode {
    pub const ALL: [Self; 3] = [Self::SideBySide, Self::Before, Self::After];

    pub fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side by side",
            Self::Before => "Before",
            Self::After => "After",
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
    ImageLoaded {
        base: Option<ImageHandle>,
        head: Option<ImageHandle>,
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
    pub collapsed_dirs: HashSet<String>,
    pub selected_file: Option<String>,
    pub diff_mode: DiffViewMode,
    pub image_mode: ImageDiffMode,
    pub ignore_ws: bool,
    pub full_context: bool,
    /// Optional commit scope `(prev_oid, commit_oid, short_oid)` selected from the Commits tab.
    pub commit_scope: Option<(String, String, String)>,
    pub diffs: HashMap<String, FileDiffLoad>,
    diffs_lru: std::collections::VecDeque<String>,
    pub diff_scroll_y: f32,
    pub diff_viewport_h: f32,
    pub sidebar_open: bool,
    pub overview_sidebar_open: bool,
    pub selected_check: Option<usize>,
    pub job_logs: HashMap<u64, JobLogLoad>,
    job_logs_lru: std::collections::VecDeque<u64>,
    /// Interactive review & composer drafts.
    pub comment_draft: String,
    pub review_open: bool,
    pub review_draft: String,
    /// Queued inline comments submitted together as one batched review.
    pub pending_comments: Vec<PendingThread>,
    pub thread_drafts: HashMap<String, String>,
    /// Active inline composer anchored to `(line, side)` on `selected_file`.
    pub inline_target: Option<(u32, String)>,
    pub inline_draft: String,
    pub busy_action: bool,
}

impl PrTabState {
    const PR_DIFF_CACHE_MAX: usize = 32;
    const PR_JOB_LOG_CACHE_MAX: usize = 16;

    pub(crate) fn insert_diff(&mut self, path: String, load: FileDiffLoad) {
        self.diffs_lru.retain(|p| p != &path);
        self.diffs_lru.push_back(path.clone());
        self.diffs.insert(path, load);
        while self.diffs.len() > Self::PR_DIFF_CACHE_MAX {
            let evict_idx = self
                .diffs_lru
                .iter()
                .position(|p| self.selected_file.as_ref() != Some(p))
                .unwrap_or(0);
            let Some(old) = self.diffs_lru.remove(evict_idx) else {
                break;
            };
            self.diffs.remove(&old);
        }
    }

    pub(crate) fn clear_diffs(&mut self) {
        self.diffs.clear();
        self.diffs_lru.clear();
    }

    pub(crate) fn insert_job_log(&mut self, job_id: u64, load: JobLogLoad) {
        self.job_logs_lru.retain(|id| *id != job_id);
        self.job_logs_lru.push_back(job_id);
        self.job_logs.insert(job_id, load);
        while self.job_logs.len() > Self::PR_JOB_LOG_CACHE_MAX {
            let Some(old) = self.job_logs_lru.pop_front() else {
                break;
            };
            self.job_logs.remove(&old);
        }
    }

    pub(crate) fn clear_job_logs(&mut self) {
        self.job_logs.clear();
        self.job_logs_lru.clear();
    }

    pub(crate) fn new(
        key: PrKey,
        url: String,
        session: Option<SessionKey>,
        workdir: String,
    ) -> Self {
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
            collapsed_dirs: HashSet::new(),
            selected_file: None,
            diff_mode: DiffViewMode::Unified,
            image_mode: ImageDiffMode::SideBySide,
            ignore_ws: false,
            full_context: false,
            commit_scope: None,
            diffs: HashMap::new(),
            diffs_lru: std::collections::VecDeque::new(),
            diff_scroll_y: 0.0,
            diff_viewport_h: 800.0,
            sidebar_open: true,
            overview_sidebar_open: true,
            selected_check: None,
            job_logs: HashMap::new(),
            job_logs_lru: std::collections::VecDeque::new(),
            comment_draft: String::new(),
            review_open: false,
            review_draft: String::new(),
            pending_comments: Vec::new(),
            thread_drafts: HashMap::new(),
            inline_target: None,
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

    /// Returns `true` when any text composer or filter is active (suppresses single-key shortcuts).
    pub fn is_typing(&self) -> bool {
        self.review_open
            || self.inline_target.is_some()
            || !self.file_filter.is_empty()
            || !self.comment_draft.is_empty()
            || self.thread_drafts.values().any(|s| !s.is_empty())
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
    ToggleDir(PrKey, String),
    SelectFile(PrKey, String),
    StepSelection(PrKey, i32),
    ForceLoadFile(PrKey, String),
    FileDiffLoaded(PrKey, String, Result<PrFileDiff, String>),
    ImageDiffLoaded(PrKey, String, Result<PrImageDiff, String>),
    SetDiffMode(PrKey, DiffViewMode),
    SetImageMode(PrKey, ImageDiffMode),
    ToggleIgnoreWs(PrKey),
    ToggleFullContext(PrKey),
    SetCommitScope(PrKey, Option<usize>),
    DiffScrolled(PrKey, f32, f32),
    ToggleSidebar(PrKey),
    ToggleOverviewSidebar(PrKey),
    OpenFileInEditor(PrKey, String),
    SelectCheck(PrKey, usize),
    JobLogLoaded(PrKey, u64, Result<CiLog, String>),
    SendJobLog(PrKey, u64),
    PopOut(PrKey),
    // Phase 2 + Polish: Interactive review & Pending Review batching
    CommentDraft(PrKey, String),
    SubmitComment(PrKey),
    ToggleReview(PrKey),
    ReviewDraft(PrKey, String),
    SubmitReview(PrKey, String),
    ThreadDraft(PrKey, String, String),
    ReplyThread(PrKey, String),
    ToggleResolveThread(PrKey, String, bool),
    ToggleFileViewed(PrKey, String, bool),
    OpenInlineAt(PrKey, u32, String),
    CloseInline(PrKey),
    InlineDraft(PrKey, String),
    QueueInlineComment(PrKey),
    RemovePendingComment(PrKey, usize),
    SubmitInlineComment(PrKey),
    SetDraft(PrKey, bool),
    UpdateBranch(PrKey),
    RerunFailedChecks(PrKey, u64),
    ActionDone(PrKey, String, Result<(), String>),
    // Agent Bridge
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
            msg @ (PrViewerMsg::Open { .. }
            | PrViewerMsg::Refresh(..)
            | PrViewerMsg::OverviewLoaded(..)
            | PrViewerMsg::SetTab(..)
            | PrViewerMsg::PopOut(..)
            | PrViewerMsg::FilterFiles(..)
            | PrViewerMsg::ToggleDir(..)
            | PrViewerMsg::SelectFile(..)
            | PrViewerMsg::StepSelection(..)
            | PrViewerMsg::ForceLoadFile(..)
            | PrViewerMsg::FileDiffLoaded(..)
            | PrViewerMsg::ImageDiffLoaded(..)
            | PrViewerMsg::SetDiffMode(..)
            | PrViewerMsg::SetImageMode(..)
            | PrViewerMsg::ToggleIgnoreWs(..)
            | PrViewerMsg::ToggleFullContext(..)
            | PrViewerMsg::SetCommitScope(..)
            | PrViewerMsg::DiffScrolled(..)
            | PrViewerMsg::ToggleSidebar(..)
            | PrViewerMsg::ToggleOverviewSidebar(..)
            | PrViewerMsg::OpenFileInEditor(..)
            | PrViewerMsg::SelectCheck(..)
            | PrViewerMsg::JobLogLoaded(..)) => self.handle_pr_browse(msg),
            msg @ (PrViewerMsg::CommentDraft(..)
            | PrViewerMsg::SubmitComment(..)
            | PrViewerMsg::ToggleReview(..)
            | PrViewerMsg::ReviewDraft(..)
            | PrViewerMsg::SubmitReview(..)
            | PrViewerMsg::ThreadDraft(..)
            | PrViewerMsg::ReplyThread(..)
            | PrViewerMsg::ToggleResolveThread(..)
            | PrViewerMsg::ToggleFileViewed(..)
            | PrViewerMsg::OpenInlineAt(..)
            | PrViewerMsg::CloseInline(..)
            | PrViewerMsg::InlineDraft(..)
            | PrViewerMsg::QueueInlineComment(..)
            | PrViewerMsg::RemovePendingComment(..)
            | PrViewerMsg::SubmitInlineComment(..)
            | PrViewerMsg::SetDraft(..)
            | PrViewerMsg::UpdateBranch(..)
            | PrViewerMsg::RerunFailedChecks(..)
            | PrViewerMsg::ActionDone(..)) => self.handle_pr_review(msg),
            msg @ (PrViewerMsg::SendJobLog(..)
            | PrViewerMsg::SendThreadToAgent(..)
            | PrViewerMsg::SendUnresolvedToAgent(..)
            | PrViewerMsg::SendFileToAgent(..)) => self.handle_pr_agent(msg),
        }
    }

    /// Returns `Some(AgentKind)` if `session` is running in headless stream-json mode.
    fn headless_kind(&self, session: &SessionKey) -> Option<AgentKind> {
        self.shows_feed(session).then(|| {
            self.find(session)
                .map_or(AgentKind::Claude, |(p, a)| p.resolved_kind(a))
        })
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
        let headless_kind = self.headless_kind(&session);
        let d = Daemon::for_node(&session.node);
        let sid = session.id.clone();
        let ok = ok_msg.to_string();
        perform(
            move || {
                deliver_to_session(&d, &sid, &text, headless_kind)?;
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
            Some(
                FileDiffLoad::Loading
                    | FileDiffLoad::Loaded { .. }
                    | FileDiffLoad::ImageLoaded { .. }
            )
        ) {
            return Task::none();
        }
        let Some(ov) = &st.overview else {
            return Task::none();
        };
        let (base_oid, head_oid) = match &st.commit_scope {
            Some((prev, cur, _)) => (prev.clone(), cur.clone()),
            None => (ov.base_oid.clone(), ov.head_oid.clone()),
        };
        let (url, workdir, ignore_ws, context) = (
            st.url.clone(),
            st.workdir.clone(),
            st.ignore_ws,
            if st.full_context { 99_999 } else { 3 },
        );
        st.insert_diff(path.clone(), FileDiffLoad::Loading);
        let d = Daemon::for_node(&key.node);
        let p_req = path.clone();

        if is_image_ext(&path) && !workdir.is_empty() {
            return perform(
                move || {
                    call(&d, |c| {
                        protoagent_core::client::daemon::github_pr_image_diff(
                            c, &p_req, &base_oid, &head_oid, &workdir,
                        )
                    })
                },
                move |r| Msg::PrViewer(PrViewerMsg::ImageDiffLoaded(key, path, r)),
            );
        }

        perform(
            move || {
                call(&d, |c| {
                    protoagent_core::client::daemon::github_pr_file_diff(
                        c, &url, &p_req, &base_oid, &head_oid, &workdir, ignore_ws, context,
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
        st.insert_job_log(job_id, JobLogLoad::Loading);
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

/// Delivers `text` to either a headless session (`session_prompt`, which the daemon routes to
/// `DriverMailbox` for ACP/RPC or `stream-json` otherwise) or a PTY session (`paste_bytes` + Enter).
fn deliver_to_session(
    d: &Daemon,
    sid: &str,
    text: &str,
    headless_kind: Option<AgentKind>,
) -> Result<(), String> {
    d.with_conn(|conn| {
        if let Some(kind) = headless_kind {
            let line = kind.headless_user_message(text);
            conn.session_prompt_or_fallback(sid, text, Vec::new(), Some(&line))?;
        } else {
            conn.input(sid, &paste_bytes(text, true))?;
            std::thread::sleep(std::time::Duration::from_millis(200));
            conn.input(sid, b"\r")?;
        }
        Ok(())
    })
    .map_err(|e| format!("{e:#}"))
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

fn send_specific_job_log(
    d: &Daemon,
    url: &str,
    job_id: u64,
    sid: &str,
    headless_kind: Option<AgentKind>,
) -> Result<String, String> {
    let CiLog { job, tail } = call(d, |c| {
        protoagent_core::client::daemon::github_job_log(c, url, job_id, SEND_LOG_LINES)
    })?;
    let text = format!("CI job {job} failed on {url}. Last lines of its log:\n{tail}\n");
    deliver_to_session(d, sid, &text, headless_kind)?;
    Ok(format!("sent CI log of job {job} to the agent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::github::{PrComment, PrCommit, PrFileEntry, State};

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
    fn pending_review_queue_commit_scope_and_step_selection() {
        let mut app = App::default();
        let url = "https://github.com/o/r/pull/42".to_string();
        let _ = app.handle_pr_viewer(PrViewerMsg::Open {
            node: NodeId::local(),
            url: url.clone(),
            session: None,
            workdir: "/repo".into(),
        });
        let key = PrKey::from_url(NodeId::local(), &url).unwrap();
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
            changed_files: 2,
            created_at: String::new(),
            updated_at: String::new(),
            merged_at: String::new(),
            merge_method: Some("SQUASH".into()),
            labels: Vec::new(),
            reviews: Vec::new(),
            requested_reviewers: Vec::new(),
            comments: Vec::new(),
            threads: vec![PrThread {
                id: "T1".into(),
                path: "src/lib.rs".into(),
                line: Some(1),
                is_resolved: false,
                is_outdated: false,
                comments: Vec::new(),
            }],
            files: vec![
                PrFileEntry {
                    path: "src/lib.rs".into(),
                    change_type: "MODIFIED".into(),
                    additions: 2,
                    deletions: 1,
                    viewed: false,
                },
                PrFileEntry {
                    path: "src/main.rs".into(),
                    change_type: "ADDED".into(),
                    additions: 5,
                    deletions: 0,
                    viewed: false,
                },
            ],
            commits: vec![PrCommit {
                oid: "ccccccc".into(),
                short_oid: "ccccccc".into(),
                message_headline: "first".into(),
                author: "mike".into(),
                committed_date: String::new(),
                checks_state: String::new(),
            }],
            checks: Vec::new(),
        };
        let _ = app.handle_pr_viewer(PrViewerMsg::OverviewLoaded(key.clone(), Box::new(Ok(ov))));
        let _ = app.handle_pr_viewer(PrViewerMsg::SetTab(key.clone(), PrViewerTab::Files));

        // Queue an inline comment into Pending Review
        let _ = app.handle_pr_viewer(PrViewerMsg::OpenInlineAt(key.clone(), 12, "RIGHT".into()));
        let _ = app.handle_pr_viewer(PrViewerMsg::InlineDraft(key.clone(), "add test".into()));
        let _ = app.handle_pr_viewer(PrViewerMsg::QueueInlineComment(key.clone()));
        assert_eq!(app.pr_viewer.open[&key].pending_comments.len(), 1);
        assert_eq!(app.pr_viewer.open[&key].pending_comments[0].line, 12);

        // Step selection moves to next file
        let _ = app.handle_pr_viewer(PrViewerMsg::StepSelection(key.clone(), 1));
        assert_eq!(
            app.pr_viewer.open[&key].selected_file.as_deref(),
            Some("src/main.rs")
        );

        // Commit scope switches to Files with base..commit_oid
        let _ = app.handle_pr_viewer(PrViewerMsg::SetCommitScope(key.clone(), Some(0)));
        assert_eq!(
            app.pr_viewer.open[&key]
                .commit_scope
                .as_ref()
                .map(|(_, c, _)| c.as_str()),
            Some("ccccccc")
        );

        let tab = SessionKey::pr(&key);
        let _ = app.handle_panes(PaneMsg::Close(Some(tab.clone())));
        assert!(!app.pr_viewer.open.contains_key(&key));
    }

    #[test]
    fn pr_tab_state_caps_diffs_and_job_logs_with_lru() {
        let key = PrKey {
            node: NodeId::local(),
            owner: "o".into(),
            repo: "r".into(),
            number: 1,
        };
        let mut st = PrTabState::new(key, "https://github.com/o/r/pull/1".into(), None, "".into());
        st.selected_file = Some("f0.rs".into());
        for i in 0..(PrTabState::PR_DIFF_CACHE_MAX + 5) {
            st.insert_diff(format!("f{i}.rs"), FileDiffLoad::Loading);
        }
        assert_eq!(st.diffs.len(), PrTabState::PR_DIFF_CACHE_MAX);
        assert!(
            st.diffs.contains_key("f0.rs"),
            "selected file must be preserved"
        );
        assert!(!st.diffs.contains_key("f1.rs"), "oldest unselected evicted");

        for id in 0..(PrTabState::PR_JOB_LOG_CACHE_MAX + 4) as u64 {
            st.insert_job_log(id, JobLogLoad::Loading);
        }
        assert_eq!(st.job_logs.len(), PrTabState::PR_JOB_LOG_CACHE_MAX);
        assert!(!st.job_logs.contains_key(&0));
        assert!(st
            .job_logs
            .contains_key(&((PrTabState::PR_JOB_LOG_CACHE_MAX + 3) as u64)));
    }

    #[test]
    fn toggle_overview_sidebar_flips_without_affecting_files_sidebar() {
        let mut app = App::default();
        let key = PrKey {
            node: NodeId::local(),
            owner: "o".into(),
            repo: "r".into(),
            number: 42,
        };
        app.pr_viewer.open.insert(
            key.clone(),
            PrTabState::new(
                key.clone(),
                "https://github.com/o/r/pull/42".into(),
                None,
                String::new(),
            ),
        );
        assert!(app.pr_viewer.open[&key].overview_sidebar_open);
        assert!(app.pr_viewer.open[&key].sidebar_open);

        let _ = app.handle_pr_viewer(PrViewerMsg::ToggleOverviewSidebar(key.clone()));
        assert!(!app.pr_viewer.open[&key].overview_sidebar_open);
        assert!(app.pr_viewer.open[&key].sidebar_open);

        let _ = app.handle_pr_viewer(PrViewerMsg::ToggleOverviewSidebar(key.clone()));
        assert!(app.pr_viewer.open[&key].overview_sidebar_open);
    }
}
