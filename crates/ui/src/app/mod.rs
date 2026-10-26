//! `App::handle` split by domain: each module handles its group of `Msg` variants.

mod daemon;
mod keys;
mod modal;
mod nav;
mod palette;
mod panes;
mod sessions;
mod term;
mod view;
mod window;

pub(crate) use keys::hotkey_list;
pub(crate) use sessions::ensure_and_record;
