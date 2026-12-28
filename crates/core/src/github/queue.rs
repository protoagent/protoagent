//! Open issues and PRs of one repository, oldest first: the work queues triggers read.
//! Read-only and stateless. The functions take a `Client`, so a caller clones it out of the
//! poller and holds no lock during the request.

use super::actions::{graphql_error, lit};
use super::auth::{post, Client};
use super::query::{parse_rate, Rate, RATE_FLOOR};
use serde_json::Value;

/// GitHub's page size; a `limit` outside `1..=MAX_ITEMS` is clamped to it.
pub const MAX_ITEMS: u32 = 100;

/// One answer: the items and what is left of the API budget after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue<T> {
    pub items: Vec<T>,
    pub rate: Option<Rate>,
}

impl<T> Queue<T> {
    /// Fewer than `RATE_FLOOR` points are left: send no other query before this time (RFC 3339).
    pub fn pause_until(&self) -> Option<&str> {
        let r = self.rate.as_ref()?;
        (r.remaining < RATE_FLOOR).then_some(r.reset_at.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueIssue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePr {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
    pub labels: Vec<String>,
    /// branch name; for a PR from a fork, the branch is in the fork
    pub head_ref: String,
    pub head_oid: String,
}

/// The oldest open issues, with `label` if given. One request.
pub fn list_open_issues(
    client: &Client,
    owner: &str,
    repo: &str,
    label: Option<&str>,
    limit: u32,
) -> Result<Queue<QueueIssue>, String> {
    let q = query("issues", "", owner, repo, label, limit);
    parse_issues(&post(&client.token, &q).map_err(|e| e.to_string())?)
}

/// The oldest open PRs, drafts included, with `label` if given. One request.
pub fn list_open_prs(
    client: &Client,
    owner: &str,
    repo: &str,
    label: Option<&str>,
    limit: u32,
) -> Result<Queue<QueuePr>, String> {
    let fields = "headRefName headRefOid";
    let q = query("pullRequests", fields, owner, repo, label, limit);
    parse_prs(&post(&client.token, &q).map_err(|e| e.to_string())?)
}

fn query(
    connection: &str,
    fields: &str,
    owner: &str,
    repo: &str,
    label: Option<&str>,
    limit: u32,
) -> String {
    let labels = label.map_or_else(String::new, |l| format!("labels: [{}], ", lit(l)));
    format!(
        "query {{ repository(owner: {}, name: {}) {{
  {connection}(first: {}, states: [OPEN], {labels}orderBy: {{field: CREATED_AT, direction: ASC}}) {{
    nodes {{ number title body url labels(first: 100) {{ nodes {{ name }} }} {fields} }}
  }}
}} rateLimit {{ cost remaining resetAt }} }}",
        lit(owner),
        lit(repo),
        limit.clamp(1, MAX_ITEMS)
    )
}

fn parse_issues(body: &str) -> Result<Queue<QueueIssue>, String> {
    parse(body, "issues", |n| {
        Some(QueueIssue {
            number: n["number"].as_u64()?,
            title: text(n, "title"),
            body: text(n, "body"),
            url: text(n, "url"),
            labels: labels(n),
        })
    })
}

fn parse_prs(body: &str) -> Result<Queue<QueuePr>, String> {
    parse(body, "pullRequests", |n| {
        Some(QueuePr {
            number: n["number"].as_u64()?,
            title: text(n, "title"),
            body: text(n, "body"),
            url: text(n, "url"),
            labels: labels(n),
            head_ref: text(n, "headRefName"),
            head_oid: text(n, "headRefOid"),
        })
    })
}

fn parse<T>(
    body: &str,
    connection: &str,
    item: impl Fn(&Value) -> Option<T>,
) -> Result<Queue<T>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if let Some(e) = graphql_error(&v) {
        return Err(e);
    }
    let nodes = v["data"]["repository"][connection]["nodes"]
        .as_array()
        .ok_or("no data in the response")?;
    Ok(Queue {
        items: nodes.iter().filter_map(item).collect(),
        rate: parse_rate(&v),
    })
}

fn text(node: &Value, key: &str) -> String {
    node[key].as_str().unwrap_or_default().to_string()
}

fn labels(node: &Value) -> Vec<String> {
    (node["labels"]["nodes"].as_array().into_iter().flatten())
        .filter_map(|l| Some(l["name"].as_str()?.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_escapes_filters_and_clamps() {
        let q = query("issues", "", "o", "r", Some(r#"x"] } evil"#), 5);
        assert!(q.contains(r#"repository(owner: "o", name: "r")"#), "{q}");
        assert!(q.contains(r#"labels: ["x\"] } evil"]"#), "{q}");
        assert!(q.contains("issues(first: 5, states: [OPEN]"), "{q}");
        assert!(q.contains("CREATED_AT, direction: ASC"), "{q}");
        let q = query("pullRequests", "headRefOid", "o", "r", None, 1000);
        assert!(q.contains("pullRequests(first: 100, "), "{q}");
        assert!(!q.contains("labels: ["), "{q}");
        assert!(query("issues", "", "o", "r", None, 0).contains("first: 1,"));
    }

    #[test]
    fn issues_from_a_response() {
        let body = r#"{"data":{"repository":{"issues":{"nodes":[
            {"number":7,"title":"Fix it","body":"It is\nbroken","url":"https://github.com/o/r/issues/7",
             "labels":{"nodes":[{"name":"ready"},{"name":"bug"}]}},
            null,
            {"number":9,"title":"T","body":"","url":"u","labels":null}]}},
            "rateLimit":{"cost":1,"remaining":4999,"resetAt":"2026-12-28T12:00:00Z"}}}"#;
        let q = parse_issues(body).expect("ok");
        assert_eq!(
            q.items[0],
            QueueIssue {
                number: 7,
                title: "Fix it".into(),
                body: "It is\nbroken".into(),
                url: "https://github.com/o/r/issues/7".into(),
                labels: vec!["ready".into(), "bug".into()],
            }
        );
        assert_eq!((q.items.len(), q.items[1].labels.len()), (2, 0));
        assert_eq!(q.pause_until(), None);
    }

    #[test]
    fn prs_from_a_response_and_the_rate_floor() {
        let body = |remaining: u64| {
            format!(
                r#"{{"data":{{"repository":{{"pullRequests":{{"nodes":[
                {{"number":3,"title":"P","body":"b","url":"u","labels":{{"nodes":[]}},
                 "headRefName":"feat/x","headRefOid":"abc"}}]}}}},
                "rateLimit":{{"cost":1,"remaining":{remaining},"resetAt":"2026-12-28T12:00:00Z"}}}}}}"#
            )
        };
        let q = parse_prs(&body(RATE_FLOOR)).expect("ok");
        assert_eq!(
            (q.items[0].head_ref.as_str(), q.items[0].head_oid.as_str()),
            ("feat/x", "abc")
        );
        assert_eq!(q.pause_until(), None);
        let low = parse_prs(&body(RATE_FLOOR - 1)).expect("ok");
        assert_eq!(low.items.len(), 1, "the paid answer is kept");
        assert_eq!(low.pause_until(), Some("2026-12-28T12:00:00Z"));
    }

    #[test]
    fn errors_are_not_an_empty_queue() {
        let gone = r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND",
            "path":["repository"],"message":"Could not resolve to a Repository"}]}"#;
        assert_eq!(
            parse_issues(gone),
            Err("Could not resolve to a Repository".into())
        );
        assert!(parse_prs(r#"{"data":null}"#).is_err());
        assert!(parse_prs("<html>").is_err());
    }
}
