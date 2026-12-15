//! Interactive PR review and lifecycle mutations (GraphQL + Actions rerun REST) for the built-in
//! PR Viewer. All actions are explicit user commands executed by the node's daemon with its token.

use super::auth::{api, post, Client};
use super::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn lit(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

/// One queued inline review thread submitted atomically with [`PrAction::SubmitReview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingThread {
    pub path: String,
    pub line: u32,
    #[serde(default = "default_right")]
    pub side: String,
    pub body: String,
}

/// An explicit user action on a Pull Request (`Request::GithubPrAction`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrAction {
    /// Top-level conversation comment on the PR.
    AddComment { pr_id: String, body: String },
    /// Submit a review (`event`: `"APPROVE" | "REQUEST_CHANGES" | "COMMENT"`) with optional
    /// batched inline review threads.
    SubmitReview {
        pr_id: String,
        event: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        threads: Vec<PendingThread>,
    },
    /// Post a single inline review comment thread on `path:line` (`side`: `"LEFT" | "RIGHT"`).
    AddInlineComment {
        pr_id: String,
        path: String,
        line: u32,
        #[serde(default = "default_right")]
        side: String,
        body: String,
    },
    /// Reply to an existing review thread.
    ReplyThread { thread_id: String, body: String },
    /// Resolve or unresolve a review thread.
    ResolveThread { thread_id: String, resolved: bool },
    /// Mark or unmark a file as viewed on GitHub.
    MarkFileViewed {
        pr_id: String,
        path: String,
        viewed: bool,
    },
    /// Convert to draft (`draft = true`) or mark ready for review (`draft = false`).
    SetDraft { pr_id: String, draft: bool },
    /// Update the PR branch with the base branch, pinned to `expected_head_oid`.
    UpdateBranch {
        pr_id: String,
        expected_head_oid: String,
    },
    /// Re-run failed jobs of a GitHub Actions workflow run.
    RerunFailedChecks { run_id: u64 },
}

fn default_right() -> String {
    "RIGHT".into()
}

/// Builds the GraphQL mutation for any GraphQL-backed [`PrAction`]. Returns `Ok(None)` for
/// REST-only actions (`RerunFailedChecks`).
pub fn build_mutation(action: &PrAction) -> Result<Option<String>, String> {
    match action {
        PrAction::AddComment { pr_id, body } => {
            if body.trim().is_empty() {
                return Err("comment body is empty".into());
            }
            Ok(Some(format!(
                "mutation {{ addComment(input: {{subjectId: {}, body: {}}}) {{ clientMutationId }} }}",
                lit(pr_id),
                lit(body)
            )))
        }
        PrAction::SubmitReview {
            pr_id,
            event,
            body,
            threads,
        } => {
            let ev = match event.as_str() {
                "APPROVE" | "REQUEST_CHANGES" | "COMMENT" => event.as_str(),
                other => return Err(format!("invalid review event: {other}")),
            };
            if ev != "APPROVE" && body.trim().is_empty() && threads.is_empty() {
                return Err("review body or inline comment is required for Comment / Request changes".into());
            }
            let threads_gql = if threads.is_empty() {
                String::new()
            } else {
                let mut items = Vec::with_capacity(threads.len());
                for th in threads {
                    if th.line == 0 || th.body.trim().is_empty() {
                        return Err("pending thread requires line >= 1 and non-empty body".into());
                    }
                    let side = match th.side.as_str() {
                        "LEFT" | "RIGHT" => th.side.as_str(),
                        other => return Err(format!("invalid diff side: {other}")),
                    };
                    items.push(format!(
                        "{{path: {}, line: {}, side: {side}, body: {}}}",
                        lit(&th.path),
                        th.line,
                        lit(&th.body)
                    ));
                }
                format!(", threads: [{}]", items.join(", "))
            };
            Ok(Some(format!(
                "mutation {{ addPullRequestReview(input: {{pullRequestId: {}, event: {ev}, body: {}{threads_gql}}}) {{ pullRequestReview {{ id state }} }} }}",
                lit(pr_id),
                lit(body)
            )))
        }
        PrAction::AddInlineComment {
            pr_id,
            path,
            line,
            side,
            body,
        } => {
            if body.trim().is_empty() {
                return Err("inline comment body is empty".into());
            }
            if *line == 0 {
                return Err("line number must be >= 1".into());
            }
            let side = match side.as_str() {
                "LEFT" | "RIGHT" => side.as_str(),
                other => return Err(format!("invalid diff side: {other}")),
            };
            Ok(Some(format!(
                "mutation {{ addPullRequestReview(input: {{pullRequestId: {}, event: COMMENT, threads: [{{path: {}, line: {line}, side: {side}, body: {}}}]}}) {{ pullRequestReview {{ id }} }} }}",
                lit(pr_id),
                lit(path),
                lit(body)
            )))
        }
        PrAction::ReplyThread { thread_id, body } => {
            if body.trim().is_empty() {
                return Err("reply body is empty".into());
            }
            Ok(Some(format!(
                "mutation {{ addPullRequestReviewThreadReply(input: {{pullRequestReviewThreadId: {}, body: {}}}) {{ comment {{ id }} }} }}",
                lit(thread_id),
                lit(body)
            )))
        }
        PrAction::ResolveThread {
            thread_id,
            resolved,
        } => {
            let op = if *resolved {
                "resolveReviewThread"
            } else {
                "unresolveReviewThread"
            };
            Ok(Some(format!(
                "mutation {{ {op}(input: {{threadId: {}}}) {{ thread {{ id isResolved }} }} }}",
                lit(thread_id)
            )))
        }
        PrAction::MarkFileViewed {
            pr_id,
            path,
            viewed,
        } => {
            let op = if *viewed {
                "markFileAsViewed"
            } else {
                "unmarkFileAsViewed"
            };
            Ok(Some(format!(
                "mutation {{ {op}(input: {{pullRequestId: {}, path: {}}}) {{ clientMutationId }} }}",
                lit(pr_id),
                lit(path)
            )))
        }
        PrAction::SetDraft { pr_id, draft } => {
            let op = if *draft {
                "convertPullRequestToDraft"
            } else {
                "markPullRequestReadyForReview"
            };
            Ok(Some(format!(
                "mutation {{ {op}(input: {{pullRequestId: {}}}) {{ pullRequest {{ isDraft }} }} }}",
                lit(pr_id)
            )))
        }
        PrAction::UpdateBranch {
            pr_id,
            expected_head_oid,
        } => Ok(Some(format!(
            "mutation {{ updatePullRequestBranch(input: {{pullRequestId: {}, expectedHeadOid: {}}}) {{ pullRequest {{ headRefOid }} }} }}",
            lit(pr_id),
            lit(expected_head_oid)
        ))),
        PrAction::RerunFailedChecks { .. } => Ok(None),
    }
}

fn graphql_error(v: &Value) -> Option<String> {
    let e = v["errors"].as_array()?.first()?;
    Some(e["message"].as_str().unwrap_or("error").to_string())
}

/// Executes an explicit [`PrAction`] against GitHub using the node's validated [`Client`].
pub fn pr_action(client: &Client, url: &str, action: &PrAction) -> Result<(), String> {
    if let PrAction::RerunFailedChecks { run_id } = action {
        let Some(Target::Pr { owner, repo, .. }) = Target::from_url(url) else {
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
        let ep = format!(
            "{}/repos/{owner}/{repo}/actions/runs/{run_id}/rerun-failed-jobs",
            api()
        );
        let resp = AGENT
            .post(&ep)
            .header("Authorization", format!("bearer {}", client.token))
            .header("Accept", "application/vnd.github+json")
            .send_empty()
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        return if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("rerun failed jobs: HTTP {status}"))
        };
    }

    let q = build_mutation(action)?.ok_or("no mutation")?;
    let body = post(&client.token, &q).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    graphql_error(&v).map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_validates_mutations() {
        assert!(build_mutation(&PrAction::AddComment {
            pr_id: "PR_1".into(),
            body: "   ".into(),
        })
        .is_err());

        let m = build_mutation(&PrAction::SubmitReview {
            pr_id: "PR_1".into(),
            event: "APPROVE".into(),
            body: String::new(),
            threads: Vec::new(),
        })
        .expect("approve allows empty body")
        .unwrap();
        assert!(m.contains("event: APPROVE"));

        let batch = build_mutation(&PrAction::SubmitReview {
            pr_id: "PR_1".into(),
            event: "COMMENT".into(),
            body: String::new(),
            threads: vec![PendingThread {
                path: "a.rs".into(),
                line: 7,
                side: "RIGHT".into(),
                body: "nit".into(),
            }],
        })
        .expect("batch comment with thread allows empty summary")
        .unwrap();
        assert!(batch.contains("threads: [{path: \"a.rs\", line: 7, side: RIGHT, body: \"nit\"}]"));

        assert!(build_mutation(&PrAction::SubmitReview {
            pr_id: "PR_1".into(),
            event: "REQUEST_CHANGES".into(),
            body: String::new(),
            threads: Vec::new(),
        })
        .is_err());

        let inline = build_mutation(&PrAction::AddInlineComment {
            pr_id: "PR_1".into(),
            path: "src/a.rs".into(),
            line: 14,
            side: "RIGHT".into(),
            body: "nit".into(),
        })
        .expect("valid inline")
        .unwrap();
        assert!(inline.contains("line: 14, side: RIGHT"));

        let res = build_mutation(&PrAction::ResolveThread {
            thread_id: "T_1".into(),
            resolved: true,
        })
        .unwrap()
        .unwrap();
        assert!(res.contains("resolveReviewThread"));

        let viewed = build_mutation(&PrAction::MarkFileViewed {
            pr_id: "PR_1".into(),
            path: "src/a.rs".into(),
            viewed: false,
        })
        .unwrap()
        .unwrap();
        assert!(viewed.contains("unmarkFileAsViewed"));

        assert!(build_mutation(&PrAction::RerunFailedChecks { run_id: 7 })
            .unwrap()
            .is_none());
    }
}
