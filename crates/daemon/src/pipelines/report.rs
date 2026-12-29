//! Reads the texts a step left in the run directory: `unverified-<step>.txt`
//! (`pipeline::unverified`), and what goes to or comes from another node. A sandboxed agent can
//! write there and the daemon is not sandboxed, so nothing but a regular file is read: a link would
//! copy a file the agent cannot see into `run.json`, a pipe would block the engine thread.

use protoagent_core::pipeline::unverified;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

const MAX_BYTES: u64 = 64 * 1024;

/// Limit of a text sent to or taken from another node.
const MAX_TEXT: u64 = 4 << 20;

fn open(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// The text of regular file `path`, up to [`MAX_TEXT`].
pub(super) fn open_text(path: &Path) -> anyhow::Result<String> {
    let file = open(path)?;
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file",
        path.display()
    );
    let mut raw = Vec::new();
    file.take(MAX_TEXT).read_to_end(&mut raw)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Copies the text of `from` over `to`; a `from` that is not a regular file is left out.
pub(super) fn copy_text(from: &Path, to: &Path) -> anyhow::Result<()> {
    match open_text(from) {
        Ok(text) => protoagent_core::paths::atomic_write(to, text.as_bytes()),
        Err(e) => {
            dwarn!("engine", "not copied: {}: {e:#}", from.display());
            Ok(())
        }
    }
}

/// The checks step `step` reported as not verified; none without a readable report.
pub(super) fn read(run_dir: &Path, step: &str) -> Vec<String> {
    let path = run_dir.join(unverified::file_name(step));
    let file = match open(&path) {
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
        // nor sent to another node
        let sent = dir.join("sent");
        copy_text(&report, &sent).unwrap();
        assert!(!sent.exists());
        copy_text(&dir.join("secret"), &sent).unwrap();
        assert!(sent.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
