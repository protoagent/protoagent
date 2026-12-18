//! Bounded in-flight command tracker for synchronous and backgrounded tool calls.
//!
//! Different agent transcripts report tool completions differently:
//! - FIFO-ordered clients (e.g. `agy` `run_command` → `GENERIC`) match results in submission
//!   order and may move a command to a deferred background task keyed by `task_id`.
//! - Keyed clients (e.g. Claude `tool_use_id`, Codex `call_id`) match synchronous results by
//!   call ID and may defer a running command under a secondary `task_id` or `session_id` while
//!   still allowing lookup by either the primary deferred key or the original call ID alias.
//!
//! [`CommandTracker`] models both lanes with bounded capacity so long-running sessions never
//! accumulate unbounded state and never drop active commands abruptly.

use std::collections::{HashMap, VecDeque};

/// Default maximum number of pending or deferred entries retained per lane.
pub const DEFAULT_MAX_ENTRIES: usize = 256;

/// Tracks in-flight and deferred (backgrounded) commands for a single transcript stream.
///
/// # Examples
///
/// FIFO lane with deferral (e.g. `agy`):
/// ```
/// use protoagent_core::command_tracker::CommandTracker;
///
/// let mut tracker = CommandTracker::new();
/// tracker.push_fifo("git push && gh pr create");
/// assert!(tracker.defer_fifo("task-42"));
/// assert_eq!(tracker.pending_len(), 0);
/// assert_eq!(tracker.deferred_len(), 1);
/// assert_eq!(
///     tracker.complete_deferred("task-42"),
///     Some("git push && gh pr create")
/// );
/// ```
///
/// Keyed lane with deferral and alias lookup (e.g. Claude `tool_use_id` → `task_id`):
/// ```
/// use protoagent_core::command_tracker::CommandTracker;
///
/// let mut tracker = CommandTracker::new();
/// tracker.insert("toolu_1", "gh pr create");
/// assert!(tracker.defer("toolu_1", "bg_9"));
/// assert_eq!(tracker.peek_deferred("bg_9"), Some(&"gh pr create"));
/// assert_eq!(tracker.complete_deferred("toolu_1"), Some("gh pr create"));
/// assert_eq!(tracker.deferred_len(), 0);
/// ```
#[derive(Debug, Clone)]
pub struct CommandTracker<T> {
    max_entries: usize,
    fifo: VecDeque<T>,
    by_id: HashMap<String, (u64, T)>,
    deferred: HashMap<String, (u64, T)>,
    aliases: HashMap<String, String>,
    seq: u64,
}

impl<T> Default for CommandTracker<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> CommandTracker<T> {
    /// Creates a new tracker with [`DEFAULT_MAX_ENTRIES`] capacity per lane.
    pub fn new() -> Self {
        Self::with_capacity_limit(DEFAULT_MAX_ENTRIES)
    }

    /// Creates a new tracker retaining at most `max_entries` (clamped to `>= 1`) per lane.
    pub fn with_capacity_limit(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            fifo: VecDeque::new(),
            by_id: HashMap::new(),
            deferred: HashMap::new(),
            aliases: HashMap::new(),
            seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Pushes a command onto the FIFO pending lane, evicting the oldest if at capacity.
    pub fn push_fifo(&mut self, value: T) {
        if self.fifo.len() >= self.max_entries {
            self.fifo.pop_front();
        }
        self.fifo.push_back(value);
    }

    /// Pops and returns the oldest command from the FIFO pending lane.
    pub fn complete_fifo(&mut self) -> Option<T> {
        self.fifo.pop_front()
    }

    /// Discards the oldest command from the FIFO pending lane (e.g. on tool error).
    pub fn drop_fifo(&mut self) {
        let _ = self.fifo.pop_front();
    }

    /// Moves the oldest FIFO command into the deferred lane under `task_id`.
    ///
    /// Returns `false` if the FIFO lane was empty.
    pub fn defer_fifo(&mut self, task_id: impl Into<String>) -> bool {
        let Some(value) = self.fifo.pop_front() else {
            return false;
        };
        let seq = self.next_seq();
        insert_bounded(
            &mut self.deferred,
            Some(&mut self.aliases),
            self.max_entries,
            task_id.into(),
            seq,
            value,
        );
        true
    }

    /// Inserts a command into the keyed pending lane under `call_id`.
    pub fn insert(&mut self, call_id: impl Into<String>, value: T) {
        let seq = self.next_seq();
        insert_bounded(
            &mut self.by_id,
            None,
            self.max_entries,
            call_id.into(),
            seq,
            value,
        );
    }

    /// Completes and removes a command from the keyed pending lane by `call_id`.
    pub fn complete(&mut self, call_id: &str) -> Option<T> {
        self.by_id.remove(call_id).map(|(_, v)| v)
    }

    /// Moves a command from the keyed pending lane (`call_id`) into the deferred lane
    /// (`task_id`), registering `call_id` as an alias when `call_id != task_id`.
    ///
    /// Returns `false` if `call_id` was not present in the keyed pending lane.
    pub fn defer(&mut self, call_id: &str, task_id: impl Into<String>) -> bool {
        let Some((_, value)) = self.by_id.remove(call_id) else {
            return false;
        };
        let task_id = task_id.into();
        let seq = self.next_seq();
        insert_bounded(
            &mut self.deferred,
            Some(&mut self.aliases),
            self.max_entries,
            task_id.clone(),
            seq,
            value,
        );
        if call_id != task_id {
            self.aliases.insert(call_id.to_string(), task_id);
        }
        true
    }

    /// Completes and removes a deferred command by its primary `task_id` or an alias `call_id`.
    pub fn complete_deferred(&mut self, id: &str) -> Option<T> {
        if let Some((_, v)) = self.deferred.remove(id) {
            self.aliases.retain(|_, target| target != id);
            return Some(v);
        }
        let primary = self.aliases.remove(id)?;
        self.aliases.retain(|_, target| target != &primary);
        self.deferred.remove(&primary).map(|(_, v)| v)
    }

    /// Borrows a deferred command by its primary `task_id` or an alias `call_id` without removing.
    pub fn peek_deferred(&self, id: &str) -> Option<&T> {
        if let Some((_, v)) = self.deferred.get(id) {
            return Some(v);
        }
        let primary = self.aliases.get(id)?;
        self.deferred.get(primary).map(|(_, v)| v)
    }

    /// Total number of pending (non-deferred) commands across FIFO and keyed lanes.
    pub fn pending_len(&self) -> usize {
        self.fifo.len() + self.by_id.len()
    }

    /// Number of currently deferred (backgrounded) commands.
    pub fn deferred_len(&self) -> usize {
        self.deferred.len()
    }
}

fn insert_bounded<T>(
    map: &mut HashMap<String, (u64, T)>,
    mut aliases: Option<&mut HashMap<String, String>>,
    max: usize,
    key: String,
    seq: u64,
    value: T,
) {
    if !map.contains_key(&key) && map.len() >= max {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, (s, _))| *s)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
            if let Some(ref mut al) = aliases {
                al.retain(|_, target| target != &oldest_key);
            }
        }
    }
    map.insert(key, (seq, value));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_defer_and_drop() {
        let mut t = CommandTracker::new();
        assert!(!t.defer_fifo("missing"));
        t.push_fifo("cmd1");
        t.push_fifo("cmd2");
        assert_eq!(t.pending_len(), 2);

        assert!(t.defer_fifo("task-1"));
        assert_eq!(t.pending_len(), 1);
        assert_eq!(t.deferred_len(), 1);

        t.drop_fifo();
        assert_eq!(t.pending_len(), 0);
        assert_eq!(t.complete_fifo(), None);

        assert_eq!(t.complete_deferred("task-1"), Some("cmd1"));
        assert_eq!(t.deferred_len(), 0);
    }

    #[test]
    fn keyed_defer_alias_and_peek() {
        let mut t = CommandTracker::new();
        assert!(!t.defer("missing", "t1"));

        t.insert("call-1", "gh pr create");
        t.insert("call-2", "cargo test");
        assert_eq!(t.complete("call-2"), Some("cargo test"));

        assert!(t.defer("call-1", "bg-1"));
        assert_eq!(t.pending_len(), 0);
        assert_eq!(t.deferred_len(), 1);
        assert_eq!(t.peek_deferred("bg-1"), Some(&"gh pr create"));
        assert_eq!(t.peek_deferred("call-1"), Some(&"gh pr create"));

        assert_eq!(t.complete_deferred("call-1"), Some("gh pr create"));
        assert_eq!(t.peek_deferred("bg-1"), None);
        assert_eq!(t.deferred_len(), 0);
    }

    #[test]
    fn bounded_eviction_removes_oldest_and_its_aliases() {
        let mut t = CommandTracker::with_capacity_limit(2);
        t.insert("c1", "one");
        assert!(t.defer("c1", "t1"));
        t.insert("c2", "two");
        assert!(t.defer("c2", "t2"));
        t.insert("c3", "three");
        assert!(t.defer("c3", "t3"));

        assert_eq!(t.deferred_len(), 2);
        assert_eq!(t.peek_deferred("t1"), None);
        assert_eq!(t.peek_deferred("c1"), None);
        assert_eq!(t.peek_deferred("t2"), Some(&"two"));
        assert_eq!(t.peek_deferred("t3"), Some(&"three"));
    }
}
