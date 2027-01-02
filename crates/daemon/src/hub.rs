use crossbeam_channel::{Receiver, RecvError, Sender, TryRecvError};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

/// Event sent to a subscriber (attach client).
#[derive(Debug, Clone)]
pub enum HubEvent {
    /// one buffer per PTY read, shared by every subscriber
    Output(Arc<[u8]>),
    Status(String, i32),
    /// The PTY took a new size: every client sizes its grid to it, whoever asked
    Size(u16, u16),
}

/// Fans out session output to subscribers with a drop+gap policy (4.5.3):
/// the producer never blocks; a lagging client receives Gap.
#[derive(Default)]
pub struct Hub {
    subs: Mutex<HashMap<u64, Sub>>,
    next: AtomicU64,
}

/// A subscriber is dropped once this much output is queued for it. The limit used to be
/// 1024 events — ~120 KB, about 3 ms of a `seq` flood (PTY reads are ~116 B), so a single
/// scheduling hiccup of the connection thread dropped the client.
pub const LAG_LIMIT: usize = 4 << 20;

struct Sub {
    tx: Sender<HubEvent>,
    /// output bytes sent but not yet received
    pending: Arc<AtomicUsize>,
    /// set when evicted for exceeding `LAG_LIMIT` so `HubRx` stops without draining stale frames
    lagged: Arc<AtomicBool>,
    /// optional coalesced wakeup callback (e.g. `tokio::sync::Notify`)
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Drop for Sub {
    fn drop(&mut self) {
        // Wake awaiting attach tasks on eviction, unsubscribe, or Hub drop.
        // Callbacks are lock-free `Notify::notify_one()` handles that never re-enter `Hub::subs`.
        self.wake();
    }
}

impl Sub {
    fn wake(&self) {
        if let Some(w) = &self.wake {
            w();
        }
    }

    /// Queues `ev` (`bytes` of output); false drops the subscriber.
    fn offer(&self, ev: &HubEvent, bytes: usize) -> bool {
        // client too far behind — detach, it re-reads from the tail
        if self
            .pending
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes)
            > LAG_LIMIT
        {
            self.lagged.store(true, Ordering::Release);
            self.wake();
            return false;
        }
        let ok = self.tx.send(ev.clone()).is_ok();
        if ok {
            self.wake();
        }
        ok
    }
}

/// Receiving end of a subscription; keeps the pending byte count and lag flag of its subscriber.
pub struct HubRx {
    rx: Receiver<HubEvent>,
    pending: Arc<AtomicUsize>,
    lagged: Arc<AtomicBool>,
}

impl HubRx {
    fn took(&self, ev: HubEvent) -> HubEvent {
        if let HubEvent::Output(d) = &ev {
            self.pending.fetch_sub(d.len(), Ordering::Relaxed);
        }
        ev
    }

    pub fn is_lagged(&self) -> bool {
        self.lagged.load(Ordering::Acquire)
    }

    pub fn recv(&self) -> Result<HubEvent, RecvError> {
        if self.is_lagged() {
            return Err(RecvError);
        }
        let ev = self.rx.recv().map(|ev| self.took(ev))?;
        if self.is_lagged() {
            return Err(RecvError);
        }
        Ok(ev)
    }

    pub fn try_recv(&self) -> Result<HubEvent, TryRecvError> {
        if self.is_lagged() {
            return Err(TryRecvError::Disconnected);
        }
        let ev = self.rx.try_recv().map(|ev| self.took(ev))?;
        if self.is_lagged() {
            return Err(TryRecvError::Disconnected);
        }
        Ok(ev)
    }
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> (u64, HubRx) {
        self.subscribe_inner(None)
    }

    /// Like [`Self::subscribe`], invoking `wake` whenever an event is queued or the subscriber
    /// is evicted for lagging behind `LAG_LIMIT`.
    pub fn subscribe_with_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) -> (u64, HubRx) {
        self.subscribe_inner(Some(wake))
    }

    fn subscribe_inner(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> (u64, HubRx) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let pending = Arc::new(AtomicUsize::new(0));
        let lagged = Arc::new(AtomicBool::new(false));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let sub = Sub {
            tx,
            pending: Arc::clone(&pending),
            lagged: Arc::clone(&lagged),
            wake,
        };
        self.subs.lock().unwrap().insert(id, sub);
        (
            id,
            HubRx {
                rx,
                pending,
                lagged,
            },
        )
    }

    /// Attached clients right now; a test waits on it to see a lagging one dropped.
    pub fn subscribers(&self) -> usize {
        self.subs.lock().unwrap().len()
    }

    pub fn unsubscribe(&self, id: u64) {
        self.subs.lock().unwrap().remove(&id);
    }

    pub fn broadcast(&self, ev: &HubEvent) {
        let bytes = match ev {
            HubEvent::Output(d) => d.len(),
            HubEvent::Status(..) | HubEvent::Size(..) => 0,
        };
        self.subs
            .lock()
            .unwrap()
            .retain(|_, sub| sub.offer(ev, bytes));
    }

    /// A PTY read to every subscriber: no copy when nobody is attached, one shared buffer
    /// otherwise (this runs under the session's log lock on every read).
    pub fn broadcast_output(&self, data: &[u8]) {
        let mut subs = self.subs.lock().unwrap();
        if subs.is_empty() {
            return;
        }
        let ev = HubEvent::Output(Arc::from(data));
        subs.retain(|_, sub| sub.offer(&ev, data.len()));
    }

    pub fn send_status(&self, status: &str, exit_code: i32) {
        self.broadcast(&HubEvent::Status(status.to_string(), exit_code));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_one_shared_buffer_and_nothing_without_subscribers() {
        let hub = Hub::new();
        hub.broadcast_output(b"nobody");
        let (_, a) = hub.subscribe();
        let (_, b) = hub.subscribe();
        assert!(
            a.try_recv().is_err(),
            "output before the subscription is not queued"
        );
        hub.broadcast_output(b"hi");
        let (Ok(HubEvent::Output(x)), Ok(HubEvent::Output(y))) = (a.try_recv(), b.try_recv())
        else {
            panic!("both subscribers get the output");
        };
        assert_eq!(&*x, b"hi");
        assert!(Arc::ptr_eq(&x, &y), "one buffer, not a copy per subscriber");
        assert_eq!(
            a.pending.load(Ordering::Relaxed),
            0,
            "received bytes leave the count"
        );
    }

    #[test]
    fn lagged_subscriber_stops_immediately_without_draining_queued_frames() {
        let hub = Hub::new();
        let (_, rx) = hub.subscribe();
        let chunk = vec![b'x'; 64 << 10];
        while hub.subscribers() > 0 {
            hub.broadcast_output(&chunk);
        }
        assert!(rx.is_lagged());
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Disconnected);
        assert!(rx.recv().is_err());
    }

    #[test]
    fn clean_unsubscribe_still_delivers_queued_status() {
        let hub = Hub::new();
        let (id, rx) = hub.subscribe();
        hub.send_status("stopped", 0);
        hub.unsubscribe(id);
        assert!(!rx.is_lagged());
        assert!(matches!(
            rx.recv(),
            Ok(HubEvent::Status(ref status, 0)) if status == "stopped"
        ));
        assert!(rx.recv().is_err());
    }
}
