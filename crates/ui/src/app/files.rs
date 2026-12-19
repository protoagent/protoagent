//! File browser orchestration: daemon `ListFiles` / `ReadFile` tasks, its workspace tab,
//! clipboard / OS open actions, bounded thumbnail LRU cache, and `FileDrag` to session panes.

use crate::workspace::At;
use crate::*;
use iced::widget::image::Handle as ImageHandle;
use protoagent_protocol::{FileListing, LIST_FILES_LIMIT};
use protoagent_ui_lib::files_model::{
    is_image_ext, FileBrowserModel, FilesError, LoadGen, SelectMode, SortBy, ViewMode,
};
use std::collections::{HashMap, HashSet, VecDeque};

/// Minimum cursor travel (logical pixels) before a press promotes into an active file drag.
const DRAG_THRESHOLD_PX: f32 = 6.0;
/// Maximum double-click interval (ms) to open a file or enter a directory.
const DOUBLE_CLICK_MS: u128 = 420;
/// Maximum decoded thumbnail bytes retained in memory.
const MAX_THUMB_BYTES: usize = 32 * 1024 * 1024;
/// Maximum source file size read for automatic grid thumbnails (keeps SSH tunnels fast).
const MAX_FILE_FOR_THUMB: u64 = 2 * 1024 * 1024;
/// Maximum concurrent thumbnail loads in flight.
const MAX_THUMB_IN_FLIGHT: usize = 4;
/// Maximum bytes read for an inline text preview in Columns mode.
const MAX_TEXT_PREVIEW_BYTES: u32 = 16 * 1024;
/// Maximum lines displayed in the inline text preview.
const MAX_TEXT_PREVIEW_LINES: usize = 24;

mod diff;
mod editor;
mod handler;
mod helpers;
mod lsp;
mod state;
mod validate;
pub use diff::*;
pub use editor::*;
pub use lsp::LspSubHandle;
pub use state::*;
pub use validate::can_format_config;

#[cfg(test)]
mod tests;
