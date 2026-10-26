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
    /// Ad-hoc сессия: без роли, авто-имя quick-xxxx; пинится в роль.
    #[serde(default, skip_serializing_if = "is_false")]
    pub adhoc: bool,
    /// доп. аргументы агента (модель, effort, bypass) — к каждому запуску и resume
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// начальный контекст: позиционный prompt, только при первом запуске
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
}

impl Assignment {
    /// Хвост команды агента в кавычках для `sh -c`; `fresh` — запуск с нуля (не resume/fork).
    pub fn cmd_suffix(&self, fresh: bool) -> String {
        let mut out: String = self
            .args
            .iter()
            .map(|a| format!(" {}", crate::budgets::shell_quote(a)))
            .collect();
        if fresh && !self.prompt.trim().is_empty() {
            out += &format!(" {}", crate::budgets::shell_quote(&self.prompt));
        }
        out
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
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_err()
    {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        b = (t ^ ((std::process::id() as u128) << 64)).to_le_bytes();
    }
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

/// Эксклюзивный flock на index.lock; снимается при drop файла.
fn lock_index() -> Result<std::fs::File> {
    let home = crate::paths::home();
    std::fs::create_dir_all(&home)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("index.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn new_id() -> String {
    let mut b = [0u8; 4];
    let f = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    if f.is_err() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        b.copy_from_slice(&t.as_nanos().to_le_bytes()[..4]);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Debug, Clone)]
pub struct Store {
    pub workdir: PathBuf,
    dir: PathBuf,
}

impl Store {
    pub fn open(workdir: &str) -> Result<Self> {
        let abs = std::fs::canonicalize(workdir).unwrap_or_else(|_| PathBuf::from(workdir));
        let dir = abs.join(ASSIGNMENTS_DIR);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        Ok(Self { workdir: abs, dir })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Only the daemon writes assignments (clients go through `core::daemon`); tests may too.
    pub fn save(&self, a: &Assignment) -> Result<()> {
        let mut a = a.clone();
        a.touch_updated();
        let data = serde_json::to_vec_pretty(&a)?;
        crate::paths::atomic_write(&self.path(&a.id), &data)?;
        self.sync_index(&a)
    }

    fn sync_index(&self, a: &Assignment) -> Result<()> {
        let _lock = lock_index()?;
        let idx_path = crate::paths::home().join("index.json");

        let mut idx = crate::paths::read_json_or_set_aside::<serde_json::Value>(&idx_path)
            .unwrap_or(serde_json::json!({"version": 1, "assignments": []}));
        if idx["assignments"].is_null() {
            idx["assignments"] = serde_json::json!([]);
        }
        let list = idx["assignments"].as_array_mut().unwrap();
        let entry = serde_json::json!({
            "id": a.id, "name": a.name, "agent": a.agent,
            "agent_session_id": a.agent_session_id,
            "workdir": self.workdir, "status": a.status,
            "file": self.path(&a.id), "updated_at": a.updated_at,
        });
        let mut replaced = false;
        for e in list.iter_mut() {
            if e["id"] == a.id && e["workdir"] == self.workdir.to_string_lossy().as_ref() {
                *e = entry.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            list.push(entry);
        }
        idx["updated_at"] = serde_json::json!(protoagent_protocol::now_rfc3339());
        crate::paths::atomic_write(
            Path::new(&idx_path),
            serde_json::to_vec_pretty(&idx)?.as_slice(),
        )?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Assignment>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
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
            self.dir.join(format!("{id}.stats.json")),
        ];
        v.extend(crate::paths::session_logs(&crate::paths::logs_dir(), id));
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
        let _lock = lock_index()?;
        let idx_path = crate::paths::home().join("index.json");
        let Some(mut idx) = crate::paths::read_json_or_set_aside::<serde_json::Value>(&idx_path)
        else {
            return Ok(());
        };
        if let Some(list) = idx["assignments"].as_array_mut() {
            list.retain(|e| {
                !(e["id"] == id && e["workdir"] == self.workdir.to_string_lossy().as_ref())
            });
        }
        crate::paths::atomic_write(
            Path::new(&idx_path),
            serde_json::to_vec_pretty(&idx)?.as_slice(),
        )?;
        Ok(())
    }
}

pub fn now() -> String {
    protoagent_protocol::now_rfc3339()
}

// ——— project.json ———

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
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
    std::fs::create_dir_all(abs.join(".protoagent").join("assignments"))?;
    crate::paths::atomic_write(
        &project_info_path(&abs.to_string_lossy()),
        serde_json::to_vec_pretty(&info)?.as_slice(),
    )?;
    Ok(info)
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
pub fn index_reconcile() -> Result<(usize, usize)> {
    let _lock = lock_index()?;
    let idx_path = crate::paths::home().join("index.json");

    let mut idx: serde_json::Value = crate::paths::read_json_or_set_aside(&idx_path)
        .unwrap_or(serde_json::json!({"version":1,"assignments":[]}));
    let empty = serde_json::json!([]);
    let list = idx["assignments"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| empty.as_array().unwrap().clone());
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut dropped = 0usize;
    for e in &list {
        let file = e["file"].as_str().unwrap_or("");
        let data = match std::fs::read(file) {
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
        let mut e = e.clone();
        e["name"] = serde_json::json!(a.name);
        e["agent"] = serde_json::json!(a.agent);
        e["agent_session_id"] = serde_json::json!(a.agent_session_id);
        e["status"] = serde_json::json!(a.status);
        e["updated_at"] = serde_json::json!(a.updated_at);
        out.push(e);
    }
    idx["assignments"] = serde_json::json!(out);
    idx["updated_at"] = serde_json::json!(protoagent_protocol::now_rfc3339());
    crate::paths::atomic_write(
        Path::new(&idx_path),
        serde_json::to_vec_pretty(&idx)?.as_slice(),
    )?;
    Ok((out.len(), dropped))
}

/// Псевдо-проект General: `~/.protoagent/general/` (SPEC 3.2).
/// General — домашняя папка: агенты запускаются в `~`, видна их история оттуда.
/// Его `.protoagent/` совпадает с домом protoagent (задания — в `~/.protoagent/assignments`).
/// Нестандартный PROTOAGENT_HOME (тесты, второй дом) — прежнее место, `$HOME` не трогаем.
pub fn general_dir() -> PathBuf {
    let home = crate::paths::home();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && Path::new(&h).join(".protoagent") == home => PathBuf::from(h),
        _ => home.join("general"),
    }
}

pub fn general_store() -> Result<Store> {
    let dir = general_dir();
    std::fs::create_dir_all(&dir)?;
    if !project_exists(&dir.to_string_lossy()) {
        project_init(&dir.to_string_lossy(), "General", "default workspace")?;
    }
    Store::open(&dir.to_string_lossy())
}

/// Предложение бюджета по пику (p95-подобный запас).
#[allow(clippy::manual_div_ceil)]
pub fn suggest_budget(peak_mb: u64) -> (String, String) {
    let step = 256u64;
    let high_mb = (peak_mb * 125 / 100).div_ceil(step) * step;
    let max_mb = (high_mb * 125 / 100).div_ceil(step) * step;
    (format!("{high_mb}M"), format!("{max_mb}M"))
}

pub fn recent_load() -> Recent {
    let p = crate::paths::home().join("recent.json");
    std::fs::read(&p)
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

pub fn recent_add(workdir: &str, info: &ProjectInfo) -> Result<()> {
    let mut r = recent_load();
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
    let p = crate::paths::home().join("recent.json");
    crate::paths::atomic_write(Path::new(&p), serde_json::to_vec_pretty(&r)?.as_slice())
}
