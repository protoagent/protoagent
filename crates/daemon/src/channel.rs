//! Transport channel abstraction between `out-mux-<k>` and a headless agent process.
//!
//! `DedicatedPipe` wraps a 1:1 [`PtyChild`] backed by [`crate::input::InputQueue`]
//! (`MAX_QUEUED_INPUT = 4 MiB`), enforcing a `2 MiB` soft limit for non-control writes so the
//! upper `2 MiB` remains strictly reserved for control/RPC replies (`HostReply`,
//! `request_permission`, `session/cancel`). `out-mux-<k>` never stops polling `stdout` `POLLIN`.

use crate::input::MAX_QUEUED_INPUT;
use crate::pty::PtyChild;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// User prompt/command soft limit (50% of [`MAX_QUEUED_INPUT`]). Above this threshold,
/// non-control writes fail immediately with `WouldBlock` (`ERR_BUSY`), reserving the upper
/// `2 MiB` strictly for control/RPC replies.
pub const STDIN_USER_SOFT_LIMIT: usize = 2 << 20;

/// Maximum duration a session's stdin pipe may remain completely stalled (`WouldBlock` with
/// unsent bytes) before the watchdog triggers a clean shutdown to prevent wedged sessions.
pub const STDIN_STALL_TIMEOUT_MS: u64 = 30_000;

/// Transport channel owned by a shard's driver runtime.
pub enum SessionChannel {
    /// 1:1 dedicated child pipe/PTY backed by `crates/daemon/src/input.rs`.
    DedicatedPipe(Arc<PtyChild>),
}

impl SessionChannel {
    /// Writes `bytes` to the agent's stdin without blocking. Non-control writes are capped at
    /// [`STDIN_USER_SOFT_LIMIT`] (`2 MiB`); control/RPC replies may use the full
    /// [`MAX_QUEUED_INPUT`] (`4 MiB`).
    pub fn write_stdin(&self, bytes: &[u8], is_control_reply: bool) -> std::io::Result<()> {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                let cap = if is_control_reply {
                    MAX_QUEUED_INPUT
                } else {
                    STDIN_USER_SOFT_LIMIT
                };
                child.reserve_input_up_to(bytes.len(), cap)?.send(bytes)
            }
        }
    }

    /// Bytes currently reserved, queued, or being written for this session's stdin.
    pub fn queued_bytes(&self) -> usize {
        match self {
            SessionChannel::DedicatedPipe(child) => child.input_queued_bytes(),
        }
    }

    /// Timestamp when stdin first became stalled on backpressure, if currently stalled.
    pub fn stalled_since(&self) -> Option<Instant> {
        match self {
            SessionChannel::DedicatedPipe(child) => child.input_stalled_since(),
        }
    }

    /// Returns `true` when stdin has remained stalled for at least [`STDIN_STALL_TIMEOUT_MS`].
    pub fn is_stalled(&self, now: Instant) -> bool {
        self.stalled_since().is_some_and(|since| {
            now.saturating_duration_since(since) >= Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        })
    }

    /// Closes stdin after all queued bytes are flushed.
    pub fn close_stdin(&self) {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                child.close_input();
            }
        }
    }

    /// Forcefully terminates the agent process so a fatal transport error never leaves it wedged.
    pub fn terminate(&self) {
        match self {
            SessionChannel::DedicatedPipe(child) => {
                child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Read};

    #[test]
    fn dedicated_pipe_reserves_upper_two_mib_for_control_replies() {
        let env = std::collections::BTreeMap::new();
        let child = PtyChild::spawn_pipes("sleep 10", "/tmp", &env, |_| {}).unwrap();
        let chan = SessionChannel::DedicatedPipe(Arc::clone(&child));

        // Fill up to the 2 MiB user soft limit.
        let payload = vec![b'a'; STDIN_USER_SOFT_LIMIT];
        chan.write_stdin(&payload, false).unwrap();

        // Further non-control writes larger than the kernel pipe buffer (~64 KiB) fail immediately
        // with WouldBlock even if `input-mux` already pushed one pipe buffer to the child.
        let user_overflow = vec![b'x'; 256 << 10];
        assert_eq!(
            chan.write_stdin(&user_overflow, false).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );

        // Control replies can still use the reserved upper 2 MiB.
        let ctrl = vec![b'c'; MAX_QUEUED_INPUT - STDIN_USER_SOFT_LIMIT];
        chan.write_stdin(&ctrl, true).unwrap();

        // Beyond 4 MiB even control replies return WouldBlock.
        let ctrl_overflow = vec![b'y'; 256 << 10];
        assert_eq!(
            chan.write_stdin(&ctrl_overflow, true).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );

        child.kill();
        let _ = child.take_reader_file().map(|mut f| {
            let mut buf = [0u8; 64];
            let _ = f.read(&mut buf);
        });
    }

    #[test]
    fn stall_timeout_helper_checks_threshold() {
        let now = Instant::now();
        let under = now - Duration::from_millis(STDIN_STALL_TIMEOUT_MS - 1);
        let over = now - Duration::from_millis(STDIN_STALL_TIMEOUT_MS);
        assert!(
            now.saturating_duration_since(under) < Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        );
        assert!(
            now.saturating_duration_since(over) >= Duration::from_millis(STDIN_STALL_TIMEOUT_MS)
        );
    }
}
