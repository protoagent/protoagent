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
use std::collections::BTreeMap;
use std::collections::HashSet;

/// What the views read: the cache, who we are, and why GitHub may be unavailable.
#[derive(Default)]
pub struct Gh {
    pub cache: Cache,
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
}

/// Linear issue status of a node: what its daemon answered to `linear`.
#[derive(Default)]
pub struct Linear {
    /// by issue URL
    pub entries: BTreeMap<String, linear::Entry>,
    /// one request in flight at most
    busy: bool,
}

/// Title of the "no PR data" block: a missing token is not a network failure.
pub fn gh_problem_title(p: &Problem) -> &'static str {
    match p {
        Problem::Unreachable(_) => "GitHub is unreachable",
        _ => "GitHub is not connected",
    }
}

impl Gh {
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

    /// `github::classify` with what the artifacts of session `a` (of `node`) know about `s`.
    pub fn pr_class(&self, node: &NodeId, a: &Assignment, s: &Status) -> github::Class {
        let created = self
            .node_artifacts(node, &a.id)
            .any(|x| x.created && x.url == s.url);
        let login = self.gh(node).login();
        github::classify(s, login, &a.branch, &a.created_at, created)
    }

    /// The PRs of session `a` of `node`: opened from its branch, then its PR artifacts and its
    /// `/issues/N` links that GitHub resolves to a PR; each PR once.
    pub fn session_prs(&self, node: &NodeId, a: &Assignment) -> Vec<&Status> {
        let gh = self.gh(node);
        let head = gh.head(a).map(|t| t.key());
        let urls = self
            .node_artifacts(node, &a.id)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone());
        let mut out: Vec<&Status> = Vec::new();
        for key in head.into_iter().chain(urls) {
            for st in gh.cache.get(&key).map(|e| &e.prs[..]).unwrap_or_default() {
                // an issue key also caches a real issue: only a PR's url has /pull/
                if is_pr_url(&st.url) && !out.iter().any(|o| o.url == st.url) {
                    out.push(st);
                }
            }
        }
        out
    }

    /// The own open PR of session `a` of `node`: authored from its branch, neither merged nor
    /// closed.
    pub fn own_pr(&self, node: &NodeId, a: &Assignment) -> Option<&Status> {
        self.session_prs(node, a).into_iter().find(|s| {
            let c = self.pr_class(node, a, s);
            c.relation == github::Relation::Authored
                && !matches!(c.group, github::Group::Merged | github::Group::Closed)
        })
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

    fn gh_poll_node(&mut self, node: &NodeId) -> Task<Msg> {
        if self.gh(node).busy {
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
        let urls: Vec<String> = (self.states.iter())
            .filter(|(k, _)| k.node == *node)
            .flat_map(|(_, p)| &p.artifacts)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone())
            .collect();
        let focused = self.window_focused;
        let Some(n) = self.nodes.get_mut(node) else {
            return Task::none();
        };
        n.gh.busy = true;
        let (d, node) = (Daemon::for_node(node), node.clone());
        perform(
            move || {
                d.connect()
                    .and_then(|mut c| {
                        protoagent_core::client::daemon::github(&mut c, urls, heads, focused)
                    })
                    .map_err(|e| format!("{e:#}"))
            },
            move |r| Msg::GhNode(node, Box::new(r)),
        )
    }

    /// Asks `node` for the Linear issues linked from its projects opened in this window, each
    /// with its project's dir (where the key lives).
    fn linear_poll_node(&mut self, node: &NodeId) -> Task<Msg> {
        let items: Vec<LinearItem> = (self.states.iter())
            .filter(|(k, _)| k.node == *node)
            .flat_map(|(k, p)| p.artifacts.iter().map(move |x| (k, x)))
            .filter(|(_, x)| linear::issue_id(&x.url).is_some())
            .map(|(k, x)| LinearItem {
                dir: k.path.clone(),
                url: x.url.clone(),
            })
            .collect();
        let Some(n) = self.nodes.get_mut(node) else {
            return Task::none();
        };
        if items.is_empty() || n.linear.busy {
            return Task::none();
        }
        n.linear.busy = true;
        let (d, node) = (Daemon::for_node(node), node.clone());
        perform(
            move || {
                d.connect()
                    .and_then(|mut c| protoagent_core::client::daemon::linear(&mut c, items))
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
            n.linear.entries.extend(v.entries);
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
            gh.cache.extend(v.entries);
            gh.remotes.extend(v.remotes);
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
}
