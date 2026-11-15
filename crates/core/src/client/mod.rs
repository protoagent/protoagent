//! Client side of core: talking to a daemon, local or over an SSH tunnel to a remote node.
//! Node-side modules must not depend on anything here (see the crate doc).

pub mod daemon;
pub mod moves;
pub mod nodes;
pub mod tunnel;
