//! Moving a session to another node (docs/components/fleet.md, "Moving a session"). The source
//! packs it under `<home>/moves/<token>`, the client copies the files into the target's
//! package folder (`MoveRead` / `MoveWrite`), and the target unpacks and starts it. Daemons
//! never talk to each other.

use crate::assignments::{git, worktree_base, worktree_cwd};
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::agent::AgentKind;
use protoagent_core::detect::{
    agy_data_dir_from_db, agy_export_summary, agy_import_summary, agy_snapshot_db, claude_dir,
    claude_transcript,
};
use protoagent_core::profiles::{DetectKind, Profile};
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::{now_rfc3339, MoveFile, MovePackage, MovePlan};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The branch as a git bundle; absent when the branch has nothing beyond `origin`.
const BUNDLE: &str = "repo.bundle";
/// The conversation payload inside a move package.
const CONVO: &str = "convo";
/// Metadata row exported from `agy`'s `conversation_summaries.db`.
const AGY_SUMMARY_FILE: &str = "summary.json";
/// A package nobody finished with is removed after this long.
const STALE: Duration = Duration::from_secs(24 * 3600);
/// Upper bound on one uploaded file in a move package (256 MiB).
const MAX_MOVE_FILE: u64 = 256 << 20;
/// Upper bound on total bytes across one move package (512 MiB).
const MAX_MOVE_TOTAL: u64 = 512 << 20;

/// Conversation files on disk for a movable session.
enum ConvoSource {
    Claude(PathBuf),
    Agy {
        data_dir: PathBuf,
        db: PathBuf,
        brain: PathBuf,
    },
}

/// How long each step of a move took, for one daemon log line: `stop 0.10s, bundle 0.31s`.
struct Laps {
    at: Instant,
    done: Vec<String>,
}

impl Laps {
    fn new() -> Self {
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
        let (_, a, src) = self.movable(workdir, key)?;
        plan_of(&a, &src)
    }

    pub fn move_export(&self, workdir: &str, key: &str, to: &str) -> anyhow::Result<MovePackage> {
        let mut laps = Laps::new();
        let (_, a, src) = self.movable(workdir, key)?;
        if self
            .reg
            .get(&a.id)
            .is_ok_and(|s| s.status() == Status::Running)
        {
            self.stop(&a.id)?;
        }
        laps.lap("stop");
        let plan = plan_of(&a, &src)?;
        let token = new_id();
        let dir = self.moves_dir().join(&token);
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
            let bundle = dir.join(BUNDLE).to_string_lossy().to_string();
            let mut args = vec!["bundle", "create", "-q", &bundle, &plan.branch];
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
        export_convo(&src, &a.agent_session_id, &dir.join(CONVO))?;
        laps.lap("conversation");
        let files = walk(&dir)
            .into_iter()
            .map(|f| -> anyhow::Result<MoveFile> {
                let name = f.strip_prefix(&dir)?.to_string_lossy().to_string();
                Ok(MoveFile {
                    name,
                    size: std::fs::metadata(&f)?.len(),
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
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
        let end = off
            .checked_add(data.len() as u64)
            .filter(|&n| n <= MAX_MOVE_FILE)
            .ok_or_else(|| anyhow::anyhow!("move file \"{name}\" exceeds size limit"))?;
        let dir = self.package_dir(token)?;
        let path = self.package_file(token, name)?;
        let cur_len = std::fs::metadata(&path).map_or(0, |m| m.len());
        let growth = end.saturating_sub(cur_len);
        if growth > 0 {
            let total: u64 = walk(&dir)
                .into_iter()
                .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                .sum();
            anyhow::ensure!(
                total.saturating_add(growth) <= MAX_MOVE_TOTAL,
                "move package exceeds size limit"
            );
        }
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        f.seek(SeekFrom::Start(off))?;
        f.write_all(data)?;
        Ok(())
    }

    pub fn move_import(&self, workdir: &str, pkg: MovePackage) -> anyhow::Result<Assignment> {
        let mut laps = Laps::new();
        let store = Store::open_in(&self.reg.home, workdir)?;
        let src: Assignment = serde_json::from_value(pkg.assignment.clone())?;
        let profile = self.resolve_profile(&store.workdir.to_string_lossy(), &src.agent)?;
        movable_only(&profile, &src.agent)?;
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
        ensure_target_absent(&profile, &cwd, sid)?;
        if let Some((p, _)) = &path {
            import_branch(&store.workdir, &dir, &pkg, p, &mut laps)
                .map_err(|e| anyhow::anyhow!("branch {branch}: {e:#}"))?;
        }
        import_convo(&profile, &cwd, sid, &dir.join(CONVO))?;
        laps.lap("conversation");
        let creating = self.assign_lock.lock().unwrap();
        let taken =
            |n: &str| store.name_taken(n) || creating.contains(&(store.workdir.clone(), n.into()));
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
        let _ = std::fs::remove_dir_all(&dir);
        let r = self.assignment_open(workdir, &a.id);
        laps.lap("start");
        dinfo!("daemon", "move import into {workdir}: {laps}");
        r
    }

    /// The assignment, its store and its conversation files, once the checks every move needs pass.
    fn movable(
        &self,
        workdir: &str,
        key: &str,
    ) -> anyhow::Result<(Store, Assignment, ConvoSource)> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        anyhow::ensure!(
            a.run.is_empty(),
            "a pipeline step cannot move: its run owns it"
        );
        let profile = self.resolve_profile(&a.workdir, &a.agent)?;
        movable_only(&profile, &a.agent)?;
        anyhow::ensure!(
            !a.agent_session_id.is_empty(),
            "the session has no conversation to move yet"
        );
        let src = match profile.detect.kind {
            DetectKind::FileGlob => {
                let t = claude_transcript(&profile.detect.dir, a.cwd(), &a.agent_session_id);
                anyhow::ensure!(t.exists(), "transcript {} not found", t.display());
                ConvoSource::Claude(t)
            }
            DetectKind::Agy => {
                let data_dir = agy_data_dir_from_db(&profile.detect.db);
                let db = data_dir
                    .join("conversations")
                    .join(format!("{}.db", a.agent_session_id));
                let brain = data_dir.join("brain").join(&a.agent_session_id);
                anyhow::ensure!(
                    db.exists() || brain.exists(),
                    "conversation {} not found under {}",
                    a.agent_session_id,
                    data_dir.display()
                );
                ConvoSource::Agy {
                    data_dir,
                    db,
                    brain,
                }
            }
            _ => anyhow::bail!("agent \"{}\" sessions cannot move yet", a.agent),
        };
        Ok((store, a, src))
    }

    /// `<home>/moves`, with packages older than [`STALE`] removed.
    fn moves_dir(&self) -> PathBuf {
        let dir = self.reg.home.join("moves");
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let old = (e.metadata().and_then(|m| m.modified()).ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE);
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        dir
    }

    /// The folder of package `token`; the token comes from a client, so it may not leave `moves`.
    fn package_dir(&self, token: &str) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(
            !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric()),
            "bad move token \"{token}\""
        );
        Ok(self.moves_dir().join(token))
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

/// Checks that the agent family supports cross-node session moves (`AgentCaps::movable`).
fn movable_only(profile: &Profile, agent: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        AgentKind::for_profile(profile).caps().movable
            && matches!(profile.detect.kind, DetectKind::FileGlob | DetectKind::Agy),
        "agent \"{agent}\" sessions cannot move yet"
    );
    Ok(())
}

fn ensure_target_absent(profile: &Profile, cwd: &str, sid: &str) -> anyhow::Result<()> {
    match profile.detect.kind {
        DetectKind::FileGlob => {
            let convo = claude_dir(&profile.detect.dir, cwd);
            anyhow::ensure!(
                !convo.join(format!("{sid}.jsonl")).exists(),
                "conversation {sid} already exists on this node"
            );
        }
        DetectKind::Agy => {
            let data_dir = agy_data_dir_from_db(&profile.detect.db);
            let db = data_dir.join("conversations").join(format!("{sid}.db"));
            anyhow::ensure!(
                !db.exists(),
                "conversation {sid} already exists on this node"
            );
        }
        _ => {}
    }
    Ok(())
}

fn export_convo(src: &ConvoSource, sid: &str, out_dir: &Path) -> anyhow::Result<()> {
    match src {
        ConvoSource::Claude(t) => {
            let parent = t.parent().unwrap_or(Path::new("/"));
            for f in transcript_files(t) {
                let rel = f.strip_prefix(parent)?;
                let to = out_dir.join(rel);
                std::fs::create_dir_all(to.parent().unwrap_or(out_dir))?;
                std::fs::copy(&f, &to)?;
            }
        }
        ConvoSource::Agy {
            data_dir,
            db,
            brain,
        } => {
            if db.exists() {
                let dst = out_dir.join("conversations").join(format!("{sid}.db"));
                agy_snapshot_db(db, &dst)?;
            }
            for f in walk(brain) {
                let rel = f.strip_prefix(brain)?;
                let to = out_dir.join("brain").join(sid).join(rel);
                std::fs::create_dir_all(to.parent().unwrap_or(out_dir))?;
                std::fs::copy(&f, &to)?;
            }
            if let Some(summary) =
                agy_export_summary(&data_dir.join("conversation_summaries.db"), sid)
            {
                std::fs::create_dir_all(out_dir)?;
                std::fs::write(
                    out_dir.join(AGY_SUMMARY_FILE),
                    serde_json::to_vec_pretty(&summary)?,
                )?;
            }
        }
    }
    Ok(())
}

fn import_convo(profile: &Profile, cwd: &str, sid: &str, from: &Path) -> anyhow::Result<()> {
    match profile.detect.kind {
        DetectKind::FileGlob => {
            let convo = claude_dir(&profile.detect.dir, cwd);
            for f in walk(from) {
                let to = convo.join(f.strip_prefix(from)?);
                std::fs::create_dir_all(to.parent().unwrap_or(&convo))?;
                std::fs::copy(&f, &to)?;
            }
        }
        DetectKind::Agy => {
            let data_dir = agy_data_dir_from_db(&profile.detect.db);
            let src_db = from.join("conversations").join(format!("{sid}.db"));
            if src_db.exists() {
                let dst_db = data_dir.join("conversations").join(format!("{sid}.db"));
                std::fs::create_dir_all(dst_db.parent().unwrap_or(&data_dir))?;
                std::fs::copy(&src_db, &dst_db)?;
            }
            let src_brain = from.join("brain").join(sid);
            for f in walk(&src_brain) {
                let rel = f.strip_prefix(&src_brain)?;
                let to = data_dir.join("brain").join(sid).join(rel);
                std::fs::create_dir_all(to.parent().unwrap_or(&data_dir))?;
                std::fs::copy(&f, &to)?;
            }
            let summary_path = from.join(AGY_SUMMARY_FILE);
            if let Ok(bytes) = std::fs::read(&summary_path) {
                if let Ok(summary) = serde_json::from_slice(&bytes) {
                    agy_import_summary(
                        &data_dir.join("conversation_summaries.db"),
                        sid,
                        cwd,
                        &summary,
                    );
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn convo_bytes(src: &ConvoSource) -> u64 {
    match src {
        ConvoSource::Claude(t) => transcript_files(t)
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum(),
        ConvoSource::Agy { db, brain, .. } => {
            let mut total = std::fs::metadata(db).map_or(0, |m| m.len());
            let wal = PathBuf::from(format!("{}-wal", db.display()));
            total += std::fs::metadata(&wal).map_or(0, |m| m.len());
            total += walk(brain)
                .iter()
                .filter_map(|f| std::fs::metadata(f).ok())
                .map(|m| m.len())
                .sum::<u64>();
            total
        }
    }
}

fn plan_of(a: &Assignment, src: &ConvoSource) -> anyhow::Result<MovePlan> {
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
        bytes: convo_bytes(src),
    })
}

/// `<sid>.jsonl` and everything in its `<sid>/` folder (subagents and their meta).
fn transcript_files(t: &Path) -> Vec<PathBuf> {
    let mut out = vec![t.to_path_buf()];
    out.extend(walk(&t.with_extension("")));
    out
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
/// new worktree at `path`. Fetches `origin` only when the bundle's prerequisites (or the head,
/// without a bundle) are missing; git refuses a branch that exists here with other commits.
fn import_branch(
    workdir: &Path,
    dir: &Path,
    pkg: &MovePackage,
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
        git(workdir, &["fetch", "-q", &bundle_s, &format!("{b}:{b}")])?;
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

        let src = ConvoSource::Agy {
            data_dir: src_data.clone(),
            db: src_db.clone(),
            brain: src_brain.clone(),
        };
        assert!(convo_bytes(&src) > 0);
        export_convo(&src, sid, &pkg_convo).unwrap();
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
        ensure_target_absent(&dst_profile, "/target/my repo", sid).unwrap();
        import_convo(&dst_profile, "/target/my repo", sid, &pkg_convo).unwrap();

        assert_eq!(
            std::fs::read(dst_data.join("conversations").join(format!("{sid}.db"))).unwrap(),
            b"dummy-db-bytes"
        );
        assert_eq!(
            std::fs::read(dst_data.join("brain").join(sid).join("plan.md")).unwrap(),
            b"# Plan\n"
        );
        assert!(
            ensure_target_absent(&dst_profile, "/target/my repo", sid).is_err(),
            "duplicate import must be refused"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
