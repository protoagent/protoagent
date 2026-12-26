//! Activity: a Claude Code transcript as turns of notable steps, for the inspector's feed.
//!
//! Reads the same `user` / `assistant` lines as `extract` (`message.content` blocks) plus the
//! `toolUseResult` Claude stores next to a tool result (`structuredPatch`, `gitOperation`,
//! `bashEditDiff`), and Claude's own session lines: `cost-state`, `system/turn_duration`,
//! `system/away_summary`, `pr-link`, `permission-mode`, `queue-operation`.
//! Reading is folded into one step per run of reads: in real sessions most calls are `sed`,
//! `grep` and `cat`, and the feed is about what changed, failed, waited or shipped.

pub(crate) mod agy;
pub(crate) mod codex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One prompt and what the agent did about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub from: Origin,
    /// the prompt's first line (`clip`); a notification's summary
    pub text: String,
    /// RFC 3339 of the prompt
    pub at: String,
    pub steps: Vec<Step>,
    /// the first line of the agent's last text with no tool call after it
    pub answer: Option<String>,
    /// Claude's own `system/turn_duration` of the turn; else prompt to the turn's last line
    pub secs: u64,
    /// tokens of the turn's model calls: every input token read, and output
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
}

/// Who started a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Person,
    /// a slash command: `text` is `/name args`
    Command,
    /// a background task (subagent, workflow) finished and woke the agent
    Task,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    /// a run of read-only calls: Read, Grep, Glob and shell reads (`sed -n`, `grep`, `git log`)
    Explore {
        calls: usize,
        files: Vec<String>,
    },
    /// one file, consecutive edits summed
    Edit {
        file: String,
        added: usize,
        removed: usize,
        created: bool,
    },
    /// `secs` None: no result yet, still running
    Command {
        text: String,
        secs: Option<u64>,
        failed: bool,
    },
    /// a question to the person (AskUserQuestion); `answer` None while it waits
    Ask {
        question: String,
        answer: Option<String>,
        secs: Option<u64>,
    },
    Agent {
        text: String,
    },
    Pr {
        number: u64,
        url: String,
        action: String,
    },
    /// the person stopped the agent (Esc) mid-turn or mid-tool
    Interrupted,
    /// a tool call refused without asking: Claude's safety check or a config rule
    Denied {
        text: String,
        reason: String,
    },
    Skill {
        name: String,
    },
    Fetch {
        url: String,
    },
}

/// A session's feed: its turns, what the session cost and Claude's own facts about it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Activity {
    pub turns: Vec<Turn>,
    pub usage: Usage,
    /// per model, most expensive first
    pub models: Vec<ModelUsage>,
    /// Claude's latest `system/away_summary`: what happened while the person was away
    pub recap: Option<Recap>,
    /// input tokens of the latest model call: how full the context is now
    pub context: u64,
    /// the model of the latest call
    pub model: String,
    /// the latest `permission-mode` (`bypassPermissions`, `plan`, `default`, …)
    pub permission_mode: String,
    /// PRs Claude linked to the session (`pr-link`), oldest first
    pub prs: Vec<LinkedPr>,
    /// messages the person sent while the agent was busy (`queue-operation` enqueue)
    pub queued: usize,
    /// the session's subagents, from their own transcripts (`project::activity` fills it)
    pub subagents: Vec<Subagent>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub name: String,
    pub cost_usd: f64,
    /// every input token read
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Recap {
    pub at: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkedPr {
    pub number: u64,
    pub url: String,
}

/// One subagent run, summed from its transcript.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Subagent {
    /// its description from `<agent>.meta.json`, else the first line of its prompt
    pub text: String,
    /// `general-purpose`, `Explore`, … from the meta file
    pub kind: String,
    /// the meta file says it finished; false also when there is no meta file
    pub finished: bool,
    pub at: String,
    pub secs: u64,
    pub commands: usize,
    pub failed: usize,
    /// files it edited, and the lines added / removed in them
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    pub output: u64,
}

impl Activity {
    /// `(input, output)` tokens so far: the agent's own totals, or the turns' sum while they are
    /// larger (Claude writes its totals only when its process exits).
    pub fn tokens(&self) -> (u64, u64) {
        let (i, o) = (self.turns.iter()).fold((0, 0), |(i, o), t| (i + t.input, o + t.output));
        (i.max(self.usage.input_total()), o.max(self.usage.output))
    }
}

impl Subagent {
    /// The run of a subagent transcript's text, its turns summed; `meta`: its
    /// `<agent>.meta.json` (description, agentType, finished).
    pub fn of(data: &str, meta: &Value) -> Self {
        let a = read_lines(data, true);
        let mut s = Subagent::default();
        let mut files: Vec<&str> = vec![];
        if let Some(t) = a.turns.first() {
            (s.text, s.at) = (t.text.clone(), t.at.clone());
        }
        for t in &a.turns {
            s.secs += t.secs;
            s.output += t.output;
            for st in &t.steps {
                match st {
                    Step::Command { failed, .. } => {
                        s.commands += 1;
                        s.failed += usize::from(*failed);
                    }
                    Step::Edit {
                        file,
                        added,
                        removed,
                        ..
                    } => {
                        if !files.contains(&file.as_str()) {
                            files.push(file);
                        }
                        s.added += added;
                        s.removed += removed;
                    }
                    _ => {}
                }
            }
        }
        s.files = files.len();
        if let Some(d) = meta["description"].as_str().filter(|d| !d.is_empty()) {
            s.text = clip(d);
        }
        s.kind = meta["agentType"].as_str().unwrap_or_default().into();
        s.finished = meta["finished"] == true;
        s
    }
}

/// Cost and tokens of a session from Claude's own `cost-state` lines, all models summed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub cost_usd: f64,
    /// uncached input tokens
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// time spent waiting for the model, and running tools
    #[serde(default)]
    pub api_secs: u64,
    #[serde(default)]
    pub tool_secs: u64,
}

impl Usage {
    /// Every input token the model read: uncached, from cache and written to cache.
    pub fn input_total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// One `cost-state` line: the running totals of one Claude process.
    fn of(v: &Value) -> Self {
        let n = |m: &Value, k: &str| m[k].as_u64().unwrap_or_default();
        let mut u = Usage {
            cost_usd: v["totalCostUSD"].as_f64().unwrap_or_default(),
            api_secs: v["totalAPIDuration"].as_u64().unwrap_or_default() / 1000,
            tool_secs: v["totalToolDuration"].as_u64().unwrap_or_default() / 1000,
            ..Default::default()
        };
        for m in v["modelUsage"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
        {
            u.input += n(m, "inputTokens");
            u.output += n(m, "outputTokens");
            u.cache_read += n(m, "cacheReadInputTokens");
            u.cache_write += n(m, "cacheCreationInputTokens");
        }
        u
    }

    fn add(&mut self, o: &Usage) {
        self.cost_usd += o.cost_usd;
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.api_secs += o.api_secs;
        self.tool_secs += o.tool_secs;
    }
}

/// One `cost-state` line's per-model totals.
fn models_of(v: &Value) -> Vec<ModelUsage> {
    let n = |m: &Value, k: &str| m[k].as_u64().unwrap_or_default();
    (v["modelUsage"].as_object().into_iter().flatten())
        .map(|(name, m)| ModelUsage {
            name: name.clone(),
            cost_usd: m["costUSD"].as_f64().unwrap_or_default(),
            input: n(m, "inputTokens")
                + n(m, "cacheReadInputTokens")
                + n(m, "cacheCreationInputTokens"),
            output: n(m, "outputTokens"),
        })
        .collect()
}

/// Parses a transcript in the format of `kind` into an [`Activity`] feed.
pub fn read_for(kind: crate::agent::AgentKind, data: &str) -> Activity {
    crate::backend::backend(kind)
        .transcript()
        .map_or_else(Activity::default, |t| t.read_activity(data))
}

/// The subagents of the session whose transcript is `path`, for agent family `kind`.
pub fn subagents_for(kind: crate::agent::AgentKind, path: &std::path::Path) -> Vec<Subagent> {
    crate::backend::backend(kind)
        .transcript()
        .map_or_else(Vec::new, |t| t.subagents(path))
}

type FileStamp = Option<(std::time::SystemTime, u64)>;

struct SubagentCacheEntry {
    jsonl: (std::time::SystemTime, u64),
    meta: FileStamp,
    sub: Subagent,
    used: std::time::Instant,
}

fn file_stamp(path: &std::path::Path) -> FileStamp {
    let md = std::fs::metadata(path).ok()?;
    Some((md.modified().ok()?, md.len()))
}

/// The subagents of the session whose transcript is `path` (`<session>/subagents/*.jsonl`,
/// each with its `.meta.json`), oldest first. Results are cached per file by `(mtime, size)`
/// so updating one active subagent does not re-read and re-parse all sibling transcripts.
pub fn subagents(path: &std::path::Path) -> Vec<Subagent> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const SUBAGENT_CACHE_MAX: usize = 512;
    const SUBAGENT_CACHE_IDLE: Duration = Duration::from_secs(600);
    static SUBAGENT_CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf, SubagentCacheEntry>>> =
        OnceLock::new();

    let cache = SUBAGENT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let files = crate::extract::transcript_files(path);
    let mut out: Vec<Subagent> = files
        .iter()
        .skip(1)
        .filter_map(|p| {
            let meta_path = p.with_extension("meta.json");
            let jsonl_stamp = file_stamp(p)?;
            let meta_stamp = file_stamp(&meta_path);
            {
                let mut map = cache.lock().unwrap();
                if let Some(entry) = map.get_mut(p) {
                    if entry.jsonl == jsonl_stamp && entry.meta == meta_stamp {
                        entry.used = Instant::now();
                        return Some(entry.sub.clone());
                    }
                }
            }
            let meta = std::fs::read(&meta_path).ok();
            let meta = meta.and_then(|m| serde_json::from_slice(&m).ok());
            let data = std::fs::read_to_string(p).ok()?;
            let sub = Subagent::of(&data, &meta.unwrap_or_default());
            {
                let mut map = cache.lock().unwrap();
                if map.len() >= SUBAGENT_CACHE_MAX && !map.contains_key(p) {
                    map.retain(|_, e| e.used.elapsed() < SUBAGENT_CACHE_IDLE);
                    if map.len() >= SUBAGENT_CACHE_MAX {
                        map.clear();
                    }
                }
                map.insert(
                    p.clone(),
                    SubagentCacheEntry {
                        jsonl: jsonl_stamp,
                        meta: meta_stamp,
                        sub: sub.clone(),
                        used: Instant::now(),
                    },
                );
            }
            Some(sub)
        })
        .filter(|s| !s.at.is_empty())
        .collect();
    out.sort_by(|a, b| a.at.cmp(&b.at));
    out
}

/// The feed of a transcript's text, turns oldest first. Subagent lines (`isSidechain`) are
/// left out of the turns; their cost is in the main file's `cost-state`.
pub fn read(data: &str) -> Activity {
    read_lines(data, false)
}

/// `sidechain`: the text is a subagent's own transcript, whose lines all carry `isSidechain`.
fn read_lines(data: &str, sidechain: bool) -> Activity {
    let mut scanner = ClaudeActivityScanner::new(sidechain);
    scanner.feed_lines(data);
    scanner.finish()
}

/// Fast substring pre-filter before calling `serde_json::from_str` on Claude transcript lines.
fn claude_line_relevant(line: &str) -> bool {
    line.contains("\"user\"")
        || line.contains("\"assistant\"")
        || line.contains("\"cost-state\"")
        || line.contains("\"permission-mode\"")
        || line.contains("\"pr-link\"")
        || line.contains("\"queue-operation\"")
        || line.contains("\"away_summary\"")
        || line.contains("\"turn_duration\"")
}

/// Incremental line-by-line parser for Claude JSONL transcripts.
#[derive(Clone, Default)]
pub struct ClaudeActivityScanner {
    a: Activity,
    out: Vec<Turn>,
    // Claude process start → its last `cost-state`: a resume keeps the start and the running
    // totals, a fresh process starts again from zero
    costs: std::collections::HashMap<u64, (Usage, Vec<ModelUsage>)>,
    // a streamed message repeats its usage on each content block's line
    counted: std::collections::HashSet<String>,
    // tool_use id → (index in the current turn's steps, start)
    open: std::collections::HashMap<String, (usize, String)>,
    // the current turn got its `turn_duration`: lines after it do not stretch it
    timed: bool,
    sidechain: bool,
}

impl ClaudeActivityScanner {
    pub fn new(sidechain: bool) -> Self {
        Self {
            sidechain,
            ..Self::default()
        }
    }

    pub fn feed_lines(&mut self, data: &str) {
        let Self {
            a,
            out,
            costs,
            counted,
            open,
            timed,
            sidechain,
        } = self;
        for line in data.lines() {
            if !claude_line_relevant(line) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let role = v["type"].as_str().unwrap_or_default();
            let side = v["isSidechain"] == true && !*sidechain;
            match role {
                "cost-state" => {
                    let start = v["startTime"].as_u64().unwrap_or_default();
                    costs.insert(start, (Usage::of(&v), models_of(&v)));
                    continue;
                }
                "permission-mode" => {
                    a.permission_mode = v["permissionMode"].as_str().unwrap_or_default().into();
                    continue;
                }
                "pr-link" => {
                    let number = v["prNumber"].as_u64().unwrap_or_default();
                    if !a.prs.iter().any(|p| p.number == number) {
                        let url = v["prUrl"].as_str().unwrap_or_default().into();
                        a.prs.push(LinkedPr { number, url });
                    }
                    continue;
                }
                "queue-operation" => {
                    let text = v["content"].as_str().unwrap_or_default();
                    if v["operation"] == "enqueue" && !text.starts_with('<') {
                        a.queued += 1;
                    }
                    continue;
                }
                "system" if v["subtype"] == "away_summary" && !side => {
                    let text = v["content"].as_str().unwrap_or_default();
                    let text = text.trim_end_matches("(disable recaps in /config)").trim();
                    a.recap = Some(Recap {
                        at: v["timestamp"].as_str().unwrap_or_default().into(),
                        text: text.into(),
                    });
                    continue;
                }
                _ => {}
            }
            if role == "system" && v["subtype"] == "turn_duration" && !side {
                if let (Some(t), Some(ms)) = (out.last_mut(), v["durationMs"].as_u64()) {
                    t.secs = ms / 1000;
                    *timed = true;
                }
                continue;
            }
            if !matches!(role, "user" | "assistant") || side || v["isMeta"] == true {
                continue;
            }
            let ts = v["timestamp"].as_str().unwrap_or_default();
            if let Some((from, text)) = prompt(&v) {
                open.clear();
                *timed = false;
                out.push(Turn {
                    from,
                    text: clip(&text),
                    at: ts.into(),
                    steps: Vec::new(),
                    answer: None,
                    secs: 0,
                    input: 0,
                    output: 0,
                });
                continue;
            }
            let Some(turn) = out.last_mut() else {
                continue;
            };
            if interrupted(&v) {
                turn.steps.push(Step::Interrupted);
                continue;
            }
            let m = &v["message"];
            if let (Some(id), Some(u)) = (m["id"].as_str(), m["usage"].as_object()) {
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or_default();
                let input = n("input_tokens")
                    + n("cache_read_input_tokens")
                    + n("cache_creation_input_tokens");
                if counted.insert(id.to_string()) {
                    turn.input += input;
                    turn.output += n("output_tokens");
                }
                let model = m["model"].as_str().unwrap_or_default();
                if !model.starts_with('<') {
                    (a.context, a.model) = (input, model.into());
                }
            }
            if !*timed {
                turn.secs = secs_between(&turn.at, ts).unwrap_or(turn.secs);
            }
            let Some(blocks) = v["message"]["content"].as_array() else {
                continue;
            };
            for b in blocks {
                match b["type"].as_str() {
                    Some("text") if role == "assistant" => {
                        turn.answer = b["text"].as_str().map(clip);
                    }
                    Some("tool_use") => {
                        turn.answer = None;
                        let id = b["id"].as_str().unwrap_or_default().to_string();
                        if let Some(i) = call(&mut turn.steps, b) {
                            open.insert(id, (i, ts.into()));
                        }
                    }
                    Some("tool_result") => {
                        let id = b["tool_use_id"].as_str().unwrap_or_default();
                        if let Some((i, start)) = open.remove(id) {
                            let denied = &v["permissionDecision"];
                            if denied["decision"] == "reject" {
                                deny(&mut turn.steps, i, denied);
                            } else {
                                result(&mut turn.steps, i, b, &v["toolUseResult"], &start, ts);
                            }
                            if v["toolUseResult"]["interrupted"] == true {
                                turn.steps.push(Step::Interrupted);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn snapshot(&self) -> Activity {
        let mut a = self.a.clone();
        a.usage = Usage::default();
        a.models.clear();
        for (u, models) in self.costs.values() {
            a.usage.add(u);
            for m in models {
                match a.models.iter_mut().find(|x| x.name == m.name) {
                    Some(x) => {
                        x.cost_usd += m.cost_usd;
                        x.input += m.input;
                        x.output += m.output;
                    }
                    None => a.models.push(m.clone()),
                }
            }
        }
        a.models.sort_by(|x, y| y.cost_usd.total_cmp(&x.cost_usd));
        a.turns = self.out.clone();
        a
    }

    pub fn finish(mut self) -> Activity {
        let mut a = self.a;
        a.usage = Usage::default();
        a.models.clear();
        for (u, models) in self.costs.values() {
            a.usage.add(u);
            for m in models {
                match a.models.iter_mut().find(|x| x.name == m.name) {
                    Some(x) => {
                        x.cost_usd += m.cost_usd;
                        x.input += m.input;
                        x.output += m.output;
                    }
                    None => a.models.push(m.clone()),
                }
            }
        }
        a.models.sort_by(|x, y| y.cost_usd.total_cmp(&x.cost_usd));
        a.turns = std::mem::take(&mut self.out);
        a
    }
}

#[derive(Clone)]
enum ActivityScannerInner {
    Claude(ClaudeActivityScanner),
    Agy(agy::AgyActivityScanner),
    Codex(Box<codex::CodexActivityScanner>),
    Empty,
}

impl ActivityScannerInner {
    fn for_kind(kind: crate::agent::AgentKind) -> Self {
        match kind {
            crate::agent::AgentKind::Claude => Self::Claude(ClaudeActivityScanner::new(false)),
            crate::agent::AgentKind::Agy => Self::Agy(agy::AgyActivityScanner::default()),
            crate::agent::AgentKind::Codex => Self::Codex(Box::default()),
            crate::agent::AgentKind::Opencode | crate::agent::AgentKind::Generic => Self::Empty,
        }
    }

    fn feed_lines(&mut self, data: &str) {
        match self {
            Self::Claude(s) => s.feed_lines(data),
            Self::Agy(s) => s.feed_lines(data),
            Self::Codex(s) => s.feed_lines(data),
            Self::Empty => {}
        }
    }

    fn snapshot(&self) -> Activity {
        match self {
            Self::Claude(s) => s.snapshot(),
            Self::Agy(s) => s.snapshot(),
            Self::Codex(s) => s.snapshot(),
            Self::Empty => Activity::default(),
        }
    }
}

/// Incremental file-backed [`Activity`] scanner checkpointed by `(offset, ino, head)`.
///
/// Only newly appended bytes are read and parsed; truncation, inode replacement, or a changed
/// file prefix resets the scanner and reads from byte 0.
#[derive(Clone)]
pub struct ActivityStream {
    kind: crate::agent::AgentKind,
    inner: ActivityScannerInner,
    offset: u64,
    ino: u64,
    head: Vec<u8>,
}

const ACTIVITY_HEAD_LEN: usize = 1024;

impl ActivityStream {
    pub fn for_kind(kind: crate::agent::AgentKind) -> Self {
        Self {
            kind,
            inner: ActivityScannerInner::for_kind(kind),
            offset: 0,
            ino: 0,
            head: Vec::new(),
        }
    }

    /// Reads newly appended bytes from `path` and returns the updated [`Activity`].
    pub fn update_file(&mut self, path: &std::path::Path) -> Option<Activity> {
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::{FileExt, MetadataExt};

        let mut f = std::fs::File::open(path).ok()?;
        let md = f.metadata().ok()?;
        let head_changed = !self.head.is_empty() && {
            let mut h = vec![0u8; self.head.len()];
            f.read_exact_at(&mut h, 0).is_err() || h != self.head
        };
        if md.len() < self.offset || md.ino() != self.ino || head_changed {
            *self = Self::for_kind(self.kind);
            self.ino = md.ino();
        }
        let mut tail = Vec::new();
        f.seek(SeekFrom::Start(self.offset)).ok()?;
        f.read_to_end(&mut tail).ok()?;

        let done = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let more = ACTIVITY_HEAD_LEN.saturating_sub(self.head.len()).min(done);
        self.head.extend_from_slice(&tail[..more]);
        if done > 0 {
            self.inner
                .feed_lines(&String::from_utf8_lossy(&tail[..done]));
            self.offset += done as u64;
        }
        if done < tail.len() {
            let mut view = self.inner.clone();
            view.feed_lines(&String::from_utf8_lossy(&tail[done..]));
            Some(view.snapshot())
        } else {
            Some(self.inner.snapshot())
        }
    }
}

/// `[Request interrupted by user]` (and `… for tool use`): the person pressed Esc.
fn interrupted(v: &Value) -> bool {
    let is = |s: &str| s.starts_with("[Request interrupted by user");
    v["type"] == "user"
        && match &v["message"]["content"] {
            Value::String(s) => is(s),
            Value::Array(a) => a.iter().any(|b| b["text"].as_str().is_some_and(is)),
            _ => false,
        }
}

/// Step `i` was refused without asking: the step says what, the decision why.
fn deny(steps: &mut [Step], i: usize, d: &Value) {
    let text = match &steps[i] {
        Step::Command { text, .. } => text.clone(),
        Step::Edit { file, .. } => file.clone(),
        other => format!("{other:?}"),
    };
    let reason = ["circuitBreaker", "reasonType", "source"]
        .iter()
        .find_map(|k| d[*k].as_str())
        .unwrap_or_default()
        .to_string();
    steps[i] = Step::Denied { text, reason };
}

/// A person's prompt, a slash command or a task notification; None for tool results.
pub(crate) fn prompt(v: &Value) -> Option<(Origin, String)> {
    if v["type"] != "user" {
        return None;
    }
    let text = match &v["message"]["content"] {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let texts: Vec<&str> = a
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect();
            if texts.is_empty() {
                return None;
            }
            texts.join("\n")
        }
        _ => return None,
    };
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_string())
    };
    if text.starts_with("<task-notification>") {
        let what = tag("summary").or_else(|| tag("status")).unwrap_or_default();
        return Some((Origin::Task, what));
    }
    if let Some(name) = tag("command-name") {
        let args = tag("command-args").unwrap_or_default();
        return Some((Origin::Command, format!("{name} {args}").trim().to_string()));
    }
    // "[Request interrupted by user]" and the like are not prompts
    if text.starts_with('[') && text.ends_with(']') {
        return None;
    }
    Some((Origin::Person, text))
}

/// Adds a tool call's step; the index of a step that waits for its result.
fn call(steps: &mut Vec<Step>, b: &Value) -> Option<usize> {
    let input = &b["input"];
    let s = |k: &str| input[k].as_str().unwrap_or_default().to_string();
    let step = match b["name"].as_str().unwrap_or_default() {
        "Read" | "Grep" | "Glob" | "ToolSearch" | "WebSearch" => {
            return explore(steps, input["file_path"].as_str());
        }
        "WebFetch" => Step::Fetch { url: s("url") },
        "Skill" => Step::Skill { name: s("skill") },
        "Bash" if read_only(&s("command")) => return explore(steps, None),
        "Bash" => {
            let desc = s("description");
            // `cd <dir> && cargo test` reads as its command, not as the cd
            let text = if desc.is_empty() {
                let cmd = s("command");
                let parts = crate::extract::shell_commands(&cmd);
                let first = parts
                    .iter()
                    .map(|c| c.trim())
                    .find(|c| !c.starts_with("cd "));
                clip(first.unwrap_or(&cmd))
            } else {
                desc
            };
            Step::Command {
                text,
                secs: None,
                failed: false,
            }
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Step::Edit {
            file: input["file_path"]
                .as_str()
                .or(input["notebook_path"].as_str())
                .unwrap_or_default()
                .to_string(),
            added: 0,
            removed: 0,
            created: false,
        },
        "AskUserQuestion" => Step::Ask {
            question: clip(
                input["questions"][0]["question"]
                    .as_str()
                    .unwrap_or_default(),
            ),
            answer: None,
            secs: None,
        },
        "Agent" | "Task" => Step::Agent {
            text: clip(&s("description")),
        },
        _ => return None,
    };
    steps.push(step);
    Some(steps.len() - 1)
}

/// Folds a read into the last step when it is a run of reads too.
fn explore(steps: &mut Vec<Step>, file: Option<&str>) -> Option<usize> {
    if !matches!(steps.last(), Some(Step::Explore { .. })) {
        steps.push(Step::Explore {
            calls: 0,
            files: Vec::new(),
        });
    }
    if let Some(Step::Explore { calls, files }) = steps.last_mut() {
        *calls += 1;
        if let Some(f) = file.filter(|f| !files.iter().any(|x| x == f)) {
            files.push(f.to_string());
        }
    }
    None
}

/// ponytail: a word list, not a shell parser; an unknown program counts as a command.
pub(super) fn read_only(cmd: &str) -> bool {
    const READS: [&str; 14] = [
        "cat", "sed", "grep", "rg", "ls", "head", "tail", "wc", "find", "jq", "echo", "pwd",
        "stat", "du",
    ];
    const GIT_READS: [&str; 7] = ["status", "log", "diff", "show", "grep", "branch", "blame"];
    let parts = crate::extract::shell_commands(cmd);
    !parts.is_empty()
        && parts.iter().all(|c| {
            let w: Vec<&str> = c.split_whitespace().collect();
            let writes = c.contains('>') || (w.first() == Some(&"sed") && w.contains(&"-i"));
            !writes
                && match w.as_slice() {
                    ["cd", ..] => true,
                    ["git", sub, ..] => GIT_READS.contains(sub),
                    [prog, ..] => READS.contains(prog),
                    [] => true,
                }
        })
}

/// Fills step `i` from its result; an edit right after an edit of the same file joins it.
fn result(steps: &mut Vec<Step>, i: usize, b: &Value, tur: &Value, start: &str, ts: &str) {
    let failed = b["is_error"] == true;
    let took = secs_between(start, ts);
    if let Some(pr) = tur["gitOperation"]["pr"].as_object() {
        steps[i] = Step::Pr {
            number: pr.get("number").and_then(Value::as_u64).unwrap_or_default(),
            url: (pr.get("url").and_then(Value::as_str).unwrap_or_default()).to_string(),
            action: (pr.get("action").and_then(Value::as_str).unwrap_or_default()).to_string(),
        };
        return;
    }
    match &mut steps[i] {
        Step::Command {
            secs, failed: f, ..
        } => {
            *secs = Some(took.unwrap_or_default());
            *f = failed;
            bash_edits(steps, &tur["bashEditDiff"]);
        }
        Step::Ask { answer, secs, .. } => {
            *secs = took;
            let text = match &b["content"] {
                Value::String(s) => s.clone(),
                c => c[0]["text"].as_str().unwrap_or_default().to_string(),
            };
            *answer = Some(clip(&picks(&text)));
        }
        Step::Edit {
            added,
            removed,
            created,
            ..
        } => {
            if failed {
                steps.remove(i);
                return;
            }
            *created = tur["type"] == "create";
            for h in tur["structuredPatch"].as_array().into_iter().flatten() {
                for l in h["lines"].as_array().into_iter().flatten() {
                    match l.as_str().and_then(|l| l.chars().next()) {
                        Some('+') => *added += 1,
                        Some('-') => *removed += 1,
                        _ => {}
                    }
                }
            }
            // a created file has no patch: its lines are the content
            if *created && *added == 0 {
                *added = tur["content"].as_str().map_or(0, |c| c.lines().count());
            }
            if i > 0 && i + 1 == steps.len() {
                if let (
                    Step::Edit {
                        file: prev,
                        added: pa,
                        removed: pr,
                        ..
                    },
                    Step::Edit {
                        file,
                        added,
                        removed,
                        ..
                    },
                ) = (&steps[i - 1], &steps[i])
                {
                    if prev == file {
                        let (a, r) = (pa + added, pr + removed);
                        steps.pop();
                        if let Some(Step::Edit { added, removed, .. }) = steps.last_mut() {
                            (*added, *removed) = (a, r);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Files a shell command changed (`sed -i`, a python rewrite), as edits after it.
/// ponytail: a branch switch, merge or rebase also shows here with every file it touched;
/// more than `BASH_EDIT_MAX` files is taken for one and skipped.
fn bash_edits(steps: &mut Vec<Step>, d: &Value) {
    const BASH_EDIT_MAX: usize = 10;
    let files = d["files"].as_array().map_or(&[][..], |f| &f[..]);
    if files.is_empty() || files.len() > BASH_EDIT_MAX || d["moreFiles"].as_u64().unwrap_or(0) > 0 {
        return;
    }
    for f in files {
        let (mut added, mut removed) = (0, 0);
        for h in f["hunks"].as_array().into_iter().flatten() {
            for l in h["lines"].as_array().into_iter().flatten() {
                match l.as_str().and_then(|l| l.chars().next()) {
                    Some('+') => added += 1,
                    Some('-') => removed += 1,
                    _ => {}
                }
            }
        }
        steps.push(Step::Edit {
            file: f["filePath"].as_str().unwrap_or_default().into(),
            added,
            removed,
            created: false,
        });
    }
}

/// Longest text kept: the feed shows one line, and the answer to `Request::Activity` must stay
/// far below the frame limit for a session of hundreds of turns.
const CLIP: usize = 200;

/// The first non-empty line, at most `CLIP` chars.
pub(super) fn clip(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    match line.char_indices().nth(CLIP) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

/// An AskUserQuestion result (`… "Q"="A", "Q2"="A2". You can now …`) → `A · A2`; other text
/// as is.
fn picks(res: &str) -> String {
    let p: Vec<&str> = (res.split("\"=\"").skip(1))
        .filter_map(|s| s.split('"').next())
        .collect();
    if p.is_empty() {
        res.to_string()
    } else {
        p.join(" · ")
    }
}

pub(super) fn secs_between(a: &str, b: &str) -> Option<u64> {
    let (a, b) = (crate::time::secs(a)?, crate::time::secs(b)?);
    Some(b.saturating_sub(a).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: Value) -> String {
        v.to_string() + "\n"
    }

    fn user(ts: &str, content: Value) -> String {
        line(serde_json::json!({"type": "user", "timestamp": ts, "message": {"content": content}}))
    }

    fn tool(ts: &str, id: &str, name: &str, input: Value) -> String {
        line(
            serde_json::json!({"type": "assistant", "timestamp": ts, "message": {"content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}
            ]}}),
        )
    }

    fn res(ts: &str, id: &str, err: bool, tur: Value) -> String {
        line(
            serde_json::json!({"type": "user", "timestamp": ts, "toolUseResult": tur,
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "is_error": err, "content": "x"}
            ]}}),
        )
    }

    #[test]
    fn folds_reads_and_keeps_what_matters() {
        let t = "2026-11-11T10:00:0";
        let data = [
            user(&format!("{t}0Z"), "fix it".into()),
            tool(&format!("{t}1Z"), "a", "Bash", serde_json::json!({"command": "cd /r && sed -n 1,9p x.rs | head"})),
            res(&format!("{t}1Z"), "a", false, Value::Null),
            tool(&format!("{t}2Z"), "b", "Read", serde_json::json!({"file_path": "/r/y.rs"})),
            tool(&format!("{t}2Z"), "c", "Edit", serde_json::json!({"file_path": "/r/y.rs"})),
            res(&format!("{t}3Z"), "c", false, serde_json::json!({"structuredPatch": [{"lines": ["+", "+", "-", " "]}]})),
            tool(&format!("{t}3Z"), "d", "Edit", serde_json::json!({"file_path": "/r/y.rs"})),
            res(&format!("{t}4Z"), "d", false, serde_json::json!({"structuredPatch": [{"lines": ["+"]}]})),
            tool(&format!("{t}4Z"), "e", "Bash", serde_json::json!({"command": "cargo test", "description": "Run tests"})),
            res(&format!("{t}9Z"), "e", true, Value::Null),
            tool(&format!("{t}9Z"), "w", "Write", serde_json::json!({"file_path": "/r/new.md"})),
            res(&format!("{t}9Z"), "w", false, serde_json::json!({"type": "create", "content": "a\nb\nc\n", "structuredPatch": []})),
            tool(&format!("{t}9Z"), "f", "Bash", serde_json::json!({"command": "gh pr create"})),
            res(&format!("{t}9Z"), "f", false, serde_json::json!({"gitOperation": {"pr": {"number": 7, "url": "u", "action": "created"}}})),
            tool(&format!("{t}9Z"), "g", "Bash", serde_json::json!({"command": "cargo build"})),
        ]
        .concat();
        let turns = read(&data).turns;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].from, Origin::Person);
        assert_eq!(
            turns[0].steps,
            vec![
                Step::Explore {
                    calls: 2,
                    files: vec!["/r/y.rs".into()]
                },
                Step::Edit {
                    file: "/r/y.rs".into(),
                    added: 3,
                    removed: 1,
                    created: false
                },
                Step::Command {
                    text: "Run tests".into(),
                    secs: Some(5),
                    failed: true
                },
                Step::Edit {
                    file: "/r/new.md".into(),
                    added: 3,
                    removed: 0,
                    created: true
                },
                Step::Pr {
                    number: 7,
                    url: "u".into(),
                    action: "created".into()
                },
                Step::Command {
                    text: "cargo build".into(),
                    secs: None,
                    failed: false
                },
            ]
        );
    }

    #[test]
    fn turn_duration_wins_and_a_cd_is_not_the_command() {
        let data = [
            user("2026-11-11T10:00:00Z", "go".into()),
            tool("2026-11-11T10:00:01Z", "a", "Bash", serde_json::json!({"command": "cd /r && cargo test"})),
            res("2026-11-11T10:00:30Z", "a", false, Value::Null),
            line(serde_json::json!({"type": "system", "subtype": "turn_duration", "durationMs": 31_500, "timestamp": "2026-11-11T10:00:31Z"})),
            // a late line of the same turn (a hook, a notification) does not stretch it
            line(serde_json::json!({"type": "assistant", "timestamp": "2026-11-11T11:00:00Z", "message": {"content": [{"type": "text", "text": "done"}]}})),
        ]
        .concat();
        let t = read(&data).turns;
        assert_eq!(t[0].secs, 31);
        assert_eq!(
            t[0].steps,
            vec![Step::Command {
                text: "cargo test".into(),
                secs: Some(29),
                failed: false
            }]
        );
    }

    /// A resume keeps the process start and its running totals; a fresh process starts at zero.
    #[test]
    fn usage_sums_the_last_state_of_each_process() {
        let state = |start: u64, usd: f64, input: u64| {
            line(
                serde_json::json!({"type": "cost-state", "startTime": start, "totalCostUSD": usd,
                "modelUsage": {
                    "opus": {"inputTokens": input, "outputTokens": 10, "cacheReadInputTokens": 100, "cacheCreationInputTokens": 5},
                    "haiku": {"inputTokens": 1, "outputTokens": 1}
                }}),
            )
        };
        let data = [state(1, 6.0, 50), state(1, 6.18, 60), state(2, 1.85, 7)].concat();
        let u = read(&data).usage;
        assert!((u.cost_usd - 8.03).abs() < 1e-9, "{}", u.cost_usd);
        assert_eq!(
            (u.input, u.output, u.cache_read, u.cache_write),
            (69, 22, 200, 10)
        );
        assert_eq!(u.input_total(), 279);
    }

    /// Claude's session lines and the rarer steps, each read once.
    #[test]
    fn reads_claude_session_facts_and_rare_steps() {
        use serde_json::json as j;
        let ts = "2026-11-11T10:00:00Z";
        let msg = |id: &str, model: &str, block: Value| {
            line(
                j!({"type": "assistant", "timestamp": ts, "message": {"id": id, "model": model,
                "usage": {"input_tokens": 5, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 5, "output_tokens": 7},
                "content": [block]}}),
            )
        };
        let bash = |n: usize| {
            let files: Vec<Value> = (0..n)
                .map(|i| j!({"filePath": format!("/r/f{i}.rs"), "hunks": [{"lines": ["+x", "-y", "+z"]}]}))
                .collect();
            j!({"bashEditDiff": {"files": files, "moreFiles": 0}})
        };
        let data = [
            line(j!({"type": "permission-mode", "permissionMode": "bypassPermissions"})),
            line(j!({"type": "queue-operation", "operation": "enqueue", "content": "and also this"})),
            line(j!({"type": "queue-operation", "operation": "enqueue", "content": "<task-notification>"})),
            user(ts, "go".into()),
            // two blocks of one streamed message: its usage counts once
            msg("m1", "claude-opus-5-5", j!({"type": "tool_use", "id": "s", "name": "Skill", "input": {"skill": "design"}})),
            msg("m1", "claude-opus-5-5", j!({"type": "tool_use", "id": "w", "name": "WebFetch", "input": {"url": "https://x.dev"}})),
            msg("m2", "<synthetic>", j!({"type": "tool_use", "id": "a", "name": "Bash", "input": {"command": "sed -i s/y/z/ f0.rs", "description": "Patch"}})),
            res(ts, "a", false, bash(1)),
            tool(ts, "b", "Bash", j!({"command": "git switch main", "description": "Switch"})),
            res(ts, "b", false, bash(11)),
            tool(ts, "c", "Bash", j!({"command": "rm -rf ~", "description": "Wipe"})),
            line(j!({"type": "user", "timestamp": ts, "permissionDecision": {"decision": "reject", "circuitBreaker": "dangerousRemoval"},
                "message": {"content": [{"type": "tool_result", "tool_use_id": "c", "is_error": true, "content": "denied"}]}})),
            user(ts, "[Request interrupted by user]".into()),
            line(j!({"type": "pr-link", "prNumber": 9, "prUrl": "u9"})),
            line(j!({"type": "pr-link", "prNumber": 9, "prUrl": "u9"})),
            line(j!({"type": "system", "subtype": "away_summary", "timestamp": ts, "content": "Did X. (disable recaps in /config)"})),
            line(j!({"type": "cost-state", "startTime": 1, "totalCostUSD": 3.0, "totalAPIDuration": 4000, "totalToolDuration": 2000,
                "modelUsage": {"haiku": {"costUSD": 0.5, "inputTokens": 1, "outputTokens": 1}, "opus": {"costUSD": 2.5, "inputTokens": 2, "outputTokens": 2}}})),
        ]
        .concat();
        let a = read(&data);
        assert_eq!(a.permission_mode, "bypassPermissions");
        assert_eq!(
            a.queued, 1,
            "a task notification is not the person's message"
        );
        assert_eq!(
            a.prs,
            vec![LinkedPr {
                number: 9,
                url: "u9".into()
            }]
        );
        assert_eq!(a.recap.as_ref().map(|r| r.text.as_str()), Some("Did X."));
        assert_eq!(
            (a.context, a.model.as_str()),
            (100, "claude-opus-5-5"),
            "a synthetic message is no model call"
        );
        assert_eq!(
            (a.turns[0].input, a.turns[0].output),
            (200, 14),
            "m1 once, m2 once"
        );
        assert_eq!((a.usage.api_secs, a.usage.tool_secs), (4, 2));
        let names: Vec<&str> = a.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["opus", "haiku"], "most expensive first");
        assert_eq!(
            a.turns[0].steps,
            vec![
                Step::Skill {
                    name: "design".into()
                },
                Step::Fetch {
                    url: "https://x.dev".into()
                },
                Step::Command {
                    text: "Patch".into(),
                    secs: Some(0),
                    failed: false
                },
                Step::Edit {
                    file: "/r/f0.rs".into(),
                    added: 2,
                    removed: 1,
                    created: false
                },
                Step::Command {
                    text: "Switch".into(),
                    secs: Some(0),
                    failed: false
                },
                Step::Denied {
                    text: "Wipe".into(),
                    reason: "dangerousRemoval".into()
                },
                Step::Interrupted,
            ]
        );
    }

    #[test]
    fn a_subagent_run_is_summed_from_its_transcript_and_meta() {
        use serde_json::json as j;
        let side = |v: Value| {
            let mut v = v;
            v["isSidechain"] = true.into();
            line(v)
        };
        let data = [
            side(j!({"type": "user", "timestamp": "2026-11-11T10:00:00Z", "message": {"content": "Audit the docs\nlong prompt"}})),
            side(j!({"type": "assistant", "timestamp": "2026-11-11T10:00:01Z", "message": {"content": [
                {"type": "tool_use", "id": "e", "name": "Edit", "input": {"file_path": "/r/a.md"}}]}})),
            side(j!({"type": "user", "timestamp": "2026-11-11T10:00:30Z", "toolUseResult": {"structuredPatch": [{"lines": ["+", "-"]}]},
                "message": {"content": [{"type": "tool_result", "tool_use_id": "e", "content": "ok"}]}})),
        ]
        .concat();
        let s = Subagent::of(&data, &Value::Null);
        assert_eq!(
            (s.text.as_str(), s.secs, s.files, s.added, s.removed),
            ("Audit the docs", 30, 1, 1, 1)
        );
        let meta =
            j!({"description": "Audit UI docs", "agentType": "general-purpose", "finished": true});
        let s = Subagent::of(&data, &meta);
        assert_eq!(
            (s.text.as_str(), s.kind.as_str(), s.finished),
            ("Audit UI docs", "general-purpose", true)
        );
    }

    #[test]
    fn tells_commands_and_tasks_from_people() {
        let data = [
            user("2026-11-11T10:00:00Z", "<command-message>x</command-message>\n<command-name>/design</command-name>\n<command-args>pane</command-args>".into()),
            user("2026-11-11T10:01:00Z", "<task-notification>\n<status>completed</status>\n<summary>Agent \"Map code\" completed</summary>\n</task-notification>".into()),
            user("2026-11-11T10:02:00Z", "[Request interrupted by user]".into()),
        ]
        .concat();
        let t = read(&data).turns;
        let got: Vec<_> = t.iter().map(|t| (t.from, t.text.as_str())).collect();
        assert_eq!(
            got,
            [
                (Origin::Command, "/design pane"),
                (Origin::Task, "Agent \"Map code\" completed")
            ]
        );
    }

    /// Turns cross the protocol as JSON (`Request::Activity`): steps carry a `kind` tag.
    #[test]
    fn steps_have_a_kind_tag_on_the_wire() {
        let s = Step::Pr {
            number: 7,
            url: "u".into(),
            action: "created".into(),
        };
        let v = serde_json::to_value(&s).expect("serializes");
        assert_eq!(
            v,
            serde_json::json!({"kind": "pr", "number": 7, "url": "u", "action": "created"})
        );
        assert_eq!(serde_json::from_value::<Step>(v).expect("parses"), s);
        let o = serde_json::to_value(Origin::Task).expect("serializes");
        assert_eq!(o, serde_json::json!("task"));
    }

    #[test]
    fn texts_are_clipped_to_one_line_and_answers_to_the_picks() {
        assert_eq!(clip("\n  # Title  \nbody"), "# Title");
        let long = "я".repeat(CLIP + 5);
        assert_eq!(
            clip(&long).chars().count(),
            CLIP + 1,
            "CLIP chars and an ellipsis"
        );
        let res = "User has answered your questions: \"Где?\"=\"В ui.json\", \"Как?\"=\"Разделить\". You can now continue.";
        assert_eq!(picks(res), "В ui.json · Разделить");
        assert_eq!(picks("plain"), "plain");
    }

    #[test]
    fn shell_writes_are_not_reads() {
        assert!(read_only("cd /r && git log --oneline | head -3"));
        assert!(!read_only("sed -i '' s/a/b/ x"));
        assert!(!read_only("cat > x <<'EOF'\nhi\nEOF"));
        assert!(!read_only("cargo test"));
    }

    #[test]
    fn activity_stream_matches_full_read_across_arbitrary_cuts_and_rewrite() {
        let dir = std::env::temp_dir().join(format!("pa-act-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("claude.jsonl");
        let full = concat!(
            r#"{"type":"permission-mode","permissionMode":"acceptEdits"}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"Run checks"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-01T00:00:05Z","message":{"id":"m1","model":"claude-sonnet-5","usage":{"input_tokens":10,"output_tokens":4},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-01-01T00:00:08Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            "\n",
            r#"{"type":"system","subtype":"turn_duration","durationMs":8000}"#,
            "\n",
            r#"{"type":"cost-state","startTime":1,"totalCostUSD":0.05,"totalInputTokens":10,"totalOutputTokens":4,"modelUsage":{"claude-sonnet-5":{"costUSD":0.05,"inputTokens":10,"outputTokens":4}}}"#,
            "\n",
        );
        let full_expected = read(full);
        let bytes = full.as_bytes();
        // Cut mid-line, at newline, and near end.
        let mut cuts: Vec<usize> = vec![10, 45, 90, 180, 320, 480, bytes.len() - 5, bytes.len()];
        cuts.retain(|&c| c <= bytes.len());
        let mut stream = ActivityStream::for_kind(crate::agent::AgentKind::Claude);
        let mut last = None;
        for &cut in &cuts {
            std::fs::write(&file, &bytes[..cut]).unwrap();
            let inc = stream.update_file(&file).unwrap();
            let expected = read(&String::from_utf8_lossy(&bytes[..cut]));
            assert_eq!(inc, expected, "mismatch at cut {cut}");
            last = Some(inc);
        }
        assert_eq!(last.unwrap(), full_expected);

        // Truncate/rewrite resets cleanly.
        let rewritten = concat!(
            r#"{"type":"user","timestamp":"2026-01-02T00:00:00Z","message":{"content":"Fresh"}}"#,
            "\n",
        );
        std::fs::write(&file, rewritten).unwrap();
        assert_eq!(stream.update_file(&file).unwrap(), read(rewritten));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subagents_cache_hits_and_refreshes_only_changed_file() {
        let dir = std::env::temp_dir().join(format!("pa-sub-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub_dir = dir.join("sess").join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let main = dir.join("sess.jsonl");
        std::fs::write(&main, "").unwrap();

        let a_jsonl = sub_dir.join("agent-a.jsonl");
        let a_meta = sub_dir.join("agent-a.meta.json");
        let b_jsonl = sub_dir.join("agent-b.jsonl");
        let line_a = r#"{"type":"user","isSidechain":true,"timestamp":"2026-01-01T00:00:01Z","message":{"content":"Task A"}}"#;
        let line_b = r#"{"type":"user","isSidechain":true,"timestamp":"2026-01-01T00:00:02Z","message":{"content":"Task B"}}"#;
        std::fs::write(&a_jsonl, format!("{line_a}\n")).unwrap();
        std::fs::write(
            &a_meta,
            r#"{"description":"First A","agentType":"Explore"}"#,
        )
        .unwrap();
        std::fs::write(&b_jsonl, format!("{line_b}\n")).unwrap();

        let first = subagents(&main);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].text, "First A");
        assert_eq!(first[0].commands, 0);
        assert_eq!(first[1].text, "Task B");

        // Second call with unchanged files hits the cache.
        let second = subagents(&main);
        assert_eq!(second, first);

        // Append a completed tool call to agent-a only; agent-b stays intact and agent-a refreshes.
        let cmd_a = r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-01-01T00:00:03Z","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#;
        let res_a = r#"{"type":"user","isSidechain":true,"timestamp":"2026-01-01T00:00:04Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        std::fs::write(&a_jsonl, format!("{line_a}\n{cmd_a}\n{res_a}\n")).unwrap();
        let third = subagents(&main);
        assert_eq!(third.len(), 2);
        assert_eq!(third[0].commands, 1);
        assert_eq!(third[1], first[1]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
