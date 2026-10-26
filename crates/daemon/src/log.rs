use std::io::Write;
use std::path::PathBuf;

/// Append-only лог сессии (история вывода). Ротация: активный + 3 архивных сегмента
/// по 64МБ (`.log`, `.log.1`…`.log.3`) — до 256МБ на сессию.
pub struct RotatingLog {
    base: PathBuf,
    dir: PathBuf,
    gen: u64,
    file: Option<std::fs::File>,
    written: u64,
    /// bytes gone with deleted segments: keeps the cursor growing across rotations
    dropped: u64,
    pub max_size: u64,
    pub keep: u32,
}

#[derive(thiserror::Error, Debug)]
pub enum LogError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl RotatingLog {
    pub fn new(base: PathBuf, logs_dir: PathBuf) -> Self {
        // ensure/рестарт демона дописывают в существующий файл (O_APPEND)
        let written = std::fs::metadata(base.with_extension("log"))
            .map(|m| m.len())
            .unwrap_or(0);
        Self {
            base,
            dir: logs_dir,
            gen: 0,
            file: None,
            written,
            dropped: 0,
            max_size: 64 * 1024 * 1024,
            keep: 3,
        }
    }

    fn segment_name(&self, gen: u64) -> PathBuf {
        if gen == 0 {
            self.base.with_extension("log")
        } else {
            self.base.with_extension(format!("log.{gen}"))
        }
    }

    fn open(&mut self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        self.file = Some(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.segment_name(self.gen))?,
        );
        Ok(())
    }

    pub fn append(&mut self, data: &[u8]) {
        if self.file.is_none() {
            if let Err(e) = self.open() {
                tracing_noop(&format!("log open: {e}"));
                return;
            }
        }
        if self.written + data.len() as u64 > self.max_size {
            self.rotate();
        }
        if let Some(f) = self.file.as_mut() {
            if f.write_all(data).is_ok() {
                self.written += data.len() as u64;
            }
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        // the oldest segment is overwritten below; without counting it the cursor fell by its
        // size and every client reconnecting after a rotation got a Gap and a screen reset
        if let Ok(md) = std::fs::metadata(self.segment_name(self.keep as u64)) {
            self.dropped += md.len();
        }
        // сдвиг: 2 → удалить, 1 → 2, 0 → 1, новый 0
        let keep = self.keep as i64;
        for g in (1..keep).rev() {
            let from = self.base.with_extension(format!("log.{g}"));
            let to = self.base.with_extension(format!("log.{}", g + 1));
            let _ = std::fs::rename(&from, &to);
        }
        let _ = std::fs::rename(
            self.base.with_extension("log"),
            self.base.with_extension("log.1"),
        );
        self.gen = 0;
        self.written = 0;
        let _ = self.open();
    }

    /// Хвост истории: последние `limit` байт по всем сегментам (в порядке записи).
    pub fn tail(&self, limit: usize) -> Vec<u8> {
        let mut parts: Vec<Vec<u8>> = Vec::new();
        let mut total = 0usize;
        // от активного (новейшего) к старым, пока не наберём limit
        for g in 0..=self.keep as u64 {
            if total >= limit {
                break;
            }
            // only the needed end of the segment: reading whole 64 MB files under the log lock
            // stalled the session's PTY reader on every attach
            if let Some(data) = read_end(&self.segment_name(g), limit - total) {
                total += data.len();
                parts.push(data);
            }
        }
        parts.reverse();
        parts.concat()
    }

    /// Итоговая длина истории (для cursor).
    pub fn total_len(&self) -> u64 {
        let mut n = self.dropped + self.written;
        for g in 1..=self.keep as u64 {
            if let Ok(md) = std::fs::metadata(self.segment_name(g)) {
                n += md.len();
            }
        }
        n
    }
}

fn tracing_noop(_msg: &str) {}

/// The last `max` bytes of a file (fewer if it is shorter).
fn read_end(path: &std::path::Path, max: usize) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let take = len.min(max as u64);
    f.seek(SeekFrom::Start(len - take)).ok()?;
    let mut buf = Vec::with_capacity(take as usize);
    f.take(take).read_to_end(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_reads_only_the_end_of_a_huge_segment() {
        let dir = std::env::temp_dir().join(format!("pa-log-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("s");
        // 1 GiB sparse active segment ending in a marker: reading it whole would take seconds
        // and a gigabyte of memory
        let f = std::fs::File::create(base.with_extension("log")).unwrap();
        f.set_len(1 << 30).unwrap();
        drop(f);
        let mut log = RotatingLog::new(base, dir.clone());
        log.max_size = u64::MAX;
        log.append(b"END");
        let t = std::time::Instant::now();
        let tail = log.tail(8);
        assert!(
            t.elapsed() < std::time::Duration::from_millis(200),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(tail, b"\0\0\0\0\0END");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cursor_counts_every_byte_across_rotations() {
        let dir = std::env::temp_dir().join(format!("pa-log-cursor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.max_size = 10;
        let mut written = 0u64;
        // far past `keep` segments: the oldest ones are deleted on the way
        for i in 0..20u8 {
            log.append(&[b'a' + i; 8]);
            written += 8;
            assert_eq!(log.total_len(), written, "cursor after chunk {i}");
        }
        // the tail is still the newest bytes
        assert_eq!(log.tail(8), [b'a' + 19; 8]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
