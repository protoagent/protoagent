//! Отставший attach-клиент: хаб его отцепляет — демон обязан закрыть сокет,
//! иначе клиент ждёт данных вечно (терминал в UI замирает до перезапуска).
//! Отдельный файл: PROTOAGENT_HOME — глобальная переменная процесса.

use protoagent_daemon::manager::Manager;
use protoagent_protocol::{read_frame, read_json, write_frame, write_json, Hello, HelloAck};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn lagging_attach_client_gets_eof() {
    let home = std::env::temp_dir().join(format!("pa-attach-lag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::env::set_var("PROTOAGENT_HOME", &home);
    let manager = Arc::new(Manager::new(home.clone(), std::process::id() as i32));
    manager.start_background_tasks();

    let workdir = home.join("work");
    let agents = workdir.join(".protoagent").join("agents.d");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("flood.toml"),
        "name = \"flood\"\nlaunch = \"yes 0123456789abcdef0123456789abcdef\"\n\n[detect]\nkind = \"none\"\n",
    )
    .unwrap();
    manager
        .create(
            "flood",
            "flood",
            &workdir.to_string_lossy(),
            None,
            BTreeMap::new(),
        )
        .expect("create");

    let listener = UnixListener::bind(home.join("daemon.sock")).unwrap();
    {
        let manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let m = Arc::clone(&manager);
                std::thread::spawn(move || protoagent_daemon::server::serve(m, s));
            }
        });
    }

    // сырой клиент: AttachStream читает сокет фоновым потоком и отстать не может
    let mut s = UnixStream::connect(home.join("daemon.sock")).unwrap();
    let hello = Hello {
        proto: protoagent_protocol::PROTO_VERSION,
        client: "test".into(),
        auth: None,
    };
    write_json(&mut s, &hello).unwrap();
    let _: HelloAck = read_json(&mut s).unwrap();
    let req = serde_json::json!({"action": "attach", "name": "flood", "after_off": 0, "id": 1});
    write_frame(&mut s, req.to_string().as_bytes(), false).unwrap();

    // не читаем: сокет забивается, очередь подписчика (1024) переполняется, хаб отцепляет
    std::thread::sleep(Duration::from_secs(2));

    // теперь читаем: после буфера обязан прийти EOF, а не тишина
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let eof = loop {
        assert!(
            Instant::now() < deadline,
            "нет EOF: клиент завис бы навсегда"
        );
        match read_frame(&mut s) {
            Ok(_) => continue,
            Err(protoagent_protocol::FrameError::Io(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break true
            }
            Err(protoagent_protocol::FrameError::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break false
            }
            Err(_) => break true,
        }
    };
    assert!(eof, "демон отцепил клиента, но не закрыл сокет");
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    manager.stop("flood").unwrap();
}
