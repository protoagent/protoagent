//! Session summaries (`core::summary`): one background thread makes them one at a time, from
//! the jobs a `Project { summarize }` snapshot found due. A job already queued or running is
//! not queued again, so a client polling the snapshot does not pay twice; a job that failed is
//! not retried until its transcript changes, so a missing `claude` does not loop.

use protoagent_core::summary::{self, Job, Stamp};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Jobs waiting: more than this and new ones wait for a later snapshot.
const QUEUE: usize = 64;
const FAILED_PRUNE_AT: usize = 256;
const FAILED_MAX: usize = 1024;
const FAILED_TTL: Duration = Duration::from_secs(3600);

#[derive(Default)]
pub struct Summarizer {
    /// started on the first job: a daemon nobody asks for summaries runs no thread
    tx: OnceLock<SyncSender<Job>>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// queued or running
    busy: HashSet<Job>,
    /// the transcript stamp each failed job was tried at, plus when it failed
    failed: HashMap<Job, (Stamp, Instant)>,
}

fn prune_failed(failed: &mut HashMap<Job, (Stamp, Instant)>, now: Instant) {
    if failed.len() <= FAILED_PRUNE_AT {
        return;
    }
    failed.retain(|job, (_, at)| {
        now.saturating_duration_since(*at) <= FAILED_TTL && job.transcript.exists()
    });
    if failed.len() <= FAILED_MAX {
        return;
    }
    let excess = failed.len() - FAILED_MAX;
    let mut oldest: Vec<(Instant, Job)> = failed
        .iter()
        .map(|(job, (_, at))| (*at, job.clone()))
        .collect();
    oldest.sort_by_key(|(at, _)| *at);
    for (_, job) in oldest.into_iter().take(excess) {
        failed.remove(&job);
    }
}

impl Summarizer {
    /// Queues the jobs not queued, running or failed on this transcript yet; never blocks.
    pub fn offer(&self, jobs: Vec<Job>) {
        let tx = self.tx.get_or_init(|| {
            let (tx, rx) = sync_channel(QUEUE);
            let state = Arc::clone(&self.state);
            std::thread::Builder::new()
                .name("summarizer".into())
                .spawn(move || run(rx, state))
                .expect("spawn the summarizer thread");
            tx
        });
        for job in jobs {
            let stamp = summary::stamp_of(&job.transcript).map(|(s, _)| s);
            {
                let mut st = self.state.lock().unwrap();
                let failed_here =
                    stamp.is_some() && st.failed.get(&job).map(|(s, _)| s) == stamp.as_ref();
                if failed_here || !st.busy.insert(job.clone()) {
                    continue;
                }
            }
            let key = job.clone();
            if tx.try_send(job).is_err() {
                // full: a later snapshot offers it again
                self.state.lock().unwrap().busy.remove(&key);
            }
        }
    }

    #[cfg(test)]
    fn settled(&self) -> bool {
        self.state.lock().unwrap().busy.is_empty()
    }
}

fn run(rx: Receiver<Job>, state: Arc<Mutex<State>>) {
    for job in rx {
        let stamp = summary::stamp_of(&job.transcript).map(|(s, _)| s);
        let failed = summary::make(&job).err();
        let mut st = state.lock().unwrap();
        match (failed, stamp) {
            (Some(e), Some(s)) => {
                dwarn!("daemon", "summary of {}: {e:#}", job.id);
                let now = Instant::now();
                st.failed.insert(job.clone(), (s, now));
                prune_failed(&mut st.failed, now);
            }
            (Some(e), None) => dwarn!("daemon", "summary of {}: {e:#}", job.id),
            (None, _) => {
                st.failed.remove(&job);
            }
        }
        st.busy.remove(&job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(s: &Summarizer) {
        for _ in 0..200 {
            if s.settled() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the summarizer did not finish its job");
    }

    /// A transcript without turns fails before any model call; it is not retried until the
    /// transcript changes.
    #[test]
    fn a_failed_job_waits_for_its_transcript_to_change() {
        let dir = std::env::temp_dir().join(format!("pa-summarizer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let transcript = dir.join("s.jsonl");
        std::fs::write(&transcript, "{}\n").expect("write");
        let job = Job {
            workdir: dir.clone(),
            id: "a1".into(),
            transcript: transcript.clone(),
            kind: protoagent_core::agent::AgentKind::Claude,
        };
        let s = Summarizer::default();
        s.offer(vec![job.clone()]);
        wait(&s);
        let failed = |s: &Summarizer| s.state.lock().unwrap().failed.contains_key(&job);
        assert!(failed(&s), "no turns: failed");

        s.offer(vec![job.clone()]);
        assert!(s.settled(), "the same transcript is not tried again");

        std::fs::write(&transcript, "{}\n{}\n").expect("grow");
        s.offer(vec![job.clone()]);
        assert!(
            !s.settled() || failed(&s),
            "a changed transcript is tried again"
        );
        wait(&s);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn prune_failed_drops_missing_transcripts_and_stale_entries() {
        let dir = std::env::temp_dir().join(format!("pa-sum-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let live = dir.join("live.jsonl");
        std::fs::write(&live, "{}\n").expect("write");
        let now = Instant::now();
        let old = now - FAILED_TTL - Duration::from_secs(10);
        let stamp = Stamp {
            mtime_ns: 0,
            size: 1,
        };
        let mut failed = HashMap::new();
        for i in 0..=FAILED_PRUNE_AT {
            let job = Job {
                workdir: dir.clone(),
                id: format!("missing-{i}"),
                transcript: dir.join(format!("missing-{i}.jsonl")),
                kind: protoagent_core::agent::AgentKind::Claude,
            };
            failed.insert(job, (stamp, now));
        }
        let stale_job = Job {
            workdir: dir.clone(),
            id: "stale".into(),
            transcript: live.clone(),
            kind: protoagent_core::agent::AgentKind::Claude,
        };
        let keep_job = Job {
            workdir: dir.clone(),
            id: "keep".into(),
            transcript: live.clone(),
            kind: protoagent_core::agent::AgentKind::Claude,
        };
        failed.insert(stale_job.clone(), (stamp, old));
        failed.insert(keep_job.clone(), (stamp, now));

        prune_failed(&mut failed, now);
        assert_eq!(failed.len(), 1);
        assert!(failed.contains_key(&keep_job));
        assert!(!failed.contains_key(&stale_job));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
