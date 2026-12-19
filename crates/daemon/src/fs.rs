//! File-system helpers behind the file browser and project-picker requests.

/// Runs `git -C <dir> <args...>` via `protoagent_sys::output` so the daemon's subreaper
/// thread never steals the child PID (`ECHILD`) and git never blocks on a prompt.
fn git_output(dir: &std::path::Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    protoagent_sys::output(&mut cmd)
}

/// Same as [`git_output`], appending a path/filename argument (`&OsStr`) after `args`.
fn git_output_file(
    dir: &std::path::Path,
    args: &[&str],
    file: &std::ffi::OsStr,
) -> std::io::Result<std::process::Output> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .arg(file)
        .env("GIT_TERMINAL_PROMPT", "0");
    protoagent_sys::output(&mut cmd)
}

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
    entries.sort_by_cached_key(|e| (!e.is_dir_like(), e.name.to_lowercase(), e.name.clone()));
    let total = entries.len().min(u32::MAX as usize) as u32;
    let cap = if limit == 0 {
        protoagent_protocol::LIST_FILES_LIMIT
    } else {
        limit.min(protoagent_protocol::LIST_FILES_LIMIT)
    } as usize;
    let start = (offset as usize).min(entries.len());
    const LIST_FILES_MAX_BYTES: usize = 2 * 1024 * 1024;
    let max_end = start.saturating_add(cap).min(entries.len());
    let mut end = start;
    let mut bytes = 0usize;
    while end < max_end {
        let e = &entries[end];
        let est = 220usize
            .saturating_add(e.name.len())
            .saturating_add(e.path.len())
            .saturating_add(e.ext.len())
            .saturating_add(e.symlink_target.as_deref().map_or(0, str::len));
        if end > start && bytes.saturating_add(est) > LIST_FILES_MAX_BYTES {
            break;
        }
        bytes = bytes.saturating_add(est);
        end += 1;
    }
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
    let bytes =
        protoagent_protocol::FileChunk::decode_b64(data_b64).context("decode file payload")?;
    write_fs_bytes(path, &bytes, expected_mtime_ms)
}

/// Atomically writes raw bytes to an absolute path, preserving permissions and symlink targets.
fn write_fs_bytes(
    path: &str,
    bytes: &[u8],
    expected_mtime_ms: Option<i64>,
) -> anyhow::Result<protoagent_protocol::FileEntry> {
    use anyhow::Context;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot write to filesystem root");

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
        f.write_all(bytes)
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
        let out = git_output(&full, &["init", "-q"]).context("run git init")?;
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
    protoagent_core::store::list_dirs(home, raw)
}

/// Directory names skipped during fallback recursive project walks.
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    ".cache",
];

/// `FindFiles`: recursively lists project file paths under absolute directory `root`.
/// Uses `git ls-files` inside git repositories so `.gitignore` rules are respected automatically;
/// falls back to a bounded breadth-first walk skipping common VCS/build folders.
pub(crate) fn find_files(
    root: &str,
    limit: u32,
) -> anyhow::Result<protoagent_protocol::FindFilesResult> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    find_files_cancellable(root, limit, &cancel)
}

/// Cancellable variant of [`find_files`] that aborts promptly when `cancel` is set.
pub(crate) fn find_files_cancellable(
    root: &str,
    limit: u32,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<protoagent_protocol::FindFilesResult> {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "request cancelled");
    let root_path = Path::new(root);
    anyhow::ensure!(root_path.is_absolute(), "not an absolute path: {root}");
    anyhow::ensure!(root_path.is_dir(), "not a directory: {root}");

    const FIND_FILES_MAX_BYTES: usize = 2 * 1024 * 1024;
    let cap = if limit == 0 {
        protoagent_protocol::FIND_FILES_LIMIT
    } else {
        limit.min(20_000)
    } as usize;

    // Fast path: git repository (`--cached --others --exclude-standard` honors .gitignore).
    if let Ok(out) = git_output(
        root_path,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    ) {
        if out.status.success() {
            let mut files = Vec::new();
            let mut bytes = 0usize;
            let mut truncated = false;
            for (idx, chunk) in out.stdout.split(|&b| b == 0).enumerate() {
                if idx.is_multiple_of(64) && cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("request cancelled");
                }
                if chunk.is_empty() {
                    continue;
                }
                let rel = String::from_utf8_lossy(chunk).into_owned();
                // Skip tracked files that were deleted in the working tree.
                if !root_path.join(&rel).is_file() {
                    continue;
                }
                let est = rel.len().saturating_add(4);
                if files.len() >= cap
                    || (!files.is_empty() && bytes.saturating_add(est) > FIND_FILES_MAX_BYTES)
                {
                    truncated = true;
                    break;
                }
                bytes = bytes.saturating_add(est);
                files.push(rel);
            }
            return Ok(protoagent_protocol::FindFilesResult {
                root: root.to_string(),
                files,
                truncated,
            });
        }
    }

    // Fallback: bounded breadth-first walk skipping common VCS and build directories.
    let mut files = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    let mut queue = VecDeque::new();
    queue.push_back(root_path.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("request cancelled");
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = rd.filter_map(Result::ok).collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("request cancelled");
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name_s.as_ref()) {
                    queue.push_back(entry.path());
                }
            } else if ft.is_file() {
                if let Ok(rel) = entry.path().strip_prefix(root_path) {
                    if files.len() >= cap {
                        truncated = true;
                        break;
                    }
                    let rel_s = rel.to_string_lossy().into_owned();
                    let est = rel_s.len().saturating_add(4);
                    if !files.is_empty() && bytes.saturating_add(est) > FIND_FILES_MAX_BYTES {
                        truncated = true;
                        break;
                    }
                    bytes = bytes.saturating_add(est);
                    files.push(rel_s);
                }
            }
        }
        if truncated {
            break;
        }
    }
    Ok(protoagent_protocol::FindFilesResult {
        root: root.to_string(),
        files,
        truncated,
    })
}

/// Truncates a line preview to at most `max_chars` Unicode scalar values.
fn clip_preview(line: &str, max_chars: usize) -> String {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

enum SearchMatcher<'a> {
    Literal {
        exact: &'a str,
        lower: String,
        case_sensitive: bool,
    },
    Regex(regex::Regex),
}

impl<'a> SearchMatcher<'a> {
    fn new(query: &'a str, case_sensitive: bool, use_regex: bool) -> anyhow::Result<Self> {
        if use_regex {
            let re = regex::RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|e| anyhow::anyhow!("invalid regex: {e}"))?;
            Ok(Self::Regex(re))
        } else {
            let lower = if case_sensitive {
                String::new()
            } else {
                query.to_lowercase()
            };
            Ok(Self::Literal {
                exact: query,
                lower,
                case_sensitive,
            })
        }
    }

    fn find_col(&self, line: &str) -> Option<u32> {
        match self {
            Self::Literal {
                exact,
                lower,
                case_sensitive,
            } => {
                if *case_sensitive {
                    line.find(exact)
                        .map(|byte_idx| line[..byte_idx].chars().count() as u32)
                } else {
                    let hay = line.to_lowercase();
                    hay.find(lower.as_str())
                        .map(|byte_idx| hay[..byte_idx].chars().count() as u32)
                }
            }
            Self::Regex(re) => re
                .find(line)
                .map(|m| line[..m.start()].chars().count() as u32),
        }
    }
}

/// Simple glob matcher supporting comma-separated patterns (`*.rs, src/**/*.toml`), `*`, `**`, `?`.
fn glob_matches(spec: &str, rel_path: &str) -> bool {
    let spec = spec.trim();
    if spec.is_empty() {
        return true;
    }
    let norm = rel_path.replace('\\', "/");
    let fname = norm.rsplit('/').next().unwrap_or(&norm);
    spec.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .any(|pat| {
            if pat.contains('/') {
                glob_match_single(pat, &norm)
            } else {
                glob_match_single(pat, fname) || glob_match_single(pat, &norm)
            }
        })
}

fn next_char(s: &str, idx: usize) -> Option<(char, usize)> {
    let c = s[idx..].chars().next()?;
    Some((c, idx + c.len_utf8()))
}

/// Iterative O(1)-space glob matcher with `*` (non-`/`) and `**` (any char) bookmarks.
fn glob_match_single(pattern: &str, text: &str) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut single: Option<(usize, usize)> = None;
    let mut double: Option<(usize, usize)> = None;
    while ti < text.len() {
        if let Some((pc, next_pi)) = next_char(pattern, pi) {
            if pc == '*' {
                let mut end = next_pi;
                let mut stars = 1usize;
                while let Some(('*', n)) = next_char(pattern, end) {
                    end = n;
                    stars += 1;
                }
                if stars >= 2 {
                    double = Some((end, ti));
                    single = None;
                } else {
                    single = Some((end, ti));
                }
                pi = end;
                continue;
            }
            if let Some((tc, next_ti)) = next_char(text, ti) {
                if pc == tc || (pc == '?' && tc != '/') {
                    pi = next_pi;
                    ti = next_ti;
                    continue;
                }
            }
        }
        if let Some((sp, st)) = single {
            if let Some((tc, next_st)) = next_char(text, st) {
                if tc != '/' {
                    single = Some((sp, next_st));
                    pi = sp;
                    ti = next_st;
                    continue;
                }
            }
        }
        if let Some((dp, dt)) = double {
            if let Some((_, next_dt)) = next_char(text, dt) {
                double = Some((dp, next_dt));
                single = None;
                pi = dp;
                ti = next_dt;
                continue;
            }
        }
        return false;
    }
    while let Some(('*', next_pi)) = next_char(pattern, pi) {
        pi = next_pi;
    }
    pi == pattern.len()
}

struct SearchOpts<'a> {
    matcher: &'a SearchMatcher<'a>,
    max_file_bytes: Option<u64>,
    cap: usize,
}

/// Scans one file line by line, pushing matches into `out` up to `opts.cap`.
/// Returns `false` if aborted early via `cancel`.
fn search_one_file(
    path: &std::path::Path,
    opts: &SearchOpts<'_>,
    out: &mut Vec<protoagent_protocol::FileSearchMatch>,
    truncated: &mut bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> bool {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    use std::sync::atomic::Ordering;

    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return true;
    };
    if !meta.is_file() {
        return true;
    }
    if opts.max_file_bytes.is_some_and(|max_b| meta.len() > max_b) {
        return true;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return true;
    };
    // Skip binary files by checking the first 4 KiB for NUL bytes.
    let mut probe = [0u8; 4096];
    let n = f.read(&mut probe).unwrap_or(0);
    if probe[..n].contains(&0) {
        return true;
    }
    if f.seek(SeekFrom::Start(0)).is_err() {
        return true;
    }

    let path_str = path.to_string_lossy().into_owned();
    let mut reader = BufReader::new(f);
    let mut buf = Vec::new();
    let mut line_no: u32 = 0;
    let mut offset: u64 = 0;
    loop {
        if line_no.is_multiple_of(256) && cancel.load(Ordering::Relaxed) {
            return false;
        }
        buf.clear();
        let Ok(read) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if read == 0 {
            break;
        }
        line_no = line_no.saturating_add(1);
        let line_str = String::from_utf8_lossy(&buf);
        if let Some(col) = opts.matcher.find_col(&line_str) {
            if out.len() >= opts.cap {
                *truncated = true;
                break;
            }
            out.push(protoagent_protocol::FileSearchMatch {
                path: path_str.clone(),
                line: line_no,
                col,
                offset,
                text: clip_preview(&line_str, 200),
            });
        }
        offset = offset.saturating_add(read as u64);
    }
    true
}

/// `SearchFiles`: searches UTF-8 text files under absolute directory `root` (or streams a single
/// file when `root` points to a regular file, including files larger than 2 MiB).
#[allow(dead_code)]
pub(crate) fn search_files(
    root: &str,
    query: &str,
    case_sensitive: bool,
    use_regex: bool,
    include_glob: &str,
    limit: u32,
) -> anyhow::Result<protoagent_protocol::SearchFilesResult> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    search_files_cancellable(
        root,
        query,
        case_sensitive,
        use_regex,
        include_glob,
        limit,
        &cancel,
    )
}

/// Cancellable variant of [`search_files`] that aborts promptly when `cancel` is set.
pub(crate) fn search_files_cancellable(
    root: &str,
    query: &str,
    case_sensitive: bool,
    use_regex: bool,
    include_glob: &str,
    limit: u32,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<protoagent_protocol::SearchFilesResult> {
    search_files_listing(
        root,
        query,
        case_sensitive,
        use_regex,
        include_glob,
        limit,
        SEARCH_LIST_LIMIT,
        cancel,
    )
}

/// Files a project search reads at most: the rest makes the result `truncated`.
const SEARCH_LIST_LIMIT: u32 = 10_000;

/// `search_files` over at most `list_limit` files of a directory.
#[allow(clippy::too_many_arguments)]
fn search_files_listing(
    root: &str,
    query: &str,
    case_sensitive: bool,
    use_regex: bool,
    include_glob: &str,
    limit: u32,
    list_limit: u32,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<protoagent_protocol::SearchFilesResult> {
    use std::path::Path;
    use std::sync::atomic::Ordering;

    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "request cancelled");
    let root_path = Path::new(root);
    anyhow::ensure!(root_path.is_absolute(), "not an absolute path: {root}");
    if query.is_empty() {
        return Ok(protoagent_protocol::SearchFilesResult::default());
    }

    let cap = if limit == 0 {
        protoagent_protocol::SEARCH_FILES_LIMIT
    } else {
        limit.min(2_000)
    } as usize;
    let matcher = SearchMatcher::new(query, case_sensitive, use_regex)?;

    let mut matches = Vec::new();
    let mut truncated = false;

    if root_path.is_file() {
        let opts = SearchOpts {
            matcher: &matcher,
            max_file_bytes: None,
            cap,
        };
        if !search_one_file(root_path, &opts, &mut matches, &mut truncated, cancel) {
            anyhow::bail!("request cancelled");
        }
        return Ok(protoagent_protocol::SearchFilesResult { matches, truncated });
    }

    anyhow::ensure!(root_path.is_dir(), "not a file or directory: {root}");
    let opts = SearchOpts {
        matcher: &matcher,
        max_file_bytes: Some(protoagent_protocol::MAX_WRITE_FILE as u64),
        cap,
    };
    let listed = find_files_cancellable(root, list_limit, cancel)?;
    // files past the listing limit were not searched
    truncated |= listed.truncated;
    for rel in listed.files {
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("request cancelled");
        }
        if !glob_matches(include_glob, &rel) {
            continue;
        }
        if matches.len() >= cap {
            truncated = true;
            break;
        }
        if !search_one_file(
            &root_path.join(&rel),
            &opts,
            &mut matches,
            &mut truncated,
            cancel,
        ) {
            anyhow::bail!("request cancelled");
        }
    }

    Ok(protoagent_protocol::SearchFilesResult { matches, truncated })
}

/// `ReplaceInFiles`: atomically replaces all occurrences of `query` with `replacement` across
/// UTF-8 text files under `root` (filtered by `include_glob` or explicit `paths`).
pub(crate) fn replace_in_files(
    root: &str,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    use_regex: bool,
    include_glob: &str,
    paths: &[String],
) -> anyhow::Result<protoagent_protocol::ReplaceFilesResult> {
    use std::path::{Path, PathBuf};

    let root_path = Path::new(root);
    anyhow::ensure!(root_path.is_absolute(), "not an absolute path: {root}");
    anyhow::ensure!(root_path.is_dir(), "not a directory: {root}");
    anyhow::ensure!(!query.is_empty(), "search query must not be empty");

    let pattern = if use_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| anyhow::anyhow!("invalid regex: {e}"))?;

    let canon_root = std::fs::canonicalize(root_path)?;
    let targets: Vec<PathBuf> = if paths.is_empty() {
        find_files(root, SEARCH_LIST_LIMIT)?
            .files
            .into_iter()
            .filter(|rel| glob_matches(include_glob, rel))
            .map(|rel| root_path.join(rel))
            .collect()
    } else {
        let mut out = Vec::with_capacity(paths.len());
        for raw in paths {
            let p = Path::new(raw);
            anyhow::ensure!(p.is_absolute(), "not an absolute path: {raw}");
            let canon = std::fs::canonicalize(p)?;
            anyhow::ensure!(
                canon.starts_with(&canon_root),
                "path escapes project root: {raw}"
            );
            out.push(p.to_path_buf());
        }
        out
    };

    let max_bytes = protoagent_protocol::MAX_WRITE_FILE as u64;
    let mut files_changed = 0u32;
    let mut replacements = 0u32;
    let mut changed_paths = Vec::new();

    for path in targets {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > max_bytes {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let count = re.find_iter(&text).count();
        if count == 0 {
            continue;
        }
        let replaced = if use_regex {
            re.replace_all(&text, replacement)
        } else {
            re.replace_all(&text, regex::NoExpand(replacement))
        };
        if replaced.as_ref() == text.as_str() {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        write_fs_bytes(&path_str, replaced.as_bytes(), None)?;
        files_changed = files_changed.saturating_add(1);
        replacements = replacements.saturating_add(count as u32);
        changed_paths.push(path_str);
    }

    Ok(protoagent_protocol::ReplaceFilesResult {
        files_changed,
        replacements,
        changed_paths,
    })
}

/// Parses `git diff -U0` hunk headers into per-line [`protoagent_protocol::GitLineChange`] entries,
/// capping `lines` at [`protoagent_protocol::GIT_DIFF_MAX_LINES`] while keeping full summary counts.
#[cfg(test)]
fn parse_git_hunks(
    diff_u0: &str,
) -> (Vec<protoagent_protocol::GitLineChange>, bool, u32, u32, u32) {
    use protoagent_protocol::{GitLineChange, GitLineKind, GIT_DIFF_MAX_LINES};

    fn parse_range(spec: &str) -> Option<(u32, u32)> {
        if let Some((start_s, count_s)) = spec.split_once(',') {
            Some((start_s.parse().ok()?, count_s.parse().ok()?))
        } else {
            Some((spec.parse().ok()?, 1))
        }
    }

    let mut lines = Vec::new();
    let mut lines_truncated = false;
    let (mut added, mut modified, mut deleted) = (0u32, 0u32, 0u32);
    let mut push_range = |start: u32, count: u32, kind: GitLineKind| {
        let room = GIT_DIFF_MAX_LINES.saturating_sub(lines.len());
        let take = (count as usize).min(room);
        if take < count as usize {
            lines_truncated = true;
        }
        for i in 0..take {
            lines.push(GitLineChange {
                line: start.saturating_add(i as u32),
                kind,
            });
        }
    };
    for raw in diff_u0.lines() {
        let Some(rest) = raw.strip_prefix("@@ -") else {
            continue;
        };
        let Some((header, _)) = rest.split_once(" @@") else {
            continue;
        };
        let Some((old_spec, new_spec)) = header.split_once(" +") else {
            continue;
        };
        let (Some((_, old_count)), Some((new_start, new_count))) =
            (parse_range(old_spec), parse_range(new_spec))
        else {
            continue;
        };
        if old_count == 0 && new_count > 0 {
            push_range(new_start, new_count, GitLineKind::Added);
            added = added.saturating_add(new_count);
        } else if new_count == 0 && old_count > 0 {
            push_range(new_start.max(1), 1, GitLineKind::Deleted);
            deleted = deleted.saturating_add(old_count);
        } else if old_count > 0 && new_count > 0 {
            let mod_count = old_count.min(new_count);
            push_range(new_start, mod_count, GitLineKind::Modified);
            modified = modified.saturating_add(mod_count);
            if new_count > old_count {
                let extra = new_count - old_count;
                push_range(
                    new_start.saturating_add(mod_count),
                    extra,
                    GitLineKind::Added,
                );
                added = added.saturating_add(extra);
            } else if old_count > new_count {
                deleted = deleted.saturating_add(old_count - new_count);
            }
        }
    }
    (lines, lines_truncated, added, modified, deleted)
}

/// Parses per-line change markers directly from `git diff -U3` unified output, avoiding a
/// second `git diff -U0` process spawn.
fn parse_git_unified(
    diff_u3: &str,
) -> (Vec<protoagent_protocol::GitLineChange>, bool, u32, u32, u32) {
    use protoagent_protocol::{GitLineChange, GitLineKind, GIT_DIFF_MAX_LINES};

    fn parse_new_start(raw: &str) -> Option<u32> {
        let rest = raw.strip_prefix("@@ -")?;
        let (header, _) = rest.split_once(" @@")?;
        let (_, new_spec) = header.split_once(" +")?;
        let start_s = new_spec.split_once(',').map_or(new_spec, |(s, _)| s);
        start_s.parse().ok()
    }

    let mut lines = Vec::new();
    let mut lines_truncated = false;
    let (mut added, mut modified, mut deleted) = (0u32, 0u32, 0u32);
    let mut push_range = |start: u32, count: u32, kind: GitLineKind| {
        let room = GIT_DIFF_MAX_LINES.saturating_sub(lines.len());
        let take = (count as usize).min(room);
        if take < count as usize {
            lines_truncated = true;
        }
        for i in 0..take {
            lines.push(GitLineChange {
                line: start.saturating_add(i as u32),
                kind,
            });
        }
    };
    let flush = |block_start: u32,
                 del_count: &mut u32,
                 add_count: &mut u32,
                 push_range: &mut dyn FnMut(u32, u32, GitLineKind),
                 added: &mut u32,
                 modified: &mut u32,
                 deleted: &mut u32| {
        if *del_count == 0 && *add_count == 0 {
            return;
        }
        if *del_count == 0 {
            push_range(block_start, *add_count, GitLineKind::Added);
            *added = added.saturating_add(*add_count);
        } else if *add_count == 0 {
            push_range(
                block_start.saturating_sub(1).max(1),
                1,
                GitLineKind::Deleted,
            );
            *deleted = deleted.saturating_add(*del_count);
        } else {
            let mod_count = (*del_count).min(*add_count);
            push_range(block_start, mod_count, GitLineKind::Modified);
            *modified = modified.saturating_add(mod_count);
            if *add_count > *del_count {
                let extra = *add_count - *del_count;
                push_range(
                    block_start.saturating_add(mod_count),
                    extra,
                    GitLineKind::Added,
                );
                *added = added.saturating_add(extra);
            } else if *del_count > *add_count {
                *deleted = deleted.saturating_add(*del_count - *add_count);
            }
        }
        *del_count = 0;
        *add_count = 0;
    };

    let mut in_hunk = false;
    let mut new_line = 0u32;
    let mut block_start = 0u32;
    let mut del_count = 0u32;
    let mut add_count = 0u32;
    for raw in diff_u3.lines() {
        if let Some(start) = parse_new_start(raw) {
            flush(
                block_start,
                &mut del_count,
                &mut add_count,
                &mut push_range,
                &mut added,
                &mut modified,
                &mut deleted,
            );
            in_hunk = true;
            new_line = start;
            continue;
        }
        if !in_hunk {
            continue;
        }
        if raw.starts_with('\\') {
            continue;
        }
        if raw.starts_with('-') {
            if add_count > 0 {
                flush(
                    block_start,
                    &mut del_count,
                    &mut add_count,
                    &mut push_range,
                    &mut added,
                    &mut modified,
                    &mut deleted,
                );
            }
            if del_count == 0 {
                block_start = new_line;
            }
            del_count = del_count.saturating_add(1);
        } else if raw.starts_with('+') {
            if del_count == 0 && add_count == 0 {
                block_start = new_line;
            }
            add_count = add_count.saturating_add(1);
            new_line = new_line.saturating_add(1);
        } else if raw.starts_with(' ') || raw.is_empty() {
            flush(
                block_start,
                &mut del_count,
                &mut add_count,
                &mut push_range,
                &mut added,
                &mut modified,
                &mut deleted,
            );
            new_line = new_line.saturating_add(1);
        } else {
            flush(
                block_start,
                &mut del_count,
                &mut add_count,
                &mut push_range,
                &mut added,
                &mut modified,
                &mut deleted,
            );
            in_hunk = false;
        }
    }
    flush(
        block_start,
        &mut del_count,
        &mut add_count,
        &mut push_range,
        &mut added,
        &mut modified,
        &mut deleted,
    );
    (lines, lines_truncated, added, modified, deleted)
}

/// `GitFileDiff`: computes per-line working-tree diff markers against `HEAD` for absolute `path`.
pub(crate) fn git_file_diff(path: &str) -> anyhow::Result<protoagent_protocol::GitFileDiffResult> {
    use std::path::Path;

    let p = Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    let Some(parent) = p.parent() else {
        return Ok(protoagent_protocol::GitFileDiffResult::default());
    };
    let Some(file_name) = p.file_name() else {
        return Ok(protoagent_protocol::GitFileDiffResult::default());
    };
    if !parent.is_dir() {
        return Ok(protoagent_protocol::GitFileDiffResult::default());
    }

    // `ls-files --error-unmatch` fails both outside a git work tree and for untracked files.
    let tracked = git_output_file(parent, &["ls-files", "--error-unmatch", "--"], file_name)
        .is_ok_and(|o| o.status.success());
    if !tracked {
        return Ok(protoagent_protocol::GitFileDiffResult::default());
    }

    let Ok(out) = git_output_file(
        parent,
        &["diff", "--no-color", "-U3", "HEAD", "--"],
        file_name,
    ) else {
        return Ok(protoagent_protocol::GitFileDiffResult {
            tracked: true,
            ..Default::default()
        });
    };
    if !out.status.success() {
        return Ok(protoagent_protocol::GitFileDiffResult {
            tracked: true,
            ..Default::default()
        });
    }
    let u3_text = String::from_utf8_lossy(&out.stdout);
    let (lines, lines_truncated, added, modified, deleted) = parse_git_unified(&u3_text);

    let unified = if added > 0 || modified > 0 || deleted > 0 {
        const MAX_UNIFIED_BYTES: usize = 128 * 1024;
        if u3_text.len() <= MAX_UNIFIED_BYTES {
            u3_text.into_owned()
        } else {
            let mut end = MAX_UNIFIED_BYTES;
            while !u3_text.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            format!("{}\n... (diff truncated)\n", &u3_text[..end])
        }
    } else {
        String::new()
    };

    Ok(protoagent_protocol::GitFileDiffResult {
        tracked: true,
        lines,
        lines_truncated,
        added,
        modified,
        deleted,
        unified,
    })
}

/// Maximum number of working-tree status entries returned by [`git_repo_status`].
const MAX_GIT_STATUS_ENTRIES: usize = 10_000;
/// Maximum estimated JSON bytes returned by [`git_repo_status`].
const MAX_GIT_STATUS_BYTES: usize = 2 * 1024 * 1024;

/// `GitRepoStatus`: maps absolute file paths to working-tree git status (`M`/`A`/`U`/`D`/`R`)
/// for the repository containing `root`.
pub(crate) fn git_repo_status(
    root: &str,
) -> anyhow::Result<protoagent_protocol::GitRepoStatusResult> {
    use protoagent_protocol::{GitFileStatus, GitRepoStatusResult};
    use std::path::Path;

    let p = Path::new(root);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {root}");
    if !p.is_dir() {
        return Ok(GitRepoStatusResult::default());
    }

    let top = git_output(p, &["rev-parse", "--show-toplevel"]);
    let Ok(top_out) = top else {
        return Ok(GitRepoStatusResult::default());
    };
    if !top_out.status.success() {
        return Ok(GitRepoStatusResult::default());
    }
    let toplevel = String::from_utf8_lossy(&top_out.stdout).trim().to_string();
    if toplevel.is_empty() {
        return Ok(GitRepoStatusResult::default());
    }
    let top_path = Path::new(&toplevel);

    let out = git_output(
        top_path,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )?;
    if !out.status.success() {
        return Ok(GitRepoStatusResult::default());
    }

    let mut entries = std::collections::BTreeMap::new();
    let mut bytes = 0usize;
    let mut parts = out.stdout.split(|&b| b == 0).peekable();
    while let Some(rec) = parts.next() {
        if entries.len() >= MAX_GIT_STATUS_ENTRIES {
            break;
        }
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let rel = String::from_utf8_lossy(&rec[3..]);
        if matches!(x, 'R' | 'C') {
            // In `-z` mode, rename/copy emits `R  new_path\0old_path\0`; skip old_path.
            let _ = parts.next();
        }
        if x == '!' && y == '!' {
            continue;
        }
        let status = match (x, y) {
            ('?', '?') => GitFileStatus::Untracked,
            ('R', _) | (_, 'R') => GitFileStatus::Renamed,
            ('D', _) | (_, 'D') => GitFileStatus::Deleted,
            ('A', _) => GitFileStatus::Added,
            _ => GitFileStatus::Modified,
        };
        let abs = top_path.join(rel.as_ref()).to_string_lossy().into_owned();
        let est = abs.len().saturating_add(20);
        if !entries.is_empty() && bytes.saturating_add(est) > MAX_GIT_STATUS_BYTES {
            break;
        }
        bytes = bytes.saturating_add(est);
        entries.insert(abs, status);
    }

    Ok(GitRepoStatusResult { entries })
}

/// `GitRevertFile`: reverts a tracked file at absolute `path` back to `HEAD`.
pub(crate) fn git_revert_file(path: &str) -> anyhow::Result<()> {
    use std::path::Path;

    let p = Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    let parent = p
        .parent()
        .filter(|d| d.is_dir())
        .ok_or_else(|| anyhow::anyhow!("parent directory does not exist: {path}"))?;
    let file_name = p
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("not a file path: {path}"))?;

    let tracked = git_output_file(parent, &["ls-files", "--error-unmatch", "--"], file_name)
        .is_ok_and(|o| o.status.success());
    anyhow::ensure!(tracked, "file is not tracked by git: {path}");

    let out = git_output_file(parent, &["checkout", "HEAD", "--"], file_name)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "git checkout failed{}",
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        );
    }
    Ok(())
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
        assert_eq!(listing.project_dirs, vec!["beta"]);
        assert!(listing.parent.is_some());

        assert!(create_project(&dir, "~/projects", "../escape", "", false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_search_and_git_file_diff_work_end_to_end() {
        use protoagent_protocol::GitLineKind;

        let dir = std::env::temp_dir().join(format!("pa-fssearch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();

        let git = |args: &[&str]| {
            let out = git_output(&dir, args).unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["init"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);

        std::fs::write(dir.join(".gitignore"), "target/\nignored.txt\n").unwrap();
        std::fs::write(dir.join("target/out.txt"), "needle in target\n").unwrap();
        std::fs::write(dir.join("ignored.txt"), "needle ignored\n").unwrap();
        std::fs::write(dir.join("src/main.rs"), "line1\nline2\nline3\nline4\n").unwrap();
        std::fs::write(dir.join("src/bin.dat"), b"needle\0binary\n").unwrap();
        git(&["add", ".gitignore", "src/main.rs"]);
        git(&["commit", "-m", "init"]);

        // Modify line2, delete line4, add line5
        std::fs::write(
            dir.join("src/main.rs"),
            "line1\nline2_NEEDLE\nline3\nline5_added\n",
        )
        .unwrap();

        let found = find_files(dir.to_str().unwrap(), 0).unwrap();
        assert!(!found.truncated);
        assert!(found.files.iter().any(|f| f == "src/main.rs"));
        assert!(!found.files.iter().any(|f| f.contains("target")));
        assert!(!found.files.iter().any(|f| f == "ignored.txt"));

        // Case-insensitive directory search skips binary & ignored files
        let hits = search_files(dir.to_str().unwrap(), "needle", false, false, "", 0).unwrap();
        assert_eq!(hits.matches.len(), 1);
        assert_eq!(hits.matches[0].line, 2);
        assert_eq!(hits.matches[0].col, 6);
        assert_eq!(hits.matches[0].offset, 6);

        // Case-sensitive search misses lowercase
        let none = search_files(dir.to_str().unwrap(), "needle", true, false, "", 0).unwrap();
        assert!(none.matches.is_empty());

        // Single-file search works directly on a file path
        let single = search_files(
            dir.join("src/main.rs").to_str().unwrap(),
            "added",
            true,
            false,
            "",
            0,
        )
        .unwrap();
        assert_eq!(single.matches.len(), 1);
        assert_eq!(single.matches[0].line, 4);

        // Git file diff detects modified + added/deleted lines and produces unified diff
        let diff = git_file_diff(dir.join("src/main.rs").to_str().unwrap()).unwrap();
        assert!(diff.tracked);
        assert!(diff
            .lines
            .iter()
            .any(|l| l.line == 2 && l.kind == GitLineKind::Modified));
        assert!(diff.modified >= 1);
        assert!(diff.unified.contains("+line2_NEEDLE"));

        // Untracked file returns tracked = false
        std::fs::write(dir.join("src/new.rs"), "hello\n").unwrap();
        let untracked = git_file_diff(dir.join("src/new.rs").to_str().unwrap()).unwrap();
        assert!(!untracked.tracked);

        // GitRepoStatus reports modified and untracked files
        let st = git_repo_status(dir.to_str().unwrap()).unwrap();
        let main_abs = std::fs::canonicalize(dir.join("src/main.rs"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let new_abs = std::fs::canonicalize(dir.join("src/new.rs"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            st.entries.get(&main_abs),
            Some(&protoagent_protocol::GitFileStatus::Modified)
        );
        assert_eq!(
            st.entries.get(&new_abs),
            Some(&protoagent_protocol::GitFileStatus::Untracked)
        );

        // GitRevertFile rejects untracked files and reverts tracked files back to HEAD
        assert!(git_revert_file(dir.join("src/new.rs").to_str().unwrap()).is_err());
        git_revert_file(dir.join("src/main.rs").to_str().unwrap()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
            "line1\nline2\nline3\nline4\n"
        );
        let st_after = git_repo_status(dir.to_str().unwrap()).unwrap();
        assert!(!st_after.entries.contains_key(&main_abs));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files past the listing limit are not searched: the result says it is incomplete.
    #[test]
    fn search_past_the_listing_limit_is_truncated() {
        let dir = std::env::temp_dir().join(format!("pa-fstrunc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.join(name), "nothing here\n").unwrap();
        }
        let root = dir.to_str().unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let r = search_files_listing(root, "NEEDLE", false, false, "", 0, 2, &cancel).unwrap();
        assert!(r.matches.is_empty());
        assert!(r.truncated, "one file was never read");
        let all = search_files_listing(root, "NEEDLE", false, false, "", 0, 100, &cancel).unwrap();
        assert!(!all.truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_regex_glob_and_replace_in_files() {
        let dir = std::env::temp_dir().join(format!("pa-fsreplace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "let foo_1 = 10;\nlet foo_2 = 20;\n").unwrap();
        std::fs::write(dir.join("src/b.toml"), "foo_1 = 99\n").unwrap();
        std::fs::write(dir.join("src/bin.dat"), b"foo_1\0binary").unwrap();
        let root = dir.to_str().unwrap();

        // Regex + glob include
        let hits = search_files(root, r"foo_\d+", true, true, "*.rs", 0).unwrap();
        assert_eq!(hits.matches.len(), 2);
        assert!(hits.matches.iter().all(|m| m.path.ends_with("a.rs")));

        // Comma-separated globs match both .rs and .toml (still skipping binary)
        let both = search_files(root, r"foo_\d+", true, true, "*.rs, *.toml", 0).unwrap();
        assert_eq!(both.matches.len(), 3);

        // Invalid regex returns a clean error
        assert!(search_files(root, "[unclosed", true, true, "", 0).is_err());

        // Atomic regex replace scoped to *.rs
        let rep = replace_in_files(root, r"foo_(\d+)", "bar_$1", true, true, "*.rs", &[]).unwrap();
        assert_eq!(rep.files_changed, 1);
        assert_eq!(rep.replacements, 2);
        assert_eq!(
            std::fs::read_to_string(dir.join("src/a.rs")).unwrap(),
            "let bar_1 = 10;\nlet bar_2 = 20;\n"
        );
        // .toml untouched
        assert_eq!(
            std::fs::read_to_string(dir.join("src/b.toml")).unwrap(),
            "foo_1 = 99\n"
        );

        // Path escaping root is rejected
        let escape = replace_in_files(
            root,
            "foo",
            "bar",
            true,
            false,
            "",
            &["/etc/hosts".to_string()],
        );
        assert!(escape.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_git_hunks_caps_lines_and_preserves_full_counts() {
        let (lines, truncated, added, modified, deleted) =
            parse_git_hunks("@@ -1,160000 +1,160000 @@\n");
        assert_eq!(lines.len(), protoagent_protocol::GIT_DIFF_MAX_LINES);
        assert!(truncated);
        assert_eq!(added, 0);
        assert_eq!(modified, 160_000);
        assert_eq!(deleted, 0);

        let res = protoagent_protocol::GitFileDiffResult {
            tracked: true,
            lines,
            lines_truncated: truncated,
            added,
            modified,
            deleted,
            unified: String::new(),
        };
        let encoded = serde_json::to_vec(&res).unwrap();
        assert!(encoded.len() < protoagent_protocol::MAX_FRAME as usize);
    }

    #[test]
    fn parse_git_hunks_mixed_and_delete_hunks_across_cap() {
        use protoagent_protocol::GitLineKind;
        let (lines, truncated, added, modified, deleted) =
            parse_git_hunks("@@ -1,5000 +1,12000 @@\n@@ -5001,10 +12000,0 @@\n");
        assert_eq!(lines.len(), protoagent_protocol::GIT_DIFF_MAX_LINES);
        assert!(truncated);
        assert_eq!(modified, 5_000);
        assert_eq!(added, 7_000);
        assert_eq!(deleted, 10);
        assert_eq!(lines[0].kind, GitLineKind::Modified);
        assert_eq!(lines[4_999].kind, GitLineKind::Modified);
        assert_eq!(lines[5_000].kind, GitLineKind::Added);
    }

    #[test]
    fn git_file_diff_large_file_stays_below_max_frame() {
        use std::fmt::Write as _;
        let dir = std::env::temp_dir().join(format!("pa-fsbigdiff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.txt");

        let total_lines = 155_000usize;
        let mut old_content = String::with_capacity(total_lines * 8);
        let mut new_content = String::with_capacity(total_lines * 8);
        for i in 0..total_lines {
            let _ = writeln!(old_content, "a{i}");
            let _ = writeln!(new_content, "b{i}");
        }
        std::fs::write(&file, &old_content).unwrap();

        let git = |args: &[&str]| {
            let out = git_output(&dir, args).expect("git");
            assert!(out.status.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["add", "big.txt"]);
        git(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        std::fs::write(&file, &new_content).unwrap();

        let diff = git_file_diff(file.to_str().unwrap()).unwrap();
        assert!(diff.tracked);
        assert_eq!(diff.lines.len(), protoagent_protocol::GIT_DIFF_MAX_LINES);
        assert!(diff.lines_truncated);
        assert_eq!(diff.modified, total_lines as u32);
        let encoded = serde_json::to_vec(&diff).unwrap();
        assert!(
            encoded.len() < protoagent_protocol::MAX_FRAME as usize,
            "encoded diff too large: {} bytes",
            encoded.len()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_match_single_matches_dp_across_edge_cases() {
        fn dp_match(pattern: &str, text: &str) -> bool {
            let p: Vec<char> = pattern.chars().collect();
            let t: Vec<char> = text.chars().collect();
            let (pn, tn) = (p.len(), t.len());
            let mut dp = vec![vec![false; tn + 1]; pn + 1];
            dp[0][0] = true;
            for i in 1..=pn {
                if p[i - 1] == '*' {
                    dp[i][0] = dp[i - 1][0];
                }
            }
            for i in 1..=pn {
                let is_double = p[i - 1] == '*' && i >= 2 && p[i - 2] == '*';
                for j in 1..=tn {
                    if p[i - 1] == '*' {
                        dp[i][j] = dp[i - 1][j] || (dp[i][j - 1] && (is_double || t[j - 1] != '/'));
                    } else if p[i - 1] == '?' {
                        dp[i][j] = t[j - 1] != '/' && dp[i - 1][j - 1];
                    } else {
                        dp[i][j] = p[i - 1] == t[j - 1] && dp[i - 1][j - 1];
                    }
                }
            }
            dp[pn][tn]
        }

        let patterns = [
            "",
            "*",
            "**",
            "***",
            "?",
            "*.rs",
            "src/**/*.toml",
            "a*b/c",
            "**/b/*c",
            "a/**/b/*.rs",
            "a/**/b",
            "a**b*c",
            "прив?т*",
        ];
        let texts = [
            "",
            "a",
            "/",
            "main.rs",
            "src/main.rs",
            "src/Cargo.toml",
            "src/a/b/Cargo.toml",
            "aXbb/c",
            "a/b/c",
            "x/b/y/b/zc",
            "x/b/y/b/z/c",
            "a/x/b/y/b/foo.rs",
            "a/b",
            "a//b",
            "a/x/b",
            "ax/by/bc",
            "ax/b/c",
            "привет-мир",
            "прив/т",
        ];
        for pat in patterns {
            for text in texts {
                assert_eq!(
                    glob_match_single(pat, text),
                    dp_match(pat, text),
                    "mismatch for pat={pat:?} text={text:?}"
                );
            }
        }
    }

    #[test]
    fn parse_git_unified_handles_all_hunk_shapes() {
        use protoagent_protocol::GitLineKind;

        let u3 = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,5 +1,4 @@
-gone1
 stay2
+ins3
-old4a
-old4b
+new4a
 stay5
@@ -10,2 +9,3 @@
 ctx
-del_last
+add1
+add2
\\ No newline at end of file
";
        let (lines, truncated, added, modified, deleted) = parse_git_unified(u3);
        assert!(!truncated);
        // gone1 -> Deleted(1); ins3 -> Added(2); old4a/old4b -> new4a: Modified(3) + deleted=1;
        // del_last -> add1/add2: Modified(10) + Added(11).
        assert_eq!((added, modified, deleted), (2, 2, 2));
        assert_eq!(
            lines.iter().map(|l| (l.line, l.kind)).collect::<Vec<_>>(),
            vec![
                (1, GitLineKind::Deleted),
                (2, GitLineKind::Added),
                (3, GitLineKind::Modified),
                (10, GitLineKind::Modified),
                (11, GitLineKind::Added),
            ]
        );

        let all_deleted = "@@ -1,3 +0,0 @@\n-a\n-b\n-c\n";
        let (lines, _, added, modified, deleted) = parse_git_unified(all_deleted);
        assert_eq!((added, modified, deleted), (0, 0, 3));
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].line, lines[0].kind), (1, GitLineKind::Deleted));

        let mid_deleted = "@@ -1,3 +1,2 @@\n one\n-two\n three\n";
        let (lines, _, added, modified, deleted) = parse_git_unified(mid_deleted);
        assert_eq!((added, modified, deleted), (0, 0, 1));
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].line, lines[0].kind), (1, GitLineKind::Deleted));
    }

    #[test]
    fn find_and_search_files_abort_when_cancelled() {
        let dir = std::env::temp_dir().join(format!("pa-fs-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello world\n").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let root = dir.to_string_lossy();
        let err = find_files_cancellable(&root, 100, &cancel).unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        let err =
            search_files_cancellable(&root, "hello", false, false, "", 100, &cancel).unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
