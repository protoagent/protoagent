//! Diff overlay state for the built-in file editor (conflict with disk or Git diff vs `HEAD`),
//! backed by the shared pure [`protoagent_ui_lib::diff_model`] types.

pub use protoagent_ui_lib::diff_model::{
    parse_unified_diff, unified_diff_lines, DiffLine, DiffViewMode,
};

/// Active diff overlay shown inside an editor tab (conflict with disk or Git diff vs `HEAD`).
#[derive(Debug, Clone)]
pub struct DiffOverlay {
    pub title: String,
    pub lang: &'static str,
    pub lines: Vec<DiffLine>,
    pub mode: DiffViewMode,
    pub is_conflict: bool,
    /// Inline confirmation step before executing `git checkout HEAD -- <file>`.
    pub confirm_revert: bool,
}
