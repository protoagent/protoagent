//! Live PTY stream artifact extraction, ANSI stripping, and OSC sequence parsing.

use super::{link_kind, tidy, Artifact, MAX_ARTIFACTS, PRUNE_AT_ARTIFACTS};
use crate::profiles::ExtractCfg;
use anyhow::Result;
use regex::RegexSet;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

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

pub(crate) fn strip_ansi_if_present(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\x1b') {
        std::borrow::Cow::Owned(strip_ansi(text.as_bytes()))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}
