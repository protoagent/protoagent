//! GitHub status of every session (own branch + PR/issue artifacts) and the "has a PR in
//! review" set that makes the `review` state reachable. The daemon (the node) polls GitHub
//! with its own token (`Request::Github`); this asks it every tick. With no daemon the views
//! keep the last answer and show the daemon-down state. Work runs off the UI thread.

use crate::*;
use protoagent_core::github::{self, Cache, Problem, Rate, Status, Target};
use protoagent_protocol::GithubHead;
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
    /// Status of a PR / issue artifact: None = not fetched yet, Some(None) = failed.
    pub fn gh_status(&self, url: &str) -> Option<Option<&Status>> {
        let e = self.gh.cache.get(url)?;
        Some(e.prs.first().filter(|_| e.error.is_empty()))
    }

    /// GitHub says this PR / issue doesn't exist: junk parsed from text, not an artifact.
    pub fn gh_missing(&self, url: &str) -> bool {
        self.gh.cache.get(url).is_some_and(github::Entry::missing)
    }

    /// `github::classify` with what the session's artifacts know about `s`.
    pub fn pr_class(&self, a: &Assignment, s: &Status) -> github::Class {
        let created = self
            .states
            .values()
            .flat_map(|p| &p.artifacts)
            .any(|x| x.assign == a.id && x.created && x.url == s.url);
        github::classify(s, self.gh.login(), &a.branch, &a.created_at, created)
    }

    /// The session's PRs: opened from its branch, then its PR artifacts; each PR once.
    pub fn session_prs(&self, a: &Assignment) -> Vec<&Status> {
        let head = self.gh.head(a).map(|t| t.key());
        let urls = self
            .states
            .values()
            .flat_map(|p| &p.artifacts)
            .filter(|x| x.assign == a.id && x.kind == "pr")
            .map(|x| x.url.clone());
        let mut out: Vec<&Status> = Vec::new();
        for key in head.into_iter().chain(urls) {
            for st in self
                .gh
                .cache
                .get(&key)
                .map(|e| &e.prs[..])
                .unwrap_or_default()
            {
                if !out.iter().any(|o| o.url == st.url) {
                    out.push(st);
                }
            }
        }
        out
    }

    /// The session's own open PR: authored from its branch, neither merged nor closed.
    pub fn own_pr(&self, a: &Assignment) -> Option<&Status> {
        self.session_prs(a).into_iter().find(|s| {
            let c = self.pr_class(a, s);
            c.relation == github::Relation::Authored
                && !matches!(c.group, github::Group::Merged | github::Group::Closed)
        })
    }

    fn all_assignments(&self) -> impl Iterator<Item = &Assignment> {
        self.home.cards.iter().flat_map(|c| &c.assignments)
    }

    /// Recomputes `gh.review`: sessions with an open (not draft) PR from their own branch.
    fn gh_review(&mut self) {
        let review: HashSet<String> = self
            .all_assignments()
            .filter(|a| {
                self.session_prs(a).iter().any(|s| {
                    s.state == github::State::Open
                        && self.pr_class(a, s).relation == github::Relation::Authored
                })
            })
            .map(|a| a.id.clone())
            .collect();
        self.gh.review = review;
    }

    /// Called on every tick: asks the node for what this window shows; the node refreshes
    /// what is due. Never more than one request in flight.
    pub(crate) fn gh_poll(&mut self) -> Task<Msg> {
        if self.gh.busy {
            return Task::none();
        }
        let heads: Vec<GithubHead> = self
            .all_assignments()
            .filter(|a| !a.branch.is_empty())
            .map(|a| GithubHead {
                cwd: a.cwd().to_string(),
                branch: a.branch.clone(),
            })
            .collect();
        // shortcut: artifacts only of projects opened in this window (`states`); loading
        // every project's artifacts belongs to the Today screen (stage 10)
        let urls: Vec<String> = self
            .states
            .values()
            .flat_map(|p| &p.artifacts)
            .filter(|x| x.kind == "pr" || x.kind == "issue")
            .map(|x| x.url.clone())
            .collect();
        let focused = self.window_focused;
        self.gh.busy = true;
        let d = self.daemon.clone();
        perform(
            move || {
                d.connect()
                    .and_then(|mut c| {
                        protoagent_core::client::daemon::github(&mut c, urls, heads, focused)
                    })
                    .map_err(|e| format!("{e:#}"))
            },
            |r| Msg::GhNode(Box::new(r)),
        )
    }

    pub(crate) fn handle_gh(&mut self, msg: Msg) -> Task<Msg> {
        let Msg::GhNode(r) = msg else {
            return Task::none();
        };
        self.gh.busy = false;
        // Err: no daemon; the views show that, the last answer stays
        if let Ok(v) = *r {
            self.gh.cache.extend(v.entries);
            self.gh.remotes.extend(v.remotes);
            self.gh.viewer = v.viewer;
            self.gh.problem = v.problem;
            self.gh.rate = v.rate;
            self.gh_review();
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ProjectState, UiArtifact};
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
            app.gh.cache.insert(s.url, e);
        }
        app.states.insert(ProjectKey::local("/p"), p);
        let a = Assignment {
            id: "a".into(),
            branch: "mine".into(),
            ..Default::default()
        };
        assert_eq!(app.own_pr(&a).map(|s| s.number), Some(4));
    }
}
