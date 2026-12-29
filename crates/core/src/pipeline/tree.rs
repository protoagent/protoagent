//! Worktree content fingerprint (`V2` in `docs/components/verification.md`): computes the git
//! tree hash of all tracked and non-ignored untracked files using a temporary index outside the
//! worktree, leaving the worktree's real `.git/index` untouched.

use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_IDX: AtomicU64 = AtomicU64::new(1);

/// Files that hold keys of this machine, at any depth: [`snapshot`] never adds or updates them.
const SECRETS: [&str; 3] = [".env", ".env.local", ".env.proto"];

/// A git index outside the worktree, removed on drop.
struct TempIndex<'a> {
    worktree: &'a Path,
    dir: PathBuf,
    path: PathBuf,
}

impl Drop for TempIndex<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl<'a> TempIndex<'a> {
    fn new(worktree: &'a Path) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};
        let seq = NEXT_IDX.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pa-tree-{}-{nanos}-{seq}", std::process::id()));
        std::fs::create_dir(&dir).with_context(|| format!("create temp dir {}", dir.display()))?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        Ok(Self {
            worktree,
            path: dir.join("index"),
            dir,
        })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let out = self.git_raw(args)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    fn git_raw(&self, args: &[&str]) -> Result<Vec<u8>> {
        let what = args.join(" ");
        let out = protoagent_sys::output(
            Command::new("git")
                .arg("-C")
                .arg(self.worktree)
                .args(args)
                .env("GIT_INDEX_FILE", &self.path),
        )
        .with_context(|| format!("git {what} in {}", self.worktree.display()))?;
        ensure!(
            out.status.success(),
            "git {what} failed in {}: {}",
            self.worktree.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(out.stdout)
    }

    /// The files that differ between trees `a` and `b`.
    fn differing(&self, a: &str, b: &str) -> Result<BTreeSet<PathBuf>> {
        let args = ["diff-tree", "-r", "-z", "--no-renames", "--name-only", a, b];
        let out = self.git_raw(&args)?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(OsStr::from_bytes(p)))
            .collect())
    }

    /// Runs git command `args` on exactly the files `paths`.
    fn git_on<'p>(&self, args: &[&str], paths: impl Iterator<Item = &'p PathBuf>) -> Result<()> {
        let mut list = Vec::new();
        for p in paths {
            list.extend_from_slice(p.as_os_str().as_bytes());
            list.push(0);
        }
        if list.is_empty() {
            return Ok(());
        }
        let file = self.dir.join("paths");
        std::fs::write(&file, list)?;
        let from = format!("--pathspec-from-file={}", file.display());
        let literal = ["--literal-pathspecs"];
        self.git(&[&literal[..], args, &[&from, "--pathspec-file-nul"]].concat())?;
        Ok(())
    }

    fn write_tree(&self) -> Result<String> {
        let hash = self.git(&["write-tree"])?;
        if hash.is_empty() {
            bail!(
                "git write-tree produced empty hash in {}",
                self.worktree.display()
            );
        }
        Ok(hash)
    }
}

/// Computes the git tree SHA-1 representing `worktree`'s tracked and non-ignored untracked files
/// without modifying the worktree's real git index. The step cache file is left out: it is written
/// after a step passes, and a project whose `.gitignore` predates it would see the tree change.
pub fn fingerprint(worktree: &Path) -> Result<String> {
    let index = TempIndex::new(worktree)?;
    // Populate the temporary index; git leaves the file absent when the tree has zero entries.
    index.git(&["add", "-A"])?;
    // not an exclude pathspec of `git add`: that fails when the path is git-ignored
    let cache = format!(":(glob){}*", super::cache::CACHE_FILE);
    index.git(&[
        "rm",
        "-q",
        "-f",
        "--cached",
        "--ignore-unmatch",
        "--",
        &cache,
    ])?;
    index.write_tree()
}

/// The tree to send to another node: `HEAD` plus the changed and the non-ignored untracked files
/// of the whole repository. `.env`, `.env.local`, `.env.proto`, the run directories and the step
/// cache keep their `HEAD` version, or stay out when `HEAD` does not have them.
pub fn snapshot(worktree: &Path) -> Result<String> {
    let index = TempIndex::new(worktree)?;
    // from HEAD, not from an empty index: a tracked file may be ignored
    index.git(&["read-tree", "HEAD"])?;
    index.git(&["add", "-A"])?;
    let mut args: Vec<String> = ["reset", "-q", "HEAD", "--"].map(str::to_owned).into();
    args.extend(SECRETS.map(|f| format!(":(top,glob)**/{f}")));
    args.push(":(top,glob)**/.protoagent/runs/**".into());
    args.push(format!(":(top,glob)**/{}*", super::cache::CACHE_FILE));
    index.git(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
    index.write_tree()
}

/// Tree `base` with the changes of `patch`; the files of the repository at `top` stay as they are.
pub fn patched(top: &Path, base: &str, patch: &Path) -> Result<String> {
    let index = TempIndex::new(top)?;
    index.git(&["read-tree", base])?;
    if std::fs::metadata(patch)?.len() > 0 {
        let patch = patch.to_string_lossy();
        index.git(&["apply", "--cached", "--whitespace=nowarn", &patch])?;
    }
    index.write_tree()
}

/// How far the worktree at `top` is on the way from tree `from` to tree `to`: `from`, with the
/// files that differ in `to` as they are on disk. A file that is as in neither is an error.
pub fn progress(top: &Path, from: &str, to: &str) -> Result<String> {
    let index = TempIndex::new(top)?;
    let changing = index.differing(from, to)?;
    index.git(&["read-tree", from])?;
    index.git_on(
        &["rm", "-q", "-r", "-f", "--cached", "--ignore-unmatch"],
        changing.iter(),
    )?;
    let on_disk = |p: &&PathBuf| {
        let md = top.join(p).symlink_metadata();
        md.is_ok_and(|m| !m.is_dir())
    };
    index.git_on(&["add", "-f"], changing.iter().filter(on_disk))?;
    let now = index.write_tree()?;
    let moved = index.differing(from, &now)?;
    if let Some(p) = index.differing(&now, to)?.intersection(&moved).next() {
        bail!("{} was changed here", p.display());
    }
    Ok(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = protoagent_sys::output(
            Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "-C",
                ])
                .arg(dir)
                .args(args),
        )
        .expect("git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("pa-tree-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        git(&d, &["init", "-q", "-b", "main"]);
        Dir(d)
    }

    #[test]
    fn snapshot_has_the_work_but_not_the_secrets() {
        let repo = init_repo("snapshot");
        let d = &repo.0;
        std::fs::create_dir_all(d.join("sub/.protoagent/runs/r1")).expect("mkdir");
        std::fs::write(d.join(".gitignore"), "*.log\n").expect("write");
        std::fs::write(d.join("kept.log"), "tracked though ignored\n").expect("write");
        std::fs::write(d.join("sub/.env"), "OLD=1\n").expect("write");
        std::fs::write(d.join("a"), "1\n").expect("write");
        git(d, &["add", "-f", "."]);
        git(d, &["commit", "-q", "-m", "init"]);
        std::fs::write(d.join("a"), "2\n").expect("write");
        std::fs::write(d.join("new"), "n\n").expect("write");
        std::fs::write(d.join("x.log"), "ignored\n").expect("write");
        std::fs::write(d.join("sub/.env"), "KEY=secret\n").expect("write");
        for f in [".env.proto", ".env.local", "sub/.env.proto"] {
            std::fs::write(d.join(f), "KEY=secret\n").expect("write");
        }
        std::fs::write(d.join("sub/.protoagent/runs/r1/run.json"), "{}").expect("write");
        let status = git(d, &["status", "--porcelain"]);

        // from a subfolder too: the whole repository goes
        for from in [d.clone(), d.join("sub")] {
            let tree = snapshot(&from).expect("snapshot");
            assert_eq!(
                git(d, &["ls-tree", "-r", "--name-only", &tree]),
                ".gitignore\na\nkept.log\nnew\nsub/.env"
            );
            assert_eq!(git(d, &["show", &format!("{tree}:a")]), "2");
            assert_eq!(git(d, &["show", &format!("{tree}:sub/.env")]), "OLD=1");
        }
        assert_eq!(git(d, &["status", "--porcelain"]), status, "real index");
    }

    #[test]
    fn progress_tells_done_files_from_open_and_foreign_ones() {
        let repo = init_repo("progress");
        let d = &repo.0;
        let write = |f: &str, text: &str| std::fs::write(d.join(f), text).expect("write");
        std::fs::create_dir_all(d.join("dir")).expect("mkdir");
        write("dir/x", "x\n");
        write("gone", "g\n");
        write("a[1]", "1\n");
        write("other", "o\n");
        write(".gitignore", "*.log\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", "from"]);
        let from = snapshot(d).expect("from");
        // a folder becomes a file, and an ignored file is new
        std::fs::remove_dir_all(d.join("dir")).expect("rm");
        std::fs::remove_file(d.join("gone")).expect("rm");
        write("dir", "file\n");
        write("a[1]", "2\n");
        write("new.log", "n\n");
        git(d, &["add", "-A"]);
        git(d, &["add", "-f", "new.log"]);
        let to = git(d, &["write-tree"]);
        assert_eq!(progress(d, &from, &to).expect("done"), to);

        git(d, &["reset", "-q", "--hard"]);
        assert_eq!(progress(d, &from, &to).expect("not begun"), from);

        // stopped half way; a file that is not part of the change does not matter
        write("a[1]", "2\n");
        write("other", "mine\n");
        let half = progress(d, &from, &to).expect("half");
        assert_eq!(git(d, &["diff", "--name-only", &from, &half]), "a[1]");

        write("new.log", "mine\n");
        let e = progress(d, &from, &to).expect_err("neither").to_string();
        assert_eq!(e, "new.log was changed here");
    }

    #[test]
    fn empty_tree_returns_standard_hash() {
        let repo = init_repo("empty");
        assert_eq!(fingerprint(&repo.0).expect("empty"), EMPTY_TREE);
    }

    #[test]
    fn equal_content_commits_match_and_edits_untracked_change_hash() {
        let repo = init_repo("changes");
        std::fs::write(repo.0.join(".gitignore"), "ignored.log\n").expect("gitignore");
        std::fs::write(repo.0.join("a.txt"), "hello\n").expect("write a");
        let h_dirty = fingerprint(&repo.0).expect("dirty");

        // Committing the exact same content preserves the fingerprint.
        git(&repo.0, &["add", "-A"]);
        git(&repo.0, &["commit", "-q", "-m", "c1"]);
        assert_eq!(fingerprint(&repo.0).expect("after c1"), h_dirty);

        // Another commit with identical content preserves the fingerprint.
        git(&repo.0, &["commit", "-q", "--allow-empty", "-m", "c2"]);
        assert_eq!(fingerprint(&repo.0).expect("after c2"), h_dirty);

        // Editing a tracked file changes the hash; reverting restores it.
        std::fs::write(repo.0.join("a.txt"), "world\n").expect("edit a");
        let h_edited = fingerprint(&repo.0).expect("edited");
        assert_ne!(h_edited, h_dirty);
        std::fs::write(repo.0.join("a.txt"), "hello\n").expect("revert a");
        assert_eq!(fingerprint(&repo.0).expect("reverted"), h_dirty);

        // Untracked non-ignored file changes the hash.
        std::fs::write(repo.0.join("extra.txt"), "x\n").expect("extra");
        let h_untracked = fingerprint(&repo.0).expect("untracked");
        assert_ne!(h_untracked, h_dirty);
        std::fs::remove_file(repo.0.join("extra.txt")).expect("rm extra");

        // Gitignored file leaves the hash unchanged.
        std::fs::write(repo.0.join("ignored.log"), "noise\n").expect("ignored");
        assert_eq!(fingerprint(&repo.0).expect("with ignored"), h_dirty);
    }

    #[test]
    fn the_step_cache_file_is_not_part_of_the_tree() {
        let repo = init_repo("step-cache");
        // a project in a subdirectory of the repository
        let proj = repo.0.join("app");
        std::fs::create_dir_all(proj.join(".protoagent")).expect("mkdir");
        std::fs::write(proj.join(".protoagent/project.json"), "{}").expect("project");
        std::fs::write(repo.0.join("top.txt"), "v1").expect("top");
        let h = fingerprint(&proj).expect("before");
        super::super::cache::StepCache::default()
            .save(&proj)
            .expect("save");
        assert_eq!(fingerprint(&proj).expect("with cache"), h);
        std::fs::write(repo.0.join("top.txt"), "v2").expect("edit top");
        assert_ne!(fingerprint(&proj).expect("whole repo"), h);
    }

    /// git refuses a pathspec that names an ignored path, even to exclude it.
    #[test]
    fn an_ignored_step_cache_or_protoagent_dir_still_gives_a_fingerprint() {
        for (tag, ignore) in [
            ("cache-ignored", "/.protoagent/step-cache.json\n"),
            ("dir-ignored", ".protoagent/\n"),
        ] {
            let repo = init_repo(tag);
            std::fs::create_dir_all(repo.0.join(".protoagent")).expect("mkdir");
            std::fs::write(repo.0.join(".protoagent/project.json"), "{}").expect("project");
            std::fs::write(repo.0.join(".gitignore"), ignore).expect("gitignore");
            std::fs::write(repo.0.join("a.txt"), "v1").expect("a");
            let h = fingerprint(&repo.0).expect("no cache file yet");
            let cache = super::super::cache::StepCache::default();
            cache.save(&repo.0).expect("save");
            assert_eq!(fingerprint(&repo.0).expect("with cache"), h, "{tag}");
            let file = repo.0.join(super::super::cache::CACHE_FILE);
            assert!(file.exists(), "{tag}: the file stays on disk");
            std::fs::write(repo.0.join("a.txt"), "v2").expect("edit a");
            assert_ne!(fingerprint(&repo.0).expect("edited"), h, "{tag}");
        }
    }

    #[test]
    fn leaves_worktree_git_index_untouched() {
        let repo = init_repo("index");
        std::fs::write(repo.0.join("a.txt"), "v1\n").expect("a");
        std::fs::write(repo.0.join("b.txt"), "v1\n").expect("b");
        git(&repo.0, &["add", "-A"]);
        git(&repo.0, &["commit", "-q", "-m", "init"]);

        // Stage a.txt, leave b.txt unstaged-modified, and c.txt untracked.
        std::fs::write(repo.0.join("a.txt"), "v2\n").expect("stage a");
        git(&repo.0, &["add", "a.txt"]);
        std::fs::write(repo.0.join("b.txt"), "v2\n").expect("dirty b");
        std::fs::write(repo.0.join("c.txt"), "new\n").expect("untracked c");

        let index_path = repo.0.join(".git/index");
        let before = std::fs::read(&index_path).expect("read index before");
        let staged_before = git(&repo.0, &["diff", "--cached", "--name-only"]);
        assert_eq!(staged_before, "a.txt");

        let _ = fingerprint(&repo.0).expect("fingerprint");

        let after = std::fs::read(&index_path).expect("read index after");
        let staged_after = git(&repo.0, &["diff", "--cached", "--name-only"]);
        assert_eq!(before, after, ".git/index bytes must remain identical");
        assert_eq!(staged_after, "a.txt");
    }
}
