//! Short-lived in-process cache for user-home (`~`) skill and hook scans.

use super::scan::{scan_user_hooks, scan_user_skills};
use super::{HookEntry, SkillEntry};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// TTL for cached user-home (`~`) skill and hook scans during `ProjectSnapshot` refreshes.
const USER_CACHE_TTL: Duration = Duration::from_secs(5);
/// Maximum number of distinct `user_home` entries retained in each user-home scan cache.
pub(super) const USER_CACHE_MAX: usize = 16;

/// Directories relative to `user_home` whose metadata invalidates cached user skills/commands/agents.
const USER_SKILL_DIRS: [&str; 6] = [
    ".claude/skills",
    ".claude/commands",
    ".claude/agents",
    ".gemini/antigravity-cli/skills",
    ".gemini/antigravity-cli/builtin/skills",
    ".codex/skills",
];

/// Files relative to `user_home` whose metadata invalidates cached user hooks.
const USER_HOOK_FILES: [&str; 3] = [
    ".claude/settings.json",
    ".gemini/antigravity-cli/settings.json",
    ".codex/config.toml",
];

type PathSig = Option<(SystemTime, u64)>;

pub(super) struct UserCacheEntry<const N: usize, T> {
    sigs: [PathSig; N],
    cached_at: Instant,
    value: T,
}

pub(super) struct UserScanCache<const N: usize, T> {
    pub(super) inner: Mutex<Option<BTreeMap<PathBuf, UserCacheEntry<N, T>>>>,
}

impl<const N: usize, T: Clone> UserScanCache<N, T> {
    pub(super) const fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    pub(super) fn get_or_scan(
        &self,
        home: &Path,
        rels: &[&str; N],
        ttl: Duration,
        max_entries: usize,
        scan: impl FnOnce(&Path) -> T,
    ) -> T {
        let sigs = path_sigs(home, rels);
        let now = Instant::now();
        {
            let guard = self.inner.lock().unwrap();
            if let Some(map) = guard.as_ref() {
                if let Some(entry) = map.get(home) {
                    if entry.sigs == sigs && now.saturating_duration_since(entry.cached_at) < ttl {
                        return entry.value.clone();
                    }
                }
            }
        }
        // Release the cache mutex before walking the filesystem.
        let value = scan(home);
        let inserted_at = Instant::now();
        let mut guard = self.inner.lock().unwrap();
        let map = guard.get_or_insert_with(BTreeMap::new);
        map.retain(|_, entry| inserted_at.saturating_duration_since(entry.cached_at) < ttl);
        if max_entries == 0 {
            return value;
        }
        while map.len() >= max_entries && !map.contains_key(home) {
            let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.cached_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest_key);
        }
        map.insert(
            home.to_path_buf(),
            UserCacheEntry {
                sigs,
                cached_at: inserted_at,
                value: value.clone(),
            },
        );
        value
    }
}

fn path_sigs<const N: usize>(home: &Path, rels: &[&str; N]) -> [PathSig; N] {
    std::array::from_fn(|i| {
        let meta = std::fs::metadata(home.join(rels[i])).ok()?;
        let modified = meta.modified().ok()?;
        Some((modified, meta.len()))
    })
}

pub(super) fn cached_user_skills(home: &Path) -> Vec<SkillEntry> {
    static CACHE: UserScanCache<{ USER_SKILL_DIRS.len() }, Vec<SkillEntry>> = UserScanCache::new();
    CACHE.get_or_scan(
        home,
        &USER_SKILL_DIRS,
        USER_CACHE_TTL,
        USER_CACHE_MAX,
        |home| {
            let mut seen = BTreeMap::new();
            scan_user_skills(home, &mut seen);
            seen.into_values().collect()
        },
    )
}

pub(super) fn cached_user_hooks(home: &Path) -> Vec<HookEntry> {
    static CACHE: UserScanCache<{ USER_HOOK_FILES.len() }, Vec<HookEntry>> = UserScanCache::new();
    CACHE.get_or_scan(
        home,
        &USER_HOOK_FILES,
        USER_CACHE_TTL,
        USER_CACHE_MAX,
        |home| {
            let mut out = Vec::new();
            scan_user_hooks(home, &mut out);
            out
        },
    )
}
