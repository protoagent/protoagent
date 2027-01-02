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

pub mod agent;
pub mod catalog;
pub mod client;
pub mod control;
pub mod events;
pub mod intake;
mod requests;
mod types;
mod wire;

pub use agent::{AgentCaps, AgentKind, HeadlessTransport, PermissionFlags, PromptArg};
pub use catalog::{AgentCatalog, CatalogModel};
pub use control::{PermissionDecision, PermissionScope, SessionControl};
pub use intake::{
    IntakeActionKind, IntakeFinding, IntakeFindingLevel, IntakePack, IntakeState, IntakeStatus,
    IntakeTriggerSummary, IntakeWave, IntakeWaveStep,
};
pub use requests::Request;
pub use types::{
    cap, exit_signal_name, format_exit_reason, format_mode, format_size, is_conflict, is_denied,
    is_not_found, is_sigint_exit, is_too_large, is_unknown_request, is_unsupported,
    AssignmentPatch, AttachEvent, AttachMode, BlobRef, DaemonError, DirListing, FileChunk,
    FileEntry, FileKind, FileListing, FileSearchMatch, FindFilesResult, GitFileDiffResult,
    GitFileStatus, GitLineChange, GitLineKind, GitRepoStatusResult, GithubHead, HandoffDeliverable,
    HandoffVerdict, Health, Hello, HelloAck, LinearItem, Machine, MoveFile, MovePackage, MovePlan,
    NewAssignment, NotifyKind, ReplaceFilesResult, Response, RunVerb, RuntimeMetrics, ScreenLine,
    SearchFilesResult, Segment, SessionInfo, SessionsUpdate, Status, StepPackage, StepPhase,
    StepReport, StorageEntry, StorageKind, TermColor, WatchDeltaFrame, WatchRevisions,
    BLOB_PREVIEW_BYTES, ERR_BUSY, ERR_CONFLICT, ERR_DENIED, ERR_NOT_FOUND, ERR_TOO_LARGE,
    ERR_UNSUPPORTED, ERR_UNTRUSTED, EXIT_UNKNOWN, FIND_FILES_LIMIT, GIT_DIFF_MAX_LINES,
    LIST_FILES_LIMIT, MAX_WRITE_FILE, READ_CHUNK, SEARCH_FILES_LIMIT,
};
pub use wire::{
    foreign_session_vars, is_foreign_session_var, now_rfc3339, pack_chunk, read_frame,
    read_frame_into, read_json, unpack_chunk, write_frame, write_json, FrameError, WireRequest,
    FLAG_BINARY, MAX_FRAME, MOVE_CHUNK, MOVE_CHUNK_PACKED, PROTO_VERSION, VERSION,
};
