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
    kind: &'static str,
    /// `owner/repo` from `--repo` or the argument
    repo: Option<String>,
    number: Option<u64>,
    url: Option<String>,
}

/// Words before the program: `FOO=1`, `then`, `do`, `!`, `time`.
fn is_prefix_word(w: &str) -> bool {
    matches!(w, "then" | "do" | "else" | "!" | "time" | "{" | "if")
        || w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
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
    let rest = words.get(2..)?;
    if words[1] == "api" {
        let c = rest.iter().find_map(|w| api.captures(w))?;
        return Some(GhAct {
            create: false,
            kind: if &c[2] == "pulls" { "pr" } else { "issue" },
            repo: Some(c[1].to_string()),
            number: c[3].parse().ok(),
            url: None,
        });
    }
    let kind = match words[1] {
        "pr" => "pr",
        "issue" => "issue",
        _ => return None,
    };
    let verb = *rest.first()?;
    let create = verb == "create";
    if !create && !VERBS.contains(&verb) {
        return None;
    }
    let mut act = GhAct {
        create,
        kind,
        repo: None,
        number: None,
        url: None,
    };
    let mut flag = "";
    for w in &rest[1..] {
        if w.starts_with('-') {
            flag = w;
            if let Some(r) = w.strip_prefix("--repo=") {
                act.repo = Some(r.to_string());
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
    (create || act.number.is_some() || act.url.is_some()).then_some(act)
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

/// The tool result as plain text.
fn result_text(b: &serde_json::Value) -> String {
    match &b["content"] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a
            .iter()
            .filter_map(|x| x["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// What the transcripts of one session tell.
#[derive(Clone, Default)]
struct Scan {
    out: Vec<Artifact>,
    /// `owner/repo` by directory: `git remote` once per checkout
    repos: std::collections::HashMap<String, Option<String>>,
    /// the repo of the last action, for a `gh pr view 7` in a worktree that is gone
    last_repo: Option<String>,
}

impl Scan {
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

    /// Evidence from one shell call; `dir` = where it started.
    fn shell(&mut self, cmd: &str, dir: &str, res: &str, failed: bool, ts: &str) {
        let mut dir = dir.to_string();
        // a failed `gh pr create` still names the PR it hit: "already exists:\n<url>"
        let printed = res
            .lines()
            .rev()
            .find_map(|l| l.split_whitespace().last().and_then(gh_target));
        for c in shell_commands(cmd) {
            let words: Vec<&str> = c
                .split_whitespace()
                .map(|w| w.trim_matches(['"', '\'']))
                .collect();
            if words.first() == Some(&"cd") && words.get(1).is_some_and(|d| d.starts_with('/')) {
                dir = words[1].to_string();
                continue;
            }
            if words.first() == Some(&"git") && words.contains(&"push") {
                self.pushed(res, ts);
                continue;
            }
            let Some(act) = gh_act(&words) else { continue };
            if act.create {
                if let Some((kind, url)) = printed.clone().filter(|(k, _)| *k == act.kind) {
                    self.proof(kind, url, ts, true);
                }
                continue;
            }
            if failed || gh_failed(res) {
                continue;
            }
            let repo = match act.repo {
                Some(r) => Some(r),
                None if act.url.is_some() => None,
                None => self.repo_at(&dir).or_else(|| self.last_repo.clone()),
            };
            let page = if act.kind == "pr" { "pull" } else { "issues" };
            let url = act.url.or_else(|| {
                let (r, n) = (repo?, act.number?);
                Some(format!("https://github.com/{r}/{page}/{n}"))
            });
            // `{owner}/{repo}` and the like fail the shape
            if let Some((k, u)) = url.as_deref().and_then(gh_target) {
                self.proof(k, u, ts, false);
            }
        }
    }

    /// `remote: https://github.com/o/r/pull/7`: GitHub's answer to a push to a PR's branch.
    fn pushed(&mut self, res: &str, ts: &str) {
        for l in res.lines() {
            let url = l
                .strip_prefix("remote:")
                .and_then(|r| r.split_whitespace().next())
                .and_then(gh_target);
            if let Some((k, u)) = url {
                self.proof(k, u, ts, true);
            }
        }
    }

    fn mcp(
        &mut self,
        name: &str,
        owner: Option<&str>,
        repo: Option<&str>,
        number: Option<u64>,
        res: &str,
        ts: &str,
    ) {
        if name.ends_with("create_pull_request") {
            let url = res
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

    /// The file ended: its last text is the answer of the turn.
    fn end(&mut self, st: FileScan, answers: bool) {
        if let Some((text, at)) = st.last_text.filter(|_| answers) {
            self.answer(&text, &at);
            self.shown(&st.shown, &at);
        }
    }

    /// Images the agent looked at right before its answer: it showed them to the user.
    fn shown(&mut self, files: &[String], ts: &str) {
        for f in files {
            self.add("file", format!("file://{f}"), f, ts, false);
        }
    }

    /// Lines of one file, in order; `st` carries over to the lines appended after them.
    fn lines(&mut self, data: &str, st: &mut FileScan, answers: bool) {
        let FileScan {
            state,
            last_text,
            shown,
            shown_last,
        } = st;
        let FormatScanState::Claude(claude_cmds) = state else {
            return;
        };
        for line in data.lines() {
            if !line.contains("\"user\"") && !line.contains("\"assistant\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let role = v["type"].as_str().unwrap_or_default();
            if !matches!(role, "user" | "assistant") {
                continue;
            }
            let ts = v["timestamp"].as_str().unwrap_or_default();
            let single;
            let blocks = match &v["message"]["content"] {
                serde_json::Value::String(s) => {
                    single = [serde_json::json!({"type": "text", "text": s})];
                    &single[..]
                }
                serde_json::Value::Array(a) => &a[..],
                _ => continue,
            };
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") if role == "assistant" => {
                        let text = b["text"].as_str().unwrap_or_default();
                        *last_text = Some((text.to_string(), ts.to_string()));
                    }
                    // a person spoke (or a background task-notification arrived)
                    Some("text") => {
                        let text = b["text"].as_str().unwrap_or_default();
                        if text.trim_start().starts_with("<task-notification>") {
                            let task_id = xml_tag(text, "task-id");
                            let tool_use_id = xml_tag(text, "tool-use-id");
                            let call = task_id
                                .and_then(|id| claude_cmds.complete_deferred(id))
                                .or_else(|| {
                                    tool_use_id.and_then(|id| claude_cmds.complete_deferred(id))
                                });
                            if let Some(call) = call {
                                if let ClaudeCallKind::Shell { command } = call.kind {
                                    let output = xml_tag(text, "result")
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string)
                                        .or_else(|| {
                                            xml_tag(text, "output-file").and_then(read_tail_256k)
                                        })
                                        .unwrap_or_default();
                                    let failed =
                                        xml_tag(text, "status").is_some_and(|s| s != "completed");
                                    self.shell(&command, &call.cwd, &output, failed, ts);
                                }
                            }
                            continue;
                        }
                        if let Some((text, at)) = last_text.take().filter(|_| answers) {
                            self.answer(&text, &at);
                            self.shown(shown, &at);
                        }
                        shown.clear();
                        *shown_last = false;
                    }
                    Some("tool_use") => {
                        *last_text = None;
                        let name = b["name"].as_str().unwrap_or_default();
                        let input = &b["input"];
                        let image = input["file_path"]
                            .as_str()
                            .filter(|f| name == "Read" && is_image_path(f));
                        if let Some(f) = image {
                            if !*shown_last {
                                shown.clear(); // a new run replaces the earlier one
                            }
                            shown.push(f.to_string());
                        }
                        *shown_last = image.is_some();
                        // a relative path is the session's cwd (`Path::join` keeps an absolute one)
                        let cwd = std::path::Path::new(v["cwd"].as_str().unwrap_or_default());
                        for f in file_args(name, input) {
                            let p = cwd.join(f);
                            let p = p.to_string_lossy();
                            self.add("file", format!("file://{p}"), &p, ts, false);
                        }
                        if let Some(id) = b["id"].as_str() {
                            let cwd = v["cwd"].as_str().unwrap_or_default().to_string();
                            let kind = if let Some(command) = input["command"].as_str() {
                                Some(ClaudeCallKind::Shell {
                                    command: command.to_string(),
                                })
                            } else if name.contains("pull_request") {
                                Some(ClaudeCallKind::McpPr {
                                    name: name.to_string(),
                                    owner: input["owner"].as_str().map(str::to_string),
                                    repo: input["repo"].as_str().map(str::to_string),
                                    number: ["pull_number", "pullNumber", "number"]
                                        .iter()
                                        .find_map(|k| input[*k].as_u64()),
                                })
                            } else if matches!(name, "TaskOutput" | "BashOutput") {
                                input["task_id"]
                                    .as_str()
                                    .or_else(|| input["bash_id"].as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(|tid| ClaudeCallKind::TaskRead {
                                        task_id: tid.to_string(),
                                    })
                            } else {
                                None
                            };
                            if let Some(kind) = kind {
                                claude_cmds.insert(id, ClaudeCall { cwd, kind });
                            }
                        }
                    }
                    Some("tool_result") => {
                        let id = b["tool_use_id"].as_str().unwrap_or_default();
                        let res = result_text(b);
                        let failed = b["is_error"].as_bool().unwrap_or(false);
                        if !failed {
                            if let Some(task_id) = claude_bg_task_id(&res) {
                                if claude_cmds.defer(id, task_id) {
                                    continue;
                                }
                            }
                        }
                        let Some(call) = claude_cmds.complete(id) else {
                            continue;
                        };
                        match call.kind {
                            ClaudeCallKind::Shell { command } => {
                                self.shell(&command, &call.cwd, &res, failed, ts);
                            }
                            ClaudeCallKind::McpPr {
                                name,
                                owner,
                                repo,
                                number,
                            } => {
                                if !failed {
                                    self.mcp(
                                        &name,
                                        owner.as_deref(),
                                        repo.as_deref(),
                                        number,
                                        &res,
                                        ts,
                                    );
                                }
                            }
                            ClaudeCallKind::TaskRead { task_id } => {
                                if let Some(bg) = claude_cmds.peek_deferred(&task_id) {
                                    if let ClaudeCallKind::Shell { command } = &bg.kind {
                                        self.shell(command, &bg.cwd, &res, failed, ts);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// File endings `Read` / `read_file` shows as an image.
const IMAGE_EXT: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

fn is_image_path(path: &str) -> bool {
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

/// Tools whose input names files the agent made or handed to the user, and the keys that
/// hold them: a string path or an array of them. A new tool is one row.
const FILE_ARGS: &[(&str, &str)] = &[
    ("Write", "file_path"),
    ("Edit", "file_path"),
    ("MultiEdit", "file_path"),
    ("NotebookEdit", "notebook_path"),
    ("SendUserFile", "files"),
];

/// The file paths `input` of a call to `tool` names, per [`FILE_ARGS`].
fn file_args<'a>(tool: &'a str, input: &'a serde_json::Value) -> impl Iterator<Item = &'a str> {
    FILE_ARGS
        .iter()
        .filter(move |(t, _)| *t == tool)
        .flat_map(move |(_, k)| match &input[*k] {
            serde_json::Value::Array(a) => a.iter().filter_map(|f| f.as_str()).collect(),
            f => f.as_str().into_iter().collect::<Vec<_>>(),
        })
}

#[derive(Clone)]
enum ClaudeCallKind {
    Shell {
        command: String,
    },
    McpPr {
        name: String,
        owner: Option<String>,
        repo: Option<String>,
        number: Option<u64>,
    },
    TaskRead {
        task_id: String,
    },
}

#[derive(Clone)]
struct ClaudeCall {
    cwd: String,
    kind: ClaudeCallKind,
}

#[derive(Clone)]
enum CodexCall {
    Shell(String),
    SessionStdin(String),
}

/// Format-specific pending command tracker state so each transcript allocates only its own.
#[derive(Clone)]
enum FormatScanState {
    /// `claude` tool calls waiting for `tool_result` or `<task-notification>`
    Claude(crate::command_tracker::CommandTracker<ClaudeCall>),
    /// `agy` `run_command` lines awaiting `GENERIC` exit-code or `SYSTEM_MESSAGE`
    Agy(crate::command_tracker::CommandTracker<String>),
    /// `codex` session working directory and shell tool calls awaiting `*_output` or `write_stdin`
    Codex {
        cwd: String,
        cmds: crate::command_tracker::CommandTracker<CodexCall>,
    },
}

impl FormatScanState {
    fn for_format(format: TranscriptFormat) -> Self {
        match format {
            TranscriptFormat::Claude => Self::Claude(Default::default()),
            TranscriptFormat::Agy => Self::Agy(Default::default()),
            TranscriptFormat::Codex => Self::Codex {
                cwd: String::new(),
                cmds: Default::default(),
            },
        }
    }
}

impl Default for FormatScanState {
    fn default() -> Self {
        Self::for_format(TranscriptFormat::Claude)
    }
}

/// Where a file's scan stopped: what its next lines still need.
#[derive(Clone, Default)]
struct FileScan {
    state: FormatScanState,
    /// the agent's last text so far, ts: the answer if no tool call follows
    last_text: Option<(String, String)>,
    /// images of the turn's last run of image `Read`s: shown to the user with the answer
    shown: Vec<String>,
    /// the last tool call was an image `Read`
    shown_last: bool,
}

impl FileScan {
    fn for_format(format: TranscriptFormat) -> Self {
        Self {
            state: FormatScanState::for_format(format),
            ..Self::default()
        }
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

/// Incremental checkpoint state for one Claude subagent transcript.
#[derive(Clone, Default)]
struct SubagentScanState {
    scan: Scan,
    file: FileScan,
    offset: u64,
    ino: u64,
    head: Vec<u8>,
}

/// A session's transcript scanned up to `offset`: a live one grows by a line per message
/// and tens of MB are not re-read for each.
#[derive(Clone, Default)]
pub struct Transcript {
    format: TranscriptFormat,
    scan: Scan,
    file: FileScan,
    /// bytes of the main file consumed, up to its last complete line
    offset: u64,
    /// inode of the main file: a new one is a rewrite (write + rename), read from the start
    ino: u64,
    /// the first bytes of the main file consumed (up to `HEAD_LEN`): an in-place rewrite that
    /// keeps the inode and does not shrink the file, but changes them, is read from the start
    head: Vec<u8>,
    /// when `scan.repos` (`git remote` per folder) was last emptied: a changed remote shows
    repos_at: Option<std::time::Instant>,
    /// Incremental per-subagent scanners (Claude `<session>/subagents/*.jsonl`).
    subagents: HashMap<PathBuf, SubagentScanState>,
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

impl Scan {
    fn agy_lines(&mut self, data: &str, st: &mut FileScan) {
        use crate::activity::agy::{
            parse_bg_task_id, parse_bg_task_results, parse_exit_code, unquote_arg,
        };
        let FormatScanState::Agy(agy_cmds) = &mut st.state else {
            return;
        };
        for line in data.lines() {
            if !line.contains("PLANNER_RESPONSE")
                && !line.contains("GENERIC")
                && !line.contains("SYSTEM_MESSAGE")
                && !line.contains("USER_INPUT")
            {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let ts = v["created_at"].as_str().unwrap_or_default().to_string();
            match v["type"].as_str() {
                Some("PLANNER_RESPONSE") => {
                    let calls = v["tool_calls"].as_array();
                    if let Some(calls) = calls.filter(|c| !c.is_empty()) {
                        st.last_text = None;
                        for tc in calls {
                            let name = tc["name"].as_str().unwrap_or_default();
                            let args = &tc["args"];
                            let image = if matches!(name, "read_file" | "view_file") {
                                let p = unquote_arg(&args["Path"]);
                                (!p.is_empty() && is_image_path(&p)).then_some(p)
                            } else {
                                None
                            };
                            if let Some(f) = &image {
                                if !st.shown_last {
                                    st.shown.clear(); // a new run replaces the earlier one
                                }
                                st.shown.push(f.clone());
                            }
                            st.shown_last = image.is_some();
                            if matches!(name, "edit_file" | "write_file") {
                                let p = unquote_arg(&args["Path"]);
                                if !p.is_empty() {
                                    self.add(
                                        "file",
                                        format!("file://{p}"),
                                        &p,
                                        &ts,
                                        name == "write_file",
                                    );
                                }
                            } else if name == "run_command" {
                                let cmd = unquote_arg(&args["CommandLine"]);
                                if !cmd.is_empty() {
                                    agy_cmds.push_fifo(cmd);
                                }
                            }
                        }
                    }
                    if let Some(content) = v["content"].as_str() {
                        if !content.trim().is_empty() && calls.is_none_or(Vec::is_empty) {
                            st.last_text = Some((content.to_string(), ts));
                        }
                    }
                }
                Some("GENERIC") => {
                    if let Some(content) = v["content"].as_str() {
                        if let Some(code) = parse_exit_code(content) {
                            if let Some(cmd) = agy_cmds.complete_fifo() {
                                self.shell(&cmd, "", content, code != 0, &ts);
                                continue;
                            }
                        } else if content.contains("Tool is running as a background task") {
                            if let Some(id) = parse_bg_task_id(content) {
                                agy_cmds.defer_fifo(id);
                            } else {
                                agy_cmds.drop_fifo();
                            }
                        } else if content.contains("Encountered error in tool execution") {
                            agy_cmds.drop_fifo();
                        }
                        self.pushed(content, &ts);
                    }
                }
                Some("SYSTEM_MESSAGE") => {
                    if let Some(content) = v["content"].as_str() {
                        for (task_id, body) in parse_bg_task_results(content) {
                            if let (Some(cmd), Some(code)) =
                                (agy_cmds.complete_deferred(task_id), parse_exit_code(body))
                            {
                                self.shell(&cmd, "", body, code != 0, &ts);
                                continue;
                            }
                            self.pushed(body, &ts);
                        }
                    }
                }
                Some("USER_INPUT") => {
                    if let Some((text, t)) = st.last_text.take() {
                        self.answer(&text, &t);
                        self.shown(&st.shown, &t);
                    }
                    st.shown.clear();
                    st.shown_last = false;
                }
                _ => {}
            }
        }
    }

    fn codex_lines(&mut self, data: &str, st: &mut FileScan) {
        let FormatScanState::Codex {
            cwd: codex_cwd,
            cmds: codex_cmds,
        } = &mut st.state
        else {
            return;
        };
        for line in data.lines() {
            // Fast pre-filter: skip lines that cannot carry session_meta, response_item or
            // event_msg, and skip high-volume token_count events without JSON parsing.
            if (!line.contains("\"session_meta\"")
                && !line.contains("\"response_item\"")
                && !line.contains("\"event_msg\""))
                || (line.contains("\"event_msg\"")
                    && (line.contains("\"type\":\"token_count\"")
                        || line.contains("\"type\": \"token_count\"")))
            {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let ts = v["timestamp"].as_str().unwrap_or_default().to_string();
            let p = &v["payload"];
            match v["type"].as_str() {
                Some("session_meta") => {
                    if let Some(cwd) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
                        *codex_cwd = cwd.to_string();
                    }
                }
                Some("response_item") => match p["type"].as_str() {
                    Some("function_call" | "custom_tool_call") => {
                        st.last_text = None;
                        let name = p["name"].as_str().unwrap_or_default();
                        let call_id = p["call_id"].as_str().unwrap_or_default();
                        let raw_args = p["arguments"]
                            .as_str()
                            .or_else(|| p["input"].as_str())
                            .unwrap_or_default();
                        if name == "apply_patch" {
                            let patch = serde_json::from_str::<serde_json::Value>(raw_args)
                                .ok()
                                .and_then(|j| {
                                    j["patch"]
                                        .as_str()
                                        .or_else(|| j["input"].as_str())
                                        .map(String::from)
                                })
                                .unwrap_or_else(|| raw_args.to_string());
                            for pl in patch.lines() {
                                let (is_add, rel) =
                                    if let Some(r) = pl.strip_prefix("*** Add File: ") {
                                        (true, r.trim())
                                    } else if let Some(r) = pl.strip_prefix("*** Update File: ") {
                                        (false, r.trim())
                                    } else {
                                        continue;
                                    };
                                if rel.is_empty() {
                                    continue;
                                }
                                let rel = rel.trim_start_matches("./");
                                let full = if rel.starts_with('/') || codex_cwd.is_empty() {
                                    rel.to_string()
                                } else {
                                    format!("{}/{}", codex_cwd.trim_end_matches('/'), rel)
                                };
                                self.add("file", format!("file://{full}"), &full, &ts, is_add);
                            }
                        } else if matches!(name, "shell" | "exec_command" | "shell_command")
                            && !call_id.is_empty()
                        {
                            if let Some(cmd) = codex_shell_cmd(raw_args, &p["arguments"]) {
                                codex_cmds.insert(call_id, CodexCall::Shell(cmd));
                            }
                        } else if name == "write_stdin" && !call_id.is_empty() {
                            if let Some(sid) = codex_session_id(raw_args, &p["arguments"]) {
                                codex_cmds.insert(call_id, CodexCall::SessionStdin(sid));
                            }
                        }
                    }
                    Some("function_call_output" | "custom_tool_call_output") => {
                        let call_id = p["call_id"].as_str().unwrap_or_default();
                        let output = p["output"].as_str().unwrap_or_default();
                        if let Some(sid) = codex_running_session_id(output) {
                            codex_cmds.defer(call_id, sid);
                            self.pushed(output, &ts);
                        } else if let Some(call) = codex_cmds.complete(call_id) {
                            match call {
                                CodexCall::Shell(cmd) => {
                                    let is_err = codex_output_failed(output);
                                    self.shell(&cmd, codex_cwd, output, is_err, &ts);
                                }
                                CodexCall::SessionStdin(sid) => {
                                    let finished = output.contains("Process exited with code ");
                                    let bg = if finished {
                                        codex_cmds.complete_deferred(&sid)
                                    } else {
                                        codex_cmds.peek_deferred(&sid).cloned()
                                    };
                                    if let Some(CodexCall::Shell(cmd)) = bg {
                                        let is_err = codex_output_failed(output);
                                        self.shell(&cmd, codex_cwd, output, is_err, &ts);
                                    } else {
                                        self.pushed(output, &ts);
                                    }
                                }
                            }
                        } else {
                            self.pushed(output, &ts);
                        }
                    }
                    Some("message") => match p["role"].as_str() {
                        Some("assistant") => {
                            if let Some(text) = codex_message_text(&p["content"]) {
                                st.last_text = Some((text, ts));
                            }
                        }
                        Some("user") => {
                            if let Some((text, t)) = st.last_text.take() {
                                self.answer(&text, &t);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                },
                Some("event_msg") => match p["type"].as_str() {
                    Some("user_message") => {
                        if let Some((text, t)) = st.last_text.take() {
                            self.answer(&text, &t);
                        }
                    }
                    Some("agent_message") => {
                        if let Some(msg) = p["message"].as_str().filter(|s| !s.trim().is_empty()) {
                            st.last_text = Some((msg.to_string(), ts));
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

pub(crate) fn codex_shell_cmd(raw_args: &str, args_val: &serde_json::Value) -> Option<String> {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else {
        parsed = serde_json::from_str::<serde_json::Value>(raw_args).ok()?;
        &parsed
    };
    if let Some(s) = obj["command"].as_str().or_else(|| obj["cmd"].as_str()) {
        return (!s.is_empty()).then(|| s.to_string());
    }
    if let Some(arr) = obj["command"].as_array() {
        let parts: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
        if !parts.is_empty() {
            return Some(parts.join(" "));
        }
    }
    None
}

pub(crate) fn codex_session_id(raw_args: &str, args_val: &serde_json::Value) -> Option<String> {
    let parsed;
    let obj = if args_val.is_object() {
        args_val
    } else {
        parsed = serde_json::from_str::<serde_json::Value>(raw_args).ok()?;
        &parsed
    };
    let val = &obj["session_id"];
    if let Some(n) = val.as_u64() {
        return Some(n.to_string());
    }
    val.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

pub(crate) fn codex_running_session_id(output: &str) -> Option<&str> {
    const MARKER: &str = "running with session ID ";
    output.lines().find_map(|line| {
        let (_, rest) = line.split_once(MARKER)?;
        rest.split_whitespace()
            .next()
            .map(|s| s.trim_end_matches(['.', ',', ')']))
            .filter(|s| !s.is_empty())
    })
}

fn claude_bg_task_id(res: &str) -> Option<&str> {
    for marker in [
        "Command was moved to the background (ID: ",
        "Command running in background with ID: ",
    ] {
        if let Some((_, rest)) = res.split_once(marker) {
            if let Some(id) = rest
                .split([' ', ')', '\n', '\r', '.', ','])
                .next()
                .filter(|s| !s.is_empty())
            {
                return Some(id);
            }
        }
    }
    None
}

fn xml_tag<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (_, after) = s.split_once(&open)?;
    let (inner, _) = after.split_once(&close)?;
    Some(inner.trim())
}

fn read_tail_256k(path: &str) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_READ: u64 = 256 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX_READ {
        file.seek(SeekFrom::Start(len - MAX_READ)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn codex_output_failed(output: &str) -> bool {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(output) {
        if let Some(code) = v["metadata"]["exit_code"]
            .as_i64()
            .or_else(|| v["exit_code"].as_i64())
        {
            return code != 0;
        }
    }
    output
        .lines()
        .find_map(|l| l.strip_prefix("Process exited with code "))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .is_some_and(|code| code != 0)
}

pub(crate) fn codex_message_text(content: &serde_json::Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_string());
    }
    let arr = content.as_array()?;
    let joined: String = arr
        .iter()
        .filter(|item| matches!(item["type"].as_str(), Some("output_text" | "text")))
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.trim().is_empty()).then_some(joined)
}

impl Transcript {
    /// Creates an incremental scanner for the given [`TranscriptFormat`].
    pub fn for_format(format: TranscriptFormat) -> Self {
        Self {
            format,
            file: FileScan::for_format(format),
            ..Self::default()
        }
    }

    /// `transcript_artifacts`, reading only what was appended to `path` and each subagent
    /// transcript since the last call.
    pub fn update(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::MetadataExt;
        if self.repos_at.is_none_or(|t| t.elapsed() > REPOS_TTL) {
            self.scan.repos.clear();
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
                let format = self.format;
                *self = Self::for_format(format); // rewritten, not appended to
                self.repos_at = repos_at;
                self.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(self.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            let format = self.format;
            *self = Self::for_format(format);
            tail.clear();
        }
        // a line still being written waits for its newline before it joins the checkpoint
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // below `HEAD_LEN` the head is the whole consumed part, so `tail` continues it
        let more = HEAD_LEN.saturating_sub(self.head.len()).min(done);
        self.head.extend_from_slice(&tail[..more]);
        let format = self.format;
        let feed_chunk = |scan: &mut Scan, st: &mut FileScan, chunk: &str| match format {
            TranscriptFormat::Claude => scan.lines(chunk, st, true),
            TranscriptFormat::Agy => scan.agy_lines(chunk, st),
            TranscriptFormat::Codex => scan.codex_lines(chunk, st),
        };
        if done > 0 {
            feed_chunk(
                &mut self.scan,
                &mut self.file,
                &String::from_utf8_lossy(&tail[..done]),
            );
            self.offset += done as u64;
        }
        let mut out = if done < tail.len() || self.file.last_text.is_some() {
            let mut view = self.scan.clone();
            let mut st = self.file.clone();
            if done < tail.len() {
                feed_chunk(&mut view, &mut st, &String::from_utf8_lossy(&tail[done..]));
            }
            view.end(st, true);
            // `git remote` answers found while finalizing the view outlive it (`REPOS_TTL`)
            self.scan.repos.extend(std::mem::take(&mut view.repos));
            view.out
        } else {
            self.scan.out.clone()
        };
        match self.format {
            TranscriptFormat::Claude => {
                let files = transcript_files(path);
                let sub_paths = &files[1..];
                self.subagents
                    .retain(|p, _| sub_paths.iter().any(|sp| sp == p));
                for p in sub_paths {
                    let sub_out = self.update_claude_subagent(p);
                    merge_artifacts(&mut out, &sub_out);
                }
            }
            TranscriptFormat::Agy => {
                for md in agy_artifact_files(path) {
                    let p = md.to_string_lossy();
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
            }
            TranscriptFormat::Codex => {}
        }
        out
    }

    fn update_claude_subagent(&mut self, path: &std::path::Path) -> Vec<Artifact> {
        use std::io::{Read, Seek};
        use std::os::unix::fs::{FileExt, MetadataExt};

        let st = self.subagents.entry(path.to_path_buf()).or_default();
        let mut tail = Vec::new();
        let read = std::fs::File::open(path).and_then(|mut f| {
            let md = f.metadata()?;
            let head_changed = !st.head.is_empty() && {
                let mut h = vec![0u8; st.head.len()];
                f.read_exact_at(&mut h, 0).is_err() || h != st.head
            };
            if md.len() < st.offset || md.ino() != st.ino || head_changed {
                *st = SubagentScanState::default();
                st.ino = md.ino();
            }
            f.seek(std::io::SeekFrom::Start(st.offset))?;
            f.read_to_end(&mut tail)
        });
        if read.is_err() {
            *st = SubagentScanState::default();
            return Vec::new();
        }
        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let more = HEAD_LEN.saturating_sub(st.head.len()).min(done);
        st.head.extend_from_slice(&tail[..more]);

        // Share the main transcript's `git remote` cache with zero cloning.
        std::mem::swap(&mut self.scan.repos, &mut st.scan.repos);
        if st.scan.last_repo.is_none() {
            st.scan.last_repo = self.scan.last_repo.clone();
        }
        if done > 0 {
            st.scan
                .lines(&String::from_utf8_lossy(&tail[..done]), &mut st.file, false);
            st.offset += done as u64;
        }
        let out = if done < tail.len() {
            let mut view = st.scan.clone();
            let mut fview = st.file.clone();
            view.lines(&String::from_utf8_lossy(&tail[done..]), &mut fview, false);
            view.end(fview, false);
            st.scan.repos.extend(std::mem::take(&mut view.repos));
            view.out
        } else {
            st.scan.out.clone()
        };
        std::mem::swap(&mut self.scan.repos, &mut st.scan.repos);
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
        t.scan.repos.insert("/w".into(), Some("acme/app".into()));
        t.update(file);
        assert!(t.scan.repos.contains_key("/w"), "fresh entry kept");
        t.repos_at = std::time::Instant::now().checked_sub(REPOS_TTL * 2);
        t.update(file);
        assert!(t.scan.repos.is_empty(), "expired entry dropped");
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
        t.scan
            .answer(&format!("CSV: {f}. Also `/no/such/file.csv`."), "t");
        let got: Vec<_> = t
            .scan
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
        t.scan.answer(
            &format!(
                "Compare [sheet](file://{png_enc}) and [notes](file://{md_str}#L10-L20) and [missing](file:///no/such/file.png)."
            ),
            "t",
        );
        let urls: Vec<_> = t.scan.out.iter().map(|a| a.url.as_str()).collect();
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
    fn file_scan_allocates_only_matching_format_state() {
        assert!(matches!(
            FileScan::for_format(TranscriptFormat::Claude).state,
            FormatScanState::Claude(_)
        ));
        assert!(matches!(
            FileScan::for_format(TranscriptFormat::Agy).state,
            FormatScanState::Agy(_)
        ));
        assert!(matches!(
            FileScan::for_format(TranscriptFormat::Codex).state,
            FormatScanState::Codex { .. }
        ));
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
        t.scan.answer_with_home(
            "Sheets:\n- ~/sheet-1.png\n- ~/missing.png\n",
            "t",
            Some(dir_str),
        );
        let urls: Vec<_> = t.scan.out.iter().map(|a| a.url.as_str()).collect();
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
