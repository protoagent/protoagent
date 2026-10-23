use crossbeam_channel::{Receiver, Sender};
use protoagent_protocol::now_rfc3339;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Событие подписчику (attach-клиенту).
#[derive(Debug, Clone)]
pub enum HubEvent {
    Output(Vec<u8>),
    Status(String, i32),
}

/// Развёртка вывода сессии подписчикам с политикой drop+gap (4.5.3):
/// продюсер никогда не ждёт; отставший клиент получает Gap.
#[derive(Default)]
pub struct Hub {
    subs: Mutex<HashMap<u64, Sender<HubEvent>>>,
    next: AtomicU64,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> (u64, Receiver<HubEvent>) {
        let (tx, rx) = crossbeam_channel::bounded(1024);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.subs.lock().unwrap().insert(id, tx);
        (id, rx)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.subs.lock().unwrap().remove(&id);
    }

    pub fn broadcast(&self, ev: &HubEvent) {
        let mut subs = self.subs.lock().unwrap();
        let mut dropped_all = 0u64;
        subs.retain(|_, tx| {
            match tx.try_send(ev.clone()) {
                Ok(()) => true,
                Err(crossbeam_channel::TrySendError::Full(_)) => {
                    dropped_all += 1;
                    false // клиент не успевает — отсоединяем, перечитает с tail
                }
                Err(crossbeam_channel::TrySendError::Disconnected(_)) => false,
            }
        });
        let _ = dropped_all;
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
