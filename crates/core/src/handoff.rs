//! Cross-agent portable handoff builder with deterministic priority truncation.
//!
//! Builds a bounded handoff context from canonical [`CanonicalEnvelope`] streams while
//! stripping raw [`CanonicalEvent::ThoughtDelta`] reasoning (preserving independent review
//! isolation). Lower-priority sections are truncated or dropped first so the rendered payload
//! always fits within [`HandoffOpts::max_bytes`].

use protoagent_protocol::events::{CanonicalEnvelope, CanonicalEvent};
use protoagent_protocol::BlobRef;
use std::collections::BTreeSet;

/// Default maximum rendered size of a [`PortableHandoff`] (`16 KiB` / `~4k` tokens).
pub const DEFAULT_HANDOFF_MAX_BYTES: usize = 16 * 1024;

/// Configuration and ground-truth workspace context for [`build_handoff`].
#[derive(Debug, Clone)]
pub struct HandoffOpts {
    pub max_bytes: usize,
    pub goal: String,
    pub constraints: Vec<String>,
    pub git_status_short: Option<String>,
    pub git_diff_stat: Option<String>,
}

impl Default for HandoffOpts {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_HANDOFF_MAX_BYTES,
            goal: String::new(),
            constraints: Vec::new(),
            git_status_short: None,
            git_diff_stat: None,
        }
    }
}

/// Bounded cross-agent handoff summary ordered by priority.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortableHandoff {
    /// Priority 1: task goal and constraints.
    pub goal: String,
    pub constraints: Vec<String>,
    /// Priority 2: final assistant deliverable text (after the last tool call).
    pub deliverable: String,
    /// Priority 3: modified files plus optional git ground truth.
    pub modified_files: Vec<String>,
    pub git_status_short: Option<String>,
    pub git_diff_stat: Option<String>,
    /// Priority 4: last failing tool/test snippet.
    pub last_failure: Option<String>,
    /// Priority 5: blob pointers for large artifacts/diffs.
    pub blob_refs: Vec<BlobRef>,
    /// True when any section was trimmed or dropped to stay within `max_bytes`.
    pub truncated: bool,
}

impl PortableHandoff {
    /// Renders this handoff as compact Markdown sections.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.goal.is_empty() {
            out.push_str("## Goal\n");
            out.push_str(&self.goal);
            out.push('\n');
        }
        if !self.constraints.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## Constraints\n");
            for c in &self.constraints {
                out.push_str("- ");
                out.push_str(c);
                out.push('\n');
            }
        }
        if !self.deliverable.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## Deliverable\n");
            out.push_str(&self.deliverable);
            out.push('\n');
        }
        if !self.modified_files.is_empty()
            || self.git_status_short.is_some()
            || self.git_diff_stat.is_some()
        {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## Changes\n");
            if !self.modified_files.is_empty() {
                for f in &self.modified_files {
                    out.push_str("- ");
                    out.push_str(f);
                    out.push('\n');
                }
            }
            if let Some(status) = &self.git_status_short {
                if !status.is_empty() {
                    out.push_str(status);
                    out.push('\n');
                }
            }
            if let Some(stat) = &self.git_diff_stat {
                if !stat.is_empty() {
                    out.push_str(stat);
                    out.push('\n');
                }
            }
        }
        if let Some(failure) = &self.last_failure {
            if !failure.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str("## Last Failure\n");
                out.push_str(failure);
                out.push('\n');
            }
        }
        if !self.blob_refs.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("## Blobs\n");
            for b in &self.blob_refs {
                out.push_str(&format!("- {} ({} bytes)\n", b.sha256, b.bytes));
            }
        }
        out
    }
}

/// Extracts the final root-scope assistant deliverable text (after the last root-scope tool
/// call), stripping `ThoughtDelta` reasoning and subagent scopes.
pub fn extract_final_deliverable_text(events: &[CanonicalEnvelope]) -> String {
    let mut deliverable = String::new();
    for env in events {
        match &env.event {
            CanonicalEvent::TextDelta { text, .. } if env.scope_id.is_none() => {
                deliverable.push_str(text);
            }
            CanonicalEvent::ToolCall { .. } if env.scope_id.is_none() => {
                deliverable.clear();
            }
            _ => {}
        }
    }
    deliverable.trim().to_string()
}

/// Parses canonical `protoagent_acp_v1` JSONL log bytes, skipping non-ACP and malformed lines.
pub fn parse_canonical_log(raw: &[u8]) -> Vec<CanonicalEnvelope> {
    let text = String::from_utf8_lossy(raw);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(env) = serde_json::from_str::<CanonicalEnvelope>(trimmed) {
            if env.proto == "acp" {
                out.push(env);
            }
        }
    }
    out
}

/// Builds a [`PortableHandoff`] from canonical events, stripping raw `ThoughtDelta` reasoning
/// and enforcing `opts.max_bytes` via deterministic priority truncation (5 -> 4 -> 3 -> 2 -> 1).
pub fn build_handoff(events: &[CanonicalEnvelope], opts: &HandoffOpts) -> PortableHandoff {
    let deliverable = extract_final_deliverable_text(events);
    let mut modified: BTreeSet<String> = BTreeSet::new();
    let mut last_failure: Option<String> = None;
    let mut blob_refs: Vec<BlobRef> = Vec::new();
    let mut goal = opts.goal.trim().to_string();

    for env in events {
        match &env.event {
            // Raw internal reasoning is always stripped.
            CanonicalEvent::ThoughtDelta { .. } => {}
            CanonicalEvent::User {
                text, attachments, ..
            } => {
                if goal.is_empty() && !text.trim().is_empty() {
                    goal = text.trim().to_string();
                }
                blob_refs.extend(attachments.iter().cloned());
            }
            CanonicalEvent::ToolCall {
                kind,
                locations,
                patch,
                patch_blob,
                ..
            } => {
                let lower_kind = kind.to_ascii_lowercase();
                if patch.is_some()
                    || patch_blob.is_some()
                    || matches!(
                        lower_kind.as_str(),
                        "edit" | "write" | "delete" | "move" | "patch"
                    )
                {
                    for loc in locations {
                        if !loc.trim().is_empty() {
                            modified.insert(loc.trim().to_string());
                        }
                    }
                }
                if let Some(b) = patch_blob {
                    blob_refs.push(b.clone());
                }
            }
            CanonicalEvent::ToolUpdate {
                output,
                output_blob,
                is_error,
                patch_blob,
                ..
            } => {
                if *is_error {
                    if let Some(text) = output.as_deref().filter(|s| !s.trim().is_empty()) {
                        last_failure = Some(text.trim().to_string());
                    }
                }
                if let Some(b) = output_blob {
                    blob_refs.push(b.clone());
                }
                if let Some(b) = patch_blob {
                    blob_refs.push(b.clone());
                }
            }
            CanonicalEvent::PermissionRequest {
                patch_blob: Some(b),
                ..
            } => {
                blob_refs.push(b.clone());
            }
            CanonicalEvent::TurnEnd {
                error: Some(err), ..
            } if last_failure.is_none() && !err.trim().is_empty() => {
                last_failure = Some(err.trim().to_string());
            }
            _ => {}
        }
    }

    let git_status_short = opts
        .git_status_short
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(status) = &git_status_short {
        for line in status.lines() {
            let trimmed = line.trim();
            if let Some((_, file)) = trimmed.split_once(' ') {
                let file = file.trim();
                let dest = file.rsplit_once(" -> ").map_or(file, |(_, dst)| dst).trim();
                if !dest.is_empty() {
                    modified.insert(dest.to_string());
                }
            }
        }
    }

    let mut h = PortableHandoff {
        goal,
        constraints: opts.constraints.clone(),
        deliverable,
        modified_files: modified.into_iter().collect(),
        git_status_short,
        git_diff_stat: opts
            .git_diff_stat
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        last_failure,
        blob_refs,
        truncated: false,
    };

    enforce_max_bytes(&mut h, opts.max_bytes);
    h
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn shrink_string_field(
    h: &mut PortableHandoff,
    field: fn(&mut PortableHandoff) -> &mut String,
    max_bytes: usize,
) {
    let over = h.render().len().saturating_sub(max_bytes);
    if over == 0 {
        return;
    }
    let s = field(h);
    if s.is_empty() {
        return;
    }
    let keep = s.len().saturating_sub(over);
    let trimmed = truncate_utf8(s, keep).to_string();
    *s = trimmed;
    h.truncated = true;
}

fn enforce_max_bytes(h: &mut PortableHandoff, max_bytes: usize) {
    if h.render().len() <= max_bytes {
        return;
    }

    // Priority 5: drop blob pointers from the back first.
    while h.render().len() > max_bytes && !h.blob_refs.is_empty() {
        h.blob_refs.pop();
        h.truncated = true;
    }
    if h.render().len() <= max_bytes {
        return;
    }

    // Priority 4: truncate or drop last failure snippet.
    if h.last_failure.is_some() {
        let over = h.render().len().saturating_sub(max_bytes);
        if let Some(ref mut failure) = h.last_failure {
            if over >= failure.len() {
                h.last_failure = None;
            } else {
                let keep = failure.len().saturating_sub(over);
                *failure = truncate_utf8(failure, keep).to_string();
            }
            h.truncated = true;
        }
        if h.render().len() > max_bytes {
            h.last_failure = None;
        }
    }
    if h.render().len() <= max_bytes {
        return;
    }

    // Priority 3: trim git_diff_stat, git_status_short, and modified_files.
    if h.git_diff_stat.is_some() {
        let over = h.render().len().saturating_sub(max_bytes);
        if let Some(ref mut stat) = h.git_diff_stat {
            if over >= stat.len() {
                h.git_diff_stat = None;
            } else {
                let keep = stat.len().saturating_sub(over);
                *stat = truncate_utf8(stat, keep).to_string();
            }
            h.truncated = true;
        }
    }
    if h.render().len() > max_bytes && h.git_diff_stat.is_some() {
        h.git_diff_stat = None;
    }
    if h.render().len() > max_bytes && h.git_status_short.is_some() {
        h.git_status_short = None;
        h.truncated = true;
    }
    while h.render().len() > max_bytes && !h.modified_files.is_empty() {
        h.modified_files.pop();
        h.truncated = true;
    }
    if h.render().len() <= max_bytes {
        return;
    }

    // Priority 2: truncate deliverable.
    shrink_string_field(h, |x| &mut x.deliverable, max_bytes);
    if h.render().len() <= max_bytes {
        return;
    }

    // Priority 1: drop constraints from back, then truncate goal.
    while h.render().len() > max_bytes && !h.constraints.is_empty() {
        h.constraints.pop();
        h.truncated = true;
    }
    shrink_string_field(h, |x| &mut x.goal, max_bytes);
    if h.render().len() > max_bytes {
        h.deliverable.clear();
        h.goal.clear();
        h.truncated = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn env(event: CanonicalEvent) -> CanonicalEnvelope {
        CanonicalEnvelope::acp(1, None, event)
    }

    #[test]
    fn strips_thought_delta_and_keeps_final_deliverable() {
        let events = vec![
            env(CanonicalEvent::User {
                text: "Fix parser".into(),
                attachments: Vec::new(),
            }),
            env(CanonicalEvent::ThoughtDelta {
                text: "SECRET_INTERNAL_REASONING".into(),
                message_id: Some("t1".into()),
            }),
            env(CanonicalEvent::TextDelta {
                text: "interim chatter".into(),
                message_id: Some("m1".into()),
            }),
            env(CanonicalEvent::ToolCall {
                id: "c1".into(),
                title: "Edit file".into(),
                kind: "edit".into(),
                input: Value::Null,
                locations: vec!["src/parser.rs".into()],
                patch: Some("+fix".into()),
                patch_blob: None,
            }),
            env(CanonicalEvent::ThoughtDelta {
                text: "ANOTHER_SECRET_THOUGHT".into(),
                message_id: Some("t2".into()),
            }),
            env(CanonicalEvent::TextDelta {
                text: "Final fix applied.".into(),
                message_id: Some("m2".into()),
            }),
        ];
        let opts = HandoffOpts {
            goal: "Fix parser edge case".into(),
            constraints: vec!["no new deps".into()],
            git_status_short: Some("M src/codegen.rs".into()),
            git_diff_stat: Some("2 files changed".into()),
            max_bytes: DEFAULT_HANDOFF_MAX_BYTES,
        };
        let handoff = build_handoff(&events, &opts);
        let rendered = handoff.render();
        assert!(!rendered.contains("SECRET_INTERNAL_REASONING"));
        assert!(!rendered.contains("ANOTHER_SECRET_THOUGHT"));
        assert!(!rendered.contains("interim chatter"));
        assert!(rendered.contains("Final fix applied."));
        assert!(handoff.modified_files.contains(&"src/parser.rs".into()));
        assert!(handoff.modified_files.contains(&"src/codegen.rs".into()));
        assert!(!handoff.truncated);
    }

    #[test]
    fn enforces_max_bytes_with_priority_truncation() {
        let events = vec![
            env(CanonicalEvent::TextDelta {
                text: "Deliverable summary—keep me.".into(),
                message_id: Some("m1".into()),
            }),
            env(CanonicalEvent::ToolUpdate {
                id: "t1".into(),
                status: Some("failed".into()),
                output: Some("F".repeat(500)),
                output_blob: Some(BlobRef {
                    sha256: "a".repeat(64),
                    mime: "text/plain".into(),
                    bytes: 4096,
                    preview: "head".into(),
                }),
                is_error: true,
                patch: None,
                patch_blob: None,
            }),
        ];
        let opts = HandoffOpts {
            goal: "Important goal".into(),
            constraints: vec!["stay pure".into()],
            max_bytes: 160,
            ..HandoffOpts::default()
        };
        let handoff = build_handoff(&events, &opts);
        let rendered = handoff.render();
        assert!(handoff.truncated);
        assert!(
            rendered.len() <= 160,
            "rendered len {} > 160:\n{rendered}",
            rendered.len()
        );
        // Priority 1 & 2 preserved before priority 4 & 5.
        assert!(handoff.goal.contains("Important goal"));
        assert!(handoff.deliverable.contains("Deliverable"));
        assert!(handoff.blob_refs.is_empty());
    }

    #[test]
    fn isolates_subagent_scope_from_main_deliverable_and_parses_git_renames() {
        let events = vec![
            env(CanonicalEvent::TextDelta {
                text: "Main deliverable.".into(),
                message_id: Some("m1".into()),
            }),
            CanonicalEnvelope::acp(
                2,
                Some("sub-1".into()),
                CanonicalEvent::TextDelta {
                    text: "SUBAGENT_NOISE".into(),
                    message_id: Some("sm1".into()),
                },
            ),
            CanonicalEnvelope::acp(
                3,
                Some("sub-1".into()),
                CanonicalEvent::ToolCall {
                    id: "stc1".into(),
                    title: "Read".into(),
                    kind: "read".into(),
                    input: Value::Null,
                    locations: Vec::new(),
                    patch: None,
                    patch_blob: None,
                },
            ),
        ];
        let handoff = build_handoff(
            &events,
            &HandoffOpts {
                goal: "Check scope isolation".into(),
                git_status_short: Some("R  src/old.rs -> src/new.rs\nM  src/lib.rs".into()),
                ..HandoffOpts::default()
            },
        );
        assert_eq!(handoff.deliverable, "Main deliverable.");
        assert!(!handoff.render().contains("SUBAGENT_NOISE"));
        assert!(handoff.modified_files.contains(&"src/new.rs".into()));
        assert!(!handoff.modified_files.iter().any(|f| f.contains(" -> ")));
    }

    #[test]
    fn parse_canonical_log_and_build_from_log_skip_noise_and_respect_tiny_utf8_budget() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"not json\n{\"proto\":\"other\",\"event\":\"text_delta\"}\n");
        for env in [
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::ThoughtDelta {
                    text: "HIDDEN_REASONING".into(),
                    message_id: None,
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: "café summary 😀".repeat(20),
                    message_id: None,
                },
            ),
        ] {
            serde_json::to_writer(&mut raw, &env).unwrap();
            raw.push(b'\n');
        }
        let parsed = parse_canonical_log(&raw);
        assert_eq!(parsed.len(), 2);
        let h = build_handoff(
            &parsed,
            &HandoffOpts {
                max_bytes: 16,
                goal: "日本語のゴール".repeat(5),
                ..HandoffOpts::default()
            },
        );
        let rendered = h.render();
        assert!(rendered.len() <= 16, "rendered={} bytes", rendered.len());
        assert!(!rendered.contains("HIDDEN_REASONING"));
        assert!(h.truncated);
    }
}
