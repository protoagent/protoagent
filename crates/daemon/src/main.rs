fn main() {
    if let Err(e) = protoagent_daemon::run_daemon() {
        eprintln!("protoagentd: {e:#}");
        std::process::exit(1);
    }
}
