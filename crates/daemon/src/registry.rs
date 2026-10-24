use crate::hub::Hub;
use crate::log::RotatingLog;
use crate::pty::PtyChild;
use protoagent_protocol::{Health, SessionInfo};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub type Env = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Stopped,
    Failed,
    Restarting,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Failed => "failed",
            Status::Restarting => "restarting",
        }
    }

    pub fn parse(s: &str) -> Status {
        match s {
            "running" => Status::Running,
            "failed" => Status::Failed,
            "restarting" => Status::Restarting,
            _ => Status::Stopped,
        }
    }
}

/// Сессия демона. name = assignment id.
pub struct Session {
    pub name: String,
    pub profile_name: String,
    pub cmd: String,
    pub workdir: PathBuf,
    pub env: Env,
    pub info: Mutex<SessionInfo>,
    pub hub: Hub,
    pub log: Mutex<RotatingLog>,
    pub child: Mutex<Option<Arc<PtyChild>>>,
    pub finalizing: AtomicBool,
    pub user_stopped: AtomicBool,
    pub out_bytes: AtomicU64,
    pub peak_mem_kb: AtomicU64,
    pub extracted_path: PathBuf,
    pub stats_path: PathBuf,
}

impl Session {
    pub fn status(&self) -> Status {
        Status::parse(&self.info.lock().unwrap().status)
    }

    pub fn set_status(&self, s: Status, exit_code: i32) {
        {
            let mut info = self.info.lock().unwrap();
            info.status = s.as_str().to_string();
            info.exit_code = exit_code;
            if s == Status::Running {
                info.started_at = protoagent_protocol::now_rfc3339();
                info.finished_at = String::new();
                info.pid = self
                    .child
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|c| c.pid)
                    .unwrap_or(0);
            } else {
                info.finished_at = protoagent_protocol::now_rfc3339();
                info.pid = 0;
            }
        }
        let code = if s == Status::Running { 0 } else { exit_code };
        self.hub.send_status(s.as_str(), code);
    }

    pub fn snapshot(&self) -> SessionInfo {
        self.info.lock().unwrap().clone()
    }

    /// Финализация (идемпотентна).
    pub fn finalize(&self, exit_code: i32) {
        if self.finalizing.swap(true, Ordering::SeqCst) {
            return;
        }
        let user_stopped = self.user_stopped.load(Ordering::SeqCst);
        let status = if user_stopped || exit_code == 0 {
            Status::Stopped
        } else {
            Status::Failed
        };
        self.set_status(status, exit_code);
        self.child.lock().unwrap().take();
    }
}

/// Клонируемый реестр: Arc-внутри.
#[derive(Clone)]
pub struct Registry {
    pub sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// pid → exit code. Пишет reaper-поток, читает ридер сессии при EOF.
    pub exits: Arc<Mutex<HashMap<i32, i32>>>,
    pub logs_dir: PathBuf,
}

impl Registry {
    pub fn new(logs_dir: PathBuf) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            exits: Arc::new(Mutex::new(HashMap::new())),
            logs_dir,
        }
    }

    pub fn health(&self, daemon_pid: i32) -> Health {
        let (sessions, zombies) = {
            let sessions = self.sessions.lock().unwrap();
            let mut zombies = 0usize;
            for s in sessions.values() {
                if let Some(c) = s.child.lock().unwrap().as_ref() {
                    if let Ok(data) = std::fs::read_to_string(format!("/proc/{}/stat", c.pid)) {
                        if let Some(rest) = data.rsplit_once(')') {
                            let f: Vec<&str> = rest.1.split_whitespace().collect();
                            if !f.is_empty() && f[0] == "Z" {
                                zombies += 1;
                            }
                        }
                    }
                }
            }
            (sessions.len(), zombies)
        };
        let daemon_rss_kb = std::fs::read_to_string(format!("/proc/{daemon_pid}/statm"))
            .ok()
            .and_then(|d| {
                d.split_whitespace()
                    .next()
                    .and_then(|p| p.parse::<u64>().ok())
            })
            .map(|pages| pages * 4096 / 1024)
            .unwrap_or(0);
        Health {
            pid: daemon_pid,
            budget_mode: "cgroup".into(),
            sessions,
            zombies,
            daemon_rss_kb,
        }
    }

    pub fn get(&self, name: &str) -> anyhow::Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("session \"{name}\" not found"))
    }
}
