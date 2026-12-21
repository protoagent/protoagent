//! Worktree content fingerprint (`V2` in `docs/components/verification.md`): computes the git
//! tree hash of all tracked and non-ignored untracked files using a temporary index outside the
//! worktree, leaving the worktree's real `.git/index` untouched.

use anyhow::{bail, ensure, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_IDX: AtomicU64 = AtomicU64::new(1);

struct TempIndex {
    dir: PathBuf,
    path: PathBuf,
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Computes the git tree SHA-1 representing `worktree`'s tracked and non-ignored untracked files
/// without modifying the worktree's real git index.
pub fn fingerprint(worktree: &Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};
    let seq = NEXT_IDX.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pa-tree-{}-{nanos}-{seq}", std::process::id()));
    std::fs::create_dir(&dir).with_context(|| format!("create temp dir {}", dir.display()))?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let tmp = TempIndex {
        path: dir.join("index"),
        dir,
    };

    // Populate the temporary index; git leaves the file absent when the tree has zero entries.
    let add = protoagent_sys::output(
        Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(["add", "-A"])
            .env("GIT_INDEX_FILE", &tmp.path),
    )
    .with_context(|| format!("git add -A in {}", worktree.display()))?;
    ensure!(
        add.status.success(),
        "git add -A failed in {}: {}",
        worktree.display(),
        String::from_utf8_lossy(&add.stderr).trim()
    );

    let wt = protoagent_sys::output(
        Command::new("git")
            .arg("-C")
            .arg(worktree)
            .arg("write-tree")
            .env("GIT_INDEX_FILE", &tmp.path),
    )
    .with_context(|| format!("git write-tree in {}", worktree.display()))?;
    ensure!(
        wt.status.success(),
        "git write-tree failed in {}: {}",
        worktree.display(),
        String::from_utf8_lossy(&wt.stderr).trim()
    );

    let hash = String::from_utf8_lossy(&wt.stdout).trim().to_string();
    if hash.is_empty() {
        bail!(
            "git write-tree produced empty hash in {}",
            worktree.display()
        );
    }
    Ok(hash)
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
