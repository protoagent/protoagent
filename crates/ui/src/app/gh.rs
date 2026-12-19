//! GitHub status of every session (own branch + PR/issue artifacts) and the "has a PR in
//! review" set that makes the `review` state reachable. Each node's daemon polls GitHub with
//! its own token (`Request::Github`); this asks every node each tick and keeps the answer in
//! its `NodeView`. With no daemon the views keep the last answer and show the daemon-down
//! state. Work runs off the UI thread.

use crate::data::UiArtifact;
use crate::*;
use protoagent_core::github::{self, Cache, Problem, Rate, Status, Target};
use protoagent_core::linear;
use protoagent_protocol::{GithubHead, LinearItem};
use std::collections::{BTreeMap, HashSet, VecDeque};

const GITHUB_CACHE_MAX: usize = 512;
const GITHUB_REMOTES_MAX: usize = 128;
const LINEAR_ENTRIES_MAX: usize = 256;
const GITHUB_FOCUSED_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const GITHUB_BG_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(120);
const LINEAR_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// What the views read: the cache, who we are, and why GitHub may be unavailable.
#[derive(Default)]
pub struct Gh {
    pub cache: Cache,
    cache_lru: VecDeque<String>,
    /// whose token answers on the node
    pub viewer: Option<github::Viewer>,
    /// the last failure (connect or fetch); None = fine or still connecting
    pub problem: Option<Problem>,
    pub rate: Option<Rate>,
    /// assignment ids with an open PR of their own (feeds `session_state`)
    pub review: HashSet<String>,
    /// one request in flight at most
    busy: bool,
    /// GitHub (owner, repo) of a session's cwd; None = not a GitHub checkout
    remotes: HashMap<String, Option<(String, String)>>,
    remotes_lru: VecDeque<String>,
    /// last poll timestamp and revision/target state to suppress idle remote polling
    pub(crate) last_polled: Option<std::time::Instant>,
    pub(crate) last_rev: Option<u64>,
    pub(crate) last_targets_hash: u64,
}

/// Linear issue status of a node: what its daemon answered to `linear`.
#[derive(Default)]
pub struct Linear {
    /// by issue URL
    pub entries: BTreeMap<String, linear::Entry>,
    entries_lru: VecDeque<String>,
    /// one request in flight at most
    busy: bool,
    /// last poll timestamp and revision/item state to suppress idle remote polling
    pub(crate) last_polled: Option<std::time::Instant>,
    pub(crate) last_rev: Option<u64>,
    pub(crate) last_items_hash: u64,
}

impl Linear {
    pub(crate) fn reset_poll_state(&mut self) {
        self.last_polled = None;
        self.last_rev = None;
        self.last_items_hash = 0;
    }

    #[cfg(test)]
    pub(crate) fn busy_for_test(&self) -> bool {
        self.busy
    }
}

/// Title of the "no PR data" block: a missing token is not a network failure.
pub fn gh_problem_title(p: &Problem) -> &'static str {
    match p {
        Problem::Unreachable(_) => "GitHub is unreachable",
        _ => "GitHub is not connected",
    }
}

impl Gh {
    pub(crate) fn reset_poll_state(&mut self) {
        self.last_polled = None;
        self.last_rev = None;
        self.last_targets_hash = 0;
    }

    #[cfg(test)]
    pub(crate) fn busy_for_test(&self) -> bool {
        self.busy
    }

    /// "@login via gh CLI", the problem, or "connecting…": a line for the views.
    pub fn status_line(&self) -> String {
        match (&self.problem, &self.viewer) {
            (Some(p), _) => format!("GitHub {p}"),
            (None, Some(c)) => {
                let left = self.rate.as_ref().map_or(String::new(), |r| {
                    format!(" · {} API points left", r.remaining)
                });
                format!("GitHub @{} via {}{left}", c.login, c.source)
            }
            (None, None) => "GitHub connecting…".into(),
        }
    }

    pub fn login(&self) -> &str {
        self.viewer.as_ref().map_or("", |c| c.login.as_str())
    }

    fn head(&self, a: &Assignment) -> Option<Target> {
        let (owner, repo) = self.remotes.get(a.cwd())?.clone()?;
        (!a.branch.is_empty()).then(|| Target::Head {
            owner,
            repo,
            branch: a.branch.clone(),
        })
    }
}

/// Deduplicates borrowed PR URLs without allocating for the common ≤4 URL case, promoting to a
/// `HashSet` once a session carries more than 4 distinct PRs.
enum SeenUrls<'a> {
    Small { buf: [&'a str; 4], len: usize },
    Set(HashSet<&'a str>),
}

impl Default for SeenUrls<'_> {
    fn default() -> Self {
        Self::Small {
            buf: [""; 4],
            len: 0,
        }
    }
}

impl<'a> SeenUrls<'a> {
    fn insert(&mut self, url: &'a str) -> bool {
        match self {
            Self::Set(set) => set.insert(url),
            Self::Small { buf, len } => {
                if buf[..*len].contains(&url) {
                    return false;
                }
                if *len < buf.len() {
                    buf[*len] = url;
                    *len += 1;
                } else {
                    let mut set: HashSet<&'a str> = buf.iter().copied().collect();
                    set.insert(url);
                    *self = Self::Set(set);
                }
                true
            }
        }
    }
}

impl App {
    /// GitHub as `node` sees it.
    pub fn gh(&self, node: &NodeId) -> &Gh {
        &self.node(node).gh
    }

    /// Status of a PR / issue artifact on `node`: None = not fetched yet, Some(None) = failed.
    pub fn gh_status(&self, node: &NodeId, url: &str) -> Option<Option<&Status>> {
        let e = self.gh(node).cache.get(url)?;
        Some(e.prs.first().filter(|_| e.error.is_empty()))
    }

    /// GitHub says this PR / issue doesn't exist: junk parsed from text, not an artifact.
    pub fn gh_missing(&self, node: &NodeId, url: &str) -> bool {
        self.gh(node)
            .cache
            .get(url)
            .is_some_and(github::Entry::missing)
    }

    /// Artifacts of session `id` in the projects of `node` opened in this window.
    fn node_artifacts<'a>(
        &'a self,
        node: &'a NodeId,
        id: &'a str,
    ) -> impl Iterator<Item = &'a UiArtifact> {
        (self.states.iter())
            .filter(move |(k, _)| k.node == *node)
            .flat_map(move |(_, p)| p.artifacts_of(id))
    }

    /// Loaded `ProjectState` for assignment `a` on `node` when `a.workdir` is populated.
    fn state_for<'a>(&'a self, node: &'a NodeId, a: &'a Assignment) -> Option<&'a ProjectState> {
        if a.workdir.is_empty() {
            return None;
        }
        let key = ProjectKey {
            node: node.clone(),
            path: a.workdir.clone(),
        };
        self.states.get(&key)
    }

    /// Calls `f` for each artifact of `a` on `node` without allocating a `Vec`.
    fn for_each_artifact(
        &self,
        node: &NodeId,
        a: &Assignment,
        state: Option<&ProjectState>,
        mut f: impl FnMut(&UiArtifact),
    ) {
        if let Some(p) = state {
            for x in p.artifacts_of(&a.id) {
                f(x);
            }
        } else {
            for x in self.node_artifacts(node, &a.id) {
                f(x);
            }
        }
    }

    /// `github::classify` with what the artifacts of session `a` (of `node`) know about `s`.
    pub fn pr_class(&self, node: &NodeId, a: &Assignment, s: &Status) -> github::Class {
        let state = self.state_for(node, a);
        let mut created = false;
        self.for_each_artifact(node, a, state, |x| {
            if x.created && x.url == s.url {
                created = true;
            }
        });
        let login = self.gh(node).login();
        github::classify(s, login, &a.branch, &a.created_at, created)
    }

    /// The PRs of session `a` of `node`: opened from its branch, then its PR artifacts and its
    /// `/issues/N` links that GitHub resolves to a PR; each PR once.
    pub fn session_prs(&self, node: &NodeId, a: &Assignment) -> Vec<&Status> {
        let gh = self.gh(node);
        if gh.cache.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<&Status> = Vec::new();
        let mut seen = SeenUrls::default();
        let mut collect = |key: &str| {
            for st in gh.cache.get(key).map(|e| &e.prs[..]).unwrap_or_default() {
                // an issue key also caches a real issue: only a PR's url has /pull/
                if is_pr_url(&st.url) && seen.insert(st.url.as_str()) {
                    out.push(st);
                }
            }
        };
        if let Some(head) = gh.head(a).map(|t| t.key()) {
            collect(&head);
        }
        let state = self.state_for(node, a);
        self.for_each_artifact(node, a, state, |x| {
            if x.kind == "pr" || x.kind == "issue" {
                collect(x.url.as_str());
            }
        });
        out
    }

    /// The own open PR of session `a` of `node`: authored from its branch, neither merged nor
    /// closed.
    pub fn own_pr(&self, node: &NodeId, a: &Assignment) -> Option<&Status> {
        let gh = self.gh(node);
        if gh.cache.is_empty() {
            return None;
        }
        let login = gh.login();
        let state = self.state_for(node, a);
        let is_created = |url: &str| {
            let mut created = false;
            self.for_each_artifact(node, a, state, |x| {
                if x.created && x.url == url {
                    created = true;
                }
            });
            created
        };
        let mut seen = SeenUrls::default();
        let mut check = |key: &str| -> Option<&Status> {
            for st in gh.cache.get(key).map(|e| &e.prs[..]).unwrap_or_default() {
                if !is_pr_url(&st.url) || !seen.insert(st.url.as_str()) {
                    continue;
                }
                let c = github::classify(st, login, &a.branch, &a.created_at, is_created(&st.url));
                if c.relation == github::Relation::Authored
                    && !matches!(c.group, github::Group::Merged | github::Group::Closed)
                {
                    return Some(st);
                }
            }
            None
        };
        if let Some(head) = gh.head(a).map(|t| t.key()) {
            if let Some(st) = check(&head) {
                return Some(st);
            }
        }
        let mut found = None;
        self.for_each_artifact(node, a, state, |x| {
            if found.is_none() && (x.kind == "pr" || x.kind == "issue") {
                found = check(x.url.as_str());
            }
        });
        found
    }

    fn all_assignments(&self, node: &NodeId) -> impl Iterator<Item = &Assignment> {
        self.node(node)
            .home
            .cards
            .iter()
            .flat_map(|c| &c.assignments)
    }

    /// Recomputes `gh.review` of `node`: sessions with an open (not draft) PR from their own
    /// branch.
    fn gh_review(&mut self, node: &NodeId) {
        let review: HashSet<String> = self
            .all_assignments(node)
            .filter(|a| {
                self.session_prs(node, a).iter().any(|s| {
                    s.state == github::State::Open
                        && self.pr_class(node, a, s).relation == github::Relation::Authored
                })
            })
            .map(|a| a.id.clone())
            .collect();
        if let Some(n) = self.nodes.get_mut(node) {
            n.gh.review = review;
        }
    }

    /// Called on every tick: asks each node for what this window shows of it; the node
    /// refreshes what is due. Never more than one request in flight per node.
    pub(crate) fn gh_poll(&mut self) -> Task<Msg> {
        let ids: Vec<NodeId> = self.nodes.keys().cloned().collect();
        Task::batch(
            ids.iter()
                .flat_map(|id| [self.gh_poll_node(id), self.linear_poll_node(id)])
                .collect::<Vec<_>>(),
        )
    }

    pub(crate) fn gh_poll_node(&mut self, node: &NodeId) -> Task<Msg> {
        if !self.node_live(node) || self.gh(node).busy {
            return Task::none();
        }
        let heads: Vec<GithubHead> = self
            .all_assignments(node)
            .filter(|a| !a.branch.is_empty())
            .map(|a| GithubHead {
                cwd: a.cwd().to_string(),
                branch: a.branch.clone(),
            })
            .collect();
        // shortcut: artifacts only of projects opened in this window (`states`); loading
        // every project's artifacts belongs to the Today screen (stage 10)
        let mut urls: Vec<String> = (self.states.iter())
            .filter(|(k, _)| k.node == *node)
            .flat_map(|(_, p)| &p.artifacts)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone())
            .collect();
        urls.sort();
        urls.dedup();
        let focused = self.window_focused;
        let targets_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            urls.hash(&mut h);
            for head in &heads {
                head.cwd.hash(&mut h);
                head.branch.hash(&mut h);
            }
            h.finish()
        };
        let Some(n) = self.nodes.get_mut(node) else {
            return Task::none();
        };
        let github_rev = n.revisions.github_rev;
        let interval = if focused {
            GITHUB_FOCUSED_POLL_INTERVAL
        } else {
            GITHUB_BG_POLL_INTERVAL
        };
        if let Some(last) = n.gh.last_polled {
            if n.gh.last_rev == github_rev && n.gh.last_targets_hash == targets_hash {
                let empty_targets = urls.is_empty() && heads.is_empty();
                let settled = n.gh.viewer.is_some() || n.gh.problem.is_some();
                if (empty_targets && settled) || (github_rev.is_some() && last.elapsed() < interval)
                {
                    return Task::none();
                }
            }
        }
        n.gh.busy = true;
        n.gh.last_polled = Some(std::time::Instant::now());
        n.gh.last_rev = github_rev;
        n.gh.last_targets_hash = targets_hash;
        let (d, node) = (Daemon::for_node(node), node.clone());
        perform(
            move || {
                d.with_conn(|c| protoagent_core::client::daemon::github(c, urls, heads, focused))
                    .map_err(|e| format!("{e:#}"))
            },
            move |r| Msg::GhNode(node, Box::new(r)),
        )
    }

    /// Asks `node` for the Linear issues linked from its projects opened in this window, each
    /// with its project's dir (where the key lives).
    pub(crate) fn linear_poll_node(&mut self, node: &NodeId) -> Task<Msg> {
        if !self.node_live(node) {
            return Task::none();
        }
        let mut items: Vec<LinearItem> = (self.states.iter())
            .filter(|(k, _)| k.node == *node)
            .flat_map(|(k, p)| p.artifacts.iter().map(move |x| (k, x)))
            .filter(|(_, x)| linear::issue_id(&x.url).is_some())
            .map(|(k, x)| LinearItem {
                dir: k.path.clone(),
                url: x.url.clone(),
            })
            .collect();
        items.sort_by(|a, b| (&a.dir, &a.url).cmp(&(&b.dir, &b.url)));
        items.dedup_by(|a, b| a.dir == b.dir && a.url == b.url);
        let items_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for item in &items {
                item.dir.hash(&mut h);
                item.url.hash(&mut h);
            }
            h.finish()
        };
        let Some(n) = self.nodes.get_mut(node) else {
            return Task::none();
        };
        if items.is_empty() || n.linear.busy {
            return Task::none();
        }
        let linear_rev = n.revisions.linear_rev;
        if let Some(last) = n.linear.last_polled {
            if n.linear.last_rev == linear_rev
                && n.linear.last_items_hash == items_hash
                && linear_rev.is_some()
                && last.elapsed() < LINEAR_POLL_INTERVAL
            {
                return Task::none();
            }
        }
        n.linear.busy = true;
        n.linear.last_polled = Some(std::time::Instant::now());
        n.linear.last_rev = linear_rev;
        n.linear.last_items_hash = items_hash;
        let (d, node) = (Daemon::for_node(node), node.clone());
        perform(
            move || {
                d.with_conn(|c| protoagent_core::client::daemon::linear(c, items))
                    .map_err(|e| format!("{e:#}"))
            },
            move |r| Msg::LinearNode(node, Box::new(r)),
        )
    }

    /// A node's answer to `linear`, `Msg::LinearNode`. Err: no daemon; the last answer stays.
    pub(crate) fn handle_linear(
        &mut self,
        node: NodeId,
        r: Result<linear::View, String>,
    ) -> Task<Msg> {
        let Some(n) = self.nodes.get_mut(&node) else {
            return Task::none();
        };
        n.linear.busy = false;
        if let Ok(v) = r {
            for (k, val) in v.entries {
                n.linear.entries_lru.retain(|x| x != &k);
                n.linear.entries_lru.push_back(k.clone());
                n.linear.entries.insert(k, val);
            }
            while n.linear.entries.len() > LINEAR_ENTRIES_MAX {
                let Some(old) = n.linear.entries_lru.pop_front() else {
                    break;
                };
                n.linear.entries.remove(&old);
            }
        }
        Task::none()
    }

    /// A node's answer to `github`, `Msg::GhNode`.
    pub(crate) fn handle_gh(&mut self, node: NodeId, r: Result<github::View, String>) -> Task<Msg> {
        let Some(n) = self.nodes.get_mut(&node) else {
            return Task::none();
        };
        let gh = &mut n.gh;
        gh.busy = false;
        // Err: no daemon; the views show that, the last answer stays
        if let Ok(v) = r {
            for (k, val) in v.entries {
                gh.cache_lru.retain(|x| x != &k);
                gh.cache_lru.push_back(k.clone());
                gh.cache.insert(k, val);
            }
            while gh.cache.len() > GITHUB_CACHE_MAX {
                let Some(old) = gh.cache_lru.pop_front() else {
                    break;
                };
                gh.cache.remove(&old);
            }
            for (k, val) in v.remotes {
                gh.remotes_lru.retain(|x| x != &k);
                gh.remotes_lru.push_back(k.clone());
                gh.remotes.insert(k, val);
            }
            while gh.remotes.len() > GITHUB_REMOTES_MAX {
                let Some(old) = gh.remotes_lru.pop_front() else {
                    break;
                };
                gh.remotes.remove(&old);
            }
            gh.viewer = v.viewer;
            gh.problem = v.problem;
            gh.rate = v.rate;
            self.gh_review(&node);
        }
        Task::none()
    }
}

fn is_pr_url(url: &str) -> bool {
    url.contains("/pull/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::ProjectState;
    use github::State;

    fn pr(number: u64, head: &str, state: State) -> Status {
        Status {
            state,
            checks: None,
            review: None,
            title: String::new(),
            approvals: 0,
            changes: 0,
            number,
            url: format!("https://github.com/o/r/pull/{number}"),
            head_ref: head.into(),
            author: String::new(),
            additions: 0,
            deletions: 0,
            updated_at: String::new(),
            created_at: String::new(),
            comments: 0,
            review_requests: vec![],
            reviews: vec![],
            last_commit: String::new(),
            mergeable: String::new(),
            state_reason: String::new(),
        }
    }

    #[test]
    fn own_pr_skips_viewed_merged_and_closed() {
        let mut app = App::default();
        let mut p = ProjectState::default();
        for s in [
            pr(1, "other", State::Open),
            pr(2, "mine", State::Merged),
            pr(3, "mine", State::Closed),
            pr(4, "mine", State::Open),
        ] {
            p.artifacts.push(UiArtifact {
                assign: "a".into(),
                kind: "pr".into(),
                text: String::new(),
                url: s.url.clone(),
                count: 1,
                created: false,
                proven: false,
            });
            let e = github::Entry {
                fetched_at: 1,
                prs: vec![s.clone()],
                error: String::new(),
            };
            app.local_node().gh.cache.insert(s.url, e);
        }
        app.states.insert(ProjectKey::local("/p"), p);
        let a = Assignment {
            id: "a".into(),
            branch: "mine".into(),
            ..Default::default()
        };
        let local = NodeId::local();
        assert_eq!(app.own_pr(&local, &a).map(|s| s.number), Some(4));
        let other = NodeId::new("box");
        assert!(
            app.own_pr(&other, &a).is_none(),
            "PRs of another node's session"
        );
    }

    #[test]
    fn an_issue_link_of_a_pr_is_a_session_pr_and_a_real_issue_is_not() {
        let mut app = App::default();
        let mut p = ProjectState::default();
        let mut issue = pr(9, "", State::Open);
        issue.url = "https://github.com/o/r/issues/9".into();
        for (key, st) in [
            ("https://github.com/o/r/issues/5", pr(5, "x", State::Open)),
            ("https://github.com/o/r/issues/9", issue),
        ] {
            p.artifacts.push(UiArtifact {
                assign: "a".into(),
                kind: "issue".into(),
                text: String::new(),
                url: key.into(),
                count: 1,
                created: false,
                proven: true,
            });
            let e = github::Entry {
                fetched_at: 1,
                prs: vec![st],
                error: String::new(),
            };
            app.local_node().gh.cache.insert(key.into(), e);
        }
        app.states.insert(ProjectKey::local("/p"), p);
        let a = Assignment {
            id: "a".into(),
            ..Default::default()
        };
        let got: Vec<u64> = app
            .session_prs(&NodeId::local(), &a)
            .iter()
            .map(|s| s.number)
            .collect();
        assert_eq!(got, [5]);
    }

    #[test]
    fn offline_node_is_skipped_in_gh_and_linear_polls() {
        let mut app = App::default();
        let remote = NodeId::new("offline-box");
        app.nodes
            .insert(remote.clone(), crate::app::NodeView::default());
        let pk = ProjectKey {
            node: remote.clone(),
            path: "/proj".into(),
        };
        let mut st = ProjectState::default();
        st.artifacts.push(UiArtifact {
            assign: "a1".into(),
            kind: "link".into(),
            text: "LIN-1".into(),
            url: "https://linear.app/team/issue/LIN-1/title".into(),
            count: 1,
            created: false,
            proven: true,
        });
        app.states.insert(pk, st);
        assert_eq!(app.gh_poll_node(&remote).units(), 0);
        assert!(!app.gh(&remote).busy);
        assert_eq!(app.linear_poll_node(&remote).units(), 0);
        assert!(!app.node(&remote).linear.busy);
    }
}
