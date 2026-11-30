//! Session summaries (`core::summary`): one background thread makes them one at a time, from
//! the jobs a `Project { summarize }` snapshot found due. A job already queued or running is
//! not queued again, so a client polling the snapshot does not pay twice; a job that failed is
//! not retried until its transcript changes, so a missing `claude` does not loop.

use protoagent_core::summary::{self, Job, Stamp};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};

/// Jobs waiting: more than this and new ones wait for a later snapshot.
const QUEUE: usize = 64;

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
    /// the transcript stamp each failed job was tried at
    failed: HashMap<Job, Stamp>,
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
                let failed_here = stamp.is_some() && st.failed.get(&job) == stamp.as_ref();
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
                st.failed.insert(job.clone(), s);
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
}
