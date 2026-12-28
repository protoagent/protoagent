//! Live status of Linear issues linked from sessions: title, workflow state, comments,
//! sub-issues and attachments, fetched by the node with one batched GraphQL query per
//! project key; and the open work queue of a team's workflow state. The key is `LINEAR_API_KEY` in `<project>/.env.proto`; it stays in this
//! process: never logged, never sent to clients. Blocking: call off the UI thread.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// The file a project keeps protoagent's own secrets in, apart from the project's `.env`.
pub const ENV_FILE: &str = ".env.proto";
pub const KEY_VAR: &str = "LINEAR_API_KEY";
/// An entry is fetched again after this many seconds.
/// ponytail: one fixed interval; GitHub's `plan` if the API budget gets tight.
const TTL: u64 = 60;
/// Cache entries not refreshed for this long are dropped: no client shows them.
const IDLE: u64 = 3600;
/// Aliases per query: each issue lists up to 100 comments, children and attachments, and
/// Linear caps a query's complexity.
const MAX_ALIASES: usize = 20;

/// One issue as Linear reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// "CAN-3361"
    pub identifier: String,
    pub title: String,
    /// workflow state name: "In Progress"
    pub state: String,
    /// triage | backlog | unstarted | started | completed | canceled
    pub state_type: String,
    pub comments: u32,
    pub children: u32,
    /// sub-issues completed or canceled
    pub children_done: u32,
    pub attachments: u32,
}

/// The status of one issue URL: the issue, or why there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// unix seconds; 0 = never fetched (an error made up without asking Linear)
    #[serde(default)]
    pub fetched_at: u64,
    #[serde(default)]
    pub issue: Option<Issue>,
    /// empty = fine
    #[serde(default)]
    pub error: String,
}

/// The answer of `poll`: an entry per asked URL that has one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    #[serde(default)]
    pub entries: BTreeMap<String, Entry>,
}

/// The node's cache: one per daemon, in memory (refetched after a restart).
#[derive(Default)]
pub struct Poller {
    cache: BTreeMap<String, Entry>,
    /// a fetch in flight: other polls answer from the cache
    busy: bool,
    /// Bumped whenever a network fetch updates `cache`.
    rev: u64,
}

/// The identifier of a Linear issue URL: `https://linear.app/<ws>/issue/CAN-3361[/slug]`.
pub fn issue_id(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://linear.app/")
        .or_else(|| url.strip_prefix("http://linear.app/"))?;
    let mut parts = rest.split(['/', '?', '#']);
    let (_ws, kind, id) = (parts.next()?, parts.next()?, parts.next()?);
    let (team, num) = id.split_once('-')?;
    let ok = kind == "issue"
        && !team.is_empty()
        && team.bytes().all(|b| b.is_ascii_alphanumeric())
        && !num.is_empty()
        && num.bytes().all(|b| b.is_ascii_digit());
    ok.then_some(id)
}

/// `KEY_VAR` from the text of an env file: `KEY=value`, optional `export `, optional quotes.
pub fn key_from(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("export ").unwrap_or(l);
        let (k, v) = l.split_once('=')?;
        if k.trim() != KEY_VAR {
            return None;
        }
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(v);
        (!v.is_empty()).then(|| v.to_string())
    })
}

/// The key of the project in `dir`.
pub fn project_key(dir: &str) -> Option<String> {
    key_from(&std::fs::read_to_string(Path::new(dir).join(ENV_FILE)).ok()?)
}

/// RAII guard for `Poller::busy`: clears `busy` even if a fetch panics/unwinds.
struct BusyGuard<'a> {
    poller: &'a std::sync::Mutex<Poller>,
    active: bool,
}

impl<'a> BusyGuard<'a> {
    fn new(poller: &'a std::sync::Mutex<Poller>, g: &mut Poller) -> Self {
        debug_assert!(!g.busy);
        g.busy = true;
        Self {
            poller,
            active: true,
        }
    }

    /// Clears `busy` under an already-held lock guard (avoids a second lock on the happy path).
    fn release(mut self, g: &mut Poller) {
        g.busy = false;
        self.active = false;
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut g = self.poller.lock().unwrap_or_else(|e| e.into_inner());
            g.busy = false;
        }
    }
}

/// Answers from the cache after refreshing what is due: `items` are (project dir, issue URL);
/// each project's URLs are fetched with that project's key. Blocks for the network; the lock
/// is not held meanwhile, and only one refresh runs at a time.
pub fn poll(p: &std::sync::Mutex<Poller>, items: &[protoagent_protocol::LinearItem]) -> View {
    poll_with_changed(p, items).0
}

/// Like [`poll`], also returning `true` when a network fetch updated cached entries.
pub fn poll_with_changed(
    p: &std::sync::Mutex<Poller>,
    items: &[protoagent_protocol::LinearItem],
) -> (View, bool) {
    let now = crate::time::unix_now();
    let mut out = View::default();
    let mut stale: Vec<(&str, String, String)> = Vec::new();
    {
        let g = p.lock().unwrap();
        for it in items {
            let Some(id) = issue_id(&it.url) else {
                continue;
            };
            let fresh = g.cache.get(&it.url).filter(|e| now < e.fetched_at + TTL);
            if fresh.is_some() || g.busy {
                if let Some(e) = g.cache.get(&it.url) {
                    out.entries.insert(it.url.clone(), e.clone());
                }
                continue;
            }
            stale.push((it.dir.as_str(), it.url.clone(), id.to_string()));
        }
        if g.busy || stale.is_empty() {
            return (out, false);
        }
    }
    // Read `.env.proto` outside the poller mutex and at most once per unique project dir.
    let mut keys_by_dir: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    let mut due: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (dir, url, id) in stale {
        let key = keys_by_dir
            .entry(dir)
            .or_insert_with(|| project_key(dir))
            .as_deref();
        match key {
            Some(k) => due.entry(k.to_string()).or_default().push((url, id)),
            None => {
                let error = format!("no {KEY_VAR} in {dir}/{ENV_FILE}");
                out.entries.insert(
                    url,
                    Entry {
                        error,
                        ..Entry::default()
                    },
                );
            }
        }
    }
    if due.is_empty() {
        return (out, false);
    }
    let busy = {
        let mut g = p.lock().unwrap();
        if g.busy {
            for list in due.values() {
                for (url, _) in list {
                    if let Some(e) = g.cache.get(url) {
                        out.entries.insert(url.clone(), e.clone());
                    }
                }
            }
            return (out, false);
        }
        BusyGuard::new(p, &mut g)
    };
    let mut got = Vec::new();
    for (key, list) in &due {
        for chunk in list.chunks(MAX_ALIASES) {
            got.extend(fetch(key, chunk, now));
        }
    }
    let changed = !got.is_empty();
    let mut g = p.lock().unwrap();
    for (url, e) in got {
        out.entries.insert(url.clone(), e.clone());
        g.cache.insert(url, e);
    }
    if changed {
        g.rev = g.rev.wrapping_add(1);
    }
    // bounded by idle time: an issue no client asked about for an hour is dropped
    g.cache.retain(|_, e| now < e.fetched_at + IDLE);
    busy.release(&mut g);
    (out, changed)
}

impl Poller {
    /// Revision counter incremented whenever a network fetch updates the cache.
    pub fn rev(&self) -> u64 {
        self.rev
    }
}

/// The GraphQL query for `(url, identifier)` pairs: alias `iN` for the N-th.
pub fn query(chunk: &[(String, String)]) -> String {
    let mut q = String::from("query {");
    for (i, (_, id)) in chunk.iter().enumerate() {
        // `id` passed `issue_id`: letters, digits and one '-', safe inside quotes
        q.push_str(&format!(
            " i{i}: issue(id: \"{id}\") {{ identifier title state {{ name type }} \
             comments(first: 100) {{ nodes {{ id }} }} \
             children(first: 100) {{ nodes {{ state {{ type }} }} }} \
             attachments(first: 100) {{ nodes {{ id }} }} }}"
        ));
    }
    q.push_str(" }");
    q
}

/// One query for `chunk`; every URL gets an entry, a failed request gives each the error.
fn fetch(key: &str, chunk: &[(String, String)], now: u64) -> Vec<(String, Entry)> {
    let r = post(key, &query(chunk)).and_then(|body| parse(&body, chunk.len()));
    chunk
        .iter()
        .enumerate()
        .map(|(i, (url, _))| {
            let e = match &r {
                Ok(v) => match &v[i] {
                    Ok(issue) => Entry {
                        fetched_at: now,
                        issue: Some(issue.clone()),
                        error: String::new(),
                    },
                    Err(error) => Entry {
                        fetched_at: now,
                        issue: None,
                        error: error.clone(),
                    },
                },
                Err(error) => Entry {
                    fetched_at: now,
                    issue: None,
                    error: error.clone(),
                },
            };
            (url.clone(), e)
        })
        .collect()
}

/// An issue of a work queue: what a run needs to start on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueIssue {
    /// "CAN-3361"
    pub identifier: String,
    pub title: String,
    pub body: String,
    pub url: String,
    pub labels: Vec<String>,
}

/// The oldest issues of team `team_key` ("CAN") in the workflow state named `state_name`; `limit`
/// is clamped to 1..=100. One request, no cache and no lock.
pub fn list_issues_by_state(
    api_key: &str,
    team_key: &str,
    state_name: &str,
    limit: u32,
) -> Result<Vec<QueueIssue>, String> {
    parse_queue(&post(api_key, &queue_query(team_key, state_name, limit))?)
}

fn queue_query(team_key: &str, state_name: &str, limit: u32) -> String {
    // a JSON string is a valid GraphQL string literal: names can't break out of the quotes
    let lit = |s: &str| serde_json::to_string(s).expect("a string serializes");
    // `last` lists oldest first, `first` newest first; 50 labels keep 100 issues under
    // Linear's complexity cap
    format!(
        "query {{ issues(last: {}, orderBy: createdAt, filter: {{ \
         team: {{ key: {{ eq: {} }} }}, state: {{ name: {{ eq: {} }} }} }}) {{ \
         nodes {{ identifier title description url labels(first: 50) {{ nodes {{ name }} }} }} }} }}",
        limit.clamp(1, 100),
        lit(team_key),
        lit(state_name)
    )
}

fn post(key: &str, query: &str) -> Result<String, String> {
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent("protoagent")
            .build()
            .into()
    });
    let body = serde_json::json!({ "query": query }).to_string();
    let mut resp = AGENT
        .post("https://api.linear.app/graphql")
        // a personal API key goes as is, without "Bearer"
        .header("Authorization", key)
        .content_type("application/json")
        .send(body)
        .map_err(|e| format!("Linear is unreachable: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Linear is unreachable: {e}"))?;
    match status {
        200 => Ok(text),
        // Linear answers a bad key with 400 and an "authentication" error
        400 | 401 if text.to_ascii_lowercase().contains("authentication") => {
            Err(format!("Linear rejected {KEY_VAR}"))
        }
        s => Err(format!("Linear: HTTP {s}")),
    }
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct StateRaw {
    #[serde(default)]
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Child {
    state: StateRaw,
}

#[derive(Deserialize)]
struct IssueRaw {
    identifier: String,
    title: String,
    state: StateRaw,
    comments: Nodes<serde::de::IgnoredAny>,
    children: Nodes<Child>,
    attachments: Nodes<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct LabelRaw {
    name: String,
}

#[derive(Deserialize)]
struct QueueIssueRaw {
    identifier: String,
    title: String,
    /// null for an issue without a description
    description: Option<String>,
    url: String,
    labels: Nodes<LabelRaw>,
}

fn parse_queue(body: &str) -> Result<Vec<QueueIssue>, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Linear: bad response: {e}"))?;
    if let Some(e) = v["errors"].get(0) {
        let msg = e["message"].as_str().unwrap_or("error");
        return Err(format!("Linear: {msg}"));
    }
    let raw = Nodes::<QueueIssueRaw>::deserialize(&v["data"]["issues"])
        .map_err(|e| format!("Linear: bad issues: {e}"))?;
    Ok((raw.nodes.into_iter())
        .map(|r| QueueIssue {
            identifier: r.identifier,
            title: r.title,
            body: r.description.unwrap_or_default(),
            url: r.url,
            labels: r.labels.nodes.into_iter().map(|l| l.name).collect(),
        })
        .collect())
}

/// The issues of a response to `query` with `n` aliases; an alias with no data is "not found".
pub fn parse(body: &str, n: usize) -> Result<Vec<Result<Issue, String>>, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Linear: bad response: {e}"))?;
    let data = match v.get("data") {
        Some(d) if d.is_object() => d,
        _ => {
            let msg = v["errors"][0]["message"].as_str().unwrap_or("no data");
            return Err(format!("Linear: {msg}"));
        }
    };
    Ok((0..n)
        .map(|i| {
            let raw = data
                .get(format!("i{i}"))
                .filter(|x| !x.is_null())
                .ok_or_else(|| "not found in Linear".to_string())?;
            let r: IssueRaw = serde_json::from_value(raw.clone())
                .map_err(|e| format!("Linear: bad issue: {e}"))?;
            let done = |c: &&Child| matches!(c.state.kind.as_str(), "completed" | "canceled");
            Ok(Issue {
                identifier: r.identifier,
                title: r.title,
                state: r.state.name,
                state_type: r.state.kind,
                comments: r.comments.nodes.len() as u32,
                children: r.children.nodes.len() as u32,
                children_done: r.children.nodes.iter().filter(done).count() as u32,
                attachments: r.attachments.nodes.len() as u32,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_id_takes_linear_issue_urls_only() {
        let id = issue_id;
        assert_eq!(
            id("https://linear.app/cancore/issue/CAN-3361"),
            Some("CAN-3361")
        );
        assert_eq!(
            id("https://linear.app/cancore/issue/CAN-3361/fix-the-thing?x=1"),
            Some("CAN-3361")
        );
        assert_eq!(id("https://linear.app/cancore/project/CAN-1"), None);
        assert_eq!(id("https://linear.app/cancore/issue/CAN-x"), None);
        assert_eq!(id("https://linear.app/cancore/issue/C\"N-1"), None);
        assert_eq!(id("https://github.com/o/r/issues/1"), None);
    }

    #[test]
    fn key_from_reads_plain_exported_and_quoted_values() {
        assert_eq!(
            key_from("A=1\nLINEAR_API_KEY=lin_x\n").as_deref(),
            Some("lin_x")
        );
        assert_eq!(
            key_from("export LINEAR_API_KEY=\"lin_y\"").as_deref(),
            Some("lin_y")
        );
        assert_eq!(key_from("LINEAR_API_KEY='lin_z'").as_deref(), Some("lin_z"));
        assert_eq!(key_from("LINEAR_API_KEY=\nOTHER=1"), None);
        assert_eq!(key_from("# LINEAR_API_KEY=lin_x"), None);
    }

    #[test]
    fn parse_counts_and_reports_missing_aliases() {
        let body = r#"{"data": {
            "i0": {"identifier": "CAN-1", "title": "Fix it",
                   "state": {"name": "In Progress", "type": "started"},
                   "comments": {"nodes": [{"id": "a"}, {"id": "b"}]},
                   "children": {"nodes": [{"state": {"type": "completed"}},
                                          {"state": {"type": "started"}},
                                          {"state": {"type": "canceled"}}]},
                   "attachments": {"nodes": [{"id": "c"}]}},
            "i1": null},
            "errors": [{"message": "Entity not found", "path": ["i1"]}]}"#;
        let v = parse(body, 2).unwrap();
        assert_eq!(
            v[0],
            Ok(Issue {
                identifier: "CAN-1".into(),
                title: "Fix it".into(),
                state: "In Progress".into(),
                state_type: "started".into(),
                comments: 2,
                children: 3,
                children_done: 2,
                attachments: 1,
            })
        );
        assert_eq!(v[1], Err("not found in Linear".into()));
        let bad = parse(r#"{"errors": [{"message": "Authentication required"}]}"#, 1);
        assert_eq!(bad, Err("Linear: Authentication required".into()));
    }

    #[test]
    fn queue_query_escapes_and_clamps() {
        let q = queue_query("CAN", r#"Re"ady"#, 500);
        assert!(q.contains("issues(last: 100, orderBy: createdAt"), "{q}");
        assert!(q.contains(r#"team: { key: { eq: "CAN" } }"#), "{q}");
        assert!(q.contains(r#"state: { name: { eq: "Re\"ady" } }"#), "{q}");
        assert!(queue_query("CAN", "Ready", 0).contains("last: 1,"));
    }

    #[test]
    fn queue_from_a_response() {
        let body = r#"{"data": {"issues": {"nodes": [
            {"identifier": "CAN-1", "title": "Fix it", "description": "Steps",
             "url": "https://linear.app/w/issue/CAN-1/fix-it",
             "labels": {"nodes": [{"name": "bug"}]}},
            {"identifier": "CAN-2", "title": "T", "description": null, "url": "u",
             "labels": {"nodes": []}}]}}}"#;
        let v = parse_queue(body).unwrap();
        assert_eq!(
            v[0],
            QueueIssue {
                identifier: "CAN-1".into(),
                title: "Fix it".into(),
                body: "Steps".into(),
                url: "https://linear.app/w/issue/CAN-1/fix-it".into(),
                labels: vec!["bug".into()],
            }
        );
        assert_eq!((v.len(), v[1].body.as_str()), (2, ""));
        assert_eq!(
            parse_queue(r#"{"data": null, "errors": [{"message": "Rate limit"}]}"#),
            Err("Linear: Rate limit".into())
        );
        assert!(parse_queue(r#"{"data": {}}"#).is_err());
    }

    #[test]
    fn a_project_without_a_key_answers_without_asking_linear() {
        let dir = std::env::temp_dir().join(format!("pa-linear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = "https://linear.app/w/issue/CAN-1".to_string();
        let items = [protoagent_protocol::LinearItem {
            dir: dir.to_string_lossy().into(),
            url: url.clone(),
        }];
        let v = poll(&std::sync::Mutex::default(), &items);
        let e = &v.entries[&url];
        assert!(e.error.contains(".env.proto"), "{}", e.error);
        assert_eq!(e.fetched_at, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn busy_guard_resets_on_release_and_unwind() {
        let p = std::sync::Mutex::new(Poller::default());
        {
            let mut g = p.lock().unwrap();
            let busy = BusyGuard::new(&p, &mut g);
            assert!(g.busy);
            busy.release(&mut g);
            assert!(!g.busy);
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = p.lock().unwrap();
            let _busy = BusyGuard::new(&p, &mut g);
            drop(g);
            panic!("boom");
        }));
        assert!(panicked.is_err());
        assert!(!p.lock().unwrap().busy);
    }

    #[test]
    fn concurrent_poll_while_busy_preserves_busy_flag() {
        let p = std::sync::Mutex::new(Poller {
            busy: true,
            ..Poller::default()
        });
        let items = [protoagent_protocol::LinearItem {
            dir: "/nonexistent".into(),
            url: "https://linear.app/w/issue/CAN-1".into(),
        }];
        let v = poll(&p, &items);
        assert!(v.entries.is_empty());
        assert!(p.lock().unwrap().busy, "must not clobber in-flight busy");
    }

    #[test]
    fn poll_with_changed_stays_false_on_cache_hit() {
        let url = "https://linear.app/w/issue/CAN-42".to_string();
        let mut poller = Poller::default();
        poller.cache.insert(
            url.clone(),
            Entry {
                fetched_at: crate::time::unix_now(),
                ..Entry::default()
            },
        );
        let p = std::sync::Mutex::new(poller);
        let items = [protoagent_protocol::LinearItem {
            dir: "/nonexistent".into(),
            url,
        }];
        let (v, changed) = poll_with_changed(&p, &items);
        assert!(!changed);
        assert_eq!(p.lock().unwrap().rev(), 0);
        assert_eq!(v.entries.len(), 1);
    }
}
