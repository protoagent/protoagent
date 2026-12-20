use anyhow::Result;
use regex::RegexSet;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crate::profiles::ExtractCfg;

/// Artifact extracted from an agent's output stream.
#[derive(Debug, Clone, Hash, Serialize, Deserialize)]
pub struct Artifact {
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub first_seen: String,
    pub last_seen: String,
    pub count: u32,
    /// link came from a terminal hyperlink (OSC 8), not plain text
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hyper: bool,
    /// the session opened this PR itself (seen in its transcript)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
    /// the transcript proves the session worked with it, whatever GitHub says to this token
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proven: bool,
}

#[derive(Debug)]
struct CompiledPatterns {
    set: RegexSet,
    kinds: Vec<(String, regex::Regex)>, // (kind, same pattern as in set)
}

const DEFAULT_TODO_PATTERN: &str =
    r#"(?:^|[\s`])((?:\./|/|[A-Za-z0-9_.-]+/)[A-Za-z0-9_./-]+):(\d+):(?:\d+:)?.*(TODO|FIXME)"#;

fn default_patterns() -> Result<Arc<CompiledPatterns>> {
    static DEFAULT: OnceLock<Arc<CompiledPatterns>> = OnceLock::new();
    if let Some(p) = DEFAULT.get() {
        return Ok(Arc::clone(p));
    }
    let set = RegexSet::new([DEFAULT_TODO_PATTERN])?;
    let kinds = vec![("todo".to_string(), regex::Regex::new(DEFAULT_TODO_PATTERN)?)];
    let arc = Arc::new(CompiledPatterns { set, kinds });
    let _ = DEFAULT.set(Arc::clone(&arc));
    Ok(arc)
}

fn contains_todo_or_fixme(data: &[u8]) -> bool {
    data.iter().enumerate().any(|(i, &b)| {
        (b == b'T' && data[i..].starts_with(b"TODO"))
            || (b == b'F' && data[i..].starts_with(b"FIXME"))
    })
}

#[derive(Debug)]
pub struct Extractor {
    patterns: Arc<CompiledPatterns>,
    default_only: bool,
    buf: String,
    /// OSC sequences of the output: hyperlinks here, notifications for `feed_notify`
    osc: OscNotify,
    /// `strip_ansi` output of the last chunk: one buffer for every chunk
    strip: Vec<u8>,
    artifacts: Vec<Artifact>,
    /// `artifact.text -> index in self.artifacts` for O(1) dedup
    index: HashMap<String, usize>,
    path: PathBuf,
    dirty: bool,
}

const MAX_LINE: usize = 4096;
const PR_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/\d+"#;
const ISSUE_RE: &str = r#"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/\d+"#;
const MAX_ARTIFACTS: usize = 500;
/// Lazy pruning threshold: avoid sorting 500+ artifacts on every single push past the cap.
const PRUNE_AT_ARTIFACTS: usize = MAX_ARTIFACTS + MAX_ARTIFACTS / 4;
/// The artifacts file tidied, with the kind of old files' links refined; true when that
/// changed anything (the file is worth rewriting).
fn read_artifacts(path: &std::path::Path) -> (Vec<Artifact>, bool) {
    let (mut arts, mut dirty) = tidy(
        std::fs::read(path)
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default(),
    );
    // older version files: PR/issue recorded as link — refine the kind
    for a in arts.iter_mut().filter(|a| a.kind == "link") {
        if link_kind(&a.text) != "link" {
            a.kind = link_kind(&a.text).to_string();
            dirty = true;
        }
    }
    (arts, dirty)
}

/// Plain-text links (before OSC 8) are junk: concatenated words, examples from output.
/// Only terminal hyperlinks remain.
fn tidy(arts: Vec<Artifact>) -> (Vec<Artifact>, bool) {
    let n = arts.len();
    let out: Vec<Artifact> = arts
        .into_iter()
        .filter(|a| !a.url.starts_with("http") || (a.hyper && link_ok(&a.url)))
        .collect();
    let changed = out.len() != n;
    (out, changed)
}

/// pr / issue / link — by URL shape.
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
fn osc_bodies(data: &[u8], mut each: impl FnMut(&[u8])) -> Vec<u8> {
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
            return if tail.len() < 4096 {
                tail.to_vec()
            } else {
                Vec::new()
            };
        };
        each(&data[body..end]);
        i = end + 1;
    }
    // ESC] may be cut right after the ESC
    match data[i..].last() {
        Some(0x1b) => vec![0x1b],
        _ => Vec::new(),
    }
}

/// The URL of an OSC 8 hyperlink body (`8 ; params ; URL`).
fn osc8_url(body: &[u8]) -> Option<String> {
    let seq = String::from_utf8_lossy(body.strip_prefix(b"8;")?);
    let (_, url) = seq.split_once(';')?;
    (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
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
        let mut found = None;
        self.scan(data, |b| {
            if let Some(n) = notification(b) {
                found = Some(n);
            }
        });
        found
    }

    /// Calls `each` with the body of every OSC sequence completed by `data`.
    fn scan(&mut self, data: &[u8], each: impl FnMut(&[u8])) {
        let joined;
        // the chunk is copied only to finish a sequence the previous one cut
        let raw = if self.tail.is_empty() {
            data
        } else {
            joined = [std::mem::take(&mut self.tail).as_slice(), data].concat();
            &joined[..]
        };
        self.tail = osc_bodies(raw, each);
    }
}

/// Program Status Protocol (OSC 7501): `ESC ] 7501 ; ? ST` capability probe or `key=value:...`
/// status report emitted by CLI agents (`agy`, Claude Code >= 2.1.295, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Osc7501 {
    /// Capability query (`7501;?`); the terminal replies with [`OSC7501_REPLY`].
    Query,
    /// Execution state update.
    Status(OscStatus),
}

/// Parsed OSC 7501 status payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OscStatus {
    pub state: OscState,
    pub kind: Option<String>,
    pub msg: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

/// Capability response to an OSC 7501 probe (`ESC ] 7501 ; ? ST`).
pub const OSC7501_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

/// Signals extracted from one PTY output chunk in a single OSC pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FeedSignals {
    pub added: bool,
    pub note: Option<String>,
    pub osc7501: Vec<Osc7501>,
}

fn parse_osc7501(body: &[u8]) -> Option<Osc7501> {
    let rest = std::str::from_utf8(body.strip_prefix(b"7501;")?).ok()?;
    if rest == "?" {
        return Some(Osc7501::Query);
    }
    let mut state = None;
    let mut kind = None;
    let mut msg = String::new();
    for pair in rest.split(':') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "state" => {
                state = match v {
                    "idle" => Some(OscState::Idle),
                    "working" => Some(OscState::Working),
                    "blocked" => Some(OscState::Blocked),
                    "done" => Some(OscState::Done),
                    "error" => Some(OscState::Error),
                    "clear" => Some(OscState::Clear),
                    _ => None,
                };
            }
            "kind" if !v.is_empty() => kind = Some(v.to_string()),
            "msg" | "message" if !v.is_empty() => {
                msg = decode_base64_utf8(v).unwrap_or_else(|| v.to_string());
            }
            _ => {}
        }
    }
    Some(Osc7501::Status(OscStatus {
        state: state?,
        kind,
        msg,
    }))
}

/// Decodes standard RFC 4648 base64 (with or without `=` padding) into UTF-8.
fn decode_base64_utf8(s: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    for b in s.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    String::from_utf8(buf).ok()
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
        let (patterns, default_only) = if cfg.patterns.is_empty() {
            (default_patterns()?, true)
        } else {
            let mut list: Vec<(String, String)> =
                vec![(DEFAULT_TODO_PATTERN.into(), "todo".into())];
            for p in &cfg.patterns {
                list.push((p.regex.clone(), p.label.clone()));
            }
            let set = RegexSet::new(list.iter().map(|(r, _)| r))?;
            let kinds = list
                .into_iter()
                .map(|(r, k)| Ok((k, regex::Regex::new(&r)?)))
                .collect::<Result<Vec<_>>>()?;
            (Arc::new(CompiledPatterns { set, kinds }), false)
        };
        let (artifacts, dirty) = read_artifacts(&path);
        let index = Self::build_index(&artifacts);
        Ok(Self {
            patterns,
            default_only,
            buf: String::new(),
            osc: OscNotify::default(),
            strip: Vec::new(),
            artifacts,
            index,
            path,
            dirty,
        })
    }

    fn build_index(artifacts: &[Artifact]) -> HashMap<String, usize> {
        artifacts
            .iter()
            .enumerate()
            .map(|(i, a)| (a.text.clone(), i))
            .collect()
    }

    fn prune_to_cap(&mut self) {
        if self.artifacts.len() > MAX_ARTIFACTS {
            self.artifacts.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
            self.artifacts.truncate(MAX_ARTIFACTS);
            self.index = Self::build_index(&self.artifacts);
        }
    }

    /// Feed output bytes (ANSI may remain — stripped here).
    /// Returns true if a new artifact appeared (worth flushing to disk right away:
    /// the agent may have printed a link and gone quiet).
    pub fn feed(&mut self, data: &[u8]) -> bool {
        self.feed_notify(data).0
    }

    /// `feed`, plus the text of the last desktop notification in `data` (`OscNotify`):
    /// one OSC pass serves both.
    pub fn feed_notify(&mut self, data: &[u8]) -> (bool, Option<String>) {
        let s = self.feed_signals(data);
        (s.added, s.note)
    }

    /// `feed`, plus desktop notifications and OSC 7501 status signals in one OSC pass.
    pub fn feed_signals(&mut self, data: &[u8]) -> FeedSignals {
        let mut links = Vec::new();
        let mut sig = FeedSignals::default();
        self.osc.scan(data, |b| {
            if let Some(u) = osc8_url(b) {
                links.push(u);
            } else if let Some(ev) = parse_osc7501(b) {
                sig.osc7501.push(ev);
            } else if let Some(n) = notification(b) {
                sig.note = Some(n);
            }
        });
        if self.patterns.set.is_empty() {
            return sig;
        }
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
        // Fast path: with only the default TODO/FIXME regex, clean newline-terminated chunks
        // without ANSI escapes or the keywords cannot match and skip ANSI stripping entirely.
        if self.default_only
            && self.buf.is_empty()
            && data.last().is_some_and(|&b| b == b'\n' || b == b'\r')
            && !data.contains(&0x1b)
            && !contains_todo_or_fixme(data)
        {
            sig.added = added;
            return sig;
        }
        // lines are sliced out of the buffer, not copied; it is taken for `scan_line(&mut self)`
        let mut buf = std::mem::take(&mut self.buf);
        let mut strip = std::mem::take(&mut self.strip);
        strip_ansi_into(data, &mut strip);
        buf.push_str(&String::from_utf8_lossy(&strip));
        self.strip = strip;
        let mut start = 0;
        while let Some(off) = buf[start..].find(['\n', '\r']) {
            added |= self.scan_line(buf[start..start + off].trim_end());
            start += off + 1;
        }
        buf.drain(..start);
        if buf.len() > MAX_LINE {
            buf.clear(); // overly long line without \n — reset
        }
        self.buf = buf;
        sig.added = added;
        sig
    }

    fn scan_line(&mut self, line: &str) -> bool {
        if line.len() < 8 {
            return false;
        }
        if self.default_only && !line.contains("TODO") && !line.contains("FIXME") {
            return false;
        }
        let mut end = line.len().min(MAX_LINE);
        while !line.is_char_boundary(end) {
            end -= 1; // do not split a multibyte character (e.g. Cyrillic) — otherwise panic
        }
        let line = &line[..end];
        // all matches on the line; same text = one finding with the most specific kind
        // (a PR URL matches both general `link` and `pr` — `pr` wins)
        let mut found: Vec<(String, String)> = Vec::new();
        for idx in self.patterns.set.matches(line).into_iter() {
            let (kind, re) = &self.patterns.kinds[idx];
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
            if let Some(&idx) = self.index.get(&text) {
                if let Some(a) = self.artifacts.get_mut(idx) {
                    a.count += 1;
                    a.last_seen = now.clone();
                    if a.kind == "link" && kind != "link" {
                        a.kind = kind; // old files: PR recorded as link
                    }
                    continue;
                }
            }
            added = true;
            let idx = self.artifacts.len();
            self.index.insert(text.clone(), idx);
            self.artifacts.push(Artifact {
                // only URL-like artifacts are openable (TODO is not)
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
                proven: false,
            });
        }
        if self.artifacts.len() >= PRUNE_AT_ARTIFACTS {
            self.prune_to_cap();
        }
        self.dirty = true;
        added
    }

    /// Read artifacts from file (for UI/protocol).
    /// Older version files: PR/issue recorded as link — kind is refined on read.
    pub fn load_artifacts(path: PathBuf) -> Vec<Artifact> {
        read_artifacts(&path).0
    }

    /// It extracts: false for `disabled` (no patterns, e.g. a profile whose regex failed).
    pub fn enabled(&self) -> bool {
        !self.patterns.set.is_empty()
    }

    /// No extraction (extraction disabled in profile).
    pub fn disabled(path: PathBuf) -> Self {
        Self {
            patterns: Arc::new(CompiledPatterns {
                set: RegexSet::empty(),
                kinds: Vec::new(),
            }),
            default_only: false,
            buf: String::new(),
            osc: OscNotify::default(),
            strip: Vec::new(),
            artifacts: Vec::new(),
            index: HashMap::new(),
            path,
            dirty: false,
        }
    }

    /// Flush to disk (called on daemon timer and at session exit).
    pub fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.prune_to_cap();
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

    /// The session's saved log has been fed through the extractor once: later output reaches
    /// it live, so the history is not rescanned on every start.
    pub fn history_scanned(&self) -> bool {
        history_marker(&self.path).exists()
    }

    pub fn mark_history_scanned(&self) -> std::io::Result<()> {
        std::fs::write(history_marker(&self.path), b"")
    }
}

/// `<id>.extracted.scanned` next to `<id>.extracted.json`: the log history was scanned.
pub fn history_marker(extracted: &std::path::Path) -> PathBuf {
    extracted.with_extension("scanned")
}

/// Strip ANSI escape sequences (state machine).
pub fn strip_ansi(data: &[u8]) -> String {
    let mut out = Vec::with_capacity(data.len());
    strip_ansi_into(data, &mut out);
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// `strip_ansi` into `out` (cleared first), so a caller can keep one buffer.
fn strip_ansi_into(data: &[u8], out: &mut Vec<u8>) {
    out.clear();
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
}

/// `https://github.com/o/r/pull/7[/files|#x|?y]` → (kind, the URL without the tail). A URL
/// that is not exactly this shape (`/pull/new/x`, `/pull/7abc`, `/pull/0`) is no PR.
pub(crate) fn gh_target(url: &str) -> Option<(&'static str, String)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"^(https://github\.com/[A-Za-z0-9_-][A-Za-z0-9_.-]*/[A-Za-z0-9_.-]*[A-Za-z0-9_-]/(pull|issues)/[1-9]\d*)(?:[/#?].*)?$",
        )
        .expect("static regex")
    });
    let c = re.captures(url)?;
    let kind = if &c[2] == "pull" { "pr" } else { "issue" };
    Some((kind, c[1].to_string()))
}

/// A link worth showing: a real host, no ellipsis from a shortened quote, no sample host,
/// and a claude.ai session link with its whole id.
fn link_ok(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let tld = host.rsplit('.').next().unwrap_or("");
    if !host.contains('.') || tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false; // `https://github`, `127.0.0.1`
    }
    if url.contains('…') || url.contains("...") {
        return false;
    }
    if host.split('.').any(|l| l == "example" || l == "localhost") || host == "x.io" {
        return false;
    }
    match path.strip_prefix("code/session_") {
        Some(id) if host == "claude.ai" => {
            id.len() >= 20 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => true,
    }
}

/// Commands of a shell line: heredoc bodies dropped, split at unquoted `; & | ( ) newline`, so
/// a `gh pr create` inside `--body "…"`, a heredoc or a `grep` pattern is not a command.
pub(crate) fn shell_commands(cmd: &str) -> Vec<String> {
    static HEREDOC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let hd = HEREDOC.get_or_init(|| {
        regex::Regex::new(r#"<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)"#).expect("static regex")
    });
    let mut text = String::new();
    let mut until: Option<String> = None;
    for line in cmd.lines() {
        if let Some(end) = &until {
            if line.trim() == end {
                until = None;
            }
            continue;
        }
        text.push_str(line);
        text.push('\n');
        until = hd.captures(line).map(|c| c[1].to_string());
    }
    let mut out = vec![String::new()];
    let mut quote = None;
    let mut escaped = false;
    for ch in text.chars() {
        match quote {
            _ if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '\\' => escaped = true,
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if matches!(ch, ';' | '&' | '|' | '(' | ')' | '\n') => {
                out.push(String::new());
                continue;
            }
            None => {}
        }
        if let Some(last) = out.last_mut() {
            last.push(ch);
        }
    }
    out.retain(|c| !c.trim().is_empty());
    out
}

/// One `gh` action in a shell command.
#[derive(Debug, PartialEq, Eq)]
struct GhAct {
    create: bool,
    merge: bool,
    kind: &'static str,
    /// `owner/repo` from `--repo` or the argument
    repo: Option<String>,
    number: Option<u64>,
    url: Option<String>,
}

/// PR or issue proof recognized directly from command output banners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputPrProof {
    pub(crate) kind: &'static str,
    pub(crate) url: String,
    /// True when the proof comes from `gh pr create` (or "already exists") rather than `remote:`.
    pub(crate) created_by_gh: bool,
}

fn is_spinner_only(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
}

fn is_valid_gh_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return false;
    }
    let valid_part = |p: &str| {
        !p.starts_with(['.', '-'])
            && !p.ends_with(['.', '-'])
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    valid_part(owner) && valid_part(name)
}

fn strip_ansi_if_present(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\x1b') {
        std::borrow::Cow::Owned(strip_ansi(text.as_bytes()))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Extracts PR/issue proofs emitted directly by `git push` or `gh pr create` banners,
/// regardless of which coding-agent client ran the command or whether the command line was
/// truncated or wrapped in a helper script.
pub(crate) fn extract_output_pr_proofs(output: &str) -> Vec<OutputPrProof> {
    let clean = strip_ansi_if_present(output);
    let mut out: Vec<OutputPrProof> = Vec::new();
    let mut expect_created_repo: Option<(String, usize)> = None;
    let mut expect_existing: Option<usize> = None;

    for line in clean.lines() {
        for raw_seg in line.split('\r') {
            let seg = raw_seg.trim();
            if seg.is_empty() || is_spinner_only(seg) {
                continue;
            }
            if let Some(rest) = seg.strip_prefix("remote:") {
                if let Some((kind, url)) = rest.split_whitespace().next().and_then(gh_target) {
                    out.push(OutputPrProof {
                        kind,
                        url,
                        created_by_gh: false,
                    });
                }
            }
            if let Some(rest) = seg.strip_prefix("Creating pull request for ") {
                if let Some((_, repo_tail)) = rest.rsplit_once(" in ") {
                    if let Some(repo) = repo_tail.split_whitespace().next() {
                        if is_valid_gh_repo(repo) {
                            expect_created_repo = Some((repo.to_string(), 6));
                            continue;
                        }
                    }
                }
            }
            if seg.starts_with("a pull request for branch \"") && seg.ends_with("already exists:") {
                expect_existing = Some(3);
                continue;
            }
            if let Some((repo, left)) = expect_created_repo.as_mut() {
                let candidate = seg.split_whitespace().last().and_then(gh_target);
                let expected_prefix = format!("https://github.com/{repo}/pull/");
                if let Some((kind, url)) = candidate {
                    if kind == "pr" {
                        if url.starts_with(&expected_prefix) {
                            out.push(OutputPrProof {
                                kind,
                                url,
                                created_by_gh: true,
                            });
                        }
                        expect_created_repo = None;
                        continue;
                    }
                }
                if seg.starts_with(['+', '-', '>']) || *left <= 1 {
                    expect_created_repo = None;
                } else {
                    *left -= 1;
                }
            }
            if let Some(left) = expect_existing.as_mut() {
                if let Some((kind, url)) = seg.split_whitespace().last().and_then(gh_target) {
                    if kind == "pr" {
                        out.push(OutputPrProof {
                            kind,
                            url,
                            created_by_gh: true,
                        });
                        expect_existing = None;
                        continue;
                    }
                }
                if *left <= 1 {
                    expect_existing = None;
                } else {
                    *left -= 1;
                }
            }
        }
    }
    out
}

/// Extracts a `(number, url, action)` PR activity step from a completed shell command and its
/// output, shared across all client activity parsers.
///
/// Recognizes `"created"` (`gh ... pr create`) and `"merged"` (`gh ... pr merge`). When `cmd`
/// lacks an explicit `gh` subcommand (for example when truncated or wrapped in a script), falls
/// back to `gh pr create` banners in `output` (`created_by_gh == true`), never emitting a false
/// `"created"` step from plain `git push` `remote:` lines.
pub(crate) fn pr_step_from_shell(cmd: &str, output: &str) -> Option<(u64, String, String)> {
    let clean = strip_ansi_if_present(output);
    let first_pr_url = || {
        clean.lines().flat_map(|l| l.split('\r')).find_map(|seg| {
            seg.split_whitespace().find_map(|w| {
                let w = w.trim_end_matches(['.', ',', ';', ')', '"', '\'']);
                let (kind, base) = gh_target(w)?;
                (kind == "pr").then_some(base)
            })
        })
    };
    let to_step = |url: String, action: &str| {
        let number: u64 = url.rsplit('/').next()?.parse().ok()?;
        Some((number, url, action.to_string()))
    };
    for c in shell_commands(cmd) {
        let words: Vec<&str> = c
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']))
            .collect();
        let Some(act) = gh_act(&words) else { continue };
        if act.kind != "pr" {
            continue;
        }
        if act.create {
            if let Some(url) = first_pr_url() {
                return to_step(url, "created");
            }
        } else if act.merge {
            let url = first_pr_url().or(act.url).or_else(|| {
                Some(format!(
                    "https://github.com/{}/pull/{}",
                    act.repo?, act.number?
                ))
            });
            if let Some(url) = url {
                return to_step(url, "merged");
            }
        }
    }
    extract_output_pr_proofs(&clean)
        .into_iter()
        .find(|p| p.kind == "pr" && p.created_by_gh)
        .and_then(|p| to_step(p.url, "created"))
}

/// Words before the program: `FOO=1`, `then`, `do`, `!`, `time`.
fn is_prefix_word(w: &str) -> bool {
    matches!(w, "then" | "do" | "else" | "!" | "time" | "{" | "if")
        || w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Returns true when every command in `cmd` is a pure read/inspection command (so PR banners
/// quoted in logs, diffs, or search output are never mistaken for live `git push`/`gh pr create`
/// evidence).
fn is_read_only_shell(cmd: &str) -> bool {
    const READ_CMDS: &[&str] = &[
        "cat", "head", "tail", "sed", "awk", "grep", "rg", "ag", "ack", "less", "more", "bat",
        "nl", "wc", "sort", "uniq", "cut", "tr", "ls", "find", "fd", "echo", "printf",
    ];
    const READ_GIT: &[&str] = &[
        "log",
        "show",
        "diff",
        "grep",
        "status",
        "branch",
        "rev-parse",
    ];
    let cmds = shell_commands(cmd);
    if cmds.is_empty() {
        return false;
    }
    cmds.iter().all(|c| {
        let words: Vec<&str> = c
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']))
            .collect();
        let Some(at) = words.iter().position(|w| !is_prefix_word(w)) else {
            return false;
        };
        let words = &words[at..];
        let prog = *words.first().unwrap_or(&"");
        if READ_CMDS.contains(&prog) {
            return true;
        }
        if prog != "git" {
            return false;
        }
        let mut i = 1;
        while let Some(&w) = words.get(i) {
            if matches!(w, "-C" | "-c" | "--git-dir" | "--work-tree") {
                i += 2;
                continue;
            }
            if w == "--no-pager"
                || w.starts_with("--git-dir=")
                || w.starts_with("--work-tree=")
                || w.starts_with('-')
            {
                i += 1;
                continue;
            }
            return READ_GIT.contains(&w);
        }
        false
    })
}

/// Consumes repeated `-R <val>`, `-R<val>`, `--repo <val>`, and `--repo=<val>` flags.
fn consume_repo_flags(words: &[&str], i: &mut usize, repo: &mut Option<String>) {
    while let Some(&w) = words.get(*i) {
        if w == "-R" || w == "--repo" {
            if let Some(&val) = words.get(*i + 1) {
                if !val.is_empty() {
                    *repo = Some(val.to_string());
                }
                *i += 2;
                continue;
            }
            break;
        }
        if let Some(val) = w
            .strip_prefix("--repo=")
            .or_else(|| w.strip_prefix("-R").filter(|v| !v.is_empty()))
        {
            if !val.is_empty() {
                *repo = Some(val.to_string());
            }
            *i += 1;
            continue;
        }
        break;
    }
}

/// `gh pr|issue <verb> …` and `gh api repos/o/r/pulls/7…`; anything else (`gh pr list`, a
/// bare `gh pr view` of the current branch) names no single PR.
fn gh_act(words: &[&str]) -> Option<GhAct> {
    static API: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let api = API.get_or_init(|| {
        regex::Regex::new(
            r"^/?repos/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/(pulls|issues)/([1-9]\d*)(?:[/?].*)?$",
        )
        .expect("static regex")
    });
    const VERBS: [&str; 11] = [
        "view", "checks", "diff", "comment", "review", "edit", "ready", "close", "reopen", "merge",
        "checkout",
    ];
    let at = words.iter().position(|w| !is_prefix_word(w))?;
    let words = &words[at..];
    if words.first() != Some(&"gh") {
        return None;
    }
    let mut i = 1;
    let mut repo: Option<String> = None;
    consume_repo_flags(words, &mut i, &mut repo);
    let kind = match *words.get(i)? {
        "api" => {
            let rest = words.get(i + 1..)?;
            let c = rest.iter().find_map(|w| api.captures(w))?;
            return Some(GhAct {
                create: false,
                merge: false,
                kind: if &c[2] == "pulls" { "pr" } else { "issue" },
                repo: Some(c[1].to_string()),
                number: c[3].parse().ok(),
                url: None,
            });
        }
        "pr" => "pr",
        "issue" => "issue",
        _ => return None,
    };
    i += 1;
    consume_repo_flags(words, &mut i, &mut repo);
    let verb = *words.get(i)?;
    let create = verb == "create";
    let merge = verb == "merge";
    if !create && !VERBS.contains(&verb) {
        return None;
    }
    let rest = &words[i + 1..];
    let mut act = GhAct {
        create,
        merge,
        kind,
        repo,
        number: None,
        url: None,
    };
    let mut flag = "";
    for w in rest {
        if w.starts_with('-') {
            flag = w;
            if let Some(r) = w
                .strip_prefix("--repo=")
                .or_else(|| w.strip_prefix("-R").filter(|v| !v.is_empty()))
            {
                if !r.is_empty() {
                    act.repo = Some(r.to_string());
                }
                flag = "";
            }
            continue;
        }
        if flag == "--repo" || flag == "-R" {
            act.repo = Some((*w).to_string());
        } else if flag.is_empty() && act.number.is_none() && act.url.is_none() {
            if let Some((k, u)) = gh_target(w) {
                act.url = (k == kind).then_some(u);
            } else if w.bytes().all(|b| b.is_ascii_digit()) {
                act.number = w.parse().ok().filter(|n| *n > 0);
            }
        }
        flag = "";
    }
    (create || merge || act.number.is_some() || act.url.is_some()).then_some(act)
}

/// A `gh` answer that names no PR even if the exit code got lost in a pipe.
fn gh_failed(text: &str) -> bool {
    [
        "Could not resolve to a",
        "no pull requests found",
        "HTTP 404",
    ]
    .iter()
    .any(|m| text.contains(m))
}

/// Client-agnostic artifact accumulator and proof engine fed by a [`TranscriptParser`].
///
/// Owns deduplication, per-directory `git remote` caching, final-answer link/file extraction,
/// shown-image tracking, shell `gh` / `git push` proof extraction, and command-output banner
/// recognition so new agent clients only translate their transcript format into semantic calls.
#[derive(Clone)]
pub struct ArtifactSink {
    out: Vec<Artifact>,
    /// `owner/repo` by directory: `git remote` once per checkout
    repos: HashMap<String, Option<String>>,
    /// the repo of the last action, for a `gh pr view 7` in a worktree that is gone
    last_repo: Option<String>,
    /// the agent's last text so far, ts: the answer if no tool call follows
    last_text: Option<(String, String)>,
    /// images of the turn's last run of image reads: shown to the user with the answer
    shown: Vec<String>,
    /// whether the last tool call was an image read
    shown_last: bool,
    /// whether final turn answers and shown images are recorded (false for subagents)
    collect_answers: bool,
}

impl Default for ArtifactSink {
    fn default() -> Self {
        Self::new(true)
    }
}

impl ArtifactSink {
    /// Creates a new sink; pass `collect_answers = false` for subagent transcripts.
    pub fn new(collect_answers: bool) -> Self {
        Self {
            out: Vec::new(),
            repos: HashMap::new(),
            last_repo: None,
            last_text: None,
            shown: Vec::new(),
            shown_last: false,
            collect_answers,
        }
    }

    fn add(&mut self, kind: &str, url: String, text: &str, ts: &str, created: bool) {
        if let Some(a) = self.out.iter_mut().find(|a| a.url == url) {
            a.count += 1;
            a.last_seen = ts.into();
            a.created |= created;
        } else {
            self.out.push(Artifact {
                kind: kind.into(),
                text: text.into(),
                url,
                first_seen: ts.into(),
                last_seen: ts.into(),
                count: 1,
                hyper: true,
                created,
                proven: true,
            });
        }
    }

    fn proof(&mut self, kind: &str, url: String, ts: &str, created: bool) {
        self.last_repo = url
            .strip_prefix("https://github.com/")
            .map(|r| r.split('/').take(2).collect::<Vec<_>>().join("/"));
        let text = url.clone();
        self.add(kind, url, &text, ts, created);
    }

    fn repo_at(&mut self, dir: &str) -> Option<String> {
        self.repos
            .entry(dir.to_string())
            .or_insert_with(|| {
                crate::github::repo_of(std::path::Path::new(dir)).map(|(o, r)| format!("{o}/{r}"))
            })
            .clone()
    }

    /// Records a file created or modified by an agent tool call.
    pub fn record_file(&mut self, path: &str, ts: &str, created: bool) {
        if !path.is_empty() {
            self.add("file", format!("file://{path}"), path, ts, created);
        }
    }

    /// Records that the agent invoked a tool, clearing pending answer text and tracking
    /// consecutive image reads shown to the user before the final answer.
    pub fn record_tool_use(&mut self, image_path: Option<&str>) {
        self.last_text = None;
        if let Some(f) = image_path {
            if !self.shown_last {
                self.shown.clear(); // a new run replaces the earlier one
            }
            self.shown.push(f.to_string());
        }
        self.shown_last = image_path.is_some();
    }

    /// Records evidence from a completed shell command and its output.
    pub fn record_shell_result(
        &mut self,
        cmd: &str,
        cwd: &str,
        output: &str,
        failed: bool,
        ts: &str,
    ) {
        let mut dir = cwd.to_string();
        let cleaned = strip_ansi_if_present(output);
        let res_text = cleaned.as_ref();
        // a failed `gh pr create` still names the PR it hit: "already exists:\n<url>"
        let printed = res_text
            .lines()
            .rev()
            .find_map(|l| l.split_whitespace().last().and_then(gh_target));
        let mut emitted: Vec<String> = Vec::new();
        for c in shell_commands(cmd) {
            let words: Vec<&str> = c
                .split_whitespace()
                .map(|w| w.trim_matches(['"', '\'']))
                .collect();
            if words.first() == Some(&"cd") && words.get(1).is_some_and(|d| d.starts_with('/')) {
                dir = words[1].to_string();
                continue;
            }
            let Some(act) = gh_act(&words) else { continue };
            if act.create {
                if let Some((kind, url)) = printed.clone().filter(|(k, _)| *k == act.kind) {
                    emitted.push(url.clone());
                    self.proof(kind, url, ts, true);
                }
                continue;
            }
            if failed || gh_failed(res_text) {
                continue;
            }
            let repo = match act.repo {
                Some(r) => Some(r),
                None if act.url.is_some() => None,
                None => self.repo_at(&dir).or_else(|| self.last_repo.clone()),
            };
            let page = if act.kind == "pr" { "pull" } else { "issues" };
            let url = act
                .url
                .or_else(|| {
                    let (r, n) = (repo?, act.number?);
                    Some(format!("https://github.com/{r}/{page}/{n}"))
                })
                .or_else(|| {
                    (act.merge && act.number.is_none())
                        .then(|| {
                            printed
                                .clone()
                                .filter(|(k, _)| *k == act.kind)
                                .map(|(_, u)| u)
                        })
                        .flatten()
                });
            // `{owner}/{repo}` and the like fail the shape
            if let Some((k, u)) = url.as_deref().and_then(gh_target) {
                emitted.push(u.clone());
                self.proof(k, u, ts, false);
            }
        }
        if !is_read_only_shell(cmd) {
            for p in extract_output_pr_proofs(res_text) {
                if !emitted.iter().any(|u| u == &p.url) {
                    self.proof(p.kind, p.url, ts, true);
                }
            }
        }
    }

    /// Records PR/issue proofs recognized directly in raw command output (e.g. `git push`
    /// `remote:` lines or `gh pr create` banners from truncated or wrapped commands).
    pub fn record_command_output(&mut self, output: &str, ts: &str) {
        for p in extract_output_pr_proofs(output) {
            self.proof(p.kind, p.url, ts, true);
        }
    }

    /// Records evidence from a completed MCP pull-request tool call.
    #[allow(clippy::too_many_arguments)]
    pub fn record_mcp_pr(
        &mut self,
        name: &str,
        owner: Option<&str>,
        repo: Option<&str>,
        number: Option<u64>,
        output: &str,
        failed: bool,
        ts: &str,
    ) {
        if failed {
            return;
        }
        if name.ends_with("create_pull_request") {
            let url = output
                .split(['"', ' ', '\n'])
                .filter_map(gh_target)
                .find(|(k, _)| *k == "pr");
            if let Some((k, u)) = url {
                self.proof(k, u, ts, true);
            }
            return;
        }
        if let (Some(o), Some(r), Some(n)) = (owner, repo, number) {
            if let Some((k, u)) = gh_target(&format!("https://github.com/{o}/{r}/pull/{n}")) {
                self.proof(k, u, ts, false);
            }
        }
    }

    /// Records assistant text that may become the turn's final answer if no tool call follows.
    pub fn record_assistant_text(&mut self, text: &str, ts: &str) {
        self.last_text = Some((text.to_string(), ts.to_string()));
    }

    /// Ends the current turn, flushing the pending answer and shown images when enabled.
    pub fn end_turn(&mut self) {
        if let Some((text, at)) = self.last_text.take().filter(|_| self.collect_answers) {
            self.answer(&text, &at);
            self.shown(&at);
        }
        self.shown.clear();
        self.shown_last = false;
    }

    /// Flushes the pending answer and shown images at end-of-file.
    pub fn finish(&mut self) {
        if let Some((text, at)) = self.last_text.take().filter(|_| self.collect_answers) {
            self.answer(&text, &at);
            self.shown(&at);
        }
    }

    pub(crate) fn has_pending_answer(&self) -> bool {
        self.last_text.is_some()
    }

    pub(crate) fn artifacts(&self) -> &[Artifact] {
        &self.out
    }

    pub(crate) fn into_artifacts(self) -> Vec<Artifact> {
        self.out
    }

    /// The agent's answer of a turn: its last text with no tool call after it. A PR named
    /// there proves nothing (prose quotes PRs); plain links and existing files are what it handed
    /// over.
    fn answer(&mut self, text: &str, ts: &str) {
        let home = std::env::var("HOME").ok();
        self.answer_with_home(text, ts, home.as_deref());
    }

    fn answer_with_home(&mut self, text: &str, ts: &str, home: Option<&str>) {
        static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let url = URL.get_or_init(|| {
            regex::Regex::new(r#"https?://[^\s"'<>()\[\]{}`|\\]+"#).expect("static regex")
        });
        for m in url.find_iter(text) {
            let u = m
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
            let gh_item = u.starts_with("https://github.com/")
                && (u.contains("/pull/") || u.contains("/issues/"));
            if !gh_item && link_ok(u) {
                self.add("link", u.into(), u, ts, false);
            }
        }
        // files it handed over by path (`/...` or `~/...`) or `file://` link (made by a shell command, not Write)
        for w in text.split(|c: char| c.is_whitespace() || "`\"'()<>[]".contains(c)) {
            let f = w.trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
            let Some(path) = expand_answer_path(f, home) else {
                continue;
            };
            if std::path::Path::new(&path).is_file() {
                self.add("file", format!("file://{path}"), &path, ts, false);
            }
        }
    }

    /// Images the agent looked at right before its answer: it showed them to the user.
    fn shown(&mut self, ts: &str) {
        let files = std::mem::take(&mut self.shown);
        for f in files {
            self.add("file", format!("file://{f}"), &f, ts, false);
        }
    }
}

/// Per-client incremental transcript parser feeding semantic events into an [`ArtifactSink`].
pub trait TranscriptParser: Send {
    /// Parses complete or trailing transcript lines, pushing extracted events into `sink`.
    fn feed(&mut self, data: &str, sink: &mut ArtifactSink);

    /// Clones parser state for speculative trailing-line finalization without mutating the
    /// committed checkpoint.
    fn box_clone(&self) -> Box<dyn TranscriptParser>;
}

/// File endings `Read` / `read_file` shows as an image.
const IMAGE_EXT: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

pub(crate) fn is_image_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    IMAGE_EXT.iter().any(|e| lower.ends_with(e))
}

/// Expands a file token from an agent's final answer (`file://...`, `/...`, or `~/...`)
/// into an absolute path string.
fn expand_answer_path(token: &str, home: Option<&str>) -> Option<String> {
    if let Some(p) = file_url_path(token) {
        Some(p)
    } else if token.starts_with('/') {
        Some(token.to_string())
    } else if let Some(rest) = token.strip_prefix("~/") {
        let h = home?.trim_end_matches('/');
        if h.is_empty() {
            return None;
        }
        Some(format!("{h}/{rest}"))
    } else {
        None
    }
}

/// Extracts an absolute path from a `file://` URL (`file:///path/to/file#L10-L20` or
/// `file://localhost/path/to/file`), dropping any `#fragment` or `?query` and percent-decoding.
pub fn file_url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let path = rest.split(['#', '?']).next().unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    Some(percent_decode(path))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Transcript format parsed by [`Transcript`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TranscriptFormat {
    #[default]
    Claude,
    Agy,
    Codex,
}

impl From<crate::agent::AgentKind> for TranscriptFormat {
    fn from(kind: crate::agent::AgentKind) -> Self {
        match kind {
            crate::agent::AgentKind::Agy => Self::Agy,
            crate::agent::AgentKind::Codex => Self::Codex,
            crate::agent::AgentKind::Claude
            | crate::agent::AgentKind::Opencode
            | crate::agent::AgentKind::Generic => Self::Claude,
        }
    }
}

impl From<TranscriptFormat> for crate::agent::AgentKind {
    fn from(format: TranscriptFormat) -> Self {
        match format {
            TranscriptFormat::Claude => Self::Claude,
            TranscriptFormat::Agy => Self::Agy,
            TranscriptFormat::Codex => Self::Codex,
        }
    }
}

impl TranscriptFormat {
    pub(crate) fn adapter(self) -> &'static dyn crate::backend::TranscriptAdapter {
        crate::backend::backend(self.into())
            .transcript()
            .expect("TranscriptFormat maps to a backend with a TranscriptAdapter")
    }
}

/// Incremental checkpoint state for one subagent transcript.
struct SubagentScanState {
    parser: Box<dyn TranscriptParser>,
    sink: ArtifactSink,
    offset: u64,
    ino: u64,
    head: Vec<u8>,
}

impl SubagentScanState {
    fn for_adapter(adapter: &'static dyn crate::backend::TranscriptAdapter) -> Self {
        Self {
            parser: adapter.new_artifact_parser(),
            sink: ArtifactSink::new(false),
            offset: 0,
            ino: 0,
            head: Vec::new(),
        }
    }
}

impl Clone for SubagentScanState {
    fn clone(&self) -> Self {
        Self {
            parser: self.parser.box_clone(),
            sink: self.sink.clone(),
            offset: self.offset,
            ino: self.ino,
            head: self.head.clone(),
        }
    }
}

/// A session's transcript scanned up to `offset`: a live one grows by a line per message
/// and tens of MB are not re-read for each.
pub struct Transcript {
    adapter: &'static dyn crate::backend::TranscriptAdapter,
    parser: Box<dyn TranscriptParser>,
    sink: ArtifactSink,
    /// bytes of the main file consumed, up to its last complete line
    offset: u64,
    /// inode of the main file: a new one is a rewrite (write + rename), read from the start
    ino: u64,
    /// the first bytes of the main file consumed (up to `HEAD_LEN`): an in-place rewrite that
    /// keeps the inode and does not shrink the file, but changes them, is read from the start
    head: Vec<u8>,
    /// when `sink.repos` (`git remote` per folder) was last emptied: a changed remote shows
    repos_at: Option<std::time::Instant>,
    /// Incremental per-subagent scanners (e.g. Claude `<session>/subagents/*.jsonl`).
    subagents: HashMap<PathBuf, SubagentScanState>,
}

impl Clone for Transcript {
    fn clone(&self) -> Self {
        Self {
            adapter: self.adapter,
            parser: self.parser.box_clone(),
            sink: self.sink.clone(),
            offset: self.offset,
            ino: self.ino,
            head: self.head.clone(),
            repos_at: self.repos_at,
            subagents: self.subagents.clone(),
        }
    }
}

impl Default for Transcript {
    fn default() -> Self {
        Self::for_format(TranscriptFormat::Claude)
    }
}

fn merge_artifacts(dst: &mut Vec<Artifact>, src: &[Artifact]) {
    for a in src {
        if let Some(existing) = dst.iter_mut().find(|e| e.url == a.url) {
            existing.count += a.count;
            existing.last_seen = a.last_seen.clone();
            existing.created |= a.created;
            existing.proven |= a.proven;
        } else {
            dst.push(a.clone());
        }
    }
}

/// How many leading bytes of a transcript `Transcript::head` keeps.
const HEAD_LEN: usize = 1024;

/// How long a folder's `owner/repo` is trusted before `git remote` is asked again.
const REPOS_TTL: std::time::Duration = std::time::Duration::from_secs(600);

impl Transcript {
    /// Creates an incremental scanner driven by any backend [`TranscriptAdapter`].
    pub fn for_adapter(adapter: &'static dyn crate::backend::TranscriptAdapter) -> Self {
        Self {
            adapter,
            parser: adapter.new_artifact_parser(),
            sink: ArtifactSink::new(true),
            offset: 0,
            ino: 0,
            head: Vec::new(),
            repos_at: None,
            subagents: HashMap::new(),
        }
    }

    /// Creates an incremental scanner for the given [`TranscriptFormat`].
    pub fn for_format(format: TranscriptFormat) -> Self {
        Self::for_adapter(format.adapter())
    }

    /// `transcript_artifacts`, reading only what was appended to `path` and each subagent
    /// transcript since the last call.
    pub fn update(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::MetadataExt;
        if self.repos_at.is_none_or(|t| t.elapsed() > REPOS_TTL) {
            self.sink.repos.clear();
            self.repos_at = Some(std::time::Instant::now());
        }
        let mut tail = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let md = f.metadata()?;
            // an in-place rewrite keeps the inode; one to the same or a longer length shows by
            // its first bytes. shortcut: a rewrite that keeps them is still missed.
            let head_changed = !self.head.is_empty() && {
                use std::os::unix::fs::FileExt;
                let mut h = vec![0; self.head.len()];
                f.read_exact_at(&mut h, 0).is_err() || h != self.head
            };
            if md.len() < self.offset || md.ino() != self.ino || head_changed {
                let repos_at = self.repos_at;
                let adapter = self.adapter;
                *self = Self::for_adapter(adapter); // rewritten, not appended to
                self.repos_at = repos_at;
                self.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(self.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            let adapter = self.adapter;
            *self = Self::for_adapter(adapter);
            tail.clear();
        }
        // a line still being written waits for its newline before it joins the checkpoint
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // below `HEAD_LEN` the head is the whole consumed part, so `tail` continues it
        let more = HEAD_LEN.saturating_sub(self.head.len()).min(done);
        self.head.extend_from_slice(&tail[..more]);
        if done > 0 {
            let chunk = String::from_utf8_lossy(&tail[..done]);
            self.parser.feed(&chunk, &mut self.sink);
            self.offset += done as u64;
        }
        let mut out = if done < tail.len() || self.sink.has_pending_answer() {
            let mut view = self.sink.clone();
            if done < tail.len() {
                let mut parser_view = self.parser.box_clone();
                let chunk = String::from_utf8_lossy(&tail[done..]);
                parser_view.feed(&chunk, &mut view);
            }
            view.finish();
            // `git remote` answers found while finalizing the view outlive it (`REPOS_TTL`)
            self.sink.repos.extend(std::mem::take(&mut view.repos));
            view.into_artifacts()
        } else {
            self.sink.artifacts().to_vec()
        };
        let sub_paths = self.adapter.subagent_artifact_files(path);
        self.subagents
            .retain(|p, _| sub_paths.iter().any(|sp| sp == p));
        for p in &sub_paths {
            let sub_out = self.update_subagent(p);
            merge_artifacts(&mut out, &sub_out);
        }
        for f in self.adapter.extra_artifact_files(path) {
            let p = f.to_string_lossy();
            let url = format!("file://{p}");
            if !out.iter().any(|a| a.url == url) {
                out.push(Artifact {
                    kind: "file".into(),
                    text: p.into_owned(),
                    url,
                    first_seen: String::new(),
                    last_seen: String::new(),
                    count: 1,
                    hyper: true,
                    created: true,
                    proven: true,
                });
            }
        }
        out
    }

    fn update_subagent(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::{FileExt, MetadataExt};

        let adapter = self.adapter;
        let st = self
            .subagents
            .entry(path.to_path_buf())
            .or_insert_with(|| SubagentScanState::for_adapter(adapter));
        let mut tail = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let md = f.metadata()?;
            let head_changed = !st.head.is_empty() && {
                let mut h = vec![0u8; st.head.len()];
                f.read_exact_at(&mut h, 0).is_err() || h != st.head
            };
            if md.len() < st.offset || md.ino() != st.ino || head_changed {
                *st = SubagentScanState::for_adapter(adapter);
                st.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(st.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            *st = SubagentScanState::for_adapter(adapter);
            return Vec::new();
        }
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let more = HEAD_LEN.saturating_sub(st.head.len()).min(done);
        st.head.extend_from_slice(&tail[..more]);

        // Share the main transcript's `git remote` cache with zero cloning.
        std::mem::swap(&mut self.sink.repos, &mut st.sink.repos);
        if st.sink.last_repo.is_none() {
            st.sink.last_repo = self.sink.last_repo.clone();
        }
        if done > 0 {
            let chunk = String::from_utf8_lossy(&tail[..done]);
            st.parser.feed(&chunk, &mut st.sink);
            st.offset += done as u64;
        }
        let out = if done < tail.len() {
            let mut view = st.sink.clone();
            let mut parser_view = st.parser.box_clone();
            let chunk = String::from_utf8_lossy(&tail[done..]);
            parser_view.feed(&chunk, &mut view);
            view.finish();
            st.sink.repos.extend(std::mem::take(&mut view.repos));
            view.into_artifacts()
        } else {
            st.sink.artifacts().to_vec()
        };
        std::mem::swap(&mut self.sink.repos, &mut st.sink.repos);
        out
    }
}

/// Top-level `*.md` and image artifacts stored beside an `agy` transcript in `brain/<id>/`.
pub(crate) fn agy_artifact_files(transcript: &std::path::Path) -> Vec<PathBuf> {
    let Some(logs) = transcript.parent() else {
        return Vec::new();
    };
    if logs.file_name().and_then(|n| n.to_str()) != Some("logs") {
        return Vec::new();
    }
    let Some(sys_gen) = logs.parent() else {
        return Vec::new();
    };
    if sys_gen.file_name().and_then(|n| n.to_str()) != Some(".system_generated") {
        return Vec::new();
    }
    let Some(brain_dir) = sys_gen.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(brain_dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| {
        p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
            && (p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"))
                || p.to_str().is_some_and(is_image_path))
    });
    files.sort();
    files
}

/// `<session>.jsonl` first, then its subagents' transcripts in name order.
pub fn transcript_files(path: &std::path::Path) -> Vec<PathBuf> {
    let mut subs: Vec<PathBuf> = std::fs::read_dir(crate::paths::claude_subagents_dir(path))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    subs.retain(|p| p.extension().is_some_and(|e| e == "jsonl"));
    subs.sort();
    subs.insert(0, path.to_path_buf());
    subs
}

/// PRs, issues, links and edited files of a Claude Code session (`<session>.jsonl` and its
/// subagents' transcripts), live or not. A PR or issue counts only with evidence that the
/// session worked with it: its own `gh` / MCP call that succeeded, or GitHub's answer to its
/// push. URLs in tool output and prose are quotes (fixtures, docs, other sessions). Links
/// are those in the agent's final answer of a turn: what it handed to the user.
pub fn transcript_artifacts(path: &std::path::Path) -> Vec<Artifact> {
    Transcript::default().update(path)
}

#[cfg(test)]
mod transcript_tests {
    use super::*;

    /// A folder's `owner/repo` is kept within `REPOS_TTL` and asked again after it.
    #[test]
    fn repos_cache_expires_after_its_ttl() {
        let file = std::env::temp_dir().join(format!("pa-repos-ttl-{}.jsonl", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let file = file.as_path();
        let mut t = Transcript::default();
        t.update(file);
        t.sink.repos.insert("/w".into(), Some("acme/app".into()));
        t.update(file);
        assert!(t.sink.repos.contains_key("/w"), "fresh entry kept");
        t.repos_at = std::time::Instant::now().checked_sub(REPOS_TTL * 2);
        t.update(file);
        assert!(t.sink.repos.is_empty(), "expired entry dropped");
        let _ = std::fs::remove_file(file);
    }

    /// An in-place rewrite (same inode) to a longer file is read from the start.
    #[test]
    fn an_in_place_rewrite_to_a_longer_file_is_read_again() {
        let edit = |file: &str| {
            format!(
                "{}\n",
                serde_json::json!({"type":"assistant","timestamp":"t","message":{"content":[
                    {"type":"tool_use","id":file,"name":"Edit","input":{"file_path":file}}]}})
            )
        };
        let files = |a: Vec<Artifact>| -> Vec<String> {
            a.into_iter()
                .filter(|a| a.kind == "file")
                .map(|a| a.text)
                .collect()
        };
        let path = std::env::temp_dir().join(format!("pa-inplace-{}.jsonl", std::process::id()));
        std::fs::write(&path, edit("/a")).unwrap();
        let mut t = Transcript::default();
        assert_eq!(files(t.update(&path)), ["/a"]);
        let ino = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());
        // `fs::write` truncates the same file: the inode stays
        std::fs::write(&path, edit("/b") + &edit("/c")).unwrap();
        let same = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());
        assert_eq!(ino, same);
        assert_eq!(files(t.update(&path)), ["/b", "/c"]);
        let _ = std::fs::remove_file(&path);
    }

    /// A file named by its path in the answer is an artifact if it exists; a missing one is not.
    #[test]
    fn answer_hands_over_existing_files() {
        let f = std::env::temp_dir().join(format!("pa-answer-{}.csv", std::process::id()));
        std::fs::write(&f, b"a").unwrap();
        let f = f.to_str().unwrap();
        let mut t = Transcript::default();
        t.sink
            .answer(&format!("CSV: {f}. Also `/no/such/file.csv`."), "t");
        let got: Vec<_> = t
            .sink
            .out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str()))
            .collect();
        assert_eq!(got, [("file", format!("file://{f}").as_str())]);
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn osc7501_query_and_status_parse_across_chunks() {
        let mut ex = Extractor::disabled(std::env::temp_dir().join("pa-osc7501.json"));
        // Query split across two chunks.
        let s1 = ex.feed_signals(b"hi\x1b]750");
        assert!(s1.osc7501.is_empty());
        let s2 = ex.feed_signals(b"1;?\x1b\\");
        assert_eq!(s2.osc7501, [Osc7501::Query]);

        // Blocked with base64 message (`Allow deploy?`) + done + working.
        let s3 = ex.feed_signals(
            b"\x1b]7501;state=working\x07\
              \x1b]7501;state=blocked:kind=permission:msg=QWxsb3cgZGVwbG95Pw==\x1b\\\
              \x1b]7501;state=done\x07",
        );
        assert_eq!(
            s3.osc7501,
            [
                Osc7501::Status(OscStatus {
                    state: OscState::Working,
                    kind: None,
                    msg: String::new(),
                }),
                Osc7501::Status(OscStatus {
                    state: OscState::Blocked,
                    kind: Some("permission".into()),
                    msg: "Allow deploy?".into(),
                }),
                Osc7501::Status(OscStatus {
                    state: OscState::Done,
                    kind: None,
                    msg: String::new(),
                }),
            ]
        );
    }

    /// A file sent with SendUserFile is an artifact; a relative path is resolved against cwd.
    #[test]
    fn sent_files_are_artifacts() {
        let f = std::env::temp_dir().join(format!("pa-send-{}.jsonl", std::process::id()));
        let line = r#"{"type":"assistant","cwd":"/w","timestamp":"t","message":{"content":[{"type":"tool_use","id":"1","name":"SendUserFile","input":{"files":["/s/a.png","b.html"]}}]}}"#;
        std::fs::write(&f, format!("{line}\n")).unwrap();
        let urls: Vec<_> = transcript_artifacts(&f)
            .into_iter()
            .map(|a| a.url)
            .collect();
        let _ = std::fs::remove_file(&f);
        assert!(urls.contains(&"file:///s/a.png".to_string()), "{urls:?}");
        assert!(urls.contains(&"file:///w/b.html".to_string()), "{urls:?}");
    }

    /// Images `Read` in the last run before the answer are artifacts; an earlier run is not.
    #[test]
    fn images_read_before_the_answer_are_artifacts() {
        let f = std::env::temp_dir().join(format!("pa-shown-{}.jsonl", std::process::id()));
        let call = |name: &str, input: &str| {
            format!(
                r#"{{"type":"assistant","cwd":"/w","timestamp":"t","message":{{"content":[{{"type":"tool_use","id":"x","name":"{name}","input":{input}}}]}}}}"#
            )
        };
        let read = |p: &str| call("Read", &format!(r#"{{"file_path":"{p}"}}"#));
        let lines = [
            r#"{"type":"user","timestamp":"t","message":{"content":"show it"}}"#.to_string(),
            read("/s/old.png"),
            call("Bash", r#"{"command":"true"}"#),
            read("/s/a.png"),
            read("/s/b.jpg"),
            read("/s/notes.md"),
            read("/s/c.png"),
            call("Bash", r#"{"command":"xdg-open /s/c.png"}"#),
            r#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"text","text":"done"}]}}"#.to_string(),
        ];
        std::fs::write(&f, lines.join("\n") + "\n").unwrap();
        let urls: Vec<_> = transcript_artifacts(&f)
            .into_iter()
            .map(|a| a.url)
            .collect();
        let _ = std::fs::remove_file(&f);
        assert_eq!(
            urls,
            ["file:///s/c.png"],
            "only the last run before the answer"
        );
    }

    #[test]
    fn agy_transcript_extracts_edited_files_and_links() {
        let f = std::env::temp_dir().join(format!("pa-agy-tr-{}.jsonl", std::process::id()));
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"write_file","args":{"Path":"\"/w/new.rs\"","Content":"\"fn main() {}\""}},{"name":"edit_file","args":{"Path":"\"/w/lib.rs\"","Target":"\"a\"","Replacement":"\"b\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Command exited with code 0.\nhttps://github.com/acme/app/pull/42\n"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:03Z","content":"See https://docs.rs/tokio"}"#,
        ]
        .join("\n");
        std::fs::write(&f, format!("{data}\n")).unwrap();
        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let arts = tr.update(&f);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert!(
            pairs.contains(&("file", "file:///w/new.rs", true)),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("file", "file:///w/lib.rs", false)),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("link", "https://docs.rs/tokio", false)),
            "{pairs:?}"
        );
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn agy_transcript_extracts_run_command_prs_and_brain_md_artifacts() {
        let root = std::env::temp_dir().join(format!("pa-agy-brain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let plan_md = root.join("plan.md");
        std::fs::write(&plan_md, "# Plan\n").unwrap();
        let transcript = logs.join("transcript.jsonl");
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nship it\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr create --title test\""}},{"name":"run_command","args":{"CommandLine":"\"gh issue view 9 --repo acme/app\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Command exited with code 0.\n\nCommand output:\nhttps://github.com/acme/app/pull/42\n"}"#,
            r#"{"step_index":3,"type":"GENERIC","created_at":"2026-11-29T05:00:03Z","content":"Command exited with code 0.\n\nCommand output:\n#9 title\n"}"#,
        ]
        .join("\n");
        std::fs::write(&transcript, format!("{data}\n")).unwrap();
        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let arts = tr.update(&transcript);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert!(
            pairs.contains(&("pr", "https://github.com/acme/app/pull/42", true)),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("issue", "https://github.com/acme/app/issues/9", false)),
            "{pairs:?}"
        );
        let plan_url = format!("file://{}", plan_md.display());
        assert!(
            pairs.contains(&("file", plan_url.as_str(), true)),
            "{pairs:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `file://` markdown links (with optional `#L...` fragments or percent-encoding) in an
    /// answer resolve to existing file artifacts.
    #[test]
    fn answer_extracts_file_url_markdown_links() {
        let dir = std::env::temp_dir().join(format!("pa-file-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("sheet feed.png");
        let md = dir.join("notes.md");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&md, b"hi").unwrap();
        let png_enc = png.to_str().unwrap().replace(' ', "%20");
        let md_str = md.to_str().unwrap();

        let mut t = Transcript::default();
        t.sink.answer(
            &format!(
                "Compare [sheet](file://{png_enc}) and [notes](file://{md_str}#L10-L20) and [missing](file:///no/such/file.png)."
            ),
            "t",
        );
        let urls: Vec<_> = t.sink.out.iter().map(|a| a.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                format!("file://{}", png.display()),
                format!("file://{md_str}"),
            ]
        );
        assert_eq!(
            file_url_path("file://localhost/tmp/a%20b.png#L1"),
            Some("/tmp/a b.png".into())
        );
        assert_eq!(file_url_path("file://other-host/tmp/a.png"), None);
        assert_eq!(file_url_path("https://example.com/a.png"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `agy` transcripts capture both images read right before an answer and `file://` links
    /// handed over in the answer text.
    #[test]
    fn agy_transcript_extracts_shown_images_and_file_links() {
        let dir = std::env::temp_dir().join(format!("pa-agy-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let linked = dir.join("sheet-composer.png");
        std::fs::write(&linked, b"png").unwrap();
        let linked_str = linked.to_str().unwrap();
        let transcript = dir.join("transcript.jsonl");
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nrender sheets\n</USER_REQUEST>"}"#.to_string(),
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"read_file","args":{"Path":"\"/s/old.png\""}},{"name":"run_command","args":{"CommandLine":"\"true\""}}]}"#.to_string(),
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:02Z","tool_calls":[{"name":"read_file","args":{"Path":"\"/s/a.png\""}},{"name":"read_file","args":{"Path":"\"/s/sheet-feed.png\""}}]}"#.to_string(),
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:03Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"xdg-open /s/sheet-feed.png\""}}]}"#.to_string(),
            format!(
                r#"{{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:04Z","content":"Compare [sheet](file://{linked_str})."}}"#
            ),
            r#"{"step_index":5,"type":"USER_INPUT","created_at":"2026-11-29T05:01:00Z","content":"<USER_REQUEST>\nnext\n</USER_REQUEST>"}"#.to_string(),
            r#"{"step_index":6,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:01:01Z","content":"done"}"#.to_string(),
        ]
        .join("\n");
        std::fs::write(&transcript, format!("{data}\n")).unwrap();
        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let urls: Vec<_> = tr.update(&transcript).into_iter().map(|a| a.url).collect();
        assert!(
            urls.contains(&format!("file://{linked_str}")),
            "file:// link in answer: {urls:?}"
        );
        assert!(
            urls.contains(&"file:///s/a.png".to_string()),
            "image read before answer: {urls:?}"
        );
        assert!(
            urls.contains(&"file:///s/sheet-feed.png".to_string()),
            "second image in same run: {urls:?}"
        );
        assert!(
            !urls.contains(&"file:///s/old.png".to_string()),
            "earlier run replaced: {urls:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_transcript_extracts_patches_shell_prs_and_links() {
        let dir = std::env::temp_dir().join(format!("pa-codex-tr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("rollout-test.jsonl");
        let lines = [
            serde_json::json!({"timestamp": "2026-12-18T10:00:00Z", "type": "session_meta", "payload": {"id": "c1", "cwd": "/repo"}}),
            serde_json::json!({"timestamp": "2026-12-18T10:00:01Z", "type": "response_item", "payload": {
                "type": "custom_tool_call",
                "name": "apply_patch",
                "call_id": "call-1",
                "input": "*** Begin Patch\n*** Update File: src/lib.rs\n*** Add File: src/new.rs\n*** End Patch"
            }}),
            serde_json::json!({"timestamp": "2026-12-18T10:00:02Z", "type": "response_item", "payload": {
                "type": "function_call",
                "name": "shell",
                "call_id": "call-2",
                "arguments": r#"{"command":["gh","pr","create"]}"#
            }}),
            serde_json::json!({"timestamp": "2026-12-18T10:00:03Z", "type": "response_item", "payload": {
                "type": "function_call_output",
                "call_id": "call-2",
                "output": "https://github.com/org/repo/pull/42\n"
            }}),
            serde_json::json!({"timestamp": "2026-12-18T10:00:04Z", "type": "response_item", "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Opened https://github.com/org/repo/pull/42 and see [docs](https://docs.rs/serde)"}]
            }}),
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&transcript, data).unwrap();
        let mut tr = Transcript::for_format(TranscriptFormat::Codex);
        let arts = tr.update(&transcript);
        let urls: Vec<_> = arts.iter().map(|a| a.url.as_str()).collect();
        assert!(urls.contains(&"file:///repo/src/lib.rs"), "{urls:?}");
        assert!(urls.contains(&"file:///repo/src/new.rs"), "{urls:?}");
        assert!(
            urls.contains(&"https://github.com/org/repo/pull/42"),
            "{urls:?}"
        );
        assert!(urls.contains(&"https://docs.rs/serde"), "{urls:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_transcript_extracts_background_run_command_pr() {
        let f = std::env::temp_dir().join(format!("pa-agy-bg-pr-{}.jsonl", std::process::id()));
        let chunk1 = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"git push -u origin feat && gh pr create --title test\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Tool is running as a background task with task id: conv/task-358"}"#,
        ]
        .join("\n")
            + "\n";
        std::fs::write(&f, &chunk1).unwrap();

        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let before = tr.update(&f);
        assert!(before.is_empty(), "no PR before completion: {before:?}");

        let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-11-29T05:00:12Z sender=conv/task-358 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-358\" finished with result:\n",
            "Duration: 10s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "remote: Create a pull request for 'feat' on GitHub by visiting:\n",
            "remote:      https://github.com/acme/app/pull/new/feat\n",
            "To github.com:acme/app.git\n",
            " * [new branch]      feat -> feat\n",
            "\r\u{28fe}\rhttps://github.com/acme/app/pull/731\r\n",
            "\nLog: file:///tmp/task-358.log\n",
            "</SYSTEM_MESSAGE>",
        );
        let sys_line = serde_json::json!({
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-11-29T05:00:12Z",
            "content": sys_content,
        })
        .to_string();
        std::fs::write(&f, format!("{chunk1}{sys_line}\n")).unwrap();

        let arts = tr.update(&f);
        let _ = std::fs::remove_file(&f);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert_eq!(
            pairs,
            vec![("pr", "https://github.com/acme/app/pull/731", true)]
        );
    }

    #[test]
    fn agy_transcript_extracts_pr_from_truncated_multiline_run_command() {
        let f = std::env::temp_dir().join(format!("pa-agy-trunc-pr-{}.jsonl", std::process::id()));
        let cmd = concat!(
            "\"cd /home/mike/projects/protoagent-design-rail-active\\n",
            "set -e\\n",
            "git -c user.name=\\\"Mike\\\" -c user.email=\\\"m@example.com\\\" commit -m \\\"feat(ui): highlight rail\\\"\\n",
            "git push -u origin design/rail-active\\n",
            "gh pr create \\\\\\n",
            "  --title \\\"feat(ui): highlight focused and shown panes\\\" \\\\\\n",
            "  --body \\\"$(cat <<'EOF'\\n",
            "## Why\\n",
            "- Re-recorded the 23 affected snapshot baselines and visually inspected every change\n",
            "<truncated 1261 bytes>"
        );
        let call_line = serde_json::json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-20T16:29:19Z",
            "tool_calls": [{
                "name": "run_command",
                "args": { "CommandLine": cmd }
            }]
        })
        .to_string();
        let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-20T16:29:32Z sender=conv/task-175 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-175\" finished with result:\n",
            "Duration: 13s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "remote: Create a pull request for 'design/rail-active' on GitHub by visiting:\n",
            "remote:      https://github.com/acme/app/pull/new/design/rail-active\n",
            "To github.com:acme/app.git\n",
            " * [new branch]      design/rail-active -> design/rail-active\n",
            "\r\u{28fe}\rhttps://github.com/acme/app/pull/826\r\n",
            "\nLog: file:///tmp/task-175.log\n",
            "</SYSTEM_MESSAGE>",
        );
        let sys_line = serde_json::json!({
            "step_index": 3,
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-20T16:29:32Z",
            "content": sys_content,
        })
        .to_string();
        let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-20T16:29:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            &call_line,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-12-20T16:29:20Z","content":"Tool is running as a background task with task id: conv/task-175"}"#,
            &sys_line,
        ]
        .join("\n")
            + "\n";
        std::fs::write(&f, data).unwrap();

        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let arts = tr.update(&f);
        let _ = std::fs::remove_file(&f);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert_eq!(
            pairs,
            vec![("pr", "https://github.com/acme/app/pull/826", true)]
        );
    }

    #[test]
    fn gh_act_accepts_repo_flags_before_subcommand_and_verb() {
        assert_eq!(
            gh_act(&["gh", "-R", "acme/app", "pr", "view", "826"]),
            Some(GhAct {
                create: false,
                merge: false,
                kind: "pr",
                repo: Some("acme/app".into()),
                number: Some(826),
                url: None,
            })
        );
        assert_eq!(
            gh_act(&["gh", "--repo=acme/app", "pr", "view", "826"]),
            Some(GhAct {
                create: false,
                merge: false,
                kind: "pr",
                repo: Some("acme/app".into()),
                number: Some(826),
                url: None,
            })
        );
        assert_eq!(
            gh_act(&["gh", "-Racme/app", "issue", "view", "9"]),
            Some(GhAct {
                create: false,
                merge: false,
                kind: "issue",
                repo: Some("acme/app".into()),
                number: Some(9),
                url: None,
            })
        );
        assert_eq!(
            gh_act(&["gh", "pr", "-R", "acme/app", "view", "826"]),
            Some(GhAct {
                create: false,
                merge: false,
                kind: "pr",
                repo: Some("acme/app".into()),
                number: Some(826),
                url: None,
            })
        );
        assert_eq!(
            gh_act(&["gh", "-R", "acme/app", "pr", "create", "--title", "x"]),
            Some(GhAct {
                create: true,
                merge: false,
                kind: "pr",
                repo: Some("acme/app".into()),
                number: None,
                url: None,
            })
        );

        let mut sink = ArtifactSink::default();
        sink.record_shell_result(
            "gh -R acme/app pr create --title x",
            "",
            "\x1b[32mhttps://github.com/acme/app/pull/826\x1b[0m\n",
            false,
            "t",
        );
        assert_eq!(
            sink.out
                .iter()
                .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
                .collect::<Vec<_>>(),
            vec![("pr", "https://github.com/acme/app/pull/826", true)]
        );
    }

    #[test]
    fn claude_transcript_extracts_background_bash_pr_via_task_notification() {
        let dir = std::env::temp_dir().join(format!("pa-claude-bg-pr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let out_file = dir.join("bg1.output");
        std::fs::write(&out_file, "https://github.com/acme/app/pull/101\n").unwrap();
        let transcript = dir.join("session.jsonl");

        let lines = [
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-12-18T10:00:01Z",
                "cwd": "/repo",
                "message": {"content": [{
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "Bash",
                    "input": {"command": "gh pr create --title x", "run_in_background": true}
                }]}
            }),
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-12-18T10:00:02Z",
                "message": {"content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": "Command running in background with ID: bg1. Output is being written to: /tmp/bg1.output",
                    "is_error": false
                }]}
            }),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-12-18T10:00:03Z",
                "cwd": "/repo",
                "message": {"content": [{
                    "type": "tool_use",
                    "id": "toolu_2",
                    "name": "TaskOutput",
                    "input": {"task_id": "bg1"}
                }]}
            }),
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-12-18T10:00:04Z",
                "message": {"content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_2",
                    "content": "https://github.com/acme/app/pull/100\n",
                    "is_error": false
                }]}
            }),
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-12-18T10:00:05Z",
                "message": {"content": format!(
                    "<task-notification>\n<task-id>bg1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<output-file>{}</output-file>\n<status>completed</status>\n</task-notification>",
                    out_file.display()
                )}
            }),
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&transcript, data).unwrap();

        let mut tr = Transcript::for_format(TranscriptFormat::Claude);
        let arts = tr.update(&transcript);
        let _ = std::fs::remove_dir_all(&dir);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert!(
            pairs.contains(&("pr", "https://github.com/acme/app/pull/100", true)),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&("pr", "https://github.com/acme/app/pull/101", true)),
            "{pairs:?}"
        );
    }

    #[test]
    fn codex_transcript_extracts_background_exec_command_pr_via_write_stdin() {
        let dir = std::env::temp_dir().join(format!("pa-codex-bg-pr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("rollout-bg.jsonl");
        let lines = [
            serde_json::json!({
                "timestamp": "2026-12-18T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": "c1", "cwd": "/repo"}
            }),
            serde_json::json!({
                "timestamp": "2026-12-18T10:00:01Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "exec_command",
                    "call_id": "call-1",
                    "arguments": r#"{"command":"gh pr create --title x"}"#
                }
            }),
            serde_json::json!({
                "timestamp": "2026-12-18T10:00:02Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call-1",
                    "output": "Process running with session ID 42\n"
                }
            }),
            serde_json::json!({
                "timestamp": "2026-12-18T10:00:03Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "write_stdin",
                    "call_id": "call-2",
                    "arguments": r#"{"session_id":42,"chars":""}"#
                }
            }),
            serde_json::json!({
                "timestamp": "2026-12-18T10:00:04Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call-2",
                    "output": "Process exited with code 0\nOutput:\nhttps://github.com/org/repo/pull/88\n"
                }
            }),
        ];
        let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(&transcript, data).unwrap();

        let mut tr = Transcript::for_format(TranscriptFormat::Codex);
        let arts = tr.update(&transcript);
        let _ = std::fs::remove_dir_all(&dir);
        let pairs: Vec<_> = arts
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert_eq!(
            pairs,
            vec![("pr", "https://github.com/org/repo/pull/88", true)]
        );
    }

    #[test]
    fn transcript_for_adapter_supports_custom_client_without_core_changes() {
        #[derive(Clone, Default)]
        struct CustomParser;
        impl TranscriptParser for CustomParser {
            fn feed(&mut self, data: &str, sink: &mut ArtifactSink) {
                for line in data.lines() {
                    if let Some(file) = line.strip_prefix("FILE ") {
                        sink.record_file(file, "t", true);
                    } else if let Some(out) = line.strip_prefix("OUT ") {
                        sink.record_command_output(&out.replace("\\n", "\n"), "t");
                    } else if let Some(ans) = line.strip_prefix("ANS ") {
                        sink.record_assistant_text(ans, "t");
                        sink.end_turn();
                    }
                }
            }
            fn box_clone(&self) -> Box<dyn TranscriptParser> {
                Box::new(self.clone())
            }
        }
        struct CustomAdapter;
        impl crate::backend::TranscriptAdapter for CustomAdapter {
            fn read_activity(&self, _data: &str) -> crate::activity::Activity {
                crate::activity::Activity::default()
            }
            fn subagents(&self, _path: &std::path::Path) -> Vec<crate::activity::Subagent> {
                Vec::new()
            }
            fn new_artifact_parser(&self) -> Box<dyn TranscriptParser> {
                Box::new(CustomParser)
            }
            fn storage(&self) -> &'static dyn crate::storage::ClientStorage {
                crate::backend::backend(crate::agent::AgentKind::Claude)
                    .transcript()
                    .unwrap()
                    .storage()
            }
        }
        static ADAPTER: CustomAdapter = CustomAdapter;

        let path = std::env::temp_dir().join(format!("pa-custom-adp-{}.log", std::process::id()));
        let chunk1 = "FILE /w/a.rs\nOUT Creating pull request for feat into main in acme/app\\n\r\u{28fe}\rhttps://github.com/acme/app/pull/42\n";
        std::fs::write(&path, chunk1).unwrap();
        let mut tr = Transcript::for_adapter(&ADAPTER);
        let arts1 = tr.update(&path);
        assert!(arts1
            .iter()
            .any(|a| a.kind == "file" && a.url == "file:///w/a.rs" && a.created));
        assert!(arts1.iter().any(|a| a.kind == "pr"
            && a.url == "https://github.com/acme/app/pull/42"
            && a.created));

        let chunk2 = format!("{chunk1}ANS See https://docs.rs/serde\n");
        std::fs::write(&path, chunk2).unwrap();
        let arts2 = tr.update(&path);
        let _ = std::fs::remove_file(&path);
        assert!(arts2
            .iter()
            .any(|a| a.kind == "link" && a.url == "https://docs.rs/serde"));
    }

    #[test]
    fn output_pr_proofs_handle_banners_spinners_ansi_and_reject_mismatches_or_diffs() {
        let out = concat!(
            "\x1b[2mCreating pull request for feat into main in acme/app\x1b[0m\n",
            "\r\u{28fe}\r\x1b[32mhttps://github.com/acme/app/pull/826\x1b[0m\r\n",
            "Creating pull request for x into main in acme/app\n",
            "https://github.com/other/repo/pull/999\n",
            "+Creating pull request for y into main in acme/app\n",
            "https://github.com/acme/app/pull/111\n",
            "> Creating pull request for z into main in acme/app\n",
            "https://github.com/acme/app/pull/222\n",
            "a pull request for branch \"fix\" into branch \"main\" already exists:\n",
            "https://github.com/acme/app/pull/333\n",
            "remote: https://github.com/acme/app/pull/444\n",
        );
        let proofs = extract_output_pr_proofs(out);
        assert_eq!(
            proofs,
            vec![
                OutputPrProof {
                    kind: "pr",
                    url: "https://github.com/acme/app/pull/826".into(),
                    created_by_gh: true,
                },
                OutputPrProof {
                    kind: "pr",
                    url: "https://github.com/acme/app/pull/333".into(),
                    created_by_gh: true,
                },
                OutputPrProof {
                    kind: "pr",
                    url: "https://github.com/acme/app/pull/444".into(),
                    created_by_gh: false,
                },
            ]
        );

        let mut sink = ArtifactSink::default();
        sink.record_command_output(out, "t");
        let urls: Vec<_> = sink
            .out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect();
        assert_eq!(
            urls,
            vec![
                ("pr", "https://github.com/acme/app/pull/826", true),
                ("pr", "https://github.com/acme/app/pull/333", true),
                ("pr", "https://github.com/acme/app/pull/444", true),
            ]
        );
    }

    #[test]
    fn read_only_shell_commands_do_not_trigger_output_pr_proofs() {
        let banner_output = concat!(
            "Creating pull request for x into main in acme/app\n",
            "https://github.com/acme/app/pull/826\n",
            "remote: https://github.com/acme/app/pull/827\n",
        );
        for cmd in [
            "cat /tmp/task.log",
            "git -C /repo show HEAD",
            "grep -n foo a.log | tail -5",
        ] {
            let mut sink = ArtifactSink::default();
            sink.record_shell_result(cmd, "", banner_output, false, "t");
            assert!(
                sink.out.is_empty(),
                "expected no PR artifacts for read-only command `{cmd}`, got {:?}",
                sink.out
            );
        }
        let mut sink = ArtifactSink::default();
        sink.record_shell_result("./ship.sh", "", banner_output, false, "t");
        assert_eq!(
            sink.out
                .iter()
                .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
                .collect::<Vec<_>>(),
            vec![
                ("pr", "https://github.com/acme/app/pull/826", true),
                ("pr", "https://github.com/acme/app/pull/827", true),
            ]
        );
    }

    #[test]
    fn pr_step_from_shell_handles_merge_flags_wrapped_scripts_and_ignores_push_remote() {
        assert_eq!(
            pr_step_from_shell("gh -R acme/app pr merge 826", ""),
            Some((
                826,
                "https://github.com/acme/app/pull/826".into(),
                "merged".into(),
            ))
        );
        assert_eq!(
            pr_step_from_shell(
                "gh pr merge --squash --delete-branch",
                "✓ Merged pull request #42\nhttps://github.com/acme/app/pull/42\n",
            ),
            Some((
                42,
                "https://github.com/acme/app/pull/42".into(),
                "merged".into(),
            ))
        );
        let mut sink = ArtifactSink::default();
        sink.record_shell_result(
            "gh pr merge --squash",
            "",
            "https://github.com/acme/app/pull/42\n",
            false,
            "t",
        );
        assert_eq!(
            sink.out
                .iter()
                .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
                .collect::<Vec<_>>(),
            vec![("pr", "https://github.com/acme/app/pull/42", false)]
        );
        assert_eq!(
            pr_step_from_shell(
                "./ship.sh",
                "Creating pull request for feat into main in acme/app\n\r\u{28fe}\rhttps://github.com/acme/app/pull/826\r\n",
            ),
            Some((
                826,
                "https://github.com/acme/app/pull/826".into(),
                "created".into(),
            ))
        );
        assert_eq!(
            pr_step_from_shell(
                "git push -u origin feat",
                "remote: https://github.com/acme/app/pull/826\n",
            ),
            None
        );
    }

    #[test]
    fn transcript_update_matches_full_with_incremental_subagents_and_cuts() {
        let dir = std::env::temp_dir().join(format!("pa-tr-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub_dir = dir.join("sid/subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let main = dir.join("sid.jsonl");
        let sub = sub_dir.join("agent-1.jsonl");

        let main_data = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"m1","name":"Bash","input":{"command":"gh pr view 10 --repo acme/app"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"m1","content":"ok"}]}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02Z","cwd":"/w","message":{"content":[{"type":"text","text":"See https://example.com/report"}]}}"#,
            "\n",
        );
        let sub_data = concat!(
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:03Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"s1","name":"Bash","input":{"command":"gh pr view 11 --repo acme/app"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:04Z","message":{"content":[{"type":"tool_result","tool_use_id":"s1","content":"ok"}]}}"#,
            "\n",
        );

        let mut tr = Transcript::for_format(TranscriptFormat::Claude);
        let mb = main_data.as_bytes();
        let sb = sub_data.as_bytes();
        for &(mc, sc) in &[
            (40, 0),
            (mb.len() / 2, sb.len() / 2),
            (mb.len(), sb.len() / 2),
            (mb.len(), sb.len()),
        ] {
            std::fs::write(&main, &mb[..mc]).unwrap();
            if sc > 0 {
                std::fs::write(&sub, &sb[..sc]).unwrap();
            }
            let got = tr.update(&main);
            let mut full = Transcript::for_format(TranscriptFormat::Claude);
            let expected = full.update(&main);
            let norm = |v: Vec<Artifact>| {
                let mut pairs: Vec<_> = v
                    .into_iter()
                    .map(|a| (a.kind, a.url, a.count, a.created, a.proven))
                    .collect();
                pairs.sort();
                pairs
            };
            assert_eq!(norm(got), norm(expected), "mismatch at ({mc}, {sc})");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extractor_default_fast_path_and_lazy_cap_prune_match() {
        let dir = std::env::temp_dir().join(format!("pa-ext-fast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("out.json");
        let cfg = ExtractCfg::default();
        let mut ex = Extractor::load(p.clone(), &cfg).unwrap();

        // Clean lines with no TODO/FIXME take the fast path.
        assert!(!ex.feed(b"just normal build output\ncompiling crate\n"));
        assert!(ex.artifacts().is_empty());

        // ANSI-wrapped TODO and chunk-split FIXME are both detected.
        assert!(ex.feed(b"\x1b[33msrc/lib.rs:12: TODO fix race\x1b[0m\n"));
        assert!(!ex.feed(b"src/main.rs:9: FI"));
        assert!(ex.feed(b"XME handle error\n"));
        // OSC 8 hyperlink still captured.
        assert!(ex.feed(b"\x1b]8;;https://github.com/acme/app/pull/7\x07PR\x1b]8;;\x07\n"));
        assert_eq!(ex.artifacts().len(), 3);

        // Push past MAX_ARTIFACTS (500): lazy cap triggers at PRUNE_AT_ARTIFACTS and flush trims to MAX_ARTIFACTS.
        for i in 0..550 {
            let line = format!("src/f{i}.rs:1: TODO item {i}\n");
            let _ = ex.feed(line.as_bytes());
        }
        ex.flush().unwrap();
        assert_eq!(ex.artifacts().len(), MAX_ARTIFACTS);
        assert_eq!(Extractor::load_artifacts(p).len(), MAX_ARTIFACTS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answer_extracts_tilde_home_file_paths() {
        let dir = std::env::temp_dir().join(format!("pa-answer-tilde-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("sheet-1.png");
        std::fs::write(&png, b"png").unwrap();
        let dir_str = dir.to_str().unwrap();

        assert_eq!(
            expand_answer_path("~/sheet-1.png", Some(&format!("{dir_str}/"))),
            Some(format!("{dir_str}/sheet-1.png"))
        );
        assert_eq!(expand_answer_path("~/sheet-1.png", None), None);
        assert_eq!(expand_answer_path("~/sheet-1.png", Some("")), None);
        assert_eq!(expand_answer_path("relative/a.png", Some(dir_str)), None);

        let mut t = Transcript::default();
        t.sink.answer_with_home(
            "Sheets:\n- ~/sheet-1.png\n- ~/missing.png\n",
            "t",
            Some(dir_str),
        );
        let urls: Vec<_> = t.sink.out.iter().map(|a| a.url.as_str()).collect();
        assert_eq!(urls, [format!("file://{}", png.display())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_transcript_extracts_brain_image_artifacts() {
        let root = std::env::temp_dir().join(format!("pa-agy-brain-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = root.join(".system_generated/logs");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let plan_md = root.join("plan.md");
        let sheet_png = root.join("sheet.png");
        let hidden_png = root.join(".hidden.png");
        let scratch_png = scratch.join("tmp.png");
        std::fs::write(&plan_md, "# Plan\n").unwrap();
        std::fs::write(&sheet_png, b"png").unwrap();
        std::fs::write(&hidden_png, b"png").unwrap();
        std::fs::write(&scratch_png, b"png").unwrap();
        let transcript = logs.join("transcript.jsonl");
        std::fs::write(&transcript, "").unwrap();

        let mut tr = Transcript::for_format(TranscriptFormat::Agy);
        let urls: Vec<_> = tr.update(&transcript).into_iter().map(|a| a.url).collect();
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            urls.contains(&format!("file://{}", plan_md.display())),
            "{urls:?}"
        );
        assert!(
            urls.contains(&format!("file://{}", sheet_png.display())),
            "{urls:?}"
        );
        assert!(
            !urls.contains(&format!("file://{}", hidden_png.display())),
            "{urls:?}"
        );
        assert!(
            !urls.contains(&format!("file://{}", scratch_png.display())),
            "{urls:?}"
        );
    }
}
