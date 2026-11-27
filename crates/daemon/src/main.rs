fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("protoagentd {}", protoagent_protocol::VERSION);
        return;
    }
    if let Err(e) = protoagent_daemon::run_daemon() {
        eprintln!("protoagentd: {e:#}");
        std::process::exit(1);
    }
}
