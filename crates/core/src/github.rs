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
}

#[derive(Deserialize)]
struct ReviewEntry {
    #[serde(default)]
    state: String,
}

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

/// Parses `gh pr view --json state,isDraft,statusCheckRollup,reviewDecision,title,latestReviews`
/// or `gh issue view --json state,title` output.
pub fn parse(json: &str) -> Option<Status> {
    let raw: Raw = serde_json::from_str(json).ok()?;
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
    })
}

/// Fetches the status of a `pr` / `issue` artifact. Any failure (gh missing,
/// not authed, no access) → None; the first one is logged, the rest are silent.
pub fn fetch(kind: &str, url: &str) -> Option<Status> {
    let args: &[&str] = match kind {
        "pr" => &[
            "pr",
            "view",
            url,
            "--json",
            "state,isDraft,statusCheckRollup,reviewDecision,title,latestReviews",
        ],
        "issue" => &["issue", "view", url, "--json", "state,title"],
        _ => return None,
    };
    let out = Command::new("gh")
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .output();
    let err = match out {
        Ok(o) if o.status.success() => return parse(&String::from_utf8_lossy(&o.stdout)),
        Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
        Err(e) => e.to_string(),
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

    #[test]
    fn fetch_skips_non_github_kinds() {
        assert_eq!(fetch("link", "https://example.com"), None);
    }
}
