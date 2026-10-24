use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Профиль агента: как запустить, resume-ить, детектить session id.
/// Данные, не код: встроенные claude/opencode — TOML в бинаре,
/// переопределения — `~/.protoagent/agents.d/` и `<проект>/.protoagent/agents.d/`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub launch: String,
    #[serde(default)]
    pub resume: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub detect: DetectCfg,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub extract: ExtractCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DetectCfg {
    #[serde(rename = "kind")]
    pub kind: String, // "sqlite" | "file-glob" | "none"
    #[serde(default)]
    pub db: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub pattern: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Budgets {
    /// "none" | "2G" | "512M" | bytes. none = режим наблюдения (учёт без лимита).
    #[serde(default)]
    pub memory_max: Option<String>,
    #[serde(default)]
    pub memory_high: Option<String>,
    #[serde(default)]
    pub pids_max: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExtractCfg {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub patterns: Vec<ExtractPattern>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractPattern {
    pub regex: String,
    #[serde(default)]
    pub label: String,
}

pub const CLAUDE_TOML: &str = r#"
name = "claude"
description = "Claude Code"
launch = "claude"
resume = "claude --resume {session_id}"

[detect]
kind = "file-glob"
dir = "{claude_dir}/{dir_dash}"
pattern = "*.jsonl"
"#;

pub const OPENCODE_TOML: &str = r#"
name = "opencode"
description = "OpenCode TUI"
launch = "opencode"
resume = "opencode --session {session_id}"

[detect]
kind = "sqlite"
db = "~/.local/share/opencode/opencode.db"
"#;

impl Profile {
    pub fn builtin(name: &str) -> Option<Profile> {
        let toml = match name {
            "claude" => CLAUDE_TOML,
            "opencode" => OPENCODE_TOML,
            _ => return None,
        };
        let mut p: Profile = toml::from_str(toml).expect("builtin profile parse");
        p.expand_tilde_and_placeholders();
        Some(p)
    }

    pub fn expand_tilde_and_placeholders(&mut self) {
        for v in [&mut self.launch, &mut self.resume] {
            *v = expand_tilde(v);
        }
        self.detect.db = expand_tilde(&self.detect.db);
        self.detect.dir = expand_tilde(&self.detect.dir);
        self.detect.dir = self
            .detect
            .dir
            .replace("{claude_dir}", &protoagent_core_paths_claude_projects());
        for v in self.env.values_mut() {
            *v = expand_tilde(v);
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            bail!("profile: name is required");
        }
        if self.launch.is_empty() {
            bail!("profile {}: launch is required", self.name);
        }
        match self.detect.kind.as_str() {
            "file-glob" => {
                if self.detect.dir.is_empty() || self.detect.pattern.is_empty() {
                    bail!(
                        "profile {}: file-glob detect requires dir+pattern",
                        self.name
                    );
                }
            }
            "sqlite" => {
                if self.detect.db.is_empty() {
                    bail!("profile {}: sqlite detect requires db", self.name);
                }
            }
            "none" => {}
            other => bail!("profile {}: unknown detect kind {other:?}", self.name),
        }
        Ok(())
    }

    pub fn launch_cmd(&self) -> String {
        self.launch.clone()
    }

    pub fn resume_cmd(&self, session_id: &str) -> String {
        if session_id.is_empty() || self.resume.is_empty() {
            return self.launch.clone();
        }
        self.resume
            .replace("{session_id}", session_id)
            .replace("{workdir}", "$PWD")
    }
}

fn protoagent_core_paths_claude_projects() -> String {
    crate::paths::claude_projects_dir()
        .to_string_lossy()
        .to_string()
}

pub fn expand_tilde(s: &str) -> String {
    if s == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return home;
        }
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    s.to_string()
}

/// Загрузка профилей: builtin ← home agents.d ← project agents.d.
/// Возвращает (профили, предупреждения по невалидным файлам).
pub fn load_all(project_dir: Option<&PathBuf>) -> (Vec<Profile>, Vec<String>) {
    let mut profiles: Vec<Profile> = Vec::new();
    let mut warnings = Vec::new();

    for name in ["claude", "opencode"] {
        if let Some(p) = Profile::builtin(name) {
            profiles.push(p);
        }
    }

    let mut dirs: Vec<PathBuf> = vec![crate::paths::home().join("agents.d")];
    if let Some(d) = project_dir {
        dirs.push(d.join(".protoagent").join("agents.d"));
    }
    for dir in dirs {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if f.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            let content = match std::fs::read_to_string(&f) {
                Ok(c) => c,
                Err(e) => {
                    warnings.push(format!("read {}: {e}", f.display()));
                    continue;
                }
            };
            match toml::from_str::<Profile>(&content) {
                Ok(mut p) => {
                    p.expand_tilde_and_placeholders();
                    if let Err(e) = p.validate() {
                        warnings.push(format!("{}: {e}", f.display()));
                        continue;
                    }
                    profiles.retain(|x| x.name != p.name);
                    profiles.push(p);
                }
                Err(e) => warnings.push(format!("{}: {e}", f.display())),
            }
        }
    }
    (profiles, warnings)
}

pub fn resolve(profiles: &[Profile], name: &str) -> Result<Profile> {
    profiles
        .iter()
        .find(|p| p.name == name)
        .cloned()
        .with_context(|| format!("profile \"{name}\" not found"))
}
