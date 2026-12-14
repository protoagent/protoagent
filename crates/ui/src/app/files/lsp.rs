//! Optional local-node LSP manager backed by `iced_code_editor::LspProcessClient`.
//! Spawns at most one language server process per `(workspace_root, server_key)`, shares it across
//! open editor tabs via `SharedLspClient`, and drains non-blocking `LspEvent` notifications.

use iced_code_editor::{
    lsp_language_for_path, LspClient, LspDocument, LspEvent, LspFormattingOptions, LspPosition,
    LspProcessClient, LspTextChange, LSP_EVENT_QUEUE_CAPACITY,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};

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

struct RunningServer {
    client: Arc<Mutex<LspProcessClient>>,
    rx: mpsc::Receiver<LspEvent>,
}

/// Manages local LSP processes on demand, keyed by `(workspace_root, server_key)`.
#[derive(Default)]
pub struct LspHub {
    servers: HashMap<(String, String), RunningServer>,
    unavailable: HashSet<(String, String)>,
    /// Active progress labels keyed by `(server_key, token)`.
    progress: HashMap<(String, String), String>,
}

impl std::fmt::Debug for LspHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspHub")
            .field("active_servers", &self.servers.len())
            .field("unavailable", &self.unavailable.len())
            .finish()
    }
}

impl LspHub {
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
                    self.servers.insert(
                        key.clone(),
                        RunningServer {
                            client: Arc::new(Mutex::new(client)),
                            rx,
                        },
                    );
                }
                Err(_) => {
                    self.unavailable.insert(key);
                    return None;
                }
            }
        }
        let srv = self.servers.get(&key)?;
        let client: Box<dyn LspClient> = Box::new(SharedLspClient(Arc::clone(&srv.client)));
        let doc = LspDocument::new(path_to_file_uri(path), lang.language_id);
        Some((client, doc, lang.server_key))
    }

    /// Drains all currently queued `LspEvent` messages across running servers without blocking.
    pub fn drain_events(&mut self) -> Vec<LspEvent> {
        let mut out = Vec::new();
        for srv in self.servers.values() {
            while let Ok(ev) = srv.rx.try_recv() {
                out.push(ev);
            }
        }
        out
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

    /// Stops and clears all active servers and cached availability failures.
    pub fn shutdown_all(&mut self) {
        self.servers.clear();
        self.unavailable.clear();
        self.progress.clear();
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
}
