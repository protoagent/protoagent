//! Reads a step's `unverified-<step>.txt` (`pipeline::unverified`) from the run directory. A
//! sandboxed agent can write there and the daemon is not sandboxed, so nothing but a regular file
//! is read: a link would copy a file the agent cannot see into `run.json`, a pipe would block the
//! engine thread.

use protoagent_core::pipeline::unverified;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

const MAX_BYTES: u64 = 64 * 1024;

/// The checks step `step` reported as not verified; none without a readable report.
pub(super) fn read(run_dir: &Path, step: &str) -> Vec<String> {
    let path = run_dir.join(unverified::file_name(step));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path);
    let file = match file {
        Ok(f) if f.metadata().is_ok_and(|m| m.is_file()) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        _ => return vec!["its report of unverified checks is not a readable file".into()],
    };
    let mut raw = Vec::new();
    match file.take(MAX_BYTES).read_to_end(&mut raw) {
        Ok(_) => unverified::parse(&String::from_utf8_lossy(&raw)),
        Err(e) => vec![format!(
            "its report of unverified checks cannot be read: {e}"
        )],
    }
}

/// Removes the report of an earlier round before the step starts.
pub(super) fn clear(run_dir: &Path, step: &str) {
    let _ = std::fs::remove_file(run_dir.join(unverified::file_name(step)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_regular_file_only() {
        let dir = std::env::temp_dir().join(format!("pa-unverified-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read(&dir, "gate").is_empty());
        let report = dir.join("unverified-gate.txt");
        std::fs::write(&report, "t1: skipped\n").unwrap();
        assert_eq!(read(&dir, "gate"), ["t1: skipped"]);
        clear(&dir, "gate");
        assert!(!report.exists());
        // a link is not followed, and the step does not look clean because of it
        std::fs::write(dir.join("secret"), "s3cret\n").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), &report).unwrap();
        let got = read(&dir, "gate");
        assert_eq!(got.len(), 1);
        assert!(!got[0].contains("s3cret"), "{got:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
