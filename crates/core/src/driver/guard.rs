//! TDD-safe semantic loop detection and turn-error classification for headless drivers.
//!
//! Pure synchronous module (zero `tokio`, zero locks, zero I/O). Tracks a bounded 16-call
//! sliding window keyed by `(tool_kind, input_hash_64, error_output_hash_64)` so identical
//! failing loops trigger soft steering (or notices when `can_steer == false`) and hard aborts,
//! while healthy TDD cycles (`cargo test` → successful `Edit`/`Write` → `cargo test`) reset the
//! failure window.

pub use protoagent_protocol::events::TurnErrorKind;
use std::collections::VecDeque;

/// Default sliding-window size for repeated failure tracking.
pub const DEFAULT_LOOP_WINDOW: usize = 16;
/// Default repeated identical-error count triggering a soft steer / notice.
pub const DEFAULT_SOFT_REPEAT: usize = 3;
/// Default repeated identical-error count triggering a hard abort.
pub const DEFAULT_HARD_REPEAT: usize = 4;
/// Default maximum tool calls permitted within one turn before hard abort.
///
/// Set to 400 so legitimate workspace-wide refactors and lint sweeps can finish in a single turn
/// while keeping a monotonic backstop alongside repeated-error detection (`window_size = 16`,
/// `soft_repeat = 3`, `hard_repeat = 4`) and run-level `max_usd` / `max_minutes` limits.
pub const DEFAULT_MAX_TOOL_CALLS: usize = 400;
/// Maximum normalized error bytes hashed into `error_output_hash_64`.
const ERROR_HASH_PREFIX_BYTES: usize = 512;

/// Outcome returned by [`LoopDetector::record_tool_outcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopVerdict {
    Continue,
    SoftSteer {
        repeat_count: usize,
        message: String,
    },
    SoftNotice {
        repeat_count: usize,
        message: String,
    },
    HardAbort {
        kind: TurnErrorKind,
        reason: String,
    },
}

/// Configurable thresholds for [`LoopDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopDetectorConfig {
    pub window_size: usize,
    pub soft_repeat: usize,
    pub hard_repeat: usize,
    pub max_tool_calls: usize,
}

impl Default for LoopDetectorConfig {
    fn default() -> Self {
        Self {
            window_size: DEFAULT_LOOP_WINDOW,
            soft_repeat: DEFAULT_SOFT_REPEAT,
            hard_repeat: DEFAULT_HARD_REPEAT,
            max_tool_calls: DEFAULT_MAX_TOOL_CALLS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ErrorKey {
    tool_kind: String,
    input_hash: u64,
    error_output_hash: u64,
}

/// Bounded TDD-safe loop detector owned by a single driver or daemon shard.
#[derive(Debug, Clone)]
pub struct LoopDetector {
    cfg: LoopDetectorConfig,
    window: VecDeque<Option<ErrorKey>>,
    tool_calls_in_turn: usize,
}

impl Default for LoopDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopDetector {
    pub fn new() -> Self {
        Self::with_config(LoopDetectorConfig::default())
    }

    pub fn with_config(cfg: LoopDetectorConfig) -> Self {
        Self {
            cfg,
            window: VecDeque::with_capacity(cfg.window_size),
            tool_calls_in_turn: 0,
        }
    }

    /// Resets per-turn counters and the failure window at the start of a new turn.
    pub fn on_turn_start(&mut self) {
        self.window.clear();
        self.tool_calls_in_turn = 0;
    }

    /// Number of tool calls recorded in the current turn.
    pub fn tool_calls_in_turn(&self) -> usize {
        self.tool_calls_in_turn
    }

    /// Records a completed tool outcome and returns whether to continue, steer, notify, or abort.
    pub fn record_tool_outcome(
        &mut self,
        tool_kind: &str,
        normalized_input: &str,
        is_error: bool,
        error_output: &str,
        can_steer: bool,
    ) -> LoopVerdict {
        self.tool_calls_in_turn = self.tool_calls_in_turn.saturating_add(1);
        if self.tool_calls_in_turn >= self.cfg.max_tool_calls {
            return LoopVerdict::HardAbort {
                kind: TurnErrorKind::LoopAborted,
                reason: format!(
                    "reached turn tool-call cap ({}/{})",
                    self.tool_calls_in_turn, self.cfg.max_tool_calls
                ),
            };
        }

        let norm_kind = tool_kind.trim().to_ascii_lowercase();
        if !is_error {
            if is_mutating_edit_kind(&norm_kind) {
                self.window.clear();
            } else {
                self.push_window(None);
            }
            return LoopVerdict::Continue;
        }

        let key = ErrorKey {
            tool_kind: norm_kind,
            input_hash: fnv1a_64_normalized(normalized_input, usize::MAX),
            error_output_hash: fnv1a_64_normalized(error_output, ERROR_HASH_PREFIX_BYTES),
        };
        self.push_window(Some(key.clone()));

        let repeat_count = self
            .window
            .iter()
            .filter(|entry| entry.as_ref() == Some(&key))
            .count();

        if repeat_count >= self.cfg.hard_repeat {
            LoopVerdict::HardAbort {
                kind: TurnErrorKind::LoopAborted,
                reason: format!(
                    "identical `{}` failure repeated {repeat_count} times in last {} calls",
                    key.tool_kind, self.cfg.window_size
                ),
            }
        } else if repeat_count >= self.cfg.soft_repeat {
            let message = format!(
                "detected {repeat_count} identical `{}` failures; adjust approach before retry",
                key.tool_kind
            );
            if can_steer {
                LoopVerdict::SoftSteer {
                    repeat_count,
                    message,
                }
            } else {
                LoopVerdict::SoftNotice {
                    repeat_count,
                    message,
                }
            }
        } else {
            LoopVerdict::Continue
        }
    }

    fn push_window(&mut self, entry: Option<ErrorKey>) {
        if self.cfg.window_size == 0 {
            return;
        }
        while self.window.len() >= self.cfg.window_size {
            self.window.pop_front();
        }
        self.window.push_back(entry);
    }
}

fn is_mutating_edit_kind(kind: &str) -> bool {
    matches!(
        kind,
        "edit"
            | "multiedit"
            | "notebookedit"
            | "write"
            | "write_file"
            | "replace"
            | "patch"
            | "apply_patch"
            | "str_replace"
            | "delete"
            | "move"
    )
}

/// Deterministic FNV-1a 64-bit hash over whitespace-normalized, lowercased text capped at
/// `max_bytes`.
fn fnv1a_64_normalized(text: &str, max_bytes: usize) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut written = 0usize;
    for tok in text.split_whitespace() {
        for b in tok.bytes() {
            if written >= max_bytes {
                return hash;
            }
            hash ^= u64::from(b.to_ascii_lowercase());
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            written += 1;
        }
        if written >= max_bytes {
            return hash;
        }
        hash ^= u64::from(b' ');
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        written += 1;
    }
    hash
}

/// Classifies a JSON-RPC error code, error message, and optional turn `stop_reason` into a
/// machine-readable [`TurnErrorKind`].
pub fn classify_turn_error(
    code: Option<i64>,
    message: &str,
    stop_reason: Option<&str>,
) -> TurnErrorKind {
    let lower = message.to_ascii_lowercase();
    let stop = stop_reason.unwrap_or("").to_ascii_lowercase();

    if stop == "cancelled" || stop == "canceled" || lower.contains("cancelled by user") {
        return TurnErrorKind::Cancelled;
    }
    if stop == "loop_aborted" || lower.contains("loop aborted") {
        return TurnErrorKind::LoopAborted;
    }
    if code == Some(429)
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return TurnErrorKind::RateLimit {
            retry_after_ms: parse_retry_after_ms(&lower),
        };
    }
    if stop == "budget_exceeded"
        || lower.contains("budget exceeded")
        || lower.contains("max_usd")
        || lower.contains("quota exceeded")
    {
        return TurnErrorKind::BudgetExceeded;
    }
    if code == Some(-32000)
        || (code == Some(-32603)
            && (lower.contains("goose_provider") || lower.contains("failed to resolve provider")))
        || lower.contains("authentication required")
        || lower.contains("unauthorized")
        || lower.contains("sign in to")
        || lower.contains("login required")
        || lower.contains("not logged in")
        || lower.contains("invalid api key")
    {
        return TurnErrorKind::Auth;
    }
    if code == Some(503)
        || code == Some(529)
        || lower.contains("overloaded")
        || lower.contains("service unavailable")
        || lower.contains("at capacity")
        || lower.contains("over capacity")
        || lower.contains("server capacity")
        || lower.contains("model capacity")
    {
        return TurnErrorKind::ProviderOverloaded;
    }
    if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("context_length_exceeded")
        || lower.contains("token limit")
        || lower.contains("prompt is too long")
        || lower.contains("maximum context")
    {
        return TurnErrorKind::ContextOverflow;
    }
    if matches!(code, Some(-32700 | -32600 | -32601 | -32602))
        || lower.contains("protocol error")
        || lower.contains("malformed frame")
    {
        return TurnErrorKind::ProtocolFatal;
    }
    TurnErrorKind::ToolFailure
}

fn parse_retry_after_ms(lower: &str) -> Option<u64> {
    let idx = lower
        .find("retry after")
        .or_else(|| lower.find("retry-after"))?;
    let rest = &lower[idx..];
    let num_start = rest.find(|c: char| c.is_ascii_digit())?;
    let tail = &rest[num_start..];
    let whole_digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    let whole: u64 = whole_digits.parse().ok()?;
    let mut after_num = &tail[whole_digits.len()..];
    let frac_digits = if let Some(after_dot) = after_num.strip_prefix('.') {
        let frac: String = after_dot
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        after_num = &after_dot[frac.len()..];
        frac
    } else {
        String::new()
    };
    let unit_tail = after_num.trim_start();
    if unit_tail.starts_with("ms") {
        let has_nonzero_frac = frac_digits.bytes().any(|b| b != b'0');
        Some(whole.saturating_add(u64::from(has_nonzero_frac)))
    } else {
        // Exact decimal conversion to milliseconds, rounding up so we never wait less than asked.
        let mut frac_ms = 0u64;
        for (i, b) in frac_digits.bytes().take(3).enumerate() {
            let weight = match i {
                0 => 100,
                1 => 10,
                _ => 1,
            };
            frac_ms += u64::from(b - b'0') * weight;
        }
        let round_up = frac_digits.len() > 3 && frac_digits.bytes().skip(3).any(|b| b != b'0');
        Some(
            whole
                .saturating_mul(1000)
                .saturating_add(frac_ms)
                .saturating_add(u64::from(round_up)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_errors_trigger_soft_steer_notice_and_hard_abort() {
        let mut d = LoopDetector::new();
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "E0425 missing", true),
            LoopVerdict::Continue
        );
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "E0425 missing", true),
            LoopVerdict::Continue
        );
        assert!(matches!(
            d.record_tool_outcome("execute", "cargo test", true, "E0425 missing", true),
            LoopVerdict::SoftSteer {
                repeat_count: 3,
                ..
            }
        ));
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "E0425 missing", true),
            LoopVerdict::HardAbort {
                kind: TurnErrorKind::LoopAborted,
                reason: "identical `execute` failure repeated 4 times in last 16 calls".into(),
            }
        );

        let mut no_steer = LoopDetector::new();
        for _ in 0..2 {
            assert_eq!(
                no_steer.record_tool_outcome("execute", "cargo test", true, "boom", false),
                LoopVerdict::Continue
            );
        }
        assert!(matches!(
            no_steer.record_tool_outcome("execute", "cargo test", true, "boom", false),
            LoopVerdict::SoftNotice {
                repeat_count: 3,
                ..
            }
        ));
    }

    #[test]
    fn edit_write_resets_window_and_distinct_errors_do_not_trip() {
        let mut d = LoopDetector::new();
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "err A", true),
            LoopVerdict::Continue
        );
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "err A", true),
            LoopVerdict::Continue
        );
        // Healthy TDD edit resets failure history.
        assert_eq!(
            d.record_tool_outcome("Edit", "src/lib.rs", false, "", true),
            LoopVerdict::Continue
        );
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "err A", true),
            LoopVerdict::Continue
        );
        // Different error output hash does not count as identical repeat.
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "err B", true),
            LoopVerdict::Continue
        );
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "err C", true),
            LoopVerdict::Continue
        );
    }

    #[test]
    fn sliding_window_evicts_old_failures_and_caps_total_calls() {
        let mut d = LoopDetector::new();
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "same err", true),
            LoopVerdict::Continue
        );
        // 16 unrelated successful reads evict the old failure.
        for i in 0..16 {
            assert_eq!(
                d.record_tool_outcome("read", &format!("f{i}"), false, "", true),
                LoopVerdict::Continue
            );
        }
        assert_eq!(
            d.record_tool_outcome("execute", "cargo test", true, "same err", true),
            LoopVerdict::Continue
        );

        let mut cap = LoopDetector::new();
        for i in 0..(DEFAULT_MAX_TOOL_CALLS - 1) {
            assert_eq!(
                cap.record_tool_outcome("read", &format!("file-{i}"), false, "", true),
                LoopVerdict::Continue
            );
        }
        assert!(matches!(
            cap.record_tool_outcome(
                "read",
                &format!("file-{}", DEFAULT_MAX_TOOL_CALLS - 1),
                false,
                "",
                true
            ),
            LoopVerdict::HardAbort {
                kind: TurnErrorKind::LoopAborted,
                ..
            }
        ));
    }

    #[test]
    fn classify_turn_error_covers_all_taxonomies() {
        assert_eq!(
            classify_turn_error(
                Some(-32603),
                "Failed to resolve provider: GOOSE_PROVIDER",
                None
            ),
            TurnErrorKind::Auth
        );
        assert_eq!(
            classify_turn_error(Some(-32000), "Sign in to Mistral to continue.", None),
            TurnErrorKind::Auth
        );
        assert_eq!(
            classify_turn_error(Some(429), "Rate limit exceeded; retry after 5s", None),
            TurnErrorKind::RateLimit {
                retry_after_ms: Some(5000)
            }
        );
        assert_eq!(
            classify_turn_error(Some(529), "Provider overloaded", None),
            TurnErrorKind::ProviderOverloaded
        );
        assert_eq!(
            classify_turn_error(None, "prompt is too long: context window full", None),
            TurnErrorKind::ContextOverflow
        );
        assert_eq!(
            classify_turn_error(None, "stop", Some("cancelled")),
            TurnErrorKind::Cancelled
        );
        assert_eq!(
            classify_turn_error(None, "max_usd budget exceeded", None),
            TurnErrorKind::BudgetExceeded
        );
        assert_eq!(
            classify_turn_error(Some(-32601), "Method not found", None),
            TurnErrorKind::ProtocolFatal
        );
        assert_eq!(
            classify_turn_error(None, "command exited with 1", None),
            TurnErrorKind::ToolFailure
        );
        assert_eq!(
            classify_turn_error(None, "429 Too Many Requests: quota exceeded", None),
            TurnErrorKind::RateLimit {
                retry_after_ms: None
            }
        );
        assert_eq!(
            classify_turn_error(None, "disk capacity exhausted", None),
            TurnErrorKind::ToolFailure
        );
        assert_eq!(
            classify_turn_error(Some(429), "retry after 1.5s", None),
            TurnErrorKind::RateLimit {
                retry_after_ms: Some(1500)
            }
        );
        assert_eq!(
            classify_turn_error(Some(429), "retry after 1.5001s", None),
            TurnErrorKind::RateLimit {
                retry_after_ms: Some(1501)
            }
        );
    }
}
