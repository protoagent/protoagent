//! `App::handle` split by domain: each module handles its group of `Msg` variants.

mod daemon;
mod drag;
mod fleet;
mod gh;
pub use gh::gh_problem_title;
mod keys;
mod layout;
mod modal;
mod nav;
mod palette;
mod panes;
mod prs;
mod roles;
mod sessions;
mod subscription;
mod term;
mod ui_state;
mod view;
mod window;

pub(crate) use daemon::{DaemonMsg, NodeView};
pub(crate) use drag::{DragMsg, RailDrag};
pub(crate) use fleet::{AddNode, Dialog, FleetMsg, FleetUi, ADD_INPUT, NEW_INPUT};
pub(crate) use gh::Gh;
pub(crate) use keys::hotkey_list;
pub(crate) use layout::{Layout, LayoutMsg};
pub(crate) use modal::ModalMsg;
pub(crate) use nav::NavMsg;
pub(crate) use palette::PaletteMsg;
pub(crate) use panes::PaneMsg;
pub(crate) use prs::{PrMsg, PrsUi};
pub(crate) use roles::{RoleMsg, RolesUi};
pub(crate) use sessions::{ensure_listed, ensure_unless_failed, step, SessionMsg};
pub(crate) use term::TermMsg;
pub(crate) use view::ViewMsg;
pub(crate) use window::WindowMsg;
