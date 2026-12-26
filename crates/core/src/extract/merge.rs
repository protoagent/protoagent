//! Incremental transcript scanning, subagent discovery, and artifact merging.

use super::{is_image_path, Artifact, ArtifactSink, TranscriptParser};
use std::collections::HashMap;
use std::path::PathBuf;

/// Transcript format parsed by [`Transcript`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TranscriptFormat {
    #[default]
    Claude,
    Agy,
    Codex,
}

impl From<crate::agent::AgentKind> for TranscriptFormat {
    fn from(kind: crate::agent::AgentKind) -> Self {
        crate::backend::backend(kind)
            .transcript()
            .map_or(Self::Claude, crate::backend::TranscriptAdapter::format)
    }
}

impl From<TranscriptFormat> for crate::agent::AgentKind {
    fn from(format: TranscriptFormat) -> Self {
        match format {
            TranscriptFormat::Claude => Self::Claude,
            TranscriptFormat::Agy => Self::Agy,
            TranscriptFormat::Codex => Self::Codex,
        }
    }
}

impl TranscriptFormat {
    pub(crate) fn adapter(self) -> &'static dyn crate::backend::TranscriptAdapter {
        crate::backend::backend(self.into())
            .transcript()
            .expect("TranscriptFormat maps to a backend with a TranscriptAdapter")
    }
}

/// Incremental checkpoint state for one subagent transcript.
struct SubagentScanState {
    parser: Box<dyn TranscriptParser>,
    pub(super) sink: ArtifactSink,
    offset: u64,
    ino: u64,
    head: Vec<u8>,
}

impl SubagentScanState {
    fn for_adapter_in(
        adapter: &'static dyn crate::backend::TranscriptAdapter,
        default_cwd: &str,
    ) -> Self {
        let mut sink = ArtifactSink::new(false);
        sink.set_default_cwd(default_cwd);
        Self {
            parser: adapter.new_artifact_parser(),
            sink,
            offset: 0,
            ino: 0,
            head: Vec::new(),
        }
    }
}

impl Clone for SubagentScanState {
    fn clone(&self) -> Self {
        Self {
            parser: self.parser.box_clone(),
            sink: self.sink.clone(),
            offset: self.offset,
            ino: self.ino,
            head: self.head.clone(),
        }
    }
}

/// A session's transcript scanned up to `offset`: a live one grows by a line per message
/// and tens of MB are not re-read for each.
pub struct Transcript {
    adapter: &'static dyn crate::backend::TranscriptAdapter,
    parser: Box<dyn TranscriptParser>,
    pub(super) sink: ArtifactSink,
    /// bytes of the main file consumed, up to its last complete line
    offset: u64,
    /// inode of the main file: a new one is a rewrite (write + rename), read from the start
    ino: u64,
    /// the first bytes of the main file consumed (up to `HEAD_LEN`): an in-place rewrite that
    /// keeps the inode and does not shrink the file, but changes them, is read from the start
    head: Vec<u8>,
    /// when `sink.repos` (`git remote` per folder) was last emptied: a changed remote shows
    pub(super) repos_at: Option<std::time::Instant>,
    /// Incremental per-subagent scanners (e.g. Claude `<session>/subagents/*.jsonl`).
    subagents: HashMap<PathBuf, SubagentScanState>,
}

impl Clone for Transcript {
    fn clone(&self) -> Self {
        Self {
            adapter: self.adapter,
            parser: self.parser.box_clone(),
            sink: self.sink.clone(),
            offset: self.offset,
            ino: self.ino,
            head: self.head.clone(),
            repos_at: self.repos_at,
            subagents: self.subagents.clone(),
        }
    }
}

impl Default for Transcript {
    fn default() -> Self {
        Self::for_format(TranscriptFormat::Claude)
    }
}

fn merge_artifacts(dst: &mut Vec<Artifact>, src: &[Artifact]) {
    if dst.len() <= 32 && src.len() <= 32 {
        for a in src {
            if let Some(existing) = dst.iter_mut().find(|e| e.url == a.url) {
                existing.count += a.count;
                existing.last_seen = a.last_seen.clone();
                existing.created |= a.created;
                existing.proven |= a.proven;
            } else {
                dst.push(a.clone());
            }
        }
        return;
    }
    let mut index: HashMap<String, usize> = dst
        .iter()
        .enumerate()
        .map(|(i, a)| (a.url.clone(), i))
        .collect();
    for a in src {
        if let Some(&idx) = index.get(&a.url) {
            let existing = &mut dst[idx];
            existing.count += a.count;
            existing.last_seen = a.last_seen.clone();
            existing.created |= a.created;
            existing.proven |= a.proven;
        } else {
            let idx = dst.len();
            index.insert(a.url.clone(), idx);
            dst.push(a.clone());
        }
    }
}

/// How many leading bytes of a transcript `Transcript::head` keeps.
const HEAD_LEN: usize = 1024;

/// How long a folder's `owner/repo` is trusted before `git remote` is asked again.
pub(super) const REPOS_TTL: std::time::Duration = std::time::Duration::from_secs(600);

impl Transcript {
    /// Creates an incremental scanner driven by any backend [`TranscriptAdapter`].
    pub fn for_adapter(adapter: &'static dyn crate::backend::TranscriptAdapter) -> Self {
        Self::with_default_cwd(adapter, "")
    }

    /// Creates an incremental scanner with a session-level fallback `cwd` for backends whose
    /// transcript lines omit per-command working directories.
    pub fn with_default_cwd(
        adapter: &'static dyn crate::backend::TranscriptAdapter,
        default_cwd: &str,
    ) -> Self {
        let mut sink = ArtifactSink::new(true);
        sink.set_default_cwd(default_cwd);
        Self {
            adapter,
            parser: adapter.new_artifact_parser(),
            sink,
            offset: 0,
            ino: 0,
            head: Vec::new(),
            repos_at: None,
            subagents: HashMap::new(),
        }
    }

    /// Creates an incremental scanner for the given [`TranscriptFormat`].
    pub fn for_format(format: TranscriptFormat) -> Self {
        Self::for_adapter(format.adapter())
    }

    /// `transcript_artifacts`, reading only what was appended to `path` and each subagent
    /// transcript since the last call.
    pub fn update(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::MetadataExt;
        if self.repos_at.is_none_or(|t| t.elapsed() > REPOS_TTL) {
            self.sink.repos.clear();
            self.repos_at = Some(std::time::Instant::now());
        }
        let mut tail = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let md = f.metadata()?;
            // an in-place rewrite keeps the inode; one to the same or a longer length shows by
            // its first bytes. shortcut: a rewrite that keeps them is still missed.
            let head_changed = !self.head.is_empty() && {
                use std::os::unix::fs::FileExt;
                let mut h = vec![0; self.head.len()];
                f.read_exact_at(&mut h, 0).is_err() || h != self.head
            };
            if md.len() < self.offset || md.ino() != self.ino || head_changed {
                let repos_at = self.repos_at;
                let adapter = self.adapter;
                let default_cwd = self.sink.default_cwd.clone();
                *self = Self::with_default_cwd(adapter, &default_cwd); // rewritten, not appended to
                self.repos_at = repos_at;
                self.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(self.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            let adapter = self.adapter;
            let default_cwd = self.sink.default_cwd.clone();
            *self = Self::with_default_cwd(adapter, &default_cwd);
            tail.clear();
        }
        // a line still being written waits for its newline before it joins the checkpoint
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // below `HEAD_LEN` the head is the whole consumed part, so `tail` continues it
        let more = HEAD_LEN.saturating_sub(self.head.len()).min(done);
        self.head.extend_from_slice(&tail[..more]);
        if done > 0 {
            let chunk = String::from_utf8_lossy(&tail[..done]);
            self.parser.feed(&chunk, &mut self.sink);
            self.offset += done as u64;
        }
        let mut out = if done < tail.len() || self.sink.has_pending_answer() {
            let mut view = self.sink.clone();
            if done < tail.len() {
                let mut parser_view = self.parser.box_clone();
                let chunk = String::from_utf8_lossy(&tail[done..]);
                parser_view.feed(&chunk, &mut view);
            }
            view.finish();
            // `git remote` answers found while finalizing the view outlive it (`REPOS_TTL`)
            self.sink.repos.extend(std::mem::take(&mut view.repos));
            view.into_artifacts()
        } else {
            self.sink.artifacts().to_vec()
        };
        let sub_paths = self.adapter.subagent_artifact_files(path);
        self.subagents
            .retain(|p, _| sub_paths.iter().any(|sp| sp == p));
        for p in &sub_paths {
            let sub_out = self.update_subagent(p);
            merge_artifacts(&mut out, &sub_out);
        }
        for f in self.adapter.extra_artifact_files(path) {
            let p = f.to_string_lossy();
            let url = format!("file://{p}");
            if !out.iter().any(|a| a.url == url) {
                out.push(Artifact {
                    kind: "file".into(),
                    text: p.into_owned(),
                    url,
                    first_seen: String::new(),
                    last_seen: String::new(),
                    count: 1,
                    hyper: true,
                    created: true,
                    proven: true,
                });
            }
        }
        out
    }

    fn update_subagent(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::{FileExt, MetadataExt};

        let adapter = self.adapter;
        let default_cwd = self.sink.default_cwd.clone();
        let st = self
            .subagents
            .entry(path.to_path_buf())
            .or_insert_with(|| SubagentScanState::for_adapter_in(adapter, &default_cwd));
        if st.sink.default_cwd.is_empty() && !default_cwd.is_empty() {
            st.sink.set_default_cwd(&default_cwd);
        }
        let mut tail = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let md = f.metadata()?;
            let head_changed = !st.head.is_empty() && {
                let mut h = vec![0u8; st.head.len()];
                f.read_exact_at(&mut h, 0).is_err() || h != st.head
            };
            if md.len() < st.offset || md.ino() != st.ino || head_changed {
                *st = SubagentScanState::for_adapter_in(adapter, &default_cwd);
                st.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(st.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            *st = SubagentScanState::for_adapter_in(adapter, &default_cwd);
            return Vec::new();
        }
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let more = HEAD_LEN.saturating_sub(st.head.len()).min(done);
        st.head.extend_from_slice(&tail[..more]);

        // Share the main transcript's `git remote` cache with zero cloning.
        std::mem::swap(&mut self.sink.repos, &mut st.sink.repos);
        if st.sink.last_repo.is_none() {
            st.sink.last_repo = self.sink.last_repo.clone();
        }
        if done > 0 {
            let chunk = String::from_utf8_lossy(&tail[..done]);
            st.parser.feed(&chunk, &mut st.sink);
            st.offset += done as u64;
        }
        let out = if done < tail.len() {
            let mut view = st.sink.clone();
            let mut parser_view = st.parser.box_clone();
            let chunk = String::from_utf8_lossy(&tail[done..]);
            parser_view.feed(&chunk, &mut view);
            view.finish();
            st.sink.repos.extend(std::mem::take(&mut view.repos));
            view.into_artifacts()
        } else {
            st.sink.artifacts().to_vec()
        };
        std::mem::swap(&mut self.sink.repos, &mut st.sink.repos);
        out
    }
}

/// Top-level `*.md` and image artifacts stored beside an `agy` transcript in `brain/<id>/`.
pub(crate) fn agy_artifact_files(transcript: &std::path::Path) -> Vec<PathBuf> {
    let Some(logs) = transcript.parent() else {
        return Vec::new();
    };
    if logs.file_name().and_then(|n| n.to_str()) != Some("logs") {
        return Vec::new();
    }
    let Some(sys_gen) = logs.parent() else {
        return Vec::new();
    };
    if sys_gen.file_name().and_then(|n| n.to_str()) != Some(".system_generated") {
        return Vec::new();
    }
    let Some(brain_dir) = sys_gen.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(brain_dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| {
        p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
            && (p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"))
                || p.to_str().is_some_and(is_image_path))
    });
    files.sort();
    files
}

/// `<session>.jsonl` first, then its subagents' transcripts in name order.
pub fn transcript_files(path: &std::path::Path) -> Vec<PathBuf> {
    let mut subs: Vec<PathBuf> = std::fs::read_dir(crate::paths::claude_subagents_dir(path))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    subs.retain(|p| p.extension().is_some_and(|e| e == "jsonl"));
    subs.sort();
    subs.insert(0, path.to_path_buf());
    subs
}

/// PRs, issues, links and edited files of a Claude Code session (`<session>.jsonl` and its
/// subagents' transcripts), live or not. A PR or issue counts only with evidence that the
/// session worked with it: its own `gh` / MCP call that succeeded, or GitHub's answer to its
/// push. URLs in tool output and prose are quotes (fixtures, docs, other sessions). Links
/// are those in the agent's final answer of a turn: what it handed to the user.
pub fn transcript_artifacts(path: &std::path::Path) -> Vec<Artifact> {
    Transcript::default().update(path)
}
