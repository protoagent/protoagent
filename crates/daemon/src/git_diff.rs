//! Read-only local git fast-path for PR file diffs (`Request::GithubPrFileDiff`) and image diffs
//! (`Request::GithubPrImageDiff`): when a node's checkout already holds `base_oid` and `head_oid`,
//! `git diff` / `git show` answers in milliseconds with zero GitHub API rate-limit cost and never
//! mutates the worktree.

use base64::Engine as _;
use protoagent_core::github::{cap_patch, PrFileDiff, PrImageDiff};
use std::path::Path;
use std::process::{Command, Stdio};

/// Maximum raw image bytes read per side (base/head) so base64 stays well below `MAX_FRAME = 4 MiB`.
const MAX_IMAGE_BYTES: usize = 1_200_000;

fn is_hex_oid(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && !path.split('/').any(|seg| seg == "..")
}

fn git_ok(workdir: &Path, args: &[&str]) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(workdir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    protoagent_sys::spawn_own(&mut cmd, |mut c| c.wait()).is_ok_and(|s| s.success())
}

/// Attempts to compute `git diff --no-color -U<context> [-w] <base_oid>..<head_oid> -- <path>`
/// inside `workdir`. Returns `None` if `workdir` is missing, either commit is absent locally, or
/// the path/OID fails validation so the caller can fall back to GitHub REST `/files`.
pub fn local_pr_file_diff(
    workdir: &str,
    base_oid: &str,
    head_oid: &str,
    path: &str,
    ignore_ws: bool,
    context: u32,
) -> Option<PrFileDiff> {
    if workdir.is_empty()
        || !is_hex_oid(base_oid)
        || !is_hex_oid(head_oid)
        || !is_safe_rel_path(path)
    {
        return None;
    }
    let dir = Path::new(workdir);
    if !dir.is_dir() {
        return None;
    }
    let base_commit = format!("{base_oid}^{{commit}}");
    let head_commit = format!("{head_oid}^{{commit}}");
    if !git_ok(dir, &["cat-file", "-e", &base_commit])
        || !git_ok(dir, &["cat-file", "-e", &head_commit])
    {
        return None;
    }
    let range = format!("{base_oid}..{head_oid}");
    let ctx_arg = format!("-U{}", context.min(100_000));
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["diff", "--no-color", &ctx_arg]);
    if ignore_ws {
        cmd.arg("-w");
    }
    cmd.args([&range, "--", path])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = protoagent_sys::spawn_own(&mut cmd, |c| c.wait_with_output()).ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let (unified, truncated) = cap_patch(&raw);
    Some(PrFileDiff {
        path: path.to_string(),
        unified,
        source: "local_git".into(),
        truncated,
    })
}

fn git_show_blob_b64(workdir: &Path, oid: &str, path: &str) -> Option<String> {
    if !is_hex_oid(oid) {
        return None;
    }
    let spec = format!("{oid}:{path}");
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(workdir)
        .args(["show", &spec])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = protoagent_sys::spawn_own(&mut cmd, |c| c.wait_with_output()).ok()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > MAX_IMAGE_BYTES {
        return None;
    }
    Some(base64::engine::general_purpose::STANDARD.encode(&out.stdout))
}

/// Reads base and head raw image bytes (base64) for `path` from local git (`git show`).
pub fn local_pr_image_diff(
    workdir: &str,
    base_oid: &str,
    head_oid: &str,
    path: &str,
) -> Result<PrImageDiff, String> {
    if workdir.is_empty() || !is_safe_rel_path(path) {
        return Err("local checkout required for image diff".into());
    }
    let dir = Path::new(workdir);
    if !dir.is_dir() {
        return Err("local checkout not found".into());
    }
    let base_b64 = git_show_blob_b64(dir, base_oid, path);
    let head_b64 = git_show_blob_b64(dir, head_oid, path);
    if base_b64.is_none() && head_b64.is_none() {
        return Err("image blobs not found locally (or > 1.2 MiB)".into());
    }
    Ok(PrImageDiff {
        path: path.to_string(),
        base_b64,
        head_b64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_oids_and_relative_paths() {
        assert!(is_hex_oid("abcdef1234567"));
        assert!(!is_hex_oid("--exec=evil"));
        assert!(!is_hex_oid("abc"));
        assert!(is_safe_rel_path("crates/ui/src/lib.rs"));
        assert!(!is_safe_rel_path("../etc/passwd"));
        assert!(!is_safe_rel_path("/abs/path"));
        assert!(!is_safe_rel_path(""));
    }

    #[test]
    fn local_diff_reads_real_git_commits_with_ws_and_context() {
        let dir =
            std::env::temp_dir().join(format!("protoagent-pr-diff-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let run = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git");
            assert!(st.status.success(), "{args:?}: {:?}", st.stderr);
            String::from_utf8_lossy(&st.stdout).trim().to_string()
        };
        run(&["init"]);
        run(&["config", "user.name", "t"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").expect("write");
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "base"]);
        let base = run(&["rev-parse", "HEAD"]);
        std::fs::write(dir.join("a.txt"), "one\n  two\n").expect("write");
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "head"]);
        let head = run(&["rev-parse", "HEAD"]);

        let got = local_pr_file_diff(dir.to_str().unwrap(), &base, &head, "a.txt", false, 3)
            .expect("local fast-path succeeds");
        assert_eq!(got.source, "local_git");
        assert!(got.unified.contains("+  two"));

        let ws = local_pr_file_diff(dir.to_str().unwrap(), &base, &head, "a.txt", true, 3)
            .expect("ignore_ws succeeds");
        assert!(ws.unified.is_empty(), "whitespace-only change ignored");

        let img = local_pr_image_diff(dir.to_str().unwrap(), &base, &head, "a.txt")
            .expect("reads both blobs");
        assert!(img.base_b64.is_some() && img.head_b64.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
