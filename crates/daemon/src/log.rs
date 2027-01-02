use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Buffer capacity for `RotatingLog`'s active segment writer (avoids a `write(2)` syscall per
/// tiny PTY chunk while bounding unflushed tail loss on hard crash).
const LOG_BUF_CAP: usize = 16 * 1024;
/// Maximum time buffered writes wait inside `append()` during sustained output before flushing
/// (the first write after `open()` flushes immediately so fresh session banners appear at once).
const LOG_FLUSH_INTERVAL: Duration = Duration::from_millis(100);

/// Append-only session log (output history). Rotation: active + 3 archived segments
/// of 64 MB each (`.log`, `.log.1`…`.log.3`) — up to 256 MB per session.
pub struct RotatingLog {
    base: PathBuf,
    dir: PathBuf,
    file: Option<BufWriter<std::fs::File>>,
    dirty: bool,
    last_flush: Option<Instant>,
    /// the last open failed and was reported: one line per outage, not one per chunk
    open_failed: bool,
    written: u64,
    /// bytes gone with deleted segments: keeps the cursor growing across rotations; kept in
    /// `<id>.log.dropped` so a daemon restart does not move cursors backwards
    dropped: u64,
    /// bytes in the archived segments (`.log.1`…): `total_len` without a stat per segment
    archived: u64,
    pub max_size: u64,
    pub keep: u32,
}

impl RotatingLog {
    pub fn new(base: PathBuf, logs_dir: PathBuf) -> Self {
        // ensure / daemon restart append to the existing file (O_APPEND)
        let written = std::fs::metadata(base.with_extension("log"))
            .map(|m| m.len())
            .unwrap_or(0);
        let mut log = Self {
            base,
            dir: logs_dir,
            file: None,
            dirty: false,
            last_flush: None,
            open_failed: false,
            written,
            dropped: 0,
            archived: 0,
            max_size: 64 * 1024 * 1024,
            keep: 3,
        };
        log.dropped = std::fs::read_to_string(log.dropped_name())
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        log.archived = (1..=log.keep as u64)
            .filter_map(|g| std::fs::metadata(log.segment_name(g)).ok())
            .map(|m| m.len())
            .sum();
        log
    }

    fn segment_name(&self, gen: u64) -> PathBuf {
        if gen == 0 {
            self.base.with_extension("log")
        } else {
            self.base.with_extension(format!("log.{gen}"))
        }
    }

    fn dropped_name(&self) -> PathBuf {
        self.base.with_extension("log.dropped")
    }

    /// Flushes buffered writes to the active `.log` file descriptor.
    pub fn flush(&mut self) {
        if self.dirty {
            if let Some(f) = self.file.as_mut() {
                if f.flush().is_ok() {
                    self.dirty = false;
                    self.last_flush = Some(Instant::now());
                }
            } else {
                self.dirty = false;
            }
        }
    }

    /// Flushes and releases the active `.log` file descriptor; the next `append` reopens it
    /// with `O_APPEND`.
    pub fn close(&mut self) {
        self.flush();
        self.file = None;
    }

    /// Whether the active `.log` file descriptor is currently held open.
    pub fn is_open(&self) -> bool {
        self.file.is_some()
    }

    fn open(&mut self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.segment_name(0))?;
        self.file = Some(BufWriter::with_capacity(LOG_BUF_CAP, f));
        self.dirty = false;
        self.last_flush = None;
        Ok(())
    }

    pub fn append(&mut self, data: &[u8]) {
        if self.file.is_none() {
            match self.open() {
                Ok(()) => self.open_failed = false,
                Err(e) => {
                    if !std::mem::replace(&mut self.open_failed, true) {
                        dwarn!("daemon", "log open {}: {e}", self.base.display());
                    }
                    return;
                }
            }
        }
        if self.written + data.len() as u64 > self.max_size {
            self.rotate();
        }
        if let Some(f) = self.file.as_mut() {
            if f.write_all(data).is_ok() {
                self.written += data.len() as u64;
                self.dirty = true;
            }
        }
        if self
            .last_flush
            .is_none_or(|at| at.elapsed() >= LOG_FLUSH_INTERVAL)
        {
            self.flush();
        }
    }

    fn rotate(&mut self) {
        self.flush();
        self.file = None;
        // the oldest segment is overwritten below; without counting it the cursor fell by its
        // size and every client reconnecting after a rotation got a Gap and a screen reset
        if let Ok(md) = std::fs::metadata(self.segment_name(self.keep as u64)) {
            self.dropped += md.len();
            self.archived = self.archived.saturating_sub(md.len());
            let _ = protoagent_core::paths::atomic_write_nosync(
                &self.dropped_name(),
                self.dropped.to_string().as_bytes(),
            );
        }
        // the active segment becomes `.log.1`
        if self.keep > 0 {
            self.archived += self.written;
        }
        // shift: 2 → delete, 1 → 2, 0 → 1, new 0
        for g in (0..self.keep as u64).rev() {
            let _ = std::fs::rename(self.segment_name(g), self.segment_name(g + 1));
        }
        if self.keep == 0 {
            // nothing renamed it away and `open` appends: delete it (counted in `dropped` above)
            let _ = std::fs::remove_file(self.segment_name(0));
        }
        self.written = 0;
        let _ = self.open();
    }

    /// Captures `(total_len, dropped, segments_oldest_first)` after flushing, so a cold
    /// `feed_snapshot` can release `session.log` before reading segment files from disk.
    pub fn snapshot_plan(&mut self) -> (u64, u64, Vec<(PathBuf, u64)>) {
        self.flush();
        let mut segments = Vec::new();
        for g in (0..=self.keep as u64).rev() {
            let path = self.segment_name(g);
            if let Ok(md) = std::fs::metadata(&path) {
                if md.len() > 0 {
                    segments.push((path, md.len()));
                }
            }
        }
        (self.total_len(), self.dropped, segments)
    }

    /// Dropped byte count across rotated-out segments (used to detect mid-read rotation).
    pub fn dropped_len(&self) -> u64 {
        self.dropped
    }

    /// Reads the recorded segment lengths into a single byte vector (oldest first). Returns
    /// `None` if a segment vanished or shrank concurrently (e.g. rotated mid-read).
    #[cfg(test)]
    pub fn read_segments(segments: &[(PathBuf, u64)]) -> Option<Vec<u8>> {
        let total: usize = segments
            .iter()
            .try_fold(0usize, |acc, (_, len)| acc.checked_add(*len as usize))?;
        let mut out = vec![0u8; total];
        let mut off = 0usize;
        for (path, len) in segments {
            use std::io::Read;
            let len = *len as usize;
            let mut f = std::fs::File::open(path).ok()?;
            f.read_exact(&mut out[off..off + len]).ok()?;
            off += len;
        }
        Some(out)
    }

    /// Streams the recorded segment lengths (oldest first) in 64 KiB chunks to `on_chunk`.
    /// Returns `None` if a segment vanished or shrank concurrently (e.g. rotated mid-read).
    pub fn stream_segments(
        segments: &[(PathBuf, u64)],
        mut on_chunk: impl FnMut(&[u8]),
    ) -> Option<()> {
        use std::io::Read;
        const CHUNK_SIZE: usize = 64 * 1024;
        let mut buf = vec![0u8; CHUNK_SIZE];
        for (path, len) in segments {
            let mut f = std::fs::File::open(path).ok()?;
            let mut rem = *len;
            while rem > 0 {
                let take = rem.min(CHUNK_SIZE as u64) as usize;
                f.read_exact(&mut buf[..take]).ok()?;
                on_chunk(&buf[..take]);
                rem -= take as u64;
            }
        }
        Some(())
    }

    /// Streams the last `max_bytes` bytes of the recorded segment lengths (oldest first) in
    /// 64 KiB chunks to `on_chunk`, bounded strictly by each segment's snapshotted length so the
    /// caller never reads past `snap_end`. Returns `None` if a segment vanished or shrank
    /// concurrently (e.g. rotated mid-read).
    pub fn stream_segments_tail(
        segments: &[(PathBuf, u64)],
        max_bytes: usize,
        mut on_chunk: impl FnMut(&[u8]),
    ) -> Option<()> {
        use std::io::{Read, Seek, SeekFrom};
        const CHUNK_SIZE: usize = 64 * 1024;
        // Compute (path, start_offset, bytes_to_read) from the newest segment backwards.
        let mut rem_budget = max_bytes as u64;
        let mut plan: Vec<(&PathBuf, u64, u64)> = Vec::new();
        for (path, len) in segments.iter().rev() {
            if rem_budget == 0 {
                break;
            }
            let take = (*len).min(rem_budget);
            let start = len.checked_sub(take)?;
            plan.push((path, start, take));
            rem_budget -= take;
        }
        plan.reverse();
        let mut buf = vec![0u8; CHUNK_SIZE];
        for (path, start, mut rem) in plan {
            let mut f = std::fs::File::open(path).ok()?;
            f.seek(SeekFrom::Start(start)).ok()?;
            while rem > 0 {
                let take = rem.min(CHUNK_SIZE as u64) as usize;
                f.read_exact(&mut buf[..take]).ok()?;
                on_chunk(&buf[..take]);
                rem -= take as u64;
            }
        }
        Some(())
    }

    /// History tail: flushes pending buffered writes, then returns the last `limit` bytes
    /// across all segments (in write order).
    pub fn tail(&mut self, limit: usize) -> Vec<u8> {
        self.flush();
        // from the active (newest) segment back until `limit`: (segment, bytes to take)
        let mut takes = Vec::new();
        let mut total = 0usize;
        for g in 0..=self.keep as u64 {
            if total >= limit {
                break;
            }
            let Ok(md) = std::fs::metadata(self.segment_name(g)) else {
                continue;
            };
            let take = md.len().min((limit - total) as u64) as usize;
            takes.push((g, take));
            total += take;
        }
        // one buffer, each segment's end read into its place: parts + concat held the tail twice
        let mut out = vec![0u8; total];
        let mut end = total;
        for (g, take) in takes {
            let start = end - take;
            // only the needed end of the segment: reading whole 64 MB files under the log lock
            // stalled the session's PTY reader on every attach
            if read_end_into(&self.segment_name(g), &mut out[start..end]).is_none() {
                // changed under us: keep the newer segments already read, never zeros
                return out.split_off(end);
            }
            end = start;
        }
        out
    }

    /// Total history length (for cursor).
    pub fn total_len(&self) -> u64 {
        self.dropped + self.archived + self.written
    }
}

impl Drop for RotatingLog {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Fills `buf` with the last `buf.len()` bytes of a file; None if it is shorter now or unreadable.
fn read_end_into(path: &std::path::Path, buf: &mut [u8]) -> Option<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.checked_sub(buf.len() as u64)?;
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_exact(buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cursor counts every byte ever written, and the tail joins segments in order.
    #[test]
    fn total_len_and_tail_across_rotations() {
        let dir = std::env::temp_dir().join(format!("pa-log-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.max_size = 10;
        let mut all = Vec::new();
        for i in 0..20u8 {
            let chunk = [b'a' + i; 4];
            log.append(&chunk);
            all.extend_from_slice(&chunk);
        }
        assert_eq!(
            log.total_len(),
            all.len() as u64,
            "dropped segments still count"
        );
        assert_eq!(
            log.tail(10),
            all[all.len() - 10..],
            "across a segment boundary"
        );
        // what is on disk is all a tail can give
        let kept = log.tail(usize::MAX);
        assert!(all.ends_with(&kept) && kept.len() <= 4 * 8);
        // a reopened log counts the archive the same way
        let again = RotatingLog::new(dir.join("s"), dir.clone());
        assert_eq!(
            again.total_len(),
            log.total_len(),
            "a restart keeps the cursor, dropped segments included"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    /// `keep == 0`: a rotation drops the active segment instead of appending to it forever.
    #[test]
    fn keep_zero_drops_the_active_segment() {
        let dir = std::env::temp_dir().join(format!("pa-log-keep0-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.max_size = 10;
        log.keep = 0;
        for i in 0..5u8 {
            log.append(&[b'a' + i; 8]);
        }
        assert_eq!(log.total_len(), 40);
        assert_eq!(log.tail(usize::MAX), [b'a' + 4; 8]);
        assert!(!dir.join("s.log.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_writes_dropped_atomically_and_keeps_total_len_monotonic() {
        let dir = std::env::temp_dir().join(format!("pa-log-drop-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.max_size = 10;
        let mut prev = 0u64;
        for i in 0..16u8 {
            log.append(&[b'a' + i; 8]);
            let cur = log.total_len();
            assert!(cur > prev, "total_len must be strictly monotonic");
            prev = cur;
        }
        let dropped_text = std::fs::read_to_string(dir.join("s.log.dropped")).unwrap();
        let dropped: u64 = dropped_text.trim().parse().expect("valid dropped integer");
        assert_eq!(dropped, log.dropped);
        assert!(dropped > 0);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        log.flush();
        let reopened = RotatingLog::new(dir.join("s"), dir.clone());
        assert_eq!(reopened.total_len(), log.total_len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn buffered_writes_flush_on_tail_and_snapshot_plan_reads_exact_bytes() {
        let dir = std::env::temp_dir().join(format!("pa-log-buf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.append(b"small-buffered-write\n");
        // tail() must flush the BufWriter before reading from disk.
        assert_eq!(log.tail(100), b"small-buffered-write\n");
        log.append(b"second-line\n");
        let (total, dropped, segs) = log.snapshot_plan();
        assert_eq!(dropped, 0);
        assert_eq!(total, 33);
        assert_eq!(
            RotatingLog::read_segments(&segs).unwrap(),
            b"small-buffered-write\nsecond-line\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_segments_reads_across_segments_and_fails_on_missing_or_short() {
        let dir = std::env::temp_dir().join(format!("pa-log-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let seg1 = dir.join("seg1.log");
        let seg2 = dir.join("seg2.log");
        let data1 = vec![b'a'; 70 * 1024];
        let data2 = b"tail-bytes".to_vec();
        std::fs::write(&seg1, &data1).unwrap();
        std::fs::write(&seg2, &data2).unwrap();

        let segs = vec![
            (seg1.clone(), data1.len() as u64),
            (seg2.clone(), data2.len() as u64),
        ];
        let mut collected = Vec::new();
        let mut chunks = 0usize;
        assert_eq!(
            RotatingLog::stream_segments(&segs, |c| {
                chunks += 1;
                collected.extend_from_slice(c);
            }),
            Some(())
        );
        assert!(chunks >= 3, "expected multiple chunks, got {chunks}");
        let mut expected = data1;
        expected.extend_from_slice(&data2);
        assert_eq!(collected, expected);

        // Missing segment returns None.
        let missing = vec![(dir.join("missing.log"), 4)];
        assert_eq!(RotatingLog::stream_segments(&missing, |_| {}), None);

        // Truncated/short segment returns None.
        let short = vec![(seg2, (data2.len() + 1) as u64)];
        assert_eq!(RotatingLog::stream_segments(&short, |_| {}), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_segments_tail_reads_bounded_tail_within_snapshot() {
        let dir = std::env::temp_dir().join(format!("pa-log-seg-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let seg1 = dir.join("seg1.log");
        let seg2 = dir.join("seg2.log");
        std::fs::write(&seg1, b"0123456789").unwrap();
        std::fs::write(&seg2, b"abcdef").unwrap();

        // Snapshot records only the first 4 bytes of seg2 (ignores concurrent append "ef").
        let segs = vec![(seg1, 10), (seg2.clone(), 4)];
        let mut got = Vec::new();
        assert_eq!(
            RotatingLog::stream_segments_tail(&segs, 7, |c| got.extend_from_slice(c)),
            Some(())
        );
        assert_eq!(got, b"789abcd");

        // Missing or shrunk segment returns None.
        let shrunk = vec![(seg2, 100)];
        assert_eq!(RotatingLog::stream_segments_tail(&shrunk, 10, |_| {}), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_writes_dropped_without_fsync_under_log_lock() {
        let dir = std::env::temp_dir().join(format!("pa-log-nofsync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = RotatingLog::new(dir.join("s"), dir.clone());
        log.max_size = 10;
        let mut prev = 0u64;
        for i in 0..16u8 {
            log.append(&[b'a' + i; 8]);
            let cur = log.total_len();
            assert!(cur > prev, "total_len must remain monotonic");
            prev = cur;
        }
        let dropped_text = std::fs::read_to_string(dir.join("s.log.dropped")).unwrap();
        let dropped: u64 = dropped_text.trim().parse().expect("valid dropped integer");
        assert_eq!(dropped, log.dropped);
        assert!(dropped > 0);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        log.flush();
        let reopened = RotatingLog::new(dir.join("s"), dir.clone());
        assert_eq!(reopened.total_len(), log.total_len());
        let _ = std::fs::remove_dir_all(&dir);

        // Guard against reintroducing fsync under session.log in non-test code.
        let src = include_str!("log.rs");
        let prod = src
            .split("#[cfg(test)]")
            .next()
            .expect("log.rs has #[cfg(test)]");
        assert!(
            prod.contains("atomic_write_nosync"),
            "RotatingLog::rotate must use atomic_write_nosync"
        );
        assert!(
            !prod.contains("atomic_write(")
                && !prod.contains("atomic_write_durable(")
                && !prod.contains(".sync_all(")
                && !prod.contains(".sync_data("),
            "RotatingLog non-test code must not fsync under session.log"
        );
    }
}
