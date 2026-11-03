//! Git and GitHub through the protocol (M6 stage 3): the daemon reads the checkout's branch
//! and remote with its own `git` and asks GitHub with its own token. GitHub is a fake HTTP
//! server here (`PROTOAGENT_GITHUB_API`); nothing reaches the real one.
//! Separate file: PROTOAGENT_HOME and the GitHub env are process-global.

use protoagent_core::daemon::{github, github_ci_log, github_merge, github_pr, project};
use protoagent_core::github::State;
use protoagent_daemon::manager::Manager;
use protoagent_protocol::client::Connection;
use protoagent_protocol::GithubHead;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

const DETAIL: &str = r#"{"data":{"repository":{
  "mergeCommitAllowed":false,"squashMergeAllowed":true,"rebaseMergeAllowed":false,
  "pullRequest":{"id":"PR_7","state":"OPEN","isDraft":false,"mergeable":"MERGEABLE",
    "headRefOid":"abc","commits":{"nodes":[{"commit":{"checkSuites":{"nodes":[
      {"workflowRun":{"databaseId":9},"checkRuns":{"nodes":[{"databaseId":4,"conclusion":"FAILURE"}]}}
    ]}}}]}}}}}"#;

/// (request line, authorization header, body) of every request the fake GitHub got.
type Log = Arc<Mutex<Vec<(String, String, String)>>>;

/// A fake GitHub API: answers by what the request asks for, one request per connection.
fn fake_github() -> (String, Log) {
    let srv = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", srv.local_addr().expect("addr"));
    let log: Log = Arc::default();
    let seen = Arc::clone(&log);
    std::thread::spawn(move || {
        for mut c in srv.incoming().flatten() {
            let mut r = BufReader::new(c.try_clone().expect("clone"));
            let (mut line, mut auth, mut len) = (String::new(), String::new(), 0);
            r.read_line(&mut line).expect("request line");
            loop {
                let mut h = String::new();
                r.read_line(&mut h).expect("header");
                let lower = h.to_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().expect("length");
                }
                if let Some(v) = lower.strip_prefix("authorization:") {
                    auth = v.trim().to_string();
                }
                if h.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).expect("body");
            let body = String::from_utf8_lossy(&body).to_string();
            let reply = if line.contains("/actions/jobs/4/logs") {
                "\x1b[31mstep 1\x1b[0m\nboom\n".to_string()
            } else if body.contains("viewer { login }") {
                r#"{"data":{"viewer":{"login":"node-bot"}}}"#.into()
            } else if body.contains("mergePullRequest") {
                r#"{"data":{"mergePullRequest":{"pullRequest":{"state":"MERGED"}}}}"#.into()
            } else if body.contains("mergeCommitAllowed") {
                DETAIL.into()
            } else {
                // the poll: a0 = the session branch, a1 = the PR artifact
                r#"{"data":{
                  "a0":{"pullRequests":{"nodes":[{"number":8,"url":"https://github.com/o/r/pull/8",
                    "state":"OPEN","isDraft":false,"headRefName":"feat/x"}]}},
                  "a1":{"pullRequest":{"number":7,"url":"https://github.com/o/r/pull/7",
                    "state":"OPEN","isDraft":true,"headRefName":"other"}},
                  "rateLimit":{"cost":1,"remaining":4999,"resetAt":"2099-01-01T00:00:00Z"}}}"#
                    .into()
            };
            seen.lock()
                .unwrap()
                .push((line.trim().to_string(), auth, body));
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (base, log)
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs")
        .status
        .success();
    assert!(ok, "git {args:?}");
}

#[test]
fn the_node_computes_git_and_github_with_its_own_token() {
    let home = std::path::PathBuf::from(format!("/tmp/claude-1000/pa-gh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    let (api, log) = fake_github();
    std::env::set_var("PROTOAGENT_HOME", &home);
    std::env::set_var("PROTOAGENT_GITHUB_API", &api);
    // the first source of the chain: gh and git credentials are never asked
    std::env::set_var("GITHUB_TOKEN", "ghp_node");
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let m = Arc::clone(&manager);
            std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
        }
    });

    // a checkout on branch feat/x with a GitHub origin, and a session in it
    let repo = home.join("repo");
    let agents = repo.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("probe.toml"),
        "name = \"probe\"\nlaunch = \"sleep 100\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    git(&repo, &["init", "-q", "-b", "feat/x"]);
    git(
        &repo,
        &["remote", "add", "origin", "git@github.com:o/r.git"],
    );
    let wd = std::fs::canonicalize(&repo)
        .unwrap()
        .to_string_lossy()
        .to_string();
    protoagent_core::store::project_init(&wd, "Repo", "").unwrap();
    let mut conn = Connection::connect().unwrap();
    let spec = protoagent_protocol::NewAssignment {
        name: "job".into(),
        agent: "probe".into(),
        ..Default::default()
    };
    let a = protoagent_core::daemon::new_assignment(&mut conn, &wd, spec, false, None).unwrap();

    // git: the session's live branch comes with the project
    let snap = project(&mut conn, &wd, false).unwrap();
    assert_eq!(snap.branches.get(&a.id).map(String::as_str), Some("feat/x"));

    // GitHub: the node connects, fetches both targets in one query, answers
    let heads = vec![GithubHead {
        cwd: wd.clone(),
        branch: "feat/x".into(),
    }];
    let urls = vec!["https://github.com/o/r/pull/7".to_string()];
    let v = github(&mut conn, urls.clone(), heads.clone(), true).unwrap();
    assert_eq!(v.problem, None);
    let viewer = v.viewer.clone().expect("connected");
    assert_eq!(
        (viewer.login.as_str(), viewer.source.as_str()),
        ("node-bot", "GITHUB_TOKEN")
    );
    assert_eq!(v.remotes[&wd], Some(("o".into(), "r".into())));
    assert_eq!(v.rate.map(|r| r.remaining), Some(4999));
    let head = &v.entries["https://github.com/o/r/tree/feat/x"];
    assert_eq!((head.prs[0].number, head.prs[0].state), (8, State::Open));
    assert_eq!(v.entries[&urls[0]].prs[0].state, State::Draft);
    let sent = log.lock().unwrap().len();
    assert_eq!(sent, 2, "viewer + one batched query");
    for (_, auth, _) in log.lock().unwrap().iter() {
        assert_eq!(auth, "bearer ghp_node", "the node's own token");
    }

    // within the interval the node answers from its cache
    let again = github(&mut conn, urls.clone(), heads.clone(), true).unwrap();
    assert_eq!(again.entries, v.entries);
    assert_eq!(log.lock().unwrap().len(), sent);
    // the cache is the node's, on its disk
    assert!(home.join("cache").join("github.json").exists());

    // actions: detail, merge pinned to the confirmed head, the CI log tail
    let pr = "https://github.com/o/r/pull/7";
    let d = github_pr(&mut conn, pr).unwrap();
    assert_eq!(
        (d.method.as_deref(), d.failed_job),
        (Some("SQUASH"), Some(4))
    );
    github_merge(&mut conn, pr, "confirmed-oid").unwrap();
    let merge = log
        .lock()
        .unwrap()
        .iter()
        .find(|(_, _, b)| b.contains("mergePullRequest"))
        .map(|(_, _, b)| b.clone())
        .expect("merge sent");
    assert!(
        merge.contains("SQUASH") && merge.contains("confirmed-oid"),
        "{merge}"
    );
    let ci = github_ci_log(&mut conn, pr, 1).unwrap();
    assert_eq!((ci.job, ci.tail.as_str()), (4, "boom"));

    // a merged PR refreshes on the next poll
    let before = log.lock().unwrap().len();
    github(&mut conn, urls, heads, true).unwrap();
    assert_eq!(log.lock().unwrap().len(), before + 1);

    // a bad url is an error answer; the connection survives it
    assert!(github_pr(&mut conn, "https://example.com/x").is_err());
    assert!(project(&mut conn, &wd, false).is_ok());

    let _ = std::fs::remove_dir_all(&home);
}
