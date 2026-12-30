//! Shared Sans-I/O protocol primitives reused by ACP, Codex App Server, and Pi RPC drivers.

use crate::driver::{DriverError, MAX_INFLIGHT_RPC, MAX_LINE_BYTES};
use protoagent_protocol::events::CanonicalEvent;
use protoagent_protocol::BLOB_PREVIEW_BYTES;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Capacity shrink target for [`LineSplitter`] after processing a frame larger than
/// [`LINE_SHRINK_TRIGGER`].
pub const LINE_SHRINK_TARGET: usize = 16 * 1024;
/// Frame size threshold above which [`LineSplitter`] shrinks its internal buffer back down.
pub const LINE_SHRINK_TRIGGER: usize = 64 * 1024;
/// Maximum inline payload byte length before spilling to the off-shard `BlobStore`.
pub const BLOB_INLINE_LIMIT: usize = 256 * 1024;

/// Result emitted by [`LineSplitter::push`] for each complete line or overflow transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitEvent {
    Line(String),
    Error(DriverError),
}

/// Strict LF-only line framer with overflow recovery (`DiscardUntilNewline`) and heap shrinking.
///
/// Splits strictly on `b'\n'` (never `U+2028`/`U+2029`), preserves split UTF-8 sequences across
/// arbitrary chunk boundaries, and drops oversized lines until the next `b'\n'` without poisoning
/// subsequent frames.
pub struct LineSplitter {
    buf: Vec<u8>,
    max_line_bytes: usize,
    discarding: bool,
}

impl Default for LineSplitter {
    fn default() -> Self {
        Self::new(MAX_LINE_BYTES)
    }
}

impl LineSplitter {
    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_line_bytes,
            discarding: false,
        }
    }

    /// Returns whether the splitter is currently discarding bytes after an oversized line.
    pub fn is_discarding(&self) -> bool {
        self.discarding
    }

    /// Current allocated capacity of the internal line buffer (useful for memory diagnostics).
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Feeds raw stdout bytes and appends completed lines or overflow errors to `out`.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<SplitEvent>) {
        let mut rest = chunk;
        while !rest.is_empty() {
            if self.discarding {
                if let Some(pos) = rest.iter().position(|&b| b == b'\n') {
                    self.discarding = false;
                    rest = &rest[pos + 1..];
                } else {
                    return;
                }
            }

            if let Some(pos) = rest.iter().position(|&b| b == b'\n') {
                let piece = &rest[..pos];
                let total_len = self.buf.len().saturating_add(piece.len());
                if total_len > self.max_line_bytes {
                    self.buf.clear();
                    self.buf.shrink_to(LINE_SHRINK_TARGET);
                    out.push(SplitEvent::Error(DriverError::LineTooLong));
                    rest = &rest[pos + 1..];
                    continue;
                }
                self.buf.extend_from_slice(piece);
                let frame_len = self.buf.len();
                let mut line = String::from_utf8_lossy(&self.buf).into_owned();
                if line.ends_with('\r') {
                    line.pop();
                }
                self.buf.clear();
                if frame_len > LINE_SHRINK_TRIGGER {
                    self.buf.shrink_to(LINE_SHRINK_TARGET);
                }
                out.push(SplitEvent::Line(line));
                rest = &rest[pos + 1..];
            } else {
                let total_len = self.buf.len().saturating_add(rest.len());
                if total_len > self.max_line_bytes {
                    self.buf.clear();
                    self.buf.shrink_to(LINE_SHRINK_TARGET);
                    self.discarding = true;
                    out.push(SplitEvent::Error(DriverError::LineTooLong));
                    return;
                }
                self.buf.extend_from_slice(rest);
                return;
            }
        }
    }
}

struct InflightRpc<T> {
    started_ms: u64,
    timeout_ms: u64,
    meta: T,
}

/// Bounded outbound JSON-RPC correlation table with deterministic timestamp timeout scanning.
pub struct RpcCorrelationTable<T> {
    next_id: u64,
    cap: usize,
    inflight: HashMap<u64, InflightRpc<T>>,
}

impl<T> Default for RpcCorrelationTable<T> {
    fn default() -> Self {
        Self::new(MAX_INFLIGHT_RPC)
    }
}

impl<T> RpcCorrelationTable<T> {
    pub fn new(cap: usize) -> Self {
        Self {
            next_id: 1,
            cap,
            inflight: HashMap::new(),
        }
    }

    /// Allocates an RPC id and records `meta`, returning `None` if at capacity.
    pub fn insert(&mut self, now_ms: u64, timeout_ms: u64, meta: T) -> Option<u64> {
        if self.inflight.len() >= self.cap {
            return None;
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.inflight.insert(
            id,
            InflightRpc {
                started_ms: now_ms,
                timeout_ms,
                meta,
            },
        );
        Some(id)
    }

    /// Removes and returns the metadata associated with `id`.
    pub fn take(&mut self, id: u64) -> Option<T> {
        self.inflight.remove(&id).map(|entry| entry.meta)
    }

    pub fn len(&self) -> usize {
        self.inflight.len()
    }

    pub fn is_empty(&self) -> bool {
        self.inflight.is_empty()
    }

    /// Removes and returns all entries whose `timeout_ms` elapsed as of `now_ms`.
    pub fn drain_expired(&mut self, now_ms: u64) -> Vec<(u64, T)> {
        let expired: Vec<u64> = self
            .inflight
            .iter()
            .filter(|(_, e)| {
                e.timeout_ms > 0 && now_ms.saturating_sub(e.started_ms) >= e.timeout_ms
            })
            .map(|(id, _)| *id)
            .collect();
        expired
            .into_iter()
            .filter_map(|id| self.inflight.remove(&id).map(|e| (id, e.meta)))
            .collect()
    }
}

/// Coalesces adjacent `TextDelta` or `ThoughtDelta` events sharing `(scope_id, message_id)`.
#[derive(Debug, Default)]
pub struct DeltaCoalescer {
    pending: Option<(Option<String>, CanonicalEvent)>,
}

impl DeltaCoalescer {
    /// Pushes an event, returning any completed event(s) that could not merge with it.
    pub fn push(
        &mut self,
        scope_id: Option<String>,
        event: CanonicalEvent,
        out: &mut Vec<(Option<String>, CanonicalEvent)>,
    ) {
        if let Some((ref p_scope, ref mut p_event)) = self.pending {
            if *p_scope == scope_id {
                match (p_event, &event) {
                    (
                        CanonicalEvent::TextDelta {
                            text: dst,
                            message_id: dst_id,
                        },
                        CanonicalEvent::TextDelta {
                            text: src,
                            message_id: src_id,
                        },
                    ) if dst_id == src_id => {
                        dst.push_str(src);
                        return;
                    }
                    (
                        CanonicalEvent::ThoughtDelta {
                            text: dst,
                            message_id: dst_id,
                        },
                        CanonicalEvent::ThoughtDelta {
                            text: src,
                            message_id: src_id,
                        },
                    ) if dst_id == src_id => {
                        dst.push_str(src);
                        return;
                    }
                    _ => {}
                }
            }
        }

        if let Some(prev) = self.pending.take() {
            out.push(prev);
        }

        if matches!(
            event,
            CanonicalEvent::TextDelta { .. } | CanonicalEvent::ThoughtDelta { .. }
        ) {
            self.pending = Some((scope_id, event));
        } else {
            out.push((scope_id, event));
        }
    }

    /// Flushes any buffered delta event at the end of a read burst.
    pub fn flush(&mut self, out: &mut Vec<(Option<String>, CanonicalEvent)>) {
        if let Some(prev) = self.pending.take() {
            out.push(prev);
        }
    }
}

/// Computes deterministic 128-bit truncated SHA-256 turn fingerprints for `session/load`
/// replay reconciliation.
pub struct TurnFingerprinter;

impl TurnFingerprinter {
    pub fn fingerprint(turn_idx: u64, role: &str, text: &str, tool_call_ids: &[&str]) -> [u8; 16] {
        let mut sorted: Vec<&str> = tool_call_ids.to_vec();
        sorted.sort_unstable();

        let mut hasher = Sha256::new();
        hasher.update(turn_idx.to_le_bytes());
        hasher.update([0u8]);
        hasher.update(role.as_bytes());
        hasher.update([0u8]);
        for tok in text.split_whitespace() {
            hasher.update(tok.as_bytes());
            hasher.update(*b" ");
        }
        hasher.update([0u8]);
        for id in sorted {
            hasher.update(id.as_bytes());
            hasher.update([0x1fu8]);
        }
        let digest = hasher.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        out
    }
}

/// Policy deciding whether a payload stays inline or spills off-shard to `BlobStore`.
#[derive(Debug, Clone, Copy)]
pub struct BlobSpillPolicy {
    pub inline_limit: usize,
    pub preview_bytes: usize,
}

impl Default for BlobSpillPolicy {
    fn default() -> Self {
        Self {
            inline_limit: BLOB_INLINE_LIMIT,
            preview_bytes: BLOB_PREVIEW_BYTES,
        }
    }
}

impl BlobSpillPolicy {
    /// Returns `true` when `len` exceeds [`Self::inline_limit`] and should be spilled.
    pub fn should_spill(&self, len: usize) -> bool {
        len > self.inline_limit
    }

    /// Truncates `text` to at most `self.preview_bytes` on a UTF-8 character boundary.
    pub fn make_preview(&self, text: &str) -> String {
        if text.len() <= self.preview_bytes {
            return text.to_string();
        }
        let mut end = self.preview_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_splitter_handles_split_utf8_and_lf_only() {
        let mut s = LineSplitter::default();
        let mut out = Vec::new();
        let msg = "a\u{2028}b—ok\n";
        let bytes = msg.as_bytes();
        // Split right inside the em-dash UTF-8 bytes.
        let split = bytes.len() - 4;
        s.push(&bytes[..split], &mut out);
        assert!(out.is_empty());
        s.push(&bytes[split..], &mut out);
        assert_eq!(out, vec![SplitEvent::Line("a\u{2028}b—ok".into())]);
    }

    #[test]
    fn line_splitter_discards_oversized_and_shrinks_buffer() {
        let max = 128 * 1024;
        let mut s = LineSplitter::new(max);
        let mut out = Vec::new();

        // Oversized line split across two chunks enters DiscardUntilNewline and recovers cleanly.
        let big = vec![b'x'; max + 10];
        s.push(&big, &mut out);
        assert!(s.is_discarding());
        assert_eq!(out, vec![SplitEvent::Error(DriverError::LineTooLong)]);
        out.clear();
        s.push(b"still-big\nnext\n", &mut out);
        assert!(!s.is_discarding());
        assert_eq!(out, vec![SplitEvent::Line("next".into())]);
        out.clear();

        // Large valid frame (> 64 KiB) triggers shrink_to(16 KiB).
        let medium = vec![b'y'; 96 * 1024];
        s.push(&medium, &mut out);
        s.push(b"\n", &mut out);
        assert_eq!(out.len(), 1);
        assert!(
            s.capacity() <= LINE_SHRINK_TARGET,
            "expected capacity <= {LINE_SHRINK_TARGET}, got {}",
            s.capacity()
        );
    }

    #[test]
    fn rpc_correlation_table_bounds_and_expires() {
        let mut tbl = RpcCorrelationTable::new(2);
        let id1 = tbl.insert(100, 50, "a").expect("first insert");
        let id2 = tbl.insert(120, 100, "b").expect("second insert");
        assert!(tbl.insert(125, 100, "c").is_none(), "must enforce cap");

        assert_eq!(tbl.drain_expired(149), vec![]);
        assert_eq!(tbl.drain_expired(150), vec![(id1, "a")]);
        assert_eq!(tbl.take(id2), Some("b"));
        assert!(tbl.is_empty());
    }

    #[test]
    fn delta_coalescer_merges_matching_and_flushes_on_boundary() {
        let mut c = DeltaCoalescer::default();
        let mut out = Vec::new();
        c.push(
            None,
            CanonicalEvent::TextDelta {
                text: "hel".into(),
                message_id: Some("m1".into()),
            },
            &mut out,
        );
        c.push(
            None,
            CanonicalEvent::TextDelta {
                text: "lo".into(),
                message_id: Some("m1".into()),
            },
            &mut out,
        );
        assert!(out.is_empty());
        c.push(
            Some("sub-1".into()),
            CanonicalEvent::TextDelta {
                text: "child".into(),
                message_id: Some("m1".into()),
            },
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(matches!(
            &out[0],
            (None, CanonicalEvent::TextDelta { text, .. }) if text == "hello"
        ));
        c.flush(&mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(
            &out[1],
            (Some(s), CanonicalEvent::TextDelta { text, .. }) if s == "sub-1" && text == "child"
        ));
    }

    #[test]
    fn turn_fingerprinter_normalizes_whitespace_and_tool_order() {
        let a = TurnFingerprinter::fingerprint(1, "assistant", "hello   world", &["t2", "t1"]);
        let b = TurnFingerprinter::fingerprint(1, "assistant", "hello world", &["t1", "t2"]);
        let c = TurnFingerprinter::fingerprint(2, "assistant", "hello world", &["t1", "t2"]);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn blob_spill_policy_utf8_safe_preview() {
        let policy = BlobSpillPolicy {
            inline_limit: 16,
            preview_bytes: 5,
        };
        assert!(!policy.should_spill(16));
        assert!(policy.should_spill(17));
        // "ab—" is 5 bytes (1 + 1 + 3); "a—c" is 5 bytes (1 + 3 + 1).
        assert_eq!(policy.make_preview("ab—cd"), "ab—");
        assert_eq!(policy.make_preview("a—cd"), "a—c");
        let p4 = BlobSpillPolicy {
            inline_limit: 16,
            preview_bytes: 3,
        };
        assert_eq!(p4.make_preview("a—cd"), "a");
    }
}
