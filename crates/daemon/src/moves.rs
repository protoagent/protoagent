//! Moving a session to another node (docs/components/fleet.md, "Перенос сессии"). The source
//! packs it under `<home>/moves/<token>`, the client copies the files into the target's
//! package folder (`MoveRead` / `MoveWrite`), and the target unpacks and starts it. Daemons
//! never talk to each other.

use crate::assignments::{git, worktree_base, worktree_cwd};
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::detect::{claude_dir, claude_transcript};
use protoagent_core::profiles::{DetectKind, Profile};
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::{now_rfc3339, MoveFile, MovePackage, MovePlan, MOVE_CHUNK};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The branch as a git bundle; absent when the branch has nothing beyond `origin`.
const BUNDLE: &str = "repo.bundle";
/// The transcripts, by their path in Claude's folder of the session's cwd.
const CONVO: &str = "convo";
/// A package nobody finished with is removed after this long.
const STALE: Duration = Duration::from_secs(24 * 3600);
/// Upper bound on one uploaded file in a move package (256 MiB).
const MAX_MOVE_FILE: u64 = 256 << 20;
/// Upper bound on total bytes across one move package (512 MiB).
const MAX_MOVE_TOTAL: u64 = 512 << 20;

impl Manager {
    pub fn move_plan(&self, workdir: &str, key: &str) -> anyhow::Result<MovePlan> {
        let (_, a, t) = self.movable(workdir, key)?;
        plan_of(&a, &t)
    }

    pub fn move_export(&self, workdir: &str, key: &str, to: &str) -> anyhow::Result<MovePackage> {
        let (_, a, t) = self.movable(workdir, key)?;
        if self
            .reg
            .get(&a.id)
            .is_ok_and(|s| s.status() == Status::Running)
        {
            self.stop(&a.id)?;
        }
        let plan = plan_of(&a, &t)?;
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
        }
        let parent = t.parent().unwrap_or(Path::new("/"));
        for f in transcript_files(&t) {
            let rel = f.strip_prefix(parent)?;
            let to = dir.join(CONVO).join(rel);
            std::fs::create_dir_all(to.parent().unwrap_or(&dir))?;
            std::fs::copy(&f, &to)?;
        }
        let files = walk(&dir)
            .into_iter()
            .map(|f| -> anyhow::Result<MoveFile> {
                let name = f.strip_prefix(&dir)?.to_string_lossy().to_string();
                Ok(MoveFile {
                    name,
                    size: std::fs::metadata(&f)?.len(),
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(MovePackage {
            token,
            assignment: serde_json::to_value(&a)?,
            plan,
            head,
            files,
        })
    }

    pub fn move_read(&self, token: &str, name: &str, off: u64) -> anyhow::Result<Vec<u8>> {
        let mut f = std::fs::File::open(self.package_file(token, name)?)?;
        f.seek(SeekFrom::Start(off))?;
        let mut buf = Vec::new();
        f.take(MOVE_CHUNK as u64).read_to_end(&mut buf)?;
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
        let store = Store::open_in(&self.reg.home, workdir)?;
        let src: Assignment = serde_json::from_value(pkg.assignment.clone())?;
        let profile = self.resolve_profile(&store.workdir.to_string_lossy(), &src.agent)?;
        claude_only(&profile, &src.agent)?;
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
        let convo = claude_dir(&profile.detect.dir, &cwd);
        let sid = &src.agent_session_id;
        anyhow::ensure!(
            valid_session_id(sid),
            "bad agent session id \"{sid}\" in move package"
        );
        anyhow::ensure!(
            !convo.join(format!("{sid}.jsonl")).exists(),
            "conversation {sid} already exists on this node"
        );
        if let Some((p, _)) = &path {
            import_branch(&store.workdir, &dir, &pkg, p)
                .map_err(|e| anyhow::anyhow!("branch {branch}: {e:#}"))?;
        }
        let from = dir.join(CONVO);
        for f in walk(&from) {
            let to = convo.join(f.strip_prefix(&from)?);
            std::fs::create_dir_all(to.parent().unwrap_or(&convo))?;
            std::fs::copy(&f, &to)?;
        }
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
        self.assignment_open(workdir, &a.id)
    }

    /// The assignment, its store and its transcript, once the checks every move needs pass.
    fn movable(&self, workdir: &str, key: &str) -> anyhow::Result<(Store, Assignment, PathBuf)> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        anyhow::ensure!(
            a.run.is_empty(),
            "a pipeline step cannot move: its run owns it"
        );
        let profile = self.resolve_profile(&a.workdir, &a.agent)?;
        claude_only(&profile, &a.agent)?;
        anyhow::ensure!(
            !a.agent_session_id.is_empty(),
            "the session has no conversation to move yet"
        );
        let t = claude_transcript(&profile.detect.dir, a.cwd(), &a.agent_session_id);
        anyhow::ensure!(t.exists(), "transcript {} not found", t.display());
        Ok((store, a, t))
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

/// Only Claude keeps its conversation in files a move can carry.
fn claude_only(profile: &Profile, agent: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        profile.detect.kind == DetectKind::FileGlob,
        "only Claude sessions can move yet (agent \"{agent}\")"
    );
    Ok(())
}

fn plan_of(a: &Assignment, transcript: &Path) -> anyhow::Result<MovePlan> {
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
        bytes: (transcript_files(transcript).iter())
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum(),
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
fn import_branch(workdir: &Path, dir: &Path, pkg: &MovePackage, path: &Path) -> anyhow::Result<()> {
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
    git(
        workdir,
        &["worktree", "add", "-q", &path.to_string_lossy(), b],
    )?;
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
}
