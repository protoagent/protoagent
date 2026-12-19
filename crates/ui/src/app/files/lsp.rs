//! Optional local-node LSP manager backed by `iced_code_editor::LspProcessClient`.
//! Spawns at most one language server process per `(workspace_root, server_key)`, shares it across
//! open editor tabs via `SharedLspClient`, and drains non-blocking `LspEvent` notifications.

use iced_code_editor::{
    lsp_language_for_path, LspClient, LspDocument, LspEvent, LspFormattingOptions, LspPosition,
    LspProcessClient, LspTextChange, LSP_EVENT_QUEUE_CAPACITY,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

/// Maximum queued `LspEvent` items buffered for the UI thread across all servers.
const MAX_QUEUED_EVENTS: usize = LSP_EVENT_QUEUE_CAPACITY * 4;

static NEXT_HUB_ID: AtomicU64 = AtomicU64::new(1);

/// Stable subscription identity for async push-based `LspEvent` delivery.
#[derive(Clone)]
pub struct LspSubHandle {
    id: u64,
    pub(crate) events: Arc<Mutex<VecDeque<LspEvent>>>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    pub(crate) wake_pending: Arc<AtomicBool>,
}

impl PartialEq for LspSubHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for LspSubHandle {}

impl Hash for LspSubHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Thin `LspClient` wrapper allowing multiple open `CodeEditor` tabs to share one LSP server.
pub struct SharedLspClient(Arc<Mutex<LspProcessClient>>);

impl LspClient for SharedLspClient {
    fn did_open(&mut self, document: &LspDocument, text: &str) {
        self.0.lock().unwrap().did_open(document, text);
    }

    fn did_change(&mut self, document: &LspDocument, changes: &[LspTextChange]) {
        self.0.lock().unwrap().did_change(document, changes);
    }

    fn did_save(&mut self, document: &LspDocument, text: &str) {
        self.0.lock().unwrap().did_save(document, text);
    }

    fn did_close(&mut self, document: &LspDocument) {
        self.0.lock().unwrap().did_close(document);
    }

    fn request_hover(&mut self, document: &LspDocument, position: LspPosition) {
        self.0.lock().unwrap().request_hover(document, position);
    }

    fn request_completion(&mut self, document: &LspDocument, position: LspPosition) {
        self.0
            .lock()
            .unwrap()
            .request_completion(document, position);
    }

    fn request_definition(&mut self, document: &LspDocument, position: LspPosition) {
        self.0
            .lock()
            .unwrap()
            .request_definition(document, position);
    }

    fn request_formatting(&mut self, document: &LspDocument, options: LspFormattingOptions) {
        self.0.lock().unwrap().request_formatting(document, options);
    }
}

#[cfg(test)]
struct DummyServerGuard(Arc<AtomicBool>);

#[cfg(test)]
impl Drop for DummyServerGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

enum ServerHandle {
    Process(Arc<Mutex<LspProcessClient>>),
    #[cfg(test)]
    Dummy(#[allow(dead_code)] DummyServerGuard),
}

/// Manages local LSP processes on demand, keyed by `(workspace_root, server_key)`.
pub struct LspHub {
    hub_id: u64,
    servers: HashMap<(String, String), ServerHandle>,
    unavailable: HashSet<(String, String)>,
    /// Active progress labels keyed by `(server_key, token)`.
    progress: HashMap<(String, String), String>,
    /// Bounded queue fed by per-server forwarder threads for push-based UI wakeup.
    events: Arc<Mutex<VecDeque<LspEvent>>>,
    wake: Arc<tokio::sync::Notify>,
    /// Coalesces bursts into a single pending `LspWake` until `drain_events` runs.
    wake_pending: Arc<AtomicBool>,
}

impl Default for LspHub {
    fn default() -> Self {
        Self {
            hub_id: NEXT_HUB_ID.fetch_add(1, Ordering::Relaxed),
            servers: HashMap::new(),
            unavailable: HashSet::new(),
            progress: HashMap::new(),
            events: Arc::new(Mutex::new(VecDeque::new())),
            wake: Arc::new(tokio::sync::Notify::new()),
            wake_pending: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl std::fmt::Debug for LspHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspHub")
            .field("active_servers", &self.servers.len())
            .field("unavailable", &self.unavailable.len())
            .finish()
    }
}

/// Spawns a lightweight forwarder thread that moves `LspEvent` items from a server's
/// `mpsc::Receiver` into the hub's bounded queue and wakes the UI subscription immediately.
/// Exits automatically when the server process stops and drops its `SyncSender`.
fn spawn_forwarder(
    server_key: &str,
    rx: mpsc::Receiver<LspEvent>,
    events: Arc<Mutex<VecDeque<LspEvent>>>,
    wake: Arc<tokio::sync::Notify>,
    wake_pending: Arc<AtomicBool>,
) {
    let name = format!("lsp-fwd-{server_key}");
    let _ = std::thread::Builder::new().name(name).spawn(move || {
        while let Ok(ev) = rx.recv() {
            let should_wake = {
                let mut q = events.lock().unwrap();
                if q.len() >= MAX_QUEUED_EVENTS {
                    q.pop_front();
                }
                q.push_back(ev);
                !wake_pending.swap(true, Ordering::AcqRel)
            };
            if should_wake {
                wake.notify_one();
            }
        }
    });
}

impl LspHub {
    /// Returns whether at least one language server is currently running.
    pub fn has_active_servers(&self) -> bool {
        !self.servers.is_empty()
    }

    #[cfg(test)]
    pub fn active_server_count(&self) -> usize {
        self.servers.len()
    }

    /// Returns a cloneable handle used by the app's async `lsp_watch` subscription.
    pub fn subscription_handle(&self) -> LspSubHandle {
        LspSubHandle {
            id: self.hub_id,
            events: Arc::clone(&self.events),
            wake: Arc::clone(&self.wake),
            wake_pending: Arc::clone(&self.wake_pending),
        }
    }

    /// Returns a shared client, document metadata, and server key for local `path` under `root`.
    /// Returns `None` if the extension has no configured language server or the binary is absent.
    pub fn ensure_for_file(
        &mut self,
        root: &str,
        path: &str,
    ) -> Option<(Box<dyn LspClient>, LspDocument, &'static str)> {
        let lang = lsp_language_for_path(Path::new(path))?;
        let key = (root.to_string(), lang.server_key.to_string());
        if self.unavailable.contains(&key) {
            return None;
        }
        if !self.servers.contains_key(&key) {
            let (tx, rx) = mpsc::sync_channel::<LspEvent>(LSP_EVENT_QUEUE_CAPACITY);
            let root_uri = path_to_file_uri(root);
            match LspProcessClient::new_with_server(&root_uri, tx, lang.server_key) {
                Ok(client) => {
                    spawn_forwarder(
                        lang.server_key,
                        rx,
                        Arc::clone(&self.events),
                        Arc::clone(&self.wake),
                        Arc::clone(&self.wake_pending),
                    );
                    self.servers.insert(
                        key.clone(),
                        ServerHandle::Process(Arc::new(Mutex::new(client))),
                    );
                }
                Err(_) => {
                    self.unavailable.insert(key);
                    return None;
                }
            }
        }
        let client_arc = match self.servers.get(&key)? {
            ServerHandle::Process(client) => Arc::clone(client),
            #[cfg(test)]
            ServerHandle::Dummy(_) => return None,
        };
        let client: Box<dyn LspClient> = Box::new(SharedLspClient(client_arc));
        let doc = LspDocument::new(path_to_file_uri(path), lang.language_id);
        Some((client, doc, lang.server_key))
    }

    /// Inserts a dummy server entry wired to the real forwarder thread and wakeup primitive.
    #[cfg(test)]
    pub(crate) fn insert_dummy_server(
        &mut self,
        root: &str,
        server_key: &str,
    ) -> (Arc<AtomicBool>, mpsc::SyncSender<LspEvent>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel::<LspEvent>(LSP_EVENT_QUEUE_CAPACITY);
        spawn_forwarder(
            server_key,
            rx,
            Arc::clone(&self.events),
            Arc::clone(&self.wake),
            Arc::clone(&self.wake_pending),
        );
        self.servers.insert(
            (root.to_string(), server_key.to_string()),
            ServerHandle::Dummy(DummyServerGuard(Arc::clone(&dropped))),
        );
        (dropped, tx)
    }

    /// Drains all currently queued `LspEvent` messages across running servers without blocking.
    pub fn drain_events(&mut self) -> Vec<LspEvent> {
        let mut q = self.events.lock().unwrap();
        let out = q.drain(..).collect();
        // Reset under the queue lock so events pushed right after this always notify.
        self.wake_pending.store(false, Ordering::Release);
        out
    }

    /// Drops any running server not present in `active` and clears its progress tokens.
    pub fn retain_active(&mut self, active: &HashSet<(&str, &str)>) {
        self.servers
            .retain(|(root, srv), _| active.contains(&(root.as_str(), srv.as_str())));
        let live_keys: HashSet<&str> = self.servers.keys().map(|(_, srv)| srv.as_str()).collect();
        self.progress
            .retain(|(sk, _), _| live_keys.contains(sk.as_str()));
    }

    /// Records or clears an active LSP progress token for `server_key`.
    pub fn update_progress(
        &mut self,
        server_key: String,
        token: String,
        title: String,
        message: Option<String>,
        percentage: Option<u32>,
        done: bool,
    ) {
        let key = (server_key, token);
        if done {
            self.progress.remove(&key);
            return;
        }
        let label = match (percentage, message.as_deref().filter(|s| !s.is_empty())) {
            (Some(pct), _) => format!("{pct}%"),
            (None, Some(msg)) => msg.to_string(),
            (None, None) => title,
        };
        if label.is_empty() {
            self.progress.remove(&key);
        } else {
            self.progress.insert(key, label);
        }
    }

    /// Returns a concise active progress label for `server_key`, if any.
    pub fn progress_for(&self, server_key: &str) -> Option<&str> {
        self.progress
            .iter()
            .find(|((sk, _), _)| sk == server_key)
            .map(|(_, v)| v.as_str())
    }

    /// Stops and clears all active servers, queued events, progress tokens, and failure cache.
    pub fn shutdown_all(&mut self) {
        self.servers.clear();
        self.unavailable.clear();
        self.progress.clear();
        let mut q = self.events.lock().unwrap();
        q.clear();
        self.wake_pending.store(false, Ordering::Release);
    }
}

/// Converts an absolute Unix filesystem path into a percent-encoded `file://` URI.
pub fn path_to_file_uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 16);
    out.push_str("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Converts a `file://` URI back into a local filesystem path (decoding `%XX` sequences).
pub fn file_uri_to_path(uri: &str) -> Option<String> {
    let raw = uri.strip_prefix("file://")?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uri_roundtrips_spaces_and_cyrillic() {
        let p = "/home/mike/my project/код/main.rs";
        let uri = path_to_file_uri(p);
        assert!(uri.starts_with("file:///home/mike/my%20project/"));
        assert_eq!(file_uri_to_path(&uri).as_deref(), Some(p));
        assert_eq!(file_uri_to_path("https://example.com"), None);
    }

    #[test]
    fn retain_active_prunes_stale_progress_tokens() {
        let mut hub = LspHub::default();
        let (dropped_a, _tx_a) = hub.insert_dummy_server("/ws-a", "rust-analyzer");
        let (dropped_b, _tx_b) = hub.insert_dummy_server("/ws-b", "typescript");
        hub.update_progress(
            "rust-analyzer".into(),
            "t1".into(),
            "indexing".into(),
            None,
            Some(50),
            false,
        );
        hub.update_progress(
            "typescript".into(),
            "t2".into(),
            "loading".into(),
            None,
            None,
            false,
        );
        assert_eq!(hub.progress_for("rust-analyzer"), Some("50%"));
        assert_eq!(hub.progress_for("typescript"), Some("loading"));

        let mut active = HashSet::new();
        active.insert(("/ws-b", "typescript"));
        hub.retain_active(&active);

        assert!(dropped_a.load(Ordering::Acquire));
        assert!(!dropped_b.load(Ordering::Acquire));
        assert_eq!(hub.progress_for("rust-analyzer"), None);
        assert_eq!(hub.progress_for("typescript"), Some("loading"));
    }
}
