use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Дом protoagent: `PROTOAGENT_HOME` или `~/.protoagent`.
pub fn home() -> PathBuf {
    if let Ok(v) = std::env::var("PROTOAGENT_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".protoagent")
}

pub fn daemon_sock() -> PathBuf {
    home().join("daemon.sock")
}

pub fn sessions_file() -> PathBuf {
    home().join("sessions.json")
}

pub fn logs_dir() -> PathBuf {
    home().join("logs")
}

pub fn ensure_home() -> Result<()> {
    std::fs::create_dir_all(logs_dir()).with_context(|| format!("create {}", home().display()))
}

/// Замена `/` на `-` — кодирование пути проекта в хранилище claude.
pub fn claude_encode_path(workdir: &str) -> String {
    workdir.replace('/', "-")
}

pub fn claude_projects_dir() -> PathBuf {
    if let Ok(v) = std::env::var("CLAUDE_CONFIG_DIR") {
        if !v.is_empty() {
            return Path::new(&v).join("projects");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home).join(".claude").join("projects")
}

pub fn opencode_db_path() -> PathBuf {
    if let Ok(v) = std::env::var("XDG_DATA_HOME") {
        if !v.is_empty() {
            return Path::new(&v).join("opencode").join("opencode.db");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    Path::new(&home)
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db")
}

/// Атомарная запись файла (tmp + rename).
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::File::create(&tmp)?.write_all(data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
