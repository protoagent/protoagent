use crossbeam_channel::{Receiver, RecvError, Sender, TryRecvError};
use protoagent_protocol::now_rfc3339;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;

/// Событие подписчику (attach-клиенту).
#[derive(Debug, Clone)]
pub enum HubEvent {
    /// one buffer per PTY read, shared by every subscriber
    Output(Arc<[u8]>),
    Status(String, i32),
}

/// Развёртка вывода сессии подписчикам с политикой drop+gap (4.5.3):
/// продюсер никогда не ждёт; отставший клиент получает Gap.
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
}

impl Sub {
    /// Queues `ev` (`bytes` of output); false drops the subscriber.
    fn offer(&self, ev: &HubEvent, bytes: usize) -> bool {
        // client too far behind — detach, it re-reads from the tail
        if self.pending.fetch_add(bytes, Ordering::Relaxed) + bytes > LAG_LIMIT {
            return false;
        }
        self.tx.send(ev.clone()).is_ok()
    }
}

/// Receiving end of a subscription; keeps the pending byte count of its subscriber.
pub struct HubRx {
    rx: Receiver<HubEvent>,
    pending: Arc<AtomicUsize>,
}

impl HubRx {
    fn took(&self, ev: HubEvent) -> HubEvent {
        if let HubEvent::Output(d) = &ev {
            self.pending.fetch_sub(d.len(), Ordering::Relaxed);
        }
        ev
    }

    pub fn recv(&self) -> Result<HubEvent, RecvError> {
        self.rx.recv().map(|ev| self.took(ev))
    }

    pub fn try_recv(&self) -> Result<HubEvent, TryRecvError> {
        self.rx.try_recv().map(|ev| self.took(ev))
    }
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> (u64, HubRx) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let pending = Arc::new(AtomicUsize::new(0));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let sub = Sub {
            tx,
            pending: Arc::clone(&pending),
        };
        self.subs.lock().unwrap().insert(id, sub);
        (id, HubRx { rx, pending })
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
            HubEvent::Status(..) => 0,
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

/// Аудит-событие (для тестов).
#[allow(dead_code)]
pub fn gap_marker() -> String {
    format!("{{\"type\":\"gap\"}} — {}", now_rfc3339())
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
}
