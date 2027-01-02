//! Results of `cacheable` steps kept across runs: `<project>/.protoagent/step-cache.json`. A step
//! that passed is not run again on the same tree, base, spec, script, role and profile. Only the
//! daemon's engine thread reads and writes the file.

use super::spec::{find_role, StepKind};
use super::trust::{Trusted, TrustedRole};
use super::verdict::Verdict;
use super::Run;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Entries kept; the least recently used one goes first.
pub const MAX_CACHE_ENTRIES: usize = 512;

/// The cache file, relative to the project directory.
pub(crate) const CACHE_FILE: &str = ".protoagent/step-cache.json";

/// 128-bit FNV-1a in hex: stable across Rust releases, unlike `DefaultHasher`.
pub(crate) fn stable_hash(data: &[u8]) -> String {
    let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for b in data {
        h = (h ^ u128::from(*b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{h:032x}")
}

/// What decides the outcome of a step. Fields that only place the step in its pipeline
/// (`on_fail`, `max_attempts`, `requires`, `timeout`, `parallel`, `join`) are left out, so two
/// pipelines with the same check share its result.
#[derive(Serialize)]
struct KeyInput<'a> {
    id: &'a str,
    kind: &'a StepKind,
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_intent: Option<crate::acp::ModelIntent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<crate::acp::EffortTier>,
    verdict: bool,
    headless: bool,
    sandbox: Option<bool>,
    /// left out when None: the keys of local steps stay as they were
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<&'a str>,
    role: Option<TrustedRole>,
    scripts: BTreeMap<String, &'a str>,
    profiles: BTreeMap<&'a str, Option<&'a str>>,
    tree: &'a str,
    base: &'a str,
}

/// Identity of a step's work: equal keys mean the step would do the same again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey(String);

impl CacheKey {
    /// The key of `run`'s step `step`, with scripts and profiles from `snap`. None when the work
    /// cannot be identified: a gate, no tree fingerprint, an unknown role, an unreadable script.
    pub fn new(run: &Run, step: usize, snap: &Trusted) -> Option<Self> {
        if run.tree.is_empty() {
            return None;
        }
        let s = run.pipeline.steps.get(step)?;
        // the roles the run executes, not the current `roles.json`
        let role = match &s.kind {
            StepKind::Role { role } => Some(find_role(&run.roles, role)?),
            _ => None,
        };
        let (scripts, profiles) = match &s.kind {
            StepKind::Gate { .. } => return None,
            StepKind::Run { run: cmd } => (snap.scripts_of(cmd)?, BTreeMap::new()),
            StepKind::Agent { agent, .. } => (BTreeMap::new(), snap.profiles_of(agent)),
            StepKind::Role { .. } => (BTreeMap::new(), snap.profiles_of(&role?.agent)),
        };
        let input = KeyInput {
            id: &s.id,
            kind: &s.kind,
            model: s.model.as_deref(),
            model_intent: s.model_intent,
            effort: s.effort,
            verdict: s.verdict,
            headless: s.headless,
            sandbox: s.sandbox,
            node: s.node.as_deref(),
            role: role.map(TrustedRole::from),
            scripts,
            profiles,
            tree: &run.tree,
            base: &run.base,
        };
        let json = serde_json::to_vec(&input).ok()?;
        Some(Self(stable_hash(&json)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A step that passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: String,
    /// the run that did the work
    pub run_id: String,
    pub step_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// what the pass could not verify: a reused pass must not look better than it was
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified: Vec<String>,
    /// RFC 3339
    pub recorded_at: String,
}

/// The cache of one project, least recently used entry first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepCache {
    #[serde(default)]
    entries: Vec<CacheEntry>,
}

impl StepCache {
    fn path(workdir: &Path) -> PathBuf {
        workdir.join(CACHE_FILE)
    }

    /// A missing or damaged file gives an empty cache: the steps then simply run.
    pub fn load(workdir: &Path) -> Self {
        std::fs::read(Self::path(workdir))
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, workdir: &Path) -> Result<()> {
        let path = Self::path(workdir);
        crate::paths::atomic_write(&path, &serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("write {}", path.display()))
    }

    /// The entry of `key`, which becomes the most recently used one.
    pub fn get(&mut self, key: &CacheKey) -> Option<&CacheEntry> {
        let i = self.entries.iter().position(|e| e.key == key.0)?;
        let entry = self.entries.remove(i);
        self.entries.push(entry);
        self.entries.last()
    }

    /// Adds `entry` in place of one with the same key and drops the oldest over the limit.
    pub fn insert(&mut self, entry: CacheEntry) {
        self.entries.retain(|e| e.key != entry.key);
        self.entries.push(entry);
        let over = self.entries.len().saturating_sub(MAX_CACHE_ENTRIES);
        self.entries.drain(..over);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(steps: &str) -> Run {
        serde_json::from_str(&format!(
            r#"{{"v": 1, "id": "r1",
              "pipeline": {{"name": "p", "step": [{steps}]}},
              "roles": [{{"id": "rev", "name": "reviewer", "agent": "claude", "prompt": "review"}}],
              "workdir": "/p", "base": "b1", "tree": "t1", "state": "running", "cursor": 0,
              "steps": [{{"attempt": 0, "state": "pending"}}],
              "history": [], "created_at": "2026-12-28T10:00:00Z"}}"#
        ))
        .expect("run")
    }

    fn snap(script: Option<&str>) -> Trusted {
        Trusted {
            path: "/p/.protoagent/pipelines/p.toml".into(),
            toml: String::new(),
            scripts: [(
                ".protoagent/steps/gate.sh".to_string(),
                script.map(str::to_owned),
            )]
            .into(),
            profiles: [(
                ".protoagent/agents.d/claude.toml".to_string(),
                Some("name = \"claude\"".to_string()),
            )]
            .into(),
            roles: BTreeMap::new(),
            holdouts: BTreeMap::new(),
        }
    }

    const GATE: &str = r#"{"id": "gate", "run": "sh .protoagent/steps/gate.sh"}"#;

    fn key(run: &Run, snap: &Trusted) -> CacheKey {
        CacheKey::new(run, 0, snap).expect("key")
    }

    fn entry(key: &str) -> CacheEntry {
        CacheEntry {
            key: key.into(),
            run_id: "r1".into(),
            step_id: "gate".into(),
            verdict: None,
            unverified: vec![],
            recorded_at: "2026-12-28T10:00:00Z".into(),
        }
    }

    #[test]
    fn key_changes_with_tree_base_and_script() {
        let (r, s) = (run(GATE), snap(Some("cargo test")));
        let k = key(&r, &s);
        assert_eq!(k, key(&r, &s), "deterministic");
        let mut other = r.clone();
        other.tree = "t2".into();
        assert_ne!(k, key(&other, &s), "tree");
        let mut other = r.clone();
        other.base = "b2".into();
        assert_ne!(k, key(&other, &s), "base");
        assert_ne!(k, key(&r, &snap(Some("true"))), "script");
        // what the run cannot identify is not cached
        assert_eq!(CacheKey::new(&r, 0, &snap(None)), None, "missing script");
        let mut other = r.clone();
        other.tree.clear();
        assert_eq!(CacheKey::new(&other, 0, &s), None, "no tree");
        let gate = run(r#"{"id": "ok", "gate": "Ship?"}"#);
        assert_eq!(CacheKey::new(&gate, 0, &s), None, "human gate");
    }

    #[test]
    fn key_ignores_the_run_and_the_place_in_the_pipeline() {
        let (r, s) = (run(GATE), snap(Some("cargo test")));
        let mut other = r.clone();
        other.id = "r2".into();
        other.pipeline.name = "pr-merge".into();
        other.pipeline.steps[0].on_fail = Some("code".into());
        other.pipeline.steps[0].max_attempts = Some(3);
        other.pipeline.steps[0].timeout = Some(std::time::Duration::from_secs(60));
        assert_eq!(key(&r, &s), key(&other, &s));
    }

    #[test]
    fn key_changes_with_model_args_role_and_profile() {
        let s = snap(None);
        let r = run(r#"{"id": "a", "agent": "claude", "model": "opus", "args": ["-x"]}"#);
        let k = key(&r, &s);
        let mut other = r.clone();
        other.pipeline.steps[0].model = Some("haiku".into());
        assert_ne!(k, key(&other, &s), "model");
        let args = run(r#"{"id": "a", "agent": "claude", "model": "opus", "args": ["-y"]}"#);
        assert_ne!(k, key(&args, &s), "args");
        let mut edited = s.clone();
        edited.profiles.insert(
            ".protoagent/agents.d/claude.toml".into(),
            Some("name = \"claude\"\nlaunch = \"x\"".into()),
        );
        assert_ne!(k, key(&r, &edited), "profile");
        let mut unrelated = s.clone();
        unrelated.profiles.insert(
            ".protoagent/agents.d/codex.toml".into(),
            Some("name = \"codex\"".into()),
        );
        assert_eq!(k, key(&r, &unrelated), "another agent's profile");

        let r = run(r#"{"id": "a", "role": "reviewer"}"#);
        let k = key(&r, &s);
        let mut other = r.clone();
        other.roles[0].star = true;
        assert_eq!(k, key(&other, &s), "a UI-only role field");
        other.roles[0].prompt = "review harder".into();
        assert_ne!(k, key(&other, &s), "role");
    }

    #[test]
    fn evicts_the_least_recently_used_past_the_limit() {
        let mut c = StepCache::default();
        for i in 0..MAX_CACHE_ENTRIES {
            c.insert(entry(&format!("k{i}")));
        }
        assert!(c.get(&CacheKey("k0".into())).is_some());
        c.insert(entry("new"));
        assert_eq!(c.entries.len(), MAX_CACHE_ENTRIES);
        assert!(c.get(&CacheKey("k0".into())).is_some(), "used recently");
        assert!(c.get(&CacheKey("k1".into())).is_none(), "the oldest");
        c.insert(entry("new"));
        assert_eq!(c.entries.len(), MAX_CACHE_ENTRIES, "replaced, not added");
    }

    #[test]
    fn a_missing_or_damaged_file_is_an_empty_cache() {
        let d = std::env::temp_dir().join(format!("pa-step-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(StepCache::load(&d), StepCache::default());
        let mut c = StepCache::default();
        c.insert(entry("k"));
        c.save(&d).expect("save");
        assert_eq!(StepCache::load(&d), c);
        std::fs::write(StepCache::path(&d), "{\"entries\": [{\"ke").expect("damage");
        assert_eq!(StepCache::load(&d), StepCache::default());
        c.save(&d).expect("save over a damaged file");
        assert_eq!(StepCache::load(&d), c);
        let _ = std::fs::remove_dir_all(&d);
    }
}
