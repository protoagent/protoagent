//! Sans-I/O headless session driver trait, errors, actions, and factory.
//!
//! Drivers are pure synchronous state machines (zero I/O, zero locks, zero `tokio`).
//! The daemon's shard thread owns each driver directly and feeds stdin/stdout bytes,
//! ticks, commands, and async host replies through [`SessionDriver`].

pub mod acp;
pub mod codex_rpc;
pub mod common;
pub mod guard;

use crate::acp::{AcpProfileCfg, TurnRecoveryState};
use protoagent_protocol::agent::HeadlessTransport;
use protoagent_protocol::events::CanonicalEvent;
use protoagent_protocol::{BlobRef, PermissionDecision, SessionControl};
use serde_json::Value;
use std::path::PathBuf;
use thiserror::Error;

/// Maximum wire line length accepted by [`common::LineSplitter`] before discarding until LF.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum queued outbound prompts held inside a driver.
pub const MAX_PENDING_PROMPTS: usize = 4;
/// Maximum concurrent in-flight outbound JSON-RPC requests per driver.
pub const MAX_INFLIGHT_RPC: usize = 64;
/// Maximum turn fingerprints stored inside [`TurnRecoveryState`].
pub const MAX_TURN_FINGERPRINTS: usize = 32;

/// Initialization context passed to [`SessionDriver::on_start`].
#[derive(Debug, Clone, Default)]
pub struct StartContext {
    pub cwd: PathBuf,
    pub resume_id: Option<String>,
    /// Source thread/session id when starting a forked headless session (`thread/fork`).
    pub fork_from: Option<String>,
    /// Optional inclusive turn/message id at which to fork (`lastTurnId` in Codex `thread/fork`).
    pub fork_at: Option<String>,
    /// Per-session `BlobStore` directory containing `<sha256>` files (for `localImage` paths
    /// without driver-side disk I/O).
    pub blobs_dir: Option<PathBuf>,
    pub recovery: TurnRecoveryState,
    pub local_epoch: u64,
    pub bypass: bool,
    pub read_only_workdir: bool,
    /// MCP transports required by the pipeline step (verified after `initialize`).
    pub required_mcp_transports: Vec<String>,
    pub now_ms: u64,
}

/// Correlation identifier for an async host callback (`fs/*`, `terminal/*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostCallId(pub u64);

/// Correlation identifier for an off-shard `BlobStore` spill request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpillId(pub u64);

/// Typed driver errors returned by framing and protocol state machines.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DriverError {
    #[error("wire line exceeded {MAX_LINE_BYTES} bytes (discarding until LF)")]
    LineTooLong,
    #[error("invalid JSON-RPC frame: {reason}")]
    MalformedFrame { reason: String },
    #[error("handshake timed out after {timeout_ms} ms")]
    HandshakeTimeout { timeout_ms: u64 },
    #[error("authentication required: {message}")]
    AuthRequired { message: String },
    #[error("pending prompt queue full (cap {MAX_PENDING_PROMPTS})")]
    PromptQueueFull,
    #[error("protocol error {code}: {message}")]
    Rpc { code: i64, message: String },
}

/// Turn lifecycle transition signaled by a driver to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnSignal {
    Started,
    Ended { stop_reason: String },
}

/// Async host callback issued by a driver to the daemon.
#[derive(Debug, Clone)]
pub enum HostCall {
    FsReadTextFile {
        path: String,
        line: Option<u64>,
        limit: Option<u64>,
    },
    FsWriteTextFile {
        path: String,
        content: String,
    },
    Terminal {
        method: String,
        params: Value,
    },
}

/// Result of executing a [`HostCall`].
#[derive(Debug, Clone)]
pub enum HostCallResult {
    Ok(Value),
    Err { code: i64, message: String },
}

/// Reply delivered back to a driver via [`SessionDriver::on_host_reply`].
#[derive(Debug, Clone)]
pub enum HostReply {
    Fs { id: HostCallId, res: HostCallResult },
    Terminal { id: HostCallId, res: HostCallResult },
    BlobPersisted { spill_id: SpillId, blob: BlobRef },
    BlobFailed { spill_id: SpillId, reason: String },
}

/// Inbound command delivered to a driver from the UI/CLI/pipeline via [`SessionDriver::on_command`].
#[derive(Debug, Clone)]
pub enum DriverCommand {
    Prompt {
        text: String,
        images: Vec<BlobRef>,
    },
    Permission {
        request_id: String,
        decision: PermissionDecision,
    },
    Control {
        control: SessionControl,
    },
    Cancel,
}

/// Side effect emitted by a Sans-I/O driver for the daemon runtime to execute.
// Keep `EmitFeed::event` inline to match the plan signature and avoid per-delta heap allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum DriverAction {
    WriteStdin {
        bytes: Vec<u8>,
        is_control_reply: bool,
    },
    EmitFeed {
        scope_id: Option<String>,
        event: CanonicalEvent,
    },
    SpillBlob {
        spill_id: SpillId,
        mime: String,
        preview: String,
        bytes: Vec<u8>,
    },
    Turn(TurnSignal),
    SessionId(String),
    HostCall {
        id: HostCallId,
        req: HostCall,
    },
    CloseStdin,
}

/// Pure synchronous state machine for a headless agent transport.
pub trait SessionDriver: Send {
    fn on_start(&mut self, ctx: &StartContext, out: &mut Vec<DriverAction>);
    fn on_stdout(&mut self, chunk: &[u8], out: &mut Vec<DriverAction>);
    fn on_tick(&mut self, now_ms: u64, out: &mut Vec<DriverAction>);
    fn on_command(&mut self, cmd: DriverCommand, out: &mut Vec<DriverAction>);
    fn on_host_reply(&mut self, reply: HostReply, out: &mut Vec<DriverAction>);
    fn on_shutdown(&mut self, out: &mut Vec<DriverAction>);
}

/// Fallback driver for transports not yet implemented (`PiRpc`).
struct UnimplementedTransportDriver {
    transport: HeadlessTransport,
    notified: bool,
}

impl SessionDriver for UnimplementedTransportDriver {
    fn on_start(&mut self, _ctx: &StartContext, out: &mut Vec<DriverAction>) {
        if !self.notified {
            self.notified = true;
            out.push(DriverAction::EmitFeed {
                scope_id: None,
                event: CanonicalEvent::Notice {
                    severity: "warning".into(),
                    message: format!(
                        "transport {:?} driver is not implemented yet",
                        self.transport
                    ),
                },
            });
        }
    }

    fn on_stdout(&mut self, _chunk: &[u8], _out: &mut Vec<DriverAction>) {}
    fn on_tick(&mut self, _now_ms: u64, _out: &mut Vec<DriverAction>) {}
    fn on_command(&mut self, _cmd: DriverCommand, _out: &mut Vec<DriverAction>) {}
    fn on_host_reply(&mut self, _reply: HostReply, _out: &mut Vec<DriverAction>) {}
    fn on_shutdown(&mut self, out: &mut Vec<DriverAction>) {
        out.push(DriverAction::CloseStdin);
    }
}

/// Whether the Sans-I/O driver for `transport` implements [`StartContext::fork_from`].
pub const fn driver_supports_fork(transport: HeadlessTransport) -> bool {
    matches!(transport, HeadlessTransport::CodexAppServer)
}

/// Central driver constructor selecting the protocol family from [`HeadlessTransport`].
pub fn create_driver(transport: HeadlessTransport, cfg: &AcpProfileCfg) -> Box<dyn SessionDriver> {
    match transport {
        HeadlessTransport::Acp => Box::new(acp::AcpDriver::new(cfg.clone())),
        HeadlessTransport::CodexAppServer => {
            Box::new(codex_rpc::CodexAppServerDriver::new(cfg.clone()))
        }
        HeadlessTransport::PiRpc => Box::new(UnimplementedTransportDriver {
            transport,
            notified: false,
        }),
        HeadlessTransport::StreamJson => {
            unreachable!("stream-json uses legacy passthrough, not SessionDriver")
        }
    }
}
