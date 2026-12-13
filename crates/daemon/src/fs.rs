//! File-system helpers behind the file browser and project-picker requests.

/// `ReadFile`: a chunk of the file at the absolute `path`. The socket is the user's own, and a
/// client can already run anything in a session, so any file the user can read is served.
pub(crate) fn read_chunk(
    path: &str,
    offset: u64,
    len: u32,
) -> anyhow::Result<protoagent_protocol::FileChunk> {
    use anyhow::Context;
    use std::io::{Read, Seek, SeekFrom};
    anyhow::ensure!(
        std::path::Path::new(path).is_absolute(),
        "not an absolute path: {path}"
    );
    let mut f = std::fs::File::open(path).with_context(|| format!("open {path}"))?;
    let size = f.metadata()?.len();
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    f.take(u64::from(len.min(protoagent_protocol::READ_CHUNK)))
        .read_to_end(&mut buf)
        .with_context(|| format!("read {path}"))?;
    Ok(protoagent_protocol::FileChunk::new(size, &buf))
}

/// Builds a [`protoagent_protocol::FileEntry`] from `lstat` (`symlink_metadata`) without
/// following symlinks; for symlinks, reads the link target and probes whether it resolves to
/// a directory or is broken.
fn stat_entry(path: &std::path::Path) -> anyhow::Result<protoagent_protocol::FileEntry> {
    use anyhow::Context;
    use protoagent_protocol::{FileEntry, FileKind};
    use std::os::unix::fs::MetadataExt;
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        FileKind::Symlink
    } else if ft.is_dir() {
        FileKind::Dir
    } else if ft.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    };
    let (symlink_target, symlink_broken, symlink_is_dir) = if kind == FileKind::Symlink {
        let target = std::fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        match std::fs::metadata(path) {
            Ok(tm) => (target, Some(false), Some(tm.is_dir())),
            Err(_) => (target, Some(true), Some(false)),
        }
    } else {
        (None, None, None)
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let hidden = name.starts_with('.');
    let is_dir_like = kind == FileKind::Dir || symlink_is_dir == Some(true);
    let ext = if is_dir_like {
        String::new()
    } else {
        path.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok(FileEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        kind,
        size: meta.len(),
        mode: meta.mode(),
        mtime_ms,
        ext,
        hidden,
        symlink_target,
        symlink_broken,
        symlink_is_dir,
    })
}

/// `StatFile`: metadata for a single absolute path on the daemon machine.
pub(crate) fn stat_file(path: &str) -> anyhow::Result<protoagent_protocol::FileEntry> {
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    stat_entry(p)
}

/// `ListFiles`: paginated directory listing for an absolute path on the daemon machine.
/// Sorted deterministically (directories first, then case-insensitive name) before slicing so
/// pagination pages stay consistent.
pub(crate) fn list_files(
    path: &str,
    offset: u32,
    limit: u32,
) -> anyhow::Result<protoagent_protocol::FileListing> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    let rd = std::fs::read_dir(p).with_context(|| format!("read dir {path}"))?;
    let mut entries = Vec::new();
    for item in rd {
        let Ok(de) = item else { continue };
        if let Ok(entry) = stat_entry(&de.path()) {
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| {
        (!a.is_dir_like())
            .cmp(&(!b.is_dir_like()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    let total = entries.len().min(u32::MAX as usize) as u32;
    let cap = if limit == 0 {
        protoagent_protocol::LIST_FILES_LIMIT
    } else {
        limit.min(protoagent_protocol::LIST_FILES_LIMIT)
    } as usize;
    let start = (offset as usize).min(entries.len());
    let end = start.saturating_add(cap).min(entries.len());
    let truncated = end < entries.len();
    let page = entries.drain(start..end).collect();
    let parent = p.parent().map(|pp| pp.to_string_lossy().into_owned());
    Ok(protoagent_protocol::FileListing {
        path: p.to_string_lossy().into_owned(),
        parent,
        entries: page,
        total,
        truncated,
    })
}

/// Optimistic concurrency error for `Request::WriteFile`; mapped to [`ERR_CONFLICT`].
#[derive(Debug, thiserror::Error)]
#[error("file modified on disk since it was opened (expected {expected} ms, actual {actual} ms)")]
pub(crate) struct FileConflict {
    expected: i64,
    actual: i64,
}

/// `WriteFile`: atomically writes base64-encoded bytes to an absolute path on the daemon machine.
/// Preserves existing permissions, follows an existing non-broken symlink to its target, and
/// checks `expected_mtime_ms` before replacing.
pub(crate) fn write_fs_file(
    path: &str,
    data_b64: &str,
    expected_mtime_ms: Option<i64>,
) -> anyhow::Result<protoagent_protocol::FileEntry> {
    use anyhow::Context;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot write to filesystem root");

    let bytes =
        protoagent_protocol::FileChunk::decode_b64(data_b64).context("decode file payload")?;
    anyhow::ensure!(
        bytes.len() <= protoagent_protocol::MAX_WRITE_FILE,
        "file exceeds {} byte write limit",
        protoagent_protocol::MAX_WRITE_FILE
    );

    // Resolve symlinks to their target so editing a symlink updates the target file instead of
    // replacing the symlink itself.
    let target = match std::fs::symlink_metadata(p) {
        Ok(lm) if lm.file_type().is_symlink() => {
            std::fs::canonicalize(p).with_context(|| format!("resolve symlink {path}"))?
        }
        Ok(lm) if lm.file_type().is_dir() => {
            anyhow::bail!("cannot write to a directory: {path}");
        }
        Ok(_) | Err(_) => p.to_path_buf(),
    };

    let existing_meta = match std::fs::metadata(&target) {
        Ok(m) => {
            anyhow::ensure!(!m.is_dir(), "cannot write to a directory: {path}");
            Some(m)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("stat {}", target.display())),
    };

    if let (Some(expected), Some(meta)) = (expected_mtime_ms, existing_meta.as_ref()) {
        let actual = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if actual != expected {
            return Err(FileConflict { expected, actual }.into());
        }
    }

    let parent = target
        .parent()
        .context("target path has no parent directory")?;
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".protoagent-write-{pid}-{seq}.tmp"));

    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("create temp file {}", tmp.display()))?;
    let write_res = (|| -> anyhow::Result<()> {
        if let Some(meta) = existing_meta.as_ref() {
            std::fs::set_permissions(&tmp, meta.permissions())
                .with_context(|| format!("set permissions on {}", tmp.display()))?;
        }
        f.write_all(&bytes)
            .with_context(|| format!("write temp file {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("sync temp file {}", tmp.display()))?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("replace {}", target.display()));
    }
    stat_entry(p)
}

/// `CreateDir`: creates a single directory at an absolute path on the daemon machine.
pub(crate) fn create_dir_path(path: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot create filesystem root");
    std::fs::create_dir(p).with_context(|| format!("create dir {path}"))
}

/// `RenamePath`: renames `from` to `to`, refusing to overwrite an existing destination.
pub(crate) fn rename_fs_path(from: &str, to: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let src = std::path::Path::new(from);
    let dst = std::path::Path::new(to);
    anyhow::ensure!(src.is_absolute(), "not an absolute path: {from}");
    anyhow::ensure!(dst.is_absolute(), "not an absolute path: {to}");
    anyhow::ensure!(src.parent().is_some(), "cannot rename filesystem root");
    anyhow::ensure!(dst.parent().is_some(), "cannot rename to filesystem root");
    match protoagent_sys::rename_noreplace(src, dst) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::bail!("destination already exists: {to}")
        }
        r => r.with_context(|| format!("rename {from} -> {to}")),
    }
}

/// `DeletePath`: removes a file, symlink, or directory (`recursive` for non-empty dirs).
/// Refuses filesystem root and the daemon user's home directory.
pub(crate) fn delete_fs_path(
    home: &std::path::Path,
    path: &str,
    recursive: bool,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot delete filesystem root");
    if let (Ok(cp), Ok(ch)) = (std::fs::canonicalize(p), std::fs::canonicalize(home)) {
        anyhow::ensure!(cp != ch, "cannot delete home directory");
    }
    let meta = std::fs::symlink_metadata(p).with_context(|| format!("stat {path}"))?;
    if meta.file_type().is_dir() {
        if recursive {
            std::fs::remove_dir_all(p).with_context(|| format!("remove dir {path}"))
        } else {
            std::fs::remove_dir(p).with_context(|| format!("remove dir {path}"))
        }
    } else {
        std::fs::remove_file(p).with_context(|| format!("remove file {path}"))
    }
}

fn expand_home(home: &std::path::Path, raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else {
        std::path::PathBuf::from(trimmed)
    }
}

pub(crate) fn create_project(
    home: &std::path::Path,
    parent: &str,
    name: &str,
    desc: &str,
    init_git: bool,
) -> anyhow::Result<String> {
    use anyhow::Context;
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        anyhow::bail!("invalid project folder name");
    }
    let parent_dir = expand_home(home, parent);
    let full = parent_dir.join(name);
    std::fs::create_dir_all(&full).with_context(|| format!("create folder {}", full.display()))?;
    if init_git && !full.join(".git").exists() {
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&full)
            .output()
            .context("run git init")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            anyhow::bail!("git init failed: {err}");
        }
    }
    let full_str = full.to_string_lossy().to_string();
    protoagent_core::store::project_init(&full_str, name, desc.trim())?;
    let _ = protoagent_core::project::snapshot(home, &full_str, true);
    Ok(full_str)
}

pub(crate) fn list_dirs(
    home: &std::path::Path,
    raw: &str,
) -> anyhow::Result<protoagent_protocol::DirListing> {
    use anyhow::Context;
    let target = expand_home(home, raw);
    let resolved = std::fs::canonicalize(&target).unwrap_or(target);
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(&resolved)
        .with_context(|| format!("read directory {}", resolved.display()))?
    {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if entry.path().is_dir() {
            dirs.push(name);
        }
    }
    dirs.sort_by_key(|d| d.to_lowercase());
    let parent = resolved
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());
    Ok(protoagent_protocol::DirListing {
        path: resolved.to_string_lossy().to_string(),
        parent,
        dirs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file past one chunk comes back whole over several `ReadFile` replies, then empty.
    #[test]
    fn read_chunk_pages_through_a_file() {
        let dir = std::env::temp_dir().join(format!("pa-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.bin");
        let data: Vec<u8> = (0..protoagent_protocol::READ_CHUNK as usize + 3)
            .map(|i| i as u8)
            .collect();
        std::fs::write(&f, &data).unwrap();
        let p = f.to_str().unwrap();
        let (mut got, mut off) = (Vec::new(), 0);
        loop {
            let c = read_chunk(p, off, u32::MAX).unwrap();
            assert_eq!(c.size, data.len() as u64);
            let b = c.bytes().unwrap();
            if b.is_empty() {
                break;
            }
            off += b.len() as u64;
            got.extend(b);
        }
        assert_eq!(got, data);
        assert!(
            read_chunk("rel/path", 0, 1).is_err(),
            "a relative path is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_files_and_stat_file_cover_metadata_symlinks_and_pagination() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("pa-listfiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("Alpha.RS"), b"fn main() {}").unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();
        symlink(dir.join("sub"), dir.join("link_dir")).unwrap();
        symlink(dir.join("missing"), dir.join("broken_link")).unwrap();

        let p = dir.to_str().unwrap();
        let all = list_files(p, 0, 0).unwrap();
        assert_eq!(all.total, 5);
        assert!(!all.truncated);
        assert!(all.parent.is_some());
        // dirs (including symlink-to-dir) come first, case-insensitive
        assert_eq!(all.entries[0].name, "link_dir");
        assert!(all.entries[0].is_dir_like());
        assert_eq!(all.entries[0].kind, protoagent_protocol::FileKind::Symlink);
        assert_eq!(all.entries[0].symlink_broken, Some(false));
        assert_eq!(all.entries[1].name, "sub");
        assert_eq!(all.entries[1].kind, protoagent_protocol::FileKind::Dir);

        let alpha = all.entries.iter().find(|e| e.name == "Alpha.RS").unwrap();
        assert_eq!(alpha.ext, "rs");
        assert_eq!(alpha.size, 12);
        assert!(!alpha.hidden);

        let hidden = all.entries.iter().find(|e| e.name == ".hidden").unwrap();
        assert!(hidden.hidden);
        assert_eq!(hidden.ext, "");

        let broken = all
            .entries
            .iter()
            .find(|e| e.name == "broken_link")
            .unwrap();
        assert_eq!(broken.kind, protoagent_protocol::FileKind::Symlink);
        assert_eq!(broken.symlink_broken, Some(true));
        assert!(!broken.is_dir_like());

        // pagination
        let p1 = list_files(p, 0, 2).unwrap();
        assert_eq!(p1.entries.len(), 2);
        assert_eq!(p1.total, 5);
        assert!(p1.truncated);
        let p2 = list_files(p, 2, 10).unwrap();
        assert_eq!(p2.entries.len(), 3);
        assert!(!p2.truncated);

        // stat_file + relative path rejection
        let st = stat_file(dir.join("Alpha.RS").to_str().unwrap()).unwrap();
        assert_eq!(st.name, "Alpha.RS");
        assert_eq!(st.size, 12);
        assert!(list_files("rel/dir", 0, 0).is_err());
        assert!(stat_file("rel/file").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_mutations_create_rename_delete_and_guard_unsafe_paths() {
        let dir = std::env::temp_dir().join(format!("pa-fsmut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sub = dir.join("folder");
        create_dir_path(sub.to_str().unwrap()).unwrap();
        assert!(sub.is_dir());

        let renamed = dir.join("folder2");
        rename_fs_path(sub.to_str().unwrap(), renamed.to_str().unwrap()).unwrap();
        assert!(!sub.exists() && renamed.is_dir());

        // overwrite refused
        let other = dir.join("other");
        create_dir_path(other.to_str().unwrap()).unwrap();
        let err = rename_fs_path(renamed.to_str().unwrap(), other.to_str().unwrap()).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("destination already exists: {}", other.display())
        );
        assert!(renamed.is_dir() && other.is_dir());

        // a file onto an existing file: refused, both contents intact
        let (fa, fb) = (dir.join("fa.txt"), dir.join("fb.txt"));
        std::fs::write(&fa, b"A").unwrap();
        std::fs::write(&fb, b"B").unwrap();
        let err = rename_fs_path(fa.to_str().unwrap(), fb.to_str().unwrap()).unwrap_err();
        assert!(
            err.to_string().starts_with("destination already exists"),
            "{err}"
        );
        assert_eq!(std::fs::read(&fa).unwrap(), b"A");
        assert_eq!(std::fs::read(&fb).unwrap(), b"B");
        let fc = dir.join("fc.txt");
        rename_fs_path(fa.to_str().unwrap(), fc.to_str().unwrap()).unwrap();
        assert!(!fa.exists());
        assert_eq!(std::fs::read(&fc).unwrap(), b"A");

        // non-empty dir requires recursive = true
        std::fs::write(renamed.join("f.txt"), b"hi").unwrap();
        assert!(delete_fs_path(&dir, renamed.to_str().unwrap(), false).is_err());
        delete_fs_path(&dir, renamed.to_str().unwrap(), true).unwrap();
        assert!(!renamed.exists());

        // safety guards: root, home, relative paths
        assert!(delete_fs_path(&dir, "/", true).is_err());
        assert!(delete_fs_path(&dir, dir.to_str().unwrap(), true).is_err());
        assert!(create_dir_path("rel/dir").is_err());
        assert!(rename_fs_path("rel/a", "/tmp/b").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_project_and_list_dirs() {
        let dir = std::env::temp_dir().join(format!("pa-proj-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("projects/.hidden")).unwrap();
        std::fs::create_dir_all(dir.join("projects/alpha")).unwrap();

        let created = create_project(&dir, "~/projects", "beta", "Demo", true).unwrap();
        let created_path = std::path::Path::new(&created);
        assert!(created_path.join(".protoagent").is_dir());
        assert!(created_path.join(".git").is_dir());

        let listing = list_dirs(&dir, "~/projects").unwrap();
        assert_eq!(listing.dirs, vec!["alpha", "beta"]);
        assert!(listing.parent.is_some());

        assert!(create_project(&dir, "~/projects", "../escape", "", false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
