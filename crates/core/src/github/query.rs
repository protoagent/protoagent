//! The batched GraphQL query, its answer as cache entries, when each entry is due again, and
//! the disk cache.

use super::status::{parse_value, State, Status};
use super::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Aliases per request (github.md §4); more targets → several requests.
pub const MAX_ALIASES: usize = 50;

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
  number url title state stateReason updatedAt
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
    (entries, parse_rate(&v))
}

/// `rateLimit { cost remaining resetAt }` of a response.
pub(super) fn parse_rate(v: &Value) -> Option<Rate> {
    let r = &v["data"]["rateLimit"];
    r["remaining"].as_u64().map(|remaining| Rate {
        cost: r["cost"].as_u64().unwrap_or_default(),
        remaining,
        reset_at: r["resetAt"].as_str().unwrap_or_default().to_string(),
    })
}

/// Seconds between refreshes of an entry, None = never again (github.md §5).
fn interval(e: &Entry) -> Option<u64> {
    if !e.error.is_empty() {
        return Some(600);
    }
    // merged / closed is final
    // shortcut: §5 also wants a daily re-check while the inspector shows it; add with the card
    let done = |s: &Status| matches!(s.state, State::Merged | State::Closed) && !s.needs_reason();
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
    let mut seen = std::collections::HashSet::with_capacity(keys.len());
    let mut due: Vec<String> = Vec::new();
    for k in keys {
        let stale = cache.get(k).is_none_or(|e| {
            interval(e).is_some_and(|i| now >= e.fetched_at + if focused { i } else { i * 5 })
        });
        if stale && seen.insert(k.as_str()) {
            due.push(k.clone());
        }
    }
    due
}

/// `<home>/cache/github.json`: derived data, safe to delete.
pub fn cache_path(home: &std::path::Path) -> std::path::PathBuf {
    home.join("cache").join("github.json")
}

/// The disk cache; a missing or damaged file is an empty cache (it refills on the next poll).
pub fn load_cache(home: &std::path::Path) -> Cache {
    std::fs::read(cache_path(home))
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

/// Drops cache entries not refreshed for 30 days.
/// shortcut: §5 drops only entries no artifact refers to; age alone is close enough while
/// final (merged) entries are the only ones that stop refreshing.
pub(crate) fn prune_cache(cache: &mut Cache, now: u64) {
    cache.retain(|_, e| now.saturating_sub(e.fetched_at) < 30 * 86_400);
}

/// Serializes and atomically writes `cache` to disk (intended to run outside the poller mutex).
pub(crate) fn write_cache(home: &std::path::Path, cache: &Cache) {
    if let Ok(data) = serde_json::to_vec(cache) {
        if let Err(e) = crate::paths::atomic_write(&cache_path(home), &data) {
            eprintln!("[github] cache not saved: {e}");
        }
    }
}

/// Writes the cache, dropping entries not refreshed for 30 days.
pub fn save_cache(home: &std::path::Path, cache: &mut Cache, now: u64) {
    prune_cache(cache, now);
    write_cache(home, cache);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::status::tests::{pr, PR47};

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
                    ..pr(r#"{"state":"OPEN","headRefName":"b"}"#)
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
    fn a_closed_issue_without_a_reason_is_refetched_once() {
        let entry = |json: &str| Entry {
            fetched_at: 0,
            prs: vec![pr(json)],
            error: String::new(),
        };
        // cached before `stateReason` was fetched
        let mut old = entry(r#"{"state":"CLOSED"}"#);
        old.prs[0].state_reason.clear();
        let cache: Cache = [
            ("old", old),
            (
                "new",
                entry(r#"{"state":"CLOSED","stateReason":"NOT_PLANNED"}"#),
            ),
            ("null", entry(r#"{"state":"CLOSED","stateReason":null}"#)),
            ("pr", entry(r#"{"state":"CLOSED","headRefName":"b"}"#)),
        ]
        .into_iter()
        .map(|(k, e)| (k.to_string(), e))
        .collect();
        let keys = ["old", "new", "null", "pr"].map(String::from);
        assert_eq!(plan(&cache, &keys, 9999, true, false), ["old"]);
    }

    #[test]
    fn a_cache_without_state_reason_still_loads() {
        let old = r#"{"https://github.com/o/r/issues/1":{"fetched_at":5,"prs":[{
            "state":"Closed","checks":null,"review":null,"title":"t","approvals":0,"changes":0,
            "number":1,"url":"u","head_ref":"","author":"a","additions":0,"deletions":0,
            "updated_at":"","comments":2,"review_requests":[],"reviews":[],"last_commit":""}]}}"#;
        let c: Cache = serde_json::from_str(old).expect("old cache format loads");
        let s = &c["https://github.com/o/r/issues/1"].prs[0];
        assert_eq!((s.comments, s.state_reason.as_str()), (2, ""));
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
}
