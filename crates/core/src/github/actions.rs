//! PR actions: merge and CI log (explicit user actions only, REDESIGN.md decision 1).

use super::auth::{api, post, Client};
use super::target::Target;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A GraphQL string literal: JSON escaping is valid there, so values can't break out.
pub(super) fn lit(s: &str) -> String {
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

pub(super) fn graphql_error(v: &Value) -> Option<String> {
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
    static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("valid regex")
    });
    let clean = ANSI.replace_all(log, "");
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
}
