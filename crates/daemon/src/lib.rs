#[macro_use]
pub mod dlog;
pub mod assignments;
pub mod fs;
pub mod git_diff;
pub mod hooks;
pub mod hub;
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
pub mod turn;

/// Запуск демона (используется бинарем protoagentd и автостартом клиентов).
pub fn run_daemon() -> anyhow::Result<()> {
    server::run()
}
