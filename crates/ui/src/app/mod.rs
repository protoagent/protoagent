//! `App::handle` split by domain: each module handles its group of `Msg` variants.

mod keys;
mod modal;
mod palette;
mod panes;
mod sessions;
mod term;

pub(crate) use keys::hotkey_list;
pub(crate) use sessions::ensure_and_record;
