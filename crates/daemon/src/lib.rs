#[macro_use]
pub mod dlog;
pub mod assignments;
pub mod blobs;
pub mod channel;
pub mod driver_runtime;
pub mod fs;
pub mod fs_workers;
pub mod git_diff;
pub(crate) mod holdout;
pub mod hooks;
pub mod host_callbacks;
pub mod hub;
pub mod input;
pub mod lock_order;
pub mod log;
pub mod manager;
pub mod moves;
pub mod pipelines;
pub mod pty;
pub mod registry;
pub mod screen;
pub mod server;
pub mod summarizer;
mod triggers;
pub mod turn;

/// Starts the daemon (used by the protoagentd binary and client autostart).
pub fn run_daemon() -> anyhow::Result<()> {
    server::run()
}
