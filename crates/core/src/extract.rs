use anyhow::Result;
use regex::RegexSet;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::profiles::ExtractCfg;

/// Артефакт, извлечённый из потока вывода агента.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub first_seen: String,
    pub last_seen: String,
    pub count: u32,
}

#[derive(Debug)]
pub struct Extractor {
    set: RegexSet,
    kinds: Vec<(String, String)>, // (label, kind)
    buf: String,
    artifacts: Vec<Artifact>,
    path: PathBuf,
    dirty: bool,
}

const MAX_LINE: usize = 4096;
const MAX_ARTIFACTS: usize = 500;

impl Extractor {
    pub fn load(path: PathBuf, cfg: &ExtractCfg) -> Result<Self> {
        let mut patterns: Vec<(String, String)> = vec![
            (
                r#"https?://[^\s"'`)\]}>,]{6,}"#.into(),
                "link".into(),
            ),
            (
                r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/\d+"#.into(),
                "pr".into(),
            ),
            (
                r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+"#.into(),
                "issue".into(),
            ),
            (
                r#"(?:^|[\s`])((?:\./|/|[A-Za-z0-9_.-]+/)[A-Za-z0-9_./-]+):(\d+):(?:\d+:)?.*(TODO|FIXME)"#.into(),
                "todo".into(),
            ),
        ];
        for p in &cfg.patterns {
            patterns.push((p.regex.clone(), p.label.clone()));
        }
        let set = RegexSet::new(patterns.iter().map(|(r, _)| r))?;
        let artifacts: Vec<Artifact> = std::fs::read(&path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        Ok(Self {
            set,
            kinds: patterns.into_iter().map(|(r, k)| (k, r)).collect(),
            buf: String::new(),
            artifacts,
            path,
            dirty: false,
        })
    }

    /// Подача байтов вывода (ANSI в них останется — strip делаем здесь).
    pub fn feed(&mut self, data: &[u8]) {
        if self.set.is_empty() {
            return;
        }
        let text = strip_ansi(data);
        self.buf.push_str(&text);
        while let Some(pos) = self.buf.find(['\n', '\r']) {
            let line: String = self.buf.drain(..=pos).collect();
            self.scan_line(line.trim_end());
        }
        if self.buf.chars().count() > MAX_LINE {
            self.buf.clear(); // слишком длинная строка без \n — сброс
        }
    }

    fn scan_line(&mut self, line: &str) {
        if line.len() < 8 {
            return;
        }
        let line = if line.len() > MAX_LINE {
            &line[..MAX_LINE]
        } else {
            line
        };
        let matches = self.set.matches(line);
        let now = protoagent_protocol::now_rfc3339();
        for idx in matches.into_iter() {
            let (kind, pattern): &(String, String) = &self.kinds[idx];
            let text = match regex::Regex::new(pattern) {
                Ok(re) => re
                    .find(line)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default(),
                Err(_) => continue,
            };
            if text.is_empty() {
                continue;
            }
            let norm = text.trim_end_matches(['.', ',', ')']).to_string();
            if let Some(a) = self
                .artifacts
                .iter_mut()
                .find(|a| a.text == norm || (!a.url.is_empty() && a.url == norm))
            {
                a.count += 1;
                a.last_seen = now.clone();
            } else {
                self.artifacts.push(Artifact {
                    kind: if kind.is_empty() {
                        "link".into()
                    } else {
                        kind.clone()
                    },
                    text: norm.clone(),
                    url: norm.clone(),
                    first_seen: now.clone(),
                    last_seen: now.clone(),
                    count: 1,
                });
            }
        }
        if self.artifacts.len() > MAX_ARTIFACTS {
            self.artifacts.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
            self.artifacts.truncate(MAX_ARTIFACTS);
        }
        self.dirty = true;
    }

    /// Чтение артефактов из файла (для UI/протокола).
    pub fn load_artifacts(path: PathBuf) -> Vec<Artifact> {
        std::fs::read(&path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    /// Без экстракции (экстракция выключена в профиле).
    pub fn disabled(path: PathBuf) -> Self {
        Self {
            set: RegexSet::empty(),
            kinds: Vec::new(),
            buf: String::new(),
            artifacts: Vec::new(),
            path,
            dirty: false,
        }
    }

    /// Сброс на диск (вызывается по таймеру демона и при завершении сессии).
    pub fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        crate::paths::atomic_write(
            &self.path,
            serde_json::to_vec_pretty(&self.artifacts)?.as_slice(),
        )?;
        self.dirty = false;
        Ok(())
    }

    pub fn artifacts(&self) -> &[Artifact] {
        &self.artifacts
    }
}

/// Удаление ANSI escape-последовательностей (state machine).
pub fn strip_ansi(data: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if b == 0x1b {
            i += 1;
            if i >= data.len() {
                break;
            }
            match data[i] {
                b'[' => {
                    i += 1;
                    while i < data.len() && !(0x40..=0x7e).contains(&data[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                b']' => {
                    i += 1;
                    while i < data.len() {
                        if data[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if data[i] == 0x1b && i + 1 < data.len() && data[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'\t' {
            out.extend_from_slice(b"    ");
        } else {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
