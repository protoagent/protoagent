use protoagent_protocol::client::Connection;

fn main() {
    let name = std::env::args()
        .nth(1)
        .expect("usage: sp-input <assignment-id>");
    let mut conn = Connection::connect().expect("connect");
    let mut stream = conn.attach(&name).expect("attach");

    let mut out: Vec<u8> = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        let _ = stream.pump(&mut out);
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    stream.send_input(b"privet-mirovoy\n").expect("send input");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let _ = stream.pump(&mut out);
        let s = String::from_utf8_lossy(&out);
        if s.contains("echo: privet-mirovoy") {
            println!("[input] PASS: получен ответ агента на ввод");
            return;
        }
        if std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let tail = String::from_utf8_lossy(&out[out.len().saturating_sub(200)..]).to_string();
    println!("[input] FAIL: нет ответа. хвост: {tail:?}");
    std::process::exit(1);
}
