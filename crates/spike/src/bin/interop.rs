use std::io::{BufRead, Write};
use std::os::unix::net::{UnixListener, UnixStream};

fn respond(stream: &mut UnixStream, id: u64, body: &str) {
    let _ = writeln!(stream, r#"{{"id":{id},"ok":true,"data":{body}}}"#);
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/opencode/m1-probe.sock".into());
    let _ = std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap());
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).unwrap();
    println!("[interop] слушаю {path} (v1-line, как Go-демон)");
    for stream in l.incoming() {
        let mut s = match stream {
            Ok(s) => s,
            Err(_) => continue,
        };
        let mut r = std::io::BufReader::new(s.try_clone().unwrap());
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(e) => {
                println!("[interop] bad line: {e}");
                continue;
            }
        };
        let id = v["id"].as_u64().unwrap_or(0);
        let action = v["action"].as_str().unwrap_or("");
        println!("[interop] запрос: action={action} id={id}");
        match action {
            "list" => respond(
                &mut s,
                id,
                r#"[{"id":"aabbccdd","name":"probe","cmd":"sh -c true","workdir":"/tmp","status":"stopped","exit_code":0,"pid":0}]"#,
            ),
            _ => {
                let _ = writeln!(
                    s,
                    r#"{{"id":{id},"ok":false,"error":"not implemented in probe"}}"#
                );
            }
        }
    }
}
