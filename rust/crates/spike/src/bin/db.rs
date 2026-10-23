fn main() {
    let db_path = std::env::var("HOME").unwrap() + "/.local/share/opencode/opencode.db";
    let db =
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open db");
    db.execute_batch("PRAGMA busy_timeout=5000").unwrap();
    let n: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM session WHERE directory = ?1",
            ["/home/mike"],
            |r| r.get(0),
        )
        .unwrap();
    println!("[db] opencode-сессий для /home/mike: {n}");
    let last: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(time_created),0) FROM session WHERE directory = ?1",
            ["/home/mike"],
            |r| r.get(0),
        )
        .unwrap();
    println!("[db] snapshot time_created: {last} — детектор opencode готов");
}
