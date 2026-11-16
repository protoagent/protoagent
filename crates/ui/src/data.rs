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
    /// memory_max профиля (с проектными наложениями), None = без лимита
    pub mem_max: Option<String>,
    /// профиль узнаёт session id (детект или назначение при запуске)
    pub detects: bool,
    /// умеет продолжить чужой разговор копией (шаблон `fork`)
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
    /// write it with `set_artifacts`, which keeps `artifacts_by_assign` in step
    pub artifacts: Vec<UiArtifact>,
    /// indices into `artifacts` by assignment id: rows ask for their session's PRs every frame
    pub artifacts_by_assign: HashMap<String, Vec<usize>>,
    /// пик памяти по заданию (КБ): максимум из stats.json и живого значения демона
    pub peaks: HashMap<String, u64>,
    /// CPU (мс) завершённых запусков задания из stats.json
    pub cpu_hist: HashMap<String, u64>,
    /// место на диске по заданию (байты): логи, артефакты, статистика, JSON
    pub data_bytes: HashMap<String, u64>,
    pub profiles: Vec<ProfileInfo>,
    /// разговоры из хранилищ агентов для этой папки, ещё не привязанные к
    /// заданию: (профиль, сессия) — их можно открыть (resume)
    pub history: Vec<(String, protoagent_core::detect::AgentSession)>,
    /// sessions the user closed: out of every list, reopened from History
    pub closed: Vec<Assignment>,
    /// заголовки разговоров, привязанных к заданиям: agent_session_id → title
    pub titles: HashMap<String, String>,
    /// session summaries by assignment id (`core::summary`)
    pub summaries: HashMap<String, protoagent_core::summary::Summary>,
    /// what headless pipeline steps reported at their end, by assignment id
    pub step_results: HashMap<String, protoagent_core::pipeline::StepResult>,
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
}

/// The run dir files of `runs` (`run_dir` is a path on this machine).
fn run_files(runs: &[protoagent_core::pipeline::Run]) -> HashMap<String, RunFiles> {
    use protoagent_core::pipeline::{run_dir, StepState};
    let read = |r, name: &str| std::fs::read_to_string(format!("{}/{name}", run_dir(r)));
    runs.iter()
        .map(|r| {
            let task = read(r, "task.md").unwrap_or_default();
            let at_gate = matches!(
                r.steps.get(r.cursor).map(|s| &s.state),
                Some(StepState::Gate { .. })
            );
            let handoff = at_gate
                .then(|| protoagent_ui_lib::pipeline_view::gate_handoff(r, r.cursor))
                .flatten()
                .and_then(|f| read(r, &f).ok())
                .map(|s| s.lines().take(40).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            let files = RunFiles {
                task: task.lines().next().unwrap_or_default().trim().to_string(),
                handoff,
            };
            (r.id.clone(), files)
        })
        .collect()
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
        self.artifacts = artifacts;
    }

    /// The artifacts of assignment `id`, without scanning the others.
    pub fn artifacts_of<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a UiArtifact> {
        // no index: `artifacts` was set directly; a scan is slow but still right
        let scan = self.artifacts_by_assign.is_empty() && !self.artifacts.is_empty();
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
        self.daemon_status.iter().find(|i| i.name == id)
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

/// Карточка проекта на Home / пункт рельса.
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
    let mut conn = d.connect();
    let health = match conn.as_mut() {
        Ok(c) => c.call(&protoagent_protocol::Request::Health),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    };
    let daemon_ok = health.is_ok();
    let health = health
        .ok()
        .and_then(|r| r.data)
        .and_then(|d| serde_json::from_value(d).ok());
    // the daemon is the one reader: down, the list stays empty and `daemon_ok` says why; up
    // but too old to know `projects`, `projects_error` does
    let (projects, projects_error) =
        match conn.and_then(|mut c| protoagent_core::client::daemon::projects(&mut c)) {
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

impl ProjectState {
    /// Session statuses pushed by the daemon; peaks only grow.
    pub fn set_sessions(&mut self, sessions: &std::sync::Arc<Vec<SessionInfo>>) {
        // the node's whole list: only this project's sessions get a peak, without a key per call
        for i in sessions.iter() {
            if let Some(p) = self.peaks.get_mut(&i.name) {
                *p = (*p).max(i.peak_kb);
            } else if self.assignments.iter().any(|a| a.id == i.name) {
                self.peaks.insert(i.name.clone(), i.peak_kb);
            }
        }
        self.daemon_status = std::sync::Arc::clone(sessions);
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
    let snap = d.connect().and_then(|mut c| {
        protoagent_core::client::daemon::project(&mut c, path, open, summarize)
    })?;
    Ok(state_from(d.node(), snap, d.node().is_local()))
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
    let (closed, assignments) = snap.assignments.into_iter().partition(shelved);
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
        profiles,
        history,
        titles: snap.titles,
        summaries: snap.summaries,
        step_results: snap.step_results,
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
        ..Default::default()
    };
    state.set_artifacts(snap.artifacts);
    state
}

/// Разговоры агентов в этой папке, которых нет среди заданий (свежие первыми).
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
        // профили-варианты одного агента смотрят в одно хранилище — без дублей
        .filter(|(_, s)| !linked.contains(s.id.as_str()) && seen.insert(s.id.clone()))
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.1.updated));
    out.truncate(30);
    out
}

// ——— время ———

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

/// Local time of unix seconds `t`: the offset comes from libc (`localtime_r`).
pub fn local_tm(t: i64) -> libc::tm {
    // SAFETY: libc::tm is plain integers (and a nullable pointer), all-zero is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers come from live locals; localtime_r is the thread-safe variant.
    unsafe { libc::localtime_r(&(t as libc::time_t), &mut tm) };
    tm
}

/// `10:42` local; empty for an unreadable time.
pub fn clock(rfc: &str) -> String {
    secs(rfc).map_or_else(String::new, |t| {
        let tm = local_tm(t);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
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
    // stable: equal keys keep load order
    out.sort_by_cached_key(|c| {
        let k = c.key();
        (
            !pinned.contains(&k),
            order.iter().position(|p| *p == k).unwrap_or(usize::MAX),
        )
    });
    out
}

/// Sessions of a project in the manual order: ids not in `order` (new ones) go first.
pub fn ordered<'a>(list: &'a [Assignment], order: Option<&Vec<String>>) -> Vec<&'a Assignment> {
    let mut v: Vec<&Assignment> = list.iter().collect();
    if let Some(ord) = order {
        v.sort_by_key(|a| ord.iter().position(|x| *x == a.id).map_or(0, |i| i + 1));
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
mod tests {
    use super::*;

    #[test]
    fn artifacts_of_uses_the_index_and_falls_back_to_a_scan() {
        let art = |assign: &str, url: &str| UiArtifact {
            assign: assign.into(),
            url: url.into(),
            ..Default::default()
        };
        let urls = |p: &ProjectState, id| {
            p.artifacts_of(id)
                .map(|x| x.url.clone())
                .collect::<Vec<_>>()
        };
        let list = vec![art("a", "1"), art("b", "2"), art("a", "3")];
        let mut p = ProjectState::default();
        p.set_artifacts(list.clone());
        assert_eq!(urls(&p, "a"), ["1", "3"]);
        assert_eq!(urls(&p, "b"), ["2"]);
        assert!(urls(&p, "c").is_empty());
        // set directly, without the index: same answer
        let direct = ProjectState {
            artifacts: list,
            ..Default::default()
        };
        assert_eq!(urls(&direct, "a"), ["1", "3"]);
        assert!(urls(&ProjectState::default(), "a").is_empty());
    }

    #[test]
    fn set_sessions_shares_one_list_and_keeps_peaks() {
        let list = std::sync::Arc::new(vec![SessionInfo {
            name: "a".into(),
            peak_kb: 7,
            ..Default::default()
        }]);
        let (mut p, mut q) = (ProjectState::default(), ProjectState::default());
        p.peaks.insert("a".into(), 9);
        q.assignments.push(protoagent_core::store::Assignment {
            id: "a".into(),
            ..Default::default()
        });
        let mut other = ProjectState::default();
        p.set_sessions(&list);
        q.set_sessions(&list);
        other.set_sessions(&list);
        assert!(
            other.peaks.is_empty(),
            "another project's session gets no peak"
        );
        assert!(
            std::sync::Arc::ptr_eq(&p.daemon_status, &list),
            "no copy per project"
        );
        assert!(std::sync::Arc::ptr_eq(&q.daemon_status, &list));
        assert_eq!((p.peaks["a"], q.peaks["a"]), (9, 7), "peaks only grow");
    }

    #[test]
    fn ago_is_compact() {
        assert_eq!(ago(&protoagent_protocol::now_rfc3339()), "now");
        assert_eq!(ago("not a time"), "—");
    }

    // the session_state table lives in protoagent_ui_lib::model
    #[test]
    fn running_counts_what_the_rows_show() {
        let a = |id: &str| Assignment {
            id: id.into(),
            ..Default::default()
        };
        let info = |name: &str, idle| SessionInfo {
            name: name.into(),
            status: protoagent_protocol::Status::Running,
            idle,
            ..Default::default()
        };
        let list = [a("busy"), a("between-turns"), a("gone")];
        let daemon = [info("busy", false), info("between-turns", true)];
        assert_eq!(count_state(&list, &daemon, SessionState::Running), 1);
        assert_eq!(count_state(&list, &daemon, SessionState::Done), 1);
        assert_eq!(count_state(&list, &daemon, SessionState::Stopped), 1);
    }

    #[test]
    fn dot_status_reads_the_daemon() {
        let a = Assignment {
            id: "a1".into(),
            ..Default::default()
        };
        let p = ProjectState {
            daemon_status: vec![SessionInfo {
                name: "a1".into(),
                status: protoagent_protocol::Status::Running,
                waiting_since: "2026-10-27T10:00:00Z".into(),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        };
        assert_eq!(p.dot_status(&a), SessionState::Waiting);
        let mut p = ProjectState {
            review: ["a1".to_string()].into(),
            ..p
        };
        assert_eq!(
            p.dot_status(&a),
            SessionState::Waiting,
            "a question beats a PR"
        );
        let s = &mut std::sync::Arc::make_mut(&mut p.daemon_status)[0];
        s.idle = true;
        s.waiting_since.clear();
        assert_eq!(
            p.dot_status(&a),
            SessionState::Ready,
            "a finished turn does not"
        );
    }

    #[test]
    fn a_closed_session_leaves_the_card() {
        let a = |id: &str, closed| Assignment {
            id: id.into(),
            closed,
            ..Default::default()
        };
        let moved = Assignment {
            moved_to: "mac".into(),
            ..a("moved", false)
        };
        let p = ProjectSummary {
            assignments: vec![a("open", false), a("shut", true), moved],
            ..Default::default()
        };
        let c = super::card(&NodeId::local(), p, &[]);
        let ids: Vec<&str> = c.assignments.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            (ids, c.total),
            (vec!["open"], 1),
            "a moved session leaves it too"
        );
    }

    fn card(path: &str, ids: &[&str]) -> HomeCard {
        HomeCard {
            path: path.into(),
            assignments: ids
                .iter()
                .map(|id| Assignment {
                    id: (*id).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn rail_order_pins_then_manual_then_new() {
        let cards = [
            card("/a", &[]),
            card("/b", &[]),
            card("/c", &[]),
            card("/d", &[]),
        ];
        // "/gone" was deleted: ignored; "/d" is unknown: last, after the manual order
        let order = ["/c", "/gone", "/b", "/a"].map(ProjectKey::local);
        let pinned = BTreeSet::from([ProjectKey::local("/a")]);
        let got: Vec<&str> = rail_order(&cards, &order, &pinned)
            .iter()
            .map(|c| c.path.as_str())
            .collect();
        assert_eq!(got, ["/a", "/c", "/b", "/d"]);
    }

    #[test]
    fn flat_sessions_numbers_include_collapsed_projects() {
        let cards = [card("/a", &["a1", "a2"]), card("/b", &["b1", "b2", "b3"])];
        let refs: Vec<&HomeCard> = cards.iter().collect();
        // /a is collapsed in the rail, yet its sessions keep numbers 1–2 so /b stays at 3–5;
        // b3 was dragged to the top of /b
        let order = HashMap::from([(
            ProjectKey::local("/b"),
            vec!["b3".into(), "b1".into(), "b2".into()],
        )]);
        let got: Vec<&str> = flat_sessions(&refs, &order)
            .iter()
            .map(|(_, a)| a.id.as_str())
            .collect();
        assert_eq!(got, ["a1", "a2", "b3", "b1", "b2"]);
    }
}
