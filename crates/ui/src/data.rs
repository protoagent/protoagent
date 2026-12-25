//! Screen data read from the daemon (projects, sessions, agent history) and time helpers.
//! Everything here blocks: it runs inside `Task::perform`.

use crate::{NodeId, ProjectKey};
use protoagent_core::project::ProjectSummary;
use protoagent_core::store::{Assignment, ProjectInfo};
use protoagent_core::time::secs;
use protoagent_protocol::SessionInfo;
pub use protoagent_ui_lib::model::{session_state, SessionState};
use std::collections::{BTreeSet, HashMap};

pub use protoagent_core::project::ProjectArtifact as UiArtifact;

#[derive(Debug, Clone)]
pub struct ProfileInfo {
    pub name: String,
    /// profile's memory_max (with project overrides), None = unlimited
    pub mem_max: Option<String>,
    /// profile resolves session id (detected or assigned at launch)
    pub detects: bool,
    /// can continue another conversation as a copy (`fork` template)
    pub forks: bool,
    /// offered in agent pickers (`profiles::pickable`)
    pub pickable: bool,
}

#[derive(Default, Clone, Debug)]
pub struct ProjectState {
    /// the node whose daemon serves it
    pub node: NodeId,
    pub path: String,
    pub info: ProjectInfo,
    pub assignments: Vec<Assignment>,
    /// the node's last pushed list, shared by its projects (`set_sessions`)
    pub daemon_status: std::sync::Arc<Vec<SessionInfo>>,
    /// `name -> index` into `daemon_status`, shared across every project of a node (`set_sessions`).
    pub session_index: std::sync::Arc<HashMap<String, usize>>,
    /// Length of `daemon_status` when `session_index` was built; guards against direct test mutations.
    pub session_index_len: usize,
    /// Weak handle to the `Arc<Vec<SessionInfo>>` that `session_index` indexes.
    pub session_index_src: std::sync::Weak<Vec<SessionInfo>>,
    /// write it with `set_artifacts`, which keeps `artifacts_by_assign` in step
    pub artifacts: Vec<UiArtifact>,
    /// indices into `artifacts` by assignment id: rows ask for their session's PRs every frame
    pub artifacts_by_assign: HashMap<String, Vec<usize>>,
    /// `artifacts.len()` when `artifacts_by_assign` was built: a different length means
    /// `artifacts` was written directly and the index is stale
    pub artifacts_indexed: usize,
    /// peak memory per assignment (KB): max of stats.json and the live daemon value
    pub peaks: HashMap<String, u64>,
    /// CPU (ms) of finished runs for the assignment from stats.json
    pub cpu_hist: HashMap<String, u64>,
    /// disk usage per assignment (bytes): logs, artifacts, stats, JSON
    pub data_bytes: HashMap<String, u64>,
    /// client-specific storage locations and sizes on disk, by assignment id
    pub storage: HashMap<String, Vec<protoagent_protocol::StorageEntry>>,
    pub profiles: Vec<ProfileInfo>,
    /// conversations from agent stores for this folder not yet linked to an
    /// assignment: (profile, session) — can be opened (resume)
    pub history: Vec<(String, protoagent_core::detect::AgentSession)>,
    /// sessions the user closed: out of every list, reopened from History
    pub closed: Vec<Assignment>,
    /// titles of conversations linked to assignments: agent_session_id → title
    pub titles: HashMap<String, String>,
    /// user turn counts of linked conversations: agent_session_id → turns
    pub turns: HashMap<String, u32>,
    /// session summaries by assignment id (`core::summary`)
    pub summaries: HashMap<String, protoagent_core::summary::Summary>,
    /// what headless pipeline steps reported at their end, by assignment id
    pub step_results: HashMap<String, protoagent_core::pipeline::StepResult>,
    /// slash commands, skills, and custom agents discovered from `.claude/` (project + user)
    pub commands: Vec<protoagent_core::project::ProjectCommand>,
    /// structured project/user agent configuration, skill bundles, hooks, MCP, integrations & refs
    pub config: protoagent_core::project_config::ProjectConfig,
    /// assignment ids with an open PR of their own (`App::gh`, all sessions)
    pub review: std::collections::HashSet<String>,
    pub roles: Vec<protoagent_core::roles::Role>,
    /// current branch of the sessions whose assignment records none, by assignment id
    pub branches: HashMap<String, String>,
    /// the project is inside a git work tree (new roles default to a worktree)
    pub git: bool,
    /// pipeline runs, newest first
    pub runs: Vec<protoagent_core::pipeline::Run>,
    /// `.protoagent/pipelines/*.toml` by file stem; `Err` is why the file was rejected
    pub pipelines: Vec<(String, Result<protoagent_core::pipeline::Pipeline, String>)>,
    /// modification time (ms) of the `pipelines` files, by file stem; empty from an older node
    pub pipeline_mtimes: HashMap<String, i64>,
    /// files of the runs' dirs, by run id; read on this machine only
    pub run_files: HashMap<String, RunFiles>,
}

/// What the run screen shows from a run's dir.
#[derive(Default, Clone, Debug)]
pub struct RunFiles {
    /// the first line of `task.md`
    pub task: String,
    /// at a gate: the first 40 lines of the handoff it asks about
    pub handoff: String,
    /// generated `summary.md` if present in the run dir
    pub summary: String,
    /// generated `retro.md` if present in the run dir
    pub retro: String,
    /// existing markdown/log files in the run dir: `(filename, absolute_path)`
    pub docs: Vec<(String, String)>,
}

/// Max bytes read from `summary.md` / `retro.md` into `ProjectState` per refresh.
const RUN_DOC_MAX_BYTES: u64 = 64 * 1024;
/// Max lines kept from `summary.md` / `retro.md` for inline preview.
const RUN_DOC_MAX_LINES: usize = 200;

/// Whether a file inside a run directory is a run document shown in `Docs`.
fn keep_run_doc(name: &str) -> bool {
    matches!(name, "task.md" | "summary.md" | "retro.md" | "pr-body.md")
        || (name.starts_with("handoff-") && name.ends_with(".md"))
}

/// Truncates raw run document bytes to [`RUN_DOC_MAX_BYTES`] and [`RUN_DOC_MAX_LINES`].
fn cap_run_doc(bytes: &[u8]) -> String {
    let bytes_truncated = bytes.len() as u64 > RUN_DOC_MAX_BYTES;
    let slice = if bytes_truncated {
        &bytes[..RUN_DOC_MAX_BYTES as usize]
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(slice);
    let mut lines = text.lines();
    let kept: Vec<&str> = lines.by_ref().take(RUN_DOC_MAX_LINES).collect();
    if bytes_truncated || lines.next().is_some() {
        format!("{}\n…(truncated)", kept.join("\n"))
    } else {
        kept.join("\n")
    }
}

fn read_capped(dir: &str, name: &str) -> String {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(format!("{dir}/{name}")) else {
        return String::new();
    };
    let mut buf = Vec::new();
    if file
        .take(RUN_DOC_MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
    {
        return String::new();
    }
    cap_run_doc(&buf)
}

/// The run dir files of `runs` (`run_dir` is a path on this machine).
fn run_files(runs: &[protoagent_core::pipeline::Run]) -> HashMap<String, RunFiles> {
    use protoagent_core::pipeline::{run_dir, StepState};
    let read = |dir: &str, name: &str| std::fs::read_to_string(format!("{dir}/{name}"));
    runs.iter()
        .map(|r| {
            let dir = run_dir(r);
            let task = read(&dir, "task.md").unwrap_or_default();
            let summary = read_capped(&dir, "summary.md");
            let retro = read_capped(&dir, "retro.md");
            let at_gate = matches!(
                r.steps.get(r.cursor).map(|s| &s.state),
                Some(StepState::Gate { .. })
            );
            let handoff = at_gate
                .then(|| protoagent_ui_lib::pipeline_view::gate_handoff(r, r.cursor))
                .flatten()
                .and_then(|f| read(&dir, &f).ok())
                .map(|s| s.lines().take(40).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            let mut docs = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if keep_run_doc(&name) && e.file_type().is_ok_and(|t| t.is_file()) {
                        docs.push((name, e.path().to_string_lossy().into_owned()));
                    }
                }
                docs.sort_by(|a, b| a.0.cmp(&b.0));
            }
            let files = RunFiles {
                task: task.lines().next().unwrap_or_default().trim().to_string(),
                handoff,
                summary,
                retro,
                docs,
            };
            (r.id.clone(), files)
        })
        .collect()
}

/// Max finished runs whose docs are fetched from a remote node per refresh.
const MAX_REMOTE_RUN_FILES: usize = 15;
/// Max file size fetched over the daemon RPC for inline run doc previews.
const REMOTE_DOC_MAX_FETCH: u64 = 512 * 1024;

/// Picks runs whose docs should be fetched remotely: all active runs plus the newest
/// [`MAX_REMOTE_RUN_FILES`] finished ones.
fn select_remote_runs(
    runs: &[protoagent_core::pipeline::Run],
) -> Vec<&protoagent_core::pipeline::Run> {
    use protoagent_core::pipeline::RunState;
    let (mut active, mut finished): (Vec<_>, Vec<_>) = runs
        .iter()
        .partition(|r| matches!(r.state, RunState::Running | RunState::Paused));
    finished.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    finished.truncate(MAX_REMOTE_RUN_FILES);
    active.extend(finished);
    active
}

/// Loads run documents for a remote node over one daemon connection (best-effort).
fn remote_run_files(
    d: &crate::Daemon,
    runs: &[protoagent_core::pipeline::Run],
) -> HashMap<String, RunFiles> {
    use protoagent_core::pipeline::{run_dir, StepState};
    use protoagent_protocol::FileKind;

    let selected = select_remote_runs(runs);
    if selected.is_empty() {
        return HashMap::new();
    }
    d.with_conn(|c| {
        let mut out = HashMap::new();
        for r in selected {
            let dir = run_dir(r);
            let listing = match c.list_files(&dir, 0, 200) {
                Ok(l) => l,
                Err(e) if protoagent_protocol::is_unknown_request(&e) => break,
                Err(_) => continue,
            };
            let mut entries: Vec<(String, String, u64)> = listing
                .entries
                .into_iter()
                .filter(|e| e.kind == FileKind::File && keep_run_doc(&e.name))
                .map(|e| (e.name, e.path, e.size))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));

            let read_doc = |c: &mut protoagent_protocol::client::Connection, name: &str| {
                let (_, path, size) = entries.iter().find(|(n, _, _)| n == name)?;
                if *size > REMOTE_DOC_MAX_FETCH {
                    return None;
                }
                let mut buf = Vec::new();
                c.read_file(path, &mut buf).ok()?;
                Some(buf)
            };

            let task = read_doc(c, "task.md")
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            let summary = read_doc(c, "summary.md")
                .map(|b| cap_run_doc(&b))
                .unwrap_or_default();
            let retro = read_doc(c, "retro.md")
                .map(|b| cap_run_doc(&b))
                .unwrap_or_default();
            let at_gate = matches!(
                r.steps.get(r.cursor).map(|s| &s.state),
                Some(StepState::Gate { .. })
            );
            let handoff = at_gate
                .then(|| protoagent_ui_lib::pipeline_view::gate_handoff(r, r.cursor))
                .flatten()
                .and_then(|f| read_doc(c, &f))
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .lines()
                        .take(40)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let docs = entries.into_iter().map(|(n, p, _)| (n, p)).collect();

            out.insert(
                r.id.clone(),
                RunFiles {
                    task,
                    handoff,
                    summary,
                    retro,
                    docs,
                },
            );
        }
        Ok(out)
    })
    .unwrap_or_default()
}

impl ProjectState {
    /// This project's key: its node and its path there.
    pub fn key(&self) -> ProjectKey {
        ProjectKey {
            node: self.node.clone(),
            path: self.path.clone(),
        }
    }
    /// Sets the artifacts and indexes them by assignment (`artifacts_of`).
    pub fn set_artifacts(&mut self, artifacts: Vec<UiArtifact>) {
        self.artifacts_by_assign.clear();
        for (i, x) in artifacts.iter().enumerate() {
            self.artifacts_by_assign
                .entry(x.assign.clone())
                .or_default()
                .push(i);
        }
        self.artifacts_indexed = artifacts.len();
        self.artifacts = artifacts;
    }

    /// The artifacts of assignment `id`, without scanning the others.
    pub fn artifacts_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a UiArtifact> {
        // stale index: `artifacts` was set or pushed to directly; a scan is slow but still right
        let scan = self.artifacts_indexed != self.artifacts.len();
        let indexed = (!scan)
            .then(|| self.artifacts_by_assign.get(id))
            .flatten()
            .into_iter()
            .flatten()
            .map(|&i| &self.artifacts[i]);
        let scanned = (self.artifacts.iter()).filter(move |x| scan && x.assign == id);
        indexed.chain(scanned)
    }

    /// One of the five session states for the status dot and the state word.
    pub fn dot_status(&self, a: &Assignment) -> SessionState {
        session_state(self.info_of(&a.id), self.review.contains(&a.id))
    }
    pub fn info_of(&self, id: &str) -> Option<&SessionInfo> {
        if self.session_index_len == self.daemon_status.len()
            && self.session_index_src.strong_count() > 0
            && std::ptr::eq(
                self.session_index_src.as_ptr(),
                std::sync::Arc::as_ptr(&self.daemon_status),
            )
        {
            return self
                .session_index
                .get(id)
                .and_then(|&i| self.daemon_status.get(i))
                .filter(|s| s.name == id);
        }
        self.daemon_status.iter().find(|i| i.name == id)
    }

    /// Resolved agent family for `a`, preferring the daemon's `SessionInfo::agent_kind` and
    /// falling back to `AgentKind::from_name(&a.agent)` when stopped or talking to an older daemon.
    pub fn resolved_kind(&self, a: &Assignment) -> protoagent_core::agent::AgentKind {
        self.info_of(&a.id)
            .and_then(|i| i.agent_kind)
            .unwrap_or_else(|| protoagent_core::agent::AgentKind::from_name(&a.agent))
    }
    /// The session of this role that is alive now.
    pub fn live_of(&self, role: &str) -> Option<&Assignment> {
        self.assignments.iter().find(|a| {
            a.role == role
                && self.info_of(&a.id).is_some_and(|i| {
                    matches!(
                        i.status,
                        protoagent_protocol::Status::Running
                            | protoagent_protocol::Status::Restarting
                    )
                })
        })
    }
    pub fn mem_max(&self, agent: &str) -> Option<&str> {
        self.profiles
            .iter()
            .find(|p| p.name == agent)
            .and_then(|p| p.mem_max.as_deref())
    }
}

/// Project card on Home / rail item.
#[derive(Debug, Clone, Default)]
pub struct HomeCard {
    /// the node whose daemon listed it
    pub node: NodeId,
    pub path: String,
    pub name: String,
    pub desc: String,
    pub general: bool,
    pub opened: String,
    pub running: usize,
    /// running sessions that wait for the user (counted in `running` too)
    pub waiting: usize,
    pub failed: usize,
    pub total: usize,
    /// closed or moved sessions in History
    pub history_count: usize,
    /// total on-disk bytes for this project's sessions
    pub disk_bytes: u64,
    /// project has `.protoagent/roles.json`, `agents.d/*.toml`, or `pipelines/*.toml`
    pub has_config: bool,
    /// project has `.env.proto` with at least one non-empty token
    pub has_tokens: bool,
    /// the project's sessions in store order (live status comes from the daemon watch)
    pub assignments: Vec<Assignment>,
}

#[derive(Debug, Clone, Default)]
pub struct HomeData {
    pub cards: Vec<HomeCard>,
    pub daemon_ok: bool,
    pub health: Option<protoagent_protocol::Health>,
    /// The daemon answers but cannot list projects (an old build): why the list is empty
    pub projects_error: Option<String>,
    /// the local daemon runs an older binary than the installed one (`Daemon::stale`)
    pub stale: bool,
}

impl HomeCard {
    /// The card's project, like `ProjectState::key`.
    pub fn key(&self) -> ProjectKey {
        ProjectKey {
            node: self.node.clone(),
            path: self.path.clone(),
        }
    }
}

impl HomeData {
    pub fn running(&self) -> usize {
        self.cards.iter().map(|c| c.running).sum()
    }
    pub fn waiting(&self) -> usize {
        self.cards.iter().map(|c| c.waiting).sum()
    }
    pub fn failed(&self) -> usize {
        self.cards.iter().map(|c| c.failed).sum()
    }
    pub fn total(&self) -> usize {
        self.cards.iter().map(|c| c.total).sum()
    }
}

/// General's path under the env's home: the one the daemon the UI connects to serves.
pub fn general_path() -> String {
    protoagent_core::project::general_path(crate::home())
}

/// General + recent projects with status counters, read by the daemon.
/// `daemon` — the last session list pushed by the daemon watch.
pub fn load_home(d: &crate::Daemon, daemon: &[SessionInfo]) -> HomeData {
    let mut daemon_ok = false;
    let mut health: Option<protoagent_protocol::Health> = None;
    let res = d.with_conn_retry(|c| {
        let h = c.call(&protoagent_protocol::Request::Health)?;
        daemon_ok = true;
        health = h.data.and_then(|d| serde_json::from_value(d).ok());
        protoagent_core::client::daemon::projects(c)
    });
    // the daemon is the one reader: down, the list stays empty and `daemon_ok` says why; up
    // but too old to know `projects`, `projects_error` does
    let (projects, projects_error) = match res {
        Ok(p) => (p, None),
        Err(e) => (Vec::new(), daemon_ok.then(|| format!("{e:#}"))),
    };
    HomeData {
        cards: projects
            .into_iter()
            .map(|p| card(d.node(), p, daemon))
            .collect(),
        daemon_ok,
        health,
        projects_error,
        stale: d.stale(),
    }
}

/// Out of the lists, in History: closed by the user, or moved to another node.
fn shelved(a: &Assignment) -> bool {
    a.closed || !a.moved_to.is_empty()
}

pub(crate) fn card(node: &NodeId, p: ProjectSummary, daemon: &[SessionInfo]) -> HomeCard {
    let history_count = p.assignments.iter().filter(|a| shelved(a)).count();
    let list: Vec<Assignment> = p.assignments.into_iter().filter(|a| !shelved(a)).collect();
    let statuses: Vec<String> = list.iter().map(|a| a.effective_status(daemon)).collect();
    let in_state = |s| count_state(&list, daemon, s);
    HomeCard {
        node: node.clone(),
        opened: if p.general {
            "".into()
        } else {
            rel_time(&p.last_opened)
        },
        path: p.path,
        name: p.name,
        desc: p.description,
        general: p.general,
        running: in_state(SessionState::Running),
        waiting: in_state(SessionState::Waiting),
        failed: statuses
            .iter()
            .filter(|s| protoagent_ui_lib::theme::is_failed(s))
            .count(),
        total: list.len(),
        history_count,
        disk_bytes: p.disk_bytes,
        has_config: p.has_config,
        has_tokens: p.has_tokens,
        assignments: list,
    }
}

/// Sessions in state `s`, as their rows show it: an alive agent between turns is not running.
fn count_state(list: &[Assignment], daemon: &[SessionInfo], s: SessionState) -> usize {
    list.iter()
        .filter(|a| session_state(daemon.iter().find(|i| i.name == a.id), false) == s)
        .count()
}

/// Opening a project: validates it, moves it to the top of the recents, reads it.
pub fn open_project(
    d: &crate::Daemon,
    path: &str,
    summarize: bool,
) -> anyhow::Result<ProjectState> {
    load_state(d, path, true, summarize)
}

/// Builds a `name -> index` map for O(1) lookups into a node's `daemon_status` list.
/// Preserves first-match semantics if duplicate names ever appear.
pub fn index_sessions(sessions: &[SessionInfo]) -> std::sync::Arc<HashMap<String, usize>> {
    let mut index = HashMap::with_capacity(sessions.len());
    for (i, s) in sessions.iter().enumerate() {
        index.entry(s.name.clone()).or_insert(i);
    }
    std::sync::Arc::new(index)
}

impl ProjectState {
    /// Session statuses pushed by the daemon; peaks only grow.
    pub fn set_sessions(&mut self, sessions: &std::sync::Arc<Vec<SessionInfo>>) {
        let index = index_sessions(sessions);
        self.set_sessions_with_index(sessions, &index);
    }

    /// Like [`set_sessions`](Self::set_sessions), reusing a prebuilt node-wide `index`.
    pub fn set_sessions_with_index(
        &mut self,
        sessions: &std::sync::Arc<Vec<SessionInfo>>,
        index: &std::sync::Arc<HashMap<String, usize>>,
    ) {
        // Update existing peaks first so steady-state pushes never clone assignment IDs.
        if !self.peaks.is_empty() {
            for (name, peak) in &mut self.peaks {
                if let Some(i) = index.get(name).and_then(|&idx| sessions.get(idx)) {
                    *peak = (*peak).max(i.peak_kb);
                }
            }
        }
        if !self.assignments.is_empty() {
            for a in &self.assignments {
                if !self.peaks.contains_key(&a.id) {
                    if let Some(i) = index.get(&a.id).and_then(|&idx| sessions.get(idx)) {
                        self.peaks.insert(a.id.clone(), i.peak_kb);
                    }
                }
            }
        }
        self.daemon_status = std::sync::Arc::clone(sessions);
        self.session_index = std::sync::Arc::clone(index);
        self.session_index_len = sessions.len();
        self.session_index_src = std::sync::Arc::downgrade(sessions);
    }
}

pub fn refresh_state(
    d: &crate::Daemon,
    path: &str,
    summarize: bool,
) -> anyhow::Result<ProjectState> {
    load_state(d, path, false, summarize)
}

/// The project as the daemon reads it (branches too); agent history is still read here.
/// `summarize`: the node may make the due session summaries (`Prefs::summaries`).
fn load_state(
    d: &crate::Daemon,
    path: &str,
    open: bool,
    summarize: bool,
) -> anyhow::Result<ProjectState> {
    let snap =
        d.with_conn_retry(|c| protoagent_core::client::daemon::project(c, path, open, summarize))?;
    let mut state = state_from(d.node(), snap, d.node().is_local());
    if !d.node().is_local() && !state.runs.is_empty() {
        state.run_files = remote_run_files(d, &state.runs);
    }
    Ok(state)
}

/// The state of a project the daemon sent. `local_files`: also read this machine's agent
/// history and run files (false for a node, and for a recorded snapshot).
pub(crate) fn state_from(
    node: &NodeId,
    snap: protoagent_core::project::ProjectSnapshot,
    local_files: bool,
) -> ProjectState {
    // agent stores are files of this machine: a node's history is not read from here
    let history = if local_files {
        agent_history(&snap.profiles, &snap.path, &snap.assignments)
    } else {
        Default::default()
    };
    let profiles = snap
        .profiles
        .into_iter()
        .map(|p| ProfileInfo {
            detects: p.detect.kind != protoagent_core::profiles::DetectKind::None
                || p.launch.contains("{session_id}"),
            forks: !p.fork.is_empty(),
            pickable: protoagent_core::profiles::pickable(&p),
            mem_max: p
                .budgets
                .memory_max
                .filter(|m| protoagent_core::budgets::parse_size(m).is_some()),
            name: p.name,
        })
        .collect();
    let (mut closed, assignments): (Vec<_>, Vec<_>) =
        snap.assignments.into_iter().partition(shelved);
    closed.sort_by_key(|a| std::cmp::Reverse(secs(&a.updated_at).unwrap_or(0)));
    let mut state = ProjectState {
        node: node.clone(),
        path: snap.path,
        info: snap.info,
        assignments,
        closed,
        daemon_status: Default::default(), // filled from the daemon watch (`set_sessions`)
        peaks: snap.peaks,
        cpu_hist: snap.cpu_hist,
        data_bytes: snap.data_bytes,
        storage: snap.storage,
        profiles,
        history,
        titles: snap.titles,
        turns: snap.turns,
        summaries: snap.summaries,
        step_results: snap.step_results,
        commands: snap.commands,
        config: snap.config,
        review: Default::default(),
        roles: snap.roles,
        branches: snap.branches,
        git: snap.git,
        run_files: if local_files {
            run_files(&snap.runs)
        } else {
            Default::default()
        },
        runs: snap.runs,
        pipelines: snap.pipelines,
        pipeline_mtimes: snap.pipeline_mtimes,
        ..Default::default()
    };
    state.set_artifacts(snap.artifacts);
    state
}

/// Agent conversations in this folder not present among assignments (newest first).
fn agent_history(
    profiles: &[protoagent_core::profiles::Profile],
    workdir: &str,
    assignments: &[Assignment],
) -> Vec<(String, protoagent_core::detect::AgentSession)> {
    let linked: std::collections::HashSet<&str> = assignments
        .iter()
        .map(|a| a.agent_session_id.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<_> = profiles
        .iter()
        .filter(|p| p.detect.kind != protoagent_core::profiles::DetectKind::None)
        .flat_map(|p| {
            protoagent_core::detect::list_sessions(p, workdir)
                .into_iter()
                .map(|s| (p.name.clone(), s))
        })
        // profile variants of the same agent point to the same store — deduplicate
        .filter(|(_, s)| !linked.contains(s.id.as_str()) && seen.insert(s.id.clone()))
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.1.updated));
    out.truncate(30);
    out
}

// ——— time ———

#[cfg(test)]
thread_local! {
    /// A fixed "now" for snapshot tests: relative times stay the same between runs.
    pub static NOW: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

pub fn now_secs() -> i64 {
    #[cfg(test)]
    if let Some(t) = NOW.with(|n| n.get()) {
        return t;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Local `(hour, minute, second)` of unix seconds `t`.
pub fn local_hms(t: i64) -> (i32, i32, i32) {
    protoagent_sys::local_hms(t)
}

/// `10:42` local; empty for an unreadable time.
pub fn clock(rfc: &str) -> String {
    secs(rfc).map_or_else(String::new, |t| {
        let (h, m, _) = local_hms(t);
        format!("{h:02}:{m:02}")
    })
}

/// «now» / «5 min ago» / «2 h ago» / «yesterday» / «3 days ago».
pub fn rel_time(rfc: &str) -> String {
    match secs(rfc) {
        Some(t) => rel_secs(t),
        None => "—".into(),
    }
}

/// Compact age for narrow columns and rows: "now", "5m", "3h", "2d".
pub fn ago(rfc: &str) -> String {
    let Some(t) = secs(rfc) else {
        return "—".into();
    };
    match (now_secs() - t).max(0) {
        0..=59 => "now".into(),
        d @ 60..=3599 => format!("{}m", d / 60),
        d @ 3600..=86_399 => format!("{}h", d / 3600),
        d => format!("{}d", d / 86_400),
    }
}

pub fn rel_secs(t: i64) -> String {
    let d = (now_secs() - t).max(0);
    match d {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days ago", d / 86_400),
    }
}

/// Rail/Home project order: pinned first, then the manual order, then projects not in it
/// (in load order). Paths in `order` that no longer exist are skipped.
pub fn rail_order<'a>(
    cards: impl IntoIterator<Item = &'a HomeCard>,
    order: &[ProjectKey],
    pinned: &BTreeSet<ProjectKey>,
) -> Vec<&'a HomeCard> {
    let mut out: Vec<&HomeCard> = cards.into_iter().collect();
    if out.len() <= 1 || (order.is_empty() && pinned.is_empty()) {
        return out;
    }
    let mut rank: HashMap<&ProjectKey, usize> = HashMap::with_capacity(order.len());
    for (i, p) in order.iter().enumerate() {
        rank.entry(p).or_insert(i);
    }
    // stable: equal keys keep load order
    out.sort_by_cached_key(|c| {
        let k = c.key();
        (
            !pinned.contains(&k),
            rank.get(&k).copied().unwrap_or(usize::MAX),
        )
    });
    out
}

/// Sessions of a project in the manual order: ids not in `order` (new ones) go first.
pub fn ordered<'a>(list: &'a [Assignment], order: Option<&Vec<String>>) -> Vec<&'a Assignment> {
    let mut v: Vec<&Assignment> = list.iter().collect();
    if let Some(ord) = order.filter(|o| !o.is_empty()) {
        let mut rank: HashMap<&str, usize> = HashMap::with_capacity(ord.len());
        for (i, id) in ord.iter().enumerate() {
            rank.entry(id.as_str()).or_insert(i + 1);
        }
        v.sort_by_key(|a| rank.get(a.id.as_str()).copied().unwrap_or(0));
    }
    v
}

/// Every session in rail tree order, collapsed projects included, so Ctrl+N numbers stay
/// stable when a project is folded. Used by Ctrl 1–9, Alt ↑↓ and the rail numbers.
pub fn flat_sessions<'a>(
    cards: &[&'a HomeCard],
    order: &HashMap<ProjectKey, Vec<String>>,
) -> Vec<(&'a HomeCard, &'a Assignment)> {
    cards
        .iter()
        .flat_map(|c| {
            ordered(&c.assignments, order.get(&c.key()))
                .into_iter()
                .map(move |a| (*c, a))
        })
        .collect()
}

#[cfg(test)]
#[path = "data_tests.rs"]
mod tests;
