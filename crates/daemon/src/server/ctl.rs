//! Per-session control sockets (`<home>/ctl/<session>.sock`, `O1`/`O2` in
//! `docs/components/orchestration.md`). Listeners are registered dynamically on the daemon's
//! single `mio` event loop via an in-memory command queue — zero per-session threads.

use std::collections::{HashMap, VecDeque};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Client identity determined by the socket a request arrived on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRole {
    /// Main daemon socket (UI, terminal CLI, tunnel).
    Human,
    /// Per-session `ctl.sock` bound to one pipeline step session.
    Step { session: String },
}

/// Request denied for the caller's socket role; mapped to `ERR_DENIED`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PermissionDenied(pub String);

/// Command sent to the `mio` event loop to register or remove a per-session listener.
pub(super) enum CtlCmd {
    Register {
        session: String,
        path: PathBuf,
        listener: UnixListener,
    },
    Unregister {
        session: String,
    },
}

struct Inner {
    paths: HashMap<String, PathBuf>,
    pending: VecDeque<CtlCmd>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Registry of active per-session `ctl.sock` listeners owned by `Manager`.
#[derive(Clone)]
pub struct CtlHub {
    inner: Arc<Mutex<Inner>>,
}

impl Default for CtlHub {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                paths: HashMap::new(),
                pending: VecDeque::new(),
                wake: None,
            })),
        }
    }
}

impl CtlHub {
    /// Attaches the event loop's waker so subsequent opens/closes wake `poll()`.
    pub(super) fn attach(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let should_wake = {
            let mut inner = self.inner.lock().unwrap();
            inner.wake = Some(wake);
            !inner.pending.is_empty()
        };
        if should_wake {
            if let Some(w) = self.inner.lock().unwrap().wake.clone() {
                w();
            }
        }
    }

    /// Detaches the waker when the event loop stops.
    pub(super) fn detach(&self) {
        self.inner.lock().unwrap().wake = None;
    }

    /// Drains pending register/unregister commands for the event loop.
    pub(super) fn drain(&self) -> Vec<CtlCmd> {
        self.inner.lock().unwrap().pending.drain(..).collect()
    }

    /// Opens (or replaces) `<home>/ctl/<session>.sock` with `0700` dir / `0600` socket permissions.
    pub fn open(&self, home: &Path, session: &str) -> anyhow::Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            !session.is_empty()
                && !session.contains(['/', '\\'])
                && session != "."
                && session != "..",
            "invalid session name for ctl socket: \"{session}\""
        );
        let dir = home.join("ctl");
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        let path = dir.join(format!("{session}.sock"));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;

        let wake = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(old) = inner.paths.insert(session.to_string(), path.clone()) {
                if old != path {
                    let _ = std::fs::remove_file(old);
                }
            }
            inner.pending.push_back(CtlCmd::Register {
                session: session.to_string(),
                path: path.clone(),
                listener,
            });
            inner.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
        Ok(path)
    }

    /// Closes and unlinks the per-session control socket if present.
    pub fn close(&self, session: &str) {
        let wake = {
            let mut inner = self.inner.lock().unwrap();
            let Some(path) = inner.paths.remove(session) else {
                return;
            };
            let _ = std::fs::remove_file(&path);
            inner.pending.push_back(CtlCmd::Unregister {
                session: session.to_string(),
            });
            inner.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    /// Closes and unlinks all active per-session control sockets (daemon shutdown).
    pub fn close_all(&self) {
        let wake = {
            let mut inner = self.inner.lock().unwrap();
            let entries: Vec<(String, PathBuf)> = inner.paths.drain().collect();
            if entries.is_empty() {
                return;
            }
            for (session, path) in entries {
                let _ = std::fs::remove_file(&path);
                inner.pending.push_back(CtlCmd::Unregister { session });
            }
            inner.wake.clone()
        };
        if let Some(w) = wake {
            w();
        }
    }

    /// Returns whether `session` currently has an active `ctl.sock`.
    pub fn has(&self, session: &str) -> bool {
        self.inner.lock().unwrap().paths.contains_key(session)
    }

    /// Returns the path of `session`'s active `ctl.sock`, if any.
    pub fn path(&self, session: &str) -> Option<PathBuf> {
        self.inner.lock().unwrap().paths.get(session).cloned()
    }
}
