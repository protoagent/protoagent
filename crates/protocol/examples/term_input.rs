//! Ввод в PTY сессии демона: `cargo run --release -p protoagent-protocol --example term_input -- <сессия> <текст>`.
//! Для стенда замеров рендера (docs/components/terminal-render.md, фаза 0); `\n` в тексте — Enter.
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(name), Some(text)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: term_input <session> <text>");
    };
    let mut conn = protoagent_protocol::client::Connection::connect()?;
    conn.input(&name, text.replace("\\n", "\n").as_bytes())
}
