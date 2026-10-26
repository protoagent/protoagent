//! Separate binary on purpose: a flock is shared with any child forked while it is held (until
//! that child execs), so PTY spawns in parallel tests could keep it alive after drop.

#[test]
fn second_daemon_cannot_take_the_lock() {
    let dir = std::env::temp_dir().join(format!("pa-lock-{}", std::process::id()));
    let lock = dir.join("daemon.lock");
    let first = protoagent_daemon::server::acquire_lock(&lock).expect("первый берёт");
    assert!(
        protoagent_daemon::server::acquire_lock(&lock).is_err(),
        "второй — нет"
    );
    drop(first);
    assert!(
        protoagent_daemon::server::acquire_lock(&lock).is_ok(),
        "после выхода первого — можно"
    );
}
