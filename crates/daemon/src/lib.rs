pub mod hub;
pub mod log;
pub mod manager;
pub mod modes;
pub mod pty;
pub mod registry;
pub mod server;

/// Запуск демона (используется бинарем protoagentd и автостартом клиентов).
pub fn run_daemon() -> anyhow::Result<()> {
    server::run()
}
