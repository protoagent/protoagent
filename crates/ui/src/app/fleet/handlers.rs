//! `FleetMsg` handlers, one per dialog or flow; `App::handle_fleet` routes to them.

use super::*;

mod dialog;
mod new_session;
mod node;
mod projects;
