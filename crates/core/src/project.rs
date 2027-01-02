//! What clients show of projects, read on the machine that holds them. The daemon answers
//! `Request::Projects` / `Request::Project` / `Request::Assignments` with these, so a client never opens
//! `~/.protoagent` or `<project>/.protoagent` itself and a remote node looks the same.

use crate::profiles::Profile;
use crate::roles::Role;
use crate::store::{project_exists, Assignment, ProjectInfo, Store};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A card on Home: General first, then the recent projects whose folders still exist.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub general: bool,
    /// RFC3339; empty for General
    #[serde(default)]
    pub last_opened: String,
    /// in store order
    #[serde(default)]
    pub assignments: Vec<Assignment>,
    /// total on-disk bytes for this project's sessions (store data + client storage)
    #[serde(default)]
    pub disk_bytes: u64,
    /// project has `.protoagent/roles.json`, `agents.d/*.toml`, or `pipelines/*.toml`
    #[serde(default)]
    pub has_config: bool,
    /// project has `.env.proto` with at least one non-empty `KEY=VALUE` token
    #[serde(default)]
    pub has_tokens: bool,
}

/// An artifact of one assignment, ready to show (newest first per assignment).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectArtifact {
    pub assign: String,
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub count: u32,
    /// the session opened this PR itself
    #[serde(default)]
    pub created: bool,
    /// the transcript proves it: GitHub's "not found" means no access, not junk
    #[serde(default)]
    pub proven: bool,
}

/// A slash command, skill, or custom agent discovered from `.claude/` (project or user).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCommand {
    pub name: String,
    /// `"command"`, `"skill"`, or `"agent"`.
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
}

/// One project as its files say.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectSnapshot {
    /// canonical path, the key clients use
    pub path: String,
    pub info: ProjectInfo,
    pub assignments: Vec<Assignment>,
    #[serde(default)]
    pub artifacts: Vec<ProjectArtifact>,
    /// peak memory (KB) over the finished runs, by assignment id
    #[serde(default)]
    pub peaks: HashMap<String, u64>,
    /// CPU (ms) of the finished runs, by assignment id
    #[serde(default)]
    pub cpu_hist: HashMap<String, u64>,
    /// bytes on disk: logs, artifacts, stats, JSON — by assignment id
    #[serde(default)]
    pub data_bytes: HashMap<String, u64>,
    /// client-specific storage locations and sizes on disk, by assignment id
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub storage: HashMap<String, Vec<protoagent_protocol::StorageEntry>>,
    /// global profiles with the project's overrides
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub roles: Vec<Role>,
    /// the checked-out branch of each session without a recorded one, read by the node's `git`
    #[serde(default)]
    pub branches: HashMap<String, String>,
    /// the folder is inside a git work tree (a role may then start in its own worktree)
    #[serde(default)]
    pub git: bool,
    /// pipeline runs of the project, newest first
    #[serde(default)]
    pub runs: Vec<crate::pipeline::Run>,
    /// `.protoagent/pipelines/*.toml` by file stem; `Err` holds why the file was rejected
    #[serde(default)]
    pub pipelines: Vec<(String, Result<crate::pipeline::Pipeline, String>)>,
    /// modification time (ms) of the `pipelines` files as they were read, by file stem
    #[serde(default)]
    pub pipeline_mtimes: HashMap<String, i64>,
    /// conversation titles of the sessions, by agent session id; read by the node from its
    /// agent stores (a remote client cannot read them)
    #[serde(default)]
    pub titles: HashMap<String, String>,
    /// user turn counts of the sessions, by agent session id
    #[serde(default)]
    pub turns: HashMap<String, u32>,
    /// the sessions' summaries (`summary.rs`), by assignment id
    #[serde(default)]
    pub summaries: HashMap<String, crate::summary::Summary>,
    /// what the headless steps of `runs` reported at their end, by assignment id
    #[serde(default)]
    pub step_results: HashMap<String, crate::pipeline::StepResult>,
    /// slash commands, skills, and custom agents discovered from `.claude/` (project + user)
    #[serde(default)]
    pub commands: Vec<ProjectCommand>,
    /// structured project/user agent config, multi-file skill bundles, hooks, MCP, integrations, and cross-refs
    #[serde(default)]
    pub config: crate::project_config::ProjectConfig,
}

/// Canonical path of General (the same project key as `validate_workdir` gives).
pub fn general_path(home: &Path) -> String {
    let d = crate::store::general_dir(home);
    std::fs::canonicalize(&d)
        .unwrap_or(d)
        .to_string_lossy()
        .to_string()
}

/// Shared TTL cache for measured client-side storage entries across `summaries()` and
/// `snapshot()`. `on_entries` runs while the cache lock is held for cache hits and must not
/// re-enter this cache or take other locks.
fn with_cached_storage(
    profiles: &[Profile],
    assignments: &[Assignment],
    mut on_entries: impl FnMut(&Assignment, &[protoagent_protocol::StorageEntry]),
) {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type Key = (String, String, String);
    type CacheMap = HashMap<Key, (Instant, Vec<protoagent_protocol::StorageEntry>)>;
    static CACHE: OnceLock<Mutex<CacheMap>> = OnceLock::new();
    const TTL: Duration = Duration::from_secs(30);
    const IDLE_EVICT: Duration = Duration::from_secs(300);

    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let now = Instant::now();
    let mut misses: Vec<(Key, &Assignment)> = Vec::new();

    {
        let mut map = cache.lock().unwrap();
        map.retain(|_, (ts, _)| now.duration_since(*ts) <= IDLE_EVICT);
        for a in assignments {
            if a.agent_session_id.is_empty() {
                continue;
            }
            let cwd = a.cwd();
            let key = (a.agent.clone(), cwd.to_string(), a.agent_session_id.clone());
            if let Some((ts, entries)) = map.get(&key) {
                if now.duration_since(*ts) <= TTL {
                    on_entries(a, entries);
                    continue;
                }
            }
            misses.push((key, a));
        }
    }

    if misses.is_empty() {
        return;
    }

    let mut measured: HashMap<Key, Vec<protoagent_protocol::StorageEntry>> =
        HashMap::with_capacity(misses.len());
    for (key, a) in misses {
        let entries = measured.entry(key.clone()).or_insert_with(|| {
            let profile = profiles.iter().find(|p| p.name == a.agent);
            let kind = profile
                .map(crate::agent::for_profile)
                .unwrap_or_else(|| crate::agent::AgentKind::from_name(&a.agent));
            let ctx = crate::storage::SessionStorageCtx {
                cwd: &key.1,
                agent_session_id: &a.agent_session_id,
                detect_dir: profile.map_or("", |p| p.detect.dir.as_str()),
                detect_db: profile.map_or("", |p| p.detect.db.as_str()),
            };
            crate::storage::measure(kind, &ctx)
        });
        on_entries(a, entries);
    }

    let mut map = cache.lock().unwrap();
    let done = Instant::now();
    for (key, entries) in measured {
        map.insert(key, (done, entries));
    }
}

fn cached_client_storage_bytes(profiles: &[Profile], assignments: &[Assignment]) -> u64 {
    let mut total = 0u64;
    with_cached_storage(profiles, assignments, |_, entries| {
        total += entries.iter().map(|e| e.bytes).sum::<u64>();
    });
    total
}

fn project_disk_bytes(store: &Store, profiles: &[Profile], assignments: &[Assignment]) -> u64 {
    let store_bytes: u64 = assignments.iter().map(|a| store.data_bytes(&a.id)).sum();
    store_bytes + cached_client_storage_bytes(profiles, assignments)
}

fn has_toml_in(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("toml"))
    })
}

fn project_config_flags(workdir: &Path) -> (bool, bool) {
    let pa = workdir.join(".protoagent");
    let has_config = pa.join("roles.json").is_file()
        || has_toml_in(&pa.join("agents.d"))
        || has_toml_in(&pa.join("pipelines"));
    let has_tokens = std::fs::read_to_string(workdir.join(crate::linear::ENV_FILE))
        .ok()
        .is_some_and(|txt| {
            txt.lines().any(|line| {
                let t = line.trim();
                !t.is_empty()
                    && !t.starts_with('#')
                    && t.split_once('=').is_some_and(|(k, v)| {
                        !k.trim().is_empty()
                            && !v.trim().trim_matches('"').trim_matches('\'').is_empty()
                    })
            })
        });
    (has_config, has_tokens)
}

/// General + recent projects of `home` with their assignments (the folders are the source
/// of truth).
pub fn summaries(home: &Path) -> Vec<ProjectSummary> {
    let general = general_path(home);
    let profiles = crate::profiles::load_all(home, None).0;
    let mut out = Vec::new();
    if let Ok(g) = crate::store::general_store(home) {
        let assignments = g.list().unwrap_or_default();
        let disk_bytes = project_disk_bytes(&g, &profiles, &assignments);
        let (has_config, has_tokens) = project_config_flags(Path::new(&general));
        out.push(ProjectSummary {
            path: general.clone(),
            name: "General".into(),
            description: "default workspace — ask anything, no project folder required".into(),
            general: true,
            last_opened: String::new(),
            assignments,
            disk_bytes,
            has_config,
            has_tokens,
        });
    }
    for e in crate::store::recent_load(home).projects {
        // the folder was removed or renamed: do not resurrect it (Store::open_in would create it)
        if e.path == general || !project_exists(&e.path) {
            continue;
        }
        let store = Store::open_readonly(home, &e.path);
        let assignments = store.list().unwrap_or_default();
        let disk_bytes = project_disk_bytes(&store, &profiles, &assignments);
        let (has_config, has_tokens) = project_config_flags(Path::new(&e.path));
        out.push(ProjectSummary {
            assignments,
            path: e.path,
            name: e.name,
            description: e.description,
            general: false,
            last_opened: e.last_opened,
            disk_bytes,
            has_config,
            has_tokens,
        });
    }
    out
}

/// Reads one project of `home`. `open`: the user opens it — it goes to the top of the recents.
pub fn snapshot(home: &Path, path: &str, open: bool) -> Result<ProjectSnapshot> {
    snapshot_with_jobs(home, path, open, false).map(|(snap, _)| snap)
}

/// Reads one project snapshot and, when `summarize` is true, derives due summary jobs from the
/// already-loaded assignments, profiles, and summaries without re-reading the project from disk.
pub fn snapshot_with_jobs(
    home: &Path,
    path: &str,
    open: bool,
    summarize: bool,
) -> Result<(ProjectSnapshot, Vec<crate::summary::Job>)> {
    let general = path == general_path(home);
    let (abs, info) = open_project(home, path)?;
    if open && !general {
        crate::store::recent_add(home, &abs, &info)?;
    }
    let store = Store::open_in(home, &abs)?;
    let assignments = store.list()?;
    let profiles = crate::profiles::load_all(home, Some(&store.workdir)).0;
    let (artifacts, peaks, cpu_hist) = collect_extras(&store, &assignments, &profiles);
    let data_bytes = assignments
        .iter()
        .map(|a| (a.id.clone(), store.data_bytes(&a.id)))
        .collect();
    let storage = collect_storage(&profiles, &assignments);
    let roles = crate::roles::load(&abs);
    let summaries: HashMap<String, crate::summary::Summary> = (assignments.iter())
        .filter_map(|a| Some((a.id.clone(), crate::summary::load(Path::new(&abs), &a.id)?)))
        .collect();
    let jobs = if summarize {
        summary_jobs_from(&store.workdir, &assignments, &profiles, &summaries)
    } else {
        Vec::new()
    };
    let (titles, turns) = titles_and_turns(&profiles, &assignments);
    let runs = shown_runs(crate::pipeline::run::list(Path::new(&abs)), &assignments);
    let pipeline_mtimes = crate::pipeline::mtimes(Path::new(&abs));
    let pipelines: Vec<(String, Result<crate::pipeline::Pipeline, String>)> =
        crate::pipeline::list_with_profiles(Path::new(&abs), &roles, &profiles)
            .into_iter()
            .map(|(name, p)| (name, p.map_err(|e| e.to_string())))
            .collect();
    let config = crate::project_config::scan(Path::new(&abs), &roles, &pipelines);
    let snap = ProjectSnapshot {
        titles,
        turns,
        summaries,
        profiles,
        step_results: crate::pipeline::step_results(home, &runs),
        commands: scan_claude_context(Path::new(&abs)),
        config,
        runs,
        pipelines,
        pipeline_mtimes,
        roles,
        branches: live_branches(&assignments),
        git: in_git_tree(Path::new(&abs)),
        path: abs,
        info,
        assignments,
        artifacts,
        peaks,
        cpu_hist,
        data_bytes,
        storage,
    };
    Ok((snap, jobs))
}

fn collect_storage(
    profiles: &[Profile],
    assignments: &[Assignment],
) -> HashMap<String, Vec<protoagent_protocol::StorageEntry>> {
    let mut out = HashMap::new();
    with_cached_storage(profiles, assignments, |a, entries| {
        if !entries.is_empty() {
            out.insert(a.id.clone(), entries.to_vec());
        }
    });
    out
}

/// Scan `.claude/{commands,skills,agents}`, `.agent/skills`, and user-level `~/.claude/` +
/// `~/.gemini/antigravity-cli/skills` for pre-launch slash-command, skill, and agent hints.
/// Cached briefly by directory mtimes to avoid repeated walks on rapid snapshot refreshes.
pub fn scan_claude_context(project_dir: &Path) -> Vec<ProjectCommand> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant, SystemTime};

    type CacheEntry = (Vec<Option<SystemTime>>, Vec<ProjectCommand>, Instant);
    const CLAUDE_CTX_CACHE_MAX: usize = 64;
    const CLAUDE_CTX_CACHE_TTL: Duration = Duration::from_secs(5);
    static CACHE: OnceLock<Mutex<HashMap<Vec<PathBuf>, CacheEntry>>> = OnceLock::new();

    let mut dirs = vec![project_dir.join(".claude"), project_dir.join(".agent")];
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let home_p = PathBuf::from(home);
        for extra in [
            home_p.join(".claude"),
            home_p.join(".gemini").join("antigravity-cli"),
        ] {
            if !dirs.contains(&extra) {
                dirs.push(extra);
            }
        }
    }
    let mtimes: Vec<Option<SystemTime>> = dirs
        .iter()
        .flat_map(|root| {
            [
                root.clone(),
                root.join("commands"),
                root.join("skills"),
                root.join("agents"),
            ]
        })
        .map(|p| std::fs::metadata(p).ok().and_then(|m| m.modified().ok()))
        .collect();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let map = cache.lock().unwrap();
        if let Some((cached_mtimes, commands, at)) = map.get(&dirs) {
            if at.elapsed() < CLAUDE_CTX_CACHE_TTL && *cached_mtimes == mtimes {
                return commands.clone();
            }
        }
    }
    let commands = scan_claude_dirs(&dirs);
    {
        let mut map = cache.lock().unwrap();
        if map.len() >= CLAUDE_CTX_CACHE_MAX && !map.contains_key(&dirs) {
            map.retain(|_, (_, _, at)| at.elapsed() < CLAUDE_CTX_CACHE_TTL);
            if map.len() >= CLAUDE_CTX_CACHE_MAX {
                map.clear();
            }
        }
        map.insert(dirs, (mtimes, commands.clone(), Instant::now()));
    }
    commands
}

fn scan_claude_dirs(dirs: &[PathBuf]) -> Vec<ProjectCommand> {
    let mut seen: HashMap<(String, String), ProjectCommand> = HashMap::new();
    // Iterate project first so project definitions override user-level ones of the same (kind, name).
    for base in dirs {
        // commands/*.md
        if let Ok(entries) = std::fs::read_dir(base.join("commands")) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if stem.is_empty() {
                    continue;
                }
                let (description, allowed_tools) = read_frontmatter(&p);
                seen.entry(("command".into(), stem.to_string()))
                    .or_insert_with(|| ProjectCommand {
                        name: stem.to_string(),
                        kind: "command".into(),
                        description,
                        allowed_tools,
                    });
            }
        }
        // skills/*/SKILL.md
        if let Ok(entries) = std::fs::read_dir(base.join("skills")) {
            for e in entries.flatten() {
                let p = e.path().join("SKILL.md");
                if !p.is_file() {
                    continue;
                }
                let Some(name) = e.file_name().to_str().map(String::from) else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                let (description, allowed_tools) = read_frontmatter(&p);
                seen.entry(("skill".into(), name.clone()))
                    .or_insert_with(|| ProjectCommand {
                        name,
                        kind: "skill".into(),
                        description,
                        allowed_tools,
                    });
            }
        }
        // agents/*.md
        if let Ok(entries) = std::fs::read_dir(base.join("agents")) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if stem.is_empty() {
                    continue;
                }
                let (description, allowed_tools) = read_frontmatter(&p);
                seen.entry(("agent".into(), stem.to_string()))
                    .or_insert_with(|| ProjectCommand {
                        name: stem.to_string(),
                        kind: "agent".into(),
                        description,
                        allowed_tools,
                    });
            }
        }
    }
    let mut out: Vec<ProjectCommand> = seen.into_values().collect();
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Extract `description` and `allowed-tools` from a Markdown file's `---` YAML frontmatter.
fn read_frontmatter(path: &Path) -> (String, Vec<String>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (String::new(), Vec::new());
    };
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (String::new(), Vec::new());
    }
    let mut description = String::new();
    let mut allowed_tools = Vec::new();
    let mut in_tools_list = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if in_tools_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let v = item.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    allowed_tools.push(v.to_string());
                }
                continue;
            }
            in_tools_list = false;
        }
        if let Some(rest) = trimmed.strip_prefix("description:") {
            description = rest.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(rest) = trimmed.strip_prefix("allowed-tools:") {
            let val = rest.trim();
            if val.is_empty() {
                in_tools_list = true;
            } else {
                for part in val.trim_matches(['[', ']']).split(',') {
                    let v = part.trim().trim_matches(['"', '\'']);
                    if !v.is_empty() {
                        allowed_tools.push(v.to_string());
                    }
                }
            }
        }
    }
    (description, allowed_tools)
}

/// Finished runs of each pipeline a snapshot carries besides the live ones and those a session
/// still belongs to.
const FINISHED_RUNS: usize = 20;

/// The runs a snapshot sends (`runs` newest first): live ones, ones an assignment points at (the
/// project list groups those sessions under them), and the newest `FINISHED_RUNS` of the rest
/// per pipeline: the run page lists one pipeline's runs.
fn shown_runs(
    runs: Vec<crate::pipeline::Run>,
    assignments: &[Assignment],
) -> Vec<crate::pipeline::Run> {
    use crate::pipeline::RunState;
    let mut finished: HashMap<String, usize> = HashMap::new();
    runs.into_iter()
        .filter(|r| {
            matches!(r.state, RunState::Running | RunState::Paused)
                || assignments.iter().any(|a| a.run == r.id)
                || {
                    let n = finished.entry(r.pipeline.name.clone()).or_default();
                    *n += 1;
                    *n <= FINISHED_RUNS
                }
        })
        .collect()
}

/// Groups linked `(cwd, agent_session_id)` pairs by the profile that owns them so each
/// detection backend only inspects its own sessions (avoiding cross-profile Codex walks, etc.).
fn group_linked_by_profile<'a>(
    profiles: &'a [Profile],
    assignments: &'a [Assignment],
) -> Vec<(&'a Profile, Vec<(&'a str, &'a str)>)> {
    let mut by_name: HashMap<&str, usize> = HashMap::with_capacity(profiles.len());
    for (i, p) in profiles.iter().enumerate() {
        by_name.entry(p.name.as_str()).or_insert(i);
    }
    let mut buckets: Vec<Vec<(&str, &str)>> = vec![Vec::new(); profiles.len()];
    for a in assignments {
        if a.agent_session_id.is_empty() {
            continue;
        }
        let pair = (a.cwd(), a.agent_session_id.as_str());
        if let Some(&idx) = by_name.get(a.agent.as_str()) {
            if profiles[idx].detect.kind != crate::profiles::DetectKind::None {
                buckets[idx].push(pair);
            }
        } else if !a.agent.is_empty() {
            let kind = crate::agent::AgentKind::from_name(&a.agent);
            for (idx, p) in profiles.iter().enumerate() {
                if p.detect.kind != crate::profiles::DetectKind::None
                    && crate::agent::for_profile(p) == kind
                {
                    buckets[idx].push(pair);
                }
            }
        } else {
            for (idx, p) in profiles.iter().enumerate() {
                if p.detect.kind != crate::profiles::DetectKind::None {
                    buckets[idx].push(pair);
                }
            }
        }
    }
    profiles
        .iter()
        .zip(buckets)
        .filter(|(_, linked)| !linked.is_empty())
        .collect()
}

/// Conversation titles and user turn counts of `assignments`, keyed by agent session id.
fn titles_and_turns(
    profiles: &[Profile],
    assignments: &[Assignment],
) -> (HashMap<String, String>, HashMap<String, u32>) {
    let mut titles = HashMap::new();
    let mut turns = HashMap::new();
    for (p, linked) in group_linked_by_profile(profiles, assignments) {
        let (pt, pc) = crate::detect::session_titles_and_turns(p, &linked);
        titles.extend(pt);
        turns.extend(pc);
    }
    (titles, turns)
}

/// Conversation titles of the sessions in `assignments`, by agent session id. Looked up under
/// each assignment's `cwd()`: a session in a worktree keeps its transcript there.
#[cfg(test)]
fn titles(profiles: &[Profile], assignments: &[Assignment]) -> HashMap<String, String> {
    group_linked_by_profile(profiles, assignments)
        .into_iter()
        .flat_map(|(p, linked)| crate::detect::session_titles(p, &linked))
        .collect()
}

/// The project at `path` (General's store is created on first use): its absolute path and info.
fn open_project(home: &Path, path: &str) -> Result<(String, ProjectInfo)> {
    if path == general_path(home) {
        crate::store::general_store(home)?;
    }
    let abs = crate::store::validate_workdir(path)?
        .to_string_lossy()
        .to_string();
    let info = crate::store::project_load(&abs)?;
    Ok((abs, info))
}

/// The assignments of the project at `path`, as `snapshot` lists them, and nothing else.
pub fn assignments(home: &Path, path: &str) -> Result<Vec<Assignment>> {
    let (abs, _) = open_project(home, path)?;
    Store::open_in(home, &abs)?.list()
}

/// The checked-out branch of every session without a recorded one; one `git` per folder.
/// `.git` (a dir, or a file in a worktree) here or in a parent: what `git rev-parse` finds.
fn in_git_tree(dir: &Path) -> bool {
    crate::github::git_dot(dir).is_some()
}

fn live_branches(assignments: &[Assignment]) -> HashMap<String, String> {
    let mut by_cwd: HashMap<&str, Option<String>> = HashMap::new();
    assignments
        .iter()
        .filter(|a| a.branch.is_empty())
        .filter_map(|a| {
            let b = by_cwd
                .entry(a.cwd())
                .or_insert_with(|| crate::github::branch_of(std::path::Path::new(a.cwd())));
            Some((a.id.clone(), b.clone()?))
        })
        .collect()
}

/// Path to an assignment's transcript file, if its agent family keeps one.
fn transcript_path_for(a: &Assignment, profile: Option<&Profile>) -> Option<std::path::PathBuf> {
    transcript_path_for_in(a, profile, "")
}

fn transcript_path_for_in(
    a: &Assignment,
    profile: Option<&Profile>,
    detect_dir: &str,
) -> Option<std::path::PathBuf> {
    if a.agent_session_id.is_empty() {
        return None;
    }
    if let Some(p) = profile {
        return crate::detect::transcript_path(p, a.cwd(), &a.agent_session_id);
    }
    let kind = crate::agent::AgentKind::from_name(&a.agent);
    crate::backend::backend(kind)
        .store()?
        .transcript_path_for_detect(detect_dir, "", a.cwd(), &a.agent_session_id)
}

/// Claude keeps the conversation under the agent's cwd: the worktree, not the workdir.
/// `detect_dir`: the agent profile's `detect.dir` template ("" = Claude's default folder).
#[cfg(test)]
fn transcript_path(a: &Assignment, detect_dir: &str) -> Option<std::path::PathBuf> {
    if a.agent_session_id.is_empty() {
        return None;
    }
    Some(crate::detect::claude_transcript(
        detect_dir,
        a.cwd(),
        &a.agent_session_id,
    ))
}

/// Artifacts from the transcript of `a`, re-read only when one of the files changes and then
/// only past what was read before; None = no transcript.
fn transcript_artifacts(
    a: &Assignment,
    profile: Option<&Profile>,
) -> Option<Vec<crate::extract::Artifact>> {
    let path = transcript_path_for(a, profile)?;
    let kind = profile.map_or_else(
        || crate::agent::AgentKind::from_name(&a.agent),
        crate::agent::for_profile,
    );
    cached_artifacts_for_kind_in(&path, kind, a.cwd())
}

/// A transcript `cached_artifacts` has not been asked for in this long is dropped when another
/// one is added: a long-lived daemon otherwise holds every session it ever showed, deleted ones
/// too. By idle time, not by count: a snapshot asks for every session of its project, so a
/// count below that would reparse them all on every snapshot.
const TRANSCRIPT_IDLE: std::time::Duration = std::time::Duration::from_secs(3600);

/// `transcript_artifacts` of the Claude transcript at `path`, cached per path.
pub fn cached_artifacts(path: &std::path::Path) -> Option<Vec<crate::extract::Artifact>> {
    cached_artifacts_for_kind(path, crate::agent::AgentKind::Claude)
}

/// `transcript_artifacts` of the transcript at `path` in `format`, cached per path.
pub fn cached_artifacts_for(
    path: &std::path::Path,
    format: crate::extract::TranscriptFormat,
) -> Option<Vec<crate::extract::Artifact>> {
    cached_artifacts_for_kind(path, format.into())
}

/// `transcript_artifacts` of the transcript at `path` dispatched through the backend
/// [`crate::backend::TranscriptAdapter`] for `kind`, cached per path. The daemon's watchdog
/// reads it too, to tell clients when a live session's artifacts change.
pub fn cached_artifacts_for_kind(
    path: &std::path::Path,
    kind: crate::agent::AgentKind,
) -> Option<Vec<crate::extract::Artifact>> {
    cached_artifacts_for_kind_in(path, kind, "")
}

/// Like [`cached_artifacts_for_kind`], with a session-level fallback `default_cwd` for
/// transcript formats that omit per-command working directories.
pub fn cached_artifacts_for_kind_in(
    path: &std::path::Path,
    kind: crate::agent::AgentKind,
    default_cwd: &str,
) -> Option<Vec<crate::extract::Artifact>> {
    use crate::extract::{Artifact, Transcript};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    let adapter = crate::backend::backend(kind).transcript()?;
    // (mtime, size) per file: an append in the same mtime tick still changes the size
    type Stamps = Vec<Option<(std::time::SystemTime, u64)>>;
    struct Entry {
        seen: Stamps,
        default_cwd: String,
        transcript: Transcript,
        arts: Vec<Artifact>,
        used: Instant,
    }
    type Cache = HashMap<(std::path::PathBuf, crate::agent::AgentKind), Arc<Mutex<Entry>>>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let files = adapter.artifact_watch_files(path);
    let stamps: Stamps = files
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok()?;
            Some((m.modified().ok()?, m.len()))
        })
        .collect();
    stamps.first().copied().flatten()?; // the main transcript comes first and is always there
    let key = (path.to_path_buf(), kind);
    let entry = {
        // hold the global map lock only for lookup/insert/eviction; disk IO and parsing run under
        // the per-path mutex so different sessions never block each other
        let mut cache = CACHE.lock().unwrap();
        let cache = cache.get_or_insert_with(HashMap::new);
        if !cache.contains_key(&key) {
            cache.retain(|_, e| {
                e.try_lock()
                    .map_or(true, |g| g.used.elapsed() < TRANSCRIPT_IDLE)
            });
        }
        Arc::clone(cache.entry(key).or_insert_with(|| {
            Arc::new(Mutex::new(Entry {
                seen: Stamps::new(),
                default_cwd: default_cwd.to_string(),
                transcript: Transcript::with_default_cwd(adapter, default_cwd),
                arts: Vec::new(),
                used: Instant::now(),
            }))
        }))
    };
    let mut e = entry.lock().unwrap();
    e.used = Instant::now();
    if !default_cwd.is_empty() && e.default_cwd != default_cwd {
        e.default_cwd = default_cwd.to_string();
        e.transcript = Transcript::with_default_cwd(adapter, default_cwd);
        e.seen.clear();
    }
    if e.seen != stamps {
        e.arts = e.transcript.update(path);
        e.seen = stamps;
    }
    Some(e.arts.clone())
}

fn summary_jobs_from(
    workdir: &Path,
    assignments: &[Assignment],
    profiles: &[Profile],
    summaries: &HashMap<String, crate::summary::Summary>,
) -> Vec<crate::summary::Job> {
    let mut by_name: HashMap<&str, &Profile> = HashMap::with_capacity(profiles.len());
    for p in profiles {
        by_name.entry(p.name.as_str()).or_insert(p);
    }
    let now = std::time::SystemTime::now();
    let mut jobs = Vec::new();
    for a in assignments {
        let profile = by_name.get(a.agent.as_str()).copied();
        let Some(transcript) = transcript_path_for(a, profile) else {
            continue;
        };
        let Some((stamp, modified)) = crate::summary::stamp_of(&transcript) else {
            continue;
        };
        let prev = summaries.get(&a.id);
        if crate::summary::due(prev, stamp, modified, now) {
            let kind = profile.map_or_else(
                || crate::agent::AgentKind::from_name(&a.agent),
                crate::agent::for_profile,
            );
            jobs.push(crate::summary::Job {
                workdir: workdir.to_path_buf(),
                id: a.id.clone(),
                transcript,
                kind,
            });
        }
    }
    jobs
}

/// The sessions of the project at `path` whose summary is due (`summary::due`): a transcript
/// that changed since its summary and has been quiet since.
pub fn summary_jobs(home: &Path, path: &str) -> Result<Vec<crate::summary::Job>> {
    let (abs, _) = open_project(home, path)?;
    let store = Store::open_in(home, &abs)?;
    let profiles = crate::profiles::load_all(home, Some(&store.workdir)).0;
    let now = std::time::SystemTime::now();
    let mut jobs = Vec::new();
    for a in store.list()? {
        let profile = profiles.iter().find(|p| p.name == a.agent);
        let Some(transcript) = transcript_path_for(&a, profile) else {
            continue;
        };
        let Some((stamp, modified)) = crate::summary::stamp_of(&transcript) else {
            continue;
        };
        let prev = crate::summary::load(&store.workdir, &a.id);
        if crate::summary::due(prev.as_ref(), stamp, modified, now) {
            let kind = profile.map_or_else(
                || crate::agent::AgentKind::from_name(&a.agent),
                crate::agent::for_profile,
            );
            jobs.push(crate::summary::Job {
                workdir: store.workdir.clone(),
                id: a.id,
                transcript,
                kind,
            });
        }
    }
    Ok(jobs)
}

/// The transcript file of assignment `key` of the project at `path`, and its agent family.
/// None when the agent keeps none or has no session yet.
pub fn transcript(
    home: &Path,
    path: &str,
    key: &str,
) -> Result<Option<(std::path::PathBuf, crate::agent::AgentKind)>> {
    let (abs, _) = open_project(home, path)?;
    let store = Store::open_in(home, &abs)?;
    let a = store.get(key)?;
    let profiles = crate::profiles::load_all(home, Some(&store.workdir)).0;
    let profile = profiles.iter().find(|p| p.name == a.agent);
    let kind = profile.map_or_else(
        || crate::agent::AgentKind::from_name(&a.agent),
        crate::agent::for_profile,
    );
    Ok(transcript_path_for(&a, profile).map(|p| (p, kind)))
}

/// The Activity feed of assignment `key` of the project at `path` (`activity::read_for`);
/// None while it has no transcript.
pub fn activity(home: &Path, path: &str, key: &str) -> Result<Option<crate::activity::Activity>> {
    Ok(transcript(home, path, key)?.and_then(|(p, kind)| cached_activity(&p, kind)))
}

/// `activity::read_for` of the transcript at `path`, incrementally updated when the main
/// transcript grows and refreshing only subagents when only their files or state change.
fn cached_activity(
    path: &std::path::Path,
    kind: crate::agent::AgentKind,
) -> Option<crate::activity::Activity> {
    use crate::activity::{Activity, ActivityStream};
    use crate::backend::ActivityInputs;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    // (mtime, size) of the main file and each subagent's: a subagent writes only its own
    type Stamps = Vec<Option<(std::time::SystemTime, u64)>>;
    struct Entry {
        seen: Stamps,
        subagents: Vec<(String, bool)>,
        stream: ActivityStream,
        feed: Option<Activity>,
        used: Instant,
    }
    type Cache = HashMap<(std::path::PathBuf, crate::agent::AgentKind), Arc<Mutex<Entry>>>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let inputs = crate::backend::backend(kind).transcript().map_or_else(
        || ActivityInputs {
            files: vec![path.to_path_buf()],
            ..Default::default()
        },
        |t| t.activity_inputs(path),
    );
    let stamps: Stamps = inputs
        .files
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok()?;
            Some((m.modified().ok()?, m.len()))
        })
        .collect();
    stamps[0]?; // the main transcript comes first and is always there
    let key = (path.to_path_buf(), kind);
    let entry = {
        // release the global map lock before reading/parsing the transcript
        let mut cache = CACHE.lock().unwrap();
        let cache = cache.get_or_insert_with(HashMap::new);
        if !cache.contains_key(&key) {
            cache.retain(|_, e| {
                e.try_lock()
                    .map_or(true, |g| g.used.elapsed() < TRANSCRIPT_IDLE)
            });
        }
        Arc::clone(cache.entry(key).or_insert_with(|| {
            Arc::new(Mutex::new(Entry {
                seen: Stamps::new(),
                subagents: Vec::new(),
                stream: ActivityStream::for_kind(kind),
                feed: None,
                used: Instant::now(),
            }))
        }))
    };
    let mut e = entry.lock().unwrap();
    e.used = Instant::now();
    if e.seen == stamps && e.subagents == inputs.subagents {
        if let Some(feed) = &e.feed {
            return Some(feed.clone());
        }
    }
    if e.seen.first() == stamps.first() {
        if let Some(mut feed) = e.feed.clone() {
            feed.subagents = crate::activity::subagents_for(kind, path);
            e.seen = stamps;
            e.subagents = inputs.subagents;
            e.feed = Some(feed.clone());
            return Some(feed);
        }
    }
    let mut feed = e.stream.update_file(path)?;
    feed.subagents = crate::activity::subagents_for(kind, path);
    e.seen = stamps;
    e.subagents = inputs.subagents;
    e.feed = Some(feed.clone());
    Some(feed)
}

type Extras = (
    Vec<ProjectArtifact>,
    HashMap<String, u64>,
    HashMap<String, u64>,
);

/// Fallback mapping from a path inside a worktree to the main project directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeFallback {
    /// Corresponding path inside the main project directory.
    pub path: String,
    /// Root directory of the worktree `path` was stripped from; callers should only remap
    /// when this root no longer exists.
    pub worktree_root: String,
}

/// If `path` lies inside a worktree of `project_dir` (a nested `.worktrees/<name>/`,
/// `.claude/worktrees/<name>/`, or `.protoagent/worktrees/<name>/`, the explicit `worktree`,
/// or a sibling `<parent>/<project_name>[-_.]<suffix>/`), returns the corresponding path in
/// `project_dir` alongside the `worktree_root` so callers can verify the worktree directory
/// itself no longer exists before remapping.
pub fn worktree_fallback_path(
    path: &str,
    project_dir: &str,
    worktree: Option<&str>,
) -> Option<WorktreeFallback> {
    let proj = project_dir.trim_end_matches('/');
    if proj.is_empty() {
        return None;
    }

    // Nested worktree under `proj`.
    if let Some(rel_in_proj) = path.strip_prefix(proj).and_then(|r| r.strip_prefix('/')) {
        for mark in [
            ".worktrees/",
            ".claude/worktrees/",
            ".protoagent/worktrees/",
        ] {
            if let Some(after) = rel_in_proj.strip_prefix(mark) {
                if let Some((wt, rel)) = after.split_once('/') {
                    if !wt.is_empty() && !rel.is_empty() {
                        return Some(WorktreeFallback {
                            path: format!("{proj}/{rel}"),
                            worktree_root: format!("{proj}/{mark}{wt}"),
                        });
                    }
                }
            }
        }
        return None;
    }

    // Explicit `worktree`.
    if let Some(wt) = worktree
        .map(|w| w.trim_end_matches('/'))
        .filter(|w| !w.is_empty() && *w != proj)
    {
        if let Some(rel) = path.strip_prefix(wt).and_then(|r| r.strip_prefix('/')) {
            if !rel.is_empty() {
                return Some(WorktreeFallback {
                    path: format!("{proj}/{rel}"),
                    worktree_root: wt.to_string(),
                });
            }
        }
    }

    // Sibling worktree `<parent>/<project_name>[-_.]<suffix>/...`.
    let proj_path = Path::new(proj);
    let parent = proj_path.parent()?.to_str()?;
    let proj_name = proj_path.file_name()?.to_str()?;
    if parent.is_empty() || proj_name.is_empty() {
        return None;
    }
    let after_parent = if parent == "/" {
        path.strip_prefix('/')?
    } else {
        path.strip_prefix(parent)?.strip_prefix('/')?
    };
    let (sibling_name, rel) = after_parent.split_once('/')?;
    if sibling_name == proj_name || rel.is_empty() {
        return None;
    }
    if !sibling_name
        .strip_prefix(proj_name)
        .is_some_and(|rest| rest.starts_with(['-', '_', '.']))
    {
        return None;
    }
    let sibling_root = if parent == "/" {
        format!("/{sibling_name}")
    } else {
        format!("{parent}/{sibling_name}")
    };
    Some(WorktreeFallback {
        path: format!("{proj}/{rel}"),
        worktree_root: sibling_root,
    })
}

fn collect_extras(store: &Store, assignments: &[Assignment], profiles: &[Profile]) -> Extras {
    let mut artifacts = Vec::new();
    let mut peaks = HashMap::new();
    let mut cpu_hist = HashMap::new();
    let base = store.workdir.join(crate::store::ASSIGNMENTS_DIR);
    for a in assignments {
        let mut arts = crate::extract::Extractor::load_artifacts(
            base.join(format!("{}.extracted.json", a.id)),
        );
        // the whole conversation from the agent's transcript, live or not
        let profile = profiles.iter().find(|p| p.name == a.agent);
        if let Some(proven) = transcript_artifacts(a, profile) {
            // the transcript is the truth: links seen in the terminal are quotes, this also
            // clears those cached in `extracted.json` by older versions
            arts.retain(|x| !matches!(x.kind.as_str(), "pr" | "issue" | "link"));
            arts.extend(proven);
        }
        // `/issues/N` of a PR the session also has as `/pull/N` is the same item
        let prs: std::collections::HashSet<String> = arts
            .iter()
            .filter(|x| x.kind == "pr")
            .map(|x| x.url.clone())
            .collect();
        arts.retain(|x| {
            x.kind != "issue" || !prs.contains(&x.url.replacen("/issues/", "/pull/", 1))
        });
        // newest first
        arts.sort_by(|x, y| y.last_seen.cmp(&x.last_seen));
        let mut seen_files: HashMap<String, usize> = HashMap::new();
        let project_dir = if !a.workdir.is_empty() {
            a.workdir.as_str()
        } else {
            store.workdir.to_str().unwrap_or("")
        };
        for art in arts {
            if art.kind == "file" {
                if let Some(path) = crate::extract::file_url_path(&art.url) {
                    let resolved = if Path::new(&path).exists() {
                        path
                    } else if let Some(fb) = worktree_fallback_path(
                        &path,
                        project_dir,
                        (!a.worktree.is_empty()).then_some(a.worktree.as_str()),
                    ) {
                        if !Path::new(&fb.worktree_root).exists() && Path::new(&fb.path).exists() {
                            fb.path
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    };
                    let url = format!("file://{resolved}");
                    if let Some(&idx) = seen_files.get(&url) {
                        let existing: &mut ProjectArtifact = &mut artifacts[idx];
                        existing.count += art.count;
                        existing.created |= art.created;
                        existing.proven |= art.proven;
                        continue;
                    }
                    let proj_prefix = project_dir.trim_end_matches('/');
                    let text = resolved
                        .strip_prefix(proj_prefix)
                        .and_then(|r| r.strip_prefix('/'))
                        .map_or_else(|| resolved.clone(), str::to_string);
                    artifacts.push(ProjectArtifact {
                        assign: a.id.clone(),
                        kind: art.kind,
                        text,
                        url: url.clone(),
                        count: art.count,
                        created: art.created,
                        proven: art.proven,
                    });
                    seen_files.insert(url, artifacts.len() - 1);
                    continue;
                }
            }
            // files: the path inside the project
            let text = match art.text.strip_prefix(&a.workdir) {
                Some(rel) if art.kind == "file" => rel.trim_start_matches('/').to_string(),
                _ => art.text,
            };
            artifacts.push(ProjectArtifact {
                assign: a.id.clone(),
                kind: art.kind,
                text,
                url: art.url,
                count: art.count,
                created: art.created,
                proven: art.proven,
            });
        }
        if let Ok(data) = std::fs::read(base.join(format!("{}.stats.json", a.id))) {
            if let Ok(st) = serde_json::from_slice::<crate::stats::Stats>(&data) {
                let peak = st.runs.iter().map(|r| r.peak_mem_kb).max().unwrap_or(0);
                peaks.insert(a.id.clone(), peak);
                cpu_hist.insert(a.id.clone(), st.runs.iter().map(|r| r.cpu_ms).sum());
            }
        }
    }
    (artifacts, peaks, cpu_hist)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Live runs, runs a session belongs to, and the newest finished ones up to the cap (#370).
    #[test]
    fn shown_runs_keep_live_linked_and_newest_finished() {
        use crate::pipeline::{Run, RunState};
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pipeline/run-done.json");
        let base: Run =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture")).expect("run");
        let run = |id: String, state| Run {
            id,
            state,
            ..base.clone()
        };
        // a rarely used pipeline whose only run is older than the busy one's cap
        let mut rare = run("rare".into(), RunState::Done);
        rare.pipeline.name = "rare".into();
        // newest first: a live run, then finished ones; the oldest is still linked
        let mut runs = vec![run("live".into(), RunState::Paused)];
        runs.extend((0..FINISHED_RUNS + 5).map(|i| run(format!("f{i}"), RunState::Done)));
        runs.push(rare);
        let linked = Assignment {
            run: format!("f{}", FINISHED_RUNS + 4),
            ..Default::default()
        };
        let ids: Vec<String> = shown_runs(runs, &[linked])
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids.len(), 1 + FINISHED_RUNS + 2, "{ids:?}");
        assert_eq!(ids[0], "live");
        assert_eq!(ids[FINISHED_RUNS], format!("f{}", FINISHED_RUNS - 1));
        assert_eq!(ids[ids.len() - 2], format!("f{}", FINISHED_RUNS + 4));
        assert_eq!(ids.last().expect("ids"), "rare");
    }

    /// A session in a worktree keeps its transcript under the worktree, not the workdir (#361).
    #[test]
    fn titles_look_under_each_assignment_cwd() {
        let home = std::env::temp_dir().join(format!("pa-titles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let template = format!("{}/{{dir_dash}}", home.display());
        let profile = Profile {
            name: "claude".into(),
            detect: crate::profiles::DetectCfg {
                kind: crate::profiles::DetectKind::FileGlob,
                dir: template.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        let wt = "/repo/.worktrees/role";
        let path = crate::detect::claude_transcript(&template, wt, "aaa");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
        std::fs::write(&path, r#"{"type":"ai-title","aiTitle":"In a worktree"}"#).expect("write");
        let a = |sid: &str| Assignment {
            workdir: "/repo".into(),
            worktree: wt.into(),
            agent_session_id: sid.into(),
            ..Default::default()
        };
        let got = titles(&[profile], &[a("aaa"), a("missing"), a("")]);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got["aaa"], "In a worktree");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// One Claude transcript line that edits `file` (a `file` artifact).
    fn edit(file: &str) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type":"assistant","timestamp":"t","message":{"content":[
                {"type":"tool_use","id":file,"name":"Edit","input":{"file_path":file}}]}})
        )
    }

    fn files(path: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = cached_artifacts(path)
            .expect("transcript")
            .into_iter()
            .map(|a| a.text)
            .collect();
        v.sort();
        v
    }

    /// The cache sees a subagent's transcript, an append within the same mtime, and a
    /// replaced (renamed over) main file that is no shorter (#307).
    #[test]
    fn transcript_cache_notices_subagents_same_mtime_appends_and_rewrites() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("pa-tcache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("s.jsonl");
        let subs = crate::paths::claude_subagents_dir(&path);
        std::fs::create_dir_all(&subs).expect("mkdir");
        std::fs::write(&path, edit("/a")).expect("write");
        assert_eq!(files(&path), ["/a"]);

        std::fs::write(subs.join("agent-1.jsonl"), edit("/sub")).expect("write");
        assert_eq!(files(&path), ["/a", "/sub"], "a subagent's transcript");

        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        f.write_all(edit("/b").as_bytes()).expect("append");
        f.set_modified(mtime).expect("same mtime");
        drop(f);
        assert_eq!(
            files(&path),
            ["/a", "/b", "/sub"],
            "an append in the same mtime"
        );

        let tmp = dir.join("s.tmp");
        std::fs::write(&tmp, edit("/c") + &edit("/d") + &edit("/e")).expect("write");
        std::fs::rename(&tmp, &path).expect("rename");
        assert_eq!(files(&path), ["/c", "/d", "/e", "/sub"], "a longer rewrite");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// `activity` finds the transcript through the assignment's profile and cwd, and sees an
    /// append within the same mtime.
    #[test]
    fn activity_reads_the_assignments_transcript() {
        use std::io::Write;
        let home = std::env::temp_dir().join(format!("pa-activity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("repo")).expect("mkdir");
        std::fs::create_dir_all(home.join("agents.d")).expect("mkdir");
        let wd = std::fs::canonicalize(home.join("repo"))
            .expect("canonical")
            .to_string_lossy()
            .to_string();
        crate::store::project_init(&wd, "repo", "").expect("init");
        let template = format!("{}/t/{{dir_dash}}", home.display());
        let profile = format!(
            "name = \"fake\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{template}\"\n"
        );
        std::fs::write(home.join("agents.d/fake.toml"), profile).expect("profile");
        let a = Assignment {
            id: "a1".into(),
            agent: "fake".into(),
            workdir: wd.clone(),
            agent_session_id: "sid".into(),
            ..Default::default()
        };
        Store::open_in(&home, &wd)
            .expect("store")
            .save(&a)
            .expect("save");
        assert_eq!(
            activity(&home, &wd, "a1").expect("read"),
            None,
            "no transcript yet"
        );

        let prompt = |t: &str| {
            let v = serde_json::json!({"type": "user", "timestamp": "2026-11-11T10:00:00Z",
                "message": {"content": t}});
            format!("{v}\n")
        };
        let texts = || -> Vec<String> {
            let feed = activity(&home, &wd, "a1").expect("read").expect("feed");
            feed.turns.into_iter().map(|t| t.text).collect()
        };
        let path = crate::detect::claude_transcript(&template, &wd, "sid");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
        std::fs::write(&path, prompt("one")).expect("write");
        assert_eq!(texts(), ["one"]);

        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        f.write_all(prompt("two").as_bytes()).expect("append");
        f.set_modified(mtime).expect("same mtime");
        drop(f);
        assert_eq!(texts(), ["one", "two"], "an append in the same mtime");
        std::fs::remove_dir_all(&home).expect("cleanup");
    }

    /// An `agy` subagent starts and stops in the database, with no write to any transcript.
    #[cfg(feature = "sqlite")]
    #[test]
    fn activity_cache_notices_agy_subagent_state() {
        let root = std::env::temp_dir().join(format!("pa-agy-acache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let path = root.join("brain/p/.system_generated/logs/transcript.jsonl");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
        let line = r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"go"}"#;
        std::fs::write(&path, format!("{line}\n")).expect("write");
        let conn = rusqlite::Connection::open(root.join("conversation_summaries.db")).expect("db");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT, title TEXT, preview TEXT, last_modified_time TEXT,
                status TEXT, agent_name TEXT, parent_conversation_id TEXT, killed INTEGER,
                not_fully_idle INTEGER, group_id TEXT
            );
            INSERT INTO conversation_summaries VALUES
                ('c', 'Child', '', '2026-11-29 05:00:04+00:00', 'CASCADE_RUN_STATUS_IDLE', '', 'p', 0, 1, '');",
        )
        .expect("schema");
        let finished = || -> Vec<bool> {
            let feed = cached_activity(&path, crate::agent::AgentKind::Agy).expect("feed");
            feed.subagents.iter().map(|s| s.finished).collect()
        };
        assert_eq!(finished(), [false], "waits for its own subagents");
        conn.execute_batch("UPDATE conversation_summaries SET not_fully_idle = 0")
            .expect("update");
        assert_eq!(finished(), [true]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// A summary is due for a quiet transcript, not again for the same one, not while written.
    #[test]
    fn summary_jobs_pick_quiet_changed_transcripts() {
        let home = std::env::temp_dir().join(format!("pa-sumjobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("repo")).expect("mkdir");
        std::fs::create_dir_all(home.join("agents.d")).expect("mkdir");
        let wd = std::fs::canonicalize(home.join("repo"))
            .expect("canonical")
            .to_string_lossy()
            .to_string();
        crate::store::project_init(&wd, "repo", "").expect("init");
        let template = format!("{}/t/{{dir_dash}}", home.display());
        let profile = format!(
            "name = \"fake\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{template}\"\n"
        );
        std::fs::write(home.join("agents.d/fake.toml"), profile).expect("profile");
        let a = Assignment {
            id: "a1".into(),
            agent: "fake".into(),
            workdir: wd.clone(),
            agent_session_id: "sid".into(),
            ..Default::default()
        };
        Store::open_in(&home, &wd)
            .expect("store")
            .save(&a)
            .expect("save");
        let ids = || -> Vec<String> {
            let jobs = summary_jobs(&home, &wd).expect("jobs");
            jobs.into_iter().map(|j| j.id).collect()
        };
        assert!(ids().is_empty(), "no transcript yet");

        let path = crate::detect::claude_transcript(&template, &wd, "sid");
        std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
        std::fs::write(&path, "{}\n").expect("write");
        assert!(
            ids().is_empty(),
            "just written: the agent may still be at work"
        );

        let old = std::time::SystemTime::now() - crate::summary::QUIET * 2;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(old))
            .expect("backdate");
        assert_eq!(ids(), ["a1"], "quiet and never summarized");

        let (stamp, _) = crate::summary::stamp_of(&path).expect("stamp");
        let made = crate::summary::Summary {
            text: "done".into(),
            stamp,
            ..Default::default()
        };
        let file = crate::summary::path(Path::new(&wd), "a1");
        std::fs::write(&file, serde_json::to_vec(&made).expect("json")).expect("save");
        assert!(ids().is_empty(), "summarized from this very transcript");
        let snap = snapshot(&home, &wd, false).expect("snapshot");
        assert_eq!(snap.summaries["a1"].text, "done", "the snapshot carries it");
        std::fs::remove_dir_all(&home).expect("cleanup");
    }

    #[test]
    fn git_tree_is_found_from_a_subfolder_and_a_worktree_file() {
        let root = std::env::temp_dir().join(format!("pa-git-{}", std::process::id()));
        let sub = root.join("a/b");
        std::fs::create_dir_all(&sub).expect("mkdir");
        assert!(!in_git_tree(&sub));
        std::fs::write(root.join("a/.git"), "gitdir: /x").expect("write");
        assert!(in_git_tree(&sub));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn transcript_is_looked_up_under_the_worktree() {
        let mut a = Assignment {
            workdir: "/p".into(),
            worktree: "/p/.wt/x".into(),
            agent_session_id: "sid".into(),
            ..Default::default()
        };
        let path = transcript_path(&a, "").expect("path");
        assert!(path.ends_with("-p--wt-x/sid.jsonl"), "{path:?}");
        // a profile that points Claude elsewhere (#310)
        let path = transcript_path(&a, "/alt/{dir_dash}").expect("path");
        assert_eq!(path, PathBuf::from("/alt/-p--wt-x/sid.jsonl"));
        a.worktree.clear();
        assert!(transcript_path(&a, "")
            .expect("path")
            .ends_with("-p/sid.jsonl"));
        a.agent_session_id.clear();
        assert!(transcript_path(&a, "").is_none());
    }

    #[test]
    fn scans_claude_commands_skills_and_agents_with_frontmatter() {
        let root = std::env::temp_dir().join(format!("pa-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj/.claude");
        let user = root.join("user/.claude");
        std::fs::create_dir_all(proj.join("commands")).unwrap();
        std::fs::create_dir_all(proj.join("skills/rust-engineer")).unwrap();
        std::fs::create_dir_all(proj.join("agents")).unwrap();
        std::fs::create_dir_all(user.join("commands")).unwrap();

        std::fs::write(
            proj.join("commands/review.md"),
            "---\ndescription: Review PR changes\nallowed-tools: Bash(git:*), Read\n---\nBody",
        )
        .unwrap();
        std::fs::write(
            user.join("commands/review.md"),
            "---\ndescription: User version (should be overridden)\n---\n",
        )
        .unwrap();
        std::fs::write(
            user.join("commands/global.md"),
            "---\ndescription: Global cmd\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("skills/rust-engineer/SKILL.md"),
            "---\ndescription: Idiomatic Rust\nallowed-tools:\n  - Bash(cargo:*)\n  - Read\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("agents/reviewer.md"),
            "---\ndescription: Strict reviewer\n---\n",
        )
        .unwrap();

        let cmds = scan_claude_dirs(&[proj, user]);
        assert_eq!(cmds.len(), 4);
        let review = cmds.iter().find(|c| c.name == "review").unwrap();
        assert_eq!(review.kind, "command");
        assert_eq!(review.description, "Review PR changes");
        assert_eq!(review.allowed_tools, vec!["Bash(git:*)", "Read"]);
        let skill = cmds.iter().find(|c| c.name == "rust-engineer").unwrap();
        assert_eq!(skill.kind, "skill");
        assert_eq!(skill.allowed_tools, vec!["Bash(cargo:*)", "Read"]);
        let agent = cmds.iter().find(|c| c.name == "reviewer").unwrap();
        assert_eq!(agent.kind, "agent");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn project_config_flags_detects_config_and_tokens() {
        let root = std::env::temp_dir().join(format!(
            "pa_cfg_flags_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(project_config_flags(&root), (false, false));

        std::fs::write(
            root.join(".env.proto"),
            "# comment\nEMPTY=\nQUOTED_EMPTY=\"\"\nSINGLE_EMPTY=''\n",
        )
        .unwrap();
        assert_eq!(project_config_flags(&root), (false, false));

        std::fs::write(root.join(".env.proto"), "LINEAR_API_KEY=secret\n").unwrap();
        assert_eq!(project_config_flags(&root), (false, true));

        std::fs::create_dir_all(root.join(".protoagent/pipelines")).unwrap();
        std::fs::write(root.join(".protoagent/pipelines/ci.toml"), "").unwrap();
        assert_eq!(project_config_flags(&root), (true, true));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn transcript_path_for_resolves_codex_without_profile() {
        let dir = std::env::temp_dir().join(format!(
            "pa_codex_fallback_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let day = dir.join("2026/12/01");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join("rollout-2026-12-01-codex-fb-1.jsonl");
        std::fs::write(
            &rollout,
            r#"{"type":"session_meta","payload":{"id":"codex-fb-1","cwd":"/repo"}}"#,
        )
        .unwrap();
        let a = Assignment {
            agent: "codex".into(),
            agent_session_id: "codex-fb-1".into(),
            ..Assignment::default()
        };
        assert_eq!(
            transcript_path_for_in(&a, None, dir.to_str().unwrap()),
            Some(rollout)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcript_path_for_dispatches_all_agents_without_profile() {
        let empty = Assignment {
            agent: "claude".into(),
            agent_session_id: String::new(),
            ..Assignment::default()
        };
        assert_eq!(transcript_path_for_in(&empty, None, ""), None);

        let claude = Assignment {
            agent: "claude".into(),
            workdir: "/repo".into(),
            agent_session_id: "sid-c".into(),
            ..Assignment::default()
        };
        assert_eq!(
            transcript_path_for_in(&claude, None, ""),
            Some(crate::detect::claude_transcript("", "/repo", "sid-c"))
        );

        let agy = Assignment {
            agent: "agy".into(),
            agent_session_id: "sid-a".into(),
            ..Assignment::default()
        };
        assert_eq!(
            transcript_path_for_in(&agy, None, ""),
            Some(crate::paths::agy_transcript_path("sid-a"))
        );

        for agent in ["opencode", "shell", "unknown"] {
            let a = Assignment {
                agent: agent.into(),
                agent_session_id: "sid-x".into(),
                ..Assignment::default()
            };
            assert_eq!(transcript_path_for_in(&a, None, ""), None);
        }
    }

    #[test]
    fn claude_only_snapshot_does_not_walk_codex_sessions() {
        let root = std::env::temp_dir().join(format!(
            "pa_no_codex_walk_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let repo = root.join("repo");
        let claude_dir = root.join("claude-transcripts");
        let codex_dir = root.join("codex-sessions");
        std::fs::create_dir_all(home.join("agents.d")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(codex_dir.join("2026/12/01")).unwrap();
        let wd = std::fs::canonicalize(&repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        crate::store::project_init(&wd, "repo", "").unwrap();

        let claude_tmpl = format!("{}/{{dir_dash}}", claude_dir.display());
        std::fs::write(
            home.join("agents.d/claude.toml"),
            format!(
                "name = \"claude\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{claude_tmpl}\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            home.join("agents.d/codex.toml"),
            format!(
                "name = \"codex\"\nlaunch = \"sh\"\n[detect]\nkind = \"codex\"\ndir = \"{}\"\n",
                codex_dir.display()
            ),
        )
        .unwrap();

        let claude_path = crate::detect::claude_transcript(&claude_tmpl, &wd, "c-sid-1");
        std::fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
        std::fs::write(
            &claude_path,
            concat!(
                r#"{"type":"ai-title","aiTitle":"Claude Session"}"#,
                "\n",
                r#"{"type":"user","message":{"role":"user","content":"hello"}}"#,
                "\n"
            ),
        )
        .unwrap();

        let codex_rollout = codex_dir.join("2026/12/01/rollout-2026-12-01-x-sid-1.jsonl");
        std::fs::write(
            &codex_rollout,
            concat!(
                r#"{"type":"session_meta","payload":{"id":"x-sid-1","cwd":"/repo"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"Codex Session"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"second turn"}}"#,
                "\n"
            ),
        )
        .unwrap();

        let store = Store::open_in(&home, &wd).unwrap();
        store
            .save(&Assignment {
                id: "a-claude".into(),
                agent: "claude".into(),
                workdir: wd.clone(),
                agent_session_id: "c-sid-1".into(),
                ..Default::default()
            })
            .unwrap();

        let before = crate::detect::codex_rollout_walk_count(&codex_dir);
        let snap = snapshot(&home, &wd, false).unwrap();
        assert_eq!(
            crate::detect::codex_rollout_walk_count(&codex_dir),
            before,
            "claude-only project must not walk codex sessions"
        );
        assert_eq!(
            snap.titles.get("c-sid-1").map(String::as_str),
            Some("Claude Session")
        );
        assert_eq!(snap.turns.get("c-sid-1").copied(), Some(1));

        // Add a Codex session: first snapshot walks at most once for both titles & turns;
        // second snapshot hits id_path_cache() with zero additional walks.
        store
            .save(&Assignment {
                id: "a-codex".into(),
                agent: "codex".into(),
                workdir: wd.clone(),
                agent_session_id: "x-sid-1".into(),
                ..Default::default()
            })
            .unwrap();
        let snap2 = snapshot(&home, &wd, false).unwrap();
        let after_first = crate::detect::codex_rollout_walk_count(&codex_dir);
        assert_eq!(
            after_first - before,
            1,
            "single codex walk for titles and turns"
        );
        assert_eq!(
            snap2.titles.get("x-sid-1").map(String::as_str),
            Some("Codex Session")
        );
        assert_eq!(snap2.turns.get("x-sid-1").copied(), Some(2));

        let snap3 = snapshot(&home, &wd, false).unwrap();
        assert_eq!(
            crate::detect::codex_rollout_walk_count(&codex_dir),
            after_first,
            "cached codex path avoids re-walking"
        );
        assert_eq!(
            snap3.titles.get("x-sid-1").map(String::as_str),
            Some("Codex Session")
        );
        assert_eq!(snap3.turns.get("x-sid-1").copied(), Some(2));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_storage_uses_ttl_cache_across_back_to_back_snapshots() {
        let root = std::env::temp_dir().join(format!(
            "pa_storage_ttl_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let repo = root.join("repo");
        let claude_dir = root.join("claude-transcripts");
        std::fs::create_dir_all(home.join("agents.d")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let wd = std::fs::canonicalize(&repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        crate::store::project_init(&wd, "repo", "").unwrap();
        let tmpl = format!("{}/{{dir_dash}}", claude_dir.display());
        std::fs::write(
            home.join("agents.d/claude.toml"),
            format!(
                "name = \"claude\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{tmpl}\"\n"
            ),
        )
        .unwrap();

        let sid = format!("storage-ttl-{}", std::process::id());
        let path = crate::detect::claude_transcript(&tmpl, &wd, &sid);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "initial-data\n").unwrap();

        let store = Store::open_in(&home, &wd).unwrap();
        store
            .save(&Assignment {
                id: "s1".into(),
                agent: "claude".into(),
                workdir: wd.clone(),
                agent_session_id: sid,
                ..Default::default()
            })
            .unwrap();

        let s1 = snapshot(&home, &wd, false).unwrap();
        let first = s1.storage.get("s1").expect("initial storage entry");
        assert!(!first.is_empty());

        std::fs::write(&path, "initial-data-plus-much-more-bytes-for-cache-test\n").unwrap();
        let s2 = snapshot(&home, &wd, false).unwrap();
        assert_eq!(s2.storage.get("s1"), Some(first), "storage TTL cache hit");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_with_jobs_matches_summary_jobs() {
        let root = std::env::temp_dir().join(format!(
            "pa_snap_jobs_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let repo = root.join("repo");
        std::fs::create_dir_all(home.join("agents.d")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let wd = std::fs::canonicalize(&repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        crate::store::project_init(&wd, "repo", "").unwrap();
        let tmpl = format!("{}/t/{{dir_dash}}", root.display());
        std::fs::write(
            home.join("agents.d/fake.toml"),
            format!(
                "name = \"fake\"\nlaunch = \"sh\"\n[detect]\nkind = \"file-glob\"\ndir = \"{tmpl}\"\n"
            ),
        )
        .unwrap();
        Store::open_in(&home, &wd)
            .unwrap()
            .save(&Assignment {
                id: "a1".into(),
                agent: "fake".into(),
                workdir: wd.clone(),
                agent_session_id: "sid-jobs".into(),
                ..Default::default()
            })
            .unwrap();
        let path = crate::detect::claude_transcript(&tmpl, &wd, "sid-jobs");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}\n").unwrap();
        let old = std::time::SystemTime::now() - crate::summary::QUIET * 2;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(old))
            .unwrap();

        let (_, no_jobs) = snapshot_with_jobs(&home, &wd, false, false).unwrap();
        assert!(no_jobs.is_empty());

        let (_, jobs) = snapshot_with_jobs(&home, &wd, false, true).unwrap();
        let expected = summary_jobs(&home, &wd).unwrap();
        let key = |js: Vec<crate::summary::Job>| {
            js.into_iter()
                .map(|j| (j.id, j.workdir, j.transcript, j.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(key(jobs), key(expected));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_fallback_path_matches_nested_explicit_and_sibling() {
        let proj = "/home/mike/projects/protoagent";

        // Sibling worktree
        assert_eq!(
            worktree_fallback_path(
                "/home/mike/projects/protoagent-pr-merger-lessons/.claude/skills/pr-merger/SKILL.md",
                proj,
                None,
            ),
            Some(WorktreeFallback {
                path: "/home/mike/projects/protoagent/.claude/skills/pr-merger/SKILL.md".into(),
                worktree_root: "/home/mike/projects/protoagent-pr-merger-lessons".into(),
            })
        );

        // Nested worktrees
        for mark in [
            ".worktrees/wt1",
            ".claude/worktrees/wt2",
            ".protoagent/worktrees/wt3",
        ] {
            assert_eq!(
                worktree_fallback_path(&format!("{proj}/{mark}/src/lib.rs"), proj, None),
                Some(WorktreeFallback {
                    path: format!("{proj}/src/lib.rs"),
                    worktree_root: format!("{proj}/{mark}"),
                }),
                "nested mark: {mark}"
            );
        }

        // Explicit worktree outside project dir
        assert_eq!(
            worktree_fallback_path("/tmp/my-wt/docs/a.md", proj, Some("/tmp/my-wt")),
            Some(WorktreeFallback {
                path: format!("{proj}/docs/a.md"),
                worktree_root: "/tmp/my-wt".into(),
            })
        );

        // Already directly inside project dir -> None
        assert_eq!(
            worktree_fallback_path(&format!("{proj}/src/lib.rs"), proj, None),
            None
        );

        // Unrelated sibling -> None
        assert_eq!(
            worktree_fallback_path("/home/mike/projects/other-repo/README.md", proj, None),
            None
        );
        // Same prefix without delimiter -> None
        assert_eq!(
            worktree_fallback_path("/home/mike/projects/protoagent2/README.md", proj, None),
            None
        );
    }

    #[test]
    fn collect_extras_filters_missing_and_remaps_deleted_worktree_artifacts() {
        let root = std::env::temp_dir().join(format!("pa-collect-extras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("protoagent");
        let live_sibling = root.join("protoagent-plugins");
        let live_nested_wt = proj.join(".worktrees/live-wt");
        let live_explicit_wt = root.join("explicit-live-wt");
        std::fs::create_dir_all(proj.join(".claude/skills/pr-merger")).unwrap();
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::create_dir_all(&live_sibling).unwrap();
        std::fs::create_dir_all(&live_nested_wt).unwrap();
        std::fs::create_dir_all(&live_explicit_wt).unwrap();

        let skill = proj.join(".claude/skills/pr-merger/SKILL.md");
        let main_rs = proj.join("src/main.rs");
        std::fs::write(&skill, "# Skill\n").unwrap();
        std::fs::write(&main_rs, "fn main() {}\n").unwrap();

        let home = root.join("home");
        let proj_str = proj.to_str().unwrap();
        crate::store::project_init(proj_str, "protoagent", "").unwrap();
        let store = Store::open_in(&home, proj_str).unwrap();
        let a = Assignment {
            id: "a1".into(),
            workdir: proj.to_str().unwrap().into(),
            worktree: live_explicit_wt.to_str().unwrap().into(),
            ..Default::default()
        };
        store.save(&a).unwrap();

        let wt1_skill = root
            .join("protoagent-wt1/.claude/skills/pr-merger/SKILL.md")
            .to_string_lossy()
            .into_owned();
        let wt2_skill = root
            .join("protoagent-wt2/.claude/skills/pr-merger/SKILL.md")
            .to_string_lossy()
            .into_owned();
        let live_sib_missing = live_sibling
            .join("src/main.rs")
            .to_string_lossy()
            .into_owned();
        let live_nested_missing = live_nested_wt
            .join("src/main.rs")
            .to_string_lossy()
            .into_owned();
        let live_explicit_missing = live_explicit_wt
            .join("src/main.rs")
            .to_string_lossy()
            .into_owned();
        let deleted_in_proj = proj.join("src/deleted.rs").to_string_lossy().into_owned();

        let arts = vec![
            crate::extract::Artifact {
                kind: "file".into(),
                text: wt1_skill.clone(),
                url: format!("file://{wt1_skill}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T12:00:00Z".into(),
                count: 2,
                hyper: true,
                created: false,
                proven: true,
            },
            crate::extract::Artifact {
                kind: "file".into(),
                text: wt2_skill.clone(),
                url: format!("file://{wt2_skill}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T11:00:00Z".into(),
                count: 3,
                hyper: true,
                created: true,
                proven: true,
            },
            crate::extract::Artifact {
                kind: "file".into(),
                text: main_rs.to_string_lossy().into_owned(),
                url: format!("file://{}", main_rs.display()),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:30:00Z".into(),
                count: 1,
                hyper: true,
                created: false,
                proven: true,
            },
            // Missing file inside a *live* sibling dir: must NOT remap onto proj/src/main.rs.
            crate::extract::Artifact {
                kind: "file".into(),
                text: live_sib_missing.clone(),
                url: format!("file://{live_sib_missing}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:20:00Z".into(),
                count: 5,
                hyper: true,
                created: true,
                proven: true,
            },
            // Missing file inside a *live* nested worktree: must NOT remap onto proj/src/main.rs.
            crate::extract::Artifact {
                kind: "file".into(),
                text: live_nested_missing.clone(),
                url: format!("file://{live_nested_missing}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:18:00Z".into(),
                count: 4,
                hyper: true,
                created: true,
                proven: true,
            },
            // Missing file inside a *live* explicit worktree: must NOT remap onto proj/src/main.rs.
            crate::extract::Artifact {
                kind: "file".into(),
                text: live_explicit_missing.clone(),
                url: format!("file://{live_explicit_missing}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:15:00Z".into(),
                count: 7,
                hyper: true,
                created: true,
                proven: true,
            },
            crate::extract::Artifact {
                kind: "file".into(),
                text: deleted_in_proj.clone(),
                url: format!("file://{deleted_in_proj}"),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:10:00Z".into(),
                count: 1,
                hyper: true,
                created: false,
                proven: true,
            },
            crate::extract::Artifact {
                kind: "link".into(),
                text: "https://docs.rs/protoagent".into(),
                url: "https://docs.rs/protoagent".into(),
                first_seen: "2026-12-01T10:00:00Z".into(),
                last_seen: "2026-12-01T10:05:00Z".into(),
                count: 1,
                hyper: true,
                created: false,
                proven: true,
            },
        ];
        let ext_path = store
            .workdir
            .join(crate::store::ASSIGNMENTS_DIR)
            .join("a1.extracted.json");
        std::fs::write(&ext_path, serde_json::to_string(&arts).unwrap()).unwrap();

        let (got, _, _) = collect_extras(&store, &[a], &[]);
        assert_eq!(got.len(), 3, "got: {got:?}");

        // Two deleted sibling worktrees pointing to SKILL.md remap and deduplicate.
        assert_eq!(got[0].text, ".claude/skills/pr-merger/SKILL.md");
        assert_eq!(got[0].url, format!("file://{}", skill.display()));
        assert_eq!(got[0].count, 5);
        assert!(got[0].created);

        // Existing file kept; missing files in live sibling/nested/explicit worktrees did NOT merge.
        assert_eq!(got[1].text, "src/main.rs");
        assert_eq!(got[1].url, format!("file://{}", main_rs.display()));
        assert_eq!(got[1].count, 1);
        assert!(!got[1].created);

        // Non-file artifact untouched.
        assert_eq!(got[2].kind, "link");
        assert_eq!(got[2].url, "https://docs.rs/protoagent");

        let _ = std::fs::remove_dir_all(&root);
    }
}
