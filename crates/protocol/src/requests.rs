//! Control request enum exchanged over the daemon Unix socket.

use crate::types::{
    default_diff_context, AssignmentPatch, AttachMode, GithubHead, HandoffVerdict, LinearItem,
    MovePackage, NewAssignment, NotifyKind, RunVerb, StepPackage,
};
use crate::{BlobRef, IntakeActionKind, PermissionDecision, SessionControl};
use serde::{Deserialize, Serialize};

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
    /// Sends a structured user prompt (with optional content-addressed image blobs) to an
    /// ACP/RPC headless session.
    SessionPrompt {
        name: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<BlobRef>,
    },
    /// Uploads a raw blob (`<= 2 MiB` before base64) to a session's content-addressed blob store.
    BlobPut {
        session: String,
        mime: String,
        data_b64: String,
    },
    /// Fetches a bounded byte range (`limit <= 1 MiB`) from a session's blob store.
    BlobGet {
        session: String,
        sha256: String,
        offset: u64,
        limit: u32,
    },
    /// Flushes live session redacted wire rings to `{name}.wire.jsonl` (all running sessions when
    /// `name` is omitted). Used by `protoagent doctor`.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let r = Request::FlushWireRing { name: Some("s1".into()) };
    /// assert_eq!(
    ///     serde_json::to_value(r).unwrap(),
    ///     serde_json::json!({"action": "flush_wire_ring", "name": "s1"})
    /// );
    /// let all: Request = serde_json::from_value(
    ///     serde_json::json!({"action": "flush_wire_ring"}),
    /// ).unwrap();
    /// assert!(matches!(all, Request::FlushWireRing { name: None }));
    /// ```
    FlushWireRing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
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
    /// let r = Request::RunStart { workdir: "/p".into(), pipeline: "fix".into(), task: "t".into(), trust: false, headless: false, ticket: String::new() };
    /// let v = serde_json::to_value(&r).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "run_start", "workdir": "/p", "pipeline": "fix", "task": "t", "trust": false}));
    /// let old = serde_json::json!({"action": "run_start", "workdir": "/p", "pipeline": "fix", "task": "t"});
    /// assert_eq!(serde_json::to_value(serde_json::from_value::<Request>(old).unwrap()).unwrap(), v);
    /// let h = Request::RunStart { workdir: "/p".into(), pipeline: "fix".into(), task: "t".into(), trust: false, headless: true, ticket: "https://github.com/o/r/issues/1".into() };
    /// assert_eq!(serde_json::to_value(&h).unwrap()["headless"], true);
    /// assert_eq!(serde_json::to_value(&h).unwrap()["ticket"], "https://github.com/o/r/issues/1");
    /// ```
    RunStart {
        workdir: String,
        pipeline: String,
        task: String,
        #[serde(default)]
        trust: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        headless: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        ticket: String,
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
    /// Daemon-owned autonomous intake health and enriched wave-queue status for `workdir`.
    /// Requires [`cap::INTAKE_STATUS`](crate::cap::INTAKE_STATUS); older daemons reject it.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::IntakeStatus { workdir: "/p".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "intake_status", "workdir": "/p"}));
    /// ```
    IntakeStatus {
        workdir: String,
    },
    /// Safe intake or wave-pack control action (pause/resume intake or pause/resume/remove pack).
    /// Never grants trigger or pipeline trust, and is denied on step `ctl.sock` sockets.
    ///
    /// ```
    /// # use protoagent_protocol::{IntakeActionKind, Request};
    /// let v = serde_json::to_value(Request::IntakeAction {
    ///     workdir: "/p".into(),
    ///     action: IntakeActionKind::PausePack { slug: "epic-a".into() },
    /// }).unwrap();
    /// assert_eq!(
    ///     v,
    ///     serde_json::json!({
    ///         "action": "intake_action",
    ///         "workdir": "/p",
    ///         "intake_action": {"kind": "pause_pack", "slug": "epic-a"}
    ///     })
    /// );
    /// ```
    IntakeAction {
        workdir: String,
        #[serde(rename = "intake_action")]
        action: IntakeActionKind,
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
    /// let v = serde_json::to_value(Request::Handoff { name: "s1".into(), blocked: None, verdict: Some(HandoffVerdict { ok: true, findings: vec![], deliverables: vec![] }) }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1", "verdict": {"ok": true}}));
    /// ```
    Handoff {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<HandoffVerdict>,
    },
    /// Attach or update a metadata link (`pr`, `merge_commit`, ...) on the run that owns step
    /// session `name`. On a step's `ctl.sock`, the daemon binds `name` to the socket's session.
    ///
    /// ```
    /// # use protoagent_protocol::Request;
    /// let v = serde_json::to_value(Request::RunLink { name: "s1".into(), key: "pr".into(), value: "https://github.com/o/r/pull/1".into() }).unwrap();
    /// assert_eq!(v, serde_json::json!({"action": "run_link", "name": "s1", "key": "pr", "value": "https://github.com/o/r/pull/1"}));
    /// ```
    RunLink {
        name: String,
        key: String,
        value: String,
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
    /// Runs one pipeline step for another node: unpacks `package` into a new worktree of the
    /// project with the same `origin` and starts the step there. Repeating it changes nothing.
    StepStart {
        package: StepPackage,
    },
    /// How far step `token` is ([`StepReport`](crate::StepReport)). Once it ended, its session is
    /// stopped and the result packed for `MoveRead`.
    StepPoll {
        token: String,
    },
    /// The asking node is done with step `token`. `discard`: it has the result, so the run, its
    /// worktree and branch are deleted; otherwise the run is aborted and stays for the user of
    /// this node. An unknown token is fine.
    StepDrop {
        token: String,
        #[serde(default)]
        discard: bool,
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
