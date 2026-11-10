//! What to fetch: PR / issue URLs and branches as query targets, and the git checkouts they
//! come from.

use std::process::Command;

/// One alias of the batched query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Pr {
        owner: String,
        repo: String,
        number: u64,
    },
    Issue {
        owner: String,
        repo: String,
        number: u64,
    },
    /// PRs opened from `branch` (open or merged): a session's own PRs.
    Head {
        owner: String,
        repo: String,
        branch: String,
    },
}

impl Target {
    /// `https://github.com/<owner>/<repo>/(pull|issues)/<n>…` → a PR / issue target.
    pub fn from_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://github.com/")?;
        let mut it = rest.split(['/', '#', '?']);
        let (owner, repo, kind, n) = (it.next()?, it.next()?, it.next()?, it.next()?);
        let (owner, repo) = (owner.to_string(), repo.to_string());
        if owner.is_empty() || repo.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number = n.parse().ok()?;
        match kind {
            "pull" => Some(Self::Pr {
                owner,
                repo,
                number,
            }),
            "issues" => Some(Self::Issue {
                owner,
                repo,
                number,
            }),
            _ => None,
        }
    }

    /// Cache key: the canonical URL (for PR / issue artifacts, the artifact URL itself).
    pub fn key(&self) -> String {
        match self {
            Self::Pr {
                owner,
                repo,
                number,
            } => format!("https://github.com/{owner}/{repo}/pull/{number}"),
            Self::Issue {
                owner,
                repo,
                number,
            } => format!("https://github.com/{owner}/{repo}/issues/{number}"),
            Self::Head {
                owner,
                repo,
                branch,
            } => format!("https://github.com/{owner}/{repo}/tree/{branch}"),
        }
    }
}

/// `https://github.com/<owner>/<repo>/(pull|issues)/<n>…` → `repo#n`.
pub fn short_ref(url: &str) -> Option<String> {
    match Target::from_url(url)? {
        Target::Pr { repo, number, .. } | Target::Issue { repo, number, .. } => {
            Some(format!("{repo}#{number}"))
        }
        Target::Head { .. } => None,
    }
}

/// `origin` remote URL (ssh, https, `ssh://`) → (owner, repo) when it is on github.com.
pub fn parse_remote(url: &str) -> Option<(String, String)> {
    let (_, rest) = url.trim().split_once("github.com")?;
    let rest = rest.strip_prefix([':', '/'])?.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/')?;
    let ok = !owner.is_empty() && !repo.is_empty() && !repo.contains('/');
    ok.then(|| (owner.to_string(), repo.to_string()))
}

/// GitHub (owner, repo) of the git checkout at `dir`, from its `origin` remote.
/// shortcut: `origin` only; a fork whose PRs go to `upstream` is not found — read the
/// other remotes if that comes up.
/// Reads `remote "origin".url` from the git config itself (no process; the poller asks for
/// every folder), falling back to git when the config does not name it.
/// shortcut: `url.*.insteadOf` rewrites and `include` files are not applied by the direct
/// read — fall back to git for them if a remote set up that way shows up.
pub fn repo_of(dir: &std::path::Path) -> Option<(String, String)> {
    if let Some(url) = git_dir(dir).and_then(|g| origin_url(&g)) {
        return parse_remote(&url);
    }
    let out = protoagent_sys::output(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["remote", "get-url", "origin"]),
    )
    .ok()?;
    out.status.success().then_some(())?;
    parse_remote(&String::from_utf8_lossy(&out.stdout))
}

/// The `.git` (a folder, or a file in a worktree) of the checkout holding `dir`: here or in
/// a parent, as git finds it.
pub fn git_dot(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    dir.ancestors().map(|d| d.join(".git")).find(|g| g.exists())
}

/// Current branch of the checkout at `dir`; None when detached or not a git checkout.
/// Reads `HEAD` itself (a snapshot asks for every session's folder): `.git` here or in a
/// parent, as git finds it; a `.git` file (worktree, submodule) points at the real dir.
pub fn branch_of(dir: &std::path::Path) -> Option<String> {
    if !dir.is_dir() {
        return None;
    }
    let git_dir = git_dir(dir)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let r = head.strip_prefix("ref:")?.trim();
    match r.strip_prefix("refs/heads/").unwrap_or(r) {
        // a reftable repo keeps this stub in HEAD; git itself knows the branch
        ".invalid" => git_branch(dir),
        b => Some(b.to_string()),
    }
}

/// The git dir of the checkout holding `dir`: a `.git` file (worktree, submodule) points at
/// the real dir.
fn git_dir(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let dot = git_dot(dir)?;
    if dot.is_file() {
        let text = std::fs::read_to_string(&dot).ok()?;
        let target = text.strip_prefix("gitdir:")?.trim();
        // a relative gitdir is relative to the folder holding the `.git` file
        Some(dot.parent()?.join(target))
    } else {
        Some(dot)
    }
}

/// `remote "origin".url` from the config of `git_dir`; a worktree's config lives in the
/// common dir its `commondir` file names.
fn origin_url(git_dir: &std::path::Path) -> Option<String> {
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(c) => git_dir.join(c.trim()),
        Err(_) => git_dir.to_path_buf(),
    };
    let config = std::fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "url" {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// `git symbolic-ref --short HEAD` at `dir`: for the HEAD formats `branch_of` does not read.
fn git_branch(dir: &std::path::Path) -> Option<String> {
    let out = protoagent_sys::output(Command::new("git").arg("-C").arg(dir).args([
        "symbolic-ref",
        "--short",
        "-q",
        "HEAD",
    ]))
    .ok()?;
    out.status.success().then_some(())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reftable repo's HEAD stub is not reported as a branch named ".invalid" (#318).
    #[test]
    fn reftable_head_stub_is_not_a_branch() {
        let dir = std::env::temp_dir().join(format!("pa-reftable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).expect("mkdir");
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/.invalid\n").expect("write");
        assert_ne!(branch_of(&dir).as_deref(), Some(".invalid"));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The origin URL is read from the config, also through a worktree's `commondir`.
    #[test]
    fn origin_from_config() {
        let dir = std::env::temp_dir().join(format!("pa-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let git = dir.join("main/.git");
        std::fs::create_dir_all(git.join("worktrees/wt")).expect("mkdir");
        let config = "[core]\n\turl = no\n[remote \"origin\"]\n\turl = git@github.com:o/r.git\n";
        std::fs::write(git.join("config"), config).expect("write");
        std::fs::write(git.join("worktrees/wt/commondir"), "../..\n").expect("write");
        std::fs::create_dir_all(dir.join("wt")).expect("mkdir");
        let gitdir = format!("gitdir: {}\n", git.join("worktrees/wt").display());
        std::fs::write(dir.join("wt/.git"), gitdir).expect("write");
        let want = Some(("o".to_string(), "r".to_string()));
        assert_eq!(repo_of(&dir.join("main")), want);
        assert_eq!(repo_of(&dir.join("wt")), want);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn urls_targets_and_short_refs() {
        assert_eq!(
            Target::from_url("https://github.com/mikeshukshin/protoagent/pull/45"),
            Some(Target::Pr {
                owner: "mikeshukshin".into(),
                repo: "protoagent".into(),
                number: 45
            })
        );
        let issue = Target::from_url("https://github.com/o/r/issues/7#issuecomment-1").expect("ok");
        assert_eq!(issue.key(), "https://github.com/o/r/issues/7");
        assert_eq!(Target::from_url("https://github.com/o/r/pull/x"), None);
        assert_eq!(Target::from_url("https://github.com/o/r/tree/main"), None);
        assert_eq!(
            short_ref("https://github.com/mikeshukshin/protoagent/pull/45").as_deref(),
            Some("protoagent#45")
        );
        assert_eq!(
            short_ref("https://github.com/o/r/issues/7#issuecomment-1").as_deref(),
            Some("r#7")
        );
        assert_eq!(short_ref("https://example.com/x"), None);
    }

    #[test]
    fn remotes() {
        let want = Some(("o".to_string(), "r".to_string()));
        assert_eq!(parse_remote("git@github.com:o/r.git\n"), want);
        assert_eq!(parse_remote("https://github.com/o/r"), want);
        assert_eq!(parse_remote("https://x@github.com/o/r.git/"), want);
        assert_eq!(parse_remote("ssh://git@github.com/o/r.git"), want);
        assert_eq!(parse_remote("git@gitlab.com:o/r.git"), None);
        assert_eq!(parse_remote("https://github.com/o"), None);
    }

    #[test]
    fn branch_of_reads_the_checkout() {
        let dir = std::env::temp_dir().join(format!("pa-branch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |a: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(a)
                .output()
                .unwrap()
        };
        assert_eq!(branch_of(&dir.join("nope")), None);
        git(&["init", "-q", "-b", "feat/z"]);
        assert_eq!(branch_of(&dir).as_deref(), Some("feat/z"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(branch_of(&dir.join("sub")).as_deref(), Some("feat/z"));
        // a worktree: `.git` is a file pointing into the main checkout
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ]);
        let wt = dir.join("wt");
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/w",
            wt.to_str().unwrap(),
        ]);
        assert_eq!(branch_of(&wt).as_deref(), Some("feat/w"));
        git(&["checkout", "-q", "--detach"]);
        assert_eq!(branch_of(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
