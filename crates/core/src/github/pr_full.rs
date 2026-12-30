//! Full Pull Request overview (GraphQL) and per-file REST diff fallback for the built-in PR Viewer.
//! Blocking: call off the UI thread.

use super::actions::{job_log, log_tail, merge_method, CiLog};
use super::auth::{api, post, Client};
use super::status::State;
use super::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum bytes returned for one file's unified patch (well below `MAX_FRAME = 4 MiB`).
pub const MAX_PATCH_BYTES: usize = 1_500_000;

fn lit(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLabel {
    pub name: String,
    #[serde(default)]
    pub color: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrComment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrReview {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub submitted_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrThread {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub is_resolved: bool,
    #[serde(default)]
    pub is_outdated: bool,
    #[serde(default)]
    pub comments: Vec<PrComment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFileEntry {
    pub path: String,
    #[serde(default)]
    pub change_type: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub viewed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCommit {
    pub oid: String,
    pub short_oid: String,
    #[serde(default)]
    pub message_headline: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub committed_date: String,
    #[serde(default)]
    pub checks_state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCheckRun {
    pub name: String,
    #[serde(default)]
    pub workflow: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub conclusion: String,
    #[serde(default)]
    pub details_url: String,
    #[serde(default)]
    pub job_id: Option<u64>,
    #[serde(default)]
    pub workflow_run_id: Option<u64>,
}

/// Full PR metadata, conversation, threads, file list (without patches), commits, and checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrOverview {
    pub id: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub state: State,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub mergeable: String,
    #[serde(default)]
    pub review_decision: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub head_ref: String,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default)]
    pub head_oid: String,
    #[serde(default)]
    pub base_oid: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub merged_at: String,
    #[serde(default)]
    pub merge_method: Option<String>,
    #[serde(default)]
    pub labels: Vec<PrLabel>,
    #[serde(default)]
    pub reviews: Vec<PrReview>,
    #[serde(default)]
    pub requested_reviewers: Vec<String>,
    #[serde(default)]
    pub comments: Vec<PrComment>,
    #[serde(default)]
    pub threads: Vec<PrThread>,
    #[serde(default)]
    pub files: Vec<PrFileEntry>,
    #[serde(default)]
    pub commits: Vec<PrCommit>,
    #[serde(default)]
    pub checks: Vec<PrCheckRun>,
}

/// Unified diff of a single file in a PR, fetched via local git fast-path or GitHub REST fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFileDiff {
    pub path: String,
    #[serde(default)]
    pub unified: String,
    /// `"local_git"` or `"github_rest"`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub truncated: bool,
}

/// Before/after raw image bytes (base64-encoded) for a changed image file in a PR.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrImageDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_b64: Option<String>,
}

pub fn overview_query(owner: &str, repo: &str, number: u64) -> String {
    format!(
        "query {{ repository(owner: {}, name: {}) {{
  mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
  pullRequest(number: {number}) {{
    id number url title body state isDraft mergeable reviewDecision
    headRefName baseRefName headRefOid baseRefOid
    additions deletions changedFiles createdAt updatedAt mergedAt
    author {{ login }}
    labels(first: 20) {{ nodes {{ name color }} }}
    comments(first: 50) {{ nodes {{ id author {{ login }} body createdAt }} }}
    reviews(first: 30) {{ nodes {{ id author {{ login }} state body submittedAt }} }}
    reviewRequests(first: 20) {{ nodes {{ requestedReviewer {{ ... on User {{ login }} ... on Team {{ name }} }} }} }}
    reviewThreads(first: 50) {{ nodes {{
      id path line isResolved isOutdated
      comments(first: 20) {{ nodes {{ id author {{ login }} body createdAt }} }}
    }} }}
    files(first: 100) {{ nodes {{ path changeType additions deletions viewerViewedState }} }}
    commits(first: 50) {{ nodes {{ commit {{
      oid abbreviatedOid messageHeadline committedDate
      author {{ name user {{ login }} }}
      statusCheckRollup {{ state }}
    }} }} }}
    headCommit: commits(last: 1) {{ nodes {{ commit {{
      checkSuites(first: 25) {{ nodes {{
        workflowRun {{ databaseId workflow {{ name }} }}
        checkRuns(first: 50, filterBy: {{checkType: LATEST}}) {{ nodes {{
          name status conclusion detailsUrl databaseId
        }} }}
      }} }}
    }} }} }}
  }}
}} }}",
        lit(owner),
        lit(repo)
    )
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

fn nodes(v: &Value) -> &[Value] {
    v["nodes"].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn parse_overview(body: &str) -> Result<PrOverview, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if let Some(err) = v["errors"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|e| e["message"].as_str())
    {
        return Err(err.to_string());
    }
    let r = &v["data"]["repository"];
    let p = &r["pullRequest"];
    let id = s(p, "id");
    if id.is_empty() {
        return Err("PR not found".into());
    }
    let is_draft = p["isDraft"].as_bool().unwrap_or(false);
    let state = match p["state"].as_str().unwrap_or_default() {
        "MERGED" => State::Merged,
        "CLOSED" => State::Closed,
        _ if is_draft => State::Draft,
        _ => State::Open,
    };
    let flag = |k: &str| r[k].as_bool().unwrap_or(false);
    let merge_method = merge_method(
        flag("mergeCommitAllowed"),
        flag("squashMergeAllowed"),
        flag("rebaseMergeAllowed"),
    )
    .map(String::from);

    let labels = nodes(&p["labels"])
        .iter()
        .map(|l| PrLabel {
            name: s(l, "name"),
            color: s(l, "color"),
        })
        .collect();

    let parse_comment = |c: &Value| PrComment {
        id: s(c, "id"),
        author: s(&c["author"], "login"),
        body: s(c, "body"),
        created_at: s(c, "createdAt"),
    };

    let comments = nodes(&p["comments"]).iter().map(parse_comment).collect();

    let reviews = nodes(&p["reviews"])
        .iter()
        .map(|rv| PrReview {
            id: s(rv, "id"),
            author: s(&rv["author"], "login"),
            state: s(rv, "state"),
            body: s(rv, "body"),
            submitted_at: s(rv, "submittedAt"),
        })
        .collect();

    let requested_reviewers = nodes(&p["reviewRequests"])
        .iter()
        .filter_map(|req| {
            let r = &req["requestedReviewer"];
            let login = s(r, "login");
            if !login.is_empty() {
                Some(login)
            } else {
                let name = s(r, "name");
                (!name.is_empty()).then_some(name)
            }
        })
        .collect();

    let threads = nodes(&p["reviewThreads"])
        .iter()
        .map(|th| PrThread {
            id: s(th, "id"),
            path: s(th, "path"),
            line: th["line"].as_u64(),
            is_resolved: th["isResolved"].as_bool().unwrap_or(false),
            is_outdated: th["isOutdated"].as_bool().unwrap_or(false),
            comments: nodes(&th["comments"]).iter().map(parse_comment).collect(),
        })
        .collect();

    let files = nodes(&p["files"])
        .iter()
        .map(|f| PrFileEntry {
            path: s(f, "path"),
            change_type: s(f, "changeType"),
            additions: f["additions"].as_u64().unwrap_or(0),
            deletions: f["deletions"].as_u64().unwrap_or(0),
            viewed: f["viewerViewedState"].as_str() == Some("VIEWED"),
        })
        .collect();

    let commits = nodes(&p["commits"])
        .iter()
        .map(|cn| {
            let c = &cn["commit"];
            let login = s(&c["author"]["user"], "login");
            let author = if login.is_empty() {
                s(&c["author"], "name")
            } else {
                login
            };
            PrCommit {
                oid: s(c, "oid"),
                short_oid: s(c, "abbreviatedOid"),
                message_headline: s(c, "messageHeadline"),
                author,
                committed_date: s(c, "committedDate"),
                checks_state: s(&c["statusCheckRollup"], "state"),
            }
        })
        .collect();

    let mut checks = Vec::new();
    if let Some(head) = nodes(&p["headCommit"]).first() {
        for suite in nodes(&head["commit"]["checkSuites"]) {
            let is_actions = !suite["workflowRun"].is_null();
            let workflow = s(&suite["workflowRun"]["workflow"], "name");
            let workflow_run_id = suite["workflowRun"]["databaseId"].as_u64();
            for cr in nodes(&suite["checkRuns"]) {
                checks.push(PrCheckRun {
                    name: s(cr, "name"),
                    workflow: workflow.clone(),
                    status: s(cr, "status"),
                    conclusion: s(cr, "conclusion"),
                    details_url: s(cr, "detailsUrl"),
                    job_id: is_actions.then(|| cr["databaseId"].as_u64()).flatten(),
                    workflow_run_id,
                });
            }
        }
    }

    Ok(PrOverview {
        id,
        number: p["number"].as_u64().unwrap_or(0),
        url: s(p, "url"),
        title: s(p, "title"),
        body: s(p, "body"),
        state,
        is_draft,
        mergeable: s(p, "mergeable"),
        review_decision: s(p, "reviewDecision"),
        author: s(&p["author"], "login"),
        head_ref: s(p, "headRefName"),
        base_ref: s(p, "baseRefName"),
        head_oid: s(p, "headRefOid"),
        base_oid: s(p, "baseRefOid"),
        additions: p["additions"].as_u64().unwrap_or(0),
        deletions: p["deletions"].as_u64().unwrap_or(0),
        changed_files: p["changedFiles"].as_u64().unwrap_or(0),
        created_at: s(p, "createdAt"),
        updated_at: s(p, "updatedAt"),
        merged_at: s(p, "mergedAt"),
        merge_method,
        labels,
        reviews,
        requested_reviewers,
        comments,
        threads,
        files,
        commits,
        checks,
    })
}

pub fn pr_overview(client: &Client, url: &str) -> Result<PrOverview, String> {
    let Some(Target::Pr {
        owner,
        repo,
        number,
    }) = Target::from_url(url)
    else {
        return Err(format!("not a PR url: {url}"));
    };
    let body =
        post(&client.token, &overview_query(&owner, &repo, number)).map_err(|e| e.to_string())?;
    parse_overview(&body)
}

/// Fetches a single file's patch from GitHub REST `/pulls/{n}/files` when local git does not
/// have the PR's commits. Scans up to 5 pages (500 files).
pub fn rest_file_diff(client: &Client, url: &str, path: &str) -> Result<PrFileDiff, String> {
    let Some(Target::Pr {
        owner,
        repo,
        number,
    }) = Target::from_url(url)
    else {
        return Err(format!("not a PR url: {url}"));
    };
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent("protoagent")
            .build()
            .into()
    });

    for page in 1..=5u32 {
        let ep = format!(
            "{}/repos/{owner}/{repo}/pulls/{number}/files?per_page=100&page={page}",
            api()
        );
        let mut resp = AGENT
            .get(&ep)
            .header("Authorization", format!("bearer {}", client.token))
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(format!("PR files: HTTP {status}"));
        }
        let body = resp
            .body_mut()
            .with_config()
            .limit(8 << 20)
            .read_to_string()
            .map_err(|e| e.to_string())?;
        let arr: Vec<Value> = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        if let Some(found) = arr.iter().find(|f| f["filename"].as_str() == Some(path)) {
            let raw_patch = found["patch"].as_str().unwrap_or_default();
            let (unified, truncated) = cap_patch(raw_patch);
            return Ok(PrFileDiff {
                path: path.to_string(),
                unified,
                source: "github_rest".into(),
                truncated: truncated || raw_patch.is_empty(),
            });
        }
        if arr.len() < 100 {
            break;
        }
    }
    Err(format!("file {path} not found in PR #{number}"))
}

/// Truncates a unified patch on a UTF-8 line boundary if it exceeds [`MAX_PATCH_BYTES`].
pub fn cap_patch(patch: &str) -> (String, bool) {
    if patch.len() <= MAX_PATCH_BYTES {
        return (patch.to_string(), false);
    }
    let mut end = MAX_PATCH_BYTES;
    while end > 0 && !patch.is_char_boundary(end) {
        end -= 1;
    }
    let cut = patch[..end].rfind('\n').unwrap_or(end);
    (patch[..cut].to_string(), true)
}

/// Fetches the safe log tail of a specific Actions `job_id`.
pub fn job_log_tail(
    client: &Client,
    url: &str,
    job_id: u64,
    lines: usize,
) -> Result<CiLog, String> {
    let raw = job_log(client, url, job_id)?;
    Ok(CiLog {
        job: job_id,
        tail: log_tail(&raw, lines),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "data": {
        "repository": {
          "mergeCommitAllowed": false,
          "squashMergeAllowed": true,
          "rebaseMergeAllowed": true,
          "pullRequest": {
            "id": "PR_42",
            "number": 42,
            "url": "https://github.com/o/r/pull/42",
            "title": "Add PR viewer",
            "body": "Summary\n\n- item",
            "state": "OPEN",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "reviewDecision": "APPROVED",
            "headRefName": "feat/pr-viewer",
            "baseRefName": "main",
            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "baseRefOid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "additions": 120,
            "deletions": 15,
            "changedFiles": 2,
            "createdAt": "2026-12-14T10:00:00Z",
            "updatedAt": "2026-12-14T12:00:00Z",
            "mergedAt": null,
            "author": { "login": "mike" },
            "labels": { "nodes": [{ "name": "ui", "color": "3fb950" }] },
            "comments": { "nodes": [{ "id": "C1", "author": { "login": "alice" }, "body": "Nice!", "createdAt": "2026-12-14T11:00:00Z" }] },
            "reviews": { "nodes": [{ "id": "R1", "author": { "login": "bob" }, "state": "APPROVED", "body": "LGTM", "submittedAt": "2026-12-14T11:30:00Z" }] },
            "reviewRequests": { "nodes": [
              { "requestedReviewer": { "login": "goodmai" } },
              { "requestedReviewer": { "name": "core-team" } },
              { "requestedReviewer": null }
            ] },
            "reviewThreads": { "nodes": [{
              "id": "T1", "path": "src/lib.rs", "line": 12, "isResolved": false, "isOutdated": false,
              "comments": { "nodes": [{ "id": "TC1", "author": { "login": "bob" }, "body": "Check edge case", "createdAt": "2026-12-14T11:20:00Z" }] }
            }] },
            "files": { "nodes": [{ "path": "src/lib.rs", "changeType": "MODIFIED", "additions": 100, "deletions": 10, "viewerViewedState": "VIEWED" }] },
            "commits": { "nodes": [{ "commit": {
              "oid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
              "abbreviatedOid": "aaaaaaa",
              "messageHeadline": "feat: pr viewer",
              "committedDate": "2026-12-14T10:05:00Z",
              "author": { "name": "Mike", "user": { "login": "mike" } },
              "statusCheckRollup": { "state": "SUCCESS" }
            } }] },
            "headCommit": { "nodes": [{ "commit": {
              "checkSuites": { "nodes": [{
                "workflowRun": { "databaseId": 99, "workflow": { "name": "CI" } },
                "checkRuns": { "nodes": [{
                  "name": "test (ubuntu)",
                  "status": "COMPLETED",
                  "conclusion": "FAILURE",
                  "detailsUrl": "https://github.com/o/r/actions/runs/99/job/555",
                  "databaseId": 555
                }] }
              }] }
            } }] }
          }
        }
      }
    }"#;

    #[test]
    fn parse_overview_extracts_all_sections() {
        let pr = parse_overview(SAMPLE).expect("parses");
        assert_eq!(pr.number, 42);
        assert_eq!(pr.state, State::Open);
        assert_eq!(pr.merge_method.as_deref(), Some("SQUASH"));
        assert_eq!(pr.labels.len(), 1);
        assert_eq!(pr.comments.len(), 1);
        assert_eq!(pr.reviews.len(), 1);
        assert_eq!(pr.requested_reviewers, vec!["goodmai", "core-team"]);
        assert_eq!(pr.threads.len(), 1);
        assert_eq!(pr.threads[0].line, Some(12));
        assert_eq!(pr.files.len(), 1);
        assert!(pr.files[0].viewed);
        assert_eq!(pr.commits.len(), 1);
        assert_eq!(pr.commits[0].short_oid, "aaaaaaa");
        assert_eq!(pr.checks.len(), 1);
        assert_eq!(pr.checks[0].job_id, Some(555));
        assert_eq!(pr.checks[0].workflow, "CI");
    }
}
