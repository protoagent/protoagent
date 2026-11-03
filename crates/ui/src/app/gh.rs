//! GitHub status of every session (own branch + PR/issue artifacts) and the "has a PR in
//! review" set that makes the `review` state reachable. The daemon (the node) polls GitHub
//! with its own token (`Request::Github`); this asks it every tick. A daemon too old for that
//! leaves the local poller below in charge. Network and disk work run off the UI thread.

use crate::*;
use protoagent_core::github::{self, Cache, Client, Problem, Rate, Status, Target};
use protoagent_protocol::GithubHead;
use std::collections::HashSet;

/// What the views read: the cache, who we are, and why GitHub may be unavailable.
#[derive(Default)]
pub struct Gh {
    pub cache: Cache,
    /// whose token answers: the node's, or the local client's
    pub viewer: Option<github::Viewer>,
    /// the daemon answered the last `github` poll; PR actions go through it then
    pub via_node: bool,
    /// local poller only: validated token; None until the chain finds one
    pub client: Option<Client>,
    /// the last failure (connect or fetch); None = fine or still connecting
    pub problem: Option<Problem>,
    pub rate: Option<Rate>,
    /// assignment ids with an open PR of their own (feeds `session_state`)
    pub review: HashSet<String>,
    /// one request in flight at most
    busy: bool,
    /// unix seconds; nothing is sent before it (after a failure)
    retry_at: u64,
    /// GitHub (owner, repo) of a session's cwd; None = not a GitHub checkout
    remotes: HashMap<String, Option<(String, String)>>,
    /// the disk cache has been read
    loaded: bool,
}

#[derive(Debug, Clone)]
pub struct GhFetch {
    remotes: Vec<(String, Option<(String, String)>)>,
    /// the rate limit of the last response
    result: Result<Option<Rate>, Problem>,
    cache: Cache,
}

/// Title of the "no PR data" block: a missing token is not a network failure.
pub fn gh_problem_title(p: &Problem) -> &'static str {
    match p {
        Problem::Unreachable(_) => "GitHub is unreachable",
        _ => "GitHub is not connected",
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
        perform(
            move || {
                protoagent_protocol::client::Connection::connect()
                    .and_then(|mut c| protoagent_core::daemon::github(&mut c, urls, heads, focused))
                    .map_err(|e| format!("{e:#}"))
            },
            |r| Msg::GhNode(Box::new(r)),
        )
    }

    /// shortcut: the local poller with the window's own token, for a daemon that is down or
    /// too old to know `github`; drop it with remote nodes (M6 stage 4).
    /// Connects (token chain) or sends one batched refresh of what `github::plan` says is due.
    fn gh_poll_local(&mut self) -> Task<Msg> {
        let now = unix_now();
        if self.gh.busy || now < self.gh.retry_at {
            return Task::none();
        }
        let Some(client) = self.gh.client.clone() else {
            self.gh.busy = true;
            let load = !self.gh.loaded;
            return perform(
                move || (github::connect(), load.then(github::load_cache)),
                |(r, cache)| Msg::GhConnected(r, cache),
            );
        };
        let mut targets: Vec<Target> = Vec::new();
        // cwds whose remote is unknown yet, with their branches
        let mut unresolved: Vec<(String, Vec<String>)> = Vec::new();
        for a in self.all_assignments().filter(|a| !a.branch.is_empty()) {
            if let Some(t) = self.gh.head(a) {
                targets.push(t);
            } else if !self.gh.remotes.contains_key(a.cwd()) {
                match unresolved.iter_mut().find(|(d, _)| d == a.cwd()) {
                    Some((_, b)) => b.push(a.branch.clone()),
                    None => unresolved.push((a.cwd().to_string(), vec![a.branch.clone()])),
                }
            }
        }
        // shortcut: artifacts only of projects opened in this window (`states`); loading
        // every project's artifacts belongs to the Today screen (stage 10)
        targets.extend(
            self.states
                .values()
                .flat_map(|p| &p.artifacts)
                .filter(|x| x.kind == "pr" || x.kind == "issue")
                .filter_map(|x| Target::from_url(&x.url)),
        );
        let keys: Vec<String> = targets.iter().map(Target::key).collect();
        let paused = self.gh.rate.as_ref().is_some_and(|r| {
            r.remaining < github::RATE_FLOOR && r.reset_at.get(..19) > now_utc().get(..19)
        });
        let due = github::plan(&self.gh.cache, &keys, now, self.window_focused, paused);
        let mut due_targets: Vec<Target> = Vec::new();
        for t in targets {
            if due.contains(&t.key()) && !due_targets.contains(&t) {
                due_targets.push(t);
            }
        }
        if due_targets.is_empty() && unresolved.is_empty() {
            return Task::none();
        }
        self.gh.busy = true;
        let mut cache = self.gh.cache.clone();
        perform(
            move || {
                let mut targets = due_targets;
                let mut remotes = Vec::new();
                for (dir, branches) in unresolved {
                    let remote = github::repo_of(std::path::Path::new(&dir));
                    if let Some((owner, repo)) = &remote {
                        targets.extend(branches.into_iter().map(|branch| Target::Head {
                            owner: owner.clone(),
                            repo: repo.clone(),
                            branch,
                        }));
                    }
                    remotes.push((dir, remote));
                }
                let result = github::fetch(&client, &targets, now).map(|f| {
                    if !f.entries.is_empty() {
                        cache.extend(f.entries);
                        github::save_cache(&mut cache, now);
                    }
                    f.rate
                });
                GhFetch {
                    remotes,
                    result,
                    cache,
                }
            },
            |f| Msg::GhFetched(Box::new(f)),
        )
    }

    pub(crate) fn handle_gh(&mut self, msg: Msg) -> Task<Msg> {
        let now = unix_now();
        match msg {
            Msg::GhNode(r) => {
                self.gh.busy = false;
                match *r {
                    Ok(v) => {
                        if !self.gh.via_node {
                            // the local poller's state is not the node's
                            self.gh.client = None;
                            self.gh.retry_at = 0;
                        }
                        self.gh.via_node = true;
                        self.gh.cache.extend(v.entries);
                        self.gh.remotes.extend(v.remotes);
                        self.gh.viewer = v.viewer;
                        self.gh.problem = v.problem;
                        self.gh.rate = v.rate;
                        self.gh_review();
                        return Task::none();
                    }
                    Err(_) => {
                        self.gh.via_node = false;
                        return self.gh_poll_local();
                    }
                }
            }
            Msg::GhConnected(r, cache) => {
                self.gh.busy = false;
                if let Some(cache) = cache {
                    self.gh.cache = cache;
                    self.gh.loaded = true;
                }
                match r {
                    Ok(c) => {
                        self.gh.viewer = Some(c.viewer());
                        self.gh.client = Some(c);
                        self.gh.problem = None;
                    }
                    Err(p) => {
                        // a missing or rejected token changes rarely; the network comes back
                        let wait = if matches!(p, Problem::Unreachable(_)) {
                            60
                        } else {
                            600
                        };
                        self.gh.retry_at = now + wait;
                        self.gh.problem = Some(p);
                    }
                }
            }
            Msg::GhFetched(f) => {
                self.gh.busy = false;
                self.gh.remotes.extend(f.remotes);
                match f.result {
                    Ok(rate) => {
                        self.gh.cache = f.cache;
                        self.gh.rate = rate.or(self.gh.rate.take());
                        self.gh.problem = None;
                    }
                    Err(p) => {
                        if p == Problem::BadToken {
                            // revoked since connect: walk the chain again
                            self.gh.client = None;
                            self.gh.viewer = None;
                        }
                        self.gh.retry_at = now + 60;
                        self.gh.problem = Some(p);
                    }
                }
            }
            _ => return Task::none(),
        }
        self.gh_review();
        self.gh_poll_local()
    }
}

fn now_utc() -> String {
    protoagent_protocol::now_rfc3339()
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
        app.states.insert("/p".into(), p);
        let a = Assignment {
            id: "a".into(),
            branch: "mine".into(),
            ..Default::default()
        };
        assert_eq!(app.own_pr(&a).map(|s| s.number), Some(4));
    }
}
