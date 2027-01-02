//! Protocol payload types, error helpers, and file/git DTOs.

use crate::agent;
#[allow(unused_imports)]
use crate::{AgentCaps, AgentKind, PermissionFlags, PromptArg, Request, MAX_FRAME};
use serde::{Deserialize, Serialize};

///
/// Defaults to [`AttachMode::Interactive`] and is omitted on the wire when interactive so older
/// daemons accept the request unchanged.
/// Client attachment mode for [`Request::Attach`].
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
    /// `Request::RunLink` and `Request::RunStart { ticket }`.
    pub const RUN_LINK: &str = "run_link";
    /// `Request::StepStart`, `StepPoll` and `StepDrop`: a pipeline step for another node; without
    /// it the step of the asking node is blocked with a hint to update this one.
    pub const STEP_START: &str = "step_start";
    /// `Request::SessionPrompt`, `Request::BlobPut`, and `Request::BlobGet` for ACP/RPC drivers.
    pub const ACP: &str = "acp";
    /// `Request::IntakeStatus` and `Request::IntakeAction`; without it clients fall back cleanly.
    pub const INTAKE_STATUS: &str = "intake_status";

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
        RUN_LINK,
        STEP_START,
        ACP,
        INTAKE_STATUS,
    ];
}

/// Maximum byte length of an inline preview carried in [`BlobRef::preview`].
pub const BLOB_PREVIEW_BYTES: usize = 2 * 1024;

/// Content-addressed reference to a large payload stored outside the inline JSON stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// Lowercase hex SHA-256 content identifier.
    pub sha256: String,
    pub mime: String,
    pub bytes: u64,
    /// UTF-8-safe truncated inline preview (never exceeds [`BLOB_PREVIEW_BYTES`]).
    pub preview: String,
}

/// Structured deliverable artifact recorded alongside a [`HandoffVerdict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffDeliverable {
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Structured review verdict carried on [`Request::Handoff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffVerdict {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<HandoffDeliverable>,
}

pub(super) fn default_diff_context() -> u32 {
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

/// Exit code the daemon records when the real one is unknown (daemon restart in
/// `load_persisted`, reaper exit-wait timeout, peer disconnect). Not `-SIGHUP`.
pub const EXIT_UNKNOWN: i32 = -1;

/// Returns `true` when `exit_code` represents a `SIGINT` termination (`-2` or `128 + 2 = 130`).
pub fn is_sigint_exit(exit_code: i32) -> bool {
    matches!(exit_code, -2 | 130)
}

/// Maps an exit code encoded as `-sig` (`exit_code < EXIT_UNKNOWN`) or POSIX `128 + sig`
/// (`129..=143`) to a POSIX-universal signal name whose numeric value is identical on Linux and
/// macOS. [`EXIT_UNKNOWN`] (`-1`) is reserved as the daemon's unknown-exit sentinel and is not
/// mapped to `SIGHUP` (`129` still maps to `SIGHUP`).
pub fn exit_signal_name(exit_code: i32) -> Option<&'static str> {
    let sig = if exit_code < EXIT_UNKNOWN {
        exit_code.unsigned_abs()
    } else if (129..=143).contains(&exit_code) {
        (exit_code - 128) as u32
    } else {
        return None;
    };
    match sig {
        1 => Some("SIGHUP"),
        2 => Some("SIGINT"),
        3 => Some("SIGQUIT"),
        4 => Some("SIGILL"),
        6 => Some("SIGABRT"),
        8 => Some("SIGFPE"),
        9 => Some("SIGKILL"),
        11 => Some("SIGSEGV"),
        13 => Some("SIGPIPE"),
        14 => Some("SIGALRM"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

/// Formats an exit code as a compact human-readable token (signal name, `signal N` for
/// `exit_code < EXIT_UNKNOWN`, or numeric). [`EXIT_UNKNOWN`] (`-1`) formats as `"-1"`.
pub fn format_exit_reason(exit_code: i32) -> String {
    if let Some(sig) = exit_signal_name(exit_code) {
        sig.to_string()
    } else if exit_code < EXIT_UNKNOWN {
        format!("signal {}", exit_code.unsigned_abs())
    } else {
        exit_code.to_string()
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
    /// Subagents of this session, finished ones included (Claude Code: transcripts; `agy`:
    /// conversations that were not killed).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subagents_total: u64,
    /// Those at work (Claude Code: transcript written to in the last ~10 s; `agy`: running, or
    /// waiting for their own subagents).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subagents_active: u64,
    /// a Claude Code `/loop` (cron or self-paced wakeup) is scheduled in this session
    #[serde(default, skip_serializing_if = "is_false")]
    pub loop_active: bool,
    /// Loop periodicity in seconds when known (from cron expression or wakeup delay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_interval_secs: Option<u64>,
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

/// Stable Tokio network-edge runtime and RPC worker-pool metrics reported on [`Health::runtime`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeMetrics {
    /// Number of Tokio network-edge worker threads (`Handle::metrics().num_workers()`).
    #[serde(default)]
    pub num_workers: usize,
    /// Current number of alive tasks in the Tokio runtime (`Handle::metrics().num_alive_tasks()`).
    #[serde(default)]
    pub num_alive_tasks: usize,
    /// Tasks pending in Tokio's global injection queue (`Handle::metrics().global_queue_depth()`).
    #[serde(default)]
    pub global_queue_depth: usize,
    /// Jobs currently queued in the `rpc-fast` worker pool.
    #[serde(default)]
    pub rpc_fast_queue_depth: usize,
    /// Jobs currently executing on `rpc-fast` worker threads.
    #[serde(default)]
    pub rpc_fast_in_flight: usize,
    /// Jobs currently queued in the `rpc-io` worker pool.
    #[serde(default)]
    pub rpc_io_queue_depth: usize,
    /// Jobs currently executing on `rpc-io` worker threads.
    #[serde(default)]
    pub rpc_io_in_flight: usize,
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
    /// Stable Tokio network-edge runtime and RPC worker-pool metrics; `None` from older daemons
    /// or direct `Registry::health()` calls outside a running server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeMetrics>,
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
    /// True when moving via bounded `PortableHandoff` fallback instead of a native conversation store.
    #[serde(default, skip_serializing_if = "is_false")]
    pub handoff_fallback: bool,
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

/// A pipeline step for another node ([`Request::StepStart`]). Its files are already in the
/// package folder `token` of that node (`MoveWrite`): `repo.bundle` with
/// `refs/protoagent/steps/<token>`, and the run directory's texts under `run/`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepPackage {
    /// names the package, and the step in `StepPoll` / `StepDrop`
    pub token: String,
    /// `origin` URL without credentials: the node finds its checkout by it
    pub remote: String,
    /// commit checked out where the pipeline runs
    pub head: String,
    /// commit on top of `head` with the uncommitted changes; equal to the bundled ref
    pub snapshot: String,
    /// the step as a one-step `core::pipeline::Run` (`hand_over`)
    pub run: serde_json::Value,
}

/// How far a step on another node is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    #[default]
    Working,
    Done,
    Failed,
}

/// The answer to [`Request::StepPoll`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepReport {
    pub phase: StepPhase,
    /// the agent waits for an answer of the user on that node
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    /// why it failed
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<HandoffVerdict>,
    /// what its session spent so far
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    /// the result, to read with `MoveRead` once it is not `Working`: `repo.bundle` (only when
    /// something changed), `handoff.md`, `unverified.txt`, `output.txt`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<MoveFile>,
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
/// `Response::code`: the requested action is recognized but not yet implemented or supported by
/// this daemon build.
pub const ERR_UNSUPPORTED: &str = "unsupported";
/// `Response::code`: the target session's bounded input or command queue is full; retry later.
pub const ERR_BUSY: &str = "busy";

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

/// The daemon recognized the request but does not support it (`ERR_UNSUPPORTED`).
pub fn is_unsupported(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_UNSUPPORTED))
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
