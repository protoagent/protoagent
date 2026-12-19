//! Diff overlay state for the built-in file editor (conflict with disk or Git diff vs `HEAD`),
//! backed by the shared pure [`protoagent_ui_lib::diff_model`] types.

use protoagent_ui_lib::components::PrecomputedDiff;
pub use protoagent_ui_lib::diff_model::{
    parse_unified_diff, unified_diff_lines, DiffLine, DiffViewMode,
};

/// Active diff overlay shown inside an editor tab (conflict with disk or Git diff vs `HEAD`).
#[derive(Debug, Clone)]
pub struct DiffOverlay {
    pub title: String,
    pub precomputed: PrecomputedDiff,
    pub mode: DiffViewMode,
    pub is_conflict: bool,
    /// Inline confirmation step before executing `git checkout HEAD -- <file>`.
    pub confirm_revert: bool,
    /// Scrollable widget id used to snap back to top when switching Unified/Split mode.
    pub scroll_id: iced::widget::Id,
    /// Current vertical scroll offset (`px`) for viewport virtualization.
    pub scroll_y: f32,
    /// Current scrollable viewport height (`px`) for viewport virtualization.
    pub viewport_h: f32,
}

impl DiffOverlay {
    /// Pre-highlights `lines` once via `syntect` and builds split-view indices so `view()`
    /// renders only visible rows.
    pub fn new(
        title: String,
        lang: &'static str,
        lines: Vec<DiffLine>,
        mode: DiffViewMode,
        is_conflict: bool,
    ) -> Self {
        Self {
            title,
            precomputed: PrecomputedDiff::new(lines, lang),
            mode,
            is_conflict,
            confirm_revert: false,
            scroll_id: iced::widget::Id::unique(),
            scroll_y: 0.0,
            viewport_h: 800.0,
        }
    }
}
