//! Self-update check and installer for prebuilt GitHub Releases.
//!
//! Checks `protoagent/protoagent` latest release (cached 1h in `~/.protoagent/update-check.json`),
//! detects how the running binary was installed (standalone, Homebrew Cask/Formula, or dev build),
//! and downloads + SHA256-verifies + atomically replaces the binaries.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REPO: &str = "protoagent/protoagent";
const CACHE_TTL_SECS: u64 = 3600;
const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

/// A published GitHub release newer than the running binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub url: String,
}

/// How the running protoagent binary was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    HomebrewCask,
    HomebrewFormula,
    DevBuild,
    Standalone {
        bin_dir: PathBuf,
        app_bundle: Option<PathBuf>,
        node_only: bool,
    },
}

/// Result of [`apply_update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Updated { tag: String },
    UpToDate(String),
    Manual { command: String, reason: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct UpdateCache {
    checked_at: u64,
    latest: ReleaseInfo,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
}

/// Parses `vX.Y.Z`, `X.Y.Z`, or `X.Y.Z+<commits>.g<hash>` into `(major, minor, patch)`.
pub fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().strip_prefix('v').unwrap_or(s.trim());
    let core = core.split(['+', '-']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns true when `latest` is strictly newer than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Release archive filename for a given `(tag, os, arch, node_only)` tuple.
pub fn asset_name(tag: &str, os: &str, arch: &str, node_only: bool) -> Option<String> {
    match (os, arch, node_only) {
        ("linux", "x86_64", false) => {
            Some(format!("protoagent-{tag}-x86_64-unknown-linux-gnu.tar.gz"))
        }
        ("linux", "x86_64", true) => Some(format!(
            "protoagent-node-{tag}-x86_64-unknown-linux-gnu.tar.gz"
        )),
        ("macos", "aarch64", _) => Some(format!("protoagent-{tag}-aarch64-apple-darwin.zip")),
        _ => None,
    }
}

/// Extracts the expected lowercase hex SHA256 digest for `asset` from `SHA256SUMS.txt`.
pub fn parse_sha256sums(text: &str, asset: &str) -> Option<String> {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let sum = it.next()?;
        let name = it.next()?;
        if name == asset || name.strip_prefix('*') == Some(asset) {
            return Some(sum.to_ascii_lowercase());
        }
    }
    None
}

/// Infers how the running binary was installed from its canonical path.
pub fn detect_install_kind(exe: &Path) -> InstallKind {
    let s = exe.to_string_lossy();
    if s.contains("/target/debug/") || s.contains("/target/release/") {
        return InstallKind::DevBuild;
    }
    if s.contains("/Cellar/protoagent/") {
        return InstallKind::HomebrewFormula;
    }
    if s.contains("/Caskroom/protoagent/") {
        return InstallKind::HomebrewCask;
    }
    if let Some(app_bundle) = find_app_bundle(exe) {
        if app_bundle == Path::new("/Applications/protoagent.app")
            && (Path::new("/opt/homebrew/Caskroom/protoagent").exists()
                || Path::new("/usr/local/Caskroom/protoagent").exists())
        {
            return InstallKind::HomebrewCask;
        }
        let bin_dir = exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| app_bundle.join("Contents/MacOS"));
        return InstallKind::Standalone {
            bin_dir,
            app_bundle: Some(app_bundle),
            node_only: false,
        };
    }
    let bin_dir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let node_only = !bin_dir.join("protoagent-ui").exists();
    InstallKind::Standalone {
        bin_dir,
        app_bundle: None,
        node_only,
    }
}

fn find_app_bundle(exe: &Path) -> Option<PathBuf> {
    let mut cur = exe;
    while let Some(parent) = cur.parent() {
        if parent.file_name().and_then(|n| n.to_str()) == Some("protoagent.app") {
            return Some(parent.to_path_buf());
        }
        cur = parent;
    }
    None
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    protoagent_protocol::client::home().join("update-check.json")
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(format!("protoagent/{}", protoagent_protocol::VERSION))
        .build()
        .into()
}

/// Fetches the latest GitHub release metadata, falling back to the `/releases/latest` redirect
/// if the GitHub API is unavailable or rate-limited.
pub fn fetch_latest() -> Result<ReleaseInfo> {
    match fetch_latest_api() {
        Ok(info) => Ok(info),
        Err(api_err) => fetch_latest_via_redirect()
            .with_context(|| format!("GitHub API failed ({api_err:#}); redirect fallback failed")),
    }
}

fn fetch_latest_api() -> Result<ReleaseInfo> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut resp = http_agent(Duration::from_secs(10))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("request latest release from GitHub")?;
    let status = resp.status().as_u16();
    if status != 200 {
        bail!("GitHub releases API returned HTTP {status}");
    }
    let raw = resp
        .body_mut()
        .read_to_string()
        .context("read GitHub release response")?;
    let gh: GhRelease = serde_json::from_str(&raw).context("parse GitHub release JSON")?;
    let version = gh
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&gh.tag_name)
        .to_string();
    Ok(ReleaseInfo {
        tag: gh.tag_name,
        version,
        url: gh.html_url,
    })
}

fn fetch_latest_via_redirect() -> Result<ReleaseInfo> {
    use ureq::ResponseExt;

    let url = format!("https://github.com/{REPO}/releases/latest");
    let resp = http_agent(Duration::from_secs(10))
        .head(&url)
        .call()
        .context("request releases/latest redirect")?;
    let status = resp.status().as_u16();
    if status != 200 {
        bail!("releases/latest returned HTTP {status}");
    }
    let final_url = resp.get_uri().to_string();
    parse_release_redirect_url(&final_url)
        .with_context(|| format!("could not parse release tag from {final_url}"))
}

/// Parses a GitHub release tag URL such as `https://github.com/org/repo/releases/tag/v0.8.16`.
pub fn parse_release_redirect_url(final_url: &str) -> Option<ReleaseInfo> {
    let clean = final_url.split(['?', '#']).next()?.trim_end_matches('/');
    let (_, tag) = clean.rsplit_once("/releases/tag/")?;
    if !tag.starts_with('v') || tag.contains('/') || tag.len() < 2 {
        return None;
    }
    let version = tag.strip_prefix('v').unwrap_or(tag).to_string();
    Some(ReleaseInfo {
        tag: tag.to_string(),
        version,
        url: clean.to_string(),
    })
}

/// Checks if a newer release is available, using a 1-hour on-disk cache unless `force` is true.
pub fn check_latest_cached(current: &str, force: bool) -> Result<Option<ReleaseInfo>> {
    let path = cache_path();
    let now = now_secs();
    if !force {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(cache) = serde_json::from_str::<UpdateCache>(&raw) {
                if now.saturating_sub(cache.checked_at) < CACHE_TTL_SECS {
                    return Ok(is_newer(&cache.latest.tag, current).then_some(cache.latest));
                }
            }
        }
    }

    let latest = fetch_latest()?;
    let cache = UpdateCache {
        checked_at: now,
        latest: latest.clone(),
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&cache) {
        let _ = std::fs::write(&path, json);
    }
    Ok(is_newer(&latest.tag, current).then_some(latest))
}

/// Downloads and installs `target_tag` (or the latest release when `None`).
pub fn apply_update(target_tag: Option<&str>) -> Result<UpdateOutcome> {
    let current = protoagent_protocol::VERSION;
    let tag = match target_tag {
        Some(t) => {
            if t.starts_with('v') {
                t.to_string()
            } else {
                format!("v{t}")
            }
        }
        None => {
            let latest = fetch_latest()?;
            if !is_newer(&latest.tag, current) {
                return Ok(UpdateOutcome::UpToDate(current.to_string()));
            }
            latest.tag
        }
    };

    let exe = std::env::current_exe().context("resolve current executable")?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    match detect_install_kind(&exe) {
        InstallKind::DevBuild => Ok(UpdateOutcome::Manual {
            command: "git pull && ./scripts/install.sh".into(),
            reason: "running from a local cargo build".into(),
        }),
        InstallKind::HomebrewCask => run_brew_upgrade(
            &["upgrade", "--cask", "--no-quarantine", "protoagent"],
            "brew upgrade --cask --no-quarantine protoagent",
            &tag,
        ),
        InstallKind::HomebrewFormula => {
            run_brew_upgrade(&["upgrade", "protoagent"], "brew upgrade protoagent", &tag)
        }
        InstallKind::Standalone {
            bin_dir,
            app_bundle,
            node_only,
        } => {
            install_standalone(&tag, &bin_dir, app_bundle.as_deref(), node_only)?;
            let _ = std::fs::remove_file(cache_path());
            Ok(UpdateOutcome::Updated { tag })
        }
    }
}

fn run_brew_upgrade(args: &[&str], display_cmd: &str, tag: &str) -> Result<UpdateOutcome> {
    let status = Command::new("brew").args(args).status();
    match status {
        Ok(s) if s.success() => {
            let _ = std::fs::remove_file(cache_path());
            Ok(UpdateOutcome::Updated {
                tag: tag.to_string(),
            })
        }
        _ => Ok(UpdateOutcome::Manual {
            command: display_cmd.into(),
            reason: "installed via Homebrew".into(),
        }),
    }
}

fn install_standalone(
    tag: &str,
    bin_dir: &Path,
    app_bundle: Option<&Path>,
    node_only: bool,
) -> Result<()> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let asset = asset_name(tag, os, arch, node_only)
        .with_context(|| format!("no prebuilt release archive for {os}/{arch}"))?;
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");

    let work = std::env::temp_dir().join(format!(
        "protoagent-update-{}-{}",
        std::process::id(),
        now_secs()
    ));
    std::fs::create_dir_all(&work).context("create temp update dir")?;
    let res = (|| -> Result<()> {
        let sums_url = format!("{base}/SHA256SUMS.txt");
        let sums_text = download_text(&sums_url).context("download SHA256SUMS.txt")?;
        let expected = parse_sha256sums(&sums_text, &asset)
            .with_context(|| format!("checksum for {asset} missing in SHA256SUMS.txt"))?;

        let archive_path = work.join(&asset);
        let asset_url = format!("{base}/{asset}");
        download_file(&asset_url, &archive_path).with_context(|| format!("download {asset}"))?;

        let actual = sha256_file(&archive_path)?;
        if actual != expected {
            bail!("checksum mismatch for {asset}: expected {expected}, got {actual}");
        }

        let unpack = work.join("unpack");
        std::fs::create_dir_all(&unpack)?;

        if let Some(app_dst) = app_bundle {
            let status = Command::new("ditto")
                .args(["-x", "-k"])
                .arg(&archive_path)
                .arg(&unpack)
                .status()
                .context("run ditto")?;
            if !status.success() {
                bail!("ditto failed with {status}");
            }
            let app_src = unpack.join("protoagent.app");
            if !app_src.is_dir() {
                bail!("archive did not contain protoagent.app");
            }
            replace_app_bundle(&app_src, app_dst)?;
            let lsreg = Path::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister");
            if lsreg.exists() {
                let _ = Command::new(lsreg).arg("-f").arg(app_dst).status();
            }
        } else {
            let status = Command::new("tar")
                .arg("-xzf")
                .arg(&archive_path)
                .arg("-C")
                .arg(&unpack)
                .status()
                .context("run tar")?;
            if !status.success() {
                bail!("tar failed with {status}");
            }
            std::fs::create_dir_all(bin_dir)?;
            let mut bins = vec!["protoagent", "protoagentd"];
            if !node_only {
                bins.push("protoagent-ui");
            }
            for b in bins {
                let src = unpack.join(b);
                let status = Command::new("install")
                    .arg("-m755")
                    .arg(&src)
                    .arg(bin_dir.join(b))
                    .status()
                    .with_context(|| format!("install {b}"))?;
                if !status.success() {
                    bail!("install {b} failed with {status}");
                }
            }
            if !node_only {
                if let Some(share) = xdg_data_home() {
                    install_linux_desktop_assets(&unpack, &share)?;
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&work);
    res
}

fn xdg_data_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
}

fn install_linux_desktop_assets(unpack: &Path, share: &Path) -> Result<()> {
    let desktop_src = unpack.join("protoagent.desktop");
    if desktop_src.is_file() {
        let apps_dir = share.join("applications");
        std::fs::create_dir_all(&apps_dir)?;
        let status = Command::new("install")
            .arg("-m644")
            .arg(&desktop_src)
            .arg(apps_dir.join("protoagent.desktop"))
            .status()
            .context("install protoagent.desktop")?;
        if !status.success() {
            bail!("install protoagent.desktop failed with {status}");
        }
        let _ = Command::new("update-desktop-database")
            .arg(&apps_dir)
            .status();
    }
    let icon_src = unpack.join("protoagent.svg");
    if icon_src.is_file() {
        let hicolor = share.join("icons/hicolor");
        let icons_dir = hicolor.join("scalable/apps");
        std::fs::create_dir_all(&icons_dir)?;
        let status = Command::new("install")
            .arg("-m644")
            .arg(&icon_src)
            .arg(icons_dir.join("protoagent.svg"))
            .status()
            .context("install protoagent.svg")?;
        if !status.success() {
            bail!("install protoagent.svg failed with {status}");
        }
        let _ = Command::new("gtk-update-icon-cache")
            .args(["-f", "-t"])
            .arg(&hicolor)
            .status();
    }
    Ok(())
}

/// Replaces `app_dst` with `app_src`.
///
/// When `app_dst` is already a real directory, swaps only `Contents/` via sibling
/// staging directories so the `.app` directory inode stays unchanged and macOS
/// Dock bookmarks keep pointing at the bundle.
fn replace_app_bundle(app_src: &Path, app_dst: &Path) -> Result<()> {
    let src_contents = app_src.join("Contents");
    if !src_contents.is_dir() {
        bail!("archive protoagent.app did not contain Contents/");
    }

    let is_existing_dir = std::fs::symlink_metadata(app_dst)
        .map(|m| m.is_dir())
        .unwrap_or(false);

    if is_existing_dir {
        let parent = app_dst.parent().unwrap_or_else(|| Path::new("."));
        let name = app_dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("protoagent.app");
        let pid = std::process::id();
        let staged = parent.join(format!(".{name}.contents-new.{pid}"));
        let backup = parent.join(format!(".{name}.contents-old.{pid}"));
        remove_path(&staged);
        remove_path(&backup);

        if let Err(e) = move_dir(&src_contents, &staged) {
            remove_path(&staged);
            return Err(e).context("stage new protoagent.app/Contents");
        }

        let dst_contents = app_dst.join("Contents");
        let had_existing = std::fs::symlink_metadata(&dst_contents).is_ok();
        if had_existing {
            if let Err(e) = std::fs::rename(&dst_contents, &backup) {
                remove_path(&staged);
                return Err(e).context("backup existing protoagent.app/Contents");
            }
        }
        if let Err(e) = std::fs::rename(&staged, &dst_contents) {
            if had_existing && std::fs::symlink_metadata(&backup).is_ok() {
                let _ = std::fs::rename(&backup, &dst_contents);
            }
            remove_path(&staged);
            return Err(e).context("install new protoagent.app/Contents");
        }
        remove_path(&backup);
        return Ok(());
    }

    let backup = app_dst.with_extension("app.old");
    remove_path(&backup);
    let had_existing = std::fs::symlink_metadata(app_dst).is_ok();
    if had_existing {
        std::fs::rename(app_dst, &backup).context("backup existing protoagent.app")?;
    }
    if let Err(e) = move_dir(app_src, app_dst) {
        remove_path(app_dst);
        if had_existing && std::fs::symlink_metadata(&backup).is_ok() {
            let _ = std::fs::rename(&backup, app_dst);
        }
        return Err(e).context("install new protoagent.app");
    }
    remove_path(&backup);
    Ok(())
}

fn remove_path(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

fn move_dir(src: &Path, dst: &Path) -> Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let status = Command::new("ditto")
        .arg(src)
        .arg(dst)
        .status()
        .context("copy protoagent.app with ditto")?;
    if !status.success() {
        bail!("ditto copy failed with {status}");
    }
    Ok(())
}

fn download_text(url: &str) -> Result<String> {
    let mut resp = http_agent(Duration::from_secs(30)).get(url).call()?;
    let status = resp.status().as_u16();
    if status != 200 {
        bail!("HTTP {status} from {url}");
    }
    resp.body_mut()
        .read_to_string()
        .context("read text response")
}

fn download_file(url: &str, dest: &Path) -> Result<()> {
    let mut resp = http_agent(Duration::from_secs(180)).get(url).call()?;
    let status = resp.status().as_u16();
    if status != 200 {
        bail!("HTTP {status} from {url}");
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_ASSET_BYTES)
        .read_to_vec()
        .context("read release archive")?;
    let mut f = std::fs::File::create(dest)?;
    f.write_all(&bytes)?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let out = if let Ok(o) = Command::new("sha256sum").arg(path).output() {
        o
    } else {
        Command::new("shasum")
            .args(["-a", "256"])
            .arg(path)
            .output()
            .context("run shasum -a 256 (sha256sum not found)")?
    };
    if !out.status.success() {
        bail!("sha256 checksum command failed with {}", out.status);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let sum = text
        .split_whitespace()
        .next()
        .context("empty sha256 output")?;
    Ok(sum.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compare_handles_v_prefix_and_dev_suffix() {
        assert_eq!(parse_semver("v0.8.8"), Some((0, 8, 8)));
        assert_eq!(parse_semver("0.8.8+4.gabcdef"), Some((0, 8, 8)));
        assert_eq!(parse_semver("bad"), None);

        assert!(is_newer("v0.8.9", "0.8.8"));
        assert!(is_newer("v0.9.0", "0.8.9+12.g1234"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("v0.8.8", "0.8.8"));
        assert!(!is_newer("v0.8.7", "0.8.8"));
    }

    #[test]
    fn parse_sha256sums_finds_matching_asset() {
        let sums = "\
aaaa1111  protoagent-v0.8.8-aarch64-apple-darwin.zip\n\
BBBB2222 *protoagent-v0.8.8-x86_64-unknown-linux-gnu.tar.gz\n";
        assert_eq!(
            parse_sha256sums(sums, "protoagent-v0.8.8-aarch64-apple-darwin.zip").as_deref(),
            Some("aaaa1111")
        );
        assert_eq!(
            parse_sha256sums(sums, "protoagent-v0.8.8-x86_64-unknown-linux-gnu.tar.gz").as_deref(),
            Some("bbbb2222")
        );
        assert_eq!(parse_sha256sums(sums, "missing.tar.gz"), None);
    }

    #[test]
    fn detect_install_kind_classifies_paths() {
        assert_eq!(
            detect_install_kind(Path::new("/home/u/protoagent/target/release/protoagent")),
            InstallKind::DevBuild
        );
        assert_eq!(
            detect_install_kind(Path::new(
                "/home/linuxbrew/.linuxbrew/Cellar/protoagent/0.8.8/bin/protoagent"
            )),
            InstallKind::HomebrewFormula
        );
        assert_eq!(
            detect_install_kind(Path::new(
                "/opt/homebrew/Caskroom/protoagent/0.8.8/protoagent.app/Contents/MacOS/protoagent"
            )),
            InstallKind::HomebrewCask
        );
        assert_eq!(
            detect_install_kind(Path::new(
                "/Users/u/Applications/protoagent.app/Contents/MacOS/protoagent-ui"
            )),
            InstallKind::Standalone {
                bin_dir: PathBuf::from("/Users/u/Applications/protoagent.app/Contents/MacOS"),
                app_bundle: Some(PathBuf::from("/Users/u/Applications/protoagent.app")),
                node_only: false,
            }
        );
    }

    #[test]
    fn asset_name_matches_release_workflow() {
        assert_eq!(
            asset_name("v0.8.8", "linux", "x86_64", false).as_deref(),
            Some("protoagent-v0.8.8-x86_64-unknown-linux-gnu.tar.gz")
        );
        assert_eq!(
            asset_name("v0.8.8", "linux", "x86_64", true).as_deref(),
            Some("protoagent-node-v0.8.8-x86_64-unknown-linux-gnu.tar.gz")
        );
        assert_eq!(
            asset_name("v0.8.8", "macos", "aarch64", false).as_deref(),
            Some("protoagent-v0.8.8-aarch64-apple-darwin.zip")
        );
        assert_eq!(asset_name("v0.8.8", "windows", "x86_64", false), None);
    }

    #[test]
    fn parse_release_redirect_url_extracts_tag() {
        assert_eq!(
            parse_release_redirect_url(
                "https://github.com/protoagent/protoagent/releases/tag/v0.8.16"
            ),
            Some(ReleaseInfo {
                tag: "v0.8.16".into(),
                version: "0.8.16".into(),
                url: "https://github.com/protoagent/protoagent/releases/tag/v0.8.16".into(),
            })
        );
        assert_eq!(
            parse_release_redirect_url(
                "https://github.com/protoagent/protoagent/releases/tag/v0.9.0/?foo=bar"
            ),
            Some(ReleaseInfo {
                tag: "v0.9.0".into(),
                version: "0.9.0".into(),
                url: "https://github.com/protoagent/protoagent/releases/tag/v0.9.0".into(),
            })
        );
        assert_eq!(
            parse_release_redirect_url("https://github.com/protoagent/protoagent/releases/latest"),
            None
        );
        assert_eq!(
            parse_release_redirect_url("https://github.com/protoagent/protoagent/releases/tag/"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn install_linux_desktop_assets_copies_desktop_and_icon() {
        let root =
            std::env::temp_dir().join(format!("protoagent-update-test-{}", std::process::id()));
        let unpack = root.join("unpack");
        let share = root.join("share");
        std::fs::create_dir_all(&unpack).unwrap();
        std::fs::write(unpack.join("protoagent.desktop"), "[Desktop Entry]\n").unwrap();
        std::fs::write(unpack.join("protoagent.svg"), "<svg/>\n").unwrap();

        install_linux_desktop_assets(&unpack, &share).unwrap();

        assert_eq!(
            std::fs::read_to_string(share.join("applications/protoagent.desktop")).unwrap(),
            "[Desktop Entry]\n"
        );
        assert_eq!(
            std::fs::read_to_string(share.join("icons/hicolor/scalable/apps/protoagent.svg"))
                .unwrap(),
            "<svg/>\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "protoagent-update-bundle-test-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn replace_app_bundle_preserves_bundle_inode_and_replaces_contents() {
        use std::os::unix::fs::MetadataExt;

        let root = TempDir::new("preserve-inode");
        let apps = root.0.join("Applications");
        let dst = apps.join("protoagent.app");
        let src = root.0.join("unpack/protoagent.app");

        std::fs::create_dir_all(dst.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(dst.join("Contents/Resources")).unwrap();
        std::fs::write(dst.join("Contents/MacOS/protoagentd"), "old").unwrap();
        std::fs::write(dst.join("Contents/Resources/obsolete.txt"), "stale").unwrap();

        let bundle_ino = std::fs::metadata(&dst).unwrap().ino();
        let daemon_ino = std::fs::metadata(dst.join("Contents/MacOS/protoagentd"))
            .unwrap()
            .ino();

        std::fs::create_dir_all(src.join("Contents/MacOS")).unwrap();
        std::fs::write(src.join("Contents/MacOS/protoagentd"), "new").unwrap();
        std::fs::write(src.join("Contents/Info.plist"), "0.9.0").unwrap();

        replace_app_bundle(&src, &dst).unwrap();

        assert_eq!(std::fs::metadata(&dst).unwrap().ino(), bundle_ino);
        assert_ne!(
            std::fs::metadata(dst.join("Contents/MacOS/protoagentd"))
                .unwrap()
                .ino(),
            daemon_ino
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("Contents/MacOS/protoagentd")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("Contents/Info.plist")).unwrap(),
            "0.9.0"
        );
        assert!(!dst.join("Contents/Resources/obsolete.txt").exists());

        let leftovers: Vec<_> = std::fs::read_dir(&apps)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".protoagent.app.contents-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover staging dirs: {leftovers:?}");
    }

    #[test]
    fn replace_app_bundle_fresh_install_creates_bundle() {
        let root = TempDir::new("fresh-install");
        let dst = root.0.join("Applications/protoagent.app");
        let src = root.0.join("unpack/protoagent.app");

        std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
        std::fs::create_dir_all(src.join("Contents/MacOS")).unwrap();
        std::fs::write(src.join("Contents/MacOS/protoagentd"), "fresh").unwrap();

        replace_app_bundle(&src, &dst).unwrap();

        assert_eq!(
            std::fs::read_to_string(dst.join("Contents/MacOS/protoagentd")).unwrap(),
            "fresh"
        );
    }

    #[test]
    fn replace_app_bundle_rejects_missing_contents_without_modifying_existing() {
        let root = TempDir::new("missing-contents");
        let dst = root.0.join("Applications/protoagent.app");
        let bad_src = root.0.join("unpack/protoagent.app");

        std::fs::create_dir_all(dst.join("Contents/MacOS")).unwrap();
        std::fs::write(dst.join("Contents/MacOS/protoagentd"), "keep").unwrap();
        std::fs::create_dir_all(&bad_src).unwrap();

        assert!(replace_app_bundle(&bad_src, &dst).is_err());
        assert_eq!(
            std::fs::read_to_string(dst.join("Contents/MacOS/protoagentd")).unwrap(),
            "keep"
        );
    }

    #[cfg(unix)]
    #[test]
    fn replace_app_bundle_replaces_symlink_bundle_cleanly() {
        let root = TempDir::new("symlink-bundle");
        let apps = root.0.join("Applications");
        let dummy = root.0.join("dummy.app");
        let dst = apps.join("protoagent.app");
        let src = root.0.join("unpack/protoagent.app");

        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(dummy.join("Contents/MacOS")).unwrap();
        std::fs::write(dummy.join("Contents/MacOS/protoagentd"), "dummy").unwrap();
        std::os::unix::fs::symlink(&dummy, &dst).unwrap();

        std::fs::create_dir_all(src.join("Contents/MacOS")).unwrap();
        std::fs::write(src.join("Contents/MacOS/protoagentd"), "real").unwrap();

        replace_app_bundle(&src, &dst).unwrap();

        let meta = std::fs::symlink_metadata(&dst).unwrap();
        assert!(meta.is_dir());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(dst.join("Contents/MacOS/protoagentd")).unwrap(),
            "real"
        );
        assert!(!dst.with_extension("app.old").exists());
    }
}
