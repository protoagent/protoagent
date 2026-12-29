//! Moving a session to another node (docs/components/fleet.md, "Moving a session"). The source
//! packs it under `<home>/moves/<token>`, the client copies the files into the target's
//! package folder (`MoveRead` / `MoveWrite`), and the target unpacks and starts it. Daemons
//! never talk to each other.

use crate::assignments::{git, worktree_base, worktree_cwd};
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::backend::{backend, MoveBundle};
use protoagent_core::profiles::Profile;
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::{now_rfc3339, MoveFile, MovePackage, MovePlan};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The branch as a git bundle; absent when the branch has nothing beyond `origin`.
pub(crate) const BUNDLE: &str = "repo.bundle";
/// The conversation payload inside a move package.
const CONVO: &str = "convo";
/// A package nobody finished with is removed after this long.
const STALE: Duration = Duration::from_secs(24 * 3600);
/// Upper bound on one uploaded file in a move package (256 MiB).
const MAX_MOVE_FILE: u64 = 256 << 20;
/// Upper bound on total bytes across one move package (512 MiB).
const MAX_MOVE_TOTAL: u64 = 512 << 20;
/// Number of tracked move package size entries before pruning nonexistent dirs.
const MAX_MOVE_SIZE_CACHE: usize = 64;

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
        let (_, a, profile, bundle) = self.movable(workdir, key)?;
        plan_of(&a, &profile, bundle)
    }

    pub fn move_export(&self, workdir: &str, key: &str, to: &str) -> anyhow::Result<MovePackage> {
        let mut laps = Laps::new();
        let (_, a, profile, bundle) = self.movable(workdir, key)?;
        if self
            .reg
            .get(&a.id)
            .is_ok_and(|s| s.status() == Status::Running)
        {
            self.stop(&a.id)?;
        }
        laps.lap("stop");
        let plan = plan_of(&a, &profile, bundle)?;
        let token = new_id();
        self.prune_stale_moves();
        let dir = self.moves_root().join(&token);
        std::fs::create_dir_all(&dir)?;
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
        bundle.export(&profile, a.cwd(), &a.agent_session_id, &dir.join(CONVO))?;
        laps.lap("conversation");
        let files = package_files(&dir)?;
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
        let bundle = move_bundle_for(&profile, &src.agent)?;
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
            status: AssignmentStatus::Created,
            last_opened_at: now_rfc3339(),
            run: String::new(),
            closed: false,
            moved_to: String::new(),
            ..src
        };
        store.save(&a)?;
        drop(creating);
        self.drop_package(&pkg.token);
        let r = self.assignment_open(workdir, &a.id);
        laps.lap("start");
        dinfo!("daemon", "move import into {workdir}: {laps}");
        r
    }

    /// The assignment, its store, profile and move bundle, once the checks every move needs pass.
    fn movable(
        &self,
        workdir: &str,
        key: &str,
    ) -> anyhow::Result<(Store, Assignment, Profile, &'static dyn MoveBundle)> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        anyhow::ensure!(
            a.run.is_empty(),
            "a pipeline step cannot move: its run owns it"
        );
        let profile = self.resolve_profile(&a.workdir, &a.agent)?;
        let bundle = move_bundle_for(&profile, &a.agent)?;
        anyhow::ensure!(
            !a.agent_session_id.is_empty(),
            "the session has no conversation to move yet"
        );
        bundle.verify_source(&profile, a.cwd(), &a.agent_session_id)?;
        Ok((store, a, profile, bundle))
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

/// Returns the [`MoveBundle`] backend for `profile`, rejecting unsupported agents/layouts.
fn move_bundle_for(profile: &Profile, agent: &str) -> anyhow::Result<&'static dyn MoveBundle> {
    let kind = protoagent_core::agent::for_profile(profile);
    let b = backend(kind);
    let bundle = b
        .store()
        .and_then(|s| s.move_bundle())
        .filter(|_| b.caps().movable)
        .filter(|mb| mb.supports_profile(profile))
        .ok_or_else(|| anyhow::anyhow!("agent \"{agent}\" sessions cannot move yet"))?;
    Ok(bundle)
}

fn plan_of(a: &Assignment, profile: &Profile, bundle: &dyn MoveBundle) -> anyhow::Result<MovePlan> {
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
        bytes: bundle.byte_size(profile, a.cwd(), &a.agent_session_id),
    })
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
        let bundle = move_bundle_for(&src_profile, "agy").unwrap();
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
}
