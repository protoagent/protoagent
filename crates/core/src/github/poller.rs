//! The node's poller: the daemon polls GitHub with its own token (fleet.md, P7).

use super::auth::{connect, fetch, Client, Problem};
use super::query::{load_cache, plan, prune_cache, write_cache, Cache, Rate, RATE_FLOOR};
use super::target::{repo_of, Target};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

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
    /// per-poller condvar notified whenever `busy` clears (never share a static `Condvar`
    /// across distinct `Mutex<Poller>` instances: pthread condvars panic on macOS)
    busy_done: std::sync::Arc<std::sync::Condvar>,
    /// checkout dir → its GitHub (owner, repo) and when `git remote` was asked
    remotes: BTreeMap<String, (Option<(String, String)>, u64)>,
}

/// `origin` can change: a checkout's remote is asked again after this many seconds.
const REMOTE_TTL: u64 = 300;
/// Clients name the checkouts: past this many, the ones not asked now are forgotten.
const REMOTES_MAX: usize = 256;

/// RAII guard for `Poller::busy`: clears `busy` and wakes waiters even on panic/unwind.
struct BusyGuard<'a> {
    poller: &'a std::sync::Mutex<Poller>,
    busy_done: std::sync::Arc<std::sync::Condvar>,
    active: bool,
}

impl<'a> BusyGuard<'a> {
    fn new(poller: &'a std::sync::Mutex<Poller>, g: &mut Poller) -> Self {
        debug_assert!(!g.busy);
        g.busy = true;
        Self {
            poller,
            busy_done: std::sync::Arc::clone(&g.busy_done),
            active: true,
        }
    }

    /// Clears `busy` under an already-held lock guard (avoids a second lock on the happy path).
    fn release(mut self, g: &mut Poller) {
        g.busy = false;
        self.active = false;
        self.busy_done.notify_all();
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut g = self.poller.lock().unwrap_or_else(|e| e.into_inner());
            g.busy = false;
            self.busy_done.notify_all();
        }
    }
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
    poll_with_changed(p, home, urls, heads, focused).0
}

/// Like [`poll`], also returning `true` when a network fetch updated cached entries.
pub fn poll_with_changed(
    p: &std::sync::Mutex<Poller>,
    home: &std::path::Path,
    urls: &[String],
    heads: &[protoagent_protocol::GithubHead],
    focused: bool,
) -> (View, bool) {
    let now = crate::time::unix_now();
    let heads: Vec<_> = heads.iter().filter(|h| !h.branch.is_empty()).collect();
    // `git remote` runs outside the lock: other polls and the PR actions do not wait on it
    let (need_load, due): (bool, BTreeSet<&str>) = {
        let g = p.lock().unwrap();
        let due = heads
            .iter()
            .map(|h| h.cwd.as_str())
            .filter(|c| {
                g.remotes
                    .get(*c)
                    .is_none_or(|(_, at)| now >= at + REMOTE_TTL)
            })
            .collect();
        (!g.loaded, due)
    };
    let found: Vec<_> = due
        .into_iter()
        .map(|c| (c.to_string(), (repo_of(std::path::Path::new(c)), now)))
        .collect();
    // Load the disk cache outside the poller mutex so other callers do not block on I/O.
    let disk_cache = need_load.then(|| load_cache(home));
    let mut g = p.lock().unwrap();
    if g.remotes.len() + found.len() > REMOTES_MAX {
        let keep_cwds: HashSet<&str> = heads.iter().map(|h| h.cwd.as_str()).collect();
        g.remotes.retain(|c, _| keep_cwds.contains(c.as_str()));
    }
    g.remotes.extend(found);
    if !g.loaded {
        if let Some(disk) = disk_cache {
            for (k, v) in disk {
                g.cache.entry(k).or_insert(v);
            }
        }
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
    let mut cache_to_save: Option<Cache> = None;
    if !g.busy && now >= g.retry_at {
        if g.client.is_none() {
            let busy = BusyGuard::new(p, &mut g);
            drop(g);
            let r = connect();
            g = p.lock().unwrap();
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
            busy.release(&mut g);
        }
        if let Some(client) = g.client.clone() {
            let now_utc = protoagent_protocol::now_rfc3339();
            let paused = g.rate.as_ref().is_some_and(|r| {
                r.remaining < RATE_FLOOR && r.reset_at.get(..19) > now_utc.get(..19)
            });
            let due: HashSet<String> = plan(&g.cache, &keys, now, focused, paused)
                .into_iter()
                .collect();
            let mut seen_targets = HashSet::with_capacity(due.len());
            let mut due_targets: Vec<Target> = Vec::new();
            for t in &targets {
                let key = t.key();
                if due.contains(&key) && seen_targets.insert(key) {
                    due_targets.push(t.clone());
                }
            }
            if !due_targets.is_empty() {
                let busy = BusyGuard::new(p, &mut g);
                drop(g);
                let r = fetch(&client, &due_targets, now);
                g = p.lock().unwrap();
                match r {
                    Ok(f) => {
                        if !f.entries.is_empty() {
                            g.cache.extend(f.entries);
                            prune_cache(&mut g.cache, now);
                            cache_to_save = Some(g.cache.clone());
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
                busy.release(&mut g);
            }
        }
    }
    let view = View {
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
    };
    let changed = cache_to_save.is_some();
    drop(g);
    if let Some(snap) = cache_to_save {
        write_cache(home, &snap);
    }
    (view, changed)
}

/// The node's validated client for an explicit action, connecting if needed.
/// Coordinates with `Poller::busy` so concurrent callers wait for an in-flight
/// connect instead of running duplicate handshakes.
pub fn client(p: &std::sync::Mutex<Poller>) -> Result<Client, Problem> {
    client_with(p, connect)
}

fn client_with(
    p: &std::sync::Mutex<Poller>,
    do_connect: impl FnOnce() -> Result<Client, Problem>,
) -> Result<Client, Problem> {
    let mut g = p.lock().unwrap();
    let mut waited = false;
    loop {
        if let Some(c) = g.client.clone() {
            return Ok(c);
        }
        if !g.busy {
            if waited {
                if let Some(problem) = g.problem.clone() {
                    return Err(problem);
                }
            }
            let busy = BusyGuard::new(p, &mut g);
            drop(g);
            let res = do_connect();
            let mut g = p.lock().unwrap();
            match res {
                Ok(c) => {
                    g.client = Some(c.clone());
                    g.problem = None;
                    busy.release(&mut g);
                    return Ok(c);
                }
                Err(e) => {
                    g.problem = Some(e.clone());
                    busy.release(&mut g);
                    return Err(e);
                }
            }
        }
        let busy_done = std::sync::Arc::clone(&g.busy_done);
        g = busy_done.wait(g).unwrap();
        waited = true;
    }
}

/// After a merge: entries holding `url` refresh on the next poll.
pub fn invalidate(p: &std::sync::Mutex<Poller>, url: &str) {
    for e in p.lock().unwrap().cache.values_mut() {
        if e.prs.iter().any(|s| s.url == url) {
            e.fetched_at = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn fake_client() -> Client {
        Client {
            token: "tok".into(),
            login: "alice".into(),
            source: "GITHUB_TOKEN",
        }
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
    fn client_coalesces_concurrent_connect_calls() {
        let p = Arc::new(std::sync::Mutex::new(Poller::default()));
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let p1 = Arc::clone(&p);
        let c1 = Arc::clone(&calls);
        let t1 = std::thread::spawn(move || {
            client_with(&p1, || {
                c1.fetch_add(1, Ordering::SeqCst);
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(fake_client())
            })
        });

        entered_rx.recv().unwrap();
        let p2 = Arc::clone(&p);
        let c2 = Arc::clone(&calls);
        let t2 = std::thread::spawn(move || {
            client_with(&p2, || {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(fake_client())
            })
        });

        // Give t2 a moment to enter the condvar wait while t1 still holds `busy`.
        std::thread::sleep(std::time::Duration::from_millis(30));
        release_tx.send(()).unwrap();

        let r1 = t1.join().unwrap().unwrap();
        let r2 = t2.join().unwrap().unwrap();
        assert_eq!(r1.login, "alice");
        assert_eq!(r2.login, "alice");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!p.lock().unwrap().busy);
    }

    #[test]
    fn client_recovers_after_connecting_thread_panics() {
        let p = Arc::new(std::sync::Mutex::new(Poller::default()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let p1 = Arc::clone(&p);
        let t1 = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client_with(&p1, || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    panic!("connect boom");
                })
            }))
        });

        entered_rx.recv().unwrap();
        let p2 = Arc::clone(&p);
        let t2 = std::thread::spawn(move || client_with(&p2, || Ok(fake_client())));

        std::thread::sleep(std::time::Duration::from_millis(30));
        release_tx.send(()).unwrap();

        assert!(t1.join().unwrap().is_err());
        let r2 = t2.join().unwrap().unwrap();
        assert_eq!(r2.login, "alice");
        assert!(!p.lock().unwrap().busy);
    }

    #[test]
    fn distinct_pollers_use_independent_condvars() {
        let p_a = Arc::new(std::sync::Mutex::new(Poller::default()));
        let p_b = Arc::new(std::sync::Mutex::new(Poller::default()));
        let (entered_a_tx, entered_a_rx) = std::sync::mpsc::channel();
        let (entered_b_tx, entered_b_rx) = std::sync::mpsc::channel();
        let (release_a_tx, release_a_rx) = std::sync::mpsc::channel();
        let (release_b_tx, release_b_rx) = std::sync::mpsc::channel();

        let p_a1 = Arc::clone(&p_a);
        let t_a1 = std::thread::spawn(move || {
            client_with(&p_a1, || {
                entered_a_tx.send(()).unwrap();
                release_a_rx.recv().unwrap();
                Ok(fake_client())
            })
        });
        let p_b1 = Arc::clone(&p_b);
        let t_b1 = std::thread::spawn(move || {
            client_with(&p_b1, || {
                entered_b_tx.send(()).unwrap();
                release_b_rx.recv().unwrap();
                Ok(fake_client())
            })
        });

        entered_a_rx.recv().unwrap();
        entered_b_rx.recv().unwrap();

        let p_a2 = Arc::clone(&p_a);
        let t_a2 = std::thread::spawn(move || client_with(&p_a2, || Ok(fake_client())));
        let p_b2 = Arc::clone(&p_b);
        let t_b2 = std::thread::spawn(move || client_with(&p_b2, || Ok(fake_client())));

        std::thread::sleep(std::time::Duration::from_millis(30));
        release_a_tx.send(()).unwrap();
        release_b_tx.send(()).unwrap();

        assert_eq!(t_a1.join().unwrap().unwrap().login, "alice");
        assert_eq!(t_a2.join().unwrap().unwrap().login, "alice");
        assert_eq!(t_b1.join().unwrap().unwrap().login, "alice");
        assert_eq!(t_b2.join().unwrap().unwrap().login, "alice");
        assert!(!p_a.lock().unwrap().busy);
        assert!(!p_b.lock().unwrap().busy);
    }
}
