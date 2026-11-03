//! Live status of GitHub PRs and issues: artifact URLs and the PRs opened from each session's
//! branch, fetched with one batched GitHub GraphQL query per refresh (see
//! `docs/components/github.md` §2–§5). Blocking: call off the UI thread.
//! The token stays in this process's memory: never logged, never written to disk. Read-only,
//! except the two explicit user actions: merging a PR and fetching a CI job log.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Stdio};

/// GitHub's API root; `PROTOAGENT_GITHUB_API` replaces it (tests point it at a fake server).
fn api() -> String {
    std::env::var("PROTOAGENT_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into())
}
/// Aliases per request (github.md §4); more targets → several requests.
pub const MAX_ALIASES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Checks {
    Pass,
    Fail,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Review {
    Approved,
    ChangesRequested,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    /// PR only; None when there are no checks
    pub checks: Option<Checks>,
    /// PR only; None when the repo needs no review
    pub review: Option<Review>,
    pub title: String,
    /// PR only: reviewers whose latest review approves / requests changes
    pub approvals: u32,
    pub changes: u32,
    pub number: u64,
    pub url: String,
    pub head_ref: String,
    pub author: String,
    pub additions: u64,
    pub deletions: u64,
    pub updated_at: String,
    /// PR only; absent from caches written before it existed
    #[serde(default)]
    pub created_at: String,
    /// conversation comments (not review comments)
    pub comments: u64,
    /// logins (or team names) asked to review
    pub review_requests: Vec<String>,
    /// the last 20 submitted reviews
    pub reviews: Vec<ReviewBy>,
    /// committedDate of the newest commit
    pub last_commit: String,
    /// PR only: MERGEABLE | CONFLICTING | UNKNOWN; empty in caches older than this field
    #[serde(default)]
    pub mergeable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewBy {
    pub author: String,
    /// APPROVED | CHANGES_REQUESTED | COMMENTED | DISMISSED | PENDING
    pub state: String,
    pub submitted_at: String,
}

// A `PullRequest` / `Issue` node of the GraphQL response. GraphQL sends `null` for absent
// values, so everything but `state` is optional.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    state: String,
    is_draft: Option<bool>,
    review_decision: Option<String>,
    title: Option<String>,
    number: Option<u64>,
    url: Option<String>,
    head_ref_name: Option<String>,
    author: Option<Login>,
    additions: Option<u64>,
    deletions: Option<u64>,
    updated_at: Option<String>,
    created_at: Option<String>,
    comments: Option<Count>,
    latest_reviews: Option<Nodes<ReviewNode>>,
    reviews: Option<Nodes<ReviewNode>>,
    review_requests: Option<Nodes<Request>>,
    commits: Option<Nodes<CommitNode>>,
    mergeable: Option<String>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Option<Vec<Option<T>>>,
}

fn items<T>(n: Option<Nodes<T>>) -> impl Iterator<Item = T> {
    n.and_then(|n| n.nodes).into_iter().flatten().flatten()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewNode {
    state: Option<String>,
    author: Option<Login>,
    submitted_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    requested_reviewer: Option<Login>,
}

/// A user (`login`) or, in review requests, a team (`name`).
#[derive(Deserialize)]
struct Login {
    login: Option<String>,
    name: Option<String>,
}

impl Login {
    fn id(self) -> String {
        self.login.or(self.name).unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct CommitNode {
    commit: Option<CommitInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitInfo {
    committed_date: Option<String>,
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    state: Option<String>,
}

/// Parses one `PullRequest` (fragment `Pr`) or `Issue` (fragment `Issue`) node.
pub fn parse(json: &str) -> Option<Status> {
    from_node(serde_json::from_str(json).ok()?)
}

fn parse_value(v: &Value) -> Option<Status> {
    from_node(Node::deserialize(v).ok()?)
}

fn from_node(raw: Node) -> Option<Status> {
    let state = match raw.state.as_str() {
        "OPEN" if raw.is_draft == Some(true) => State::Draft,
        "OPEN" => State::Open,
        "MERGED" => State::Merged,
        "CLOSED" => State::Closed,
        _ => return None,
    };
    let review = match raw.review_decision.as_deref() {
        Some("APPROVED") => Some(Review::Approved),
        Some("CHANGES_REQUESTED") => Some(Review::ChangesRequested),
        Some("REVIEW_REQUIRED") => Some(Review::Required),
        _ => None,
    };
    let last = items(raw.commits).last().and_then(|c| c.commit);
    let checks = match last
        .as_ref()
        .and_then(|c| c.status_check_rollup.as_ref()?.state.as_deref())
    {
        Some("SUCCESS") => Some(Checks::Pass),
        Some("FAILURE" | "ERROR") => Some(Checks::Fail),
        Some(_) => Some(Checks::Pending),
        None => None,
    };
    let latest: Vec<String> = items(raw.latest_reviews).filter_map(|r| r.state).collect();
    let count = |st: &str| latest.iter().filter(|s| *s == st).count() as u32;
    Some(Status {
        state,
        checks,
        review,
        approvals: count("APPROVED"),
        changes: count("CHANGES_REQUESTED"),
        title: raw.title.unwrap_or_default(),
        number: raw.number.unwrap_or_default(),
        url: raw.url.unwrap_or_default(),
        head_ref: raw.head_ref_name.unwrap_or_default(),
        author: raw.author.map(Login::id).unwrap_or_default(),
        additions: raw.additions.unwrap_or_default(),
        deletions: raw.deletions.unwrap_or_default(),
        updated_at: raw.updated_at.unwrap_or_default(),
        created_at: raw.created_at.unwrap_or_default(),
        comments: raw.comments.map_or(0, |c| c.total_count),
        review_requests: items(raw.review_requests)
            .filter_map(|r| r.requested_reviewer)
            .map(Login::id)
            .collect(),
        reviews: items(raw.reviews)
            .map(|r| ReviewBy {
                author: r.author.map(Login::id).unwrap_or_default(),
                state: r.state.unwrap_or_default(),
                submitted_at: r.submitted_at.unwrap_or_default(),
            })
            .collect(),
        last_commit: last.and_then(|c| c.committed_date).unwrap_or_default(),
        mergeable: raw.mergeable.unwrap_or_default(),
    })
}

/// Where a PR goes in the inspector, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    CiFailing,
    ChangesRequested,
    InReview,
    Approved,
    Draft,
    Merged,
    Closed,
}

/// How the session relates to a PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// opened from the session's branch, or by the session itself
    Authored,
    /// we submitted a review while the session ran
    Reviewed,
    /// only looked at it
    Viewed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    pub group: Group,
    pub relation: Relation,
    /// Reviewed, still open, and a commit landed after our latest review
    pub re_review: bool,
}

/// Classifies a PR for a session on `branch` that started at `since` (RFC3339, UTC), as
/// GitHub user `me`. `created` = the session's own transcript shows it opening this PR. A
/// session with no branch of its own also owns `me`'s PRs opened after it started; a PR of
/// `me` it merely looked at stays Viewed. CI failing outranks the review verdict; drafts stay drafts.
/// shortcut: one GitHub account for all agents, so "reviewed by this session" = "reviewed
/// by `me` after `since`"; upgrade once reviews are attributed from the agent's history.
pub fn classify(pr: &Status, me: &str, branch: &str, since: &str, created: bool) -> Class {
    let group = match pr.state {
        State::Merged => Group::Merged,
        State::Closed => Group::Closed,
        State::Draft => Group::Draft,
        State::Open if pr.checks == Some(Checks::Fail) => Group::CiFailing,
        State::Open => match pr.review {
            Some(Review::ChangesRequested) => Group::ChangesRequested,
            Some(Review::Approved) => Group::Approved,
            _ => Group::InReview,
        },
    };
    let mine = pr
        .reviews
        .iter()
        .filter(|r| r.author == me && r.state != "PENDING")
        .map(|r| utc(&r.submitted_at))
        .filter(|t| *t >= utc(since))
        .max();
    let opened_since = !pr.created_at.is_empty() && utc(&pr.created_at) >= utc(since);
    let by_me = !me.is_empty() && pr.author == me;
    let relation = if (!branch.is_empty() && pr.head_ref == branch)
        || (by_me && (created || (branch.is_empty() && opened_since)))
    {
        Relation::Authored
    } else if mine.is_some() {
        Relation::Reviewed
    } else {
        Relation::Viewed
    };
    let open = matches!(pr.state, State::Open | State::Draft);
    let re_review =
        relation == Relation::Reviewed && open && mine.is_some_and(|t| utc(&pr.last_commit) > t);
    Class {
        group,
        relation,
        re_review,
    }
}

/// What a session's PRs add up to: the rail line, the inspector summary and its "Needs action".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Authored PRs per group.
    pub counts: std::collections::BTreeMap<Group, usize>,
    /// Indices into the classified list, most urgent first: own PRs with failing CI, changes
    /// requested or approved (ready to merge), then reviewed PRs that need a re-review.
    /// The UI shows the first three.
    pub needs_action: Vec<usize>,
    /// No PRs of its own but reviewed some → show the reviewer layout.
    pub reviewer: bool,
}

pub fn summarize(classes: &[Class]) -> Summary {
    let mut s = Summary::default();
    let mut own = Vec::new();
    for (i, c) in classes.iter().enumerate() {
        match c.relation {
            Relation::Authored => {
                *s.counts.entry(c.group).or_default() += 1;
                if matches!(
                    c.group,
                    Group::CiFailing | Group::ChangesRequested | Group::Approved
                ) {
                    own.push((c.group, i));
                }
            }
            Relation::Reviewed if c.re_review => s.needs_action.push(i),
            _ => {}
        }
    }
    own.sort();
    s.needs_action.splice(0..0, own.into_iter().map(|(_, i)| i));
    s.reviewer = s.counts.is_empty() && classes.iter().any(|c| c.relation == Relation::Reviewed);
    s
}

/// RFC3339 → its `YYYY-MM-DDTHH:MM:SS` prefix, comparable as a string.
/// shortcut: assumes UTC (gh's `Z`, our `+00:00`); parse offsets if another source appears.
fn utc(s: &str) -> &str {
    s.get(..19).unwrap_or(s)
}

// ——— what to fetch ———

/// One alias of the batched query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Pr {
        owner: String,
        repo: String,
        number: u64,
    },
    Issue {
        owner: String,
        repo: String,
        number: u64,
    },
    /// PRs opened from `branch` (open or merged): a session's own PRs.
    Head {
        owner: String,
        repo: String,
        branch: String,
    },
}

impl Target {
    /// `https://github.com/<owner>/<repo>/(pull|issues)/<n>…` → a PR / issue target.
    pub fn from_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://github.com/")?;
        let mut it = rest.split(['/', '#', '?']);
        let (owner, repo, kind, n) = (it.next()?, it.next()?, it.next()?, it.next()?);
        let (owner, repo) = (owner.to_string(), repo.to_string());
        if owner.is_empty() || repo.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number = n.parse().ok()?;
        match kind {
            "pull" => Some(Self::Pr {
                owner,
                repo,
                number,
            }),
            "issues" => Some(Self::Issue {
                owner,
                repo,
                number,
            }),
            _ => None,
        }
    }

    /// Cache key: the canonical URL (for PR / issue artifacts, the artifact URL itself).
    pub fn key(&self) -> String {
        match self {
            Self::Pr {
                owner,
                repo,
                number,
            } => format!("https://github.com/{owner}/{repo}/pull/{number}"),
            Self::Issue {
                owner,
                repo,
                number,
            } => format!("https://github.com/{owner}/{repo}/issues/{number}"),
            Self::Head {
                owner,
                repo,
                branch,
            } => format!("https://github.com/{owner}/{repo}/tree/{branch}"),
        }
    }
}

/// `https://github.com/<owner>/<repo>/(pull|issues)/<n>…` → `repo#n`.
pub fn short_ref(url: &str) -> Option<String> {
    match Target::from_url(url)? {
        Target::Pr { repo, number, .. } | Target::Issue { repo, number, .. } => {
            Some(format!("{repo}#{number}"))
        }
        Target::Head { .. } => None,
    }
}

/// `origin` remote URL (ssh, https, `ssh://`) → (owner, repo) when it is on github.com.
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let (_, rest) = url.trim().split_once("github.com")?;
    let rest = rest.strip_prefix([':', '/'])?.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/')?;
    let ok = !owner.is_empty() && !repo.is_empty() && !repo.contains('/');
    ok.then(|| (owner.to_string(), repo.to_string()))
}

/// GitHub (owner, repo) of the git checkout at `dir`, from its `origin` remote.
/// shortcut: `origin` only; a fork whose PRs go to `upstream` is not found — read the
/// other remotes if that comes up.
pub fn repo_of(dir: &std::path::Path) -> Option<(String, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    parse_remote(&String::from_utf8_lossy(&out.stdout))
}

/// Current branch of the checkout at `dir`; None when detached or not a git checkout.
pub fn branch_of(dir: &std::path::Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

const PR_FRAGMENT: &str = "fragment Pr on PullRequest {
  number url title state isDraft createdAt updatedAt headRefName additions deletions mergeable
  author { login }
  reviewDecision
  comments { totalCount }
  latestReviews(first: 20) { nodes { author { login } state } }
  reviews(last: 20) { nodes { author { login } state submittedAt } }
  reviewRequests(first: 10) { nodes { requestedReviewer { ... on User { login } ... on Team { name } } } }
  commits(last: 1) { nodes { commit { committedDate statusCheckRollup { state } } } }
}
";

const ISSUE_FRAGMENT: &str = "fragment Issue on Issue {
  number url title state updatedAt
  author { login }
  comments { totalCount }
}
";

/// One GraphQL query per `MAX_ALIASES` targets; target `i` of a chunk is alias `a<i>`.
pub fn queries(targets: &[Target]) -> Vec<String> {
    targets.chunks(MAX_ALIASES).map(query).collect()
}

fn query(chunk: &[Target]) -> String {
    // a JSON string is a valid GraphQL string literal: names can't break out of the quotes
    let lit = |s: &str| serde_json::to_string(s).expect("a string serializes");
    let repo = |o: &str, r: &str| format!("repository(owner: {}, name: {})", lit(o), lit(r));
    let (mut pr, mut issue) = (false, false);
    let mut q = String::from("query {\n");
    for (i, t) in chunk.iter().enumerate() {
        let body = match t {
            Target::Pr {
                owner,
                repo: r,
                number,
            } => {
                pr = true;
                format!(
                    "{} {{ pullRequest(number: {number}) {{ ...Pr }} }}",
                    repo(owner, r)
                )
            }
            Target::Issue {
                owner,
                repo: r,
                number,
            } => {
                // `/issues/N` also opens a PR, and `issue(number:)` is NOT_FOUND for one
                (pr, issue) = (true, true);
                format!(
                    "{} {{ issueOrPullRequest(number: {number}) {{ ...Issue ...Pr }} }}",
                    repo(owner, r)
                )
            }
            Target::Head {
                owner,
                repo: r,
                branch,
            } => {
                pr = true;
                format!(
                    "{} {{ pullRequests(headRefName: {}, first: 5, states: [OPEN, MERGED], \
                     orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ nodes {{ ...Pr }} }} }}",
                    repo(owner, r),
                    lit(branch)
                )
            }
        };
        q += &format!("  a{i}: {body}\n");
    }
    q += "  rateLimit { cost remaining resetAt }\n}\n";
    // GraphQL rejects a query that defines a fragment it does not use
    if pr {
        q += PR_FRAGMENT;
    }
    if issue {
        q += ISSUE_FRAGMENT;
    }
    q
}

// ——— results and cache ———

/// What the last fetch of a target returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// unix seconds
    pub fetched_at: u64,
    /// the PR / issue (one), or the PRs opened from a branch (any number)
    #[serde(default)]
    pub prs: Vec<Status>,
    /// why there is no data: no access, not found, …; empty = ok
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

impl Entry {
    /// GitHub answered that the PR / issue doesn't exist (or isn't visible to this token),
    /// unlike an outage or a rate limit, which say nothing about it.
    pub fn missing(&self) -> bool {
        self.error == "not found" || self.error.starts_with("Could not resolve")
    }
}

/// Fetched targets by `Target::key`.
pub type Cache = BTreeMap<String, Entry>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub cost: u64,
    pub remaining: u64,
    /// RFC3339
    pub reset_at: String,
}

/// Below this many points left the poller waits for `reset_at` (github.md §5).
pub const RATE_FLOOR: u64 = 100;

/// Splits one response into entries for `chunk` (alias `a<i>` = `chunk[i]`). An alias that
/// failed (no access, not found) gets its error; the other aliases keep their data.
pub fn parse_response(
    chunk: &[Target],
    body: &str,
    now: u64,
) -> (Vec<(String, Entry)>, Option<Rate>) {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let errors = v["errors"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let message = |e: &Value| e["message"].as_str().unwrap_or("error").to_string();
    // an error without a path broke the whole query
    let global = errors
        .iter()
        .find(|e| e["path"].as_array().is_none_or(|p| p.is_empty()))
        .map(message)
        .or_else(|| {
            v["data"]
                .is_null()
                .then(|| "no data in the response".to_string())
        });
    let entries = chunk
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let alias = format!("a{i}");
            let node = &v["data"][&alias];
            let prs: Vec<Status> = match t {
                Target::Pr { .. } => parse_value(&node["pullRequest"]).into_iter().collect(),
                Target::Issue { .. } => parse_value(&node["issueOrPullRequest"])
                    .into_iter()
                    .collect(),
                Target::Head { .. } => node["pullRequests"]["nodes"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(parse_value)
                    .collect(),
            };
            let err = errors
                .iter()
                .find(|e| e["path"][0].as_str() == Some(alias.as_str()))
                .map(message)
                .or_else(|| global.clone());
            let error = match err {
                _ if !prs.is_empty() => String::new(),
                Some(e) => e,
                // a branch without a PR is no error
                None if matches!(t, Target::Head { .. }) => String::new(),
                None => "not found".into(),
            };
            let entry = Entry {
                fetched_at: now,
                prs,
                error,
            };
            (t.key(), entry)
        })
        .collect();
    let r = &v["data"]["rateLimit"];
    let rate = r["remaining"].as_u64().map(|remaining| Rate {
        cost: r["cost"].as_u64().unwrap_or_default(),
        remaining,
        reset_at: r["resetAt"].as_str().unwrap_or_default().to_string(),
    });
    (entries, rate)
}

/// Seconds between refreshes of an entry, None = never again (github.md §5).
fn interval(e: &Entry) -> Option<u64> {
    if !e.error.is_empty() {
        return Some(600);
    }
    // merged / closed is final
    // shortcut: §5 also wants a daily re-check while the inspector shows it; add with the card
    let done = |s: &Status| matches!(s.state, State::Merged | State::Closed);
    if !e.prs.is_empty() && e.prs.iter().all(done) {
        return None;
    }
    Some(60)
}

/// The keys to fetch now: never fetched, or older than their interval (×5 while the window is
/// unfocused). Nothing while `paused` (rate limit). Keeps the order of `keys`, without repeats.
pub fn plan(cache: &Cache, keys: &[String], now: u64, focused: bool, paused: bool) -> Vec<String> {
    if paused {
        return Vec::new();
    }
    let mut due: Vec<String> = Vec::new();
    for k in keys {
        let stale = cache.get(k).is_none_or(|e| {
            interval(e).is_some_and(|i| now >= e.fetched_at + if focused { i } else { i * 5 })
        });
        if stale && !due.contains(k) {
            due.push(k.clone());
        }
    }
    due
}

/// `~/.protoagent/cache/github.json`: derived data, safe to delete.
pub fn cache_path() -> std::path::PathBuf {
    crate::paths::home().join("cache").join("github.json")
}

/// The disk cache; a missing or damaged file is an empty cache (it refills on the next poll).
pub fn load_cache() -> Cache {
    std::fs::read(cache_path())
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

/// Writes the cache, dropping entries not refreshed for 30 days.
/// shortcut: §5 drops only entries no artifact refers to; age alone is close enough while
/// final (merged) entries are the only ones that stop refreshing.
pub fn save_cache(cache: &mut Cache, now: u64) {
    cache.retain(|_, e| now.saturating_sub(e.fetched_at) < 30 * 86_400);
    if let Ok(data) = serde_json::to_vec(cache) {
        if let Err(e) = crate::paths::atomic_write(&cache_path(), &data) {
            eprintln!("[github] cache not saved: {e}");
        }
    }
}

// ——— token and requests ———

/// Token sources in the order they are tried (github.md §3; device flow comes later).
pub const SOURCES: [&str; 4] = ["GITHUB_TOKEN", "GH_TOKEN", "gh CLI", "git credentials"];

/// Why there is no GitHub data. On the wire: `{"kind": "no_token"}`,
/// `{"kind": "unreachable", "detail": "…"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Problem {
    /// no source had a token
    NoToken,
    /// every token found was rejected (401)
    BadToken,
    /// network, TLS, an HTTP error other than 401
    Unreachable(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoToken => write!(f, "no token: set GITHUB_TOKEN or run `gh auth login`"),
            Self::BadToken => write!(f, "token rejected (401)"),
            Self::Unreachable(why) => write!(f, "unreachable: {why}"),
        }
    }
}

/// A validated token and whose it is.
#[derive(Clone)]
pub struct Client {
    token: String,
    /// `viewer.login`: the `me` of `classify`
    pub login: String,
    /// one of `SOURCES`
    pub source: &'static str,
}

impl std::fmt::Debug for Client {
    // the token never reaches a log
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("login", &self.login)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// The token of `source`, if it has one. `env` reads environment variables; its `PATH` is
/// where `gh` and `git` are looked up (tests point it at fakes).
pub fn token_from(source: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let run = |prog: &str, args: &[&str], input: Option<&str>| -> Option<String> {
        use std::io::Write;
        let mut cmd = Command::new(prog);
        cmd.args(args)
            .env("GH_PROMPT_DISABLED", "1")
            // git must not ask: no terminal prompt, no askpass window
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(path) = env("PATH") {
            cmd.env("PATH", path);
        }
        let mut child = cmd.spawn().ok()?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(input.as_bytes()).ok()?;
        }
        let out = child.wait_with_output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let token = match source {
        "GITHUB_TOKEN" | "GH_TOKEN" => env(source)?,
        "gh CLI" => run("gh", &["auth", "token", "--hostname", "github.com"], None)?,
        "git credentials" => run(
            "git",
            &["-c", "credential.interactive=false", "credential", "fill"],
            Some("protocol=https\nhost=github.com\n\n"),
        )?
        .lines()
        .find_map(|l| l.strip_prefix("password="))?
        .to_string(),
        _ => return None,
    };
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// Walks the token chain and validates each token with `viewer { login }`; a rejected token
/// passes to the next source, a network failure stops the walk.
pub fn connect() -> Result<Client, Problem> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let mut found = false;
    for source in SOURCES {
        let Some(token) = token_from(source, &env) else {
            continue;
        };
        found = true;
        let body = match post(&token, "query { viewer { login } }") {
            Ok(body) => body,
            Err(Problem::BadToken) => continue,
            Err(e) => return Err(e),
        };
        let v: Value = serde_json::from_str(&body).unwrap_or_default();
        if let Some(login) = v["data"]["viewer"]["login"].as_str() {
            let login = login.to_string();
            return Ok(Client {
                token,
                login,
                source,
            });
        }
    }
    Err(if found {
        Problem::BadToken
    } else {
        Problem::NoToken
    })
}

/// POSTs one GraphQL query; the response body on HTTP 200.
fn post(token: &str, query: &str) -> Result<String, Problem> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent("protoagent")
        .build()
        .into();
    let body = serde_json::json!({ "query": query }).to_string();
    let mut resp = agent
        .post(format!("{}/graphql", api()))
        .header("Authorization", format!("bearer {token}"))
        .content_type("application/json")
        .send(body)
        .map_err(|e| Problem::Unreachable(e.to_string()))?;
    match resp.status().as_u16() {
        200 => resp
            .body_mut()
            .read_to_string()
            .map_err(|e| Problem::Unreachable(e.to_string())),
        401 => Err(Problem::BadToken),
        s => Err(Problem::Unreachable(format!("HTTP {s}"))),
    }
}

/// Result of one refresh: an entry per target and the last rate limit seen.
#[derive(Debug, Clone, Default)]
pub struct Fetched {
    pub entries: Vec<(String, Entry)>,
    pub rate: Option<Rate>,
}

/// Fetches `targets` in requests of `MAX_ALIASES`. A failed request fails the whole fetch.
/// shortcut: entries of the requests that did succeed are dropped then; keep them if
/// refreshes of more than 50 targets turn out to fail halfway.
pub fn fetch(client: &Client, targets: &[Target], now: u64) -> Result<Fetched, Problem> {
    let mut out = Fetched::default();
    for (chunk, q) in targets.chunks(MAX_ALIASES).zip(queries(targets)) {
        let body = post(&client.token, &q)?;
        let (entries, rate) = parse_response(chunk, &body, now);
        out.entries.extend(entries);
        out.rate = rate.or(out.rate);
    }
    Ok(out)
}

// ——— actions: merge and CI log (explicit user actions only, REDESIGN.md decision 1) ———

/// A GraphQL string literal: JSON escaping is valid there, so values can't break out.
fn lit(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

/// What the PR actions need, read fresh when the user acts (the cache may be a minute old).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDetail {
    /// node id for the mutation
    pub id: String,
    pub open: bool,
    pub draft: bool,
    pub mergeable: String,
    pub head_oid: String,
    /// first method the repository allows; None = none reported
    pub method: Option<String>,
    /// id of the failed Actions job on the head commit
    pub failed_job: Option<u64>,
}

impl PrDetail {
    /// None = may merge; otherwise why not.
    pub fn merge_blocker(&self) -> Option<String> {
        if !self.open || self.draft {
            Some("the PR is not open and ready".into())
        } else if self.mergeable != "MERGEABLE" {
            Some(format!("mergeable is {}", self.mergeable))
        } else if self.method.is_none() {
            Some("the repository allows no merge method".into())
        } else {
            None
        }
    }
}

/// `mergeCommitAllowed` → `squashMergeAllowed` → `rebaseMergeAllowed`.
pub fn merge_method(merge: bool, squash: bool, rebase: bool) -> Option<&'static str> {
    [(merge, "MERGE"), (squash, "SQUASH"), (rebase, "REBASE")]
        .into_iter()
        .find_map(|(on, m)| on.then_some(m))
}

pub fn detail_query(owner: &str, repo: &str, number: u64) -> String {
    format!(
        "query {{ repository(owner: {}, name: {}) {{
  mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
  pullRequest(number: {number}) {{
    id state isDraft mergeable headRefOid
    commits(last: 1) {{ nodes {{ commit {{ checkSuites(first: 50) {{ nodes {{
      workflowRun {{ databaseId }}
      checkRuns(first: 100, filterBy: {{checkType: LATEST}}) {{ nodes {{ databaseId conclusion }} }}
    }} }} }} }} }}
  }}
}} }}",
        lit(owner),
        lit(repo)
    )
}

/// The first failed job of a commit. Only suites with a workflow run are Actions, where a
/// check run's `databaseId` is the job id; other apps' checks have no log to fetch.
fn failed_job(commit: &Value) -> Option<u64> {
    let arr = |v: &Value| v["nodes"].as_array().cloned().unwrap_or_default();
    arr(&commit["checkSuites"])
        .iter()
        .filter(|s| !s["workflowRun"].is_null())
        .flat_map(|s| arr(&s["checkRuns"]))
        .find(|r| {
            matches!(
                r["conclusion"].as_str(),
                Some("FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE")
            )
        })
        .and_then(|r| r["databaseId"].as_u64())
}

fn graphql_error(v: &Value) -> Option<String> {
    let e = v["errors"].as_array()?.first()?;
    Some(e["message"].as_str().unwrap_or("error").to_string())
}

pub fn parse_detail(body: &str) -> Result<PrDetail, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if let Some(e) = graphql_error(&v) {
        return Err(e);
    }
    let r = &v["data"]["repository"];
    let p = &r["pullRequest"];
    let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
    let id = s("id");
    if id.is_empty() {
        return Err("PR not found".into());
    }
    let flag = |k: &str| r[k].as_bool().unwrap_or(false);
    Ok(PrDetail {
        id,
        open: p["state"] == "OPEN",
        draft: p["isDraft"].as_bool().unwrap_or(true),
        mergeable: s("mergeable"),
        head_oid: s("headRefOid"),
        method: merge_method(
            flag("mergeCommitAllowed"),
            flag("squashMergeAllowed"),
            flag("rebaseMergeAllowed"),
        )
        .map(String::from),
        failed_job: failed_job(&p["commits"]["nodes"][0]["commit"]),
    })
}

/// `expectedHeadOid` makes GitHub refuse if commits landed after the user confirmed.
pub fn merge_mutation(id: &str, method: &str, head_oid: &str) -> String {
    format!(
        "mutation {{ mergePullRequest(input: {{pullRequestId: {}, mergeMethod: {method}, \
         expectedHeadOid: {}}}) {{ pullRequest {{ state }} }} }}",
        lit(id),
        lit(head_oid)
    )
}

pub fn pr_detail(client: &Client, url: &str) -> Result<PrDetail, String> {
    let Some(Target::Pr {
        owner,
        repo,
        number,
    }) = Target::from_url(url)
    else {
        return Err(format!("not a PR url: {url}"));
    };
    let body =
        post(&client.token, &detail_query(&owner, &repo, number)).map_err(|e| e.to_string())?;
    parse_detail(&body)
}

/// Irreversible. Call only after the user confirmed `method` for this `merge_blocker`-free PR.
pub fn merge(client: &Client, d: &PrDetail) -> Result<(), String> {
    if let Some(why) = d.merge_blocker() {
        return Err(why);
    }
    let method = d.method.as_deref().ok_or("no merge method")?;
    let q = merge_mutation(&d.id, method, &d.head_oid);
    let body = post(&client.token, &q).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    graphql_error(&v).map_or(Ok(()), Err)
}

/// GitHub answers with a 302 to a signed storage URL: the token stays on api.github.com, so
/// redirects are followed by hand and the second request carries no Authorization.
fn download_log(token: &str, url: &str) -> Result<String, String> {
    const MAX_LOG: u64 = 64 << 20;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent("protoagent")
        .build()
        .into();
    let e = |x: ureq::Error| x.to_string();
    let mut resp = agent
        .get(url)
        .header("Authorization", format!("bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(e)?;
    if resp.status().is_redirection() {
        let to = resp
            .headers()
            .get("location")
            .and_then(|l| l.to_str().ok())
            .ok_or("redirect without a location")?
            .to_string();
        if !to.starts_with("https://") && !cfg!(test) {
            return Err("refusing a non-https log redirect".into());
        }
        resp = agent.get(&to).call().map_err(e)?;
    }
    if resp.status() != 200 {
        return Err(format!("log: HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_LOG)
        .read_to_vec()
        .map_err(e)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn job_log(client: &Client, pr_url: &str, job: u64) -> Result<String, String> {
    let Some(Target::Pr { owner, repo, .. }) = Target::from_url(pr_url) else {
        return Err(format!("not a PR url: {pr_url}"));
    };
    let url = format!("{}/repos/{owner}/{repo}/actions/jobs/{job}/logs", api());
    download_log(&client.token, &url)
}

/// The last `lines` lines as safe terminal input. A log is untrusted: without ESC and other
/// control characters it can neither end the bracketed paste nor drive the terminal.
pub fn log_tail(log: &str, lines: usize) -> String {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("valid regex");
    let clean = ansi.replace_all(log, "");
    let all: Vec<&str> = clean.lines().collect();
    all[all.len().saturating_sub(lines)..]
        .join("\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// The failed Actions job of the PR's head commit and the last `lines` lines of its log.
pub fn ci_log(client: &Client, pr_url: &str, lines: usize) -> Result<CiLog, String> {
    let job = pr_detail(client, pr_url)?
        .failed_job
        .ok_or("no failed Actions job on the head commit")?;
    let tail = log_tail(&job_log(client, pr_url, job)?, lines);
    Ok(CiLog { job, tail })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiLog {
    pub job: u64,
    /// safe terminal input (`log_tail`)
    pub tail: String,
}

// ——— the node's poller: the daemon polls GitHub with its own token (fleet.md, Р7) ———

/// Whose token the node uses. Never the token itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewer {
    pub login: String,
    /// one of `SOURCES`
    pub source: String,
}

impl Client {
    pub fn viewer(&self) -> Viewer {
        Viewer {
            login: self.login.clone(),
            source: self.source.into(),
        }
    }
}

/// One answer of the node's poller: the cache entries of what was asked, and why GitHub may be
/// unavailable on this node (`problem: no_token` is "No GitHub token on <node>").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    /// None until a token is found and validated
    #[serde(default)]
    pub viewer: Option<Viewer>,
    /// the last failure (connect or fetch); None = fine or still connecting
    #[serde(default)]
    pub problem: Option<Problem>,
    #[serde(default)]
    pub rate: Option<Rate>,
    /// by `Target::key`; only targets fetched at least once
    #[serde(default)]
    pub entries: Cache,
    /// GitHub (owner, repo) of each asked checkout; None = not a GitHub checkout
    #[serde(default)]
    pub remotes: BTreeMap<String, Option<(String, String)>>,
}

/// Poller state: one per node. The cache is `cache_path()`, intervals are `plan`'s.
#[derive(Default)]
pub struct Poller {
    client: Option<Client>,
    problem: Option<Problem>,
    rate: Option<Rate>,
    cache: Cache,
    loaded: bool,
    /// unix seconds; nothing is sent before it (after a failure)
    retry_at: u64,
    /// a connect or fetch in flight: other polls answer from the cache
    busy: bool,
    /// checkout dir → its GitHub (owner, repo) and when `git remote` was asked
    remotes: BTreeMap<String, (Option<(String, String)>, u64)>,
}

/// `origin` can change: a checkout's remote is asked again after this many seconds.
const REMOTE_TTL: u64 = 300;
/// Clients name the checkouts: past this many, the ones not asked now are forgotten.
const REMOTES_MAX: usize = 256;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Answers from the cache after refreshing what `plan` says is due: PR / issue `urls` and the
/// PRs opened from each (checkout dir, branch) of `heads`. Blocks for the network; the lock is
/// not held meanwhile, and only one refresh runs at a time.
pub fn poll(
    p: &std::sync::Mutex<Poller>,
    urls: &[String],
    heads: &[protoagent_protocol::GithubHead],
    focused: bool,
) -> View {
    let now = unix_now();
    let heads: Vec<_> = heads.iter().filter(|h| !h.branch.is_empty()).collect();
    // `git remote` runs outside the lock: other polls and the PR actions do not wait on it
    let due: BTreeSet<&str> = {
        let g = p.lock().unwrap();
        heads
            .iter()
            .map(|h| h.cwd.as_str())
            .filter(|c| {
                g.remotes
                    .get(*c)
                    .is_none_or(|(_, at)| now >= at + REMOTE_TTL)
            })
            .collect()
    };
    let found: Vec<_> = due
        .into_iter()
        .map(|c| (c.to_string(), (repo_of(std::path::Path::new(c)), now)))
        .collect();
    let mut g = p.lock().unwrap();
    if g.remotes.len() + found.len() > REMOTES_MAX {
        g.remotes.retain(|c, _| heads.iter().any(|h| &h.cwd == c));
    }
    g.remotes.extend(found);
    if !g.loaded {
        g.cache = load_cache();
        g.loaded = true;
    }
    let mut targets: Vec<Target> = Vec::new();
    for h in &heads {
        let remote = g.remotes.get(&h.cwd).and_then(|(r, _)| r.clone());
        if let Some((owner, repo)) = remote {
            targets.push(Target::Head {
                owner,
                repo,
                branch: h.branch.clone(),
            });
        }
    }
    targets.extend(urls.iter().filter_map(|u| Target::from_url(u)));
    let keys: Vec<String> = targets.iter().map(Target::key).collect();
    if !g.busy && now >= g.retry_at {
        if g.client.is_none() {
            g.busy = true;
            drop(g);
            let r = connect();
            g = p.lock().unwrap();
            g.busy = false;
            match r {
                Ok(c) => {
                    g.client = Some(c);
                    g.problem = None;
                }
                Err(e) => {
                    // a missing or rejected token changes rarely; the network comes back
                    let wait = if matches!(e, Problem::Unreachable(_)) {
                        60
                    } else {
                        600
                    };
                    g.retry_at = now + wait;
                    g.problem = Some(e);
                }
            }
        }
        if let Some(client) = g.client.clone() {
            let now_utc = protoagent_protocol::now_rfc3339();
            let paused = g.rate.as_ref().is_some_and(|r| {
                r.remaining < RATE_FLOOR && r.reset_at.get(..19) > now_utc.get(..19)
            });
            let due = plan(&g.cache, &keys, now, focused, paused);
            let mut due_targets: Vec<Target> = Vec::new();
            for t in &targets {
                if due.contains(&t.key()) && !due_targets.contains(t) {
                    due_targets.push(t.clone());
                }
            }
            if !due_targets.is_empty() {
                g.busy = true;
                drop(g);
                let r = fetch(&client, &due_targets, now);
                g = p.lock().unwrap();
                g.busy = false;
                match r {
                    Ok(f) => {
                        if !f.entries.is_empty() {
                            g.cache.extend(f.entries);
                            save_cache(&mut g.cache, now);
                        }
                        g.rate = f.rate.or(g.rate.take());
                        g.problem = None;
                    }
                    Err(e) => {
                        if e == Problem::BadToken {
                            // revoked since connect: walk the chain again
                            g.client = None;
                        }
                        g.retry_at = now + 60;
                        g.problem = Some(e);
                    }
                }
            }
        }
    }
    View {
        viewer: g.client.as_ref().map(Client::viewer),
        problem: g.problem.clone(),
        rate: g.rate.clone(),
        entries: keys
            .iter()
            .filter_map(|k| Some((k.clone(), g.cache.get(k)?.clone())))
            .collect(),
        remotes: heads
            .iter()
            .filter_map(|h| Some((h.cwd.clone(), g.remotes.get(&h.cwd)?.0.clone())))
            .collect(),
    }
}

/// The node's validated client for an explicit action, connecting if needed.
pub fn client(p: &std::sync::Mutex<Poller>) -> Result<Client, Problem> {
    if let Some(c) = p.lock().unwrap().client.clone() {
        return Ok(c);
    }
    let c = connect()?;
    p.lock().unwrap().client = Some(c.clone());
    Ok(c)
}

/// After a merge: entries holding `url` refresh on the next poll.
pub fn invalidate(p: &std::sync::Mutex<Poller>, url: &str) {
    for e in p.lock().unwrap().cache.values_mut() {
        if e.prs.iter().any(|s| s.url == url) {
            e.fetched_at = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAIL: &str = r#"{"data":{"repository":{
      "mergeCommitAllowed":false,"squashMergeAllowed":true,"rebaseMergeAllowed":true,
      "pullRequest":{"id":"PR_1","state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
        "headRefOid":"abc","commits":{"nodes":[{"commit":{"checkSuites":{"nodes":[
          {"workflowRun":null,"checkRuns":{"nodes":[{"databaseId":1,"conclusion":"FAILURE"}]}},
          {"workflowRun":{"databaseId":9},"checkRuns":{"nodes":[
            {"databaseId":2,"conclusion":"SUCCESS"},
            {"databaseId":3,"conclusion":null},
            {"databaseId":4,"conclusion":"TIMED_OUT"},
            {"databaseId":5,"conclusion":"FAILURE"}]}}
        ]}}}]}}}}}"#;

    #[test]
    fn detail_picks_method_and_the_failed_actions_job() {
        let d = parse_detail(DETAIL).expect("valid");
        assert_eq!(d.method.as_deref(), Some("SQUASH"));
        assert_eq!(d.failed_job, Some(4), "skips non-Actions suites and passes");
        assert_eq!(d.merge_blocker(), None);
        assert_eq!(
            parse_detail(r#"{"errors":[{"message":"no"}]}"#),
            Err("no".to_string())
        );
    }

    #[test]
    fn merge_needs_mergeable_open_and_a_method() {
        let ok = parse_detail(DETAIL).expect("valid");
        for bad in [
            PrDetail {
                mergeable: "UNKNOWN".into(),
                ..ok.clone()
            },
            PrDetail {
                mergeable: "CONFLICTING".into(),
                ..ok.clone()
            },
            PrDetail {
                open: false,
                ..ok.clone()
            },
            PrDetail {
                draft: true,
                ..ok.clone()
            },
            PrDetail {
                method: None,
                ..ok.clone()
            },
        ] {
            assert!(bad.merge_blocker().is_some(), "{bad:?}");
        }
    }

    #[test]
    fn method_order() {
        assert_eq!(merge_method(true, true, true), Some("MERGE"));
        assert_eq!(merge_method(false, true, true), Some("SQUASH"));
        assert_eq!(merge_method(false, false, true), Some("REBASE"));
        assert_eq!(merge_method(false, false, false), None);
    }

    #[test]
    fn mutation_escapes_and_pins_the_head() {
        assert_eq!(
            merge_mutation("a\"b", "SQUASH", "abc"),
            "mutation { mergePullRequest(input: {pullRequestId: \"a\\\"b\", \
             mergeMethod: SQUASH, expectedHeadOid: \"abc\"}) { pullRequest { state } } }"
        );
    }

    #[test]
    fn tail_is_short_and_inert() {
        let t = log_tail("a\nb\n\x1b[31mred\x1b[0m\r\nend\x1b[201~\x07\tx\n", 2);
        assert_eq!(t, "red\nend\tx");
    }

    #[test]
    fn log_redirect_drops_the_token() {
        use std::io::{Read, Write};
        let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = srv.local_addr().expect("addr").port();
        let h = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for reply in [
                format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/blob\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nlog".to_string(),
            ] {
                let (mut c, _) = srv.accept().expect("accept");
                let mut buf = [0; 2048];
                let n = c.read(&mut buf).expect("read");
                heads.push(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                c.write_all(reply.as_bytes()).expect("write");
            }
            heads
        });
        let got = download_log("tok", &format!("http://127.0.0.1:{port}/logs"));
        assert_eq!(got.as_deref(), Ok("log"));
        let heads = h.join().expect("server");
        assert!(heads[0].contains("authorization: bearer tok"));
        assert!(!heads[1].contains("authorization"), "{}", heads[1]);
    }

    /// `commits(last: 1)` with a check rollup in `state`.
    fn ci(state: &str) -> String {
        format!(
            r#""commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{{"state":"{state}"}}}}}}]}}"#
        )
    }

    #[test]
    fn merged_pr_with_passing_check() {
        let j = format!(
            r#"{{"isDraft":false,"reviewDecision":null,"state":"MERGED",{}}}"#,
            ci("SUCCESS")
        );
        let s = parse(&j).expect("valid");
        assert_eq!(s.state, State::Merged);
        assert_eq!(s.checks, Some(Checks::Pass));
        assert_eq!(s.review, None);
    }

    #[test]
    fn draft_pr_failing_checks() {
        let j = format!(
            r#"{{"isDraft":true,"reviewDecision":"CHANGES_REQUESTED","state":"OPEN",{}}}"#,
            ci("FAILURE")
        );
        let s = parse(&j).expect("valid");
        assert_eq!(s.state, State::Draft);
        assert_eq!(s.checks, Some(Checks::Fail));
        assert_eq!(s.review, Some(Review::ChangesRequested));
        assert_eq!((s.approvals, s.changes), (0, 0));
    }

    #[test]
    fn title_and_review_counts() {
        let j = r#"{"state":"OPEN","isDraft":false,"title":"Fix it","latestReviews":{"nodes":[
            {"author":{"login":"a"},"state":"APPROVED"},
            {"author":{"login":"b"},"state":"APPROVED"},
            {"author":{"login":"c"},"state":"CHANGES_REQUESTED"},
            {"author":null,"state":"COMMENTED"}, null]}}"#;
        let s = parse(j).expect("valid");
        assert_eq!(s.title, "Fix it");
        assert_eq!((s.approvals, s.changes), (2, 1));
    }

    #[test]
    fn urls_targets_and_short_refs() {
        assert_eq!(
            Target::from_url("https://github.com/mikeshukshin/protoagent/pull/45"),
            Some(Target::Pr {
                owner: "mikeshukshin".into(),
                repo: "protoagent".into(),
                number: 45
            })
        );
        let issue = Target::from_url("https://github.com/o/r/issues/7#issuecomment-1").expect("ok");
        assert_eq!(issue.key(), "https://github.com/o/r/issues/7");
        assert_eq!(Target::from_url("https://github.com/o/r/pull/x"), None);
        assert_eq!(Target::from_url("https://github.com/o/r/tree/main"), None);
        assert_eq!(
            short_ref("https://github.com/mikeshukshin/protoagent/pull/45").as_deref(),
            Some("protoagent#45")
        );
        assert_eq!(
            short_ref("https://github.com/o/r/issues/7#issuecomment-1").as_deref(),
            Some("r#7")
        );
        assert_eq!(short_ref("https://example.com/x"), None);
    }

    #[test]
    fn remotes() {
        let want = Some(("o".to_string(), "r".to_string()));
        assert_eq!(parse_remote("git@github.com:o/r.git\n"), want);
        assert_eq!(parse_remote("https://github.com/o/r"), want);
        assert_eq!(parse_remote("https://x@github.com/o/r.git/"), want);
        assert_eq!(parse_remote("ssh://git@github.com/o/r.git"), want);
        assert_eq!(parse_remote("git@gitlab.com:o/r.git"), None);
        assert_eq!(parse_remote("https://github.com/o"), None);
    }

    #[test]
    fn open_pr_pending_review_required_and_closed() {
        let pending = format!(
            r#"{{"isDraft":false,"reviewDecision":"REVIEW_REQUIRED","state":"OPEN",{}}}"#,
            ci("PENDING")
        );
        let s = parse(&pending).expect("valid");
        assert_eq!(s.state, State::Open);
        assert_eq!(s.checks, Some(Checks::Pending));
        assert_eq!(s.review, Some(Review::Required));
        let none = r#"{"isDraft":false,"reviewDecision":"APPROVED","state":"CLOSED",
            "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}}"#;
        let s = parse(none).expect("valid");
        assert_eq!((s.state, s.checks), (State::Closed, None));
        assert_eq!(s.review, Some(Review::Approved));
    }

    #[test]
    fn issue_states_and_garbage() {
        let open = parse(r#"{"state":"OPEN","comments":{"totalCount":3}}"#).expect("valid");
        assert_eq!((open.state, open.comments), (State::Open, 3));
        assert_eq!(
            parse(r#"{"state":"CLOSED"}"#).map(|s| s.state),
            Some(State::Closed)
        );
        assert_eq!(parse(r#"{"state":"WEIRD"}"#), None);
        assert_eq!(parse("not json"), None);
    }

    /// A trimmed `...Pr` node as GitHub returns it.
    const PR47: &str = r#"{
        "number":47,"url":"https://github.com/o/r/pull/47","title":"Batch PTY writes",
        "state":"OPEN","isDraft":false,"reviewDecision":"CHANGES_REQUESTED","headRefName":"feat/x",
        "author":{"login":"me"},"additions":18,"deletions":6,"updatedAt":"2026-10-27T12:39:27Z",
        "comments":{"totalCount":4},
        "reviewRequests":{"nodes":[{"requestedReviewer":{"login":"alice"}},{"requestedReviewer":{"name":"core"}},{"requestedReviewer":null}]},
        "reviews":{"nodes":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED","submittedAt":"2026-10-27T10:00:00Z"}]},
        "latestReviews":{"nodes":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED"}]},
        "commits":{"nodes":[{"commit":{"committedDate":"2026-10-27T11:00:00Z","statusCheckRollup":{"state":"SUCCESS"}}}]}
    }"#;

    fn pr(json: &str) -> Status {
        parse(json).expect("valid")
    }

    #[test]
    fn parses_all_fields() {
        let p = pr(PR47);
        assert_eq!((p.number, p.head_ref.as_str()), (47, "feat/x"));
        assert_eq!((p.author.as_str(), p.additions, p.deletions), ("me", 18, 6));
        assert_eq!(p.updated_at, "2026-10-27T12:39:27Z");
        assert_eq!(p.comments, 4);
        assert_eq!(p.review_requests, ["alice", "core"]);
        assert_eq!(p.reviews[0].author, "bob");
        assert_eq!(p.reviews[0].submitted_at, "2026-10-27T10:00:00Z");
        assert_eq!(p.last_commit, "2026-10-27T11:00:00Z");
        assert_eq!(p.checks, Some(Checks::Pass));
    }

    fn head(branch: &str) -> Target {
        Target::Head {
            owner: "o".into(),
            repo: "r".into(),
            branch: branch.into(),
        }
    }

    #[test]
    fn queries_alias_escape_and_split() {
        let mut targets: Vec<Target> = (0..120).map(|i| head(&format!("b{i}"))).collect();
        targets[0] = head(r#"evil" } x"#);
        let qs = queries(&targets);
        assert_eq!(qs.len(), 3, "50 + 50 + 20");
        assert!(qs[0].contains("a49: repository") && !qs[0].contains("a50:"));
        assert!(qs[2].contains("a19: ") && !qs[2].contains("a20: "));
        assert!(qs[0].contains(r#"headRefName: "evil\" } x""#), "{}", qs[0]);
        assert!(qs[0].contains("fragment Pr ") && !qs[0].contains("fragment Issue"));
        let mixed = queries(&[
            Target::from_url("https://github.com/o/r/issues/3").expect("ok"),
            Target::from_url("https://github.com/o/r/pull/4").expect("ok"),
        ]);
        assert!(mixed[0]
            .contains("a0: repository(owner: \"o\", name: \"r\") { issueOrPullRequest(number: 3)"));
        assert!(
            mixed[0].contains("a1: repository(owner: \"o\", name: \"r\") { pullRequest(number: 4)")
        );
        assert!(mixed[0].contains("fragment Issue ") && mixed[0].contains("rateLimit {"));
        assert!(queries(&[]).is_empty());
    }

    #[test]
    fn response_with_partial_errors() {
        let chunk = [
            Target::from_url("https://github.com/o/r/pull/47").expect("ok"),
            Target::from_url("https://github.com/o/gone/pull/1").expect("ok"),
            head("feat/x"),
            head("no-pr-yet"),
            Target::from_url("https://github.com/o/r/issues/9").expect("ok"),
        ];
        let body = format!(
            r#"{{"data":{{
                "a0":{{"pullRequest":{PR47}}},
                "a1":null,
                "a2":{{"pullRequests":{{"nodes":[{PR47},{{"state":"MERGED","number":12}}]}}}},
                "a3":{{"pullRequests":{{"nodes":[]}}}},
                "a4":{{"issueOrPullRequest":null}},
                "rateLimit":{{"cost":1,"remaining":4990,"resetAt":"2026-10-28T12:00:00Z"}}}},
              "errors":[{{"type":"NOT_FOUND","path":["a1"],
                "message":"Could not resolve to a Repository with the name 'o/gone'."}}]}}"#
        );
        let (entries, rate) = parse_response(&chunk, &body, 100);
        let e: BTreeMap<_, _> = entries.into_iter().collect();
        let get = |k: &str| e.get(k).expect(k);
        let a0 = get("https://github.com/o/r/pull/47");
        assert_eq!(
            (a0.prs.len(), a0.error.as_str(), a0.fetched_at),
            (1, "", 100)
        );
        let a1 = get("https://github.com/o/gone/pull/1");
        assert!(a1.prs.is_empty() && a1.error.contains("o/gone"));
        let a2 = get("https://github.com/o/r/tree/feat/x");
        assert_eq!(
            a2.prs.iter().map(|p| p.number).collect::<Vec<_>>(),
            [47, 12]
        );
        let a3 = get("https://github.com/o/r/tree/no-pr-yet");
        assert!(a3.prs.is_empty() && a3.error.is_empty());
        assert_eq!(get("https://github.com/o/r/issues/9").error, "not found");
        assert_eq!(
            rate,
            Some(Rate {
                cost: 1,
                remaining: 4990,
                reset_at: "2026-10-28T12:00:00Z".into()
            })
        );
        // the whole query failed: every alias carries the reason
        let (bad, rate) = parse_response(
            &chunk[..1],
            r#"{"errors":[{"message":"Bad credentials"}]}"#,
            5,
        );
        assert_eq!((bad[0].1.error.as_str(), rate), ("Bad credentials", None));
    }

    #[test]
    fn planner() {
        let entry = |at, state: Option<State>, error: &str| Entry {
            fetched_at: at,
            prs: state
                .map(|s| Status {
                    state: s,
                    ..pr(r#"{"state":"OPEN"}"#)
                })
                .into_iter()
                .collect(),
            error: error.into(),
        };
        let cache: Cache = [
            ("open", entry(1000, Some(State::Open), "")),
            ("merged", entry(0, Some(State::Merged), "")),
            ("closed", entry(0, Some(State::Closed), "")),
            ("failed", entry(1000, None, "no access")),
            ("empty", entry(1000, None, "")),
        ]
        .into_iter()
        .map(|(k, e)| (k.to_string(), e))
        .collect();
        let keys: Vec<String> = ["new", "open", "merged", "closed", "failed", "empty", "new"]
            .map(String::from)
            .to_vec();
        let at = |now, focused| plan(&cache, &keys, now, focused, false);
        assert_eq!(at(1059, true), ["new"], "merged/closed never, open not yet");
        assert_eq!(at(1060, true), ["new", "open", "empty"]);
        assert_eq!(at(1299, false), ["new"], "unfocused: ×5");
        assert_eq!(at(1300, false), ["new", "open", "empty"]);
        assert_eq!(
            at(1600, true),
            ["new", "open", "failed", "empty"],
            "errors: 10 min"
        );
        assert!(
            plan(&cache, &keys, 9999, true, true).is_empty(),
            "rate-limit pause"
        );
    }

    #[test]
    fn token_chain_from_env_and_fake_binaries() {
        let dir = std::env::temp_dir().join(format!("protoagent-gh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).expect("write");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        script("gh", r#"[ "$1 $2" = "auth token" ] && echo gho_fake"#);
        // `git credential fill` gets the request on stdin
        script(
            "git",
            r#"grep -q host=github.com && printf 'protocol=https\nhost=github.com\nusername=u\npassword=ghp_cred\n'"#,
        );
        let path = format!("{}:/usr/bin:/bin", dir.display());
        let env = |k: &str| match k {
            "PATH" => Some(path.clone()),
            "GH_TOKEN" => Some(" ght_env \n".to_string()),
            _ => None,
        };
        assert_eq!(token_from("GITHUB_TOKEN", &env), None);
        assert_eq!(token_from("GH_TOKEN", &env).as_deref(), Some("ght_env"));
        assert_eq!(token_from("gh CLI", &env).as_deref(), Some("gho_fake"));
        assert_eq!(
            token_from("git credentials", &env).as_deref(),
            Some("ghp_cred")
        );
        // gh logged out (exit 1) → no token from it
        script("gh", "exit 1");
        assert_eq!(token_from("gh CLI", &env), None);
        let nothing = |k: &str| (k == "PATH").then(|| dir.join("none").display().to_string());
        assert_eq!(token_from("gh CLI", &nothing), None, "gh missing");
        let _ = std::fs::remove_dir_all(&dir);
        let c = Client {
            token: "secret".into(),
            login: "me".into(),
            source: "gh CLI",
        };
        assert!(!format!("{c:?}").contains("secret"));
    }

    #[test]
    fn classify_groups() {
        let c = |j: &str| classify(&pr(j), "me", "", "", false).group;
        assert_eq!(
            classify(&pr(PR47), "me", "", "", false).group,
            Group::ChangesRequested
        );
        let ci_failing = format!(
            r#"{{"state":"OPEN","reviewDecision":"CHANGES_REQUESTED",{}}}"#,
            ci("FAILURE")
        );
        assert_eq!(
            c(&ci_failing),
            Group::CiFailing,
            "CI failing outranks changes requested"
        );
        assert_eq!(
            c(r#"{"state":"OPEN","reviewDecision":"APPROVED"}"#),
            Group::Approved
        );
        assert_eq!(
            c(r#"{"state":"OPEN","reviewDecision":"REVIEW_REQUIRED"}"#),
            Group::InReview
        );
        assert_eq!(c(r#"{"state":"OPEN"}"#), Group::InReview);
        assert_eq!(
            c(&format!(
                r#"{{"state":"OPEN","isDraft":true,{}}}"#,
                ci("FAILURE")
            )),
            Group::Draft
        );
        assert_eq!(
            c(r#"{"state":"MERGED","reviewDecision":"APPROVED"}"#),
            Group::Merged
        );
        assert_eq!(c(r#"{"state":"CLOSED"}"#), Group::Closed);
    }

    #[test]
    fn classify_relation_and_re_review() {
        let reviewed = r#"{"state":"OPEN","headRefName":"other","author":{"login":"ivan"},
            "reviews":{"nodes":[{"author":{"login":"me"},"state":"COMMENTED","submittedAt":"2026-10-27T09:00:00Z"},
                       {"author":{"login":"me"},"state":"APPROVED","submittedAt":"2026-10-27T10:00:00Z"}]},
            "commits":{"nodes":[{"commit":{"committedDate":"2026-10-27T11:00:00Z"}}]}}"#;
        let since = "2026-10-27T08:00:00+00:00";
        // own branch wins over anything else
        let own = classify(&pr(reviewed), "me", "other", since, false);
        assert_eq!((own.relation, own.re_review), (Relation::Authored, false));
        // reviewed in this session, then the author pushed → re-review
        let rv = classify(&pr(reviewed), "me", "feat/x", since, false);
        assert_eq!((rv.relation, rv.re_review), (Relation::Reviewed, true));
        // review before the session started → only viewed
        let old = classify(
            &pr(reviewed),
            "me",
            "feat/x",
            "2026-10-27T10:30:00+00:00",
            false,
        );
        assert_eq!((old.relation, old.re_review), (Relation::Viewed, false));
        // someone else's review only → viewed
        let other = classify(&pr(reviewed), "bob", "feat/x", since, false);
        assert_eq!(other.relation, Relation::Viewed);
        // no push after the review → no re-review; merged → no re-review
        let quiet = reviewed.replace("11:00:00Z", "09:30:00Z");
        assert!(!classify(&pr(&quiet), "me", "feat/x", since, false).re_review);
        let merged = reviewed.replace(r#""OPEN""#, r#""MERGED""#);
        assert!(!classify(&pr(&merged), "me", "feat/x", since, false).re_review);
        // a pending (unsubmitted) review doesn't count
        let pending =
            r#"{"state":"OPEN","reviews":{"nodes":[{"author":{"login":"me"},"state":"PENDING"}]}}"#;
        assert_eq!(
            classify(&pr(pending), "me", "x", "", false).relation,
            Relation::Viewed
        );
    }

    #[test]
    fn classify_owns_prs_the_session_opened() {
        let j = |author: &str, created: &str| {
            pr(&format!(
                r#"{{"state":"OPEN","headRefName":"feat/y","author":{{"login":"{author}"}},
                "createdAt":"{created}"}}"#
            ))
        };
        let since = "2026-10-27T08:00:00+00:00";
        let new = "2026-10-27T09:00:00Z";
        let old = "2026-10-26T09:00:00Z";
        let rel = |p: &Status, branch, created| classify(p, "me", branch, since, created).relation;
        // transcript provenance works whatever the branch and the age
        assert_eq!(rel(&j("me", old), "feat/x", true), Relation::Authored);
        assert_eq!(rel(&j("me", old), "", true), Relation::Authored);
        // no branch: opened by me during the session
        assert_eq!(rel(&j("me", new), "", false), Relation::Authored);
        // my older PR, or another session's on its own branch, was only looked at
        assert_eq!(rel(&j("me", old), "", false), Relation::Viewed);
        assert_eq!(rel(&j("me", new), "feat/x", false), Relation::Viewed);
        // someone else's PR is never ours, even mentioned next to `gh pr create`
        assert_eq!(rel(&j("ivan", new), "", true), Relation::Viewed);
        assert_eq!(
            classify(&j("", new), "", "", since, true).relation,
            Relation::Viewed,
            "not connected: no login to compare"
        );
    }

    #[test]
    fn missing_is_only_a_not_found_answer() {
        let e = |error: &str| Entry {
            error: error.into(),
            ..Default::default()
        };
        assert!(e("not found").missing());
        assert!(e("Could not resolve to a Repository with the name 'o/r'.").missing());
        assert!(!e("API rate limit exceeded").missing());
        assert!(!e("").missing());
    }

    #[test]
    fn branch_of_reads_the_checkout() {
        let dir = std::env::temp_dir().join(format!("pa-branch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |a: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(a)
                .output()
                .unwrap()
        };
        assert_eq!(branch_of(&dir.join("nope")), None);
        git(&["init", "-q", "-b", "feat/z"]);
        assert_eq!(branch_of(&dir).as_deref(), Some("feat/z"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn summary_orders_needs_action_and_spots_reviewers() {
        let c = |group, relation, re_review| Class {
            group,
            relation,
            re_review,
        };
        use Group::*;
        use Relation::*;
        let list = [
            c(Approved, Authored, false),
            c(Merged, Authored, false),
            c(InReview, Reviewed, true),
            c(CiFailing, Authored, false),
            c(InReview, Viewed, false),
            c(ChangesRequested, Authored, false),
        ];
        let s = summarize(&list);
        assert_eq!(s.needs_action, vec![3, 5, 0, 2]);
        assert_eq!(s.counts.get(&Merged), Some(&1));
        assert!(!s.reviewer);
        let r = summarize(&[c(InReview, Reviewed, false), c(Merged, Viewed, false)]);
        assert!(r.reviewer && r.needs_action.is_empty() && r.counts.is_empty());
    }
}
