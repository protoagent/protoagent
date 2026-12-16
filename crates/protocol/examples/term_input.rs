//! Send input to a daemon session PTY: `cargo run --release -p protoagent-protocol --example term_input -- <session> <text>`.
//! Used by the render benchmark harness (docs/components/terminal-render.md, phase 0); `\n` in text sends Enter.
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(name), Some(text)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: term_input <session> <text>");
    };
    let mut conn = protoagent_protocol::client::Connection::connect()?;
    conn.input(&name, text.replace("\\n", "\n").as_bytes())
}
