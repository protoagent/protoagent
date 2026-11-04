//! The node's poller: the daemon polls GitHub with its own token (fleet.md, Р7).

use super::auth::{connect, fetch, Client, Problem};
use super::query::{load_cache, plan, save_cache, Cache, Rate, RATE_FLOOR};
use super::target::{repo_of, Target};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Whose token the node uses. Never the token itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewer {
    pub login: String,
    /// one of `SOURCES`
    pub source: String,
}

impl Client {
    pub fn viewer(&self) -> Viewer {
        Viewer {
            login: self.login.clone(),
            source: self.source.into(),
        }
    }
}

/// One answer of the node's poller: the cache entries of what was asked, and why GitHub may be
/// unavailable on this node (`problem: no_token` is "No GitHub token on <node>").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    /// None until a token is found and validated
    #[serde(default)]
    pub viewer: Option<Viewer>,
    /// the last failure (connect or fetch); None = fine or still connecting
    #[serde(default)]
    pub problem: Option<Problem>,
    #[serde(default)]
    pub rate: Option<Rate>,
    /// by `Target::key`; only targets fetched at least once
    #[serde(default)]
    pub entries: Cache,
    /// GitHub (owner, repo) of each asked checkout; None = not a GitHub checkout
    #[serde(default)]
    pub remotes: BTreeMap<String, Option<(String, String)>>,
}

/// Poller state: one per node. The cache is `cache_path(home)` of the home `poll` is given,
/// intervals are `plan`'s.
#[derive(Default)]
pub struct Poller {
    client: Option<Client>,
    problem: Option<Problem>,
    rate: Option<Rate>,
    cache: Cache,
    loaded: bool,
    /// unix seconds; nothing is sent before it (after a failure)
    retry_at: u64,
    /// a connect or fetch in flight: other polls answer from the cache
    busy: bool,
    /// checkout dir → its GitHub (owner, repo) and when `git remote` was asked
    remotes: BTreeMap<String, (Option<(String, String)>, u64)>,
}

/// `origin` can change: a checkout's remote is asked again after this many seconds.
const REMOTE_TTL: u64 = 300;
/// Clients name the checkouts: past this many, the ones not asked now are forgotten.
const REMOTES_MAX: usize = 256;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Answers from the cache after refreshing what `plan` says is due: PR / issue `urls` and the
/// PRs opened from each (checkout dir, branch) of `heads`. Blocks for the network; the lock is
/// not held meanwhile, and only one refresh runs at a time. `home` holds the disk cache.
pub fn poll(
    p: &std::sync::Mutex<Poller>,
    home: &std::path::Path,
    urls: &[String],
    heads: &[protoagent_protocol::GithubHead],
    focused: bool,
) -> View {
    let now = unix_now();
    let heads: Vec<_> = heads.iter().filter(|h| !h.branch.is_empty()).collect();
    // `git remote` runs outside the lock: other polls and the PR actions do not wait on it
    let due: BTreeSet<&str> = {
        let g = p.lock().unwrap();
        heads
            .iter()
            .map(|h| h.cwd.as_str())
            .filter(|c| {
                g.remotes
                    .get(*c)
                    .is_none_or(|(_, at)| now >= at + REMOTE_TTL)
            })
            .collect()
    };
    let found: Vec<_> = due
        .into_iter()
        .map(|c| (c.to_string(), (repo_of(std::path::Path::new(c)), now)))
        .collect();
    let mut g = p.lock().unwrap();
    if g.remotes.len() + found.len() > REMOTES_MAX {
        g.remotes.retain(|c, _| heads.iter().any(|h| &h.cwd == c));
    }
    g.remotes.extend(found);
    if !g.loaded {
        g.cache = load_cache(home);
        g.loaded = true;
    }
    let mut targets: Vec<Target> = Vec::new();
    for h in &heads {
        let remote = g.remotes.get(&h.cwd).and_then(|(r, _)| r.clone());
        if let Some((owner, repo)) = remote {
            targets.push(Target::Head {
                owner,
                repo,
                branch: h.branch.clone(),
            });
        }
    }
    targets.extend(urls.iter().filter_map(|u| Target::from_url(u)));
    let keys: Vec<String> = targets.iter().map(Target::key).collect();
    if !g.busy && now >= g.retry_at {
        if g.client.is_none() {
            g.busy = true;
            drop(g);
            let r = connect();
            g = p.lock().unwrap();
            g.busy = false;
            match r {
                Ok(c) => {
                    g.client = Some(c);
                    g.problem = None;
                }
                Err(e) => {
                    // a missing or rejected token changes rarely; the network comes back
                    let wait = if matches!(e, Problem::Unreachable(_)) {
                        60
                    } else {
                        600
                    };
                    g.retry_at = now + wait;
                    g.problem = Some(e);
                }
            }
        }
        if let Some(client) = g.client.clone() {
            let now_utc = protoagent_protocol::now_rfc3339();
            let paused = g.rate.as_ref().is_some_and(|r| {
                r.remaining < RATE_FLOOR && r.reset_at.get(..19) > now_utc.get(..19)
            });
            let due = plan(&g.cache, &keys, now, focused, paused);
            let mut due_targets: Vec<Target> = Vec::new();
            for t in &targets {
                if due.contains(&t.key()) && !due_targets.contains(t) {
                    due_targets.push(t.clone());
                }
            }
            if !due_targets.is_empty() {
                g.busy = true;
                drop(g);
                let r = fetch(&client, &due_targets, now);
                g = p.lock().unwrap();
                g.busy = false;
                match r {
                    Ok(f) => {
                        if !f.entries.is_empty() {
                            g.cache.extend(f.entries);
                            save_cache(home, &mut g.cache, now);
                        }
                        g.rate = f.rate.or(g.rate.take());
                        g.problem = None;
                    }
                    Err(e) => {
                        if e == Problem::BadToken {
                            // revoked since connect: walk the chain again
                            g.client = None;
                        }
                        g.retry_at = now + 60;
                        g.problem = Some(e);
                    }
                }
            }
        }
    }
    View {
        viewer: g.client.as_ref().map(Client::viewer),
        problem: g.problem.clone(),
        rate: g.rate.clone(),
        entries: keys
            .iter()
            .filter_map(|k| Some((k.clone(), g.cache.get(k)?.clone())))
            .collect(),
        remotes: heads
            .iter()
            .filter_map(|h| Some((h.cwd.clone(), g.remotes.get(&h.cwd)?.0.clone())))
            .collect(),
    }
}

/// The node's validated client for an explicit action, connecting if needed.
pub fn client(p: &std::sync::Mutex<Poller>) -> Result<Client, Problem> {
    if let Some(c) = p.lock().unwrap().client.clone() {
        return Ok(c);
    }
    let c = connect()?;
    p.lock().unwrap().client = Some(c.clone());
    Ok(c)
}

/// After a merge: entries holding `url` refresh on the next poll.
pub fn invalidate(p: &std::sync::Mutex<Poller>, url: &str) {
    for e in p.lock().unwrap().cache.values_mut() {
        if e.prs.iter().any(|s| s.url == url) {
            e.fetched_at = 0;
        }
    }
}
