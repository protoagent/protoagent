//! The window between runs: `~/.protoagent/ui.json` (`UiState`) and the user's settings
//! (`Prefs`). Blocking file IO, like `data`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
        /// the pane's node; empty (and absent in ui.json) for the local one
        #[serde(default, skip_serializing_if = "String::is_empty")]
        node: String,
        /// a feed pane's tool calls opened or closed by hand (`TermScreen::toggled`)
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        toggled: Vec<String>,
    },
    Split {
        vertical: bool,
        ratio: f32,
        a: Box<SavedNode>,
        b: Box<SavedNode>,
    },
    /// an editor group: its tabs (`Pane`s), the shown one and the preview tab's session id
    Group {
        tabs: Vec<SavedNode>,
        active: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub layout: SavedNode,
    /// сессия активной панели
    #[serde(default)]
    pub focus: String,
    /// the node of `focus`; empty for the local one
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_node: String,
    /// an OS window's groups (`app::windows`); without it the entry joins the main window
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub window: bool,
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
    /// file browser view mode: "" (table) | "tree" | "grid" | "columns"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub files_view: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_hidden: bool,
    #[serde(
        default = "default_files_sidebar_w",
        skip_serializing_if = "is_default_files_sidebar_w"
    )]
    pub files_sidebar_w: f32,
    /// left editor pane share in Markdown Split mode (0.25..0.75)
    #[serde(
        default = "default_files_md_split",
        skip_serializing_if = "is_default_files_md_split"
    )]
    pub files_md_split: f32,
    /// open file tabs inside the Files editor pane
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_tabs: Vec<SavedFileTab>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub files_active_tab: usize,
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
    /// fleet nodes folded to their header in the rail
    #[serde(default)]
    pub folded_nodes: BTreeSet<String>,
    /// session id → the ready time (`model::state_since`) last seen; `model::needs_me` skips it
    #[serde(default)]
    pub seen_ready: BTreeMap<String, String>,
    /// session id → its colour tag (an index into `theme::TAGS`)
    #[serde(default)]
    pub tab_colors: BTreeMap<String, u8>,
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
    /// the rail leaves out projects without sessions (the open and pinned ones stay)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_empty: bool,
    /// the inspector shows session summaries a small model writes; the node spends model calls
    /// on them only while this is on (`Request::Project { summarize }`)
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub summaries: bool,
    /// experimental: pipeline steps marked `headless` run without their TUI (`claude` / `agy`);
    /// sent with each run start (`Request::RunStart { headless }`)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headless_steps: bool,
    /// the rail shows a second line under a session: subagents and resources over the line
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub rail_details: bool,
    /// CPU warn line, % of the machine: over it amber, over twice it red
    #[serde(
        default = "default_cpu_warn",
        skip_serializing_if = "is_default_cpu_warn"
    )]
    pub cpu_warn: f32,
    /// RAM warn line, GB: over it amber, over twice it red
    #[serde(
        default = "default_ram_warn",
        skip_serializing_if = "is_default_ram_warn"
    )]
    pub ram_warn: f32,
    /// where a node's file artifacts are copied to be opened; empty: `<temp>/protoagent-remote`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remote_cache_dir: String,
    /// copies older than this many days are deleted on the next fetch; 0 keeps them
    #[serde(
        default = "default_remote_cache_days",
        skip_serializing_if = "is_default_remote_cache_days"
    )]
    pub remote_cache_days: u32,
    /// key preset and overrides (`docs/components/keys.md`)
    #[serde(default, skip_serializing_if = "is_default_keys")]
    pub keys: crate::keys_table::KeysConfig,
    /// built-in code/Markdown editor preferences
    #[serde(default, skip_serializing_if = "is_default_editor_prefs")]
    pub editor: EditorPrefs,
}

/// One persisted open file tab in the built-in editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFileTab {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub md_mode: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}

/// Built-in code & Markdown editor preferences stored in `ui.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorPrefs {
    /// monospace editor font size in px (11..22)
    #[serde(
        default = "default_editor_font",
        skip_serializing_if = "is_default_editor_font"
    )]
    pub font_size: f32,
    /// "spaces_4" (default) | "spaces_2" | "tabs"
    #[serde(
        default = "default_editor_indent",
        skip_serializing_if = "is_default_editor_indent"
    )]
    pub indent: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub show_whitespace: bool,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub indent_guides: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sticky_scroll: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rainbow_brackets: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vim_default: bool,
    /// "preview" (default) | "split" | "source"
    #[serde(
        default = "default_md_mode",
        skip_serializing_if = "is_default_md_mode"
    )]
    pub md_default: String,
    /// opt-in local LSP servers (rust-analyzer, typescript-language-server, pyright, ...)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lsp_enabled: bool,
}

impl Default for EditorPrefs {
    fn default() -> Self {
        Self {
            font_size: default_editor_font(),
            indent: default_editor_indent(),
            show_whitespace: false,
            indent_guides: true,
            sticky_scroll: false,
            rainbow_brackets: false,
            vim_default: false,
            md_default: default_md_mode(),
            lsp_enabled: false,
        }
    }
}

fn default_editor_font() -> f32 {
    protoagent_ui_lib::theme::T_META
}
fn is_default_editor_font(v: &f32) -> bool {
    (*v - default_editor_font()).abs() < 0.05
}
fn default_editor_indent() -> String {
    "spaces_4".into()
}
fn is_default_editor_indent(s: &str) -> bool {
    s.is_empty() || s == "spaces_4"
}
fn default_md_mode() -> String {
    "preview".into()
}
fn is_default_md_mode(s: &str) -> bool {
    s.is_empty() || s == "preview"
}
fn is_default_editor_prefs(e: &EditorPrefs) -> bool {
    *e == EditorPrefs::default()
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
            hide_empty: false,
            summaries: true,
            headless_steps: false,
            rail_details: true,
            cpu_warn: default_cpu_warn(),
            ram_warn: default_ram_warn(),
            remote_cache_dir: String::new(),
            remote_cache_days: default_remote_cache_days(),
            keys: Default::default(),
            editor: EditorPrefs::default(),
        }
    }
}

impl Prefs {
    /// The folder a node's file artifacts are copied to.
    pub fn remote_cache(&self) -> std::path::PathBuf {
        match self.remote_cache_dir.trim() {
            "" => std::env::temp_dir().join("protoagent-remote"),
            d => d.into(),
        }
    }

    /// Values a hand-edited ui.json may push out of range, clamped.
    pub fn sanitized(self) -> Self {
        let font = protoagent_ui_lib::termw::FONT_RANGE;
        let mut editor = self.editor;
        editor.font_size = editor.font_size.clamp(11.0, 22.0);
        Self {
            scale: self.scale.clamp(0.8, 2.0),
            term_font: self.term_font.clamp(*font.start(), *font.end()),
            ctrl_scroll: self.ctrl_scroll.clamp(1, 200),
            editor,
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
            PrefMsg::ToggleHideEmpty => self.hide_empty = !self.hide_empty,
            PrefMsg::ToggleSummaries => self.summaries = !self.summaries,
            PrefMsg::ToggleHeadlessSteps => self.headless_steps = !self.headless_steps,
            PrefMsg::ToggleRailDetails => self.rail_details = !self.rail_details,
            PrefMsg::SetCpuWarn(x) => self.cpu_warn = x,
            PrefMsg::SetRamWarn(x) => self.ram_warn = x,
            PrefMsg::SetRemoteCacheDir(d) => self.remote_cache_dir = d,
            PrefMsg::SetRemoteCacheDays(n) => self.remote_cache_days = n,
            PrefMsg::SetEditorFont(px) => self.editor.font_size = px.clamp(11.0, 22.0),
            PrefMsg::SetEditorIndent(s) => self.editor.indent = s,
            PrefMsg::ToggleEditorWhitespace => {
                self.editor.show_whitespace = !self.editor.show_whitespace;
            }
            PrefMsg::ToggleEditorIndentGuides => {
                self.editor.indent_guides = !self.editor.indent_guides;
            }
            PrefMsg::ToggleEditorStickyScroll => {
                self.editor.sticky_scroll = !self.editor.sticky_scroll;
            }
            PrefMsg::ToggleEditorRainbowBrackets => {
                self.editor.rainbow_brackets = !self.editor.rainbow_brackets;
            }
            PrefMsg::ToggleEditorVimDefault => {
                self.editor.vim_default = !self.editor.vim_default;
            }
            PrefMsg::SetEditorMdDefault(m) => self.editor.md_default = m,
            PrefMsg::ToggleEditorLsp => {
                self.editor.lsp_enabled = !self.editor.lsp_enabled;
            }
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
    ToggleHideEmpty,
    ToggleSummaries,
    ToggleHeadlessSteps,
    ToggleRailDetails,
    SetCpuWarn(f32),
    SetRamWarn(f32),
    SetRemoteCacheDir(String),
    SetRemoteCacheDays(u32),
    SetEditorFont(f32),
    SetEditorIndent(String),
    ToggleEditorWhitespace,
    ToggleEditorIndentGuides,
    ToggleEditorStickyScroll,
    ToggleEditorRainbowBrackets,
    ToggleEditorVimDefault,
    SetEditorMdDefault(String),
    ToggleEditorLsp,
}

/// a default-on setting is written only when turned off: a default file keeps its keys
fn is_true(b: &bool) -> bool {
    *b
}

fn is_default_keys(k: &crate::keys_table::KeysConfig) -> bool {
    *k == crate::keys_table::KeysConfig::default()
}

pub fn default_ctrl_scroll() -> u32 {
    10
}

fn default_cpu_warn() -> f32 {
    25.0
}

fn default_ram_warn() -> f32 {
    1.0
}

fn is_default_cpu_warn(x: &f32) -> bool {
    *x == default_cpu_warn()
}

fn is_default_ram_warn(x: &f32) -> bool {
    *x == default_ram_warn()
}

fn default_remote_cache_days() -> u32 {
    1
}

fn is_default_remote_cache_days(n: &u32) -> bool {
    *n == default_remote_cache_days()
}

fn default_insp_w() -> f32 {
    310.0
}

fn default_rail_w() -> f32 {
    300.0
}

fn default_files_sidebar_w() -> f32 {
    280.0
}

fn is_default_files_sidebar_w(w: &f32) -> bool {
    (*w - default_files_sidebar_w()).abs() < 0.5
}

fn default_files_md_split() -> f32 {
    0.5
}

fn is_default_files_md_split(r: &f32) -> bool {
    (*r - default_files_md_split()).abs() < 0.005
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// The agent is of the Claude family (its settings files can be switched off).
pub fn is_claude(agent: &str) -> bool {
    protoagent_core::agent::AgentKind::from_name(agent) == protoagent_core::agent::AgentKind::Claude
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
    /// experimental: claude/agy without TUI, shown as a message feed
    #[serde(default)]
    pub headless: bool,
    /// run with terminal sandbox restrictions enabled (`agy --sandbox`)
    #[serde(default)]
    pub sandbox: bool,
    /// custom `--agent <name>` profile (`agy --agent <name>`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custom_agent: String,
    /// Claude reads no settings files (`--setting-sources ''`): no user hooks or plugins
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_settings: bool,
}

/// What an agent may do without asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Perm {
    Ask,
    AcceptEdits,
    /// auto-approve edits and safe commands, prompt on irreversible actions (`agy --mode auto`)
    Auto,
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

pub use protoagent_core::agent::{AgentCaps, AgentKind};

pub fn agent_caps(agent: &str) -> &'static AgentCaps {
    AgentKind::from_name(agent).caps()
}

impl LaunchOpts {
    /// Settings behind the `args` of a role, the reverse of `args`. Flags `args` does not write
    /// stay in `extra_args`.
    pub fn from_args(args: &[String], agent: &str) -> Self {
        let caps = agent_caps(agent);
        let claude = is_claude(agent);
        let mut o = Self {
            perm: Perm::Ask,
            ..Default::default()
        };
        let mut rest = Vec::new();
        let mut it = args.iter().peekable();
        while let Some(a) = it.next() {
            if let Some(perms) = caps.permissions {
                if a == perms.bypass {
                    o.perm = Perm::Bypass;
                    continue;
                }
                if a == perms.accept_edits.0
                    && it.peek().is_some_and(|v| *v == perms.accept_edits.1)
                {
                    it.next();
                    o.perm = Perm::AcceptEdits;
                    continue;
                }
                if let Some((flag, val)) = perms.auto_mode {
                    if a == flag && it.peek().is_some_and(|v| *v == val) {
                        it.next();
                        o.perm = Perm::Auto;
                        continue;
                    }
                }
            }
            if a == "--sandbox" && caps.supports_sandbox {
                o.sandbox = true;
                continue;
            }
            if a == "--setting-sources" && claude && it.peek().is_some_and(|v| v.is_empty()) {
                it.next();
                o.no_settings = true;
                continue;
            }
            if a == "--agent" && caps.supports_custom_agent && it.peek().is_some() {
                o.custom_agent = it.next().cloned().unwrap_or_default();
                continue;
            }
            if a == "--model" && caps.supports_model && it.peek().is_some() {
                o.model = it.next().cloned().unwrap_or_default();
                continue;
            }
            if a == "--effort" && caps.supports_effort && it.peek().is_some() {
                o.effort = it.next().cloned().unwrap_or_default();
                continue;
            }
            let codex_effort = it
                .peek()
                .and_then(|v| v.strip_prefix("model_reasoning_effort="));
            if a == "-c" && AgentKind::from_name(agent) == AgentKind::Codex {
                if let Some(v) = codex_effort {
                    o.effort = v.to_string();
                    it.next();
                    continue;
                }
            }
            rest.push(a.as_str());
        }
        o.extra_args = rest.join(" ");
        o
    }

    pub fn args(&self, agent: &str) -> Vec<String> {
        let caps = agent_caps(agent);
        let mut a = Vec::new();
        if let Some(perms) = caps.permissions {
            match self.perm {
                Perm::Ask => {}
                Perm::AcceptEdits => {
                    a.extend([perms.accept_edits.0.into(), perms.accept_edits.1.into()])
                }
                Perm::Auto => {
                    let (flag, val) = perms.auto_mode.unwrap_or(perms.accept_edits);
                    a.extend([flag.into(), val.into()]);
                }
                Perm::Bypass => a.push(perms.bypass.into()),
            }
        }
        if caps.supports_sandbox && self.sandbox {
            a.push("--sandbox".into());
        }
        if is_claude(agent) && self.no_settings {
            a.extend(["--setting-sources".into(), String::new()]);
        }
        if caps.supports_custom_agent && !self.custom_agent.is_empty() {
            a.extend(["--agent".into(), self.custom_agent.clone()]);
        }
        if caps.supports_model && !self.model.is_empty() {
            a.extend(["--model".into(), self.model.clone()]);
        }
        if caps.supports_effort && !self.effort.is_empty() {
            if AgentKind::from_name(agent) == AgentKind::Codex {
                a.extend([
                    "-c".into(),
                    format!("model_reasoning_effort={}", self.effort),
                ]);
            } else {
                a.extend(["--effort".into(), self.effort.clone()]);
            }
        }
        a.extend(self.extra_args.split_whitespace().map(String::from));
        a
    }
}

pub fn default_term_font() -> f32 {
    match crate::MAC {
        true => protoagent_ui_lib::termw::FONT_DEFAULT,
        // `FONT_DEFAULT` is fixed in the lib build, which tests do not rebuild: Linux's value
        false => 15.0,
    }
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
            files_view: String::new(),
            files_hidden: false,
            files_sidebar_w: default_files_sidebar_w(),
            files_md_split: default_files_md_split(),
            files_tabs: Vec::new(),
            files_active_tab: 0,
            order: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            project_order: Vec::new(),
            pinned: BTreeSet::new(),
            collapsed: BTreeSet::new(),
            folded_nodes: BTreeSet::new(),
            seen_ready: BTreeMap::new(),
            tab_colors: BTreeMap::new(),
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
    // Unit tests drive `App::update`, which saves on Tick and on exit; without a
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
        assert_eq!(
            o.args("agy"),
            [
                "--mode",
                "accept-edits",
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
            let bare = LaunchOpts {
                no_settings: true,
                ..o.clone()
            };
            assert_eq!(LaunchOpts::from_args(&bare.args("claude"), "claude"), bare);
            assert_eq!(LaunchOpts::from_args(&o.args("agy"), "agy"), o);
            assert_eq!(LaunchOpts::from_args(&o.args("codex"), "codex"), o);
        }
        // codex takes effort as a config override
        let codex = LaunchOpts {
            perm: Perm::Bypass,
            effort: "high".into(),
            ..Default::default()
        };
        assert_eq!(
            codex.args("codex"),
            [
                "--dangerously-bypass-approvals-and-sandbox",
                "-c",
                "model_reasoning_effort=high"
            ]
        );
        // agy supports auto mode, sandbox, and custom --agent; claude falls back safely
        let agy_auto = LaunchOpts {
            perm: Perm::Auto,
            sandbox: true,
            custom_agent: "reviewer".into(),
            model: "Gemini 4 Neon".into(),
            ..Default::default()
        };
        assert_eq!(
            agy_auto.args("agy"),
            [
                "--mode",
                "auto",
                "--sandbox",
                "--agent",
                "reviewer",
                "--model",
                "Gemini 4 Neon"
            ]
        );
        assert_eq!(
            LaunchOpts::from_args(&agy_auto.args("agy"), "agy"),
            agy_auto
        );
        assert_eq!(
            agy_auto.args("claude"),
            [
                "--permission-mode",
                "acceptEdits",
                "--model",
                "Gemini 4 Neon"
            ]
        );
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
    fn ui_state_without_seen_ready() {
        let ui: UiState = serde_json::from_str(r#"{"rail_open":false}"#).expect("old ui.json");
        assert!(ui.seen_ready.is_empty());
        assert!(!ui.rail_open);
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
                    ..Default::default()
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
            hide_empty: false,
            // a ui.json from before the setting has summaries on
            summaries: true,
            headless_steps: false,
            rail_details: true,
            cpu_warn: 25.0,
            ram_warn: 1.0,
            remote_cache_dir: String::new(),
            remote_cache_days: 1,
            keys: crate::keys_table::KeysConfig {
                preset: "linux".into(),
                bind: [("new_terminal".to_string(), vec!["Ctrl+N".to_string()])].into(),
                ..Default::default()
            },
            editor: EditorPrefs::default(),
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
                "folded_nodes",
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
                "tab_colors",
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
