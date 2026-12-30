//! B4 components (docs/ui/SYSTEM.md §4): StateMark, StateWord, SessionRow, PrRow, Row,
//! StateBlock, Banner and the small parts they share. They read `theme` tokens only, take
//! view-model structs (`SessionView`, `PrView`) and are generic over the message type.

mod blocks;
pub mod diff;
mod fleet;
pub mod markdown;
mod pipeline;
mod pr;
mod primitives;
mod session_row;
mod state;
mod text;

pub use blocks::*;
pub use diff::{
    view_diff, view_diff_with, view_diff_with_renderer, view_markdown_diff,
    view_markdown_diff_with, view_precomputed_diff, view_precomputed_diff_interactive,
    view_precomputed_diff_with_renderer, DiffRenderOpts, PrecomputedDiff, PrecomputedLine,
    SplitIndex,
};
pub use fleet::*;
pub use markdown::{view_markdown, view_markdown_blocks, MdDoc, MdHeading, MdImage};
pub use pipeline::*;
pub use pr::*;
pub use primitives::*;
pub use session_row::*;
pub use state::*;
pub use text::*;

thread_local! {
    static CONTENT_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Active per-tab content scale factor (`1.0` by default).
pub fn content_scale() -> f32 {
    CONTENT_SCALE.with(std::cell::Cell::get)
}

/// Runs `f` with [`content_scale`] temporarily set to `scale`, restoring the previous value
/// on return or unwind.
pub fn with_content_scale<R>(scale: f32, f: impl FnOnce() -> R) -> R {
    struct Restore(f32);
    impl Drop for Restore {
        fn drop(&mut self) {
            CONTENT_SCALE.with(|c| c.set(self.0));
        }
    }
    let prev = CONTENT_SCALE.with(|c| c.replace(scale));
    let _guard = Restore(prev);
    f()
}
