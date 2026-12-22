//! What GitHub says about one PR or issue: the parsed GraphQL node, and how a PR relates to a
//! session (`classify`, `summarize`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// PR only: reviewers whose latest review approves / requests changes (and who were not
    /// asked to review again)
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
    /// issue only: why it was closed (COMPLETED | NOT_PLANNED | DUPLICATE); empty while open,
    /// for a PR, and in caches older than this field
    #[serde(default)]
    pub state_reason: String,
}

impl Status {
    /// A PR always has a head branch, an issue never does.
    pub fn is_issue(&self) -> bool {
        self.head_ref.is_empty()
    }

    /// A closed issue cached before `state_reason` existed: refetch it once.
    pub fn needs_reason(&self) -> bool {
        self.is_issue() && self.state == State::Closed && self.state_reason.is_empty()
    }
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
    state_reason: Option<String>,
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

pub(super) fn parse_value(v: &Value) -> Option<Status> {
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
    // GitHub sends null for issues closed before reasons existed and shows them as completed;
    // a non-empty reason also keeps `interval` from refetching them forever
    let state_reason = match (raw.head_ref_name.is_none(), state) {
        (true, State::Closed) => raw.state_reason.unwrap_or_else(|| "COMPLETED".into()),
        _ => raw.state_reason.unwrap_or_default(),
    };
    let review_requests: Vec<String> = items(raw.review_requests)
        .filter_map(|r| r.requested_reviewer)
        .map(Login::id)
        .collect();
    let latest: Vec<(String, String)> = items(raw.latest_reviews)
        .filter_map(|r| Some((r.state?, r.author.map(Login::id).unwrap_or_default())))
        .collect();
    let approvals = latest.iter().filter(|(s, _)| s == "APPROVED").count() as u32;
    // a reviewer asked to review again no longer blocks on their old "changes requested"
    let requested: Vec<&String> = latest
        .iter()
        .filter(|(s, _)| s == "CHANGES_REQUESTED")
        .map(|(_, who)| who)
        .collect();
    let changes = requested
        .iter()
        .filter(|who| !review_requests.contains(who))
        .count() as u32;
    let asked_again = !requested.is_empty() && changes == 0;
    let review = match raw.review_decision.as_deref() {
        Some("APPROVED") => Some(Review::Approved),
        Some("CHANGES_REQUESTED") if asked_again && approvals > 0 => Some(Review::Approved),
        Some("CHANGES_REQUESTED") if asked_again => Some(Review::Required),
        Some("CHANGES_REQUESTED") => Some(Review::ChangesRequested),
        Some("REVIEW_REQUIRED") => Some(Review::Required),
        // no required reviews on the branch: GitHub gives no decision, the reviews decide
        _ if changes > 0 => Some(Review::ChangesRequested),
        _ if approvals > 0 => Some(Review::Approved),
        _ => None,
    };
    Some(Status {
        state,
        checks,
        review,
        approvals,
        changes,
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
        review_requests,
        reviews: items(raw.reviews)
            .map(|r| ReviewBy {
                author: r.author.map(Login::id).unwrap_or_default(),
                state: r.state.unwrap_or_default(),
                submitted_at: r.submitted_at.unwrap_or_default(),
            })
            .collect(),
        last_commit: last.and_then(|c| c.committed_date).unwrap_or_default(),
        mergeable: raw.mergeable.unwrap_or_default(),
        state_reason,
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
    let mine = (!me.is_empty())
        .then(|| {
            pr.reviews
                .iter()
                .filter(|r| r.author == me && r.state != "PENDING")
                .map(|r| utc(&r.submitted_at))
                .filter(|t| *t >= utc(since))
                .max()
        })
        .flatten();
    let opened_since = !pr.created_at.is_empty() && utc(&pr.created_at) >= utc(since);
    let by_me = !me.is_empty() && pr.author == me;
    let relation = if (!branch.is_empty() && pr.head_ref == branch)
        || (by_me && (created || (branch.is_empty() && opened_since)))
    {
        Relation::Authored
    } else if !by_me && mine.is_some() {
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;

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
    fn re_requested_changes_do_not_block() {
        // #417: two approvals, the reviewers who requested changes were asked again
        let j = r#"{"state":"OPEN","reviewDecision":"CHANGES_REQUESTED","latestReviews":{"nodes":[
            {"author":{"login":"a"},"state":"APPROVED"},
            {"author":{"login":"b"},"state":"APPROVED"},
            {"author":{"login":"c"},"state":"CHANGES_REQUESTED"}]},
            "reviewRequests":{"nodes":[{"requestedReviewer":{"login":"c"}}]}}"#;
        let s = parse(j).expect("valid");
        assert_eq!(
            (s.review, s.approvals, s.changes),
            (Some(Review::Approved), 2, 0)
        );
        let no_approvals = j.replace("APPROVED", "COMMENTED");
        assert_eq!(
            parse(&no_approvals).expect("valid").review,
            Some(Review::Required)
        );
        let not_asked = j.replace(r#"Reviewer":{"login":"c"}"#, r#"Reviewer":{"login":"d"}"#);
        let s = parse(&not_asked).expect("valid");
        assert_eq!((s.review, s.changes), (Some(Review::ChangesRequested), 1));
    }

    #[test]
    fn no_decision_falls_back_to_reviews() {
        // a repo without required reviews: reviewDecision is null even when approved
        let j = r#"{"state":"OPEN","reviewDecision":null,"latestReviews":{"nodes":[
            {"author":{"login":"a"},"state":"APPROVED"}]}}"#;
        assert_eq!(parse(j).expect("valid").review, Some(Review::Approved));
        let changes = j.replace("APPROVED", "CHANGES_REQUESTED");
        assert_eq!(
            parse(&changes).expect("valid").review,
            Some(Review::ChangesRequested)
        );
        let none = j.replace("APPROVED", "COMMENTED");
        assert_eq!(parse(&none).expect("valid").review, None);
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
    pub(in crate::github) const PR47: &str = r#"{
        "number":47,"url":"https://github.com/o/r/pull/47","title":"Batch PTY writes",
        "state":"OPEN","isDraft":false,"reviewDecision":"CHANGES_REQUESTED","headRefName":"feat/x",
        "author":{"login":"me"},"additions":18,"deletions":6,"updatedAt":"2026-10-27T12:39:27Z",
        "comments":{"totalCount":4},
        "reviewRequests":{"nodes":[{"requestedReviewer":{"login":"alice"}},{"requestedReviewer":{"name":"core"}},{"requestedReviewer":null}]},
        "reviews":{"nodes":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED","submittedAt":"2026-10-27T10:00:00Z"}]},
        "latestReviews":{"nodes":[{"author":{"login":"bob"},"state":"CHANGES_REQUESTED"}]},
        "commits":{"nodes":[{"commit":{"committedDate":"2026-10-27T11:00:00Z","statusCheckRollup":{"state":"SUCCESS"}}}]}
    }"#;

    pub(in crate::github) fn pr(json: &str) -> Status {
        parse(json).expect("valid")
    }

    #[test]
    fn issue_state_reason() {
        let open = pr(r#"{"state":"OPEN","stateReason":null,"comments":{"totalCount":3}}"#);
        assert!(open.is_issue() && open.state_reason.is_empty());
        assert_eq!(open.comments, 3);
        let np = pr(r#"{"state":"CLOSED","stateReason":"NOT_PLANNED"}"#);
        assert_eq!(np.state_reason, "NOT_PLANNED");
        let legacy = pr(r#"{"state":"CLOSED","stateReason":null}"#);
        assert_eq!(
            legacy.state_reason, "COMPLETED",
            "GitHub shows these as completed"
        );
        assert!(!legacy.needs_reason());
        let closed_pr = pr(r#"{"state":"CLOSED","headRefName":"b"}"#);
        assert!(!closed_pr.is_issue() && !closed_pr.needs_reason());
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
        // commenting on own pre-existing PR does not make us a reviewer
        let own_comment = r#"{"state":"OPEN","headRefName":"other","author":{"login":"me"},
            "createdAt":"2026-10-26T09:00:00Z",
            "reviews":{"nodes":[{"author":{"login":"me"},"state":"COMMENTED","submittedAt":"2026-10-27T09:00:00Z"}]},
            "commits":{"nodes":[{"commit":{"committedDate":"2026-10-27T11:00:00Z"}}]}}"#;
        let oc = classify(&pr(own_comment), "me", "", since, false);
        assert_eq!((oc.relation, oc.re_review), (Relation::Viewed, false));
        // empty viewer login never matches an empty review author (e.g. deleted user)
        let ghost = r#"{"state":"OPEN","headRefName":"other","author":{"login":"ivan"},
            "reviews":{"nodes":[{"author":null,"state":"COMMENTED","submittedAt":"2026-10-27T09:00:00Z"}]}}"#;
        assert_eq!(
            classify(&pr(ghost), "", "", since, false).relation,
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
