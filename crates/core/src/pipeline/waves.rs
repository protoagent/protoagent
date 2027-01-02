//! Local wave queue: `.protoagent/changes/<slug>/queue.json` and `wave-<N>.md` packs picked up
//! by `local_waves` triggers and managed by `protoagent queue`.
//!
//! Filesystem reads are bounded and canonicalized against the waves root so a symlink cannot
//! escape the configured directory. Progression logic ([`wave_statuses`], [`next_ready_wave`])
//! is pure and derives state from existing [`Run`] records via `wave:<slug>/wave-<N>` tickets.

use super::{Run, RunState};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Default directory for local wave packs, relative to the project root.
pub const DEFAULT_DIR: &str = ".protoagent/changes";
/// Queue marker written inside `<waves_dir>/<slug>/`. Draft packs without it stay invisible.
pub const QUEUE_FILE: &str = "queue.json";
/// Upper bound when reading `queue.json`.
pub const MAX_QUEUE_BYTES: u64 = 64 * 1024;
/// Upper bound when reading a `wave-<N>.md` task file.
pub const MAX_TASK_BYTES: u64 = 1024 * 1024;

fn default_v() -> u32 {
    1
}

fn default_from_wave() -> u32 {
    1
}

/// Queue entry stored at `<waves_dir>/<slug>/queue.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueEntry {
    #[serde(default = "default_v")]
    pub v: u32,
    /// Unix timestamp (seconds) when the pack was first enqueued.
    pub enqueued_at: u64,
    /// Lower values run first.
    #[serde(default)]
    pub priority: i32,
    /// When true, the intake worker skips this pack without removing its state.
    #[serde(default)]
    pub paused: bool,
    /// First wave number to execute (1-based). Earlier waves are treated as skipped.
    #[serde(default = "default_from_wave")]
    pub from_wave: u32,
    /// Optional labels passed to `route_by_label` in `triggers.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

/// A validated queued pack with its discovered wave files sorted ascending by wave number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPack {
    pub slug: String,
    pub dir: PathBuf,
    pub entry: QueueEntry,
    pub waves: Vec<(u32, PathBuf)>,
}

/// Derived status of one wave in a queued pack based on project runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WaveStatus {
    Skipped,
    Pending,
    Running {
        run_id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waiting: bool,
    },
    Paused {
        run_id: String,
    },
    Done {
        run_id: String,
    },
    Failed {
        run_id: String,
    },
    Aborted {
        run_id: String,
    },
}

fn run_is_waiting(run: &Run) -> bool {
    run.steps.iter().any(|s| {
        matches!(s.state, super::StepState::Gate { .. })
            || (matches!(s.state, super::StepState::Running { .. }) && !s.waiting_since.is_empty())
    })
}

/// Returns true for non-empty slugs containing only `[A-Za-z0-9._-]`, excluding `.` and `..`.
pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug != "."
        && slug != ".."
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates a project-relative waves directory path (no leading/trailing whitespace,
/// absolute paths, or `..` segments).
pub fn validate_relative_dir(dir: &str) -> std::result::Result<(), String> {
    if dir != dir.trim() {
        return Err(format!(
            "`dir` must not have leading or trailing whitespace, got `{dir}`"
        ));
    }
    if dir.is_empty() {
        return Err("`dir` must not be empty".into());
    }
    let path = Path::new(dir);
    if path.is_absolute() {
        return Err(format!("`dir` must be relative, got `{dir}`"));
    }
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "`dir` must stay within the project root, got `{dir}`"
                ));
            }
        }
    }
    if !has_normal {
        return Err(format!(
            "`dir` must name a directory inside the project root, got `{dir}`"
        ));
    }
    Ok(())
}

/// Validates and canonicalizes `workdir/<rel_dir>`, ensuring it stays within `workdir`.
/// Returns `Ok(None)` when the directory does not exist (and is not a dangling symlink).
pub fn resolve_waves_dir(workdir: &Path, rel_dir: &str) -> Result<Option<PathBuf>> {
    validate_relative_dir(rel_dir).map_err(anyhow::Error::msg)?;
    let base_dir = workdir.join(rel_dir);
    if !base_dir.exists() && std::fs::symlink_metadata(&base_dir).is_err() {
        return Ok(None);
    }
    let wd_canon = std::fs::canonicalize(workdir)
        .with_context(|| format!("cannot resolve project root {}", workdir.display()))?;
    let base_canon = std::fs::canonicalize(&base_dir)
        .with_context(|| format!("cannot resolve waves directory {}", base_dir.display()))?;
    anyhow::ensure!(
        base_canon.starts_with(&wd_canon),
        "waves directory escapes project root: {}",
        base_dir.display()
    );
    Ok(Some(base_canon))
}

/// Stable `Run.ticket` value linking a pipeline run to one wave of a pack.
pub fn ticket_for(slug: &str, wave: u32) -> String {
    format!("wave:{slug}/wave-{wave}")
}

/// First non-empty line trimmed, with any leading Markdown heading `#` prefix removed.
pub fn first_line_title(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.trim_start_matches('#').trim().to_owned())
            }
        })
        .unwrap_or_default()
}

/// Reads a UTF-8 file after canonicalizing it and verifying it stays inside `base_canonical`.
pub fn read_bounded_string(path: &Path, base_canonical: &Path, max_bytes: u64) -> Result<String> {
    let canon = std::fs::canonicalize(path)
        .with_context(|| format!("cannot resolve {}", path.display()))?;
    anyhow::ensure!(
        canon.starts_with(base_canonical),
        "path escapes waves directory: {}",
        path.display()
    );
    let file = File::open(&canon).with_context(|| format!("cannot open {}", path.display()))?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("cannot read {}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        bail!(
            "{} exceeds maximum size of {} bytes",
            path.display(),
            max_bytes
        );
    }
    String::from_utf8(buf).with_context(|| format!("{} is not valid UTF-8", path.display()))
}

/// Lists `wave-<N>.md` files (`N >= 1`) in `pack_dir`, sorted ascending by `N`.
/// Fails if any matching file is a symlink escaping `base_canonical`.
pub fn discover_waves(pack_dir: &Path, base_canonical: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let pack_canon = std::fs::canonicalize(pack_dir)
        .with_context(|| format!("cannot resolve {}", pack_dir.display()))?;
    anyhow::ensure!(
        pack_canon.starts_with(base_canonical),
        "pack directory escapes waves directory: {}",
        pack_dir.display()
    );
    let mut waves = Vec::new();
    for entry in std::fs::read_dir(&pack_canon)
        .with_context(|| format!("cannot read {}", pack_canon.display()))?
    {
        let entry =
            entry.with_context(|| format!("cannot read entry in {}", pack_canon.display()))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(num_str) = name_str
            .strip_prefix("wave-")
            .and_then(|s| s.strip_suffix(".md"))
        else {
            continue;
        };
        let Ok(num) = num_str.parse::<u32>() else {
            continue;
        };
        if num < 1 || name_str != format!("wave-{num}.md") {
            continue;
        }
        let path = entry.path();
        let canon = std::fs::canonicalize(&path)
            .with_context(|| format!("cannot resolve {}", path.display()))?;
        anyhow::ensure!(
            canon.starts_with(base_canonical),
            "path escapes waves directory: {}",
            path.display()
        );
        if !canon.is_file() {
            continue;
        }
        waves.push((num, path));
    }
    waves.sort_by_key(|(n, _)| *n);
    Ok(waves)
}

/// Reads and validates `<pack_dir>/queue.json`.
pub fn read_queue_entry(pack_dir: &Path, base_canonical: &Path) -> Result<QueueEntry> {
    let path = pack_dir.join(QUEUE_FILE);
    let text = read_bounded_string(&path, base_canonical, MAX_QUEUE_BYTES)?;
    let entry: QueueEntry =
        serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
    anyhow::ensure!(
        entry.v == 1,
        "unsupported queue version {} in {} (expected 1)",
        entry.v,
        path.display()
    );
    anyhow::ensure!(
        entry.from_wave >= 1,
        "invalid {}: `from_wave` must be at least 1",
        path.display()
    );
    Ok(entry)
}

/// Writes `<pack_dir>/queue.json` atomically after validating `from_wave >= 1`.
pub fn write_queue_entry(pack_dir: &Path, entry: &QueueEntry) -> Result<()> {
    anyhow::ensure!(entry.from_wave >= 1, "`from_wave` must be at least 1");
    let mut data = serde_json::to_vec_pretty(entry).context("serialize queue entry")?;
    data.push(b'\n');
    crate::paths::atomic_write(&pack_dir.join(QUEUE_FILE), &data)
}

/// Loads all queued packs under `workdir/<rel_dir>`, sorted by `(priority, enqueued_at, slug)`.
/// Packs without `queue.json` are ignored as drafts. Errors in one pack produce a warning
/// without preventing other valid packs from loading.
pub fn load_queue(workdir: &Path, rel_dir: &str) -> (Vec<QueuedPack>, Vec<String>) {
    let base_canon = match resolve_waves_dir(workdir, rel_dir) {
        Ok(Some(p)) => p,
        Ok(None) => return (Vec::new(), Vec::new()),
        Err(e) => return (Vec::new(), vec![format!("{e:#}")]),
    };
    let entries = match std::fs::read_dir(&base_canon) {
        Ok(e) => e,
        Err(e) => {
            return (
                Vec::new(),
                vec![format!("cannot read {}: {e}", base_canon.display())],
            );
        }
    };
    let mut packs = Vec::new();
    let mut warnings = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warnings.push(format!(
                    "cannot read entry in {}: {e}",
                    base_canon.display()
                ));
                continue;
            }
        };
        let Some(slug) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !valid_slug(&slug) {
            continue;
        }
        let pack_dir = entry.path();
        if !pack_dir.is_dir() {
            continue;
        }
        // Drafts without `queue.json` stay invisible to the worker.
        if !pack_dir.join(QUEUE_FILE).exists()
            && std::fs::symlink_metadata(pack_dir.join(QUEUE_FILE)).is_err()
        {
            continue;
        }
        let pack_canon = match std::fs::canonicalize(&pack_dir) {
            Ok(p) if p.starts_with(&base_canon) => p,
            Ok(_) => {
                warnings.push(format!(
                    "pack `{slug}`: directory escapes {}",
                    base_canon.display()
                ));
                continue;
            }
            Err(e) => {
                warnings.push(format!("pack `{slug}`: cannot resolve directory: {e}"));
                continue;
            }
        };
        let queue_entry = match read_queue_entry(&pack_canon, &base_canon) {
            Ok(e) => e,
            Err(e) => {
                warnings.push(format!("pack `{slug}`: {e:#}"));
                continue;
            }
        };
        let waves = match discover_waves(&pack_canon, &base_canon) {
            Ok(w) => w,
            Err(e) => {
                warnings.push(format!("pack `{slug}`: {e:#}"));
                continue;
            }
        };
        packs.push(QueuedPack {
            slug,
            dir: pack_canon,
            entry: queue_entry,
            waves,
        });
    }
    packs.sort_by(|a, b| {
        (a.entry.priority, a.entry.enqueued_at, a.slug.as_str()).cmp(&(
            b.entry.priority,
            b.entry.enqueued_at,
            b.slug.as_str(),
        ))
    });
    (packs, warnings)
}

/// Computes the status of each wave in `pack` from existing project runs.
pub fn wave_statuses(pack: &QueuedPack, runs: &[Run]) -> Vec<(u32, WaveStatus)> {
    fn pick_latest<'a>(slot: &mut Option<((&'a str, &'a str), &'a Run)>, run: &'a Run) {
        let key = (run.created_at.as_str(), run.id.as_str());
        if slot.is_none_or(|(prev, _)| key > prev) {
            *slot = Some((key, run));
        }
    }

    pack.waves
        .iter()
        .map(|(n, _)| {
            if *n < pack.entry.from_wave {
                return (*n, WaveStatus::Skipped);
            }
            let ticket = ticket_for(&pack.slug, *n);
            let mut done = None;
            let mut running = None;
            let mut paused = None;
            let mut failed = None;
            let mut aborted = None;
            for r in runs {
                if r.ticket != ticket {
                    continue;
                }
                match r.state {
                    RunState::Done => pick_latest(&mut done, r),
                    RunState::Running => pick_latest(&mut running, r),
                    RunState::Paused => pick_latest(&mut paused, r),
                    RunState::Failed => pick_latest(&mut failed, r),
                    RunState::Aborted => pick_latest(&mut aborted, r),
                }
            }
            let status = if let Some(((_, run_id), _)) = done {
                WaveStatus::Done {
                    run_id: run_id.to_owned(),
                }
            } else if let Some(((_, run_id), run)) = running {
                WaveStatus::Running {
                    run_id: run_id.to_owned(),
                    waiting: run_is_waiting(run),
                }
            } else if let Some(((_, run_id), _)) = paused {
                WaveStatus::Paused {
                    run_id: run_id.to_owned(),
                }
            } else if let Some(((_, run_id), _)) = failed {
                WaveStatus::Failed {
                    run_id: run_id.to_owned(),
                }
            } else if let Some(((_, run_id), _)) = aborted {
                WaveStatus::Aborted {
                    run_id: run_id.to_owned(),
                }
            } else {
                WaveStatus::Pending
            };
            (*n, status)
        })
        .collect()
}

/// Returns the next wave ready to start for `pack`, or `None` if paused, complete, or blocked
/// by an active/paused/failed/aborted wave.
pub fn next_ready_wave(pack: &QueuedPack, runs: &[Run]) -> Option<(u32, PathBuf)> {
    if pack.entry.paused {
        return None;
    }
    let statuses = wave_statuses(pack, runs);
    for ((n, path), (_, status)) in pack.waves.iter().zip(statuses) {
        match status {
            WaveStatus::Skipped | WaveStatus::Done { .. } => continue,
            WaveStatus::Pending => return Some((*n, path.clone())),
            WaveStatus::Running { .. }
            | WaveStatus::Paused { .. }
            | WaveStatus::Failed { .. }
            | WaveStatus::Aborted { .. } => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{Pipeline, Run};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pa-waves-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::canonicalize(&dir).expect("canonical")
    }

    fn make_run(id: &str, ticket: &str, state: RunState) -> Run {
        Run {
            v: 1,
            id: id.into(),
            pipeline: Pipeline {
                name: "feature-wave-draft".into(),
                description: String::new(),
                worktree: true,
                max_minutes: 60,
                max_usd: None,
                max_concurrent_agents: None,
                steps: vec![],
            },
            roles: Default::default(),
            workdir: String::new(),
            worktree: String::new(),
            branch: String::new(),
            base: String::new(),
            tree: String::new(),
            state,
            cursor: 0,
            steps: vec![],
            history: vec![],
            created_at: String::new(),
            now: String::new(),
            held_secs: 0,
            held_since: String::new(),
            headless: true,
            replay_base_usd: 0.0,
            replay_stale: vec![],
            ticket: ticket.into(),
            links: Default::default(),
        }
    }

    fn entry(enqueued_at: u64, priority: i32) -> QueueEntry {
        QueueEntry {
            v: 1,
            enqueued_at,
            priority,
            paused: false,
            from_wave: 1,
            labels: vec![],
        }
    }

    #[test]
    fn slug_and_dir_validation() {
        for ok in ["epic-a", "v1.2_beta", "A9"] {
            assert!(valid_slug(ok), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a b", "epic\\1", "../x"] {
            assert!(!valid_slug(bad), "{bad}");
        }
        for ok in [".protoagent/changes", "changes", "./custom/waves"] {
            assert!(validate_relative_dir(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "   ",
            " changes",
            "changes ",
            ".",
            "./",
            "/tmp/waves",
            "../waves",
            "a/../b",
        ] {
            assert!(validate_relative_dir(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn title_strips_heading_and_leading_blanks() {
        assert_eq!(
            first_line_title("\n\n  ## feat(core): add queue  \nbody"),
            "feat(core): add queue"
        );
        assert_eq!(first_line_title("  \n\t "), "");
    }

    #[test]
    fn load_queue_orders_skips_drafts_and_isolates_bad_packs() {
        let root = temp_dir("load");
        let base = root.join("changes");
        for slug in ["draft", "broken", "p-late", "p-early", "urgent"] {
            std::fs::create_dir_all(base.join(slug)).expect("mkdir");
            std::fs::write(base.join(slug).join("wave-1.md"), "feat: one\n").expect("write");
        }
        std::fs::write(base.join("broken").join(QUEUE_FILE), "{not json").expect("write");
        write_queue_entry(&base.join("p-late"), &entry(200, 0)).expect("write");
        write_queue_entry(&base.join("p-early"), &entry(100, 0)).expect("write");
        write_queue_entry(&base.join("urgent"), &entry(300, -1)).expect("write");
        // Ignore non-canonical wave filenames like wave-0.md or wave-01.md.
        std::fs::write(base.join("urgent").join("wave-0.md"), "bad").expect("write");
        std::fs::write(base.join("urgent").join("wave-01.md"), "bad").expect("write");
        std::fs::write(base.join("urgent").join("wave-2.md"), "feat: two\n").expect("write");

        let (packs, warnings) = load_queue(&root, "changes");
        let slugs: Vec<&str> = packs.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(slugs, ["urgent", "p-early", "p-late"]);
        assert_eq!(
            packs[0].waves.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("broken"), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wave_progression_gates_sequentially_and_respects_from_and_paused() {
        let pack = QueuedPack {
            slug: "alpha".into(),
            dir: PathBuf::from("/tmp/alpha"),
            entry: QueueEntry {
                from_wave: 2,
                ..entry(10, 0)
            },
            waves: vec![
                (1, PathBuf::from("/tmp/alpha/wave-1.md")),
                (2, PathBuf::from("/tmp/alpha/wave-2.md")),
                (3, PathBuf::from("/tmp/alpha/wave-3.md")),
            ],
        };
        assert_eq!(
            next_ready_wave(&pack, &[]).map(|(n, _)| n),
            Some(2),
            "wave 1 skipped by from_wave"
        );
        let t2 = ticket_for("alpha", 2);
        let t3 = ticket_for("alpha", 3);
        for blocking in [
            RunState::Running,
            RunState::Paused,
            RunState::Failed,
            RunState::Aborted,
        ] {
            let runs = [make_run("r2", &t2, blocking)];
            assert_eq!(next_ready_wave(&pack, &runs), None, "{blocking:?}");
        }
        // Done beats Failed/Aborted if a wave was retried or had multiple runs.
        let runs = [
            make_run("r2a", &t2, RunState::Failed),
            make_run("r2b", &t2, RunState::Done),
        ];
        assert_eq!(next_ready_wave(&pack, &runs).map(|(n, _)| n), Some(3));
        assert_eq!(
            wave_statuses(&pack, &runs),
            [
                (1, WaveStatus::Skipped),
                (
                    2,
                    WaveStatus::Done {
                        run_id: "r2b".into()
                    }
                ),
                (3, WaveStatus::Pending),
            ]
        );
        let done_all = [
            make_run("r2", &t2, RunState::Done),
            make_run("r3", &t3, RunState::Done),
        ];
        assert_eq!(next_ready_wave(&pack, &done_all), None);
        let mut paused = pack;
        paused.entry.paused = true;
        assert_eq!(next_ready_wave(&paused, &[]), None);
    }

    #[test]
    fn read_queue_entry_rejects_unsupported_version() {
        let root = temp_dir("version");
        let base = root.join("changes");
        let pack = base.join("v2");
        std::fs::create_dir_all(&pack).expect("mkdir");
        std::fs::write(pack.join(QUEUE_FILE), r#"{"v":2,"enqueued_at":1}"#).expect("write");
        let err = read_queue_entry(&pack, &base).expect_err("unsupported version");
        assert!(
            err.to_string().contains("unsupported queue version 2"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wave_statuses_picks_latest_run_deterministically() {
        let pack = QueuedPack {
            slug: "alpha".into(),
            dir: PathBuf::from("/tmp/alpha"),
            entry: entry(10, 0),
            waves: vec![(1, PathBuf::from("/tmp/alpha/wave-1.md"))],
        };
        let t1 = ticket_for("alpha", 1);
        let mut older = make_run("r-a", &t1, RunState::Done);
        older.created_at = "2026-12-01T00:00:00Z".into();
        let mut newer = make_run("r-b", &t1, RunState::Done);
        newer.created_at = "2026-12-02T00:00:00Z".into();
        let mut tie = make_run("r-c", &t1, RunState::Done);
        tie.created_at = "2026-12-02T00:00:00Z".into();

        let expected = [(
            1,
            WaveStatus::Done {
                run_id: "r-c".into(),
            },
        )];
        assert_eq!(
            wave_statuses(&pack, &[older.clone(), newer.clone(), tie.clone()]),
            expected
        );
        assert_eq!(wave_statuses(&pack, &[tie, older, newer]), expected);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_waves_dir_rejects_symlink_outside_workdir() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("dir-escape");
        let wd = root.join("proj");
        let outside = root.join("outside");
        std::fs::create_dir_all(&wd).expect("mkdir");
        std::fs::create_dir_all(&outside).expect("mkdir");
        std::fs::write(outside.join(QUEUE_FILE), r#"{"enqueued_at":1}"#).expect("write");
        symlink(&outside, wd.join("changes")).expect("symlink");

        let err = resolve_waves_dir(&wd, "changes").expect_err("escape");
        assert!(err.to_string().contains("escapes project root"), "{err}");

        let (packs, warnings) = load_queue(&wd, "changes");
        assert!(packs.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("escapes project root"), "{warnings:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_and_size_limit_are_rejected() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("symlink");
        let base = root.join("changes");
        let outside = root.join("secret.txt");
        let esc_queue = root.join("outside-queue.json");
        std::fs::write(&outside, "secret").expect("write");
        std::fs::write(&esc_queue, r#"{"enqueued_at":1}"#).expect("write");

        let pack_q = base.join("escape-q");
        std::fs::create_dir_all(&pack_q).expect("mkdir");
        symlink(&esc_queue, pack_q.join(QUEUE_FILE)).expect("symlink");

        let pack_w = base.join("escape-w");
        std::fs::create_dir_all(&pack_w).expect("mkdir");
        write_queue_entry(&pack_w, &entry(1, 0)).expect("write");
        symlink(&outside, pack_w.join("wave-1.md")).expect("symlink");

        let (packs, warnings) = load_queue(&root, "changes");
        assert!(packs.is_empty(), "{packs:?}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings.iter().all(|w| w.contains("escapes")),
            "{warnings:?}"
        );

        let big = base.join("big.md");
        std::fs::write(&big, vec![b'a'; (MAX_TASK_BYTES + 1) as usize]).expect("write");
        let err = read_bounded_string(&big, &base, MAX_TASK_BYTES).expect_err("too large");
        assert!(err.to_string().contains("exceeds maximum size"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wave_status_marks_running_waves_waiting_on_permission_or_gate() {
        use crate::pipeline::{StepRun, StepState};

        let pack = QueuedPack {
            slug: "core-phase1".into(),
            dir: PathBuf::from("/tmp/pack"),
            entry: entry(1, 0),
            waves: vec![
                (1, PathBuf::from("/tmp/pack/wave-1.md")),
                (2, PathBuf::from("/tmp/pack/wave-2.md")),
            ],
        };
        let step = |state: StepState, waiting_since: &str| StepRun {
            state,
            waiting_since: waiting_since.into(),
            ..StepRun::default()
        };

        let mut waiting_perm = make_run("r1", &ticket_for("core-phase1", 1), RunState::Running);
        waiting_perm.steps = vec![step(
            StepState::Running {
                assignment: "a1".into(),
                since: "2027-01-02T07:53:46Z".into(),
            },
            "2027-01-02T07:54:20Z",
        )];
        let statuses = wave_statuses(&pack, &[waiting_perm.clone()]);
        assert_eq!(
            statuses[0],
            (
                1,
                WaveStatus::Running {
                    run_id: "r1".into(),
                    waiting: true,
                }
            )
        );
        let j = serde_json::to_value(&statuses[0].1).expect("serialize WaveStatus");
        assert_eq!(j["state"], "running");
        assert_eq!(j["waiting"], true);
        assert_eq!(next_ready_wave(&pack, &[waiting_perm]), None);

        let mut waiting_gate = make_run("r1", &ticket_for("core-phase1", 1), RunState::Running);
        waiting_gate.steps = vec![step(
            StepState::Gate {
                since: "2027-01-02T08:00:00Z".into(),
            },
            "",
        )];
        assert_eq!(
            wave_statuses(&pack, &[waiting_gate])[0],
            (
                1,
                WaveStatus::Running {
                    run_id: "r1".into(),
                    waiting: true,
                }
            )
        );

        let mut active = make_run("r1", &ticket_for("core-phase1", 1), RunState::Running);
        active.steps = vec![
            step(
                StepState::Running {
                    assignment: "a1".into(),
                    since: "2027-01-02T08:00:00Z".into(),
                },
                "",
            ),
            step(
                StepState::Done {
                    assignment: Some("a0".into()),
                    ended_at: "2027-01-02T07:59:00Z".into(),
                },
                "2027-01-02T07:58:00Z",
            ),
        ];
        let active_st = wave_statuses(&pack, &[active]);
        assert_eq!(
            active_st[0],
            (
                1,
                WaveStatus::Running {
                    run_id: "r1".into(),
                    waiting: false,
                }
            )
        );
        let j = serde_json::to_value(&active_st[0].1).expect("serialize WaveStatus");
        assert_eq!(j["state"], "running");
        assert!(j.get("waiting").is_none(), "omitted when false: {j}");
    }
}
