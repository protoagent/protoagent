//! Moving a session to another node (docs/components/fleet.md, "Moving a session"). The source
//! packs it under `<home>/moves/<token>`, the client copies the files into the target's
//! package folder (`MoveRead` / `MoveWrite`), and the target unpacks and starts it. Daemons
//! never talk to each other.

use crate::assignments::{git, worktree_base, worktree_cwd};
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::backend::{backend, MoveBundle};
use protoagent_core::feed::{Item, ToolKind};
use protoagent_core::handoff::{
    build_handoff, enforce_handoff_budget, fit_rendered_body, unescape_handoff_body_line,
    HandoffOpts, PortableHandoff, DEFAULT_HANDOFF_MAX_BYTES,
};
use protoagent_core::profiles::Profile;
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::agent::PromptArg;
use protoagent_protocol::events::{CanonicalEnvelope, CanonicalEvent};
use protoagent_protocol::{now_rfc3339, MoveFile, MovePackage, MovePlan};
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The branch as a git bundle; absent when the branch has nothing beyond `origin`.
pub(crate) const BUNDLE: &str = "repo.bundle";
/// The conversation payload inside a native move package.
const CONVO: &str = "convo";
/// The bounded `PortableHandoff` Markdown payload inside a fallback move package.
const HANDOFF_FILE: &str = "handoff.md";
/// Referenced content-addressed blobs copied alongside a fallback move package.
const BLOBS_DIR: &str = "blobs";
/// Maximum tail bytes read from a session log when building a fallback handoff (4 MiB).
const MOVE_HANDOFF_LOG_TAIL_BYTES: usize = 4 << 20;
/// Maximum size accepted for `handoff.md` on import (64 KiB).
const MAX_HANDOFF_IMPORT_BYTES: usize = 64 << 10;
/// Maximum total transcript bytes scanned for target-side `convo/` fallback (4 MiB).
const MAX_CONVO_FALLBACK_BYTES: usize = 4 << 20;
/// Maximum prefix bytes scanned from a tailed native transcript to recover the initial user goal.
const MAX_CONVO_GOAL_PREFIX_BYTES: usize = 64 << 10;
/// Maximum raw size of a single blob copied with a portable-handoff move (8 MiB, matching
/// `AcpDriver` / `BlobIoWorker` spill ceiling `MAX_LINE_BYTES`).
const MAX_MOVE_BLOB_BYTES: u64 = protoagent_core::driver::MAX_LINE_BYTES as u64;
/// Prefix prepended when seeding a target session's prompt from a portable handoff.
const HANDOFF_PROMPT_PREFIX: &str =
    "Continue this session from the portable handoff context below (moved from another node):";
/// Prefix marking carried follow-up user instructions inside `## Constraints`.
const USER_FOLLOWUP_PREFIX: &str = "User follow-up: ";
/// Byte cap for Priority-1 goal in move handoffs so Priority-2 deliverable retains budget.
const MAX_MOVE_GOAL_BYTES: usize = 2 * 1024;
/// Byte cap for recent follow-up user instructions carried inside `## Constraints`.
const MAX_MOVE_RECENT_USERS_BYTES: usize = 3 * 1024;
/// A package nobody finished with is removed after this long.
const STALE: Duration = Duration::from_secs(24 * 3600);
/// Upper bound on one uploaded file in a move package (256 MiB).
const MAX_MOVE_FILE: u64 = 256 << 20;
/// Upper bound on total bytes across one move package (512 MiB).
const MAX_MOVE_TOTAL: u64 = 512 << 20;
/// Number of tracked move package size entries before pruning nonexistent dirs.
const MAX_MOVE_SIZE_CACHE: usize = 64;

enum MoveStrategy {
    Native(&'static dyn MoveBundle),
    PortableHandoff,
}

#[derive(Default)]
struct MovePkgSize {
    total: u64,
    files: HashMap<PathBuf, u64>,
}

/// Incrementally tracked per-package byte totals for `move_write`.
#[derive(Default)]
pub(crate) struct MoveSizes {
    packages: HashMap<String, MovePkgSize>,
}

/// How long each step of a move took, for one daemon log line: `stop 0.10s, bundle 0.31s`.
pub(crate) struct Laps {
    at: Instant,
    done: Vec<String>,
}

impl Laps {
    pub(crate) fn new() -> Self {
        Laps {
            at: Instant::now(),
            done: Vec::new(),
        }
    }

    /// Ends step `name` now.
    fn lap(&mut self, name: &str) {
        let now = Instant::now();
        let secs = (now - self.at).as_secs_f64();
        self.done.push(format!("{name} {secs:.2}s"));
        self.at = now;
    }
}

impl std::fmt::Display for Laps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.done.join(", "))
    }
}

impl Manager {
    pub fn move_plan(&self, workdir: &str, key: &str) -> anyhow::Result<MovePlan> {
        let (_, a, profile, strategy) = self.movable(workdir, key)?;
        match strategy {
            MoveStrategy::Native(bundle) => plan_of(&a, &profile, bundle),
            MoveStrategy::PortableHandoff => {
                let cwd = Path::new(a.cwd());
                let git_status_short = git(cwd, &["status", "--short"]).ok();
                let git_diff_stat = git(cwd, &["diff", "--stat"]).ok();
                let handoff =
                    self.build_session_handoff(&a, &profile, git_status_short, git_diff_stat)?;
                let bytes = (handoff.render().len() as u64)
                    .saturating_add(self.referenced_blobs_bytes(&a.id, &handoff));
                git_plan_fields(&a, bytes, true)
            }
        }
    }

    pub fn move_export(&self, workdir: &str, key: &str, to: &str) -> anyhow::Result<MovePackage> {
        let mut laps = Laps::new();
        let (_, a, profile, strategy) = self.movable(workdir, key)?;
        if self
            .reg
            .get(&a.id)
            .is_ok_and(|s| s.status() == Status::Running)
        {
            self.stop(&a.id)?;
        }
        laps.lap("stop");
        let (plan, prepared_handoff) = match strategy {
            MoveStrategy::Native(bundle) => (plan_of(&a, &profile, bundle)?, None),
            MoveStrategy::PortableHandoff => {
                let cwd = Path::new(a.cwd());
                // Capture working-tree status/stat before any WIP commit cleans the worktree.
                let git_status_short = git(cwd, &["status", "--short"]).ok();
                let git_diff_stat = git(cwd, &["diff", "--stat"]).ok();
                let handoff =
                    self.build_session_handoff(&a, &profile, git_status_short, git_diff_stat)?;
                let bytes = (handoff.render().len() as u64)
                    .saturating_add(self.referenced_blobs_bytes(&a.id, &handoff));
                (git_plan_fields(&a, bytes, true)?, Some(handoff))
            }
        };
        let token = new_id();
        self.prune_stale_moves();
        let dir = self.moves_root().join(&token);
        std::fs::create_dir_all(&dir)?;
        let pack_res = (|| -> anyhow::Result<(String, Vec<MoveFile>)> {
            let mut head = String::new();
            if !plan.branch.is_empty() {
                let wt = Path::new(&a.worktree);
                if plan.dirty {
                    git(wt, &["add", "-A"])?;
                    // gpgsign off: a pinentry prompt would hang the daemon
                    let msg = format!("WIP: moved to {to}");
                    let commit = ["-c", "commit.gpgsign=false", "commit", "-q", "--no-verify"];
                    git(wt, &[&commit[..], &["-m", &msg]].concat())?;
                    laps.lap("wip commit");
                }
                head = git(wt, &["rev-parse", "HEAD"])?;
                let bundle_path = dir.join(BUNDLE).to_string_lossy().to_string();
                let mut args = vec!["bundle", "create", "-q", &bundle_path, &plan.branch];
                if !plan.remote.is_empty() {
                    args.extend(["--not", "--remotes=origin"]);
                }
                match git(wt, &args) {
                    // everything is on origin: the target fetches it and needs only `head`
                    Err(e) if format!("{e:#}").contains("empty bundle") => {}
                    r => drop(r?),
                }
                laps.lap("bundle");
            }
            match (strategy, prepared_handoff.as_ref()) {
                (MoveStrategy::Native(bundle), _) => {
                    bundle.export(&profile, a.cwd(), &a.agent_session_id, &dir.join(CONVO))?;
                }
                (MoveStrategy::PortableHandoff, Some(handoff)) => {
                    let rendered = handoff.render();
                    std::fs::write(dir.join(HANDOFF_FILE), rendered.as_bytes())?;
                    self.export_referenced_blobs(&a.id, handoff, &dir)?;
                }
                (MoveStrategy::PortableHandoff, None) => {
                    anyhow::bail!("internal error: missing prepared portable handoff");
                }
            }
            laps.lap("conversation");
            let files = package_files(&dir)?;
            Ok((head, files))
        })();
        let (head, files) = match pack_res {
            Ok(v) => v,
            Err(e) => {
                self.drop_package(&token);
                return Err(e);
            }
        };
        let bytes: u64 = files.iter().map(|f| f.size).sum();
        dinfo!(
            "daemon",
            "move export {key}: {laps}; package {} KB",
            bytes / 1024
        );
        Ok(MovePackage {
            token,
            assignment: serde_json::to_value(&a)?,
            plan,
            head,
            files,
        })
    }

    /// Up to `chunk` bytes of package file `name` from `off`; empty at the end.
    pub fn move_read(
        &self,
        token: &str,
        name: &str,
        off: u64,
        chunk: usize,
    ) -> anyhow::Result<Vec<u8>> {
        let mut f = std::fs::File::open(self.package_file(token, name)?)?;
        f.seek(SeekFrom::Start(off))?;
        let mut buf = Vec::new();
        f.take(chunk as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    pub fn move_write(&self, token: &str, name: &str, off: u64, data: &[u8]) -> anyhow::Result<()> {
        self.move_write_with_limits(token, name, off, data, MAX_MOVE_FILE, MAX_MOVE_TOTAL)
    }

    fn move_write_with_limits(
        &self,
        token: &str,
        name: &str,
        off: u64,
        data: &[u8],
        max_file: u64,
        max_total: u64,
    ) -> anyhow::Result<()> {
        let end = off
            .checked_add(data.len() as u64)
            .filter(|&n| n <= max_file)
            .ok_or_else(|| anyhow::anyhow!("move file \"{name}\" exceeds size limit"))?;
        let dir = self.package_dir(token)?;
        let path = self.package_file(token, name)?;
        let growth = {
            let mut sizes = self.move_sizes.lock().unwrap();
            if sizes.packages.len() > MAX_MOVE_SIZE_CACHE {
                let root = self.moves_root();
                sizes.packages.retain(|tok, _| root.join(tok).exists());
            }
            let pkg = sizes.packages.entry(token.to_string()).or_insert_with(|| {
                let mut total = 0u64;
                let mut files = HashMap::new();
                for p in walk(&dir) {
                    if let Ok(m) = std::fs::metadata(&p) {
                        let len = m.len();
                        total = total.saturating_add(len);
                        files.insert(p, len);
                    }
                }
                MovePkgSize { total, files }
            });
            let cur_len = pkg.files.get(&path).copied().unwrap_or(0);
            let growth = end.saturating_sub(cur_len);
            if growth > 0 {
                anyhow::ensure!(
                    pkg.total.saturating_add(growth) <= max_total,
                    "move package exceeds size limit"
                );
            }
            growth
        };
        let write_res: anyhow::Result<()> = (|| {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            f.seek(SeekFrom::Start(off))?;
            f.write_all(data)?;
            Ok(())
        })();
        let mut sizes = self.move_sizes.lock().unwrap();
        match write_res {
            Ok(()) => {
                if let Some(pkg) = sizes.packages.get_mut(token) {
                    if growth > 0 {
                        pkg.total = pkg.total.saturating_add(growth);
                        pkg.files.insert(path, end);
                    }
                }
                Ok(())
            }
            Err(e) => {
                // Drop cached totals so the next write resyncs from disk.
                sizes.packages.remove(token);
                Err(e)
            }
        }
    }

    pub fn move_import(&self, workdir: &str, pkg: MovePackage) -> anyhow::Result<Assignment> {
        let mut laps = Laps::new();
        let store = Store::open_in(&self.reg.home, workdir)?;
        let src: Assignment = serde_json::from_value(pkg.assignment.clone())?;
        let profile = self.resolve_profile(&store.workdir.to_string_lossy(), &src.agent)?;
        self.prune_stale_moves();
        let dir = self.package_dir(&pkg.token)?;
        let id = new_id();
        let branch = pkg.plan.branch.clone();
        // the worktree's place first: the conversation's folder depends on it
        let path = if branch.is_empty() {
            None
        } else {
            let (base, prefix) = worktree_base(&store.workdir)?;
            let slug = branch.trim_start_matches("pa/").replace('/', "-");
            let mut path = base.join(&slug);
            if path.exists() {
                path = base.join(format!("{slug}-{id}"));
            }
            Some((path, prefix))
        };
        let cwd = match &path {
            Some((p, prefix)) => worktree_cwd(p.clone(), prefix),
            None => store.workdir.to_string_lossy().to_string(),
        };

        let handoff_path = dir.join(HANDOFF_FILE);
        let is_handoff =
            pkg.plan.handoff_fallback || std::fs::symlink_metadata(&handoff_path).is_ok();
        let kind = protoagent_core::agent::for_profile(&profile);
        let target_headless =
            src.headless || (kind.caps().prompt_arg == PromptArg::None && profile.acp.is_some());

        let (agent_session_id, prompt, headless, imported_blobs) = if is_handoff {
            anyhow::ensure!(
                supports_handoff_move(&profile),
                "agent \"{}\" sessions cannot move yet",
                src.agent
            );
            let handoff_md = read_bounded_regular_utf8(&handoff_path, MAX_HANDOFF_IMPORT_BYTES)?;
            anyhow::ensure!(
                !handoff_md.trim().is_empty(),
                "portable handoff payload is empty"
            );
            self.import_handoff_blobs(&id, &dir)?;
            if let Some((p, _)) = &path {
                if let Err(e) = import_branch(&store.workdir, &dir, &pkg, &branch, p, &mut laps) {
                    self.blobs.delete_session(&id);
                    return Err(anyhow::anyhow!("branch {branch}: {e:#}"));
                }
            }
            laps.lap("conversation");
            (
                String::new(),
                seed_prompt_from_handoff(&handoff_md),
                target_headless,
                true,
            )
        } else if let Some(bundle) = move_bundle_for(&profile) {
            let sid = &src.agent_session_id;
            anyhow::ensure!(
                valid_session_id(sid),
                "bad agent session id \"{sid}\" in move package"
            );
            bundle.ensure_target_absent(&profile, &cwd, sid)?;
            if let Some((p, _)) = &path {
                import_branch(&store.workdir, &dir, &pkg, &branch, p, &mut laps)
                    .map_err(|e| anyhow::anyhow!("branch {branch}: {e:#}"))?;
            }
            bundle.import(&profile, &cwd, sid, &dir.join(CONVO))?;
            laps.lap("conversation");
            (
                src.agent_session_id.clone(),
                src.prompt.clone(),
                src.headless,
                false,
            )
        } else {
            anyhow::ensure!(
                supports_handoff_move(&profile),
                "agent \"{}\" sessions cannot move yet",
                src.agent
            );
            let handoff = read_convo_fallback_handoff(&dir.join(CONVO), &src)?;
            let rendered = handoff.render();
            anyhow::ensure!(
                !rendered.trim().is_empty(),
                "the move package has no conversation to import"
            );
            if let Some((p, _)) = &path {
                import_branch(&store.workdir, &dir, &pkg, &branch, p, &mut laps)
                    .map_err(|e| anyhow::anyhow!("branch {branch}: {e:#}"))?;
            }
            laps.lap("conversation");
            (
                String::new(),
                seed_prompt_from_handoff(&rendered),
                target_headless,
                false,
            )
        };

        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let creating = proj_lock.lock().unwrap();
        let existing = store.taken_names();
        let taken = |n: &str| existing.contains(n) || creating.contains(n);
        let mut name = src.name.clone();
        let mut n = 2;
        while taken(&name) {
            name = format!("{} ({n})", src.name);
            n += 1;
        }
        let a = Assignment {
            id,
            name,
            workdir: store.workdir.to_string_lossy().to_string(),
            worktree: if path.is_some() { cwd } else { String::new() },
            branch,
            agent_session_id,
            prompt,
            headless,
            status: AssignmentStatus::Created,
            last_opened_at: now_rfc3339(),
            run: String::new(),
            closed: false,
            moved_to: String::new(),
            ..src
        };
        if let Err(e) = store.save(&a) {
            if imported_blobs {
                self.blobs.delete_session(&a.id);
            }
            return Err(e);
        }
        drop(creating);
        self.drop_package(&pkg.token);
        let r = self.assignment_open(workdir, &a.id);
        laps.lap("start");
        dinfo!("daemon", "move import into {workdir}: {laps}");
        r
    }

    /// The assignment, its store, profile and move strategy, once eligibility checks pass.
    fn movable(
        &self,
        workdir: &str,
        key: &str,
    ) -> anyhow::Result<(Store, Assignment, Profile, MoveStrategy)> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        let profile = self.resolve_profile(&a.workdir, &a.agent)?;
        let strategy = self.resolve_move_strategy(&a, &profile)?;
        Ok((store, a, profile, strategy))
    }

    /// Selects native `MoveBundle` when supported and present on disk, otherwise falls back to
    /// bounded `PortableHandoff` for eligible profiles.
    fn resolve_move_strategy(
        &self,
        a: &Assignment,
        profile: &Profile,
    ) -> anyhow::Result<MoveStrategy> {
        anyhow::ensure!(
            a.run.is_empty(),
            "a pipeline step cannot move: its run owns it"
        );
        if let Some(bundle) = move_bundle_for(profile) {
            if !a.agent_session_id.is_empty()
                && bundle
                    .verify_source(profile, a.cwd(), &a.agent_session_id)
                    .is_ok()
            {
                return Ok(MoveStrategy::Native(bundle));
            }
        }
        if supports_handoff_move(profile) {
            return Ok(MoveStrategy::PortableHandoff);
        }
        anyhow::bail!("agent \"{}\" sessions cannot move yet", a.agent)
    }

    fn read_move_log_tail(&self, session_id: &str, is_headless: bool) -> Vec<u8> {
        if !valid_session_id(session_id) {
            return Vec::new();
        }
        let raw = if let Ok(s) = self.reg.get(session_id) {
            s.log.lock().unwrap().tail(MOVE_HANDOFF_LOG_TAIL_BYTES)
        } else {
            crate::log::RotatingLog::new(
                self.reg.logs_dir.join(session_id),
                self.reg.logs_dir.clone(),
            )
            .tail(MOVE_HANDOFF_LOG_TAIL_BYTES)
        };
        if raw.len() >= MOVE_HANDOFF_LOG_TAIL_BYTES {
            if let Some(pos) = raw.iter().position(|&b| b == b'\n') {
                return raw[pos + 1..].to_vec();
            }
            // Structured headless logs with no newline inside the 4 MiB tail are a single
            // mid-line fragment; fail closed so raw JSON/thinking can never leak downstream.
            if is_headless {
                return Vec::new();
            }
        }
        raw
    }

    fn build_session_handoff(
        &self,
        a: &Assignment,
        _profile: &Profile,
        git_status_short: Option<String>,
        git_diff_stat: Option<String>,
    ) -> anyhow::Result<PortableHandoff> {
        let raw = self.read_move_log_tail(&a.id, a.headless);
        let has_seeded_prompt = parse_seeded_handoff_prompt(&a.prompt).is_some();
        if raw.is_empty() && !has_seeded_prompt {
            anyhow::bail!("the session has no conversation to move yet");
        }
        // Branch strictly on `a.headless` (the immutable `spawn.rs` discriminator): headless
        // sessions parse structured JSONL fail-closed with zero PTY fallback; non-headless PTY
        // sessions extract ANSI-stripped tail text directly without JSON snippets hijacking it.
        let events = if raw.is_empty() {
            Vec::new()
        } else if a.headless {
            events_from_structured_log(&raw)
        } else {
            events_from_pty_log(&raw)
        };
        let mut handoff = build_move_handoff(
            &events,
            &a.prompt,
            &a.title,
            git_status_short,
            git_diff_stat,
        );
        self.retain_exportable_blobs(&a.id, &mut handoff);
        anyhow::ensure!(
            !handoff.render().trim().is_empty(),
            "the session has no conversation to move yet"
        );
        Ok(handoff)
    }

    /// Drops missing, invalid, symlinked, or oversized blob references from `handoff.blob_refs`
    /// so `handoff.md` never lists dangling `BlobRef`s; returns total exportable bytes.
    fn retain_exportable_blobs(&self, session_id: &str, handoff: &mut PortableHandoff) -> u64 {
        let Ok(blobs_dir) = self.blobs.session_dir(session_id) else {
            handoff.blob_refs.clear();
            return 0;
        };
        let mut seen = BTreeSet::new();
        let mut total = 0u64;
        let mut kept = Vec::with_capacity(handoff.blob_refs.len());
        for b in handoff.blob_refs.drain(..) {
            if crate::blobs::validate_sha256(&b.sha256).is_err() {
                dwarn!(
                    "daemon",
                    "move export {session_id}: dropping invalid blob digest {}",
                    b.sha256
                );
                continue;
            }
            if !seen.insert(b.sha256.clone()) {
                continue;
            }
            let path = blobs_dir.join(&b.sha256);
            match std::fs::symlink_metadata(&path) {
                Ok(meta)
                    if meta.file_type().is_file()
                        && meta.len() > 0
                        && meta.len() <= MAX_MOVE_BLOB_BYTES =>
                {
                    total = total.saturating_add(meta.len());
                    kept.push(b);
                }
                Ok(meta) => {
                    dwarn!(
                        "daemon",
                        "move export {session_id}: omitting unexportable blob {} ({} bytes)",
                        b.sha256,
                        meta.len()
                    );
                }
                Err(e) => {
                    dwarn!(
                        "daemon",
                        "move export {session_id}: omitting missing blob {}: {e}",
                        b.sha256
                    );
                }
            }
        }
        handoff.blob_refs = kept;
        total
    }

    fn referenced_blobs_bytes(&self, session_id: &str, handoff: &PortableHandoff) -> u64 {
        let Ok(blobs_dir) = self.blobs.session_dir(session_id) else {
            return 0;
        };
        let mut seen = BTreeSet::new();
        let mut total = 0u64;
        for b in &handoff.blob_refs {
            if !seen.insert(b.sha256.as_str()) {
                continue;
            }
            if crate::blobs::validate_sha256(&b.sha256).is_err() {
                continue;
            }
            let path = blobs_dir.join(&b.sha256);
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                let len = meta.len();
                if meta.file_type().is_file() && len > 0 && len <= MAX_MOVE_BLOB_BYTES {
                    total = total.saturating_add(len);
                }
            }
        }
        total
    }

    fn export_referenced_blobs(
        &self,
        session_id: &str,
        handoff: &PortableHandoff,
        dst_dir: &Path,
    ) -> anyhow::Result<()> {
        let blobs_dir = self.blobs.session_dir(session_id)?;
        let out_dir = dst_dir.join(BLOBS_DIR);
        let mut seen = BTreeSet::new();
        for b in &handoff.blob_refs {
            if !seen.insert(b.sha256.as_str()) {
                continue;
            }
            if crate::blobs::validate_sha256(&b.sha256).is_err() {
                anyhow::bail!("invalid blob digest in handoff: {}", b.sha256);
            }
            let src = blobs_dir.join(&b.sha256);
            let meta = match std::fs::symlink_metadata(&src) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    dwarn!(
                        "daemon",
                        "move export {session_id}: blob {} missing",
                        b.sha256
                    );
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(
                meta.file_type().is_file(),
                "refusing non-regular blob file {}",
                b.sha256
            );
            let len = meta.len();
            if len == 0 || len > MAX_MOVE_BLOB_BYTES {
                dwarn!(
                    "daemon",
                    "move export {session_id}: skipping blob {} ({len} bytes)",
                    b.sha256
                );
                continue;
            }
            let mut bytes = Vec::new();
            std::fs::File::open(&src)?
                .take(MAX_MOVE_BLOB_BYTES.saturating_add(1))
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                !bytes.is_empty() && (bytes.len() as u64) <= MAX_MOVE_BLOB_BYTES,
                "blob {} size {} out of bounds",
                b.sha256,
                bytes.len()
            );
            anyhow::ensure!(
                crate::blobs::sha256_hex(&bytes) == b.sha256,
                "blob {} failed SHA-256 verification",
                b.sha256
            );
            std::fs::create_dir_all(&out_dir)?;
            std::fs::write(out_dir.join(&b.sha256), &bytes)?;
        }
        Ok(())
    }

    fn import_handoff_blobs(&self, target_id: &str, pkg_dir: &Path) -> anyhow::Result<()> {
        let blobs_dir = pkg_dir.join(BLOBS_DIR);
        let meta = match std::fs::symlink_metadata(&blobs_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        anyhow::ensure!(
            meta.file_type().is_dir(),
            "move package blobs path must be a regular directory"
        );
        let mut imported_any = false;
        let res = (|| -> anyhow::Result<()> {
            for entry in std::fs::read_dir(&blobs_dir)? {
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("non-UTF-8 blob filename in move package"))?;
                crate::blobs::validate_sha256(&name)?;
                let path = entry.path();
                let fmeta = std::fs::symlink_metadata(&path)?;
                anyhow::ensure!(
                    fmeta.file_type().is_file(),
                    "refusing non-regular blob file {name} in move package"
                );
                let max = MAX_MOVE_BLOB_BYTES;
                anyhow::ensure!(
                    fmeta.len() > 0 && fmeta.len() <= max,
                    "blob {name} size {} out of bounds",
                    fmeta.len()
                );
                let mut buf = Vec::new();
                std::fs::File::open(&path)?
                    .take(max.saturating_add(1))
                    .read_to_end(&mut buf)?;
                anyhow::ensure!(
                    !buf.is_empty() && (buf.len() as u64) <= max,
                    "blob {name} size {} out of bounds",
                    buf.len()
                );
                anyhow::ensure!(
                    crate::blobs::sha256_hex(&buf) == name,
                    "blob {name} failed SHA-256 verification"
                );
                self.blobs
                    .put_bytes(target_id, "application/octet-stream", &buf)?;
                imported_any = true;
            }
            Ok(())
        })();
        if let Err(e) = res {
            self.blobs.delete_session(target_id);
            return Err(e);
        }
        if imported_any {
            let mut active = self.active_session_names();
            active.insert(target_id.to_string());
            if let Err(e) = self.blobs.gc(&active) {
                dwarn!("daemon", "move import {target_id}: blob gc failed: {e}");
            }
        }
        Ok(())
    }

    /// `<home>/moves` without scanning/pruning (hot path for `move_read`/`move_write`).
    fn moves_root(&self) -> PathBuf {
        self.reg.home.join("moves")
    }

    /// Removes move packages older than [`STALE`] and drops their cached byte totals.
    fn prune_stale_moves(&self) {
        let dir = self.moves_root();
        let mut removed = Vec::new();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let old = (e.metadata().and_then(|m| m.modified()).ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE);
            if old && std::fs::remove_dir_all(e.path()).is_ok() {
                if let Some(tok) = e.file_name().to_str() {
                    removed.push(tok.to_string());
                }
            }
        }
        if !removed.is_empty() {
            let mut sizes = self.move_sizes.lock().unwrap();
            for tok in removed {
                sizes.packages.remove(&tok);
            }
        }
    }

    /// An empty folder for package `token`.
    pub(crate) fn new_package(&self, token: &str) -> anyhow::Result<PathBuf> {
        self.prune_stale_moves();
        self.drop_package(token);
        let dir = self.package_dir(token)?;
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Removes package `token` with its files.
    pub(crate) fn drop_package(&self, token: &str) {
        if let Ok(dir) = self.package_dir(token) {
            let _ = std::fs::remove_dir_all(dir);
            self.move_sizes.lock().unwrap().packages.remove(token);
        }
    }

    /// The folder of package `token`; the token comes from a client, so it may not leave `moves`.
    pub(crate) fn package_dir(&self, token: &str) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric()),
            "bad move token \"{token}\""
        );
        Ok(self.moves_root().join(token))
    }

    /// File `name` of package `token`; the name comes from a client, so it may not leave the folder.
    fn package_file(&self, token: &str, name: &str) -> anyhow::Result<PathBuf> {
        let rel = Path::new(name);
        anyhow::ensure!(
            rel.components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "bad move file name \"{name}\""
        );
        Ok(self.package_dir(token)?.join(rel))
    }
}

/// Returns whether `profile` may move using a bounded `PortableHandoff` fallback.
fn supports_handoff_move(profile: &Profile) -> bool {
    if !protoagent_core::profiles::pickable(profile) {
        return false;
    }
    let kind = protoagent_core::agent::for_profile(profile);
    profile.acp.is_some() || kind.caps().headless || kind.caps().prompt_arg != PromptArg::None
}

/// Returns the native [`MoveBundle`] backend for `profile`, or `None` if unavailable.
fn move_bundle_for(profile: &Profile) -> Option<&'static dyn MoveBundle> {
    let kind = protoagent_core::agent::for_profile(profile);
    let b = backend(kind);
    b.store()
        .and_then(|s| s.move_bundle())
        .filter(|_| b.caps().movable)
        .filter(|mb| mb.supports_profile(profile))
}

fn git_plan_fields(a: &Assignment, bytes: u64, handoff_fallback: bool) -> anyhow::Result<MovePlan> {
    let cwd = Path::new(a.cwd());
    let branch = if a.worktree.is_empty() {
        String::new()
    } else {
        git(cwd, &["symbolic-ref", "--short", "HEAD"])
            .map_err(|e| anyhow::anyhow!("the worktree has no branch checked out: {e:#}"))?
    };
    Ok(MovePlan {
        agent_session_id: a.agent_session_id.clone(),
        remote: git(cwd, &["remote", "get-url", "origin"]).unwrap_or_default(),
        branch,
        dirty: git(cwd, &["status", "--porcelain"]).is_ok_and(|s| !s.is_empty()),
        bytes,
        handoff_fallback,
    })
}

fn plan_of(a: &Assignment, profile: &Profile, bundle: &dyn MoveBundle) -> anyhow::Result<MovePlan> {
    git_plan_fields(
        a,
        bundle.byte_size(profile, a.cwd(), &a.agent_session_id),
        false,
    )
}

fn read_bounded_regular_utf8(path: &Path, max_bytes: usize) -> anyhow::Result<String> {
    let meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        meta.file_type().is_file(),
        "refusing non-regular file {}",
        path.display()
    );
    let len = meta.len();
    anyhow::ensure!(
        len > 0 && len <= max_bytes as u64,
        "handoff file {} size {len} exceeds limit ({max_bytes} bytes)",
        path.display()
    );
    let mut buf = Vec::new();
    std::fs::File::open(path)?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)?;
    anyhow::ensure!(
        !buf.is_empty() && buf.len() <= max_bytes,
        "handoff file {} size {} exceeds limit ({max_bytes} bytes)",
        path.display(),
        buf.len()
    );
    let text = String::from_utf8(buf)
        .map_err(|e| anyhow::anyhow!("invalid UTF-8 in {}: {e}", path.display()))?;
    Ok(text)
}

fn seed_prompt_from_handoff(handoff_md: &str) -> String {
    format!("{HANDOFF_PROMPT_PREFIX}\n\n{}", handoff_md.trim())
}

fn truncate_tail_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn collapse_single_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Default)]
struct SeededHandoff {
    goal: String,
    constraints: Vec<String>,
    deliverable: String,
    modified_files: Vec<String>,
    last_failure: Option<String>,
    blob_refs: Vec<protoagent_protocol::BlobRef>,
}

/// Unwraps a prompt previously seeded by [`seed_prompt_from_handoff`], parsing sections strictly
/// monotonically (`Goal` -> `Constraints` -> `Deliverable` -> `Changes` -> `Last Failure` ->
/// `Blobs`) and unescaping body `## ` lines so embedded Markdown headings inside user text or
/// deliverables never corrupt or re-enter earlier sections.
fn parse_seeded_handoff_prompt(raw: &str) -> Option<SeededHandoff> {
    let body = raw.trim_start().strip_prefix(HANDOFF_PROMPT_PREFIX)?;
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Section {
        None = 0,
        Goal = 1,
        Constraints = 2,
        Deliverable = 3,
        Changes = 4,
        LastFailure = 5,
        Blobs = 6,
    }
    let mut sec = Section::None;
    let mut goal_lines = Vec::new();
    let mut constraints = Vec::new();
    let mut deliverable_lines = Vec::new();
    let mut modified_files = Vec::new();
    let mut failure_lines = Vec::new();
    let mut blob_refs = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim();
        let next_sec = match trimmed {
            "## Goal" => Some(Section::Goal),
            "## Constraints" => Some(Section::Constraints),
            "## Deliverable" => Some(Section::Deliverable),
            "## Changes" => Some(Section::Changes),
            "## Last Failure" => Some(Section::LastFailure),
            "## Blobs" => Some(Section::Blobs),
            _ => None,
        };
        if let Some(target) = next_sec {
            if target > sec {
                sec = target;
                continue;
            }
        }
        match sec {
            Section::None => {}
            Section::Goal => goal_lines.push(unescape_handoff_body_line(line)),
            Section::Constraints => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    let clean = unescape_handoff_body_line(item);
                    let clean = clean.trim();
                    if !clean.is_empty() {
                        constraints.push(clean.to_string());
                    }
                }
            }
            Section::Deliverable => deliverable_lines.push(unescape_handoff_body_line(line)),
            Section::Changes => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    let clean = item.trim();
                    if !clean.is_empty() {
                        modified_files.push(clean.to_string());
                    }
                }
            }
            Section::LastFailure => failure_lines.push(unescape_handoff_body_line(line)),
            Section::Blobs => {
                if let Some(rest) = trimmed.strip_prefix("- ") {
                    if let Some((sha, size_part)) = rest.rsplit_once(" (") {
                        if let Some(bytes_str) = size_part.strip_suffix(" bytes)") {
                            if crate::blobs::validate_sha256(sha).is_ok() {
                                if let Ok(bytes) = bytes_str.parse::<u64>() {
                                    blob_refs.push(protoagent_protocol::BlobRef {
                                        sha256: sha.to_string(),
                                        mime: "application/octet-stream".into(),
                                        bytes,
                                        preview: String::new(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let goal = goal_lines.join("\n").trim().to_string();
    let deliverable = deliverable_lines.join("\n").trim().to_string();
    let last_failure = {
        let joined = failure_lines.join("\n");
        let t = joined.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    Some(SeededHandoff {
        goal,
        constraints,
        deliverable,
        modified_files,
        last_failure,
        blob_refs,
    })
}

fn select_recent_constraints(candidates: Vec<String>, budget_bytes: usize) -> Vec<String> {
    if budget_bytes == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let header_len = "## Constraints\n".len();
    if budget_bytes <= header_len {
        return Vec::new();
    }
    let avail = budget_bytes - header_len;
    let bullet_overhead = "- ".len() + "\n".len();
    let mut selected = Vec::new();
    let mut used = 0usize;
    for item in candidates.into_iter().rev() {
        let cost = item.len().saturating_add(bullet_overhead);
        if selected.is_empty() && cost > avail {
            let prefix_len = if item.starts_with(USER_FOLLOWUP_PREFIX) {
                USER_FOLLOWUP_PREFIX.len()
            } else {
                0
            };
            let max_text = avail.saturating_sub(bullet_overhead + prefix_len);
            if max_text > 0 {
                let tail_src = &item[prefix_len..];
                let kept = truncate_tail_utf8(tail_src, max_text).trim();
                if !kept.is_empty() {
                    selected.push(format!("{}{kept}", &item[..prefix_len]));
                }
            }
            break;
        }
        if used.saturating_add(cost) <= avail {
            selected.push(item);
            used = used.saturating_add(cost);
        } else {
            break;
        }
    }
    selected.reverse();
    selected
}

fn build_move_handoff(
    events: &[CanonicalEnvelope],
    assignment_prompt: &str,
    assignment_title: &str,
    git_status_short: Option<String>,
    git_diff_stat: Option<String>,
) -> PortableHandoff {
    let trimmed_prompt = assignment_prompt.trim();
    let (mut prior, mut seed_goal, mut prior_constraints) =
        match parse_seeded_handoff_prompt(trimmed_prompt) {
            Some(p) => {
                let g = p.goal.clone();
                let c = p.constraints.clone();
                (Some(p), g, c)
            }
            None => (None, trimmed_prompt.to_string(), Vec::new()),
        };

    let mut sanitized_events = Vec::with_capacity(events.len());
    let mut user_turns = Vec::new();
    for env in events {
        if env.scope_id.is_none() {
            if let CanonicalEvent::User { text, attachments } = &env.event {
                let t = text.trim();
                if let Some(parsed) = parse_seeded_handoff_prompt(t) {
                    if seed_goal.is_empty() && !parsed.goal.is_empty() {
                        seed_goal = parsed.goal.clone();
                    }
                    if prior_constraints.is_empty() && !parsed.constraints.is_empty() {
                        prior_constraints = parsed.constraints.clone();
                    }
                    if prior.is_none() {
                        prior = Some(parsed);
                    }
                    sanitized_events.push(CanonicalEnvelope {
                        event: CanonicalEvent::User {
                            text: String::new(),
                            attachments: attachments.clone(),
                        },
                        ..env.clone()
                    });
                    continue;
                }
                if !t.is_empty() {
                    user_turns.push(t.to_string());
                }
            }
        }
        sanitized_events.push(env.clone());
    }

    let raw_goal = if !seed_goal.is_empty() {
        seed_goal
    } else if let Some(first) = user_turns.first() {
        first.clone()
    } else {
        assignment_title.trim().to_string()
    };
    let goal_single = collapse_single_line(&raw_goal);

    let mut all_followups: Vec<String> = Vec::new();
    let mut push_followup = |raw: &str| {
        let stripped = raw.strip_prefix(USER_FOLLOWUP_PREFIX).unwrap_or(raw);
        let item = collapse_single_line(stripped);
        if item.is_empty() || item == goal_single {
            return;
        }
        let formatted = format!("{USER_FOLLOWUP_PREFIX}{item}");
        if all_followups.last() == Some(&formatted) {
            return;
        }
        all_followups.push(formatted);
    };
    for c in &prior_constraints {
        push_followup(c);
    }
    for (idx, turn) in user_turns.iter().enumerate() {
        if idx == 0 && turn == &raw_goal {
            continue;
        }
        push_followup(turn);
    }

    // Build uncapped first so user instructions are never trimmed when the full handoff fits
    // within `DEFAULT_HANDOFF_MAX_BYTES`.
    let mut h = build_handoff(
        &sanitized_events,
        &HandoffOpts {
            max_bytes: usize::MAX,
            goal: raw_goal,
            constraints: all_followups,
            git_status_short,
            git_diff_stat,
            keep_deliverable_tail: true,
        },
    );

    // Carry forward lower-priority sections from a prior seeded handoff; when both prior and new
    // deliverables exist, keep the prior deliverable ahead while everything fits and drop it first
    // on overflow.
    let mut fallback_new_deliverable: Option<String> = None;
    if let Some(p) = prior {
        if !p.deliverable.is_empty() {
            if h.deliverable.is_empty() {
                h.deliverable = p.deliverable;
            } else if h.deliverable != p.deliverable {
                fallback_new_deliverable = Some(h.deliverable.clone());
                h.deliverable = format!("{}\n\n{}", p.deliverable, h.deliverable);
            }
        }
        if !p.modified_files.is_empty() {
            let mut merged: BTreeSet<String> = h.modified_files.into_iter().collect();
            merged.extend(p.modified_files);
            h.modified_files = merged.into_iter().collect();
        }
        if h.last_failure.is_none() {
            h.last_failure = p.last_failure;
        }
        if !p.blob_refs.is_empty() {
            let mut seen: BTreeSet<String> = h.blob_refs.iter().map(|b| b.sha256.clone()).collect();
            for b in p.blob_refs {
                if seen.insert(b.sha256.clone()) {
                    h.blob_refs.push(b);
                }
            }
        }
    }

    if h.render().len() <= DEFAULT_HANDOFF_MAX_BYTES {
        return h;
    }

    // On overflow, drop any prepended prior deliverable before trimming newer content.
    if let Some(new_only) = fallback_new_deliverable {
        h.deliverable = new_only;
        h.truncated = true;
        if h.render().len() <= DEFAULT_HANDOFF_MAX_BYTES {
            return h;
        }
    }

    // Overflow: apply soft goal/follow-up budgets only when Priority 1 and Priority 2 compete.
    let p1_p2 = PortableHandoff {
        goal: h.goal.clone(),
        constraints: h.constraints.clone(),
        deliverable: h.deliverable.clone(),
        ..PortableHandoff::default()
    };
    if p1_p2.render().len() > DEFAULT_HANDOFF_MAX_BYTES {
        let deliv_len = if h.deliverable.is_empty() {
            0
        } else {
            PortableHandoff {
                deliverable: h.deliverable.clone(),
                ..PortableHandoff::default()
            }
            .render()
            .len()
        };
        let max_deliv_reserve = DEFAULT_HANDOFF_MAX_BYTES
            .saturating_sub(MAX_MOVE_GOAL_BYTES + MAX_MOVE_RECENT_USERS_BYTES + 64);
        let reserved_deliv = deliv_len.min(max_deliv_reserve);
        let p1_budget = DEFAULT_HANDOFF_MAX_BYTES
            .saturating_sub(reserved_deliv)
            .saturating_sub(if reserved_deliv > 0 { 1 } else { 0 });

        let followups_rendered = PortableHandoff {
            constraints: h.constraints.clone(),
            ..PortableHandoff::default()
        }
        .render()
        .len();
        let goal_rendered_len = |g: &str| -> usize {
            if g.is_empty() {
                0
            } else {
                PortableHandoff {
                    goal: g.to_string(),
                    ..PortableHandoff::default()
                }
                .render()
                .len()
            }
        };
        let sep_for_constraints = usize::from(!h.constraints.is_empty());
        let goal_budget = if h.constraints.is_empty() {
            p1_budget
        } else {
            MAX_MOVE_GOAL_BYTES.max(
                p1_budget.saturating_sub(followups_rendered.saturating_add(sep_for_constraints)),
            )
        };
        // Shrink to the largest prefix whose rendered size (including `## ` escape bytes) fits.
        if goal_rendered_len(&h.goal) > goal_budget {
            let max_body = goal_budget.saturating_sub("## Goal\n".len());
            h.goal = fit_rendered_body(&h.goal, max_body, false)
                .trim_end()
                .to_string();
            h.truncated = true;
        }
        let new_goal_rendered = goal_rendered_len(&h.goal);
        let sep = usize::from(new_goal_rendered > 0);
        let followups_budget = p1_budget.saturating_sub(new_goal_rendered.saturating_add(sep));
        if followups_rendered > followups_budget {
            let before_len = h.constraints.len();
            let before_first = h.constraints.first().cloned();
            let kept =
                select_recent_constraints(std::mem::take(&mut h.constraints), followups_budget);
            if kept.len() != before_len || kept.first() != before_first.as_ref() {
                h.truncated = true;
            }
            h.constraints = kept;
        }
    }

    enforce_handoff_budget(&mut h, DEFAULT_HANDOFF_MAX_BYTES, true);
    h
}

fn unquote_agy_arg(v: &serde_json::Value) -> String {
    match v.as_str() {
        Some(s) => serde_json::from_str::<String>(s)
            .ok()
            .unwrap_or_else(|| s.to_string()),
        None => String::new(),
    }
}

fn extract_agy_user_request(content: &str) -> &str {
    if let Some(start) = content.find("<USER_REQUEST>") {
        let after = &content[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim();
        }
        return after.trim();
    }
    content.trim()
}

fn is_agy_native_type(v: &serde_json::Value) -> bool {
    matches!(
        v["type"].as_str(),
        Some(
            "USER_INPUT"
                | "PLANNER_RESPONSE"
                | "GENERIC"
                | "SYSTEM_MESSAGE"
                | "CHECKPOINT"
                | "EPHEMERAL_MESSAGE"
                | "ERROR_MESSAGE"
        )
    )
}

/// Converts one native `agy` transcript record (`brain/<sid>/.system_generated/logs/transcript.jsonl`)
/// into canonical events while strictly stripping `thinking` reasoning blocks.
fn push_agy_native_event(v: &serde_json::Value, out: &mut Vec<CanonicalEnvelope>) -> bool {
    let Some(ty) = v["type"].as_str() else {
        return false;
    };
    match ty {
        "USER_INPUT" => {
            let raw = v["content"].as_str().unwrap_or_default();
            let req = extract_agy_user_request(raw);
            if !req.is_empty() {
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::User {
                        text: req.to_string(),
                        attachments: Vec::new(),
                    },
                ));
            }
            true
        }
        "PLANNER_RESPONSE" => {
            let calls = v["tool_calls"].as_array();
            let has_calls = calls.is_some_and(|c| !c.is_empty());
            let content = v["content"].as_str().map(str::trim).unwrap_or_default();
            // Emit pre-tool text before ToolCall so the ToolCall clears interim chatter.
            if !content.is_empty() && has_calls {
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::TextDelta {
                        text: content.to_string(),
                        message_id: None,
                    },
                ));
            }
            let step_idx = v["step_index"].as_u64().unwrap_or(0);
            for (idx, tc) in calls.into_iter().flatten().enumerate() {
                let name = tc["name"].as_str().unwrap_or_default();
                let args = &tc["args"];
                let kind = tool_kind_str(ToolKind::from_agy_name(name));
                let mut locations = Vec::new();
                for key in ["Path", "TargetFile", "file_path", "path"] {
                    let p = unquote_agy_arg(&args[key]);
                    if !p.is_empty() {
                        locations.push(p);
                        break;
                    }
                }
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::ToolCall {
                        id: format!("agy-{step_idx}-{idx}"),
                        title: name.to_string(),
                        kind: kind.to_string(),
                        input: args.clone(),
                        locations,
                        patch: None,
                        patch_blob: None,
                    },
                ));
            }
            if !content.is_empty() && !has_calls {
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::TextDelta {
                        text: content.to_string(),
                        message_id: None,
                    },
                ));
            }
            true
        }
        "GENERIC" => {
            let content = v["content"].as_str().unwrap_or_default();
            let exit_failed = content
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("Command exited with code ")
                        .and_then(|r| r.trim_end_matches('.').parse::<i32>().ok())
                })
                .is_some_and(|code| code != 0);
            let failed = exit_failed || content.contains("Encountered error in tool execution");
            if failed && !content.trim().is_empty() {
                let step_idx = v["step_index"].as_u64().unwrap_or(0);
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::ToolUpdate {
                        id: format!("agy-step-{step_idx}"),
                        status: Some("failed".into()),
                        output: Some(content.trim().to_string()),
                        output_blob: None,
                        is_error: true,
                        patch: None,
                        patch_blob: None,
                    },
                ));
            }
            true
        }
        "SYSTEM_MESSAGE" | "CHECKPOINT" | "EPHEMERAL_MESSAGE" | "ERROR_MESSAGE" => true,
        _ => false,
    }
}

fn flush_feed_to_events(feed: &mut protoagent_core::feed::Feed, out: &mut Vec<CanonicalEnvelope>) {
    let items = std::mem::take(&mut feed.items);
    let partial = std::mem::take(&mut feed.partial);
    *feed = protoagent_core::feed::Feed::default();
    for item in items {
        match item {
            // Internal reasoning is stripped for portable handoffs.
            Item::Thinking { .. } => {}
            Item::User { text, .. } => {
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::User {
                        text,
                        attachments: Vec::new(),
                    },
                ));
            }
            Item::Text { text, scope_id } => {
                out.push(CanonicalEnvelope::acp(
                    0,
                    scope_id,
                    CanonicalEvent::TextDelta {
                        text,
                        message_id: None,
                    },
                ));
            }
            Item::Tool {
                id,
                name,
                kind,
                input,
                result,
                is_error,
                output_blob,
                scope_id,
                ..
            } => {
                let locations = protoagent_core::feed::tool_file_path(&input)
                    .map(|p| vec![p.to_string()])
                    .unwrap_or_default();
                out.push(CanonicalEnvelope::acp(
                    0,
                    scope_id.clone(),
                    CanonicalEvent::ToolCall {
                        id: id.clone(),
                        title: name,
                        kind: tool_kind_str(kind).to_string(),
                        input,
                        locations,
                        patch: None,
                        patch_blob: None,
                    },
                ));
                if result.is_some() || output_blob.is_some() || is_error {
                    out.push(CanonicalEnvelope::acp(
                        0,
                        scope_id,
                        CanonicalEvent::ToolUpdate {
                            id,
                            status: Some(if is_error { "failed" } else { "completed" }.into()),
                            output: result,
                            output_blob,
                            is_error,
                            patch: None,
                            patch_blob: None,
                        },
                    ));
                }
            }
            Item::TurnEnd {
                error, error_kind, ..
            } => {
                let stop_reason = if error.is_some() { "error" } else { "end_turn" };
                out.push(CanonicalEnvelope::acp(
                    0,
                    None,
                    CanonicalEvent::TurnEnd {
                        stop_reason: stop_reason.into(),
                        error,
                        error_kind,
                        usage: None,
                    },
                ));
            }
            _ => {}
        }
    }
    let partial_trimmed = partial.trim();
    if !partial_trimmed.is_empty() {
        out.push(CanonicalEnvelope::acp(
            0,
            None,
            CanonicalEvent::TextDelta {
                text: partial_trimmed.to_string(),
                message_id: None,
            },
        ));
    }
}

fn tool_kind_str(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Search => "search",
        ToolKind::Edit => "edit",
        ToolKind::Write => "write",
        ToolKind::Shell => "execute",
        ToolKind::Fetch => "fetch",
        ToolKind::Plan => "plan",
        ToolKind::Subagent | ToolKind::Ask | ToolKind::Other => "other",
    }
}

/// Converts structured headless/transcript log bytes into canonical envelopes chronologically
/// while stripping internal `ThoughtDelta` / `Item::Thinking` / `thinking` reasoning blocks and
/// subagent lines. Fails closed with zero plain-PTY fallback so truncated JSON or thinking-only
/// logs can never leak raw JSON or reasoning into a handoff.
fn events_from_structured_log(raw: &[u8]) -> Vec<CanonicalEnvelope> {
    if raw.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(raw);
    let mut out = Vec::new();
    let mut feed = protoagent_core::feed::Feed::default();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Guard against `CanonicalEnvelope`'s lenient Deserialize defaulting missing `proto`/`event`
        // to `("acp", Unknown)` on Claude/agy/plain JSONL lines.
        if protoagent_core::feed::acp::is_acp_line(trimmed) {
            if let Ok(env) = serde_json::from_str::<CanonicalEnvelope>(trimmed) {
                if env.proto == "acp" {
                    flush_feed_to_events(&mut feed, &mut out);
                    if !matches!(env.event, CanonicalEvent::ThoughtDelta { .. }) {
                        out.push(env);
                    }
                }
            }
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if v.is_object() {
                if is_agy_native_type(&v) {
                    flush_feed_to_events(&mut feed, &mut out);
                    push_agy_native_event(&v, &mut out);
                    continue;
                }
                // Exclude Claude sidechain/subagent records from root deliverable scope.
                if v["isSidechain"].as_bool() == Some(true)
                    || v["parent_tool_use_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    || v["parentToolUseId"].as_str().is_some_and(|s| !s.is_empty())
                {
                    continue;
                }
                feed.apply(trimmed);
            }
        }
    }
    flush_feed_to_events(&mut feed, &mut out);
    out
}

/// Converts interactive non-headless PTY log bytes into a single tail-bounded text event after
/// stripping ANSI escapes. Arbitrary JSON snippets printed in the terminal are preserved verbatim.
fn events_from_pty_log(raw: &[u8]) -> Vec<CanonicalEnvelope> {
    if raw.is_empty() {
        return Vec::new();
    }
    let stripped = protoagent_core::extract::strip_ansi(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let slice = truncate_tail_utf8(trimmed, DEFAULT_HANDOFF_MAX_BYTES);
    vec![CanonicalEnvelope::acp(
        0,
        None,
        CanonicalEvent::TextDelta {
            text: slice.to_string(),
            message_id: None,
        },
    )]
}

fn is_regular_non_empty_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
}

/// Selects the single main transcript file inside `convo_dir`, never concatenating nested
/// `subagents/` transcripts into root scope.
fn select_main_convo_transcript(convo_dir: &Path, agent_session_id: &str) -> Option<PathBuf> {
    if valid_session_id(agent_session_id) {
        let candidates = [
            convo_dir.join(format!("{agent_session_id}.jsonl")),
            convo_dir
                .join("brain")
                .join(agent_session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl"),
            convo_dir
                .join("brain")
                .join(agent_session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript_full.jsonl"),
        ];
        for cand in candidates {
            if is_regular_non_empty_file(&cand) {
                return Some(cand);
            }
        }
    }

    let mut files: Vec<PathBuf> = walk(convo_dir)
        .into_iter()
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .filter(|p| {
            p.strip_prefix(convo_dir).is_ok_and(|rel| {
                !rel.components().any(|c| {
                    c.as_os_str()
                        .to_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("subagents"))
                })
            })
        })
        .filter(|p| is_regular_non_empty_file(p))
        .collect();
    files.sort_by_key(|p| {
        let is_full = p.file_name().and_then(|n| n.to_str()) == Some("transcript_full.jsonl");
        let depth = p
            .strip_prefix(convo_dir)
            .map_or(usize::MAX, |rel| rel.components().count());
        (is_full, depth, p.clone())
    });
    files.into_iter().next()
}

/// Reads up to `max_bytes` from the end of regular file `path`, dropping any partial leading line
/// when seeking past offset 0. Returns `(bytes, was_tailed)`.
fn read_file_tail_line_aligned(path: &Path, max_bytes: usize) -> anyhow::Result<(Vec<u8>, bool)> {
    let meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        meta.file_type().is_file(),
        "refusing non-regular transcript file {}",
        path.display()
    );
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok((Vec::new(), false));
    }
    if len <= max_bytes as u64 {
        let mut buf = Vec::new();
        f.take(max_bytes as u64).read_to_end(&mut buf)?;
        return Ok((buf, false));
    }
    f.seek(SeekFrom::Start(len - max_bytes as u64))?;
    let mut raw = Vec::new();
    f.take(max_bytes as u64).read_to_end(&mut raw)?;
    if let Some(pos) = raw.iter().position(|&b| b == b'\n') {
        Ok((raw[pos + 1..].to_vec(), true))
    } else {
        // Entire tail window is a single partial line -> fail closed.
        Ok((Vec::new(), true))
    }
}

/// Reads a bounded prefix of a tailed transcript solely to recover the initial user goal when
/// `Assignment::prompt` is empty.
fn read_initial_goal_from_prefix(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut raw = Vec::new();
    f.take(MAX_CONVO_GOAL_PREFIX_BYTES as u64)
        .read_to_end(&mut raw)
        .ok()?;
    let slice = if len > MAX_CONVO_GOAL_PREFIX_BYTES as u64 {
        let end = raw.iter().rposition(|&b| b == b'\n')?;
        &raw[..end]
    } else {
        &raw[..]
    };
    let events = events_from_structured_log(slice);
    for env in events {
        if env.scope_id.is_none() {
            if let CanonicalEvent::User { text, .. } = env.event {
                let t = text.trim();
                if t.is_empty() {
                    continue;
                }
                if let Some(parsed) = parse_seeded_handoff_prompt(t) {
                    if !parsed.goal.is_empty() {
                        return Some(parsed.goal);
                    }
                    continue;
                }
                return Some(t.to_string());
            }
        }
    }
    None
}

fn read_convo_fallback_handoff(
    convo_dir: &Path,
    src: &Assignment,
) -> anyhow::Result<PortableHandoff> {
    let meta = std::fs::symlink_metadata(convo_dir)?;
    anyhow::ensure!(
        meta.file_type().is_dir(),
        "move package convo path must be a regular directory"
    );
    let Some(main_path) = select_main_convo_transcript(convo_dir, &src.agent_session_id) else {
        anyhow::bail!("the move package has no conversation transcripts to import");
    };
    let (tail, was_tailed) = read_file_tail_line_aligned(&main_path, MAX_CONVO_FALLBACK_BYTES)?;
    anyhow::ensure!(
        !tail.is_empty(),
        "the move package has no conversation transcripts to import"
    );
    let events = events_from_structured_log(&tail);
    let effective_prompt = if !src.prompt.trim().is_empty() {
        src.prompt.clone()
    } else if was_tailed {
        read_initial_goal_from_prefix(&main_path).unwrap_or_default()
    } else {
        String::new()
    };
    Ok(build_move_handoff(
        &events,
        &effective_prompt,
        &src.title,
        None,
        None,
    ))
}

/// The files of the package at `dir`, named from it.
pub(crate) fn package_files(dir: &Path) -> anyhow::Result<Vec<MoveFile>> {
    walk(dir)
        .into_iter()
        .map(|f| {
            Ok(MoveFile {
                name: f.strip_prefix(dir)?.to_string_lossy().to_string(),
                size: std::fs::metadata(&f)?.len(),
            })
        })
        .collect()
}

/// Files under `dir`, recursively (skipping symlinks); nothing when it does not exist.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            out.extend(walk(&p));
        } else if ft.is_file() {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// An agent session id that names a single file under `convo`, never a path traversal.
fn valid_session_id(sid: &str) -> bool {
    !sid.is_empty() && sid != "." && sid != ".." && !sid.contains(['/', '\\', '\0'])
}

/// Brings `pkg.plan.branch` at `pkg.head` into the repo of `workdir` and checks it out in a
/// new worktree at `path`; `from` is the branch's ref in the bundle. Fetches `origin` only when the
/// bundle's prerequisites (or the head, without a bundle) are missing; git refuses a branch that
/// exists here with other commits.
pub(crate) fn import_branch(
    workdir: &Path,
    dir: &Path,
    pkg: &MovePackage,
    from: &str,
    path: &Path,
    laps: &mut Laps,
) -> anyhow::Result<()> {
    let b = &pkg.plan.branch;
    let bundle = dir.join(BUNDLE);
    let bundle_s = bundle.to_string_lossy().to_string();
    let have = || {
        if bundle.exists() {
            git(workdir, &["bundle", "verify", "-q", &bundle_s]).is_ok()
        } else {
            git(
                workdir,
                &["cat-file", "-e", &format!("{}^{{commit}}", pkg.head)],
            )
            .is_ok()
        }
    };
    if !have() && !pkg.plan.remote.is_empty() {
        // errors are left to the next step, which names what is missing
        let ssh = std::env::var("GIT_SSH_COMMAND").unwrap_or("ssh -o BatchMode=yes".into());
        let _ = protoagent_sys::output(
            Command::new("git")
                .arg("-C")
                .arg(workdir)
                .args(["fetch", "-q", "origin"])
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_SSH_COMMAND", ssh),
        );
        laps.lap("fetch origin");
    }
    if bundle.exists() {
        let spec = format!("{from}:refs/heads/{b}");
        git(workdir, &["fetch", "-q", &bundle_s, &spec])?;
    } else {
        match git(
            workdir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{b}"),
            ],
        ) {
            Ok(tip) => anyhow::ensure!(tip == pkg.head, "it exists here with other commits"),
            Err(_) => drop(git(workdir, &["branch", b, &pkg.head])?),
        }
    }
    laps.lap("branch");
    git(
        workdir,
        &["worktree", "add", "-q", &path.to_string_lossy(), b],
    )?;
    laps.lap("worktree");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_paths_stay_in_their_folder() {
        let home = std::env::temp_dir().join(format!("pa-move-paths-{}", std::process::id()));
        let m = Manager::new(home.clone(), std::process::id() as i32);
        assert!(m.package_dir("..").is_err());
        assert!(m.package_dir("").is_err());
        assert!(m.package_file("t1", "../x").is_err());
        assert!(m.package_file("t1", "/etc/passwd").is_err());
        assert_eq!(
            m.package_file("t1", "convo/a.jsonl").unwrap(),
            home.join("moves/t1/convo/a.jsonl")
        );
        // oversized offset is refused before creating or growing the file
        assert!(m
            .move_write("t1", "convo/a.jsonl", MAX_MOVE_FILE, b"x")
            .is_err());
        assert!(!home.join("moves/t1/convo/a.jsonl").exists());
        assert!(valid_session_id("abc-123"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id(".."));
        assert!(!valid_session_id("../escape"));
        assert!(!valid_session_id("a/b"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_convo_export_and_import_round_trip_rewrites_workspace_uri() {
        let root = std::env::temp_dir().join(format!("pa-move-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_data = root.join("src_agy");
        let dst_data = root.join("dst_agy");
        let pkg_convo = root.join("pkg/convo");
        let sid = "conv-move-1";

        let src_db = src_data.join("conversations").join(format!("{sid}.db"));
        std::fs::create_dir_all(src_db.parent().unwrap()).unwrap();
        std::fs::write(&src_db, b"dummy-db-bytes").unwrap();
        let src_brain = src_data.join("brain").join(sid);
        let src_tr = src_brain.join(".system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(src_tr.parent().unwrap()).unwrap();
        std::fs::write(&src_tr, b"{\"type\":\"USER_INPUT\"}\n").unwrap();
        std::fs::write(src_brain.join("plan.md"), b"# Plan\n").unwrap();

        let mut src_profile = Profile::builtin("agy").unwrap();
        src_profile.detect.db = src_data
            .join("conversation_summaries.db")
            .to_string_lossy()
            .into_owned();
        let bundle = move_bundle_for(&src_profile).unwrap();
        bundle.verify_source(&src_profile, "/src", sid).unwrap();
        assert!(bundle.byte_size(&src_profile, "/src", sid) > 0);
        bundle
            .export(&src_profile, "/src", sid, &pkg_convo)
            .unwrap();
        assert!(pkg_convo
            .join("conversations")
            .join(format!("{sid}.db"))
            .is_file());
        assert!(pkg_convo.join("brain").join(sid).join("plan.md").is_file());

        let mut dst_profile = Profile::builtin("agy").unwrap();
        dst_profile.detect.db = dst_data
            .join("conversation_summaries.db")
            .to_string_lossy()
            .into_owned();
        bundle
            .ensure_target_absent(&dst_profile, "/target/my repo", sid)
            .unwrap();
        bundle
            .import(&dst_profile, "/target/my repo", sid, &pkg_convo)
            .unwrap();

        assert_eq!(
            std::fs::read(dst_data.join("conversations").join(format!("{sid}.db"))).unwrap(),
            b"dummy-db-bytes"
        );
        assert_eq!(
            std::fs::read(dst_data.join("brain").join(sid).join("plan.md")).unwrap(),
            b"# Plan\n"
        );
        assert!(
            bundle
                .ensure_target_absent(&dst_profile, "/target/my repo", sid)
                .is_err(),
            "duplicate import must be refused"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn move_write_enforces_total_size_limit_incrementally() {
        let home = std::env::temp_dir().join(format!("pa-move-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let m = Manager::new(home.clone(), std::process::id() as i32);

        m.move_write_with_limits("tok1", "a.bin", 0, b"123456", 16, 10)
            .unwrap();
        // Overwriting existing bytes does not grow total size.
        m.move_write_with_limits("tok1", "a.bin", 0, b"abcdef", 16, 10)
            .unwrap();
        // Second file fits within total budget (6 + 4 = 10).
        m.move_write_with_limits("tok1", "b.bin", 0, b"wxyz", 16, 10)
            .unwrap();
        // Exceeding total budget is rejected without modifying existing files.
        assert!(m
            .move_write_with_limits("tok1", "c.bin", 0, b"!", 16, 10)
            .is_err());
        assert!(!home.join("moves/tok1/c.bin").exists());
        assert_eq!(
            std::fs::read(home.join("moves/tok1/a.bin")).unwrap(),
            b"abcdef"
        );
        assert_eq!(
            std::fs::read(home.join("moves/tok1/b.bin")).unwrap(),
            b"wxyz"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn handoff_fallback_rejects_ineligible_profiles_empty_and_tampered_inputs() {
        let home = std::env::temp_dir().join(format!("pa-move-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);

        let base_a = Assignment {
            id: "abcd1234".into(),
            agent: "cline".into(),
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };

        // shell / sh / pipeline steps are rejected.
        let shell = Profile::builtin("shell").unwrap();
        assert!(!supports_handoff_move(&shell));
        assert!(m.resolve_move_strategy(&base_a, &shell).is_err());

        let sh = Profile::builtin("sh").unwrap();
        assert!(!supports_handoff_move(&sh));
        assert!(m.resolve_move_strategy(&base_a, &sh).is_err());

        let cline = Profile::builtin("cline").unwrap();
        assert!(supports_handoff_move(&cline));
        let mut step_a = base_a.clone();
        step_a.run = "run-1".into();
        assert!(m.resolve_move_strategy(&step_a, &cline).is_err());

        // Empty session with no log fails cleanly even when prompt is set.
        let mut empty_a = base_a.clone();
        empty_a.prompt = "ignored without log".into();
        assert!(m
            .build_session_handoff(&empty_a, &cline, None, None)
            .is_err());

        // Symlink and oversized handoff.md are refused.
        let pkg_dir = home.join("moves/tokbad");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let target = home.join("secret.txt");
        std::fs::write(&target, b"secret").unwrap();
        std::os::unix::fs::symlink(&target, pkg_dir.join(HANDOFF_FILE)).unwrap();
        assert!(
            read_bounded_regular_utf8(&pkg_dir.join(HANDOFF_FILE), MAX_HANDOFF_IMPORT_BYTES)
                .is_err()
        );
        std::fs::remove_file(pkg_dir.join(HANDOFF_FILE)).unwrap();
        std::fs::write(
            pkg_dir.join(HANDOFF_FILE),
            vec![b'x'; MAX_HANDOFF_IMPORT_BYTES + 1],
        )
        .unwrap();
        assert!(
            read_bounded_regular_utf8(&pkg_dir.join(HANDOFF_FILE), MAX_HANDOFF_IMPORT_BYTES)
                .is_err()
        );

        // Tampered blob hash and traversal blob name are rejected and clean up target blobs.
        let bad_sha = "a".repeat(64);
        let blobs_dir = pkg_dir.join(BLOBS_DIR);
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&bad_sha), b"not matching sha256").unwrap();
        assert!(m.import_handoff_blobs("tgt1", &pkg_dir).is_err());
        assert!(!m.blobs.session_dir("tgt1").unwrap().exists());

        std::fs::remove_file(blobs_dir.join(&bad_sha)).unwrap();
        std::fs::write(blobs_dir.join("bad-name"), b"x").unwrap();
        assert!(m.import_handoff_blobs("tgt2", &pkg_dir).is_err());
        assert!(!m.blobs.session_dir("tgt2").unwrap().exists());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn events_from_log_bytes_strips_thought_and_thinking_without_leaking_json() {
        let acp_raw = format!(
            "{}\n{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::ThoughtDelta {
                    text: "SECRET_ACP_THOUGHT".into(),
                    message_id: None,
                }
            ))
            .unwrap(),
            serde_json::to_string(&CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: "ACP_PUBLIC".into(),
                    message_id: None,
                }
            ))
            .unwrap()
        );
        let h_acp = build_handoff(
            &events_from_structured_log(acp_raw.as_bytes()),
            &HandoffOpts::default(),
        );
        assert!(h_acp.render().contains("ACP_PUBLIC"));
        assert!(!h_acp.render().contains("SECRET_ACP_THOUGHT"));

        // Claude JSONL with thinking only must NOT fall back to raw JSON text.
        let thinking_only = br#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"SECRET_CLAUDE_THINKING"}]}}"#;
        assert!(events_from_structured_log(thinking_only).is_empty());

        // Mixed Claude JSONL keeps text and strips thinking.
        let mixed = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"SECRET_MIXED"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"CLAUDE_PUBLIC"}]}}"#,
            "\n"
        );
        let h_mixed = build_handoff(
            &events_from_structured_log(mixed.as_bytes()),
            &HandoffOpts::default(),
        );
        assert!(h_mixed.render().contains("CLAUDE_PUBLIC"));
        assert!(!h_mixed.render().contains("SECRET_MIXED"));
    }

    #[test]
    fn second_fallback_move_preserves_original_goal_and_new_deliverable() {
        let home = std::env::temp_dir().join(format!("pa-move-hop2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let cline = Profile::builtin("cline").unwrap();

        let h1_events = vec![CanonicalEnvelope::acp(
            1,
            None,
            CanonicalEvent::TextDelta {
                text: format!("NODE_A_WORK {}", "x".repeat(20 * 1024)),
                message_id: None,
            },
        )];
        let h1 = build_move_handoff(&h1_events, "ORIG_GOAL", "Move test", None, None);
        let h1_md = h1.render();
        assert!(h1_md.len() <= DEFAULT_HANDOFF_MAX_BYTES);
        assert_eq!(h1.goal, "ORIG_GOAL");

        let seeded_prompt = seed_prompt_from_handoff(&h1_md);
        let a2 = Assignment {
            id: "hop2sess".into(),
            agent: "cline".into(),
            title: "Move test".into(),
            prompt: seeded_prompt.clone(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut log = Vec::new();
        for env in [
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::User {
                    text: seeded_prompt,
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::ToolCall {
                    id: "tc-b".into(),
                    title: "Edit".into(),
                    kind: "edit".into(),
                    input: serde_json::Value::Null,
                    locations: vec!["src/b.rs".into()],
                    patch: None,
                    patch_blob: None,
                },
            ),
            CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "NEW_WORK_ON_NODE_B".into(),
                    message_id: None,
                },
            ),
        ] {
            serde_json::to_writer(&mut log, &env).unwrap();
            log.push(b'\n');
        }
        std::fs::write(home.join("logs/hop2sess.log"), log).unwrap();

        let h2 = m.build_session_handoff(&a2, &cline, None, None).unwrap();
        assert_eq!(h2.goal, "ORIG_GOAL");
        assert!(
            h2.deliverable.contains("NEW_WORK_ON_NODE_B"),
            "deliverable lost on second hop: {h2:?}"
        );
        assert!(h2.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn move_handoff_keeps_tail_for_large_chat_and_plain_pty_logs() {
        let home = std::env::temp_dir().join(format!("pa-move-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);

        // Case A: > 20 KiB ACP chat deliverable keeps tail.
        let cline = Profile::builtin("cline").unwrap();
        let a_chat = Assignment {
            id: "chatbig1".into(),
            agent: "cline".into(),
            prompt: "Keep chat tail".into(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let chat_env = CanonicalEnvelope::acp(
            1,
            None,
            CanonicalEvent::TextDelta {
                text: format!("OLD_HEAD {} NEWEST_CHAT_TAIL", "c".repeat(22 * 1024)),
                message_id: None,
            },
        );
        std::fs::write(
            home.join("logs/chatbig1.log"),
            format!("{}\n", serde_json::to_string(&chat_env).unwrap()),
        )
        .unwrap();
        let h_chat = m
            .build_session_handoff(&a_chat, &cline, None, None)
            .unwrap();
        assert!(h_chat.deliverable.contains("NEWEST_CHAT_TAIL"));
        assert!(!h_chat.deliverable.contains("OLD_HEAD"));
        assert!(h_chat.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);

        // Case B: > 20 KiB plain PTY log with non-empty goal keeps newest PTY tail.
        let codex = Profile::builtin("codex").unwrap();
        let a_pty = Assignment {
            id: "ptybig01".into(),
            agent: "codex".into(),
            prompt: "Keep PTY tail".into(),
            headless: false,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let pty_text = format!(
            "\x1b[32mOLD_PTY_HEAD {} NEWEST_PTY_TAIL\x1b[0m\n",
            "p".repeat(22 * 1024)
        );
        std::fs::write(home.join("logs/ptybig01.log"), pty_text).unwrap();
        let h_pty = m.build_session_handoff(&a_pty, &codex, None, None).unwrap();
        assert!(h_pty.deliverable.contains("NEWEST_PTY_TAIL"));
        assert!(!h_pty.deliverable.contains("OLD_PTY_HEAD"));
        assert!(h_pty.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn multi_turn_session_carries_recent_user_instructions_within_budget() {
        // Case A: Under 16 KiB total -> 4.2 KiB prompt and follow-ups survive verbatim without
        // premature truncation (truncated == false).
        let large_prompt = format!(
            "LONG_GOAL_{}_FINAL_CONSTRAINT_MUST_SURVIVE",
            "g".repeat(4200)
        );
        let under_events = vec![
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::User {
                    text: large_prompt.clone(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::User {
                    text: "SMALL_FOLLOWUP_KEEP".into(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "SHORT_DELIV".into(),
                    message_id: None,
                },
            ),
        ];
        let h_under = build_move_handoff(&under_events, &large_prompt, "Under budget", None, None);
        assert!(!h_under.truncated, "under-budget handoff must not truncate");
        assert!(h_under.goal.contains("FINAL_CONSTRAINT_MUST_SURVIVE"));
        assert!(h_under.render().contains("SMALL_FOLLOWUP_KEEP"));
        assert_eq!(h_under.deliverable, "SHORT_DELIV");

        // Case B: Over 16 KiB total -> drops oldest long follow-up, keeps goal, newest
        // follow-ups, and deliverable tail with truncated == true.
        let events = vec![
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::User {
                    text: "INITIAL_GOAL".into(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::User {
                    text: format!("OLD_LONG_TURN {}", "u".repeat(6 * 1024)),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::User {
                    text: "FOLLOWUP_TURN_2".into(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                4,
                None,
                CanonicalEvent::User {
                    text: "LATEST_USER_INSTRUCTION".into(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                5,
                None,
                CanonicalEvent::TextDelta {
                    text: format!("{} CURRENT_DELIVERABLE", "d".repeat(13 * 1024)),
                    message_id: None,
                },
            ),
        ];
        let h = build_move_handoff(&events, "INITIAL_GOAL", "Multi-turn", None, None);
        let rendered = h.render();
        assert!(h.truncated);
        assert_eq!(h.goal, "INITIAL_GOAL");
        assert!(rendered.contains("LATEST_USER_INSTRUCTION"), "{rendered}");
        assert!(rendered.contains("FOLLOWUP_TURN_2"), "{rendered}");
        assert!(!rendered.contains("OLD_LONG_TURN"), "{rendered}");
        assert!(h.deliverable.contains("CURRENT_DELIVERABLE"));
        assert!(rendered.len() <= DEFAULT_HANDOFF_MAX_BYTES);
    }

    #[test]
    fn second_fallback_move_without_new_work_carries_deliverable_failure_and_blobs() {
        let home = std::env::temp_dir().join(format!("pa-move-hop2-carry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let cline = Profile::builtin("cline").unwrap();

        let blob = m
            .blobs
            .put_bytes("carry001", "text/plain", b"node1-artifact-bytes")
            .unwrap();
        let h1_events = vec![
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::ToolUpdate {
                    id: "t1".into(),
                    status: Some("failed".into()),
                    output: Some("NODE1_FAILURE".into()),
                    output_blob: Some(blob.clone()),
                    is_error: true,
                    patch: None,
                    patch_blob: None,
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: "NODE1_RESULT".into(),
                    message_id: None,
                },
            ),
        ];
        let h1 = build_move_handoff(&h1_events, "ORIG_GOAL", "Carry", None, None);
        let seeded = seed_prompt_from_handoff(&h1.render());

        // Hop 2 moves on with an empty log (zero new turns) while holding Hop 1's blob.
        let a_empty = Assignment {
            id: "carry001".into(),
            agent: "cline".into(),
            title: "Carry".into(),
            prompt: seeded.clone(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let h2_empty = m
            .build_session_handoff(&a_empty, &cline, None, None)
            .unwrap();
        assert_eq!(h2_empty.goal, "ORIG_GOAL");
        assert!(h2_empty.deliverable.contains("NODE1_RESULT"));
        assert_eq!(h2_empty.last_failure.as_deref(), Some("NODE1_FAILURE"));
        assert!(h2_empty.blob_refs.iter().any(|b| b.sha256 == blob.sha256));

        // Hop 2 moves on with only the echoed seeded prompt in its log.
        let echo_env = CanonicalEnvelope::acp(
            1,
            None,
            CanonicalEvent::User {
                text: seeded,
                attachments: Vec::new(),
            },
        );
        std::fs::write(
            home.join("logs/carry001.log"),
            format!("{}\n", serde_json::to_string(&echo_env).unwrap()),
        )
        .unwrap();
        let h2_echo = m
            .build_session_handoff(&a_empty, &cline, None, None)
            .unwrap();
        assert_eq!(h2_echo.goal, "ORIG_GOAL");
        assert!(h2_echo.deliverable.contains("NODE1_RESULT"));
        assert_eq!(h2_echo.last_failure.as_deref(), Some("NODE1_FAILURE"));
        assert!(h2_echo.blob_refs.iter().any(|b| b.sha256 == blob.sha256));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn seeded_handoff_preserves_embedded_headings_and_blocks_deliverable_section_reentry() {
        // Case A: Goal containing `## Changes` and `## Deliverable` round-trips intact on hop 2.
        let tricky_goal =
            "Fix parser\n\n## Changes\nONLY_EDIT_PARSER\n## Deliverable\nSTILL_PART_OF_GOAL";
        let h1 = build_move_handoff(
            &[CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::TextDelta {
                    text: "FIRST_DELIV".into(),
                    message_id: None,
                },
            )],
            tricky_goal,
            "Headings",
            None,
            None,
        );
        let seeded_a = seed_prompt_from_handoff(&h1.render());
        let h2_a = build_move_handoff(&[], &seeded_a, "Headings", None, None);
        assert_eq!(h2_a.goal, tricky_goal, "got goal:\n{}", h2_a.goal);
        assert_eq!(h2_a.deliverable, "FIRST_DELIV");

        // Case B: Hop-1 deliverable containing `## Goal` / `## Constraints` (both escaped
        // round-trip and legacy unescaped) cannot corrupt goal or inject fake constraints.
        let tricky_deliv =
            "Spec overview\n\n## Goal\nSPEC_FAKE_GOAL\n\n## Constraints\n- SPEC_FAKE_BULLET";
        let h1_b = build_move_handoff(
            &[
                CanonicalEnvelope::acp(
                    1,
                    None,
                    CanonicalEvent::User {
                        text: "ORIG_GOAL".into(),
                        attachments: Vec::new(),
                    },
                ),
                CanonicalEnvelope::acp(
                    2,
                    None,
                    CanonicalEvent::User {
                        text: "REAL_FOLLOWUP".into(),
                        attachments: Vec::new(),
                    },
                ),
                CanonicalEnvelope::acp(
                    3,
                    None,
                    CanonicalEvent::TextDelta {
                        text: tricky_deliv.into(),
                        message_id: None,
                    },
                ),
            ],
            "ORIG_GOAL",
            "Spec",
            None,
            None,
        );
        let h2_b = build_move_handoff(
            &[],
            &seed_prompt_from_handoff(&h1_b.render()),
            "Spec",
            None,
            None,
        );
        assert_eq!(h2_b.goal, "ORIG_GOAL");
        assert!(h2_b.constraints.iter().any(|c| c.contains("REAL_FOLLOWUP")));
        assert!(!h2_b
            .constraints
            .iter()
            .any(|c| c.contains("SPEC_FAKE_BULLET")));
        assert_eq!(h2_b.deliverable, tricky_deliv);

        // Legacy unescaped prompt also stays monotonic.
        let legacy_unescaped = format!(
            "{HANDOFF_PROMPT_PREFIX}\n\n## Goal\nORIG_GOAL\n\n## Constraints\n- User follow-up: REAL_FOLLOWUP\n\n## Deliverable\nSpec overview\n\n## Goal\nSPEC_FAKE_GOAL\n\n## Constraints\n- SPEC_FAKE_BULLET\n"
        );
        let h2_legacy = build_move_handoff(&[], &legacy_unescaped, "Spec", None, None);
        assert_eq!(h2_legacy.goal, "ORIG_GOAL");
        assert!(!h2_legacy
            .constraints
            .iter()
            .any(|c| c.contains("SPEC_FAKE_BULLET")));
        assert!(h2_legacy
            .constraints
            .iter()
            .any(|c| c.contains("REAL_FOLLOWUP")));
        assert!(h2_legacy.deliverable.contains("SPEC_FAKE_GOAL"));
    }

    #[test]
    fn plain_pty_sessions_preserve_output_with_json_snippets_and_non_headless_acp() {
        let home = std::env::temp_dir().join(format!("pa-move-pty-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);

        // Case A: codex non-headless PTY log printing JSON objects and wrapped `{"` lines.
        let codex = Profile::builtin("codex").unwrap();
        std::fs::write(
            home.join("logs/ptyjson1.log"),
            "{\"status\":\"ok\"}\n{\"wrapped\":\n  \"value\"}\nPTY_ANSWER\n",
        )
        .unwrap();
        let a_codex = Assignment {
            id: "ptyjson1".into(),
            agent: "codex".into(),
            prompt: "Run curl".into(),
            headless: false,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let h_codex = m
            .build_session_handoff(&a_codex, &codex, None, None)
            .unwrap();
        assert!(
            h_codex.deliverable.contains("PTY_ANSWER"),
            "got: {:?}",
            h_codex.deliverable
        );
        assert!(h_codex.deliverable.contains("{\"status\":\"ok\"}"));

        // Case B: Non-headless interactive ACP profiles (cline, copilot) preserve PTY logs.
        for (sid, name) in [("ptycline", "cline"), ("ptycopil", "copilot")] {
            let prof = Profile::builtin(name).unwrap();
            std::fs::write(
                home.join("logs").join(format!("{sid}.log")),
                "\x1b[33m{\"k\":\"v\"}\x1b[0m\nACP_PTY_OUTPUT\n",
            )
            .unwrap();
            let a = Assignment {
                id: sid.into(),
                agent: name.into(),
                prompt: "Interactive".into(),
                headless: false,
                workdir: home.to_string_lossy().into_owned(),
                ..Default::default()
            };
            let h = m.build_session_handoff(&a, &prof, None, None).unwrap();
            assert!(
                h.deliverable.contains("ACP_PTY_OUTPUT"),
                "{name} PTY dropped: {:?}",
                h.deliverable
            );
        }

        // Case C: Headless sessions fail closed on thinking-only, truncated JSON, and giant lines.
        let cline = Profile::builtin("cline").unwrap();
        std::fs::write(
            home.join("logs/hlthink1.log"),
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"SECRET_HL"}]}}"#,
        )
        .unwrap();
        let a_hl = Assignment {
            id: "hlthink1".into(),
            agent: "cline".into(),
            prompt: "Headless".into(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let h_hl = m.build_session_handoff(&a_hl, &cline, None, None).unwrap();
        assert!(h_hl.deliverable.is_empty());
        assert!(!h_hl.render().contains("SECRET_HL"));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn mixed_transport_and_truncated_json_logs_do_not_drop_or_leak() {
        // Case A: ACP followed by newer legacy Claude stream-json keeps newer Claude deliverable.
        let acp_then_claude = format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::TextDelta {
                    text: "OLD_ACP".into(),
                    message_id: None,
                }
            ))
            .unwrap(),
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"src/a.rs"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"NEWER_CLAUDE_DELIVERABLE"}]}}"#
        );
        let h_a = build_move_handoff(
            &events_from_structured_log(acp_then_claude.as_bytes()),
            "Mixed A",
            "",
            None,
            None,
        );
        assert_eq!(h_a.deliverable, "NEWER_CLAUDE_DELIVERABLE");

        // Case B: Legacy Claude stream-json followed by newer ACP keeps newer ACP deliverable.
        let claude_then_acp = format!(
            "{}\n{}\n{}\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"OLD_CLAUDE"}]}}"#,
            serde_json::to_string(&CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::ToolCall {
                    id: "tc2".into(),
                    title: "Edit".into(),
                    kind: "edit".into(),
                    input: serde_json::Value::Null,
                    locations: vec!["src/b.rs".into()],
                    patch: None,
                    patch_blob: None,
                }
            ))
            .unwrap(),
            serde_json::to_string(&CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "NEWER_ACP_DELIVERABLE".into(),
                    message_id: None,
                }
            ))
            .unwrap()
        );
        let h_b = build_move_handoff(
            &events_from_structured_log(claude_then_acp.as_bytes()),
            "Mixed B",
            "",
            None,
            None,
        );
        assert_eq!(h_b.deliverable, "NEWER_ACP_DELIVERABLE");

        // Case C: Truncated JSON line never falls through to plain PTY text.
        let truncated =
            br#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"SECRET_TRUNCATED"#;
        assert!(events_from_structured_log(truncated).is_empty());

        // Case D: > 4 MiB single JSON line without newline fails closed without leaking.
        let home = std::env::temp_dir().join(format!("pa-move-giant-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let cline = Profile::builtin("cline").unwrap();
        let mut giant = br#"{"type":"assistant","thinking":"SECRET_GIANT_THINKING"#.to_vec();
        giant.resize(MOVE_HANDOFF_LOG_TAIL_BYTES + 1024, b'x');
        std::fs::write(home.join("logs/giant001.log"), giant).unwrap();
        assert!(m.read_move_log_tail("giant001", true).is_empty());
        let a_giant = Assignment {
            id: "giant001".into(),
            agent: "cline".into(),
            prompt: "Giant".into(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        assert!(m
            .build_session_handoff(&a_giant, &cline, None, None)
            .is_err());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn portable_handoff_transfers_2_to_8_mib_blobs_omits_missing_and_runs_gc() {
        let home = std::env::temp_dir().join(format!("pa-move-blobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("logs")).unwrap();
        let m = Manager::new(home.clone(), std::process::id() as i32);
        let cline = Profile::builtin("cline").unwrap();

        let big_bytes = vec![b'B'; 3 * 1024 * 1024];
        let big_ref = m
            .blobs
            .put_bytes("srcblob1", "text/plain", &big_bytes)
            .unwrap();
        let missing_sha = "f".repeat(64);
        let missing_ref = protoagent_protocol::BlobRef {
            sha256: missing_sha.clone(),
            mime: "text/plain".into(),
            bytes: 123,
            preview: "missing".into(),
        };
        let mut log = Vec::new();
        for env in [
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::ToolUpdate {
                    id: "t1".into(),
                    status: Some("completed".into()),
                    output: None,
                    output_blob: Some(big_ref.clone()),
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::ToolUpdate {
                    id: "t2".into(),
                    status: Some("completed".into()),
                    output: None,
                    output_blob: Some(missing_ref),
                    is_error: false,
                    patch: None,
                    patch_blob: None,
                },
            ),
            CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "Done".into(),
                    message_id: None,
                },
            ),
        ] {
            serde_json::to_writer(&mut log, &env).unwrap();
            log.push(b'\n');
        }
        std::fs::write(home.join("logs/srcblob1.log"), log).unwrap();

        let a = Assignment {
            id: "srcblob1".into(),
            agent: "cline".into(),
            prompt: "Blob move".into(),
            headless: true,
            workdir: home.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let h = m.build_session_handoff(&a, &cline, None, None).unwrap();
        let rendered = h.render();
        assert!(rendered.contains(&big_ref.sha256));
        assert!(!rendered.contains(&missing_sha));
        assert_eq!(m.referenced_blobs_bytes("srcblob1", &h), 3 * 1024 * 1024);

        let pkg_dir = home.join("moves/pkgblob1");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        m.export_referenced_blobs("srcblob1", &h, &pkg_dir).unwrap();
        assert!(pkg_dir.join(BLOBS_DIR).join(&big_ref.sha256).is_file());

        m.import_handoff_blobs("dstblob1", &pkg_dir).unwrap();
        let imported_path = m
            .blobs
            .session_dir("dstblob1")
            .unwrap()
            .join(&big_ref.sha256);
        assert_eq!(std::fs::read(imported_path).unwrap(), big_bytes);

        // Oversized (> 8 MiB) blob is rejected and target blobs directory is cleaned up.
        let over_dir = home.join("moves/pkgover");
        let over_blobs = over_dir.join(BLOBS_DIR);
        std::fs::create_dir_all(&over_blobs).unwrap();
        let over_bytes = vec![b'O'; (MAX_MOVE_BLOB_BYTES as usize) + 1];
        let over_sha = crate::blobs::sha256_hex(&over_bytes);
        std::fs::write(over_blobs.join(&over_sha), &over_bytes).unwrap();
        assert!(m.import_handoff_blobs("dstover1", &over_dir).is_err());
        assert!(!m.blobs.session_dir("dstover1").unwrap().exists());

        // BlobStore::gc runs on import: stopped old session evicted, target pinned.
        let gc_home = home.join("gc");
        std::fs::create_dir_all(gc_home.join("logs")).unwrap();
        let mut gc_mgr = Manager::new(gc_home.clone(), std::process::id() as i32);
        gc_mgr.blobs = std::sync::Arc::new(crate::blobs::BlobStore::with_cap(
            gc_mgr.reg.logs_dir.clone(),
            1024,
        ));
        gc_mgr
            .blobs
            .put_bytes("stoppedold", "application/octet-stream", &vec![b'S'; 900])
            .unwrap();
        let gc_pkg = gc_home.join("moves/pkggc");
        std::fs::create_dir_all(gc_pkg.join(BLOBS_DIR)).unwrap();
        let new_bytes = vec![b'N'; 500];
        let new_sha = crate::blobs::sha256_hex(&new_bytes);
        std::fs::write(gc_pkg.join(BLOBS_DIR).join(&new_sha), &new_bytes).unwrap();
        gc_mgr.import_handoff_blobs("targetnew", &gc_pkg).unwrap();
        assert!(
            !gc_mgr.blobs.session_dir("stoppedold").unwrap().exists(),
            "old stopped session blobs should be evicted by GC"
        );
        assert!(gc_mgr
            .blobs
            .session_dir("targetnew")
            .unwrap()
            .join(&new_sha)
            .is_file());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn read_convo_fallback_handoff_handles_agy_subagents_and_large_tail() {
        let root = std::env::temp_dir().join(format!("pa-move-convo-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // Case A: agy native transcript parses USER_INPUT/PLANNER_RESPONSE and strips thinking.
        let agy_convo = root.join("agy_convo");
        let agy_tr = agy_convo.join("brain/sid-agy/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(agy_tr.parent().unwrap()).unwrap();
        let agy_lines = concat!(
            r#"{"type":"USER_INPUT","content":"<USER_REQUEST>Fix agy bug</USER_REQUEST>"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","step_index":1,"thinking":"SECRET_AGY_THOUGHT","tool_calls":[{"name":"edit_file","args":{"Path":"\"src/app.rs\""}}]}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","step_index":2,"thinking":"SECRET_AGY_THOUGHT_2","content":"AGY_FINAL_DELIVERABLE"}"#,
            "\n"
        );
        std::fs::write(&agy_tr, agy_lines).unwrap();
        let agy_src = Assignment {
            agent_session_id: "sid-agy".into(),
            ..Default::default()
        };
        let h_agy = read_convo_fallback_handoff(&agy_convo, &agy_src).unwrap();
        let agy_md = h_agy.render();
        assert_eq!(h_agy.goal, "Fix agy bug");
        assert!(h_agy.modified_files.contains(&"src/app.rs".into()));
        assert_eq!(h_agy.deliverable, "AGY_FINAL_DELIVERABLE");
        assert!(!agy_md.contains("SECRET_AGY_THOUGHT"));

        // Case B: Claude subagents dir and inline isSidechain records are excluded from root scope.
        let cl_convo = root.join("cl_convo");
        std::fs::create_dir_all(cl_convo.join("sid-cl/subagents")).unwrap();
        let cl_lines = concat!(
            r#"{"type":"user","message":{"content":"Main task"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"MAIN_DELIVERABLE"}]}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"INLINE_SIDECHAIN_TEXT"}]}}"#,
            "\n"
        );
        std::fs::write(cl_convo.join("sid-cl.jsonl"), cl_lines).unwrap();
        let sub_lines = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"st1","name":"Read","input":{}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"SUBAGENT_TEXT"}]}}"#,
            "\n"
        );
        std::fs::write(cl_convo.join("sid-cl/subagents/agent-x.jsonl"), sub_lines).unwrap();
        let cl_src = Assignment {
            agent_session_id: "sid-cl".into(),
            ..Default::default()
        };
        let h_cl = read_convo_fallback_handoff(&cl_convo, &cl_src).unwrap();
        assert_eq!(h_cl.deliverable, "MAIN_DELIVERABLE");
        assert!(!h_cl.render().contains("SUBAGENT_TEXT"));
        assert!(!h_cl.render().contains("INLINE_SIDECHAIN_TEXT"));

        // Case C: > 4 MiB native transcript reads line-aligned tail and recovers initial goal.
        let big_convo = root.join("big_convo");
        std::fs::create_dir_all(&big_convo).unwrap();
        let big_path = big_convo.join("sid-big.jsonl");
        let mut big = String::new();
        big.push_str(r#"{"type":"user","message":{"content":"ORIG_LARGE_GOAL"}}"#);
        big.push('\n');
        let pad_line = format!(
            "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"OLD_HEAD_TEXT {}\"}}]}}}}\n",
            "d".repeat(2048)
        );
        while big.len() < MAX_CONVO_FALLBACK_BYTES + 256 * 1024 {
            big.push_str(&pad_line);
        }
        big.push_str(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tfinal","name":"Edit","input":{"file_path":"src/final.rs"}}]}}"#,
        );
        big.push('\n');
        big.push_str(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"TAIL_CONVO_DELIVERABLE"}]}}"#,
        );
        big.push('\n');
        std::fs::write(&big_path, big).unwrap();
        let big_src = Assignment {
            agent_session_id: "sid-big".into(),
            ..Default::default()
        };
        let h_big = read_convo_fallback_handoff(&big_convo, &big_src).unwrap();
        assert_eq!(h_big.goal, "ORIG_LARGE_GOAL");
        assert_eq!(h_big.deliverable, "TAIL_CONVO_DELIVERABLE");
        assert!(!h_big.render().contains("OLD_HEAD_TEXT"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn overflowing_goal_with_many_h2_headings_preserves_short_followup() {
        for heading_count in [10usize, 40] {
            for deliv_len in [0usize, 500] {
                let mut goal = String::new();
                for i in 0..heading_count {
                    goal.push_str(&format!("## Heading {i}\nsection body\n"));
                }
                while goal.len() < 21 * 1024 {
                    goal.push_str("padding line for large goal text\n");
                }
                let mut events = vec![
                    CanonicalEnvelope::acp(
                        1,
                        None,
                        CanonicalEvent::User {
                            text: goal.clone(),
                            attachments: Vec::new(),
                        },
                    ),
                    CanonicalEnvelope::acp(
                        2,
                        None,
                        CanonicalEvent::User {
                            text: "Do NOT push to main".into(),
                            attachments: Vec::new(),
                        },
                    ),
                ];
                if deliv_len > 0 {
                    events.push(CanonicalEnvelope::acp(
                        3,
                        None,
                        CanonicalEvent::TextDelta {
                            text: "d".repeat(deliv_len),
                            message_id: None,
                        },
                    ));
                }
                let h = build_move_handoff(&events, &goal, "Heading overflow", None, None);
                assert!(h.truncated);
                assert!(h.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);
                assert_eq!(
                    h.constraints,
                    vec!["User follow-up: Do NOT push to main".to_string()],
                    "heading_count={heading_count}, deliv_len={deliv_len}, constraints={:?}",
                    h.constraints
                );
            }
        }
    }

    #[test]
    fn second_fallback_move_keeps_prior_deliverable_ahead_of_short_reply_and_drops_on_overflow() {
        // Case A: combined prior + short reply fits inside 16 KiB -> keep both in order.
        let h1_a = build_move_handoff(
            &[CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::TextDelta {
                    text: "NODE1_RESULT".into(),
                    message_id: None,
                },
            )],
            "ORIG_GOAL",
            "Carry reply",
            None,
            None,
        );
        let seeded_a = seed_prompt_from_handoff(&h1_a.render());
        let h2_a = build_move_handoff(
            &[CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: "Understood.".into(),
                    message_id: None,
                },
            )],
            &seeded_a,
            "Carry reply",
            None,
            None,
        );
        assert!(!h2_a.truncated);
        let p1 = h2_a
            .deliverable
            .find("NODE1_RESULT")
            .expect("prior deliverable kept");
        let p2 = h2_a
            .deliverable
            .find("Understood.")
            .expect("new reply kept");
        assert!(p1 < p2, "expected prior before new: {:?}", h2_a.deliverable);

        // Case B: combined ~22 KiB exceeds 16 KiB -> drop prior deliverable first, keep full new.
        let node1_big = format!("NODE1_BIG_RESULT {}", "a".repeat(12 * 1024));
        let node2_big = format!("NODE2_BIG_RESULT {}", "b".repeat(10 * 1024));
        let h1_b = build_move_handoff(
            &[CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::TextDelta {
                    text: node1_big,
                    message_id: None,
                },
            )],
            "ORIG_GOAL",
            "Overflow carry",
            None,
            None,
        );
        let seeded_b = seed_prompt_from_handoff(&h1_b.render());
        let h2_b = build_move_handoff(
            &[CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::TextDelta {
                    text: node2_big.clone(),
                    message_id: None,
                },
            )],
            &seeded_b,
            "Overflow carry",
            None,
            None,
        );
        assert!(h2_b.truncated);
        assert!(h2_b.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);
        assert_eq!(h2_b.deliverable, node2_big);
        assert!(!h2_b.deliverable.contains("NODE1_BIG_RESULT"));
    }

    #[test]
    fn dense_h2_headings_in_goal_keep_maximal_prefix_on_overflow() {
        let goal = "## H\n".repeat(2200);
        let events = vec![
            CanonicalEnvelope::acp(
                1,
                None,
                CanonicalEvent::User {
                    text: goal.clone(),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                2,
                None,
                CanonicalEvent::User {
                    text: "f".repeat(4000),
                    attachments: Vec::new(),
                },
            ),
            CanonicalEnvelope::acp(
                3,
                None,
                CanonicalEvent::TextDelta {
                    text: "d".repeat(12000),
                    message_id: None,
                },
            ),
        ];
        let h = build_move_handoff(&events, &goal, "Dense headings", None, None);
        assert!(h.truncated);
        assert!(h.render().len() <= DEFAULT_HANDOFF_MAX_BYTES);
        assert!(
            h.goal.len() >= 1500,
            "expected maximal goal prefix near 2 KiB budget, got {} bytes",
            h.goal.len()
        );
        assert!(!h.constraints.is_empty());
        assert!(!h.deliverable.is_empty());
    }
}
