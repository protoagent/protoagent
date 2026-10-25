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
    kinds: Vec<(String, regex::Regex)>, // (kind, тот же паттерн, что в set)
    buf: String,
    artifacts: Vec<Artifact>,
    path: PathBuf,
    dirty: bool,
}

const MAX_LINE: usize = 4096;
const PR_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/\d+"#;
const ISSUE_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+"#;
const MAX_ARTIFACTS: usize = 500;

impl Extractor {
    pub fn load(path: PathBuf, cfg: &ExtractCfg) -> Result<Self> {
        let mut patterns: Vec<(String, String)> = vec![
            (
                r#"https?://[^\s"'`)\]}>,]{6,}"#.into(),
                "link".into(),
            ),
            (
                PR_RE.into(),
                "pr".into(),
            ),
            (
                ISSUE_RE.into(),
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
        let kinds = patterns
            .into_iter()
            .map(|(r, k)| Ok((k, regex::Regex::new(&r)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut artifacts: Vec<Artifact> = std::fs::read(&path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        // файлы старых версий: PR/issue записаны как link — уточняем вид
        let mut dirty = false;
        for a in artifacts.iter_mut().filter(|a| a.kind == "link") {
            if let Some((k, _)) = kinds
                .iter()
                .find(|(k, re)| k != "link" && !k.is_empty() && re.is_match(&a.text))
            {
                a.kind = k.clone();
                dirty = true;
            }
        }
        Ok(Self {
            set,
            kinds,
            buf: String::new(),
            artifacts,
            path,
            dirty,
        })
    }

    /// Подача байтов вывода (ANSI в них останется — strip делаем здесь).
    /// true — появился новый артефакт (его стоит сразу сбросить на диск:
    /// агент мог напечатать ссылку и замолчать).
    pub fn feed(&mut self, data: &[u8]) -> bool {
        if self.set.is_empty() {
            return false;
        }
        let text = strip_ansi(data);
        self.buf.push_str(&text);
        let mut added = false;
        while let Some(pos) = self.buf.find(['\n', '\r']) {
            let line: String = self.buf.drain(..=pos).collect();
            added |= self.scan_line(line.trim_end());
        }
        if self.buf.chars().count() > MAX_LINE {
            self.buf.clear(); // слишком длинная строка без \n — сброс
        }
        added
    }

    fn scan_line(&mut self, line: &str) -> bool {
        if line.len() < 8 {
            return false;
        }
        let mut end = line.len().min(MAX_LINE);
        while !line.is_char_boundary(end) {
            end -= 1; // не режем многобайтовый символ (кириллица) — иначе паника
        }
        let line = &line[..end];
        // все совпадения строки; один текст = одна находка с самым точным видом
        // (PR-ссылка ловится и общим `link`, и `pr` — побеждает `pr`)
        let mut found: Vec<(String, String)> = Vec::new();
        for idx in self.set.matches(line).into_iter() {
            let (kind, re) = &self.kinds[idx];
            let kind = if kind.is_empty() {
                "link"
            } else {
                kind.as_str()
            };
            for m in re.find_iter(line) {
                let norm = m.as_str().trim_end_matches(['.', ',', ')']).to_string();
                match found.iter_mut().find(|(t, _)| *t == norm) {
                    Some((_, k)) if k == "link" => *k = kind.to_string(),
                    Some(_) => {}
                    None => found.push((norm, kind.to_string())),
                }
            }
        }
        if found.is_empty() {
            return false;
        }
        let now = protoagent_protocol::now_rfc3339();
        let mut added = false;
        for (text, kind) in found {
            match self.artifacts.iter_mut().find(|a| a.text == text) {
                Some(a) => {
                    a.count += 1;
                    a.last_seen = now.clone();
                    if a.kind == "link" && kind != "link" {
                        a.kind = kind; // старые файлы: PR, записанный как link
                    }
                }
                None => {
                    added = true;
                    self.artifacts.push(Artifact {
                        // открывается только то, что похоже на URL (TODO — нет)
                        url: if text.starts_with("http") {
                            text.clone()
                        } else {
                            String::new()
                        },
                        kind,
                        text,
                        first_seen: now.clone(),
                        last_seen: now.clone(),
                        count: 1,
                    });
                }
            }
        }
        if self.artifacts.len() > MAX_ARTIFACTS {
            self.artifacts.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
            self.artifacts.truncate(MAX_ARTIFACTS);
        }
        self.dirty = true;
        added
    }

    /// Чтение артефактов из файла (для UI/протокола).
    /// Файлы старых версий: PR/issue записаны как link — вид уточняется на чтении.
    pub fn load_artifacts(path: PathBuf) -> Vec<Artifact> {
        static PR_ISSUE: std::sync::OnceLock<[(&str, regex::Regex); 2]> =
            std::sync::OnceLock::new();
        let re = PR_ISSUE.get_or_init(|| {
            [
                ("pr", regex::Regex::new(PR_RE).unwrap()),
                ("issue", regex::Regex::new(ISSUE_RE).unwrap()),
            ]
        });
        let mut arts: Vec<Artifact> = std::fs::read(&path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        for a in arts.iter_mut().filter(|a| a.kind == "link") {
            if let Some((k, _)) = re.iter().find(|(_, r)| r.is_match(&a.text)) {
                a.kind = k.to_string();
            }
        }
        arts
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
