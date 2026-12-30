//! Crash-consistent per-session content-addressed blob store (`<logs_dir>/<session>.blobs/`).
//!
//! Owned by the daemon's [`crate::manager::Manager`]. All blocking disk I/O and SHA-256 hashing
//! execute on `"rpc-io"` workers (`Request::BlobPut` / `Request::BlobGet`) or the dedicated
//! `"blob-io"` thread (`crate::fs_workers`), never on the `mio` event loop or `out-mux-<k>`.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use protoagent_protocol::{BlobRef, BLOB_PREVIEW_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;
use thiserror::Error;

/// Maximum raw decoded size accepted by `Request::BlobPut` (2 MiB).
pub const MAX_BLOB_PUT_RAW_BYTES: usize = 2 << 20;
/// Maximum byte slice length accepted by `Request::BlobGet` (1 MiB).
pub const MAX_BLOB_GET_LIMIT: u32 = 1 << 20;
/// Global disk cap across all session blob directories (512 MiB).
pub const GLOBAL_BLOB_CAP_BYTES: u64 = 512 << 20;

const BLOBS_DIR_SUFFIX: &str = ".blobs";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by [`BlobStore`] operations.
#[derive(Debug, Error)]
pub enum BlobError {
    #[error("invalid session name: {0}")]
    InvalidSession(String),
    #[error("invalid sha256 digest: {0}")]
    InvalidSha256(String),
    #[error("invalid base64 payload: {0}")]
    InvalidBase64(String),
    #[error("blob size {bytes} exceeds maximum {max} bytes")]
    TooLarge { bytes: usize, max: usize },
    #[error("blob_get limit {limit} exceeds maximum {max} bytes")]
    LimitExceeded { limit: u32, max: u32 },
    #[error("blob {sha256} not found for session {session}")]
    NotFound { session: String, sha256: String },
    #[error("blob I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Bounded slice returned by [`BlobStore::get`] (`Request::BlobGet`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobSlice {
    pub sha256: String,
    pub offset: u64,
    pub total_bytes: u64,
    pub eof: bool,
    pub data_b64: String,
}

/// Summary returned by [`BlobStore::gc`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcStats {
    pub total_before: u64,
    pub total_after: u64,
    pub evicted_sessions: Vec<String>,
    pub skipped_active: usize,
}

/// Crash-consistent content-addressed blob store backed by per-session directories under
/// `<logs_dir>/<session>.blobs/<sha256>`.
pub struct BlobStore {
    logs_dir: PathBuf,
    cap_bytes: u64,
    gc_lock: Mutex<()>,
}

impl BlobStore {
    /// Creates a store rooted at `logs_dir` using [`GLOBAL_BLOB_CAP_BYTES`] (512 MiB).
    pub fn new(logs_dir: PathBuf) -> Self {
        Self::with_cap(logs_dir, GLOBAL_BLOB_CAP_BYTES)
    }

    /// Creates a store with an explicit global cap (useful for tests).
    pub fn with_cap(logs_dir: PathBuf, cap_bytes: u64) -> Self {
        Self {
            logs_dir,
            cap_bytes,
            gc_lock: Mutex::new(()),
        }
    }

    /// Root logs directory containing `<session>.blobs/` directories.
    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    /// Configured global disk cap in bytes.
    pub fn cap_bytes(&self) -> u64 {
        self.cap_bytes
    }

    /// Directory path for a validated session's blobs.
    pub fn session_dir(&self, session: &str) -> Result<PathBuf, BlobError> {
        validate_session_name(session)?;
        Ok(self.logs_dir.join(format!("{session}{BLOBS_DIR_SUFFIX}")))
    }

    /// Persists raw bytes atomically under `<logs_dir>/<session>.blobs/<sha256>`.
    ///
    /// Uses a unique temp file in the same directory followed by `sync_data` and `rename` so
    /// crashes never expose partial blobs. Existing identical blobs are kept idempotently.
    pub fn put_bytes(&self, session: &str, mime: &str, raw: &[u8]) -> Result<BlobRef, BlobError> {
        self.put_bytes_with_preview(session, mime, raw, None)
    }

    /// Like [`Self::put_bytes`], using `preview_override` (truncated safely to
    /// [`BLOB_PREVIEW_BYTES`]) when supplied by a spill request.
    pub fn put_bytes_with_preview(
        &self,
        session: &str,
        mime: &str,
        raw: &[u8],
        preview_override: Option<&str>,
    ) -> Result<BlobRef, BlobError> {
        let dir = self.session_dir(session)?;
        let sha256 = sha256_hex(raw);
        let final_path = dir.join(&sha256);

        if !final_path.is_file() {
            fs::create_dir_all(&dir)?;
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!("{sha256}.tmp.{}.{seq}", std::process::id());
            let tmp_path = dir.join(tmp_name);

            let write_res = (|| -> std::io::Result<()> {
                let mut f = File::create(&tmp_path)?;
                f.write_all(raw)?;
                f.flush()?;
                f.sync_data()?;
                drop(f);
                // Re-check before rename so concurrent identical writes remain idempotent.
                if final_path.is_file() {
                    let _ = fs::remove_file(&tmp_path);
                    return Ok(());
                }
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })();
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp_path);
                return Err(BlobError::Io(e));
            }
        }

        let preview = match preview_override {
            Some(p) => truncate_utf8(p, BLOB_PREVIEW_BYTES),
            None => default_preview(mime, raw),
        };
        Ok(BlobRef {
            sha256,
            mime: mime.to_string(),
            bytes: raw.len() as u64,
            preview,
        })
    }

    /// Decodes base64 input, enforces [`MAX_BLOB_PUT_RAW_BYTES`] (2 MiB raw), and persists it.
    pub fn put_b64(&self, session: &str, mime: &str, data_b64: &str) -> Result<BlobRef, BlobError> {
        validate_session_name(session)?;
        // Reject obviously oversized base64 strings before allocating the decoded buffer.
        let max_b64_len = MAX_BLOB_PUT_RAW_BYTES.div_ceil(3).saturating_mul(4);
        if data_b64.len() > max_b64_len {
            return Err(BlobError::TooLarge {
                bytes: (data_b64.len() / 4).saturating_mul(3),
                max: MAX_BLOB_PUT_RAW_BYTES,
            });
        }
        let raw = B64
            .decode(data_b64.as_bytes())
            .map_err(|e| BlobError::InvalidBase64(e.to_string()))?;
        if raw.len() > MAX_BLOB_PUT_RAW_BYTES {
            return Err(BlobError::TooLarge {
                bytes: raw.len(),
                max: MAX_BLOB_PUT_RAW_BYTES,
            });
        }
        self.put_bytes(session, mime, &raw)
    }

    /// Reads a bounded slice (`limit <= MAX_BLOB_GET_LIMIT`) from a persisted session blob.
    pub fn get(
        &self,
        session: &str,
        sha256: &str,
        offset: u64,
        limit: u32,
    ) -> Result<BlobSlice, BlobError> {
        let dir = self.session_dir(session)?;
        validate_sha256(sha256)?;
        if limit > MAX_BLOB_GET_LIMIT {
            return Err(BlobError::LimitExceeded {
                limit,
                max: MAX_BLOB_GET_LIMIT,
            });
        }
        let path = dir.join(sha256);
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(BlobError::NotFound {
                    session: session.to_string(),
                    sha256: sha256.to_string(),
                });
            }
            Err(e) => return Err(BlobError::Io(e)),
        };

        let total_bytes = file.metadata()?.len();
        if offset >= total_bytes {
            return Ok(BlobSlice {
                sha256: sha256.to_string(),
                offset,
                total_bytes,
                eof: true,
                data_b64: String::new(),
            });
        }

        file.seek(SeekFrom::Start(offset))?;
        let remaining = total_bytes.saturating_sub(offset);
        let to_read = remaining.min(u64::from(limit)) as usize;
        let mut buf = vec![0u8; to_read];
        let mut read_total = 0usize;
        while read_total < to_read {
            let n = file.read(&mut buf[read_total..])?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        buf.truncate(read_total);
        let eof = offset.saturating_add(read_total as u64) >= total_bytes;
        Ok(BlobSlice {
            sha256: sha256.to_string(),
            offset,
            total_bytes,
            eof,
            data_b64: B64.encode(&buf),
        })
    }

    /// Removes `<logs_dir>/<session>.blobs` recursively, ignoring missing directories.
    pub fn delete_session(&self, session: &str) {
        let Ok(dir) = self.session_dir(session) else {
            return;
        };
        if let Err(e) = fs::remove_dir_all(&dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                dwarn!("blobs", "remove {} failed: {e}", dir.display());
            }
        }
    }

    /// Enforces [`Self::cap_bytes`] by evicting **stopped** session blob directories oldest-first.
    ///
    /// Blobs belonging to sessions in `active_sessions` are pinned and are never evicted.
    pub fn gc(&self, active_sessions: &HashSet<String>) -> Result<GcStats, BlobError> {
        let _guard = self.gc_lock.lock().unwrap();
        let entries = match fs::read_dir(&self.logs_dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(GcStats::default()),
            Err(e) => return Err(BlobError::Io(e)),
        };

        struct SessionEntry {
            name: String,
            dir: PathBuf,
            bytes: u64,
            mtime: SystemTime,
        }

        let mut total_before = 0u64;
        let mut skipped_active = 0usize;
        let mut stopped = Vec::new();

        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name_str) = file_name.to_str() else {
                continue;
            };
            let Some(session_name) = file_name_str.strip_suffix(BLOBS_DIR_SUFFIX) else {
                continue;
            };
            if validate_session_name(session_name).is_err() {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let (bytes, mtime) = dir_usage_and_mtime(&path, meta.modified().ok());
            total_before = total_before.saturating_add(bytes);
            if active_sessions.contains(session_name) {
                skipped_active += 1;
                continue;
            }
            stopped.push(SessionEntry {
                name: session_name.to_string(),
                dir: path,
                bytes,
                mtime,
            });
        }

        if total_before <= self.cap_bytes {
            return Ok(GcStats {
                total_before,
                total_after: total_before,
                evicted_sessions: Vec::new(),
                skipped_active,
            });
        }

        // Oldest-first, deterministic tie-break on session name.
        stopped.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.name.cmp(&b.name)));

        let mut total_after = total_before;
        let mut evicted_sessions = Vec::new();
        for candidate in stopped {
            if total_after <= self.cap_bytes {
                break;
            }
            match fs::remove_dir_all(&candidate.dir) {
                Ok(()) => {
                    total_after = total_after.saturating_sub(candidate.bytes);
                    evicted_sessions.push(candidate.name);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    total_after = total_after.saturating_sub(candidate.bytes);
                }
                Err(e) => {
                    dwarn!("blobs", "gc remove {} failed: {e}", candidate.dir.display());
                }
            }
        }

        Ok(GcStats {
            total_before,
            total_after,
            evicted_sessions,
            skipped_active,
        })
    }
}

/// Strict allowlist check for session directory names (no traversal, separators, or NUL).
pub fn validate_session_name(session: &str) -> Result<(), BlobError> {
    if session.is_empty()
        || session == "."
        || session == ".."
        || session.contains('/')
        || session.contains('\\')
        || session.contains('\0')
        || session.contains("..")
    {
        return Err(BlobError::InvalidSession(session.to_string()));
    }
    Ok(())
}

/// Strict allowlist check for lowercase hex SHA-256 digests.
pub fn validate_sha256(sha: &str) -> Result<(), BlobError> {
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(BlobError::InvalidSha256(sha.to_string()));
    }
    Ok(())
}

/// Computes lowercase hex SHA-256 of `raw`.
pub fn sha256_hex(raw: &[u8]) -> String {
    let digest = Sha256::digest(raw);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn dir_usage_and_mtime(dir: &Path, dir_mtime: Option<SystemTime>) -> (u64, SystemTime) {
    let mut total = 0u64;
    let mut newest = dir_mtime.unwrap_or(SystemTime::UNIX_EPOCH);
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
                if let Ok(m) = meta.modified() {
                    if m > newest {
                        newest = m;
                    }
                }
            }
        }
    }
    (total, newest)
}

fn default_preview(mime: &str, raw: &[u8]) -> String {
    if mime.starts_with("text/") || mime == "application/json" {
        if let Ok(s) = std::str::from_utf8(raw) {
            return truncate_utf8(s, BLOB_PREVIEW_BYTES);
        }
    }
    String::new()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as SeqOrdering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_logs_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, SeqOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pa-blobs-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn blobs_put_get_round_trip_and_range_reads() {
        let dir = temp_logs_dir("roundtrip");
        let store = BlobStore::new(dir.clone());
        let payload = b"hello world from blob store".to_vec();
        let b64 = B64.encode(&payload);

        let r = store.put_b64("sess-1", "text/plain", &b64).unwrap();
        assert_eq!(r.bytes, payload.len() as u64);
        assert_eq!(r.mime, "text/plain");
        assert_eq!(r.preview, "hello world from blob store");
        assert_eq!(r.sha256, sha256_hex(&payload));

        // Idempotent re-put leaves blob intact.
        let r2 = store.put_b64("sess-1", "text/plain", &b64).unwrap();
        assert_eq!(r, r2);

        // Partial slice then remaining slice.
        let s1 = store.get("sess-1", &r.sha256, 0, 5).unwrap();
        assert_eq!(B64.decode(s1.data_b64).unwrap(), b"hello");
        assert!(!s1.eof);
        assert_eq!(s1.total_bytes, payload.len() as u64);

        let s2 = store.get("sess-1", &r.sha256, 5, 1024).unwrap();
        assert_eq!(B64.decode(s2.data_b64).unwrap(), b" world from blob store");
        assert!(s2.eof);

        // Offset past EOF returns empty slice with eof = true.
        let s3 = store.get("sess-1", &r.sha256, 9999, 64).unwrap();
        assert!(s3.data_b64.is_empty());
        assert!(s3.eof);

        // Delete removes session blob directory.
        store.delete_session("sess-1");
        assert!(!store.session_dir("sess-1").unwrap().exists());
        assert!(matches!(
            store.get("sess-1", &r.sha256, 0, 64),
            Err(BlobError::NotFound { .. })
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blobs_enforce_size_limits_and_allowlist_validation() {
        let dir = temp_logs_dir("limits");
        let store = BlobStore::new(dir.clone());

        // Reject > 2 MiB raw put.
        let too_big = vec![b'x'; MAX_BLOB_PUT_RAW_BYTES + 1];
        let b64_big = B64.encode(&too_big);
        assert!(matches!(
            store.put_b64("s1", "application/octet-stream", &b64_big),
            Err(BlobError::TooLarge { .. })
        ));

        // Exact 2 MiB succeeds.
        let exact = vec![b'y'; MAX_BLOB_PUT_RAW_BYTES];
        let b64_exact = B64.encode(&exact);
        let blob = store
            .put_b64("s1", "application/octet-stream", &b64_exact)
            .unwrap();
        assert_eq!(blob.bytes, MAX_BLOB_PUT_RAW_BYTES as u64);

        // Reject > 1 MiB get limit.
        assert!(matches!(
            store.get("s1", &blob.sha256, 0, MAX_BLOB_GET_LIMIT + 1),
            Err(BlobError::LimitExceeded { .. })
        ));

        // Exact 1 MiB get limit succeeds.
        let slice = store
            .get("s1", &blob.sha256, 0, MAX_BLOB_GET_LIMIT)
            .unwrap();
        assert!(!slice.eof);
        assert_eq!(
            B64.decode(slice.data_b64).unwrap().len(),
            MAX_BLOB_GET_LIMIT as usize
        );

        // Path traversal / invalid session names rejected.
        for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "a\0b", "a..b"] {
            assert!(
                matches!(
                    store.put_bytes(bad, "text/plain", b"x"),
                    Err(BlobError::InvalidSession(_))
                ),
                "expected InvalidSession for {bad:?}"
            );
        }

        // Invalid sha256 rejected (uppercase, short, traversal, non-hex).
        let upper = blob.sha256.to_ascii_uppercase();
        for bad in ["", "deadbeef", upper.as_str(), "../etc/passwd"] {
            assert!(
                matches!(
                    store.get("s1", bad, 0, 16),
                    Err(BlobError::InvalidSha256(_))
                ),
                "expected InvalidSha256 for {bad:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blobs_gc_evicts_stopped_oldest_first_and_pins_active() {
        let dir = temp_logs_dir("gc");
        let store = BlobStore::with_cap(dir.clone(), 200);

        // Create 3 sessions of 100 bytes each (total 300 > cap 200).
        let b_old = store
            .put_bytes("old-stopped", "text/plain", &[1u8; 100])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b_active = store
            .put_bytes("active-pinned", "text/plain", &[2u8; 100])
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b_new = store
            .put_bytes("new-stopped", "text/plain", &[3u8; 100])
            .unwrap();

        let mut active = HashSet::new();
        active.insert("active-pinned".to_string());

        let stats = store.gc(&active).unwrap();
        assert_eq!(stats.total_before, 300);
        assert_eq!(stats.total_after, 200);
        assert_eq!(stats.evicted_sessions, vec!["old-stopped".to_string()]);
        assert_eq!(stats.skipped_active, 1);

        assert!(matches!(
            store.get("old-stopped", &b_old.sha256, 0, 200),
            Err(BlobError::NotFound { .. })
        ));
        assert!(store.get("active-pinned", &b_active.sha256, 0, 200).is_ok());
        assert!(store.get("new-stopped", &b_new.sha256, 0, 200).is_ok());

        // Even when active session alone exceeds cap, it is NEVER evicted.
        let tiny = BlobStore::with_cap(dir.clone(), 50);
        let stats2 = tiny.gc(&active).unwrap();
        assert_eq!(stats2.evicted_sessions, vec!["new-stopped".to_string()]);
        assert_eq!(stats2.total_after, 100);
        assert!(store.get("active-pinned", &b_active.sha256, 0, 200).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blobs_dispatch_runs_on_rpc_io_not_fast_lane() {
        use protoagent_protocol::Request;
        let dir = temp_logs_dir("dispatch");
        let mgr = std::sync::Arc::new(crate::manager::Manager::new(
            dir.clone(),
            std::process::id() as i32,
        ));

        let put_req = Request::BlobPut {
            session: "rpc-s1".into(),
            mime: "text/plain".into(),
            data_b64: B64.encode(b"via rpc-io"),
        };
        assert!(!crate::server::worker_pool::is_fast_request(&put_req));
        let put_resp = crate::server::dispatch(&mgr, put_req);
        assert!(put_resp.ok, "put failed: {:?}", put_resp.error);
        let blob: BlobRef = serde_json::from_str(put_resp.data.unwrap().get()).unwrap();

        let get_req = Request::BlobGet {
            session: "rpc-s1".into(),
            sha256: blob.sha256.clone(),
            offset: 0,
            limit: 64,
        };
        assert!(!crate::server::worker_pool::is_fast_request(&get_req));
        let get_resp = crate::server::dispatch(&mgr, get_req);
        assert!(get_resp.ok, "get failed: {:?}", get_resp.error);
        let slice: BlobSlice = serde_json::from_str(get_resp.data.unwrap().get()).unwrap();
        assert_eq!(B64.decode(slice.data_b64).unwrap(), b"via rpc-io");
        assert!(slice.eof);

        // Manager::delete cleans up session blobs.
        let _ = mgr.delete("rpc-s1");
        assert!(!mgr.blobs.session_dir("rpc-s1").unwrap().exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
