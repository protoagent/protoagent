//! Данные экранов (чтение папок проектов + список демона) и состояние окна
//! между запусками. Всё здесь блокирующее — вызывается из `Task::perform`.

use crate::ProjectKey;
use protoagent_core::project::ProjectSummary;
use protoagent_core::store::{Assignment, ProjectInfo};
use protoagent_protocol::SessionInfo;
pub use protoagent_ui_lib::model::{session_state, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub use protoagent_core::project::ProjectArtifact as UiArtifact;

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
    /// This project's key: projects come from the local daemon only (stage 5 adds the node).
    pub fn key(&self) -> ProjectKey {
        ProjectKey::local(&self.path)
    }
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
    /// The daemon answers but cannot list projects (an old build): why the list is empty
    pub projects_error: Option<String>,
}

impl HomeCard {
    /// The card's project: read from the local daemon, like `ProjectState::key`.
    pub fn key(&self) -> ProjectKey {
        ProjectKey::local(&self.path)
    }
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

/// General's path under the env's home: the one the daemon the UI connects to serves.
pub fn general_path() -> String {
    protoagent_core::project::general_path(crate::home())
}

/// General + recent projects with status counters, read by the daemon.
/// `daemon` — the last session list pushed by the daemon watch.
pub fn load_home(d: &crate::Daemon, daemon: Vec<SessionInfo>) -> HomeData {
    let mut conn = d.connect();
    let health = match conn.as_mut() {
        Ok(c) => c.call(&protoagent_protocol::Request::Health),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    };
    let daemon_ok = health.is_ok();
    let health = health
        .ok()
        .and_then(|r| r.data)
        .and_then(|d| serde_json::from_value(d).ok());
    // the daemon is the one reader: down, the list stays empty and `daemon_ok` says why; up
    // but too old to know `projects`, `projects_error` does
    let (projects, projects_error) =
        match conn.and_then(|mut c| protoagent_core::client::daemon::projects(&mut c)) {
            Ok(p) => (p, None),
            Err(e) => (Vec::new(), daemon_ok.then(|| format!("{e:#}"))),
        };
    HomeData {
        cards: projects.into_iter().map(|p| card(p, &daemon)).collect(),
        daemon_ok,
        health,
        projects_error,
    }
}

fn card(p: ProjectSummary, daemon: &[SessionInfo]) -> HomeCard {
    let list = p.assignments;
    let statuses: Vec<String> = list.iter().map(|a| a.effective_status(daemon)).collect();
    let in_state = |s| count_state(&list, daemon, s);
    HomeCard {
        opened: if p.general {
            "".into()
        } else {
            rel_time(&p.last_opened)
        },
        path: p.path,
        name: p.name,
        desc: p.description,
        general: p.general,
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

/// Opening a project: validates it, moves it to the top of the recents, reads it.
pub fn open_project(d: &crate::Daemon, path: &str) -> anyhow::Result<ProjectState> {
    load_state(d, path, true)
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

pub fn refresh_state(d: &crate::Daemon, path: &str) -> anyhow::Result<ProjectState> {
    load_state(d, path, false)
}

/// The project as the daemon reads it (branches too); agent history is still read here.
fn load_state(d: &crate::Daemon, path: &str, open: bool) -> anyhow::Result<ProjectState> {
    let snap = d
        .connect()
        .and_then(|mut c| protoagent_core::client::daemon::project(&mut c, path, open))?;
    let (history, titles) = agent_history(&snap.profiles, &snap.path, &snap.assignments);
    let profiles = snap
        .profiles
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
        path: snap.path,
        info: snap.info,
        assignments: snap.assignments,
        daemon_status: Vec::new(), // filled from the daemon watch (`set_sessions`)
        artifacts: snap.artifacts,
        peaks: snap.peaks,
        cpu_hist: snap.cpu_hist,
        data_bytes: snap.data_bytes,
        profiles,
        history,
        titles,
        review: Default::default(),
        roles: snap.roles,
        branches: snap.branches,
    })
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
    #[serde(default = "default_agent")]
    pub new_agent: String,
    /// открытые терминалы: вкладки с панелями
    #[serde(default)]
    pub tabs: Vec<SavedTab>,
    #[serde(default)]
    pub active_tab: usize,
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
    /// the user's settings, stored as top-level keys of ui.json
    #[serde(flatten)]
    pub prefs: Prefs,
}

/// What the user picks in Settings (and the key config). One struct so `App` holds it as is
/// and saving cannot forget a field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prefs {
    /// масштаб интерфейса (окно настроек)
    #[serde(default = "default_scale")]
    pub scale: f64,
    /// terminal font size, px (independent of `scale`)
    #[serde(default = "default_term_font")]
    pub term_font: f32,
    /// строк за щелчок колеса с зажатым Ctrl (окно настроек)
    #[serde(default = "default_ctrl_scroll")]
    pub ctrl_scroll: u32,
    #[serde(default)]
    pub density: protoagent_ui_lib::theme::Density,
    /// desktop notifications (settings); off by default while "waiting for input" misfires.
    /// New key so an old saved `notify: true` doesn't turn them back on.
    #[serde(default, rename = "desktop_notify")]
    pub notify: bool,
    /// a Mac: Option + key reaches the agent as Meta (ESC b), not as the character it types
    #[serde(default = "yes")]
    pub option_as_meta: bool,
    /// key preset and overrides (`docs/components/keys.md`)
    #[serde(default, skip_serializing_if = "is_default_keys")]
    pub keys: crate::keys_table::KeysConfig,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            scale: default_scale(),
            term_font: default_term_font(),
            ctrl_scroll: default_ctrl_scroll(),
            density: Default::default(),
            notify: false,
            option_as_meta: true,
            keys: Default::default(),
        }
    }
}

impl Prefs {
    /// Values a hand-edited ui.json may push out of range, clamped.
    pub fn sanitized(self) -> Self {
        let font = protoagent_ui_lib::termw::FONT_RANGE;
        Self {
            scale: self.scale.clamp(0.8, 2.0),
            term_font: self.term_font.clamp(*font.start(), *font.end()),
            ctrl_scroll: self.ctrl_scroll.clamp(1, 200),
            ..self
        }
    }

    /// The one handler of `Msg::Pref`: it only sees `Prefs`, so a setting cannot reach
    /// unrelated App state. App::update saves ui.json after it.
    pub fn update(&mut self, msg: PrefMsg) {
        match msg {
            PrefMsg::SetScale(x) => self.scale = x,
            PrefMsg::SetTermFont(px) => {
                // panes refit (and resize their PTYs) on the next layout
                protoagent_ui_lib::termw::set_font_size(px);
                // the clamped value, as panes see it
                self.term_font = protoagent_ui_lib::termw::font_size();
            }
            PrefMsg::SetCtrlScroll(n) => self.ctrl_scroll = n,
            PrefMsg::ToggleDensity => self.density = self.density.toggle(),
            PrefMsg::ToggleNotify => self.notify = !self.notify,
            PrefMsg::ToggleOptionMeta => self.option_as_meta = !self.option_as_meta,
        }
    }
}

/// Settings changes, `Msg::Pref`; each one writes a `Prefs` field.
#[derive(Debug, Clone)]
pub enum PrefMsg {
    SetScale(f64),
    SetTermFont(f32),
    SetCtrlScroll(u32),
    ToggleDensity,
    ToggleNotify,
    ToggleOptionMeta,
}

fn is_default_keys(k: &crate::keys_table::KeysConfig) -> bool {
    *k == crate::keys_table::KeysConfig::default()
}

/// Rail/Home project order: pinned first, then the manual order, then projects not in it
/// (in load order). Paths in `order` that no longer exist are skipped.
pub fn rail_order<'a>(
    cards: impl IntoIterator<Item = &'a HomeCard>,
    order: &[ProjectKey],
    pinned: &BTreeSet<ProjectKey>,
) -> Vec<&'a HomeCard> {
    let mut out: Vec<&HomeCard> = cards.into_iter().collect();
    // stable: equal keys keep load order
    out.sort_by_cached_key(|c| {
        let k = c.key();
        (
            !pinned.contains(&k),
            order.iter().position(|p| *p == k).unwrap_or(usize::MAX),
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
    order: &HashMap<ProjectKey, Vec<String>>,
) -> Vec<(&'a HomeCard, &'a Assignment)> {
    cards
        .iter()
        .flat_map(|c| {
            ordered(&c.assignments, order.get(&c.key()))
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
                protoagent_core::client::daemon::SKIP_PERMISSIONS => o.perm = Perm::Bypass,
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
                Perm::Bypass => a.push(protoagent_core::client::daemon::SKIP_PERMISSIONS.into()),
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
            new_agent: default_agent(),
            launch: Default::default(),
            rail_w: default_rail_w(),
            insp_w: default_insp_w(),
            order: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            project_order: Vec::new(),
            pinned: BTreeSet::new(),
            collapsed: BTreeSet::new(),
            seen_ready: BTreeMap::new(),
            prefs: Prefs::default(),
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
    crate::home().join("ui.json")
}

pub fn load_ui_state() -> UiState {
    std::fs::read(ui_state_path())
        .ok()
        .and_then(|d| serde_json::from_slice(&d).ok())
        .unwrap_or_default()
}

pub fn save_ui_state(s: &UiState) {
    // Unit tests drive `App::update`, which saves after every message; without a
    // PROTOAGENT_HOME that is the user's real ~/.protoagent/ui.json (tabs, order, settings).
    if cfg!(test) {
        return;
    }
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
        let order = ["/c", "/gone", "/b", "/a"].map(ProjectKey::local);
        let pinned = BTreeSet::from([ProjectKey::local("/a")]);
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
            ProjectKey::local("/b"),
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
            prefs: Prefs {
                keys: crate::keys_table::KeysConfig {
                    preset: "linux".into(),
                    bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
                },
                ..Default::default()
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
        assert!(empty.rail_open && !empty.prefs.notify && empty.screen == SavedScreen::Home);
        assert_eq!(empty, UiState::default());
    }

    /// `prefs` is flattened: a ui.json from before `Prefs` (flat keys) reads the same and
    /// writes the same keys back.
    #[test]
    fn ui_state_prefs_keep_flat_keys() {
        let old = r#"{"screen":{"kind":"home"},"rail_open":false,"scale":1.15,"term_font":18.0,
            "ctrl_scroll":20,"density":"Compact","desktop_notify":true,"option_as_meta":false,
            "keys":{"preset":"linux","bind":{"new_terminal":["Ctrl+N"]}}}"#;
        let ui: UiState = serde_json::from_str(old).expect("old ui.json");
        let want = Prefs {
            scale: 1.15,
            term_font: 18.0,
            ctrl_scroll: 20,
            density: protoagent_ui_lib::theme::Density::Compact,
            notify: true,
            option_as_meta: false,
            keys: crate::keys_table::KeysConfig {
                preset: "linux".into(),
                bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
            },
        };
        assert_eq!(ui.prefs, want);
        assert!(!ui.rail_open);
        let json = serde_json::to_value(&ui).unwrap();
        let obj = json.as_object().unwrap();
        for k in [
            "scale",
            "term_font",
            "ctrl_scroll",
            "density",
            "desktop_notify",
            "option_as_meta",
            "keys",
        ] {
            assert!(obj.contains_key(k), "{k} missing in {json}");
        }
        assert!(
            !obj.contains_key("prefs") && !obj.contains_key("notify"),
            "{json}"
        );
        let back: UiState = serde_json::from_value(json).unwrap();
        assert_eq!(back, ui);
        // a default file has exactly the keys written before `Prefs` (no `keys`)
        let plain = serde_json::to_value(UiState::default()).unwrap();
        let mut got: Vec<&str> = plain
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        got.sort_unstable();
        assert_eq!(
            got,
            [
                "active_tab",
                "collapsed",
                "ctrl_scroll",
                "density",
                "desktop_notify",
                "insp_w",
                "inspector_open",
                "launch",
                "new_agent",
                "option_as_meta",
                "order",
                "pinned",
                "project_order",
                "rail_open",
                "rail_w",
                "scale",
                "screen",
                "seen_ready",
                "tabs",
                "term_font",
            ]
        );
        // a partial file: the missing prefs get their own defaults
        let ui: UiState = serde_json::from_str(r#"{"desktop_notify":true}"#).unwrap();
        assert_eq!(
            ui.prefs,
            Prefs {
                notify: true,
                ..Prefs::default()
            }
        );
    }
}
