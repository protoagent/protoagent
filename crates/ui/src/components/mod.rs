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
