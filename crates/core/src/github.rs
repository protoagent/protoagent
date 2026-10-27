//! Live status of GitHub PR / issue artifacts via the `gh` CLI (see
//! `docs/components/github.md`, "v0" section). Blocking: call off the UI thread.

use serde::Deserialize;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    Pass,
    Fail,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    Approved,
    ChangesRequested,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// PR only (empty / 0 for issues)
    pub number: u64,
    pub url: String,
    pub head_ref: String,
    pub author: String,
    pub additions: u64,
    pub deletions: u64,
    pub updated_at: String,
    /// logins (or team names) asked to review
    pub review_requests: Vec<String>,
    /// every submitted review, as gh lists them
    pub reviews: Vec<ReviewBy>,
    /// committedDate of the newest commit
    pub last_commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewBy {
    pub author: String,
    /// APPROVED | CHANGES_REQUESTED | COMMENTED | DISMISSED | PENDING
    pub state: String,
    pub submitted_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    latest_reviews: Vec<ReviewEntry>,
    #[serde(default)]
    number: u64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_ref_name: String,
    #[serde(default)]
    author: Option<Login>,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    review_requests: Vec<Login>,
    #[serde(default)]
    reviews: Vec<ReviewEntry>,
    #[serde(default)]
    commits: Vec<Commit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewEntry {
    #[serde(default)]
    state: String,
    #[serde(default)]
    author: Option<Login>,
    #[serde(default)]
    submitted_at: Option<String>,
}

/// A user (`login`) or, in review requests, a team (`name`).
#[derive(Deserialize)]
struct Login {
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

impl Login {
    fn id(self) -> String {
        self.login.or(self.name).unwrap_or_default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    #[serde(default)]
    committed_date: String,
}

/// `--json` fields for a PR: everything `parse` and `classify` read.
const PR_FIELDS: &str = "state,isDraft,statusCheckRollup,reviewDecision,title,latestReviews,\
number,url,headRefName,author,additions,deletions,updatedAt,reviewRequests,reviews,commits";

/// One rollup entry: a CheckRun (`status` + `conclusion`) or a StatusContext (`state`).
#[derive(Deserialize)]
struct Check {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

/// Parses `gh pr view --json <PR_FIELDS>` or `gh issue view --json state,title` output.
pub fn parse(json: &str) -> Option<Status> {
    from_raw(serde_json::from_str(json).ok()?)
}

/// Parses `gh pr list --json <PR_FIELDS>` output; entries that don't parse are dropped.
pub fn parse_list(json: &str) -> Vec<Status> {
    serde_json::from_str::<Vec<Raw>>(json)
        .map(|v| v.into_iter().filter_map(from_raw).collect())
        .unwrap_or_default()
}

fn from_raw(raw: Raw) -> Option<Status> {
    let state = match raw.state.as_str() {
        "OPEN" if raw.is_draft => State::Draft,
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
    let verdict = |c: &Check| -> Checks {
        let s = c.conclusion.as_deref().or(c.state.as_deref()).unwrap_or("");
        match s {
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
            | "STARTUP_FAILURE" => Checks::Fail,
            "SUCCESS" | "NEUTRAL" | "SKIPPED" if c.status.as_deref() != Some("IN_PROGRESS") => {
                Checks::Pass
            }
            _ => Checks::Pending,
        }
    };
    let all: Vec<Checks> = raw.status_check_rollup.iter().map(verdict).collect();
    let checks = if all.is_empty() {
        None
    } else if all.contains(&Checks::Fail) {
        Some(Checks::Fail)
    } else if all.contains(&Checks::Pending) {
        Some(Checks::Pending)
    } else {
        Some(Checks::Pass)
    };
    let count = |st: &str| raw.latest_reviews.iter().filter(|r| r.state == st).count() as u32;
    Some(Status {
        state,
        checks,
        review,
        approvals: count("APPROVED"),
        changes: count("CHANGES_REQUESTED"),
        title: raw.title,
        number: raw.number,
        url: raw.url,
        head_ref: raw.head_ref_name,
        author: raw.author.map(Login::id).unwrap_or_default(),
        additions: raw.additions,
        deletions: raw.deletions,
        updated_at: raw.updated_at,
        review_requests: raw.review_requests.into_iter().map(Login::id).collect(),
        reviews: raw
            .reviews
            .into_iter()
            .map(|r| ReviewBy {
                author: r.author.map(Login::id).unwrap_or_default(),
                state: r.state,
                submitted_at: r.submitted_at.unwrap_or_default(),
            })
            .collect(),
        last_commit: raw
            .commits
            .into_iter()
            .map(|c| c.committed_date)
            .max_by(|a, b| utc(a).cmp(utc(b)))
            .unwrap_or_default(),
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
    /// opened from the session's branch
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
/// GitHub user `me`. CI failing outranks the review verdict; drafts stay drafts.
/// shortcut: one GitHub account for all agents, so "reviewed by this session" = "reviewed
/// by `me` after `since`"; upgrade once reviews are attributed from the agent's history.
pub fn classify(pr: &Status, me: &str, branch: &str, since: &str) -> Class {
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
    let relation = if !branch.is_empty() && pr.head_ref == branch {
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

/// Runs `gh` (in `cwd` when given): stdout, or stderr / spawn error.
fn gh(args: &[&str], cwd: Option<&std::path::Path>) -> Result<String, String> {
    let mut cmd = Command::new("gh");
    cmd.args(args).env("GH_PROMPT_DISABLED", "1");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    match cmd.output() {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// The login `gh` is authenticated as; None when gh is missing or not authed.
pub fn fetch_login() -> Option<String> {
    let out = gh(&["api", "user", "--jq", ".login"], None).ok()?;
    let login = out.trim();
    (!login.is_empty()).then(|| login.to_string())
}

/// PRs in any state opened from `branch` in the repo checked out at `cwd`. Errors → empty.
pub fn list_by_head(cwd: &std::path::Path, branch: &str) -> Vec<Status> {
    let args = [
        "pr", "list", "--head", branch, "--state", "all", "--json", PR_FIELDS,
    ];
    gh(&args, Some(cwd))
        .map(|out| parse_list(&out))
        .unwrap_or_default()
}

/// Fetches the status of a `pr` / `issue` artifact. Any failure (gh missing,
/// not authed, no access) → None; the first one is logged, the rest are silent.
pub fn fetch(kind: &str, url: &str) -> Option<Status> {
    let args: &[&str] = match kind {
        "pr" => &["pr", "view", url, "--json", PR_FIELDS],
        "issue" => &["issue", "view", url, "--json", "state,title"],
        _ => return None,
    };
    let err = match gh(args, None) {
        Ok(out) => return parse(&out),
        Err(e) => e,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| eprintln!("[github] no PR/issue status (gh {kind} view {url}): {err}"));
    None
}

/// `https://github.com/<owner>/<repo>/(pull|issues)/<n>…` → `repo#n`.
pub fn short_ref(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/")?;
    let mut it = rest.split(['/', '#', '?']);
    let (_owner, repo, kind, n) = (it.next()?, it.next()?, it.next()?, it.next()?);
    let ok =
        matches!(kind, "pull" | "issues") && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| format!("{repo}#{n}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_pr_with_passing_check() {
        let j = r#"{"isDraft":false,"reviewDecision":"","state":"MERGED","statusCheckRollup":[{"__typename":"CheckRun","conclusion":"SUCCESS","name":"check","status":"COMPLETED"}]}"#;
        let s = parse(j).expect("valid");
        assert_eq!(s.state, State::Merged);
        assert_eq!(s.checks, Some(Checks::Pass));
        assert_eq!(s.review, None);
    }

    #[test]
    fn draft_pr_failing_and_pending_checks() {
        let j = r#"{"isDraft":true,"reviewDecision":"CHANGES_REQUESTED","state":"OPEN","statusCheckRollup":[
            {"__typename":"CheckRun","conclusion":"","status":"IN_PROGRESS"},
            {"__typename":"StatusContext","state":"FAILURE"}]}"#;
        let s = parse(j).expect("valid");
        assert_eq!(s.state, State::Draft);
        assert_eq!(s.checks, Some(Checks::Fail));
        assert_eq!(s.review, Some(Review::ChangesRequested));
        assert_eq!((s.approvals, s.changes), (0, 0));
    }

    #[test]
    fn title_and_review_counts() {
        let j = r#"{"state":"OPEN","isDraft":false,"title":"Fix it","latestReviews":[
            {"author":{"login":"a"},"state":"APPROVED"},
            {"author":{"login":"b"},"state":"APPROVED"},
            {"author":{"login":"c"},"state":"CHANGES_REQUESTED"},
            {"author":{"login":"d"},"state":"COMMENTED"}]}"#;
        let s = parse(j).expect("valid");
        assert_eq!(s.title, "Fix it");
        assert_eq!((s.approvals, s.changes), (2, 1));
    }

    #[test]
    fn short_refs() {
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
    fn open_pr_pending_no_checks_review_required() {
        let pending = r#"{"isDraft":false,"reviewDecision":"REVIEW_REQUIRED","state":"OPEN","statusCheckRollup":[
            {"__typename":"CheckRun","conclusion":"SUCCESS","status":"COMPLETED"},
            {"__typename":"StatusContext","state":"PENDING"}]}"#;
        let s = parse(pending).expect("valid");
        assert_eq!(s.state, State::Open);
        assert_eq!(s.checks, Some(Checks::Pending));
        assert_eq!(s.review, Some(Review::Required));
        let none = r#"{"isDraft":false,"reviewDecision":"APPROVED","state":"CLOSED","statusCheckRollup":[]}"#;
        let s = parse(none).expect("valid");
        assert_eq!((s.state, s.checks), (State::Closed, None));
        assert_eq!(s.review, Some(Review::Approved));
    }

    #[test]
    fn issue_states_and_garbage() {
        assert_eq!(
            parse(r#"{"state":"OPEN"}"#).map(|s| s.state),
            Some(State::Open)
        );
        assert_eq!(
            parse(r#"{"state":"CLOSED"}"#).map(|s| s.state),
            Some(State::Closed)
        );
        assert_eq!(parse(r#"{"state":"WEIRD"}"#), None);
        assert_eq!(parse("not json"), None);
    }

    /// Trimmed `gh pr list --head feat/x --state all --json <PR_FIELDS>` output.
    const LIST: &str = r#"[{
        "number":47,"url":"https://github.com/o/r/pull/47","title":"Batch PTY writes",
        "state":"OPEN","isDraft":false,"reviewDecision":"CHANGES_REQUESTED","headRefName":"feat/x",
        "author":{"id":"U1","is_bot":false,"login":"me","name":"Me"},
        "additions":18,"deletions":6,"updatedAt":"2026-10-27T12:39:27Z",
        "reviewRequests":[{"__typename":"User","login":"alice"},{"__typename":"Team","name":"core"}],
        "reviews":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED","submittedAt":"2026-10-27T10:00:00Z"}],
        "latestReviews":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED"}],
        "statusCheckRollup":[{"__typename":"CheckRun","conclusion":"SUCCESS","status":"COMPLETED"}],
        "commits":[{"committedDate":"2026-10-27T11:00:00Z"},{"committedDate":"2026-10-27T08:00:00Z"}]
    },{"state":"BOGUS"}]"#;

    fn pr(json: &str) -> Status {
        parse(json).expect("valid")
    }

    #[test]
    fn list_parses_new_fields() {
        let v = parse_list(LIST);
        assert_eq!(v.len(), 1, "bad entries are dropped");
        let p = &v[0];
        assert_eq!((p.number, p.head_ref.as_str()), (47, "feat/x"));
        assert_eq!((p.author.as_str(), p.additions, p.deletions), ("me", 18, 6));
        assert_eq!(p.updated_at, "2026-10-27T12:39:27Z");
        assert_eq!(p.review_requests, ["alice", "core"]);
        assert_eq!(p.reviews[0].author, "bob");
        assert_eq!(p.reviews[0].submitted_at, "2026-10-27T10:00:00Z");
        assert_eq!(p.last_commit, "2026-10-27T11:00:00Z");
        assert_eq!(parse_list("nope"), vec![]);
    }

    #[test]
    fn classify_groups() {
        let c = |j: &str| classify(&pr(j), "me", "", "").group;
        let listed = &parse_list(LIST)[0];
        assert_eq!(
            classify(listed, "me", "", "").group,
            Group::ChangesRequested
        );
        assert_eq!(
            c(
                r#"{"state":"OPEN","reviewDecision":"CHANGES_REQUESTED","statusCheckRollup":[{"state":"FAILURE"}]}"#
            ),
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
            c(r#"{"state":"OPEN","isDraft":true,"statusCheckRollup":[{"state":"FAILURE"}]}"#),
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
            "reviews":[{"author":{"login":"me"},"state":"COMMENTED","submittedAt":"2026-10-27T09:00:00Z"},
                       {"author":{"login":"me"},"state":"APPROVED","submittedAt":"2026-10-27T10:00:00Z"}],
            "commits":[{"committedDate":"2026-10-27T11:00:00Z"}]}"#;
        let since = "2026-10-27T08:00:00+00:00";
        // own branch wins over anything else
        let own = classify(&pr(reviewed), "me", "other", since);
        assert_eq!((own.relation, own.re_review), (Relation::Authored, false));
        // reviewed in this session, then the author pushed → re-review
        let rv = classify(&pr(reviewed), "me", "feat/x", since);
        assert_eq!((rv.relation, rv.re_review), (Relation::Reviewed, true));
        // review before the session started → only viewed
        let old = classify(&pr(reviewed), "me", "feat/x", "2026-10-27T10:30:00+00:00");
        assert_eq!((old.relation, old.re_review), (Relation::Viewed, false));
        // someone else's review only → viewed
        let other = classify(&pr(reviewed), "bob", "feat/x", since);
        assert_eq!(other.relation, Relation::Viewed);
        // no push after the review → no re-review; merged → no re-review
        let quiet = reviewed.replace("11:00:00Z", "09:30:00Z");
        assert!(!classify(&pr(&quiet), "me", "feat/x", since).re_review);
        let merged = reviewed.replace(r#""OPEN""#, r#""MERGED""#);
        assert!(!classify(&pr(&merged), "me", "feat/x", since).re_review);
        // a pending (unsubmitted) review doesn't count
        let pending = r#"{"state":"OPEN","reviews":[{"author":{"login":"me"},"state":"PENDING"}]}"#;
        assert_eq!(
            classify(&pr(pending), "me", "x", "").relation,
            Relation::Viewed
        );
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

    #[test]
    fn fetch_skips_non_github_kinds() {
        assert_eq!(fetch("link", "https://example.com"), None);
    }
}
