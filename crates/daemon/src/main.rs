//! `protoagentd` daemon binary entrypoint.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        // Intentional CLI --version output on stdout.
        #[allow(clippy::print_stdout)]
        {
            println!("protoagentd {}", protoagent_protocol::VERSION);
        }
        return;
    }
    if let Err(e) = protoagent_daemon::run_daemon() {
        protoagent_daemon::dlog::emit(
            protoagent_daemon::dlog::Level::Error,
            "daemon",
            format_args!("protoagentd: {e:#}"),
        );
        std::process::exit(1);
    }
}
