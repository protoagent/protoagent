//! protoagent-protocol — wire protocol v2 (framing + types).
//!
//! Frame: `[u32 LE len][u8 flags][payload]`; flags bit0 = binary payload
//! (raw PTY data), otherwise JSON. Control messages are JSON.
//!
//! # Wire protocol
//!
//! The daemon listens on a Unix socket ([`client::sock_path`]). Every message, in both
//! directions, is one frame: `[u32 little-endian len][u8 flags][payload]`, at most
//! [`MAX_FRAME`] bytes of payload. With [`FLAG_BINARY`] set the payload is raw PTY bytes,
//! otherwise it is JSON ([`write_frame`] / [`read_frame`], [`write_json`] / [`read_json`]).
//!
//! A connection starts with a handshake: the client sends [`Hello`], the daemon answers
//! [`HelloAck`] and closes the connection if [`PROTO_VERSION`] differs. After that the client
//! sends control requests — a [`Request`] serialized with its `action` tag plus a numeric
//! `id` (see [`WireRequest`]) — and the daemon answers each with a [`Response`] carrying the
//! same `id`.
//!
//! Two requests turn the connection into a dedicated stream and no further requests are read:
//! - [`Request::Attach`]: after the ok response the daemon sends the output tail and live output
//!   as binary frames plus [`AttachEvent`] JSON frames; the client sends keystrokes as binary
//!   frames and `{"type":"resize","cols":..,"rows":..}` as JSON.
//! - [`Request::Watch`]: after the ok response the daemon sends a [`SessionsUpdate`] right away
//!   and again whenever the session list changes.
//!
//! [`client::Connection`] implements the client side of all of this.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
pub mod agent;
pub mod catalog;
pub mod client;
pub mod control;
pub use agent::{AgentCaps, AgentKind, PermissionFlags, PromptArg};
pub use catalog::{AgentCatalog, CatalogModel};
pub use control::{PermissionDecision, SessionControl};

/// Protocol version exchanged in [`Hello`] / [`HelloAck`]; a mismatch ends the connection.
pub const PROTO_VERSION: u16 = 2;

/// Build version: Cargo semver, plus `+<commits since tag>.g<hash>` off a release tag
/// (set by `build.rs`).
pub const VERSION: &str = env!("PROTOAGENT_VERSION");

/// Client attachment mode for [`Request::Attach`].
///
/// Defaults to [`AttachMode::Interactive`] and is omitted on the wire when interactive so older
/// daemons accept the request unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    /// Full control: may send binary input and PTY resize frames.
    #[default]
    Interactive,
    /// Observer only: receives output and events; daemon ignores binary input and resize frames.
    ReadOnly,
    /// Follows active PTY geometry: may send input, daemon ignores resize frames.
    Follow,
}

impl AttachMode {
    /// Returns `true` when `self` is [`AttachMode::Interactive`].
    pub fn is_interactive(&self) -> bool {
        matches!(self, Self::Interactive)
    }
}

/// Frame flag: the payload is raw PTY bytes rather than JSON.
pub const FLAG_BINARY: u8 = 0b0000_0001;
/// Largest accepted payload, in bytes; bigger frames fail with [`FrameError::TooLarge`].
pub const MAX_FRAME: u32 = 4 * 1024 * 1024;

/// First frame a client sends on a new connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u16,
    pub client: String,
    /// Reserved. The daemon ignores it: the Unix socket is guarded by the 0700 home, and
    /// nothing may ever trust this field on a network transport (docs/components/fleet.md).
    #[serde(default)]
    pub auth: Option<String>,
}

/// The daemon's answer to [`Hello`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloAck {
    pub proto: u16,
    pub server: String,
    /// The requests named in [`cap`] that this daemon knows; requests without a [`cap`] name are
    /// never listed. `None`: a daemon older than the field, whose support is unknown; a client
    /// then sends the request and falls back on [`is_unknown_request`]. `Some`: a [`cap`] name
    /// missing from the list is not supported. Absence says nothing about any other request:
    /// those keep sending and falling back on [`is_unknown_request`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Vec<String>>,
}

/// Capability names a daemon reports in [`HelloAck::caps`]. Only the requests below have a name;
/// other requests with an [`is_unknown_request`] fallback have none and keep try-then-fallback.
/// Before wrapping a new request in `Connection::lacks`, add its name here and to [`cap::ALL`]:
/// a name the daemon does not report reads as "not supported".
pub mod cap {
    /// `Request::Assignments`; without it a client reads the whole `Project`.
    pub const ASSIGNMENTS: &str = "assignments";
    /// `Request::Linear`; without it the links stay plain.
    pub const LINEAR: &str = "linear";
    /// `Request::Hook`; without it the CLI parses the hook JSON itself and sends `Notify`.
    pub const HOOK: &str = "hook";
    /// `Request::ReadFile`; without it the UI copies the file over `ssh cat`.
    pub const READ_FILE: &str = "read_file";
    /// `Request::WriteFile`; without it the UI keeps files read-only on older remote daemons.
    pub const WRITE_FILE: &str = "write_file";
    /// `Request::MoveReadPacked` and `Request::MoveWritePacked`; without them a move copies with
    /// `MoveRead` / `MoveWrite`.
    pub const MOVE_PACKED: &str = "move_read_packed";
    /// `Request::GithubPrOverview`, `GithubPrFileDiff`, `GithubPrImageDiff`, and `GithubJobLog`
    /// for the built-in PR Viewer.
    pub const PR_VIEWER: &str = "pr_viewer";
    /// `Request::GithubPrAction` for interactive PR review and lifecycle mutations.
    pub const PR_ACTIONS: &str = "pr_actions";
    /// `Request::SessionPermission` and `Request::SessionControl` semantic control enums.
    pub const SEMANTIC_CONTROL: &str = "semantic_control";
    /// `Request::AgentCatalog` node-local model and custom-agent discovery.
    pub const AGENT_CATALOG: &str = "agent_catalog";
    /// File browser & editor requests (`ListFiles`, `StatFile`, `CreateDir`, `RenamePath`,
    /// `DeletePath`, `FindFiles`, `SearchFiles`, `ReplaceInFiles`).
    pub const FS_BROWSER: &str = "fs_browser";
    /// Working-tree git requests (`GitFileDiff`, `GitRepoStatus`, `GitRevertFile`).
    pub const GIT_STATUS: &str = "git_status";
    /// Pipeline requests (`Pipelines`, `RunStart`, `Runs`, `RunAction`, `RunDelete`, `Handoff`).
    pub const PIPELINES: &str = "pipelines";
    /// `Request::Activity` transcript turn and usage view.
    pub const ACTIVITY: &str = "activity";
    /// Cross-node session move requests (`MovePlan`, `MoveExport`, `MoveRead`, `MoveWrite`, `MoveImport`).
    pub const MOVES: &str = "moves";
    /// Project management requests (`Projects`, `Project`, `ProjectForget`, `ProjectCreate`, `ListDirs`).
    pub const PROJECTS: &str = "projects";
    /// `Request::Halt` global stop/resume toggle.
    pub const HALT: &str = "halt";
    /// `Request::SetColor` persistent session color tag.
    pub const SET_COLOR: &str = "set_color";
    /// `Request::Machine` host CPU/memory/disk statistics.
    pub const MACHINE: &str = "machine";
    /// `Request::Github`, `GithubPr`, `GithubMerge`, and `GithubCiLog`.
    pub const GITHUB: &str = "github";
    /// `Request::Screen` styled terminal tail snapshot.
    pub const SCREEN: &str = "screen";
    /// `Request::WatchDelta`; without it a client falls back to legacy full-list `Request::Watch`.
    pub const WATCH_DELTA: &str = "watch_delta";
    /// `Request::SetProjectSecret`; write-only `.env.proto` integration key updates.
    pub const PROJECT_SECRETS: &str = "project_secrets";
    /// `Request::NodeConfig`; node-level installed CLI clients and user (`~`) agent configs.
    pub const NODE_CONFIG: &str = "node_config";
    /// `Request::Handoff` structured `verdict` field; without it the CLI refuses to send a
    /// verdict so older daemons do not silently drop it.
    pub const HANDOFF_VERDICT: &str = "handoff_verdict";
    /// `Request::RunReplay`; without it a client says to update the daemon.
    pub const RUN_REPLAY: &str = "run_replay";

    /// Everything this build's daemon reports.
    pub const ALL: &[&str] = &[
        ASSIGNMENTS,
        LINEAR,
        HOOK,
        READ_FILE,
        WRITE_FILE,
        MOVE_PACKED,
        PR_VIEWER,
        PR_ACTIONS,
        SEMANTIC_CONTROL,
        AGENT_CATALOG,
        FS_BROWSER,
        GIT_STATUS,
        PIPELINES,
        ACTIVITY,
        MOVES,
        PROJECTS,
        HALT,
        SET_COLOR,
        MACHINE,
        GITHUB,
        SCREEN,
        WATCH_DELTA,
        PROJECT_SECRETS,
        NODE_CONFIG,
        HANDOFF_VERDICT,
        RUN_REPLAY,
    ];
}

/// Structured review verdict carried on [`Request::Handoff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffVerdict {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
}

fn default_diff_context() -> u32 {
    3
}

/// Session lifecycle state. Same strings on the wire as before ("running", …); a value from a
/// newer daemon that this build does not know reads as `Stopped` instead of failing the list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Failed,
    Restarting,
    #[default]
    #[serde(other)]
    Stopped,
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
}

/// Category of a client-specific storage location on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Artifacts,
    Conversation,
    Temp,
    #[serde(other)]
    Other,
}

/// A client-specific storage location (folder or file) and its measured size on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageEntry {
    pub kind: StorageKind,
    pub label: String,
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub is_dir: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub cmd: String,
    pub workdir: String,
    /// Where the agent runs when it differs from `workdir` (a worktree); see [`Self::cwd`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    pub status: Status,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub pid: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Resolved agent family (`Profile::family` / `detect.kind` / name); `None` on older daemons.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "agent::deserialize_agent_kind_opt"
    )]
    pub agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    /// Agent session id (claude/opencode) — used to resume after a daemon restart.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_session_id: String,
    /// Profile `memory_max` at startup ("" = unlimited, observe-only mode).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mem_limit: String,
    /// Live metrics for the session's process tree (populated in `list` responses only).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rss_kb: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub peak_kb: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pids: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub out_bytes: u64,
    /// Process tree CPU time (user+sys) for the current run, ms.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cpu_ms: u64,
    /// CPU usage over the last second, % of a single core
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cpu_pct: u64,
    /// disk I/O for the current run, bytes
    #[serde(default, skip_serializing_if = "is_zero")]
    pub disk_read: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub disk_write: u64,
    /// tmpfs (/tmp, /dev/shm) charged to the session cgroup, KB — included in `rss_kb`
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shmem_kb: u64,
    /// cgroup used to measure the session ("" — matched by process session id)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
    /// agent temporary directory and its size (bytes)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tmp_dir: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tmp_bytes: u64,
    /// Client-specific storage locations and their sizes on disk (populated by the daemon watchdog).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub storage: Vec<StorageEntry>,
    /// Size of the session's worktree (`cwd`), bytes; 0 = no worktree or not measured yet.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub worktree_bytes: u64,
    /// The agent waits for the user since this time (RFC 3339); "" = not waiting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub waiting_since: String,
    /// What the agent said when it started waiting (hook message, OSC notification).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub waiting_msg: String,
    /// The agent reports its turns (Claude hooks) and sits between them: alive, not working.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
    /// When the last turn ended (RFC 3339); "" = none in this run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub idle_since: String,
    /// Claude Code subagents of this session: transcripts total / written to in the last ~10 s
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subagents_total: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subagents_active: u64,
    /// a Claude Code `/loop` (cron or self-paced wakeup) is scheduled in this session
    #[serde(default, skip_serializing_if = "is_false")]
    pub loop_active: bool,
    /// The colour tag the user gave the session (an index into the UI's tag palette); kept by
    /// the daemon so every client of this node shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
}

impl SessionInfo {
    /// The agent's cwd, which keys its conversation store: the worktree if any, else `workdir`.
    pub fn cwd(&self) -> &str {
        if self.cwd.is_empty() {
            &self.workdir
        } else {
            &self.cwd
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub pid: i32,
    pub budget_mode: String,
    pub sessions: usize,
    pub zombies: usize,
    pub daemon_rss_kb: u64,
    /// all work is halted (`Request::Halt`); false from a daemon that predates it
    #[serde(default)]
    pub halted: bool,
}

/// Subdirectories of one folder on a node (`Request::ListDirs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirListing {
    /// Resolved path of the listed directory on the node.
    pub path: String,
    /// Parent directory, if any (`None` at filesystem root).
    #[serde(default)]
    pub parent: Option<String>,
    /// Sorted names of visible subdirectories inside `path`.
    #[serde(default)]
    pub dirs: Vec<String>,
    /// Sorted names of subdirectories inside `path` that already contain `.protoagent/project.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_dirs: Vec<String>,
}

/// The answer to [`Request::Machine`]. A value the OS does not give is 0.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    /// whole machine, 0..100, averaged since the previous `machine` call (over ~1 s on the first)
    pub cpu_pct: f32,
    pub cores: u32,
    /// bytes
    pub mem_used: u64,
    pub mem_total: u64,
    /// bytes of the filesystem holding `disk_path`
    pub disk_used: u64,
    pub disk_total: u64,
    /// the node's PROTOAGENT_HOME
    pub disk_path: String,
    pub load1: f32,
    pub uptime_s: u64,
    /// running sessions of the daemon
    pub agents: u32,
}

/// A control request. On the wire it is a JSON object tagged by `action` (snake_case variant
/// name) with an `id` added by the client; [`client::Connection::call`] does both.
///
/// ```
/// use protoagent_protocol::Request;
///
/// let v = serde_json::to_value(Request::Stop { name: "build".into() }).unwrap();
/// assert_eq!(v, serde_json::json!({"action": "stop", "name": "build"}));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    List,
    Health,
    Create {
        name: String,
        profile: String,
        workdir: String,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
    },
    Ensure {
        name: String,
        profile: String,
        workdir: String,
        session_id: Option<String>,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
        /// create the session by forking an existing conversation (profile `fork` template)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fork_from: Option<String>,
    },
    Stop {
        name: String,
    },
    /// `on`: stops every running session and refuses to start any (create, open, restart,
    /// resume, pipeline steps) until `on: false`. Outlives a daemon restart. An old daemon
    /// rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::Halt { on: true }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "halt", "on": true}));
    /// ```
    Halt {
        on: bool,
    },
    /// Sets (`Some`) or clears (`None`) the session's colour tag, [`SessionInfo::color`]. An
    /// old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::SetColor { name: "a1".into(), color: Some(3) });
    /// assert_eq!(
    ///     v.unwrap(),
    ///     serde_json::json!({"action": "set_color", "name": "a1", "color": 3})
    /// );
    /// ```
    SetColor {
        name: String,
        color: Option<u8>,
    },
    /// Returns installed CLI agent binaries and user-level (`~`) agent configs on this node.
    NodeConfig {
        #[serde(default)]
        refresh: bool,
    },
    /// Atomically sets (`Some`) or clears (`None`) a single key in `<workdir>/.env.proto` with
    /// mode `0600`. Secret values are write-only and never returned or logged.
    SetProjectSecret {
        workdir: String,
        key: String,
        #[serde(default)]
        value: Option<String>,
    },
    Artifacts {
        name: String,
    },
    /// Up to `len` bytes (at most [`READ_CHUNK`]) of the daemon machine's file `path` from
    /// `offset`: a client on another machine reads a node's file artifact in chunks.
    ReadFile {
        path: String,
        offset: u64,
        len: u32,
    },
    /// Atomically writes `data` (base64, decoded length at most [`MAX_WRITE_FILE`]) to the daemon
    /// machine's absolute `path`. When `expected_mtime_ms` is set and the existing file's
    /// modification timestamp differs, rejects with [`ERR_CONFLICT`]. Returns the updated
    /// [`FileEntry`]. An old daemon rejects it.
    WriteFile {
        path: String,
        data: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_mtime_ms: Option<i64>,
    },
    /// Directory entries of the daemon machine's absolute `path`, paginated from `offset`
    /// with at most `limit` entries (capped at [`LIST_FILES_LIMIT`]). An old daemon rejects it.
    ListFiles {
        path: String,
        #[serde(default)]
        offset: u32,
        #[serde(default)]
        limit: u32,
    },
    /// Metadata for a single file or directory at the daemon machine's absolute `path`.
    /// An old daemon rejects it.
    StatFile {
        path: String,
    },
    /// Creates a directory at the daemon machine's absolute `path`. An old daemon rejects it.
    CreateDir {
        path: String,
    },
    /// Renames or moves `from` to `to` on the daemon machine (refuses to overwrite an existing
    /// destination). An old daemon rejects it.
    RenamePath {
        from: String,
        to: String,
    },
    /// Deletes `path` on the daemon machine (`recursive` required for non-empty directories;
    /// refuses filesystem root and home). An old daemon rejects it.
    DeletePath {
        path: String,
        #[serde(default)]
        recursive: bool,
    },
    /// Recursively lists project file paths under absolute directory `root` (respecting
    /// `.gitignore` inside git repositories and skipping common build/VCS directories).
    /// Returns [`FindFilesResult`]. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::FindFiles { root: "/repo".into(), limit: 500 }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "find_files", "root": "/repo", "limit": 500}));
    /// ```
    FindFiles {
        root: String,
        #[serde(default)]
        limit: u32,
    },
    /// Searches UTF-8 text files under absolute directory `root` (or inside a single file when
    /// `root` points to a regular file) for substring `query`. Returns [`SearchFilesResult`].
    /// An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::SearchFiles {
    ///     root: "/repo".into(),
    ///     query: "needle".into(),
    ///     case_sensitive: false,
    ///     regex: false,
    ///     include_glob: String::new(),
    ///     limit: 200,
    /// }).unwrap();
    /// assert_eq!(
    ///     v,
    ///     serde_json::json!({"action": "search_files", "root": "/repo", "query": "needle", "case_sensitive": false, "limit": 200})
    /// );
    /// ```
    SearchFiles {
        root: String,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        regex: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        include_glob: String,
        #[serde(default)]
        limit: u32,
    },
    /// Atomically replaces all occurrences of `query` with `replacement` across UTF-8 files
    /// under absolute directory `root` (optionally filtered by `include_glob` or explicit `paths`).
    /// Returns [`ReplaceFilesResult`]. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::ReplaceInFiles {
    ///     root: "/repo".into(),
    ///     query: "old".into(),
    ///     replacement: "new".into(),
    ///     case_sensitive: true,
    ///     regex: false,
    ///     include_glob: "*.rs".into(),
    ///     paths: vec![],
    /// }).unwrap();
    /// assert_eq!(
    ///     v,
    ///     serde_json::json!({
    ///         "action": "replace_in_files",
    ///         "root": "/repo",
    ///         "query": "old",
    ///         "replacement": "new",
    ///         "case_sensitive": true,
    ///         "regex": false,
    ///         "include_glob": "*.rs"
    ///     })
    /// );
    /// ```
    ReplaceInFiles {
        root: String,
        query: String,
        replacement: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        regex: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        include_glob: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
    },
    /// Computes per-line git working-tree changes against `HEAD` for the absolute file `path`.
    /// Returns [`GitFileDiffResult`]. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GitFileDiff { path: "/repo/a.rs".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "git_file_diff", "path": "/repo/a.rs"}));
    /// ```
    GitFileDiff {
        path: String,
    },
    /// Returns working-tree git status entries (`M`/`A`/`U`/`D`/`R`) for the repository containing
    /// absolute directory `root`. Returns [`GitRepoStatusResult`]. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GitRepoStatus { root: "/repo".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "git_repo_status", "root": "/repo"}));
    /// ```
    GitRepoStatus {
        root: String,
    },
    /// Reverts a tracked file at absolute `path` back to `HEAD` (`git checkout HEAD -- <file>`).
    /// Returns `{}` on success. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GitRevertFile { path: "/repo/a.rs".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "git_revert_file", "path": "/repo/a.rs"}));
    /// ```
    GitRevertFile {
        path: String,
    },
    Signal {
        name: String,
        sig: i32,
    },
    Restart {
        name: String,
        #[serde(default)]
        profile: Option<String>,
    },
    Delete {
        name: String,
    },
    Input {
        name: String,
        data: Vec<u8>,
    },
    /// Semantic reply to a headless agent's pending permission question. Translated by the
    /// daemon through the session's `HeadlessProtocol` backend.
    SessionPermission {
        name: String,
        request_id: String,
        decision: PermissionDecision,
    },
    /// Semantic control command for a running headless session. Translated by the daemon
    /// through the session's `HeadlessProtocol` backend.
    SessionControl {
        name: String,
        control: SessionControl,
    },
    /// Legacy raw answer to a headless agent's `can_use_tool` question: `response` is the CLI's
    /// own object (`{"behavior":"allow","updatedInput":…}` or `{"behavior":"deny",
    /// "message":…}`), passed through. Once per question; an old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::AnswerPermission {
    ///     name: "a1".into(),
    ///     request_id: "r1".into(),
    ///     response: serde_json::json!({"behavior": "deny", "message": "no"}),
    /// };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "answer_permission", "name": "a1", "request_id": "r1",
    ///         "response": {"behavior": "deny", "message": "no"}})
    /// );
    /// ```
    AnswerPermission {
        name: String,
        request_id: String,
        response: serde_json::Value,
    },
    /// A control request to a headless agent (`request` is the CLI's own object, e.g.
    /// `{"subtype": "interrupt"}`); the reply's `data` is the `response` of the CLI's
    /// `control_response`. The daemon passes only the subtypes it knows; an old daemon
    /// rejects the request.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::Control {
    ///     name: "a1".into(),
    ///     request: serde_json::json!({"subtype": "interrupt"}),
    /// };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "control", "name": "a1", "request": {"subtype": "interrupt"}})
    /// );
    /// ```
    Control {
        name: String,
        request: serde_json::Value,
    },
    Resize {
        name: String,
        cols: u16,
        rows: u16,
    },
    /// Assignments: the daemon is their only writer; clients read them with `Project(s)`.
    /// Each returns the assignment as written.
    AssignmentNew {
        workdir: String,
        spec: NewAssignment,
        /// start the session right away (and record what the daemon reports)
        #[serde(default)]
        start: bool,
        /// start it as a fork of this agent conversation (profile `fork` template)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fork_from: Option<String>,
    },
    /// Starts (or reuses) the session; records the agent session id, opened time, running.
    AssignmentOpen {
        workdir: String,
        key: String,
    },
    AssignmentUpdate {
        workdir: String,
        key: String,
        patch: AssignmentPatch,
    },
    /// The daemon session, its logs and the assignment with all its data. A git worktree is
    /// removed only if it is clean and its branch has no commits that exist nowhere else; the
    /// branch is kept. The returned assignment's `worktree` is empty unless it was kept.
    AssignmentDelete {
        workdir: String,
        key: String,
    },
    /// The manual order of a project's sessions; `Projects`, `Project` and `Assignments` list
    /// them in it from then on, ids not in it first. An old daemon rejects it.
    AssignmentOrder {
        workdir: String,
        ids: Vec<String>,
    },
    /// General and the recent projects with their assignments, as the daemon reads them
    /// (`core::project::ProjectSummary` list). An old daemon rejects it.
    Projects,
    /// Drops a project from the recents (`Projects` no longer lists it); its folder, sessions
    /// and data stay, and opening it again brings it back. An old daemon rejects it.
    ProjectForget {
        workdir: String,
    },
    /// Creates a new project folder (`parent/name`), optionally runs `git init`, initializes
    /// `.protoagent/`, and returns the created path. An old daemon rejects it.
    ProjectCreate {
        parent: String,
        name: String,
        #[serde(default)]
        desc: String,
        #[serde(default)]
        init_git: bool,
    },
    /// Lists subdirectories of `path` on this node (empty or `~` means the daemon's home),
    /// for browsing remote folders in the UI (`DirListing`). An old daemon rejects it.
    ListDirs {
        #[serde(default)]
        path: String,
    },
    /// The assignments of one project as written (`core::store::Assignment` list), without
    /// the rest of `Project`: what a CLI command needs to find one. An old daemon rejects it.
    Assignments {
        workdir: String,
    },
    /// Load of the node's machine ([`Machine`]), for the gauges on its card.
    /// An old daemon rejects it.
    Machine,
    /// One project: info, assignments, artifacts, run stats, profiles, roles
    /// (`core::project::ProjectSnapshot`). `open` also moves it to the top of the recents.
    /// `summarize`: the client shows session summaries, so the node may spend model calls on
    /// the due ones (`core::summary`); a daemon without summaries ignores the field.
    /// An old daemon rejects it.
    Project {
        workdir: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        open: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        summarize: bool,
    },
    /// GitHub status computed by the node with its own token (`core::github::View`): PR / issue
    /// `urls` and the PRs opened from each session branch in `heads`. The node refreshes what
    /// is due (its own cache and intervals, slower when no client is `focused`) and answers
    /// from its cache; `problem` says why it has no data (`no_token` on this node).
    /// No token ever crosses the protocol. An old daemon rejects it.
    Github {
        #[serde(default)]
        urls: Vec<String>,
        #[serde(default)]
        heads: Vec<GithubHead>,
        #[serde(default)]
        focused: bool,
    },
    /// Linear issue status computed by the node (`core::linear::View`): each item's URL with the
    /// `LINEAR_API_KEY` of its project's `.env.proto`. No key ever crosses the protocol.
    /// An old daemon rejects it.
    Linear {
        #[serde(default)]
        items: Vec<LinearItem>,
    },
    /// What a PR action needs, read fresh by the node (`core::github::PrDetail`).
    GithubPr {
        url: String,
    },
    /// Merges the PR with the node's token; GitHub refuses if its head is no longer
    /// `head_oid` (the one the user confirmed). Irreversible.
    GithubMerge {
        url: String,
        head_oid: String,
    },
    /// The failed Actions job of the PR's head commit and the last `lines` lines of its log,
    /// stripped to safe terminal input (`core::github::CiLog`).
    GithubCiLog {
        url: String,
        lines: u32,
    },
    /// Full PR overview (metadata, body, reviews, threads, file list, commits, checks) for the
    /// built-in PR Viewer (`core::github::PrOverview`). An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GithubPrOverview { url: "u".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "github_pr_overview", "url": "u"}));
    /// ```
    GithubPrOverview {
        url: String,
    },
    /// Unified diff of a single file in a PR (`core::github::PrFileDiff`): local `git diff`
    /// fast-path when `workdir` has `base_oid` and `head_oid`, otherwise GitHub REST `/files`.
    /// An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GithubPrFileDiff {
    ///     url: "u".into(),
    ///     path: "a.rs".into(),
    ///     base_oid: "b".into(),
    ///     head_oid: "h".into(),
    ///     workdir: "/p".into(),
    ///     ignore_ws: false,
    ///     context: 3,
    /// }).unwrap();
    /// assert_eq!(v["action"], "github_pr_file_diff");
    /// assert_eq!(v["path"], "a.rs");
    /// ```
    GithubPrFileDiff {
        url: String,
        path: String,
        #[serde(default)]
        base_oid: String,
        #[serde(default)]
        head_oid: String,
        #[serde(default)]
        workdir: String,
        #[serde(default)]
        ignore_ws: bool,
        #[serde(default = "default_diff_context")]
        context: u32,
    },
    /// Before/after raw image bytes (base64) for an image file in a PR (`core::github::PrImageDiff`),
    /// read from local git (`git show <oid>:<path>`). An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GithubPrImageDiff {
    ///     path: "a.png".into(),
    ///     base_oid: "b".into(),
    ///     head_oid: "h".into(),
    ///     workdir: "/p".into(),
    /// }).unwrap();
    /// assert_eq!(v["action"], "github_pr_image_diff");
    /// ```
    GithubPrImageDiff {
        path: String,
        #[serde(default)]
        base_oid: String,
        #[serde(default)]
        head_oid: String,
        #[serde(default)]
        workdir: String,
    },
    /// Safe tail of a specific Actions job log (`core::github::CiLog`). An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GithubJobLog {
    ///     url: "u".into(),
    ///     job_id: 42,
    ///     lines: 200,
    /// }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "github_job_log", "url": "u", "job_id": 42, "lines": 200}));
    /// ```
    GithubJobLog {
        url: String,
        job_id: u64,
        lines: u32,
    },
    /// Executes an explicit user PR review or lifecycle action (`core::github::PrAction`) using
    /// the node's token. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::GithubPrAction {
    ///     url: "u".into(),
    ///     action: serde_json::json!({"kind": "resolve_thread", "thread_id": "T1", "resolved": true}),
    /// }).unwrap();
    /// assert_eq!(v["action"], "github_pr_action");
    /// assert_eq!(v["pr_action"]["kind"], "resolve_thread");
    /// ```
    GithubPrAction {
        url: String,
        #[serde(rename = "pr_action")]
        action: serde_json::Value,
    },
    /// Turns the connection into a stream of `SessionsUpdate` frames: the full session list
    /// right away and again whenever it changes — clients stop polling `List`.
    Watch,
    /// Turns the connection into an incremental [`WatchDeltaFrame`] stream: an initial `Snapshot`,
    /// `Delta` frames with `changed`/`removed` sessions and revision counters (`projects_gen`,
    /// `health_rev`, `machine_rev`, `github_rev`, `linear_rev`), and lightweight `Ping` keepalives
    /// every 5 s while idle. Older daemons reject it; clients fall back to [`Request::Watch`].
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::WatchDelta).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "watch_delta"}));
    /// ```
    WatchDelta,
    /// An agent hook (`protoagent notify`) reports that the session waits for the user or
    /// no longer does. An old daemon rejects it; the CLI ignores the error.
    Notify {
        name: String,
        kind: NotifyKind,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
        /// a `Wait` not from the main agent (a subagent, a teammate, a background agent): it
        /// outlives the main agent's turn. An old daemon ignores the field.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        worker: bool,
    },
    /// An agent hook (`protoagent hook`) as the agent sent it (`raw`: its JSON); the daemon
    /// reads what it means for the session's turn. An old daemon rejects it: the CLI falls
    /// back to [`Request::Notify`].
    Hook {
        name: String,
        raw: String,
    },
    /// The last `lines` rows of the session's screen as styled text ([`ScreenLine`]s), read
    /// from the daemon's grid without resizing it. An old daemon rejects it.
    Screen {
        name: String,
        lines: u16,
    },
    /// The assignment's agent transcript as turns of notable steps, with the session's cost and
    /// tokens (`core::activity::Activity`; null while it has none), for the inspector's
    /// Activity tab. An old daemon rejects it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::Activity { workdir: "/p".into(), key: "a1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "activity", "workdir": "/p", "key": "a1"}));
    /// ```
    Activity {
        workdir: String,
        key: String,
    },
    /// Pipelines of the project with their parse errors (`core::pipeline` list). An old
    /// daemon rejects it, as it does every pipeline request below.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::Pipelines { workdir: "/p".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "pipelines", "workdir": "/p"}));
    /// ```
    Pipelines {
        workdir: String,
    },
    /// Starts a run of `pipeline` on `task`; answers with the `core::pipeline::Run`.
    /// `trust` confirms the pipeline's commands (absent = false). `headless`: the client allows
    /// the steps marked `headless` to run without their TUI (an experimental setting); a daemon
    /// without them runs those steps in their terminal.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::RunStart { workdir: "/p".into(), pipeline: "fix".into(), task: "t".into(), trust: false, headless: false };
    /// let v = serde_json::to_value(&r).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "run_start", "workdir": "/p", "pipeline": "fix", "task": "t", "trust": false}));
    /// let old = serde_json::json!({"action": "run_start", "workdir": "/p", "pipeline": "fix", "task": "t"});
    /// assert_eq!(serde_json::to_value(serde_json::from_value::<Request>(old).unwrap()).unwrap(), v);
    /// let h = Request::RunStart { workdir: "/p".into(), pipeline: "fix".into(), task: "t".into(), trust: false, headless: true };
    /// assert_eq!(serde_json::to_value(&h).unwrap()["headless"], true);
    /// ```
    RunStart {
        workdir: String,
        pipeline: String,
        task: String,
        #[serde(default)]
        trust: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        headless: bool,
    },
    /// The project's runs (`Vec<core::pipeline::Run>`).
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::Runs { workdir: "/p".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "runs", "workdir": "/p"}));
    /// ```
    Runs {
        workdir: String,
    },
    /// A user's decision on run `run`. The field is `verb` because `action` is the request
    /// tag; `reason` goes with `reject` (left out when empty).
    ///
    /// ```
    /// # use protoagent_protocol::{Request, RunVerb};
    /// let r = Request::RunAction { workdir: "/p".into(), run: "r1".into(), verb: RunVerb::Reject, reason: "no tests".into() };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "run_action", "workdir": "/p", "run": "r1", "verb": "reject", "reason": "no tests"})
    /// );
    /// ```
    RunAction {
        workdir: String,
        run: String,
        verb: RunVerb,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
    /// Runs a paused or finished run again from step index `step`, keeping the steps before it.
    /// `feedback` (left out when empty) is what the step has to fix. Answered once the engine
    /// accepted or refused it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RunReplay { workdir: "/p".into(), run: "r1".into(), step: 2, feedback: String::new() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "run_replay", "workdir": "/p", "run": "r1", "step": 2}));
    /// ```
    RunReplay {
        workdir: String,
        run: String,
        step: usize,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        feedback: String,
    },
    /// Stops and deletes the run's step assignments, its worktree (by the `remove_worktree`
    /// rules) and its folder.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RunDelete { workdir: "/p".into(), run: "r1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "run_delete", "workdir": "/p", "run": "r1"}));
    /// ```
    RunDelete {
        workdir: String,
        run: String,
    },
    /// `protoagent handoff` from the step session `name`: the step is done, `blocked` with
    /// a reason, or carrying a structured `verdict`. The daemon only queues it and answers once
    /// recorded on disk.
    ///
    /// ```
    /// # use protoagent_protocol::{HandoffVerdict, Request};
    /// let v = serde_json::to_value(Request::Handoff { name: "s1".into(), blocked: None, verdict: None }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1"}));
    /// let v = serde_json::to_value(Request::Handoff { name: "s1".into(), blocked: Some("no access".into()), verdict: None }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1", "blocked": "no access"}));
    /// let v = serde_json::to_value(Request::Handoff { name: "s1".into(), blocked: None, verdict: Some(HandoffVerdict { ok: true, findings: vec![] }) }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1", "verdict": {"ok": true}}));
    /// ```
    Handoff {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<HandoffVerdict>,
    },
    /// Move, step 1 on the source node: what moving assignment `key` would carry
    /// ([`MovePlan`]). Changes nothing. An old daemon rejects it, as it does every move request.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::MovePlan { workdir: "/p".into(), key: "a1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "move_plan", "workdir": "/p", "key": "a1"}));
    /// ```
    MovePlan {
        workdir: String,
        key: String,
    },
    /// Move, step 2 on the source: stops the session, commits a dirty worktree as WIP and packs
    /// the transcripts and the branch into a package; answers a [`MovePackage`]. `to` names the
    /// target node in the WIP commit message.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::MoveExport { workdir: "/p".into(), key: "a1".into(), to: "mac".into() };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "move_export", "workdir": "/p", "key": "a1", "to": "mac"})
    /// );
    /// ```
    MoveExport {
        workdir: String,
        key: String,
        to: String,
    },
    /// Up to [`MOVE_CHUNK`] bytes of file `name` of package `token`, from `off`; answers the
    /// bytes (`Vec<u8>`), empty at the end.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::MoveRead { token: "t1".into(), name: "repo.bundle".into(), off: 0 };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "move_read", "token": "t1", "name": "repo.bundle", "off": 0})
    /// );
    /// ```
    MoveRead {
        token: String,
        name: String,
        off: u64,
    },
    /// Writes `data` at `off` into file `name` of package `token` on the target node.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::MoveWrite { token: "t1".into(), name: "repo.bundle".into(), off: 0, data: vec![1] };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "move_write", "token": "t1", "name": "repo.bundle", "off": 0, "data": [1]})
    /// );
    /// ```
    MoveWrite {
        token: String,
        name: String,
        off: u64,
        data: Vec<u8>,
    },
    /// [`Request::MoveRead`] with up to [`MOVE_CHUNK_PACKED`] bytes, deflated and base64'd
    /// ([`pack_chunk`]); empty at the end. A JSON array costs up to 4 bytes per byte.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::MoveReadPacked { token: "t1".into(), name: "repo.bundle".into(), off: 0 };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "move_read_packed", "token": "t1", "name": "repo.bundle", "off": 0})
    /// );
    /// ```
    MoveReadPacked {
        token: String,
        name: String,
        off: u64,
    },
    /// [`Request::MoveWrite`] with `data` from [`pack_chunk`].
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::MoveWritePacked { token: "t1".into(), name: "repo.bundle".into(), off: 0, data: "AQ==".into() };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "move_write_packed", "token": "t1", "name": "repo.bundle", "off": 0, "data": "AQ=="})
    /// );
    /// ```
    MoveWritePacked {
        token: String,
        name: String,
        off: u64,
        data: String,
    },
    /// Move, last step on the target: unpacks `package` (its files sent with `MoveWrite`) into
    /// project `workdir` and starts the session; answers the new assignment.
    ///
    /// ```
    /// # use protoagent_protocol::{MovePackage, Request};
    /// let r = Request::MoveImport { workdir: "/p".into(), package: MovePackage { token: "t1".into(), ..Default::default() } };
    /// let v = serde_json::to_value(r).unwrap();
    /// assert_eq!((v["action"].as_str(), v["package"]["token"].as_str()), (Some("move_import"), Some("t1")));
    /// assert_eq!(v["package"]["plan"]["agent_session_id"], "");
    /// ```
    MoveImport {
        workdir: String,
        package: MovePackage,
    },
    /// Saves (adds or updates) a project role in `<workdir>/.protoagent/roles.json`; answers
    /// with the role's id.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::RoleSave { workdir: "/p".into(), role: serde_json::json!({"id": "", "name": "dev", "agent": "claude"}) };
    /// let v = serde_json::to_value(r).unwrap();
    /// assert_eq!((v["action"].as_str(), v["role"]["name"].as_str()), (Some("role_save"), Some("dev")));
    /// ```
    RoleSave {
        workdir: String,
        role: serde_json::Value,
    },
    /// Deletes role `role_id` from `<workdir>/.protoagent/roles.json`.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RoleDelete { workdir: "/p".into(), role_id: "r1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "role_delete", "workdir": "/p", "role_id": "r1"}));
    /// ```
    RoleDelete {
        workdir: String,
        role_id: String,
    },
    /// Toggles the `star` flag on role `role_id` in `<workdir>/.protoagent/roles.json`.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RoleStar { workdir: "/p".into(), role_id: "r1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "role_star", "workdir": "/p", "role_id": "r1"}));
    /// ```
    RoleStar {
        workdir: String,
        role_id: String,
    },
    /// Stamps `last_run_at` on role `role_id` in `<workdir>/.protoagent/roles.json`.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RoleMarkRun { workdir: "/p".into(), role_id: "r1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "role_mark_run", "workdir": "/p", "role_id": "r1"}));
    /// ```
    RoleMarkRun {
        workdir: String,
        role_id: String,
    },
    /// Writes `<workdir>/.protoagent/agents.d/budget-<agent>.toml` with `high`/`max` limits.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::BudgetSet {
    ///     workdir: "/p".into(),
    ///     agent: "claude".into(),
    ///     high: "1024M".into(),
    ///     max: "1280M".into(),
    /// }).unwrap();
    /// assert_eq!(
    ///     v,
    ///     serde_json::json!({"action": "budget_set", "workdir": "/p", "agent": "claude", "high": "1024M", "max": "1280M"})
    /// );
    /// ```
    BudgetSet {
        workdir: String,
        agent: String,
        high: String,
        max: String,
    },
    /// Queries the daemon node's installed per-agent model and custom-agent catalogs.
    ///
    /// When `workdir` is set, project-local custom agent definitions are included.
    /// When `refresh` is `true`, stale/fresh caches are bypassed to re-query agent CLIs.
    AgentCatalog {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workdir: Option<String>,
        #[serde(default)]
        refresh: bool,
    },
    Attach {
        name: String,
        /// cursor of the previous connection (log offset); 0 = from the tail
        #[serde(default)]
        after_off: u64,
        /// a headless session replays as one feed snapshot line (`core::feed::SNAPSHOT`)
        /// instead of its raw log; an old daemon ignores it and sends the log
        #[serde(default)]
        feed: bool,
        /// Attachment mode; omitted on the wire when `Interactive` for backward compatibility.
        #[serde(default, skip_serializing_if = "AttachMode::is_interactive")]
        mode: AttachMode,
    },
}

/// Largest [`Request::MoveRead`] answer, in bytes: as a JSON array a byte takes up to 4, so a
/// chunk stays well under [`MAX_FRAME`].
pub const MOVE_CHUNK: usize = 512 * 1024;

/// Largest [`Request::MoveReadPacked`] chunk, in bytes before packing: deflate adds little to
/// incompressible bytes and base64 a third, still under [`MAX_FRAME`].
pub const MOVE_CHUNK_PACKED: usize = 2 * 1024 * 1024;

/// A move chunk for the wire: deflated (fast level: transcripts shrink, a git bundle is
/// already packed) and base64'd.
///
/// ```
/// let s = protoagent_protocol::pack_chunk(&[7; 1000]);
/// assert!(s.len() < 100);
/// assert_eq!(protoagent_protocol::unpack_chunk(&s).unwrap(), vec![7; 1000]);
/// ```
pub fn pack_chunk(bytes: &[u8]) -> String {
    use base64::Engine;
    use std::io::Write;
    let mut z = flate2::write::DeflateEncoder::new(
        Vec::with_capacity(bytes.len() / 2),
        flate2::Compression::fast(),
    );
    // writing into a Vec cannot fail
    z.write_all(bytes).expect("deflate into memory");
    let z = z.finish().expect("deflate into memory");
    base64::engine::general_purpose::STANDARD.encode(z)
}

/// The bytes of a [`pack_chunk`] string; more than [`MOVE_CHUNK_PACKED`] of them is an error
/// (the string comes from another node).
pub fn unpack_chunk(s: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    use std::io::Read;
    let z = base64::engine::general_purpose::STANDARD.decode(s)?;
    let mut out = Vec::with_capacity(z.len().saturating_mul(2).min(MOVE_CHUNK_PACKED));
    flate2::read::DeflateDecoder::new(&z[..])
        .take(MOVE_CHUNK_PACKED as u64 + 1)
        .read_to_end(&mut out)?;
    anyhow::ensure!(out.len() <= MOVE_CHUNK_PACKED, "move chunk too large");
    Ok(out)
}

/// The answer to [`Request::MovePlan`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MovePlan {
    /// the conversation that moves
    pub agent_session_id: String,
    /// `origin` URL of the session's checkout; "" = none
    #[serde(default)]
    pub remote: String,
    /// branch of the session's worktree, carried along; "" = the session runs in the project
    /// checkout and its code stays on the source
    #[serde(default)]
    pub branch: String,
    /// uncommitted changes: committed as WIP when `branch` is set, otherwise they stay
    #[serde(default)]
    pub dirty: bool,
    /// size of the transcripts, bytes (the branch bundle is not known before it is packed)
    #[serde(default)]
    pub bytes: u64,
}

/// The answer to [`Request::MoveExport`]: what the target needs besides the files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MovePackage {
    pub token: String,
    /// the source's `core::store::Assignment`, as written
    pub assignment: serde_json::Value,
    pub plan: MovePlan,
    /// commit of `plan.branch` after the WIP commit; "" without a branch
    #[serde(default)]
    pub head: String,
    pub files: Vec<MoveFile>,
}

/// A file of a [`MovePackage`]; `name` is relative, `/`-separated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MoveFile {
    pub name: String,
    pub size: u64,
}

/// One row of a [`Request::Screen`] answer: adjacent cells with the same style are one segment.
pub type ScreenLine = Vec<Segment>;

/// Text of one style. On the wire `{"text":"Yes","fg":2,"bold":true}`; default fields are
/// left out, so plain text is `{"text":"…"}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub text: String,
    /// `None` = the terminal's default foreground.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<TermColor>,
    /// `None` = the terminal's default background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<TermColor>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    /// SGR 7: draw with `fg` and `bg` swapped (defaults included).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inverse: bool,
}

/// A cell colour. On the wire a number is an xterm palette index — 0–7 the ANSI colours,
/// 8–15 their bright variants (the UI maps both to its terminal palette), 16–255 the 6×6×6
/// cube and grey ramp — and `[r, g, b]` is a true colour. Dim named colours arrive as their
/// base index.
///
/// ```
/// use protoagent_protocol::{Segment, TermColor};
///
/// let s = Segment { text: "ok".into(), fg: Some(TermColor::Index(2)), bg: Some(TermColor::Rgb([1, 2, 3])), ..Default::default() };
/// assert_eq!(serde_json::to_string(&s).unwrap(), r#"{"text":"ok","fg":2,"bg":[1,2,3]}"#);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TermColor {
    Index(u8),
    Rgb([u8; 3]),
}

/// A user's decision in [`Request::RunAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunVerb {
    Approve,
    Reject,
    Retry,
    Skip,
    Pause,
    Resume,
    Abort,
}

/// What a [`Request::Notify`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyKind {
    /// the agent asks for something (Claude `Notification` hook)
    Wait,
    /// the agent finished its turn (Claude `Stop` hook): idle; waiting only if it ends on a question
    Stop,
    /// the user answered (Claude `UserPromptSubmit` hook)
    Clear,
}

/// The daemon's answer to a [`Request`] with the same `id`: `ok` plus either `data` or
/// `error` / `code`.
///
/// ```
/// use protoagent_protocol::Response;
///
/// let r: Response = serde_json::from_str(r#"{"id":7,"ok":false,"error":"no such session","code":"not_found"}"#).unwrap();
/// assert_eq!((r.id, r.ok, r.code.as_deref()), (7, false, Some(protoagent_protocol::ERR_NOT_FOUND)));
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Response {
    #[serde(default)]
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Machine-readable kind of `error` (`ERR_NOT_FOUND`); clients must not parse the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// What a client decides about a new assignment; id, times and status are the daemon's.
/// Sent in [`Request::AssignmentNew`].
///
/// ```
/// use protoagent_protocol::NewAssignment;
///
/// let spec = NewAssignment {
///     name: "fix tests".into(),
///     agent: "claude".into(),
///     unique_name: true,
///     ..Default::default()
/// };
/// # let _ = spec;
///
/// // `headless` is on the wire only when set
/// let v = serde_json::to_value(&spec).unwrap();
/// assert!(v.get("headless").is_none());
/// let on = NewAssignment { headless: true, ..spec };
/// assert_eq!(serde_json::to_value(&on).unwrap()["headless"], true);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NewAssignment {
    pub name: String,
    /// name taken: add " (2)", " (3)"… instead of failing
    #[serde(default)]
    pub unique_name: bool,
    pub agent: String,
    #[serde(default)]
    pub agent_session_id: String,
    #[serde(default)]
    pub adhoc: bool,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    /// run the agent in a new git worktree on branch `pa/<slug>` from the current HEAD;
    /// the workdir must be inside a git repository
    #[serde(default)]
    pub worktree: bool,
    /// memory limit of this session ("4G", "512M"); replaces the profile's; empty keeps it
    #[serde(default)]
    pub mem_max: String,
    /// id of the role this session is started from
    #[serde(default)]
    pub role: String,
    /// experimental: run the Claude agent without its TUI, over stream-json pipes; its output
    /// is the raw NDJSON (the feed view is not there yet)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headless: bool,
    /// with `fork_from`: the uuid of the last message the fork keeps (Claude's
    /// `--resume-session-at`, the message included); "" forks the whole conversation
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fork_at: String,
}

/// Fields of an assignment a client may change; `None` keeps the current value.
/// Sent in [`Request::AssignmentUpdate`].
///
/// ```
/// use protoagent_protocol::AssignmentPatch;
///
/// let patch = AssignmentPatch { name: Some("renamed".into()), ..Default::default() };
/// assert_eq!(serde_json::to_string(&patch).unwrap(), r#"{"name":"renamed"}"#);
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssignmentPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adhoc: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    /// pin: the role this session now belongs to
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Rename: the shown title; empty goes back to the conversation's title
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Close (true) hides the session from the lists and keeps its data; Open in History
    /// (false) brings it back
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
    /// the session moved to this node (the client's name for it); empty clears the mark
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
    /// CLI flags passed to the agent (e.g. `--model`, `--effort`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
}

/// A session branch in [`Request::Github`]: the PRs opened from `branch` of the checkout `cwd`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubHead {
    pub cwd: String,
    pub branch: String,
}

/// A Linear issue link in [`Request::Linear`] and the project directory whose key reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearItem {
    pub dir: String,
    pub url: String,
}

/// A frame on a [`Request::Watch`] connection: the full session list, not a diff.
/// Read it with [`client::WatchStream::next_update`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsUpdate {
    pub sessions: Vec<SessionInfo>,
    /// Generation of project data (assignment files, artifacts, session set); moves on every
    /// change the daemon makes. `None` from a daemon that predates it: the client polls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_gen: Option<u64>,
}

/// Revision counters carried on a [`Request::WatchDelta`] stream (`None` on legacy `Watch`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchRevisions {
    pub projects_gen: Option<u64>,
    pub health_rev: Option<u64>,
    pub machine_rev: Option<u64>,
    pub github_rev: Option<u64>,
    pub linear_rev: Option<u64>,
}

/// A frame on a [`Request::WatchDelta`] connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatchDeltaFrame {
    /// Initial full session list sent immediately after the `WatchDelta` ack.
    Snapshot {
        sessions: Vec<SessionInfo>,
        projects_gen: u64,
        #[serde(default)]
        health_rev: u64,
        #[serde(default)]
        machine_rev: u64,
        #[serde(default)]
        github_rev: u64,
        #[serde(default)]
        linear_rev: u64,
    },
    /// Incremental session diff and revision counters since the previous frame.
    Delta {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changed: Vec<SessionInfo>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<String>,
        projects_gen: u64,
        #[serde(default)]
        health_rev: u64,
        #[serde(default)]
        machine_rev: u64,
        #[serde(default)]
        github_rev: u64,
        #[serde(default)]
        linear_rev: u64,
    },
    /// Lightweight keepalive sent after 5 s of idle time instead of resending the full list.
    Ping,
}

/// `Response::code`: the named session does not exist (deleted from the CLI or another window).
pub const ERR_NOT_FOUND: &str = "not_found";
/// `Response::code`: `RunStart` of a pipeline whose TOML or step scripts differ from the copy
/// the human confirmed; the message lists the commands. Send again with `trust: true`.
pub const ERR_UNTRUSTED: &str = "untrusted";
/// `Response::code`: the caller may not do this. Reserved for the remote ACL; not sent yet.
pub const ERR_DENIED: &str = "denied";
/// `Response::code`: `WriteFile` saw a different `mtime_ms` on disk than `expected_mtime_ms`.
pub const ERR_CONFLICT: &str = "conflict";
/// `Response::code`: the serialized reply exceeded [`MAX_FRAME`] (4 MiB).
/// The connection stays open so subsequent requests on the same socket succeed.
pub const ERR_TOO_LARGE: &str = "too_large";

/// An error the daemon answered with; `code` tells kinds apart without reading the message.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DaemonError {
    pub code: Option<String>,
    pub message: String,
}

impl DaemonError {
    pub fn from_response(resp: Response, fallback: &str) -> Self {
        Self {
            code: resp.code,
            message: resp.error.unwrap_or_else(|| fallback.into()),
        }
    }
}

/// The daemon said the session does not exist.
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_NOT_FOUND))
}

/// The daemon rejected a write because the file changed on disk since it was read.
pub fn is_conflict(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_CONFLICT))
}

/// The daemon rejected a reply because its serialized payload exceeded [`MAX_FRAME`].
pub fn is_too_large(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_TOO_LARGE))
}

/// The daemon refused the request for the caller's role (`ERR_DENIED`).
pub fn is_denied(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_DENIED))
}

/// The daemon could not parse the request: an older build that does not know this action.
pub fn is_unknown_request(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.is_none() && d.message.contains("unknown variant"))
}

/// Events sent on an attach stream (JSON frames).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AttachEvent {
    Status {
        status: String,
        exit_code: i32,
    },
    /// End of the history tail; `offset` is the log position for cursor-based reconnect.
    TailEnd {
        #[serde(default)]
        offset: u64,
    },
    /// Cursor expired: a full history tail follows, so the client should clear the screen.
    Gap {
        dropped: u64,
    },
    /// The PTY's size now, sent on every resize by any client: the client's grid takes it,
    /// so output is parsed at the width the program wrote it for.
    Size {
        cols: u16,
        rows: u16,
    },
}

// ---------- framing ----------

/// Why reading or writing a frame failed.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame too large: {0}")]
    TooLarge(u32),
    #[error("connection closed")]
    Closed,
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes one frame (`binary` sets [`FLAG_BINARY`]) in a single write and flushes.
/// Fails with [`FrameError::TooLarge`] above [`MAX_FRAME`].
///
/// ```
/// use protoagent_protocol::{read_frame, write_frame};
/// use std::io::Cursor;
///
/// let mut buf = Vec::new();
/// write_frame(&mut buf, b"\x1b[2J", true).unwrap();
/// assert_eq!(&buf[..5], &[4, 0, 0, 0, 1]); // len 4 LE, flags = binary
///
/// let (binary, payload) = read_frame(&mut Cursor::new(buf)).unwrap();
/// assert!(binary);
/// assert_eq!(payload, b"\x1b[2J");
/// ```
pub fn write_frame<W: Write>(w: &mut W, payload: &[u8], binary: bool) -> Result<(), FrameError> {
    // compared before the cast: a 4 GiB payload would wrap to a small `u32`, pass the check
    // and go out with a wrong length header, breaking the stream for the reader
    if payload.len() > MAX_FRAME as usize {
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        return Err(FrameError::TooLarge(len));
    }
    let len = payload.len() as u32; // ≤ MAX_FRAME
    let flags = if binary { FLAG_BINARY } else { 0 };
    // one writev per frame: header and payload in separate writes were three syscalls, and
    // gluing them copied every payload (up to 256 KB of batched output) into a new buffer
    let [l0, l1, l2, l3] = len.to_le_bytes();
    let hdr = [l0, l1, l2, l3, flags];
    let mut bufs = [std::io::IoSlice::new(&hdr), std::io::IoSlice::new(payload)];
    let mut bufs = &mut bufs[..];
    while !bufs.is_empty() {
        match w.write_vectored(bufs) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into()),
            Ok(n) => std::io::IoSlice::advance_slices(&mut bufs, n),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    w.flush()?;
    Ok(())
}

/// Reads one frame into `buf` (reusing its allocation) and returns whether the frame is binary.
/// A closed stream surfaces as [`FrameError::Io`] (`UnexpectedEof`).
pub fn read_frame_into<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> Result<bool, FrameError> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    buf.clear();
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(hdr[4] & FLAG_BINARY != 0)
}

/// Reads one frame and returns `(binary, payload)`. A closed stream surfaces as
/// [`FrameError::Io`] (`UnexpectedEof`).
pub fn read_frame<R: Read>(r: &mut R) -> Result<(bool, Vec<u8>), FrameError> {
    let mut payload = Vec::new();
    let binary = read_frame_into(r, &mut payload)?;
    Ok((binary, payload))
}

/// Serializes `value` and writes it as a JSON (non-binary) frame.
///
/// ```
/// use protoagent_protocol::{read_json, write_json, Hello, PROTO_VERSION};
/// use std::io::Cursor;
///
/// let mut buf = Vec::new();
/// let hello = Hello { proto: PROTO_VERSION, client: "doc".into(), auth: None };
/// write_json(&mut buf, &hello).unwrap();
///
/// let back: Hello = read_json(&mut Cursor::new(buf)).unwrap();
/// assert_eq!((back.proto, back.client.as_str()), (PROTO_VERSION, "doc"));
/// ```
pub fn write_json<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(value)?;
    write_frame(w, &payload, false)
}

/// Reads one frame and deserializes its payload as JSON (the binary flag is ignored).
pub fn read_json<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> Result<T, FrameError> {
    let (_bin, payload) = read_frame(r)?;
    Ok(serde_json::from_slice(&payload)?)
}

/// On-the-wire request format: `{id, ...action}`.
#[derive(Debug, Deserialize)]
pub struct WireRequest {
    pub id: u64,
    #[serde(flatten)]
    pub action: Request,
}

#[derive(Deserialize)]
struct WireRequestId {
    id: u64,
}

impl WireRequest {
    /// Decodes `{id, ...action}` directly from JSON bytes without `#[serde(flatten)]`
    /// buffering large payloads (e.g. 2.7 MiB `WriteFile`) into `serde::Content`.
    pub fn from_slice(payload: &[u8]) -> Result<Self, serde_json::Error> {
        let id = serde_json::from_slice::<WireRequestId>(payload)?.id;
        let action = serde_json::from_slice::<Request>(payload)?;
        Ok(Self { id, action })
    }
}

// ---------- environment ----------

/// Environment markers of a *foreign* agent session: if the daemon was started from
/// inside Claude Code (or opencode), spawned agents would inherit them and treat
/// themselves as child sessions — Claude then disables history ("Transcript saving
/// is off — inherited CLAUDE_CODE_CHILD_SESSION"). User configuration
/// (CLAUDE_CONFIG_DIR, ANTHROPIC_*, CLAUDE_CODE_USE_* …) is left untouched.
///
/// Also the identity of the terminal the daemon was started from: agents run in protoagent's
/// terminal, not there. Inherited `TERM_PROGRAM=WarpTerminal` + `WARP_*` made Claude's Warp
/// plugin print an OSC 777 for every agent event.
pub fn is_foreign_session_var(name: &str) -> bool {
    matches!(
        name,
        "CLAUDECODE"
            | "PROTOAGENT_CTL"
            | "AI_AGENT"
            | "CLAUDE_PID"
            | "CLAUDE_EFFORT"
            | "OPENCODE"
            | "OPENCODE_PID"
            | "CODEX_THREAD_ID"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            | "TERM_SESSION_ID"
            | "ITERM_SESSION_ID"
            | "KITTY_WINDOW_ID"
            | "KITTY_PID"
            | "WT_SESSION"
    ) || name.starts_with("WARP_")
        || name.starts_with("GHOSTTY_")
        || name.starts_with("ANTIGRAVITY_")
        || (name.starts_with("CLAUDE_CODE_")
            && [
                "SESSION",
                "ENTRYPOINT",
                "MESSAGING",
                "BRIDGE",
                "EXECPATH",
                "VERSION",
                "SSE_PORT",
                "CHILD",
            ]
            .iter()
            .any(|m| name.contains(m)))
}

/// Names of such variables present in the current environment.
pub fn foreign_session_vars() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| is_foreign_session_var(k))
        .collect()
}

// ---------- helpers ----------

pub fn now_rfc3339() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // Lightweight RFC3339 without external crates: seconds → ISO
    format_epoch(d.as_secs())
}

fn format_epoch(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days (Howard Hinnant algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02}T{h:02}:{m:02}:{s:02}+00:00")
}

/// The most bytes one `ReadFile` reply carries; it keeps every reply far below the line limit
/// whatever the file's size.
pub const READ_CHUNK: u32 = 1 << 20;

/// Maximum decoded bytes accepted by [`Request::WriteFile`]: 2 MiB raw (~2.7 MiB base64 JSON),
/// well below [`MAX_FRAME`].
pub const MAX_WRITE_FILE: usize = 2 * 1024 * 1024;

/// Maximum directory entries returned in one `ListFiles` reply, keeping the JSON payload well
/// below [`MAX_FRAME`].
pub const LIST_FILES_LIMIT: u32 = 2_000;

/// Kind of a filesystem entry as reported by `lstat` (`symlink_metadata`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// One filesystem entry returned by [`Request::ListFiles`] or [`Request::StatFile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    /// Raw POSIX `st_mode` bits (file type + permission bits).
    pub mode: u32,
    /// Modification time in milliseconds since the Unix epoch (0 if unavailable).
    pub mtime_ms: i64,
    /// Lowercased file extension without leading dot (empty for directories or files without one).
    #[serde(default)]
    pub ext: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_broken: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_is_dir: Option<bool>,
}

impl FileEntry {
    /// True for a directory or a non-broken symlink whose target is a directory.
    pub fn is_dir_like(&self) -> bool {
        self.kind == FileKind::Dir || self.symlink_is_dir == Some(true)
    }
}

/// A paginated [`Request::ListFiles`] reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub entries: Vec<FileEntry>,
    /// Total number of entries in `path` before pagination.
    pub total: u32,
    /// True when more entries exist past `offset + entries.len()`.
    pub truncated: bool,
}

/// Formats POSIX `st_mode` bits into a 10-character `ls -l` string (e.g. `drwxr-xr-x`).
pub fn format_mode(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o010000 => 'p',
        0o020000 => 'c',
        0o060000 => 'b',
        0o140000 => 's',
        _ => '-',
    };
    let bit = |mask: u32, ch: char| if mode & mask != 0 { ch } else { '-' };
    let ux = match (mode & 0o100 != 0, mode & 0o4000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    };
    let gx = match (mode & 0o010 != 0, mode & 0o2000 != 0) {
        (true, true) => 's',
        (false, true) => 'S',
        (true, false) => 'x',
        (false, false) => '-',
    };
    let ox = match (mode & 0o001 != 0, mode & 0o1000 != 0) {
        (true, true) => 't',
        (false, true) => 'T',
        (true, false) => 'x',
        (false, false) => '-',
    };
    let chars = [
        kind,
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        ux,
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        gx,
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        ox,
    ];
    chars.into_iter().collect()
}

/// Formats a byte count into a compact human-readable string (`512 B`, `1.4 KB`, `24.8 MB`).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut val = bytes as f64;
    let mut idx = 0;
    while val >= 1024.0 && idx + 1 < UNITS.len() {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", UNITS[idx])
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

/// A `ReadFile` reply: the file's whole size and this chunk's bytes, base64 (the wire is JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChunk {
    pub size: u64,
    pub data: String,
}

impl FileChunk {
    pub fn new(size: u64, bytes: &[u8]) -> Self {
        use base64::Engine;
        Self {
            size,
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    pub fn bytes(&self) -> anyhow::Result<Vec<u8>> {
        Self::decode_b64(&self.data)
    }

    /// Decodes standard base64 file bytes (used by `ReadFile` and `WriteFile`).
    pub fn decode_b64(data: &str) -> anyhow::Result<Vec<u8>> {
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
    }
}

/// Default cap for [`Request::FindFiles`] when `limit == 0`.
pub const FIND_FILES_LIMIT: u32 = 5_000;
/// Default cap for [`Request::SearchFiles`] when `limit == 0`.
pub const SEARCH_FILES_LIMIT: u32 = 500;

/// Reply to [`Request::FindFiles`]: relative paths under `root`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindFilesResult {
    pub root: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

/// One matching line returned by [`Request::SearchFiles`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSearchMatch {
    /// Absolute path of the matched file.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 0-based character column of the first match on this line.
    pub col: u32,
    /// Byte offset of the start of this line in the file (useful for paged large-file views).
    #[serde(default)]
    pub offset: u64,
    /// Trimmed/bounded line preview.
    pub text: String,
}

/// Reply to [`Request::SearchFiles`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilesResult {
    #[serde(default)]
    pub matches: Vec<FileSearchMatch>,
    #[serde(default)]
    pub truncated: bool,
}

/// Reply to [`Request::ReplaceInFiles`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceFilesResult {
    #[serde(default)]
    pub files_changed: u32,
    #[serde(default)]
    pub replacements: u32,
    #[serde(default)]
    pub changed_paths: Vec<String>,
}

/// Kind of working-tree change on a file line relative to `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitLineKind {
    Added,
    Modified,
    Deleted,
}

/// One changed line marker returned by [`Request::GitFileDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLineChange {
    /// 1-based line number in the current working-tree file.
    pub line: u32,
    pub kind: GitLineKind,
}

/// Maximum per-line diff markers returned in [`GitFileDiffResult::lines`] so huge diffs
/// stay well below [`MAX_FRAME`] (4 MiB).
pub const GIT_DIFF_MAX_LINES: usize = 10_000;

/// Reply to [`Request::GitFileDiff`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFileDiffResult {
    /// `true` when the file is inside a git repository and tracked against `HEAD`.
    #[serde(default)]
    pub tracked: bool,
    #[serde(default)]
    pub lines: Vec<GitLineChange>,
    /// `true` when `lines` was capped at [`GIT_DIFF_MAX_LINES`]; `added`, `modified`, and
    /// `deleted` still reflect the full diff counts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lines_truncated: bool,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub modified: u32,
    #[serde(default)]
    pub deleted: u32,
    /// Bounded unified diff (`git diff HEAD -- <path>`), empty when clean or untracked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unified: String,
}

/// Working-tree git status of a file in a repository, returned by [`Request::GitRepoStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitFileStatus {
    Modified,
    Added,
    Untracked,
    Deleted,
    Renamed,
}

/// Reply to [`Request::GitRepoStatus`]: maps absolute file paths to their working-tree status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRepoStatusResult {
    #[serde(default)]
    pub entries: std::collections::BTreeMap<String, GitFileStatus>,
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    /// Takes at most 3 bytes per call: every partial write must be continued.
    struct Trickle(Vec<u8>);

    impl Write for Trickle {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = buf.len().min(3);
            self.0.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
            let first = bufs
                .iter()
                .find(|b| !b.is_empty())
                .map_or(&[][..], |b| &b[..]);
            self.write(first)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A daemon older than `caps` sends no such field: it parses as "unknown" (#614).
    #[test]
    fn hello_ack_from_an_old_daemon_has_no_caps() {
        let ack: HelloAck =
            serde_json::from_value(serde_json::json!({"proto": 2, "server": "protoagentd/0.6.2"}))
                .unwrap();
        assert_eq!(ack.caps, None);
        // and an ack without caps keeps the old shape
        assert_eq!(
            serde_json::to_value(&ack).unwrap(),
            serde_json::json!({"proto": 2, "server": "protoagentd/0.6.2"})
        );
    }

    /// A chunk from another node that inflates past the limit is refused, not read whole.
    #[test]
    fn unpack_chunk_refuses_an_oversized_chunk() {
        let big = pack_chunk(&vec![0; MOVE_CHUNK_PACKED + 1]);
        assert!(big.len() < 64 * 1024, "zeros deflate small");
        assert!(unpack_chunk(&big).is_err());
        let max = vec![1; MOVE_CHUNK_PACKED];
        assert_eq!(unpack_chunk(&pack_chunk(&max)).unwrap(), max);
    }

    #[test]
    fn hello_ack_caps_wire_shape() {
        let ack = HelloAck {
            proto: 2,
            server: "d".into(),
            caps: Some(cap::ALL.iter().map(|c| c.to_string()).collect()),
        };
        assert_eq!(
            serde_json::to_value(&ack).unwrap(),
            serde_json::json!({
                "proto": 2,
                "server": "d",
                "caps": [
                    "assignments",
                    "linear",
                    "hook",
                    "read_file",
                    "write_file",
                    "move_read_packed",
                    "pr_viewer",
                    "pr_actions",
                    "semantic_control",
                    "agent_catalog",
                    "fs_browser",
                    "git_status",
                    "pipelines",
                    "activity",
                    "moves",
                    "projects",
                    "halt",
                    "set_color",
                    "machine",
                    "github",
                    "screen",
                    "watch_delta",
                    "project_secrets",
                    "node_config",
                    "handoff_verdict",
                    "run_replay"
                ]
            })
        );
        // each name is the request's own action tag
        for (c, req) in [
            (cap::WATCH_DELTA, serde_json::to_value(Request::WatchDelta)),
            (
                cap::MOVE_PACKED,
                serde_json::to_value(Request::MoveReadPacked {
                    token: "t".into(),
                    name: "n".into(),
                    off: 0,
                }),
            ),
            (
                cap::ASSIGNMENTS,
                serde_json::to_value(Request::Assignments {
                    workdir: "/w".into(),
                }),
            ),
            (
                cap::LINEAR,
                serde_json::to_value(Request::Linear { items: vec![] }),
            ),
            (
                cap::HOOK,
                serde_json::to_value(Request::Hook {
                    name: "s".into(),
                    raw: String::new(),
                }),
            ),
            (
                cap::READ_FILE,
                serde_json::to_value(Request::ReadFile {
                    path: "/f".into(),
                    offset: 0,
                    len: 1,
                }),
            ),
            (
                cap::WRITE_FILE,
                serde_json::to_value(Request::WriteFile {
                    path: "/f".into(),
                    data: String::new(),
                    expected_mtime_ms: None,
                }),
            ),
        ] {
            assert_eq!(req.unwrap()["action"], c);
        }
    }

    #[test]
    fn node_config_wire_shape() {
        assert!(cap::ALL.contains(&cap::NODE_CONFIG));
        let req = Request::NodeConfig { refresh: true };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "action": "node_config",
                "refresh": true
            })
        );
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(back, Request::NodeConfig { refresh: true }));

        let default_req: Request =
            serde_json::from_value(serde_json::json!({ "action": "node_config" })).unwrap();
        assert!(matches!(
            default_req,
            Request::NodeConfig { refresh: false }
        ));
    }

    #[test]
    fn run_replay_wire_shape() {
        assert!(cap::ALL.contains(&cap::RUN_REPLAY));
        let v = serde_json::to_value(Request::RunReplay {
            workdir: "/p".into(),
            run: "r1".into(),
            step: 1,
            feedback: "src/a.rs:3 leak".into(),
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": cap::RUN_REPLAY, "workdir": "/p", "run": "r1",
                "step": 1, "feedback": "src/a.rs:3 leak"})
        );
        let bare =
            serde_json::json!({"action": "run_replay", "workdir": "/p", "run": "r1", "step": 0});
        assert!(matches!(
            serde_json::from_value(bare).unwrap(),
            Request::RunReplay { step: 0, feedback, .. } if feedback.is_empty()
        ));
    }

    #[test]
    fn project_secret_wire_shape() {
        assert!(cap::ALL.contains(&cap::PROJECT_SECRETS));
        let set = Request::SetProjectSecret {
            workdir: "/proj".into(),
            key: "LINEAR_API_KEY".into(),
            value: Some("lin_secret".into()),
        };
        let v = serde_json::to_value(&set).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "action": "set_project_secret",
                "workdir": "/proj",
                "key": "LINEAR_API_KEY",
                "value": "lin_secret"
            })
        );
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            Request::SetProjectSecret { key, value: Some(val), .. }
            if key == "LINEAR_API_KEY" && val == "lin_secret"
        ));

        let clear: Request = serde_json::from_value(serde_json::json!({
            "action": "set_project_secret",
            "workdir": "/proj",
            "key": "LINEAR_API_KEY"
        }))
        .unwrap();
        assert!(matches!(
            clear,
            Request::SetProjectSecret { key, value: None, .. }
            if key == "LINEAR_API_KEY"
        ));
    }

    #[test]
    fn watch_delta_frame_wire_shape() {
        let ping = serde_json::to_vec(&WatchDeltaFrame::Ping).unwrap();
        assert_eq!(ping, br#"{"type":"ping"}"#);
        assert!(
            ping.len() <= 20,
            "ping frame should stay tiny: {}",
            ping.len()
        );
        assert_eq!(
            serde_json::from_slice::<WatchDeltaFrame>(&ping).unwrap(),
            WatchDeltaFrame::Ping
        );

        let delta = WatchDeltaFrame::Delta {
            changed: vec![],
            removed: vec![],
            projects_gen: 3,
            health_rev: 4,
            machine_rev: 5,
            github_rev: 6,
            linear_rev: 7,
        };
        let dv = serde_json::to_value(&delta).unwrap();
        assert_eq!(
            dv,
            serde_json::json!({
                "type": "delta",
                "projects_gen": 3,
                "health_rev": 4,
                "machine_rev": 5,
                "github_rev": 6,
                "linear_rev": 7
            })
        );
        assert_eq!(
            serde_json::from_value::<WatchDeltaFrame>(dv).unwrap(),
            delta
        );

        let s = SessionInfo {
            name: "alpha".into(),
            status: Status::Running,
            ..Default::default()
        };
        let snap = WatchDeltaFrame::Snapshot {
            sessions: vec![s.clone()],
            projects_gen: 1,
            health_rev: 2,
            machine_rev: 3,
            github_rev: 4,
            linear_rev: 5,
        };
        let sv = serde_json::to_value(&snap).unwrap();
        assert_eq!(sv["type"], "snapshot");
        assert_eq!(sv["sessions"][0]["name"], "alpha");
        assert_eq!(serde_json::from_value::<WatchDeltaFrame>(sv).unwrap(), snap);

        let delta_non_empty = WatchDeltaFrame::Delta {
            changed: vec![s],
            removed: vec!["beta".into()],
            projects_gen: 8,
            health_rev: 9,
            machine_rev: 10,
            github_rev: 11,
            linear_rev: 12,
        };
        let dnv = serde_json::to_value(&delta_non_empty).unwrap();
        assert_eq!(dnv["changed"][0]["name"], "alpha");
        assert_eq!(dnv["removed"], serde_json::json!(["beta"]));
        assert_eq!(
            serde_json::from_value::<WatchDeltaFrame>(dnv).unwrap(),
            delta_non_empty
        );
    }

    #[test]
    fn wire_request_from_slice_matches_serde_without_content_buffer() {
        let list = br#"{"id":7,"action":"list"}"#;
        let w = WireRequest::from_slice(list).expect("list");
        assert_eq!(w.id, 7);
        assert!(matches!(w.action, Request::List));

        let wf = br#"{"id":42,"action":"write_file","path":"/tmp/x","data":"YWJj","expected_mtime_ms":123}"#;
        let w = WireRequest::from_slice(wf).expect("write_file");
        assert_eq!(w.id, 42);
        assert!(matches!(
            w.action,
            Request::WriteFile { path, data, expected_mtime_ms: Some(123) }
            if path == "/tmp/x" && data == "YWJj"
        ));

        let err = WireRequest::from_slice(br#"{"id":1,"action":"no_such_action"}"#)
            .expect_err("unknown action");
        assert!(err.to_string().contains("unknown variant"), "{err}");
        assert!(WireRequest::from_slice(br#"{"action":"list"}"#).is_err());
    }

    #[test]
    fn read_file_wire_shape() {
        let v = serde_json::to_value(Request::ReadFile {
            path: "/tmp/a.png".into(),
            offset: 5,
            len: READ_CHUNK,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": "read_file", "path": "/tmp/a.png", "offset": 5, "len": 1 << 20})
        );
        let c = FileChunk::new(9, b"\x00\xffpng");
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({"size": 9, "data": "AP9wbmc="})
        );
        assert_eq!(c.bytes().unwrap(), b"\x00\xffpng");
    }

    #[test]
    fn list_files_and_stat_wire_shape() {
        let v = serde_json::to_value(Request::ListFiles {
            path: "/tmp".into(),
            offset: 10,
            limit: 200,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": "list_files", "path": "/tmp", "offset": 10, "limit": 200})
        );
        let s = serde_json::to_value(Request::StatFile {
            path: "/tmp/a.rs".into(),
        })
        .unwrap();
        assert_eq!(
            s,
            serde_json::json!({"action": "stat_file", "path": "/tmp/a.rs"})
        );
        let entry = FileEntry {
            name: "a.rs".into(),
            path: "/tmp/a.rs".into(),
            kind: FileKind::File,
            size: 123,
            mode: 0o100644,
            mtime_ms: 1_700_000_000_000,
            ext: "rs".into(),
            hidden: false,
            symlink_target: None,
            symlink_broken: None,
            symlink_is_dir: None,
        };
        let listing = FileListing {
            path: "/tmp".into(),
            parent: Some("/".into()),
            entries: vec![entry.clone()],
            total: 1,
            truncated: false,
        };
        let back: FileListing =
            serde_json::from_value(serde_json::to_value(&listing).unwrap()).unwrap();
        assert_eq!(back, listing);
        assert_eq!(format_mode(0o040755), "drwxr-xr-x");
        assert_eq!(format_mode(0o100644), "-rw-r--r--");
        assert_eq!(format_mode(0o120777), "lrwxrwxrwx");
        assert_eq!(format_mode(0o104755), "-rwsr-xr-x");
        assert_eq!(format_mode(0o041777), "drwxrwxrwt");
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");

        assert_eq!(
            serde_json::to_value(Request::WriteFile {
                path: "/tmp/a.rs".into(),
                data: "aGk=".into(),
                expected_mtime_ms: Some(1_700_000_000_000),
            })
            .unwrap(),
            serde_json::json!({
                "action": "write_file",
                "path": "/tmp/a.rs",
                "data": "aGk=",
                "expected_mtime_ms": 1_700_000_000_000_i64
            })
        );
        assert_eq!(
            serde_json::to_value(Request::WriteFile {
                path: "/tmp/a.rs".into(),
                data: "aGk=".into(),
                expected_mtime_ms: None,
            })
            .unwrap(),
            serde_json::json!({
                "action": "write_file",
                "path": "/tmp/a.rs",
                "data": "aGk="
            })
        );
        assert_eq!(
            serde_json::to_value(Request::CreateDir {
                path: "/tmp/new".into()
            })
            .unwrap(),
            serde_json::json!({"action": "create_dir", "path": "/tmp/new"})
        );
        assert_eq!(
            serde_json::to_value(Request::RenamePath {
                from: "/tmp/a".into(),
                to: "/tmp/b".into()
            })
            .unwrap(),
            serde_json::json!({"action": "rename_path", "from": "/tmp/a", "to": "/tmp/b"})
        );
        assert_eq!(
            serde_json::to_value(Request::DeletePath {
                path: "/tmp/b".into(),
                recursive: true
            })
            .unwrap(),
            serde_json::json!({"action": "delete_path", "path": "/tmp/b", "recursive": true})
        );
    }

    #[test]
    fn attach_size_wire_shape() {
        let ev = AttachEvent::Size {
            cols: 120,
            rows: 40,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(json, r#"{"type":"size","cols":120,"rows":40}"#);
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            AttachEvent::Size {
                cols: 120,
                rows: 40
            }
        ));
    }

    #[test]
    fn write_frame_survives_partial_writes() {
        let payload: Vec<u8> = (0..=255).collect();
        let mut whole = Vec::new();
        write_frame(&mut whole, &payload, true).unwrap();
        let mut t = Trickle(Vec::new());
        write_frame(&mut t, &payload, true).unwrap();
        assert_eq!(t.0, whole);
        let (binary, back) = read_frame(&mut std::io::Cursor::new(t.0)).unwrap();
        assert!(binary);
        assert_eq!(back, payload);
    }

    /// Records the slices of each vectored write; a plain `write` is a test failure.
    struct Slices(Vec<usize>);

    impl Write for Slices {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("write_frame must not glue the frame into one buffer");
        }
        fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
            self.0.push(bufs.len());
            Ok(bufs.iter().map(|b| b.len()).sum())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Header and payload go out as two slices of one writev, without a copied frame.
    #[test]
    fn write_frame_sends_header_and_payload_in_one_writev() {
        let mut w = Slices(Vec::new());
        write_frame(&mut w, b"payload", false).unwrap();
        assert_eq!(w.0, [2]);
    }

    #[test]
    fn project_create_and_list_dirs_wire_shape() {
        let req = Request::ProjectCreate {
            parent: "/home/mike/projects".into(),
            name: "billing".into(),
            desc: "API".into(),
            init_git: true,
        };
        let v: serde_json::Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["action"], "project_create");
        assert_eq!(v["parent"], "/home/mike/projects");
        assert_eq!(v["name"], "billing");
        assert_eq!(v["desc"], "API");
        assert_eq!(v["init_git"], true);
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            Request::ProjectCreate { init_git: true, .. }
        ));

        let list = Request::ListDirs {
            path: "~/projects".into(),
        };
        let lv: serde_json::Value = serde_json::to_value(&list).unwrap();
        assert_eq!(lv["action"], "list_dirs");
        assert_eq!(lv["path"], "~/projects");
        let listing = DirListing {
            path: "/home/mike/projects".into(),
            parent: Some("/home/mike".into()),
            dirs: vec!["alpha".into(), "beta".into()],
            project_dirs: vec!["alpha".into()],
        };
        let raw = serde_json::to_string(&listing).unwrap();
        let parsed: DirListing = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, listing);
    }

    #[test]
    fn handoff_verdict_wire_shape_and_capability() {
        assert!(cap::ALL.contains(&cap::HANDOFF_VERDICT));

        let plain = Request::Handoff {
            name: "s1".into(),
            blocked: None,
            verdict: None,
        };
        let v = serde_json::to_value(&plain).unwrap();
        assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1"}));
        assert!(v.get("verdict").is_none());

        let legacy: Request =
            serde_json::from_value(serde_json::json!({"action": "handoff", "name": "s1"})).unwrap();
        assert!(matches!(legacy, Request::Handoff { verdict: None, .. }));

        let rej = Request::Handoff {
            name: "s1".into(),
            blocked: None,
            verdict: Some(HandoffVerdict {
                ok: false,
                findings: vec!["bug at x.rs:4".into()],
            }),
        };
        let rv = serde_json::to_value(&rej).unwrap();
        assert_eq!(
            rv,
            serde_json::json!({
                "action": "handoff",
                "name": "s1",
                "verdict": {"ok": false, "findings": ["bug at x.rs:4"]}
            })
        );
        let back: Request = serde_json::from_value(rv).unwrap();
        assert!(matches!(
            back,
            Request::Handoff {
                verdict: Some(HandoffVerdict { ok: false, ref findings }),
                ..
            } if findings == &["bug at x.rs:4"]
        ));
    }
}
