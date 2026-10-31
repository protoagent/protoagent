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
    /// ссылка пришла гиперссылкой терминала (OSC 8), а не из текста
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hyper: bool,
    /// the session opened this PR itself (seen in its transcript)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
}

#[derive(Debug)]
pub struct Extractor {
    set: RegexSet,
    kinds: Vec<(String, regex::Regex)>, // (kind, тот же паттерн, что в set)
    buf: String,
    /// незавершённая OSC-последовательность с конца прошлого куска вывода
    osc: Vec<u8>,
    artifacts: Vec<Artifact>,
    path: PathBuf,
    dirty: bool,
}

const MAX_LINE: usize = 4096;
const PR_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/\d+"#;
const ISSUE_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+"#;
const MAX_ARTIFACTS: usize = 500;
/// Ссылки из текста (до OSC 8) — мусор: склеенные слова, примеры из вывода.
/// Остаются только гиперссылки терминала.
fn tidy(arts: Vec<Artifact>) -> (Vec<Artifact>, bool) {
    let n = arts.len();
    let out: Vec<Artifact> = arts
        .into_iter()
        .filter(|a| a.hyper || !a.url.starts_with("http"))
        .collect();
    let changed = out.len() != n;
    (out, changed)
}

/// pr / issue / link — по виду URL.
fn link_kind(url: &str) -> &'static str {
    static RE: std::sync::OnceLock<[(&str, regex::Regex); 2]> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        [
            ("pr", regex::Regex::new(PR_RE).expect("static regex")),
            ("issue", regex::Regex::new(ISSUE_RE).expect("static regex")),
        ]
    });
    re.iter()
        .find(|(_, r)| r.is_match(url))
        .map_or("link", |(k, _)| k)
}

/// Bodies of the OSC sequences (`ESC ] body BEL|ST`) in `data`, and the unfinished sequence
/// at its end to prepend to the next chunk (an overlong one is garbage and dropped).
fn osc_bodies(data: &[u8]) -> (Vec<&[u8]>, Vec<u8>) {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = data[i..].windows(2).position(|w| w == b"\x1b]") {
        let body = i + off + 2;
        let end = data[body..]
            .iter()
            .enumerate()
            .find(|(k, b)| **b == 0x07 || (**b == 0x1b && data.get(body + k + 1) == Some(&b'\\')))
            .map(|(k, _)| body + k);
        let Some(end) = end else {
            let tail = &data[i + off..];
            return (
                out,
                if tail.len() < 4096 {
                    tail.to_vec()
                } else {
                    Vec::new()
                },
            );
        };
        out.push(&data[body..end]);
        i = end + 1;
    }
    // ESC] may be cut right after the ESC
    let tail = match data[i..].last() {
        Some(0x1b) => vec![0x1b],
        _ => Vec::new(),
    };
    (out, tail)
}

/// URL гиперссылок OSC 8 (`ESC ] 8 ; params ; URL BEL|ST`) в `data`.
/// Возвращает найденные URL и хвост с незавершённой последовательностью.
fn osc8_links(data: &[u8]) -> (Vec<String>, Vec<u8>) {
    let (bodies, tail) = osc_bodies(data);
    let links = bodies
        .iter()
        .filter_map(|b| b.strip_prefix(b"8;"))
        .filter_map(|b| {
            let seq = String::from_utf8_lossy(b);
            let (_, url) = seq.split_once(';')?;
            (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
        })
        .collect();
    (links, tail)
}

/// Desktop notifications agents send as OSC 9 (iTerm2), 99 (kitty) or 777 (urxvt). alacritty
/// drops them, so the daemon scans the raw output; a sequence may be split across chunks.
#[derive(Debug, Default)]
pub struct OscNotify {
    tail: Vec<u8>,
}

impl OscNotify {
    /// Feeds a chunk of output; returns the text of the last notification in it (may be "").
    pub fn feed(&mut self, data: &[u8]) -> Option<String> {
        let mut raw = std::mem::take(&mut self.tail);
        raw.extend_from_slice(data);
        let (bodies, tail) = osc_bodies(&raw);
        let found = bodies.iter().rev().find_map(|b| notification(b));
        self.tail = tail;
        found
    }
}

fn notification(body: &[u8]) -> Option<String> {
    let seq = String::from_utf8_lossy(body);
    let (code, rest) = seq.split_once(';')?;
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match code {
        // ConEmu reuses 9 for commands: `9;4;state;pct` progress, `9;9;cwd`…
        "9" if rest.split(';').next().is_some_and(numeric) => None,
        "9" => Some(rest.to_string()),
        // kitty: `99;metadata;payload`
        "99" => Some(rest.split_once(';').map_or("", |(_, p)| p).to_string()),
        // `777;notify;title;body`; Warp's Claude plugin sends every agent event (session start,
        // tool done, prompt) as `warp://cli-agent` — telemetry for Warp, not a question
        "777" => {
            let body = rest.strip_prefix("notify;")?;
            (!body.starts_with("warp://")).then(|| body.replacen(';', ": ", 1))
        }
        _ => None,
    }
}

impl Extractor {
    pub fn load(path: PathBuf, cfg: &ExtractCfg) -> Result<Self> {
        let mut patterns: Vec<(String, String)> = vec![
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
        let (mut artifacts, mut dirty) = tidy(
            std::fs::read(&path)
                .ok()
                .and_then(|d| serde_json::from_slice(&d).ok())
                .unwrap_or_default(),
        );
        // файлы старых версий: PR/issue записаны как link — уточняем вид
        for a in artifacts.iter_mut().filter(|a| a.kind == "link") {
            if link_kind(&a.text) != "link" {
                a.kind = link_kind(&a.text).to_string();
                dirty = true;
            }
        }
        Ok(Self {
            set,
            kinds,
            buf: String::new(),
            osc: Vec::new(),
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
        let mut raw = std::mem::take(&mut self.osc);
        raw.extend_from_slice(data);
        let (links, tail) = osc8_links(&raw);
        self.osc = tail;
        let mut added = false;
        if !links.is_empty() {
            let found = links
                .into_iter()
                .map(|u| {
                    let kind = link_kind(&u).to_string();
                    (u, kind)
                })
                .collect();
            added |= self.record(found, true);
        }
        let text = strip_ansi(data);
        self.buf.push_str(&text);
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
                let norm = m
                    .as_str()
                    .trim_end_matches(['.', ',', ')', ':', ';'])
                    .to_string();
                match found.iter_mut().find(|(t, _)| *t == norm) {
                    Some((_, k)) if k == "link" => *k = kind.to_string(),
                    Some(_) => {}
                    None => found.push((norm, kind.to_string())),
                }
            }
        }
        self.record(found, false)
    }

    fn record(&mut self, mut found: Vec<(String, String)>, hyper: bool) -> bool {
        found.dedup();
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
                        hyper,
                        created: false,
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
        let (mut arts, _) = tidy(
            std::fs::read(&path)
                .ok()
                .and_then(|d| serde_json::from_slice(&d).ok())
                .unwrap_or_default(),
        );
        for a in arts.iter_mut().filter(|a| a.kind == "link") {
            a.kind = link_kind(&a.text).to_string();
        }
        arts
    }

    /// Без экстракции (экстракция выключена в профиле).
    pub fn disabled(path: PathBuf) -> Self {
        Self {
            set: RegexSet::empty(),
            kinds: Vec::new(),
            buf: String::new(),
            osc: Vec::new(),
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

/// Links, PRs and edited files from a Claude Code transcript (`<session>.jsonl`), for the
/// whole conversation — no live session needed. URLs come only from the text people and the
/// agent wrote (plus WebFetch targets); code in edits and tool output is too noisy, except
/// for GitHub PR/issue URLs, which mostly show up in `gh` output.
pub fn transcript_artifacts(path: &std::path::Path) -> Vec<Artifact> {
    static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static GH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let url = URL.get_or_init(|| {
        regex::Regex::new(r#"https?://[^\s"'<>()\[\]{}`|\\]+"#).expect("static regex")
    });
    let gh =
        GH.get_or_init(|| regex::Regex::new(&format!("{PR_RE}|{ISSUE_RE}")).expect("static regex"));
    let Ok(data) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out: Vec<Artifact> = Vec::new();
    let mut add = |kind: &str, text: &str, url: String, ts: &str| {
        if let Some(a) = out.iter_mut().find(|a| a.url == url) {
            a.count += 1;
            a.last_seen = ts.into();
        } else {
            out.push(Artifact {
                kind: kind.into(),
                text: text.into(),
                url,
                first_seen: ts.into(),
                last_seen: ts.into(),
                count: 1,
                hyper: true,
                created: false,
            });
        }
    };
    let link = |u: &str, ts: &str, add: &mut dyn FnMut(&str, &str, String, &str)| {
        let u = u.trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
        add(link_kind(u), u, u.into(), ts);
    };
    // tool calls that open a PR, and the URLs their results printed
    let mut opening: Vec<String> = Vec::new();
    let mut opened: Vec<String> = Vec::new();
    for line in data.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if !matches!(v["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        let ts = v["timestamp"].as_str().unwrap_or_default();
        let blocks = match &v["message"]["content"] {
            serde_json::Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
            serde_json::Value::Array(a) => a.clone(),
            _ => continue,
        };
        for b in &blocks {
            match b["type"].as_str() {
                Some("text") => {
                    for m in url.find_iter(b["text"].as_str().unwrap_or_default()) {
                        link(m.as_str(), ts, &mut add);
                    }
                }
                Some("tool_use") => {
                    let input = &b["input"];
                    let name = b["name"].as_str().unwrap_or_default();
                    let command = input["command"].as_str().unwrap_or_default();
                    if name.ends_with("create_pull_request") || command.contains("gh pr create") {
                        opening.extend(b["id"].as_str().map(String::from));
                    }
                    match b["name"].as_str() {
                        Some("Write" | "Edit" | "MultiEdit" | "NotebookEdit") => {
                            if let Some(f) = input["file_path"]
                                .as_str()
                                .or(input["notebook_path"].as_str())
                            {
                                add("file", f, format!("file://{f}"), ts);
                            }
                        }
                        Some("WebFetch") => {
                            if let Some(u) = input["url"].as_str() {
                                link(u, ts, &mut add);
                            }
                        }
                        _ => {}
                    }
                }
                Some("tool_result") => {
                    let made = opening.iter().any(|id| b["tool_use_id"] == id.as_str());
                    for m in gh.find_iter(&b["content"].to_string()) {
                        link(m.as_str(), ts, &mut add);
                        if made {
                            opened.push(m.as_str().to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for a in out.iter_mut().filter(|a| opened.contains(&a.url)) {
        a.created = true;
    }
    out
}
