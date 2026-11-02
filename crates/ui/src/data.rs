//! Данные экранов (чтение папок проектов + список демона) и состояние окна
//! между запусками. Всё здесь блокирующее — вызывается из `Task::perform`.

use protoagent_core::store::{project_exists, Assignment, ProjectInfo, Store};
use protoagent_protocol::SessionInfo;
pub use protoagent_ui_lib::model::{session_state, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone)]
pub struct UiArtifact {
    pub assign: String,
    pub kind: String,
    pub text: String,
    pub url: String,
    pub count: u32,
    /// the session opened this PR itself
    pub created: bool,
    /// the transcript proves it: GitHub's "not found" means no access, not junk
    pub proven: bool,
}

#[derive(Debug, Clone)]
pub struct ProfileInfo {
    pub name: String,
    /// memory_max профиля (с проектными наложениями), None = без лимита
    pub mem_max: Option<String>,
    /// профиль узнаёт session id (детект или назначение при запуске)
    pub detects: bool,
    /// умеет продолжить чужой разговор копией (шаблон `fork`)
    pub forks: bool,
}

#[derive(Default, Clone, Debug)]
pub struct ProjectState {
    pub path: String,
    pub info: ProjectInfo,
    pub assignments: Vec<Assignment>,
    pub daemon_status: Vec<SessionInfo>,
    pub artifacts: Vec<UiArtifact>,
    /// пик памяти по заданию (КБ): максимум из stats.json и живого значения демона
    pub peaks: HashMap<String, u64>,
    /// CPU (мс) завершённых запусков задания из stats.json
    pub cpu_hist: HashMap<String, u64>,
    /// место на диске по заданию (байты): логи, артефакты, статистика, JSON
    pub data_bytes: HashMap<String, u64>,
    pub profiles: Vec<ProfileInfo>,
    /// разговоры из хранилищ агентов для этой папки, ещё не привязанные к
    /// заданию: (профиль, сессия) — их можно открыть (resume)
    pub history: Vec<(String, protoagent_core::detect::AgentSession)>,
    /// заголовки разговоров, привязанных к заданиям: agent_session_id → title
    pub titles: HashMap<String, String>,
    /// assignment ids with an open PR of their own (`App::gh`, all sessions)
    pub review: std::collections::HashSet<String>,
    pub roles: Vec<protoagent_core::roles::Role>,
    /// current branch of the sessions whose assignment records none, by assignment id
    pub branches: HashMap<String, String>,
}

impl ProjectState {
    /// One of the five session states for the status dot and the state word.
    pub fn dot_status(&self, a: &Assignment) -> SessionState {
        session_state(self.info_of(&a.id), self.review.contains(&a.id))
    }
    pub fn info_of(&self, id: &str) -> Option<&SessionInfo> {
        self.daemon_status.iter().find(|i| i.name == id)
    }
    /// The session of this role that is alive now.
    pub fn live_of(&self, role: &str) -> Option<&Assignment> {
        self.assignments.iter().find(|a| {
            a.role == role
                && self.info_of(&a.id).is_some_and(|i| {
                    matches!(
                        i.status,
                        protoagent_protocol::Status::Running
                            | protoagent_protocol::Status::Restarting
                    )
                })
        })
    }
    pub fn mem_max(&self, agent: &str) -> Option<&str> {
        self.profiles
            .iter()
            .find(|p| p.name == agent)
            .and_then(|p| p.mem_max.as_deref())
    }
}

/// Карточка проекта на Home / пункт рельса.
#[derive(Debug, Clone, Default)]
pub struct HomeCard {
    pub path: String,
    pub name: String,
    pub desc: String,
    pub general: bool,
    pub opened: String,
    pub running: usize,
    /// running sessions that wait for the user (counted in `running` too)
    pub waiting: usize,
    pub failed: usize,
    pub total: usize,
    /// the project's sessions in store order (live status comes from the daemon watch)
    pub assignments: Vec<Assignment>,
}

#[derive(Debug, Clone, Default)]
pub struct HomeData {
    pub cards: Vec<HomeCard>,
    pub daemon_ok: bool,
    pub health: Option<protoagent_protocol::Health>,
}

impl HomeData {
    pub fn running(&self) -> usize {
        self.cards.iter().map(|c| c.running).sum()
    }
    pub fn waiting(&self) -> usize {
        self.cards.iter().map(|c| c.waiting).sum()
    }
    pub fn failed(&self) -> usize {
        self.cards.iter().map(|c| c.failed).sum()
    }
    pub fn total(&self) -> usize {
        self.cards.iter().map(|c| c.total).sum()
    }
}

/// Канонический путь General (ключ проекта в UI такой же, как у validate_workdir).
pub fn general_path() -> String {
    let d = protoagent_core::store::general_dir();
    std::fs::canonicalize(&d)
        .unwrap_or(d)
        .to_string_lossy()
        .to_string()
}

/// General + недавние проекты со счётчиками статусов (папки — источник правды).
/// `daemon` — the last session list pushed by the daemon watch.
pub fn load_home(daemon: Vec<SessionInfo>) -> HomeData {
    // once per UI run: load_home runs every Tick and reconcile rewrites index.json;
    // best effort, a stale index only shows a stale list
    static RECONCILE: std::sync::Once = std::sync::Once::new();
    RECONCILE.call_once(|| {
        let _ = protoagent_core::store::index_reconcile();
    });
    let health = protoagent_protocol::client::Connection::connect()
        .and_then(|mut c| c.call(&protoagent_protocol::Request::Health));
    let daemon_ok = health.is_ok();
    let health = health
        .ok()
        .and_then(|r| r.data)
        .and_then(|d| serde_json::from_value(d).ok());

    let mut cards = Vec::new();
    if let Ok(g) = protoagent_core::store::general_store() {
        cards.push(card(
            &general_path(),
            "General",
            "default workspace — ask anything, no project folder required",
            true,
            "",
            &g,
            &daemon,
        ));
    }
    for e in protoagent_core::store::recent_load().projects {
        // папку удалили/переименовали — не воскрешаем (Store::open создал бы её)
        if e.path == general_path() || !project_exists(&e.path) {
            continue;
        }
        if let Ok(store) = Store::open(&e.path) {
            cards.push(card(
                &e.path,
                &e.name,
                &e.description,
                false,
                &e.last_opened,
                &store,
                &daemon,
            ));
        }
    }
    HomeData {
        cards,
        daemon_ok,
        health,
    }
}

fn card(
    path: &str,
    name: &str,
    desc: &str,
    general: bool,
    opened: &str,
    store: &Store,
    daemon: &[SessionInfo],
) -> HomeCard {
    let list = store.list().unwrap_or_default();
    let statuses: Vec<String> = list.iter().map(|a| a.effective_status(daemon)).collect();
    let in_state = |s| count_state(&list, daemon, s);
    HomeCard {
        path: path.into(),
        name: name.into(),
        desc: desc.into(),
        general,
        opened: if general { "".into() } else { rel_time(opened) },
        running: in_state(SessionState::Running),
        waiting: in_state(SessionState::Waiting),
        failed: statuses
            .iter()
            .filter(|s| protoagent_ui_lib::theme::is_failed(s))
            .count(),
        total: list.len(),
        assignments: list,
    }
}

/// Sessions in state `s`, as their rows show it: an alive agent between turns is not running.
fn count_state(list: &[Assignment], daemon: &[SessionInfo], s: SessionState) -> usize {
    list.iter()
        .filter(|a| session_state(daemon.iter().find(|i| i.name == a.id), false) == s)
        .count()
}

/// Открытие проекта: валидирует, обновляет recents, читает задания и статусы.
pub fn open_project(path: &str) -> anyhow::Result<ProjectState> {
    let general = path == general_path();
    if general {
        protoagent_core::store::general_store()?;
    }
    let abs = protoagent_core::store::validate_workdir(path)?;
    let abs_str = abs.to_string_lossy().to_string();
    let info = protoagent_core::store::project_load(&abs_str)?;
    if !general {
        protoagent_core::store::recent_add(&abs_str, &info)?;
    }
    refresh_state(&abs_str)
}

impl ProjectState {
    /// Session statuses pushed by the daemon; peaks only grow.
    pub fn set_sessions(&mut self, sessions: &[SessionInfo]) {
        for i in sessions {
            let p = self.peaks.entry(i.name.clone()).or_default();
            *p = (*p).max(i.peak_kb);
        }
        self.daemon_status = sessions.to_vec();
    }
}

pub fn refresh_state(path: &str) -> anyhow::Result<ProjectState> {
    let info = protoagent_core::store::project_load(path)?;
    let store = Store::open(path)?;
    let assignments = store.list()?;
    let (artifacts, peaks, cpu_hist) = collect_extras(&store, &assignments);
    let data_bytes = assignments
        .iter()
        .map(|a| (a.id.clone(), store.data_bytes(&a.id)))
        .collect();
    let branches = live_branches(&assignments);
    let full = protoagent_core::profiles::load_all(Some(&store.workdir)).0;
    let (history, titles) = agent_history(&full, path, &assignments);
    let profiles = full
        .into_iter()
        .map(|p| ProfileInfo {
            detects: p.detect.kind != protoagent_core::profiles::DetectKind::None
                || p.launch.contains("{session_id}"),
            forks: !p.fork.is_empty(),
            mem_max: p
                .budgets
                .memory_max
                .filter(|m| protoagent_core::budgets::parse_size(m).is_some()),
            name: p.name,
        })
        .collect();
    Ok(ProjectState {
        path: path.into(),
        info,
        assignments,
        daemon_status: Vec::new(), // filled from the daemon watch (`set_sessions`)
        artifacts,
        peaks,
        cpu_hist,
        data_bytes,
        profiles,
        history,
        titles,
        review: Default::default(),
        roles: protoagent_core::roles::load(path),
        branches,
    })
}

/// The checked-out branch of every session without a recorded one; one `git` per folder.
fn live_branches(assignments: &[Assignment]) -> HashMap<String, String> {
    let mut by_cwd: HashMap<&str, Option<String>> = HashMap::new();
    assignments
        .iter()
        .filter(|a| a.branch.is_empty())
        .filter_map(|a| {
            let b = by_cwd.entry(a.cwd()).or_insert_with(|| {
                protoagent_core::github::branch_of(std::path::Path::new(a.cwd()))
            });
            Some((a.id.clone(), b.clone()?))
        })
        .collect()
}

/// Разговоры агентов в этой папке, которых нет среди заданий (свежие первыми).
fn agent_history(
    profiles: &[protoagent_core::profiles::Profile],
    workdir: &str,
    assignments: &[Assignment],
) -> (
    Vec<(String, protoagent_core::detect::AgentSession)>,
    HashMap<String, String>,
) {
    let linked: std::collections::HashSet<&str> = assignments
        .iter()
        .map(|a| a.agent_session_id.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut titles = HashMap::new();
    let mut out: Vec<_> = profiles
        .iter()
        .filter(|p| p.detect.kind != protoagent_core::profiles::DetectKind::None)
        .flat_map(|p| {
            protoagent_core::detect::list_sessions(p, workdir)
                .into_iter()
                .map(|s| (p.name.clone(), s))
        })
        // профили-варианты одного агента смотрят в одно хранилище — без дублей
        .filter(|(_, s)| {
            if linked.contains(s.id.as_str()) {
                titles.insert(s.id.clone(), s.title.clone());
                return false;
            }
            seen.insert(s.id.clone())
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.1.updated));
    out.truncate(30);
    (out, titles)
}

/// Artifacts from the Claude transcript of `a`, re-parsed only when the file changes;
/// None = no transcript.
fn transcript_artifacts(a: &Assignment) -> Option<Vec<protoagent_core::extract::Artifact>> {
    use protoagent_core::{extract::Artifact, paths};
    type Cache = HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<Artifact>)>;
    static CACHE: std::sync::Mutex<Option<Cache>> = std::sync::Mutex::new(None);
    if a.agent_session_id.is_empty() {
        return None;
    }
    let path = paths::claude_projects_dir()
        .join(paths::claude_encode_path(&a.workdir))
        .join(format!("{}.jsonl", a.agent_session_id));
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some((t, arts)) = cache.get(&path) {
        if *t == mtime {
            return Some(arts.clone());
        }
    }
    let arts = protoagent_core::extract::transcript_artifacts(&path);
    cache.insert(path, (mtime, arts.clone()));
    Some(arts)
}

fn collect_extras(
    store: &Store,
    assignments: &[Assignment],
) -> (Vec<UiArtifact>, HashMap<String, u64>, HashMap<String, u64>) {
    let mut artifacts = Vec::new();
    let mut peaks = HashMap::new();
    let mut cpu_hist = HashMap::new();
    let base = store.workdir.join(".protoagent").join("assignments");
    for a in assignments {
        let mut arts = protoagent_core::extract::Extractor::load_artifacts(
            base.join(format!("{}.extracted.json", a.id)),
        );
        // the whole conversation from the agent's transcript, live or not
        if let Some(proven) = transcript_artifacts(a) {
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
        for art in arts {
            // files: the path inside the project
            let text = match art.text.strip_prefix(&a.workdir) {
                Some(rel) if art.kind == "file" => rel.trim_start_matches('/').to_string(),
                _ => art.text,
            };
            artifacts.push(UiArtifact {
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
            if let Ok(st) = serde_json::from_slice::<protoagent_core::stats::Stats>(&data) {
                let peak = st.runs.iter().map(|r| r.peak_mem_kb).max().unwrap_or(0);
                peaks.insert(a.id.clone(), peak);
                cpu_hist.insert(a.id.clone(), st.runs.iter().map(|r| r.cpu_ms).sum());
            }
        }
    }
    (artifacts, peaks, cpu_hist)
}

// ——— время ———

/// RFC3339 (`2026-10-23T17:06:41+02:00`) → unix-секунды.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // смещение: Z | ±HH:MM (дробные секунды пропускаем)
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match rest.as_bytes().first() {
        Some(b'+') | Some(b'-') if rest.len() >= 6 => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            sign * (rest[1..3].parse::<i64>().ok()? * 3600 + rest[4..6].parse::<i64>().ok()? * 60)
        }
        _ => 0,
    };
    // days_from_civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + se - off)
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// «now» / «5 min ago» / «2 h ago» / «yesterday» / «3 days ago».
pub fn rel_time(rfc: &str) -> String {
    match parse_rfc3339(rfc) {
        Some(t) => rel_secs(t),
        None => "—".into(),
    }
}

/// Compact age for narrow columns and rows: "now", "5m", "3h", "2d".
pub fn ago(rfc: &str) -> String {
    let Some(t) = parse_rfc3339(rfc) else {
        return "—".into();
    };
    match (now_secs() - t).max(0) {
        0..=59 => "now".into(),
        d @ 60..=3599 => format!("{}m", d / 60),
        d @ 3600..=86_399 => format!("{}h", d / 3600),
        d => format!("{}d", d / 86_400),
    }
}

pub fn rel_secs(t: i64) -> String {
    let d = (now_secs() - t).max(0);
    match d {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min ago", d / 60),
        3600..=86_399 => format!("{} h ago", d / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days ago", d / 86_400),
    }
}

// ——— состояние окна между запусками ———

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedScreen {
    #[default]
    Home,
    Project {
        path: String,
    },
    /// экран терминалов; `path`/`id` — формат до вкладок (одна сессия)
    Terminal {
        #[serde(default)]
        path: String,
        #[serde(default)]
        id: String,
    },
}

/// Раскладка панелей вкладки (дерево сплитов pane_grid).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedNode {
    Pane {
        path: String,
        id: String,
    },
    Split {
        vertical: bool,
        ratio: f32,
        a: Box<SavedNode>,
        b: Box<SavedNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub layout: SavedNode,
    /// сессия активной панели
    #[serde(default)]
    pub focus: String,
}

/// `~/.protoagent/ui.json`: где был пользователь и вид окна.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub screen: SavedScreen,
    #[serde(default = "yes")]
    pub rail_open: bool,
    #[serde(default = "yes")]
    pub inspector_open: bool,
    #[serde(default)]
    pub density: protoagent_ui_lib::theme::Density,
    #[serde(default = "default_agent")]
    pub new_agent: String,
    /// открытые терминалы: вкладки с панелями
    #[serde(default)]
    pub tabs: Vec<SavedTab>,
    #[serde(default)]
    pub active_tab: usize,
    /// масштаб интерфейса (окно настроек)
    #[serde(default = "default_scale")]
    pub scale: f64,
    /// terminal font size, px (independent of `scale`)
    #[serde(default = "default_term_font")]
    pub term_font: f32,
    /// настройки запуска новых сессий claude
    #[serde(default)]
    pub launch: LaunchOpts,
    #[serde(default = "default_rail_w")]
    pub rail_w: f32,
    #[serde(default = "default_insp_w")]
    pub insp_w: f32,
    /// ручной порядок сессий в левой панели: путь проекта → id
    #[serde(default)]
    pub order: HashMap<String, Vec<String>>,
    /// строк за щелчок колеса с зажатым Ctrl (окно настроек)
    #[serde(default = "default_ctrl_scroll")]
    pub ctrl_scroll: u32,
    /// desktop notifications (settings); off by default while "waiting for input" misfires.
    /// New key so an old saved `notify: true` doesn't turn them back on.
    #[serde(default, rename = "desktop_notify")]
    pub notify: bool,
    /// a Mac: Option + key reaches the agent as Meta (ESC b), not as the character it types
    #[serde(default = "yes")]
    pub option_as_meta: bool,
    /// manual project order in the rail and on Home (paths)
    #[serde(default)]
    pub project_order: Vec<String>,
    /// projects pinned to the top (★)
    #[serde(default)]
    pub pinned: BTreeSet<String>,
    /// projects collapsed in the rail
    #[serde(default)]
    pub collapsed: BTreeSet<String>,
    /// session id → the ready time (`model::state_since`) last seen; `model::needs_me` skips it
    #[serde(default)]
    pub seen_ready: BTreeMap<String, String>,
    /// key preset and overrides (`docs/components/keys.md`)
    #[serde(default, skip_serializing_if = "is_default_keys")]
    pub keys: crate::keys_table::KeysConfig,
}

fn is_default_keys(k: &crate::keys_table::KeysConfig) -> bool {
    *k == crate::keys_table::KeysConfig::default()
}

/// Rail/Home project order: pinned first, then the manual order, then projects not in it
/// (in load order). Paths in `order` that no longer exist are skipped.
pub fn rail_order<'a>(
    cards: &'a [HomeCard],
    order: &[String],
    pinned: &BTreeSet<String>,
) -> Vec<&'a HomeCard> {
    let mut out: Vec<&HomeCard> = cards.iter().collect();
    // stable: equal keys keep load order
    out.sort_by_key(|c| {
        (
            !pinned.contains(&c.path),
            order
                .iter()
                .position(|p| *p == c.path)
                .unwrap_or(usize::MAX),
        )
    });
    out
}

/// Sessions of a project in the manual order: ids not in `order` (new ones) go first.
pub fn ordered<'a>(list: &'a [Assignment], order: Option<&Vec<String>>) -> Vec<&'a Assignment> {
    let mut v: Vec<&Assignment> = list.iter().collect();
    if let Some(ord) = order {
        v.sort_by_key(|a| ord.iter().position(|x| *x == a.id).map_or(0, |i| i + 1));
    }
    v
}

/// Every session in rail tree order, collapsed projects included, so Ctrl+N numbers stay
/// stable when a project is folded. Used by Ctrl 1–9, Alt ↑↓ and the rail numbers.
pub fn flat_sessions<'a>(
    cards: &[&'a HomeCard],
    order: &HashMap<String, Vec<String>>,
) -> Vec<(&'a HomeCard, &'a Assignment)> {
    cards
        .iter()
        .flat_map(|c| {
            ordered(&c.assignments, order.get(&c.path))
                .into_iter()
                .map(move |a| (*c, a))
        })
        .collect()
}

pub fn default_ctrl_scroll() -> u32 {
    10
}

fn default_insp_w() -> f32 {
    280.0
}

fn default_rail_w() -> f32 {
    272.0
}

/// Настройки запуска claude (кнопка ⚙ у «New session»).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LaunchOpts {
    /// ui.json written before `Perm` has `bypass: true|false` here
    #[serde(default, alias = "bypass", deserialize_with = "perm_or_bypass")]
    pub perm: Perm,
    /// пусто — модель/effort по умолчанию агента
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    /// начальный контекст — первое сообщение агенту
    #[serde(default)]
    pub prompt: String,
    /// each new session gets its own git worktree (not a claude flag: applies to every agent)
    #[serde(default)]
    pub worktree: bool,
    /// memory limit of the session ("4G", "512M"); the daemon checks it. Empty: the profile's
    #[serde(default)]
    pub mem_max: String,
    /// shortcut: split on whitespace, no quoting; use shell-like parsing if someone needs spaces
    #[serde(default)]
    pub extra_args: String,
}

/// What claude may do without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Perm {
    Ask,
    AcceptEdits,
    #[default]
    Bypass,
}

fn perm_or_bypass<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Perm, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Perm(Perm),
        Bypass(bool),
    }
    Ok(match serde::Deserialize::deserialize(d)? {
        Stored::Perm(p) => p,
        Stored::Bypass(true) => Perm::Bypass,
        Stored::Bypass(false) => Perm::Ask,
    })
}

pub use protoagent_core::roles::claude_only;

impl LaunchOpts {
    /// Settings behind the `args` of a role, the reverse of `args`. Flags `args` does not write
    /// stay in `extra_args`.
    pub fn from_args(args: &[String], agent: &str) -> Self {
        let mut o = Self {
            perm: Perm::Ask,
            ..Default::default()
        };
        let mut rest = Vec::new();
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            if !claude_only(agent) {
                rest.push(a.as_str());
                continue;
            }
            match a.as_str() {
                protoagent_core::daemon::SKIP_PERMISSIONS => o.perm = Perm::Bypass,
                "--permission-mode" if it.peek().is_some_and(|v| *v == "acceptEdits") => {
                    it.next();
                    o.perm = Perm::AcceptEdits;
                }
                "--model" | "--effort" if it.peek().is_some() => {
                    let v = it.next().cloned().unwrap_or_default();
                    match a.as_str() {
                        "--model" => o.model = v,
                        _ => o.effort = v,
                    }
                }
                _ => rest.push(a),
            }
        }
        o.extra_args = rest.join(" ");
        o
    }

    pub fn args(&self, agent: &str) -> Vec<String> {
        let mut a = Vec::new();
        if claude_only(agent) {
            match self.perm {
                Perm::Ask => {}
                Perm::AcceptEdits => a.extend(["--permission-mode".into(), "acceptEdits".into()]),
                Perm::Bypass => a.push(protoagent_core::daemon::SKIP_PERMISSIONS.into()),
            }
            for (flag, v) in [("--model", &self.model), ("--effort", &self.effort)] {
                if !v.is_empty() {
                    a.extend([flag.to_string(), v.clone()]);
                }
            }
        }
        a.extend(self.extra_args.split_whitespace().map(String::from));
        a
    }
}

pub fn default_term_font() -> f32 {
    protoagent_ui_lib::termw::FONT_DEFAULT
}

/// UI scale setting (90/100/115/130 %); sizes in code are mockup pixels.
pub fn default_scale() -> f64 {
    1.0
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            screen: SavedScreen::Home,
            rail_open: true,
            inspector_open: true,
            density: Default::default(),
            new_agent: default_agent(),
            launch: Default::default(),
            rail_w: default_rail_w(),
            insp_w: default_insp_w(),
            order: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            scale: default_scale(),
            term_font: default_term_font(),
            ctrl_scroll: default_ctrl_scroll(),
            notify: false,
            option_as_meta: true,
            project_order: Vec::new(),
            pinned: BTreeSet::new(),
            collapsed: BTreeSet::new(),
            seen_ready: BTreeMap::new(),
            keys: Default::default(),
        }
    }
}

fn yes() -> bool {
    true
}
fn default_agent() -> String {
    "claude".into()
}

pub fn ui_state_path() -> std::path::PathBuf {
    protoagent_core::paths::home().join("ui.json")
}

pub fn load_ui_state() -> UiState {
    std::fs::read(ui_state_path())
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

pub fn save_ui_state(s: &UiState) {
    if let Ok(data) = serde_json::to_vec_pretty(s) {
        let _ = protoagent_core::paths::atomic_write(&ui_state_path(), &data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_by_agent() {
        let o = LaunchOpts {
            perm: Perm::AcceptEdits,
            model: "opus".into(),
            extra_args: " --add-dir  ../shared ".into(),
            ..Default::default()
        };
        assert_eq!(
            o.args("claude"),
            [
                "--permission-mode",
                "acceptEdits",
                "--model",
                "opus",
                "--add-dir",
                "../shared"
            ]
        );
        assert_eq!(o.args("opencode"), ["--add-dir", "../shared"]);
        let ask = LaunchOpts {
            perm: Perm::Ask,
            ..Default::default()
        };
        assert!(ask.args("claude").is_empty());
    }

    #[test]
    fn role_args_round_trip_through_the_editor() {
        for perm in [Perm::Ask, Perm::AcceptEdits, Perm::Bypass] {
            let o = LaunchOpts {
                perm,
                model: "opus".into(),
                effort: "high".into(),
                extra_args: "--add-dir ../shared --permission-mode plan".into(),
                ..Default::default()
            };
            assert_eq!(LaunchOpts::from_args(&o.args("claude"), "claude"), o);
        }
        // no flags: the agent asks, it does not inherit the bypass default
        assert_eq!(LaunchOpts::from_args(&[], "claude").perm, Perm::Ask);
        // another agent's flags are not claude's settings
        let args = ["--model".to_string(), "x".to_string()];
        let o = LaunchOpts::from_args(&args, "opencode");
        assert_eq!(o.args("opencode"), args);
    }

    #[test]
    fn launch_opts_read_the_old_bypass_field() {
        let read = |s| serde_json::from_str::<LaunchOpts>(s).unwrap().perm;
        assert_eq!(read(r#"{"bypass":true}"#), Perm::Bypass);
        assert_eq!(read(r#"{"bypass":false}"#), Perm::Ask);
        assert_eq!(read(r#"{"perm":"accept_edits"}"#), Perm::AcceptEdits);
        assert_eq!(read("{}"), Perm::Bypass);
    }

    #[test]
    fn ago_is_compact() {
        assert_eq!(ago(&protoagent_protocol::now_rfc3339()), "now");
        assert_eq!(ago("not a time"), "—");
    }

    // the session_state table lives in protoagent_ui_lib::model
    #[test]
    fn running_counts_what_the_rows_show() {
        let a = |id: &str| Assignment {
            id: id.into(),
            ..Default::default()
        };
        let info = |name: &str, idle| SessionInfo {
            name: name.into(),
            status: protoagent_protocol::Status::Running,
            idle,
            ..Default::default()
        };
        let list = [a("busy"), a("between-turns"), a("gone")];
        let daemon = [info("busy", false), info("between-turns", true)];
        assert_eq!(count_state(&list, &daemon, SessionState::Running), 1);
        assert_eq!(count_state(&list, &daemon, SessionState::Done), 2);
    }

    #[test]
    fn dot_status_reads_the_daemon() {
        let a = Assignment {
            id: "a1".into(),
            ..Default::default()
        };
        let p = ProjectState {
            daemon_status: vec![SessionInfo {
                name: "a1".into(),
                status: protoagent_protocol::Status::Running,
                waiting_since: "2026-10-27T10:00:00Z".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(p.dot_status(&a), SessionState::Waiting);
        let mut p = ProjectState {
            review: ["a1".to_string()].into(),
            ..p
        };
        assert_eq!(
            p.dot_status(&a),
            SessionState::Waiting,
            "a question beats a PR"
        );
        p.daemon_status[0].idle = true;
        p.daemon_status[0].waiting_since.clear();
        assert_eq!(
            p.dot_status(&a),
            SessionState::Ready,
            "a finished turn does not"
        );
    }

    #[test]
    fn ui_state_without_seen_ready() {
        let ui: UiState = serde_json::from_str(r#"{"rail_open":false}"#).expect("old ui.json");
        assert!(ui.seen_ready.is_empty());
        assert!(!ui.rail_open);
    }

    fn card(path: &str, ids: &[&str]) -> HomeCard {
        HomeCard {
            path: path.into(),
            assignments: ids
                .iter()
                .map(|id| Assignment {
                    id: (*id).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn rail_order_pins_then_manual_then_new() {
        let cards = [
            card("/a", &[]),
            card("/b", &[]),
            card("/c", &[]),
            card("/d", &[]),
        ];
        // "/gone" was deleted: ignored; "/d" is unknown: last, after the manual order
        let order = ["/c".to_string(), "/gone".into(), "/b".into(), "/a".into()];
        let pinned = BTreeSet::from(["/a".to_string()]);
        let got: Vec<&str> = rail_order(&cards, &order, &pinned)
            .iter()
            .map(|c| c.path.as_str())
            .collect();
        assert_eq!(got, ["/a", "/c", "/b", "/d"]);
    }

    #[test]
    fn flat_sessions_numbers_include_collapsed_projects() {
        let cards = [card("/a", &["a1", "a2"]), card("/b", &["b1", "b2", "b3"])];
        let refs: Vec<&HomeCard> = cards.iter().collect();
        // /a is collapsed in the rail, yet its sessions keep numbers 1–2 so /b stays at 3–5;
        // b3 was dragged to the top of /b
        let order = HashMap::from([(
            "/b".to_string(),
            vec!["b3".into(), "b1".into(), "b2".into()],
        )]);
        let got: Vec<&str> = flat_sessions(&refs, &order)
            .iter()
            .map(|(_, a)| a.id.as_str())
            .collect();
        assert_eq!(got, ["a1", "a2", "b3", "b1", "b2"]);
    }

    #[test]
    fn rfc3339_offsets() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_rfc3339("1970-01-01T02:00:00+02:00"), Some(0));
        assert_eq!(
            parse_rfc3339("2026-10-23T17:06:41Z"),
            parse_rfc3339("2026-10-23T19:06:41+02:00")
        );
        assert_eq!(
            parse_rfc3339("2000-03-01T00:00:00+00:00"),
            Some(951_868_800)
        );
        assert_eq!(parse_rfc3339("bad"), None);
    }

    #[test]
    fn ui_state_roundtrip_and_defaults() {
        let s = UiState {
            screen: SavedScreen::Terminal {
                path: "/p".into(),
                id: "a1".into(),
            },
            keys: crate::keys_table::KeysConfig {
                preset: "linux".into(),
                bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
            },
            ..Default::default()
        };
        let back: UiState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        // no overrides — no `keys` in the file
        let plain = serde_json::to_string(&UiState::default()).unwrap();
        assert!(!plain.contains("\"keys\""), "{plain}");
        // старый/пустой файл → дефолты, а не ошибка
        let empty: UiState = serde_json::from_str("{}").unwrap();
        assert!(empty.rail_open && !empty.notify && empty.screen == SavedScreen::Home);
    }
}
