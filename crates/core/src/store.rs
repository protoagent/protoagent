use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const ASSIGNMENTS_DIR: &str = ".protoagent/assignments";
/// The manual order of a project's sessions, in `ASSIGNMENTS_DIR`: machine-local like them;
/// its dotted stem keeps `Store::list` from reading it as an assignment.
const ORDER_FILE: &str = ".order.json";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Assignment {
    pub id: String,
    pub name: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_session_id: String,
    pub workdir: String,
    #[serde(default)]
    pub status: AssignmentStatus,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_opened_at: String,
    /// Ad-hoc session: no role, auto-name <agent>-xxxx; pins into a role.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adhoc: bool,
    /// extra agent args (model, effort, bypass) — appended to every launch and resume
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// initial context: positional prompt, first launch only
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// git worktree the agent runs in; empty: it runs in `workdir`. `workdir` stays the
    /// project that holds this file either way.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worktree: String,
    /// branch of `worktree`; it outlives the assignment
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// memory limit of this session; replaces the profile's `memory_max`; empty keeps it
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mem_max: String,
    /// id of the role this session was started from (`roles.json`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// id of the pipeline run this assignment is a step of; the run owns its worktree and
    /// its resume after a daemon restart
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run: String,
    /// title set by the user (Rename); shown instead of the conversation's title
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// closed by the user: hidden from the lists, kept on disk; History reopens it
    #[serde(default, skip_serializing_if = "is_false")]
    pub closed: bool,
    /// the session was moved to this node (the client's name for it) and stopped here;
    /// opening it here again clears the mark
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub moved_to: String,
    /// experimental: the agent runs without its TUI, over stream-json pipes (`claude` / `agy`)
    #[serde(default, skip_serializing_if = "is_false")]
    pub headless: bool,
    /// a fork's point in the source conversation: the CLI's uuid of the last message it keeps
    /// (`--resume-session-at`); "" forks the whole conversation. Read on the fork's first start
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fork_at: String,
}

impl Assignment {
    /// Where the agent process runs: the worktree if there is one, else the workdir.
    pub fn cwd(&self) -> &str {
        if self.worktree.is_empty() {
            &self.workdir
        } else {
            &self.worktree
        }
    }

    /// The quoted tail of the agent command for `sh -c`; `fresh` is a start from scratch (not
    /// resume/fork). Uses the caller's resolved `kind` (from `Profile::kind`) when available.
    pub fn cmd_suffix_for(&self, kind: crate::agent::AgentKind, fresh: bool) -> String {
        let mut out = String::new();
        let prompt_arg = crate::agent::AgentKind::prompt_arg_for_kind(kind, &self.agent);
        let has_prompt = fresh && !self.prompt.trim().is_empty();
        if has_prompt {
            match prompt_arg {
                crate::agent::PromptArg::Positional => {
                    out.push(' ');
                    out.push_str(&crate::budgets::shell_quote(&self.prompt));
                }
                crate::agent::PromptArg::Flag(flag) => {
                    // Agy print/headless pipeline steps (`--output-format ...`) take `-p <prompt>`
                    // instead of interactive `-i <prompt>`.
                    let flag = if flag == "-i" && self.args.iter().any(|a| a == "--output-format") {
                        "-p"
                    } else {
                        flag
                    };
                    out.push(' ');
                    out.push_str(flag);
                    out.push(' ');
                    out.push_str(&crate::budgets::shell_quote(&self.prompt));
                }
                crate::agent::PromptArg::None | crate::agent::PromptArg::Trailing => {}
            }
        }
        let drop_effort = if kind.caps().supports_effort {
            let mut model = None;
            let mut args_it = self.args.iter();
            while let Some(a) = args_it.next() {
                if a == "--model" {
                    model = args_it.next().map(String::as_str);
                } else if let Some(val) = a.strip_prefix("--model=") {
                    model = Some(val);
                }
            }
            !kind.model_supports_effort(model.unwrap_or(""))
        } else {
            false
        };
        let mut it = self.args.iter();
        while let Some(a) = it.next() {
            if drop_effort {
                if a == "--effort" {
                    let _ = it.next();
                    continue;
                }
                if a.starts_with("--effort=") {
                    continue;
                }
            }
            out.push(' ');
            out.push_str(&crate::budgets::shell_quote(a));
        }
        if has_prompt && prompt_arg == crate::agent::PromptArg::Trailing {
            out.push_str(" -- ");
            out.push_str(&crate::budgets::shell_quote(&self.prompt));
        }
        out
    }

    /// The quoted tail of the agent command for `sh -c`, resolving `AgentKind` from `self.agent`.
    pub fn cmd_suffix(&self, fresh: bool) -> String {
        self.cmd_suffix_for(crate::agent::AgentKind::from_name(&self.agent), fresh)
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Lifecycle recorded in the assignment file. Same strings on disk as before ("created",
/// "running"); a missing or unknown value reads as `Created` instead of failing the file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssignmentStatus {
    Running,
    #[default]
    #[serde(other)]
    Created,
}

impl AssignmentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AssignmentStatus::Created => "created",
            AssignmentStatus::Running => "running",
        }
    }
}

impl Assignment {
    /// Status for display: the daemon is the source of truth for the process. If the daemon
    /// does not know the session -> it is not running, even if the file still says "running".
    pub fn effective_status(&self, daemon: &[protoagent_protocol::SessionInfo]) -> String {
        match daemon.iter().find(|i| i.name == self.id) {
            Some(i) => i.status.as_str().into(),
            None if self.status == AssignmentStatus::Running => "stopped".into(),
            None => self.status.as_str().into(),
        }
    }

    pub fn touch_updated(&mut self) {
        self.updated_at = protoagent_protocol::now_rfc3339();
    }
}

/// UUID v4 (for profiles that assign session id themselves, e.g. `claude --session-id`).
pub fn new_uuid() -> String {
    let mut b = random_bytes::<16>().unwrap_or_else(|| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        (t ^ ((std::process::id() as u128) << 64)).to_le_bytes()
    });
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

pub fn new_id() -> String {
    let b = random_bytes::<4>().unwrap_or_else(|| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut b = [0u8; 4];
        b.copy_from_slice(&t.as_nanos().to_le_bytes()[..4]);
        b
    });
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `N` bytes from `/dev/urandom`; None when it cannot be read (callers fall back to time).
fn random_bytes<const N: usize>() -> Option<[u8; N]> {
    let mut b = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .ok()?;
    Some(b)
}

#[derive(Debug, Clone)]
pub struct Store {
    pub workdir: PathBuf,
    dir: PathBuf,
    /// protoagent home: the session logs live there
    home: PathBuf,
}

impl Store {
    pub fn open_in(home: &Path, workdir: &str) -> Result<Self> {
        let abs = std::fs::canonicalize(workdir).unwrap_or_else(|_| PathBuf::from(workdir));
        let dir = abs.join(ASSIGNMENTS_DIR);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        ensure_gitignore(&abs)?;
        Ok(Self {
            workdir: abs,
            dir,
            home: home.to_path_buf(),
        })
    }

    fn path(&self, id: &str) -> PathBuf {
        assignment_file(&self.workdir, id)
    }

    /// Only the daemon writes assignments (clients go through `core::client::daemon`); tests may too.
    pub fn save(&self, a: &Assignment) -> Result<()> {
        let mut a = a.clone();
        a.touch_updated();
        let data = serde_json::to_vec_pretty(&a)?;
        crate::paths::atomic_write(&self.path(&a.id), &data)
    }

    pub fn list(&self) -> Result<Vec<Assignment>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            // `<id>.extracted.json`, `<id>.stats.json`: ids are hex (`new_id`), never dotted
            if p.file_stem()
                .is_some_and(|s| s.to_string_lossy().contains('.'))
            {
                continue;
            }
            if let Ok(d) = std::fs::read(&p) {
                if let Ok(a) = serde_json::from_slice::<Assignment>(&d) {
                    if !a.id.is_empty() {
                        out.push(a);
                    }
                }
            }
        }
        // by creation time, not update time — otherwise the list jumps on every activity
        out.sort_by(|x, y| (&y.created_at, &y.id).cmp(&(&x.created_at, &x.id)));
        // then the manual order; ids not in it (new ones) go first, newest first
        let order = self.order();
        if !order.is_empty() {
            let mut pos: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::with_capacity(order.len());
            for (i, id) in order.iter().enumerate() {
                pos.entry(id.as_str()).or_insert(i + 1);
            }
            out.sort_by_key(|a| pos.get(a.id.as_str()).copied().unwrap_or(0));
        }
        Ok(out)
    }

    fn order_path(&self) -> PathBuf {
        self.dir.join(ORDER_FILE)
    }

    /// The manual order of the assignments, as every client shows it; empty when never set.
    pub fn order(&self) -> Vec<String> {
        std::fs::read(self.order_path())
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    /// Only the daemon writes it (`Request::AssignmentOrder`), like the assignments.
    pub fn set_order(&self, ids: &[String]) -> Result<()> {
        crate::paths::atomic_write(&self.order_path(), &serde_json::to_vec(ids)?)
    }

    pub fn get(&self, key: &str) -> Result<Assignment> {
        if let Ok(d) = std::fs::read(self.path(key)) {
            if let Ok(a) = serde_json::from_slice::<Assignment>(&d) {
                if !a.id.is_empty() {
                    return Ok(a);
                }
            }
        }
        for a in self.list()? {
            if a.name == key {
                return Ok(a);
            }
        }
        bail!("assignment \"{key}\" not found")
    }

    pub fn name_taken(&self, name: &str) -> bool {
        self.list()
            .unwrap_or_default()
            .iter()
            .any(|a| a.name == name)
    }

    /// All assignment data on disk: JSON, artifacts, stats, output history.
    /// Shared list for both dashboard size reporting and deletion so they stay in sync.
    pub fn data_files(&self, id: &str) -> Vec<PathBuf> {
        let mut v = vec![
            self.path(id),
            self.dir.join(format!("{id}.extracted.json")),
            crate::extract::history_marker(&self.dir.join(format!("{id}.extracted.json"))),
            self.dir.join(format!("{id}.stats.json")),
            crate::summary::path(&self.workdir, id),
        ];
        v.extend(crate::paths::session_logs(
            &crate::paths::logs_dir(&self.home),
            id,
        ));
        v
    }

    /// Disk usage of the assignment (bytes).
    pub fn data_bytes(&self, id: &str) -> u64 {
        self.data_files(id)
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum()
    }

    /// Delete the assignment and all its data, including logs (in case the daemon is
    /// unreachable and did not remove them itself). The conversation in the agent's own store is untouched.
    pub fn delete(&self, key: &str) -> Result<Assignment> {
        let a = self.get(key)?;
        std::fs::remove_file(self.path(&a.id))?;
        for p in self.data_files(&a.id) {
            let _ = std::fs::remove_file(p);
        }
        Ok(a)
    }
}

// ——— project.json ———

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// The file of assignment `id` of the project at `workdir`.
pub fn assignment_file(workdir: &Path, id: &str) -> PathBuf {
    workdir.join(ASSIGNMENTS_DIR).join(format!("{id}.json"))
}

/// Assignment `id` read as is, creating nothing (`Store::open_in` makes the folders);
/// None when the file is missing or unreadable.
pub fn read_assignment(workdir: &Path, id: &str) -> Option<Assignment> {
    let data = std::fs::read(assignment_file(workdir, id)).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn project_info_path(workdir: &str) -> PathBuf {
    Path::new(workdir).join(".protoagent").join("project.json")
}

pub fn project_exists(workdir: &str) -> bool {
    project_info_path(workdir).is_file()
}

pub fn project_load(workdir: &str) -> Result<ProjectInfo> {
    let mut info: ProjectInfo =
        serde_json::from_slice(&std::fs::read(project_info_path(workdir))?)?;
    if info.name.is_empty() {
        info.name = Path::new(workdir)
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
    }
    Ok(info)
}

pub fn project_init(workdir: &str, name: &str, description: &str) -> Result<ProjectInfo> {
    let abs = std::fs::canonicalize(workdir).unwrap_or_else(|_| PathBuf::from(workdir));
    let name = if name.is_empty() {
        Path::new(&abs)
            .file_name()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        name.to_string()
    };
    let info = ProjectInfo {
        name,
        description: description.into(),
    };
    std::fs::create_dir_all(abs.join(ASSIGNMENTS_DIR))?;
    ensure_gitignore(&abs)?;
    crate::paths::atomic_write(
        &project_info_path(&abs.to_string_lossy()),
        serde_json::to_vec_pretty(&info)?.as_slice(),
    )?;
    Ok(info)
}

/// `.protoagent/` is shared through git (project.json, roles.json, pipelines/, steps/, agents.d/);
/// its own `.gitignore` keeps the machine-local state out. Written once: the user may edit it.
const GITIGNORE: &str = "\
# machine-local state; everything else in .protoagent/ is shared
/assignments/
/runs/
/worktrees/
*.bad
*.tmp.*
";

fn ensure_gitignore(workdir: &Path) -> Result<()> {
    let p = workdir.join(".protoagent").join(".gitignore");
    if !p.exists() {
        crate::paths::atomic_write(&p, GITIGNORE.as_bytes())?;
    }
    Ok(())
}

pub fn validate_workdir(path: &str) -> Result<PathBuf> {
    let abs = std::fs::canonicalize(path).context("canonicalize")?;
    if !abs.is_dir() {
        bail!("not a directory: {}", abs.display());
    }
    if !project_exists(&abs.to_string_lossy()) {
        bail!("no .protoagent in {}", abs.display());
    }
    Ok(abs)
}

/// Lists visible subdirectories of `raw` (expanding `~` against `home`), marking ones that
/// already contain `.protoagent/project.json`.
pub fn list_dirs(home: &Path, raw: &str) -> Result<protoagent_protocol::DirListing> {
    let trimmed = raw.trim();
    let target = if trimmed.is_empty() || trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    };
    let resolved = std::fs::canonicalize(&target).unwrap_or(target);
    let mut dirs = Vec::new();
    let mut project_dirs = Vec::new();
    for entry in std::fs::read_dir(&resolved)
        .with_context(|| format!("read directory {}", resolved.display()))?
    {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if project_exists(&path.to_string_lossy()) {
                project_dirs.push(name.clone());
            }
            dirs.push(name);
        }
    }
    dirs.sort_by_key(|d| d.to_lowercase());
    project_dirs.sort_by_key(|d| d.to_lowercase());
    let parent = resolved
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());
    Ok(protoagent_protocol::DirListing {
        path: resolved.to_string_lossy().to_string(),
        parent,
        dirs,
        project_dirs,
    })
}

// ——— recents ———

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecentEntry {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub last_opened: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Recent {
    #[serde(default)]
    pub projects: Vec<RecentEntry>,
}

/// General pseudo-project: `~/.protoagent/general/` (SPEC 3.2).
/// General is the home folder: agents run in `~`, and their history there is visible.
/// Its `.protoagent/` coincides with protoagent home (assignments live in `~/.protoagent/assignments`).
/// For a custom PROTOAGENT_HOME (tests, second home) — keep the old location and leave `$HOME` alone.
pub fn general_dir(home: &Path) -> PathBuf {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && Path::new(&h).join(".protoagent") == home => PathBuf::from(h),
        _ => home.join("general"),
    }
}

pub fn general_store(home: &Path) -> Result<Store> {
    let dir = general_dir(home);
    std::fs::create_dir_all(&dir)?;
    if !project_exists(&dir.to_string_lossy()) {
        project_init(&dir.to_string_lossy(), "General", "default workspace")?;
    }
    Store::open_in(home, &dir.to_string_lossy())
}

/// Budget suggestion from peak usage (p95-like headroom).
#[allow(clippy::manual_div_ceil)]
pub fn suggest_budget(peak_mb: u64) -> (String, String) {
    let step = 256u64;
    let high_mb = (peak_mb * 125 / 100).div_ceil(step) * step;
    let max_mb = (high_mb * 125 / 100).div_ceil(step) * step;
    (format!("{high_mb}M"), format!("{max_mb}M"))
}

/// `<home>/recent.json`; missing or damaged = no recents.
pub fn recent_load(home: &Path) -> Recent {
    let p = home.join("recent.json");
    std::fs::read(&p)
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

/// Drops `workdir` from the recents; the folder and its `.protoagent` stay. Opening the
/// project again brings it back. `false`: it was not there.
pub fn recent_remove(home: &Path, workdir: &str) -> Result<bool> {
    let mut r = recent_load(home);
    let n = r.projects.len();
    r.projects.retain(|e| e.path != workdir);
    if r.projects.len() == n {
        return Ok(false);
    }
    crate::paths::atomic_write(
        &home.join("recent.json"),
        serde_json::to_vec_pretty(&r)?.as_slice(),
    )?;
    Ok(true)
}

pub fn recent_add(home: &Path, workdir: &str, info: &ProjectInfo) -> Result<()> {
    let mut r = recent_load(home);
    r.projects.retain(|e| e.path != workdir);
    r.projects.insert(
        0,
        RecentEntry {
            path: workdir.into(),
            name: info.name.clone(),
            description: info.description.clone(),
            last_opened: protoagent_protocol::now_rfc3339(),
        },
    );
    r.projects.truncate(20);
    crate::paths::atomic_write(
        &home.join("recent.json"),
        serde_json::to_vec_pretty(&r)?.as_slice(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_preserves_order_json_with_unlisted_and_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "pa_store_order_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let repo = root.join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let wd = std::fs::canonicalize(&repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let store = Store::open_in(&home, &wd).unwrap();

        for (i, id) in ["a1", "a2", "a3", "a4", "a5"].iter().enumerate() {
            store
                .save(&Assignment {
                    id: (*id).into(),
                    name: (*id).into(),
                    workdir: wd.clone(),
                    created_at: format!("2026-12-0{}T00:00:00Z", i + 1),
                    ..Default::default()
                })
                .unwrap();
        }
        store
            .set_order(&["a4".into(), "a2".into(), "a4".into(), "a1".into()])
            .unwrap();

        let ids: Vec<String> = store.list().unwrap().into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["a5", "a3", "a4", "a2", "a1"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
