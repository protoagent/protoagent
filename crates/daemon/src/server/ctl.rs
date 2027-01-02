//! Per-session control sockets (`<home>/ctl/<session>.sock`, `O1`/`O2` in
//! `docs/components/orchestration.md`). Listeners are registered dynamically on the daemon's
//! `tokio` Unix socket server via a bounded `tokio::sync::mpsc` channel with FIFO overflow.

use std::collections::{HashMap, VecDeque};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const CTL_CHANNEL_CAP: usize = 1024;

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

/// Command sent to the `tokio` server's ctl coordinator to manage per-session listeners.
pub(super) enum CtlCmd {
    Register {
        session: String,
        listener: UnixListener,
    },
    Unregister {
        session: String,
    },
    CloseAll,
}

struct Inner {
    paths: HashMap<String, PathBuf>,
    pending: VecDeque<CtlCmd>,
    tx: Option<mpsc::Sender<CtlCmd>>,
}

impl Inner {
    /// Enqueues `cmd` in strict FIFO order without silent drops: sends directly over `mpsc` only
    /// when `pending` is empty, otherwise appends to `pending` so earlier commands drain first.
    fn enqueue(&mut self, cmd: CtlCmd) {
        if self.pending.is_empty() {
            if let Some(tx) = &self.tx {
                match tx.try_send(cmd) {
                    Ok(()) => return,
                    Err(mpsc::error::TrySendError::Full(cmd)) => {
                        self.pending.push_back(cmd);
                        return;
                    }
                    Err(mpsc::error::TrySendError::Closed(cmd)) => {
                        self.tx = None;
                        self.pending.push_back(cmd);
                        return;
                    }
                }
            }
        }
        self.pending.push_back(cmd);
    }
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
                tx: None,
            })),
        }
    }
}

impl CtlHub {
    /// Attaches the server's ctl coordinator, returning queued pre-attach commands and a fresh
    /// bounded `mpsc::Receiver` for subsequent commands.
    pub(super) fn attach(&self) -> (Vec<CtlCmd>, mpsc::Receiver<CtlCmd>) {
        let (tx, rx) = mpsc::channel(CTL_CHANNEL_CAP);
        let initial = {
            let mut inner = self.inner.lock().unwrap();
            inner.tx = Some(tx);
            inner.pending.drain(..).collect()
        };
        (initial, rx)
    }

    /// Detaches the ctl coordinator when the server stops.
    pub(super) fn detach(&self) {
        self.inner.lock().unwrap().tx = None;
    }

    /// Drains all currently queued `rx` commands followed by any overflow commands in `pending`
    /// atomically under `CtlHub::inner`, eliminating the TOCTOU window where a concurrent burst
    /// could split earlier commands into `rx` and later commands into `pending`.
    pub(super) fn drain_ready(&self, rx: &mut mpsc::Receiver<CtlCmd>) -> Vec<CtlCmd> {
        let mut inner = self.inner.lock().unwrap();
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            out.push(cmd);
        }
        out.extend(inner.pending.drain(..));
        out
    }

    /// Opens (or replaces) `<home>/ctl/<session>.sock` with `0700` dir / `0600` socket permissions.
    /// Binding and enqueueing run under `CtlHub::inner` so concurrent `open`/`close`/`close_all`
    /// cannot interleave socket creation and unlinking.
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

        let mut inner = self.inner.lock().unwrap();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;
        if let Some(old) = inner.paths.insert(session.to_string(), path.clone()) {
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        inner.enqueue(CtlCmd::Register {
            session: session.to_string(),
            listener,
        });
        Ok(path)
    }

    /// Closes and unlinks the per-session control socket if present.
    pub fn close(&self, session: &str) {
        let mut inner = self.inner.lock().unwrap();
        let Some(path) = inner.paths.remove(session) else {
            return;
        };
        let _ = std::fs::remove_file(&path);
        inner.enqueue(CtlCmd::Unregister {
            session: session.to_string(),
        });
    }

    /// Closes and unlinks all active per-session control sockets (daemon shutdown).
    pub fn close_all(&self) {
        let mut inner = self.inner.lock().unwrap();
        let entries: Vec<(String, PathBuf)> = inner.paths.drain().collect();
        if entries.is_empty() {
            return;
        }
        for (_, path) in entries {
            let _ = std::fs::remove_file(&path);
        }
        inner.enqueue(CtlCmd::CloseAll);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pa-ctl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cmd_label(cmd: &CtlCmd) -> String {
        match cmd {
            CtlCmd::Register { session, .. } => format!("reg:{session}"),
            CtlCmd::Unregister { session } => format!("unreg:{session}"),
            CtlCmd::CloseAll => "close_all".into(),
        }
    }

    #[test]
    fn open_sets_strict_permissions_and_rejects_traversal() {
        let dir = temp_dir("perms");
        let hub = CtlHub::default();
        assert!(hub.open(&dir, "").is_err());
        assert!(hub.open(&dir, "../evil").is_err());
        assert!(hub.open(&dir, "a/b").is_err());

        let sock = hub.open(&dir, "step-1").unwrap();
        let dir_mode = std::fs::metadata(dir.join("ctl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
        assert!(hub.has("step-1"));
        assert_eq!(hub.path("step-1"), Some(sock.clone()));

        hub.close("step-1");
        assert!(!hub.has("step-1"));
        assert!(!sock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_attach_and_post_attach_commands_preserve_fifo_and_close_all() {
        let dir = temp_dir("fifo");
        let hub = CtlHub::default();
        hub.open(&dir, "pre").unwrap();
        hub.close("pre");

        let (initial, mut rx) = hub.attach();
        let init_labels: Vec<_> = initial.iter().map(cmd_label).collect();
        assert_eq!(init_labels, vec!["reg:pre", "unreg:pre"]);

        hub.open(&dir, "s1").unwrap();
        hub.open(&dir, "s2").unwrap();
        let p1 = hub.path("s1").unwrap();
        let p2 = hub.path("s2").unwrap();
        hub.close_all();
        assert!(!hub.has("s1"));
        assert!(!hub.has("s2"));
        assert!(!p1.exists());
        assert!(!p2.exists());

        let mut post = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            post.push(cmd_label(&cmd));
        }
        assert_eq!(post, vec!["reg:s1", "reg:s2", "close_all"]);

        hub.detach();
        hub.open(&dir, "after").unwrap();
        assert!(rx.try_recv().is_err());
        let (reattached, _rx2) = hub.attach();
        assert_eq!(
            reattached.iter().map(cmd_label).collect::<Vec<_>>(),
            vec!["reg:after"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overflow_preserves_fifo_when_mpsc_is_full() {
        let hub = CtlHub::default();
        let (tx, mut rx) = mpsc::channel(1);
        {
            let mut inner = hub.inner.lock().unwrap();
            inner.tx = Some(tx);
            inner.enqueue(CtlCmd::Unregister {
                session: "first".into(),
            });
            inner.enqueue(CtlCmd::Unregister {
                session: "second".into(),
            });
            inner.enqueue(CtlCmd::CloseAll);
        }
        let seen: Vec<_> = hub.drain_ready(&mut rx).iter().map(cmd_label).collect();
        assert_eq!(seen, vec!["unreg:first", "unreg:second", "close_all"]);
    }

    #[test]
    fn concurrent_burst_overflow_preserves_strict_fifo_order() {
        const TOTAL: usize = 500;
        let hub = CtlHub::default();
        let (tx, mut rx) = mpsc::channel(4);
        hub.inner.lock().unwrap().tx = Some(tx);

        let producer_hub = hub.clone();
        let producer = std::thread::spawn(move || {
            for i in 0..TOTAL {
                let mut inner = producer_hub.inner.lock().unwrap();
                inner.enqueue(CtlCmd::Unregister {
                    session: i.to_string(),
                });
            }
        });

        let mut seen = Vec::with_capacity(TOTAL);
        while seen.len() < TOTAL {
            if let Some(CtlCmd::Unregister { session }) = rx.blocking_recv() {
                seen.push(session.parse::<usize>().unwrap());
            }
            for cmd in hub.drain_ready(&mut rx) {
                if let CtlCmd::Unregister { session } = cmd {
                    seen.push(session.parse::<usize>().unwrap());
                }
            }
        }
        producer.join().unwrap();
        assert_eq!(seen, (0..TOTAL).collect::<Vec<_>>());
    }
}
