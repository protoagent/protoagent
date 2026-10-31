//! `App::handle` split by domain: each module handles its group of `Msg` variants.

mod daemon;
mod gh;
pub use gh::gh_problem_title;
mod keys;
mod modal;
mod nav;
mod palette;
mod panes;
mod prs;
mod roles;
mod sessions;
mod term;
mod view;
mod window;

pub(crate) use gh::{Gh, GhFetch};
pub(crate) use keys::hotkey_list;
pub(crate) use prs::PrsUi;
pub(crate) use sessions::{ensure_unless_failed, step};
