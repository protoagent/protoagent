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
            if let Ok(data) = std::fs::read(self.segment_name(g)) {
                let take = data.len().min(limit - total);
                parts.push(data[data.len() - take..].to_vec());
                total += take;
            }
        }
        parts.reverse();
        parts.concat()
    }

    /// Итоговая длина истории (для cursor).
    pub fn total_len(&self) -> u64 {
        let mut n = self.written;
        for g in 1..=self.keep as u64 {
            if let Ok(md) = std::fs::metadata(self.segment_name(g)) {
                n += md.len();
            }
        }
        n
    }
}

fn tracing_noop(_msg: &str) {}
