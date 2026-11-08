use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const ASSIGNMENTS_DIR: &str = ".protoagent/assignments";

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
    /// Ad-hoc сессия: без роли, авто-имя <agent>-xxxx; пинится в роль.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adhoc: bool,
    /// доп. аргументы агента (модель, effort, bypass) — к каждому запуску и resume
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// начальный контекст: позиционный prompt, только при первом запуске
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
    /// resume/fork). The prompt goes before the args: a variadic option such as Claude's
    /// `--add-dir <dirs...>` would take a prompt after it as one more value.
    pub fn cmd_suffix(&self, fresh: bool) -> String {
        let prompt = Some(&self.prompt).filter(|p| fresh && !p.trim().is_empty());
        prompt
            .into_iter()
            .chain(&self.args)
            .map(|a| format!(" {}", crate::budgets::shell_quote(a)))
            .collect()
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
    /// Статус для показа: демон — источник правды о процессе. Демон сессию не
    /// знает → она не запущена, даже если в файле осталось "running".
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

/// UUID v4 (для профилей, назначающих session id сами, напр. claude --session-id).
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

/// `~/.protoagent/index.json`: every assignment across projects. Fields are declared in
/// alphabetical order, so the file is byte-for-byte what the old `serde_json::Value` wrote.
#[derive(Debug, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    assignments: Vec<IndexEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(default = "index_version")]
    version: u32,
}

impl Default for Index {
    fn default() -> Self {
        Index {
            assignments: Vec::new(),
            updated_at: None,
            version: index_version(),
        }
    }
}

fn index_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct IndexEntry {
    agent: String,
    agent_session_id: String,
    file: PathBuf,
    id: String,
    name: String,
    status: AssignmentStatus,
    updated_at: String,
    workdir: PathBuf,
}

impl IndexEntry {
    fn update_from(&mut self, a: &Assignment) {
        self.name = a.name.clone();
        self.agent = a.agent.clone();
        self.agent_session_id = a.agent_session_id.clone();
        self.status = a.status;
        self.updated_at = a.updated_at.clone();
    }
}

fn write_index(path: &Path, idx: &Index) -> Result<()> {
    crate::paths::atomic_write(path, &serde_json::to_vec_pretty(idx)?)
}

/// Эксклюзивный flock на index.lock; снимается при drop файла.
fn lock_index(home: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(home)?;
    crate::paths::lock_file(&home.join("index.lock"))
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
    /// protoagent home: the global index and the session logs live there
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
        crate::paths::atomic_write(&self.path(&a.id), &data)?;
        self.sync_index(&a)
    }

    fn sync_index(&self, a: &Assignment) -> Result<()> {
        let _lock = lock_index(&self.home)?;
        let idx_path = self.home.join("index.json");

        let mut idx: Index = crate::paths::read_json_or_set_aside(&idx_path).unwrap_or_default();
        let mut entry = IndexEntry {
            id: a.id.clone(),
            workdir: self.workdir.clone(),
            file: self.path(&a.id),
            ..Default::default()
        };
        entry.update_from(a);
        match idx
            .assignments
            .iter_mut()
            .find(|e| e.id == a.id && e.workdir == self.workdir)
        {
            Some(e) => *e = entry,
            None => idx.assignments.push(entry),
        }
        idx.updated_at = Some(protoagent_protocol::now_rfc3339());
        write_index(&idx_path, &idx)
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
        // по созданию, не по обновлению — иначе список прыгает при каждой активности
        out.sort_by(|x, y| (&y.created_at, &y.id).cmp(&(&x.created_at, &x.id)));
        Ok(out)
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

    /// Все данные задания на диске: JSON, артефакты, статистика, история вывода.
    /// Один список и для размера в дашборде, и для удаления — не разойдутся.
    pub fn data_files(&self, id: &str) -> Vec<PathBuf> {
        let mut v = vec![
            self.path(id),
            self.dir.join(format!("{id}.extracted.json")),
            crate::extract::history_marker(&self.dir.join(format!("{id}.extracted.json"))),
            self.dir.join(format!("{id}.stats.json")),
        ];
        v.extend(crate::paths::session_logs(
            &crate::paths::logs_dir(&self.home),
            id,
        ));
        v
    }

    /// Сколько задание занимает на диске (байты).
    pub fn data_bytes(&self, id: &str) -> u64 {
        self.data_files(id)
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum()
    }

    /// Удаление задания со всеми его данными, включая логи (на случай, если демон
    /// недоступен и сам их не стёр). Разговор в хранилище самого агента не трогается.
    pub fn delete(&self, key: &str) -> Result<Assignment> {
        let a = self.get(key)?;
        std::fs::remove_file(self.path(&a.id))?;
        for p in self.data_files(&a.id) {
            let _ = std::fs::remove_file(p);
        }
        self.remove_from_index(&a.id)?;
        Ok(a)
    }

    fn remove_from_index(&self, id: &str) -> Result<()> {
        let _lock = lock_index(&self.home)?;
        let idx_path = self.home.join("index.json");
        let Some(mut idx) = crate::paths::read_json_or_set_aside::<Index>(&idx_path) else {
            return Ok(());
        };
        idx.assignments
            .retain(|e| !(e.id == id && e.workdir == self.workdir));
        write_index(&idx_path, &idx)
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

/// Сверка глобального индекса с файлами в папках: битые записи удаляются,
/// поля обновляются из файлов. Возвращает (kept, dropped).
pub fn index_reconcile(home: &Path) -> Result<(usize, usize)> {
    let _lock = lock_index(home)?;
    let idx_path = home.join("index.json");

    let mut idx: Index = crate::paths::read_json_or_set_aside(&idx_path).unwrap_or_default();
    let mut out: Vec<IndexEntry> = Vec::new();
    let mut dropped = 0usize;
    for mut e in std::mem::take(&mut idx.assignments) {
        let data = match std::fs::read(&e.file) {
            Ok(d) => d,
            Err(_) => {
                dropped += 1;
                continue;
            }
        };
        let a: Assignment = match serde_json::from_slice::<Assignment>(&data) {
            Ok(a) if !a.id.is_empty() => a,
            _ => {
                dropped += 1;
                continue;
            }
        };
        e.update_from(&a);
        out.push(e);
    }
    let kept = out.len();
    idx.assignments = out;
    idx.updated_at = Some(protoagent_protocol::now_rfc3339());
    write_index(&idx_path, &idx)?;
    Ok((kept, dropped))
}

/// Псевдо-проект General: `~/.protoagent/general/` (SPEC 3.2).
/// General — домашняя папка: агенты запускаются в `~`, видна их история оттуда.
/// Его `.protoagent/` совпадает с домом protoagent (задания — в `~/.protoagent/assignments`).
/// Нестандартный PROTOAGENT_HOME (тесты, второй дом) — прежнее место, `$HOME` не трогаем.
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

/// Предложение бюджета по пику (p95-подобный запас).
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
    fn index_written_by_old_code_round_trips() {
        // exactly what the old `serde_json::Value` code wrote (sync_index + updated_at)
        let mut old = serde_json::json!({"version": 1, "assignments": [
            {
                "id": "a1", "name": "job", "agent": "claude", "agent_session_id": "",
                "workdir": "/w", "status": "running", "file": "/w/.protoagent/assignments/a1.json",
                "updated_at": "2026-01-01T00:00:00Z",
            },
            {
                "id": "a2", "name": "q", "agent": "opencode", "agent_session_id": "ses_1",
                "workdir": "/v", "status": "created", "file": "/v/.protoagent/assignments/a2.json",
                "updated_at": "t",
            },
        ]});
        old["updated_at"] = serde_json::json!("2026-01-02T00:00:00Z");
        let bytes = serde_json::to_vec_pretty(&old).unwrap();
        let idx: Index = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(idx.assignments[1].status, AssignmentStatus::Created);
        assert_eq!(serde_json::to_vec_pretty(&idx).unwrap(), bytes);
    }
}
