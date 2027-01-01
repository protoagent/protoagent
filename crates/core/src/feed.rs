//! The feed of a headless session: its agent's stream-json output (one event per line, as the
//! session log keeps it; Claude's dialect here, agy's in `agy`) folded into items a UI shows.
//! One pure function serves the live stream and a log reread after a restart, so an item
//! looks the same in both.

pub mod acp;
pub(crate) mod agy;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One unified-diff hunk carried in Claude's `tool_use_result.structuredPatch`, with real
/// 1-based file line numbers (`oldStart` / `newStart`) and prefixed lines (`' '`, `'-'`, `'+'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchHunk {
    pub old_start: usize,
    pub new_start: usize,
    pub lines: Vec<String>,
}

/// One tool step executed inside a subagent (`parent_tool_use_id` matches the parent `Agent`/`Task`
/// tool call), aggregated on the parent card instead of flooding the main feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubStep {
    pub name: String,
    pub summary: String,
}

/// Lifecycle state of a background subagent (`Agent`/`Task` launched asynchronously) or an
/// unfinished subagent cut off when a session resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

/// Current static streaming phase while a turn is running before final text arrives.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LivePhase {
    #[default]
    Idle,
    Requesting,
    Compacting,
    Thinking {
        tokens: u64,
    },
    ToolInput {
        name: String,
    },
}

/// Normalized semantic category of a tool call or permission request across agent families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Write,
    Shell,
    Subagent,
    Ask,
    Plan,
    Fetch,
    #[default]
    Other,
}

impl ToolKind {
    /// Maps a Claude Code tool name to its normalized [`ToolKind`].
    pub fn from_claude_name(name: &str) -> Self {
        match name {
            "Read" | "LS" => Self::Read,
            "Grep" | "Glob" | "WebSearch" => Self::Search,
            "WebFetch" => Self::Fetch,
            "Edit" | "MultiEdit" | "NotebookEdit" => Self::Edit,
            "Write" => Self::Write,
            "Bash" => Self::Shell,
            "Agent" | "Task" => Self::Subagent,
            "AskUserQuestion" => Self::Ask,
            "ExitPlanMode" => Self::Plan,
            _ => Self::Other,
        }
    }

    /// Maps an Antigravity CLI (`agy`) tool name to its normalized [`ToolKind`].
    pub fn from_agy_name(name: &str) -> Self {
        match name {
            "read_file" | "view_file" | "list_dir" => Self::Read,
            "grep_search" | "find_by_name" | "search_web" => Self::Search,
            "read_url_content" => Self::Fetch,
            "edit_file" => Self::Edit,
            "write_file" => Self::Write,
            "run_command" => Self::Shell,
            "invoke_subagent" => Self::Subagent,
            _ => Self::Other,
        }
    }

    /// Resolves a normalized [`ToolKind`] from any known agent tool name (used as a fallback
    /// for older snapshots deserialized without `kind` or callers holding only a raw name).
    pub fn from_tool_name(name: &str) -> Self {
        match Self::from_claude_name(name) {
            Self::Other => Self::from_agy_name(name),
            known => known,
        }
    }

    /// Returns `self` when already normalized, otherwise falls back to [`Self::from_tool_name`].
    pub fn resolve(self, raw_name: &str) -> Self {
        if self == Self::Other {
            Self::from_tool_name(raw_name)
        } else {
            self
        }
    }

    /// Whether this tool is read-only exploration eligible for Focus View grouping.
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Read | Self::Search | Self::Fetch)
    }

    /// Whether this tool modifies a file with diffable `old_string`/`new_string`/`content` input.
    pub const fn is_file_change(self) -> bool {
        matches!(self, Self::Edit | Self::Write)
    }
}

/// Extracts the canonical target file path from normalized tool input (`file_path` / `path` /
/// `AbsolutePath`).
pub fn tool_file_path(input: &Value) -> Option<&str> {
    input["file_path"]
        .as_str()
        .or_else(|| input["path"].as_str())
        .or_else(|| input["AbsolutePath"].as_str())
        .filter(|p| !p.is_empty())
}

/// Metadata for a file or image attached to a user message in the feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAttachment {
    pub label: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub is_image: bool,
}

/// Formats a byte count compactly for attachment chips, notices, and message headers.
///
/// ```
/// use protoagent_core::feed::format_byte_size;
/// assert_eq!(format_byte_size(512), "512 B");
/// assert_eq!(format_byte_size(42 * 1024), "42 KB");
/// assert_eq!(format_byte_size(1024 * 1024 - 1), "1.0 MB");
/// assert_eq!(format_byte_size(1_572_864), "1.5 MB");
/// ```
pub fn format_byte_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes.div_ceil(KIB) < 1024 {
        format!("{} KB", bytes.div_ceil(KIB))
    } else {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    }
}

/// Parses a byte size string produced by [`format_byte_size`] (`"N B"`, `"N KB"`, `"N.M MB"`).
pub fn parse_byte_size(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if let Some(n) = trimmed.strip_suffix(" B") {
        n.trim().parse::<u64>().ok()
    } else if let Some(n) = trimmed.strip_suffix(" KB") {
        n.trim().parse::<u64>().ok()?.checked_mul(1024)
    } else if let Some(n) = trimmed.strip_suffix(" MB") {
        let mb = n.trim().parse::<f64>().ok()?;
        let bytes = (mb * (1024.0 * 1024.0)).round();
        if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
            return None;
        }
        Some(bytes as u64)
    } else {
        None
    }
}

/// Formats one leading attachment descriptor line written into text-only agent prompts
/// (e.g. `agy`) so both the agent and log replay know the copied path, filename, and size.
pub fn format_attached_line(path: &str, label: &str, size_bytes: u64, is_image: bool) -> String {
    let kind = if is_image { "image" } else { "file" };
    let clean_label: String = label
        .chars()
        .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
        .collect();
    format!(
        "[Attached {kind}: {path} ({clean_label}, {})]",
        format_byte_size(size_bytes)
    )
}

/// Extracts leading `[Attached image: ...]` / `[Attached file: ...]` descriptor lines from a
/// user prompt, borrowing the remaining message text and returning parsed [`UserAttachment`]s.
///
/// ```
/// use protoagent_core::feed::{extract_attached_lines, format_attached_line};
/// let line = format_attached_line("/tmp/p/a.png", "a.png", 2048, true);
/// let raw = format!("{line}\ncheck this");
/// let (text, atts) = extract_attached_lines(&raw);
/// assert_eq!(text, "check this");
/// assert_eq!(atts.len(), 1);
/// assert_eq!(atts[0].label, "a.png");
/// assert_eq!(atts[0].size_bytes, 2048);
/// assert!(atts[0].is_image);
/// ```
pub fn extract_attached_lines(raw: &str) -> (&str, Vec<UserAttachment>) {
    let mut attachments = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        let (line, tail) = match rest.find('\n') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        let Some(att) = parse_attached_line(line) else {
            break;
        };
        attachments.push(att);
        rest = tail;
    }
    if attachments.is_empty() {
        (raw, attachments)
    } else {
        (rest, attachments)
    }
}

fn parse_attached_line(line: &str) -> Option<UserAttachment> {
    let (body, is_image) = if let Some(b) = line.strip_prefix("[Attached image: ") {
        (b, true)
    } else {
        (line.strip_prefix("[Attached file: ")?, false)
    };
    let inner = body.strip_suffix(']')?.strip_suffix(')')?;
    let (_, meta) = inner.split_once(" (")?;
    let (label, size_str) = meta.rsplit_once(", ")?;
    let size_bytes = parse_byte_size(size_str)?;
    Some(UserAttachment {
        label: label.to_string(),
        size_bytes,
        is_image,
    })
}

/// Unwraps Claude's slash-command XML envelope (`<command-message>…</command-message>`,
/// `<command-name>/cmd</command-name>`, optional `<command-args>…</command-args>`) into
/// the plain `/cmd args` text shown in the feed. Only triggers when the trimmed text starts
/// with `<command-message>` or `<command-name>`.
fn unwrap_command_xml(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !(trimmed.starts_with("<command-message>") || trimmed.starts_with("<command-name>")) {
        return None;
    }
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = trimmed.find(&open)? + open.len();
        let end = trimmed[start..].find(&format!("</{name}>"))? + start;
        Some(trimmed[start..end].trim())
    };
    let name = tag("command-name")?;
    if name.is_empty() {
        return None;
    }
    let args = tag("command-args").unwrap_or_default();
    Some(format!("{name} {args}").trim().to_string())
}

fn decoded_base64_len(b64: &str) -> u64 {
    let clean: usize = b64.bytes().filter(|b| !b.is_ascii_whitespace()).count();
    if clean == 0 {
        return 0;
    }
    let padding = b64
        .bytes()
        .rev()
        .filter(|b| !b.is_ascii_whitespace())
        .take(2)
        .filter(|&b| b == b'=')
        .count();
    ((clean / 4) * 3).saturating_sub(padding) as u64
}

fn media_type_label(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "PNG image",
        "image/jpeg" => "JPEG image",
        "image/gif" => "GIF image",
        "image/webp" => "WebP image",
        _ => "Image",
    }
}

/// One entry of the feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Item {
    /// A user message, as the CLI echoes it (`--replay-user-messages`).
    /// `uuid`: the CLI's id of the message, which `rewind_files` takes; "" for a text block
    /// inside a tool result message
    User {
        text: String,
        #[serde(default)]
        uuid: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<UserAttachment>,
    },
    /// Assistant text; consecutive text blocks of one message stay separate items.
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
    },
    /// Assistant thinking that the CLI did not redact (it often sends it empty: skipped).
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
    },
    /// A tool call; `result` is `None` while it runs.
    Tool {
        id: String,
        name: String,
        #[serde(default)]
        kind: ToolKind,
        input: Value,
        result: Option<String>,
        is_error: bool,
        /// Structured diff hunks from `tool_use_result.structuredPatch`, when present.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        patch: Vec<PatchHunk>,
        /// Tool steps executed by a subagent under this `Agent`/`Task` call.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        substeps: Vec<SubStep>,
        /// Lifecycle state for background subagents or subagents cut off by session resume.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_status: Option<SubagentStatus>,
        /// Background agent/task identifier (`agentId` / `task_id`) matched against notifications.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_task_id: Option<String>,
        /// Spilled full tool output blob reference when output exceeded inline limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_blob: Option<protoagent_protocol::BlobRef>,
        /// Optional subagent scope ID (`None` for the root session).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
    },
    /// A `can_use_tool` question from the CLI.
    Permission {
        request_id: String,
        tool_use_id: String,
        tool_name: String,
        #[serde(default)]
        kind: ToolKind,
        input: Value,
        suggestions: Value,
        state: PermissionState,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<protoagent_protocol::events::PermissionOption>,
    },
    /// Structured plan update emitted by ACP/RPC agents.
    Plan {
        entries: Vec<protoagent_protocol::events::PlanEntry>,
    },
    /// Agent-initiated structured elicitation request awaiting user input.
    Elicitation {
        request_id: String,
        message: String,
        schema: Value,
        #[serde(default)]
        resolved: bool,
    },
    /// Authentication prompt surfaced when an ACP/RPC agent requires login.
    AuthRequired {
        message: String,
        #[serde(default)]
        auth_methods: Vec<protoagent_protocol::events::AuthMethod>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_cmd: Option<String>,
        #[serde(default)]
        resolved: bool,
    },
    /// The end of a turn: its cost so far, optional failure message, and canonical error kind.
    TurnEnd {
        cost_usd: f64,
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_kind: Option<protoagent_protocol::events::TurnErrorKind>,
    },
    /// A line about the session itself: the context compacted, an API call retried.
    Notice { text: String },
    /// Lossless vendor extension event routed through `ExtCardRenderer` or `FallbackExtCard`.
    Ext {
        namespace: String,
        kind: String,
        payload: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope_id: Option<String>,
    },
    /// An event type this parser does not know, kept raw.
    Unknown(String),
}

/// An answer to a `can_use_tool` question. It serializes to the CLI's own shape, which is
/// what `Request::AnswerPermission` carries, so a new kind of answer is one variant here.
///
/// ```
/// use protoagent_core::feed::Answer;
/// let stop = serde_json::to_value(Answer::stop()).unwrap();
/// assert_eq!(stop["behavior"], "deny");
/// assert_eq!(stop["interrupt"], true);
/// let allow = Answer::Allow { input: serde_json::json!({"a": 1}), save: None };
/// assert_eq!(
///     serde_json::to_value(&allow).unwrap(),
///     serde_json::json!({"behavior": "allow", "updatedInput": {"a": 1}})
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
pub enum Answer {
    /// Run the tool with `input` (the proposed one, or the user's edit of it); `save` echoes
    /// the CLI's `permission_suggestions` to stop it asking again ("Always").
    Allow {
        #[serde(rename = "updatedInput")]
        input: Value,
        #[serde(
            rename = "updatedPermissions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        save: Option<Value>,
    },
    /// Do not run it; Claude reads `message`. `interrupt` also ends the turn.
    Deny {
        message: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
}

impl Answer {
    /// A plain refusal, or one that tells Claude what to do instead when `message` has text.
    pub fn deny(message: &str) -> Self {
        let message = match message.trim() {
            "" => "The user denied this tool use.",
            m => m,
        };
        Self::Deny {
            message: message.to_string(),
            interrupt: false,
        }
    }

    /// A refusal that also stops the turn.
    pub fn stop() -> Self {
        Self::Deny {
            message: "The user stopped the turn.".into(),
            interrupt: true,
        }
    }

    /// The CLI's object, for the wire.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("an Answer is plain JSON")
    }

    /// Converts this answer into the agent-agnostic protocol [`protoagent_protocol::PermissionDecision`].
    pub fn to_decision(&self) -> protoagent_protocol::PermissionDecision {
        match self {
            Self::Allow { input, save } => protoagent_protocol::PermissionDecision::Allow {
                updated_input: Some(input.clone()),
                remember: save.clone(),
            },
            Self::Deny { message, interrupt } => protoagent_protocol::PermissionDecision::Deny {
                message: message.clone(),
                interrupt: *interrupt,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionState {
    Pending,
    /// The tool ran or was refused: its result arrived.
    Resolved,
    /// The CLI withdrew the question (`control_cancel_request`, after an interrupt).
    Cancelled,
}

/// A control message of the CLI: a question, its withdrawal, or the reply to our own control
/// request. The daemon (which tracks pending questions and waiting requests) and the feed
/// read them through this one function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// `can_use_tool`: a permission question
    Ask {
        request_id: String,
        tool_name: String,
    },
    /// `control_cancel_request`: the CLI no longer waits for that answer
    Cancel { request_id: String },
    /// `control_response`: the CLI's reply to a control request of ours, its `response`
    /// object or its error text
    Reply {
        request_id: String,
        result: Result<Value, String>,
    },
}

/// The control message in one stream-json event, if it is one.
pub fn control(ev: &Value) -> Option<Control> {
    let id = || ev["request_id"].as_str().map(str::to_string);
    match ev["type"].as_str()? {
        "control_request" if ev["request"]["subtype"] == "can_use_tool" => Some(Control::Ask {
            request_id: id()?,
            tool_name: ev["request"]["tool_name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        }),
        "control_cancel_request" => Some(Control::Cancel { request_id: id()? }),
        "control_response" => {
            let r = &ev["response"];
            Some(Control::Reply {
                request_id: r["request_id"].as_str()?.to_string(),
                result: match r["subtype"].as_str() {
                    Some("success") => Ok(r["response"].clone()),
                    _ => Err(r["error"]
                        .as_str()
                        .unwrap_or("control request failed")
                        .to_string()),
                },
            })
        }
        _ => None,
    }
}

/// An MCP server reported by `system`/`init` or `mcp_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub status: String,
}

/// O(1) lookup indices into [`Feed::items`] and a revision counter, rebuilt/reset lazily
/// after deserialization.
#[derive(Debug, Default, Clone)]
struct FeedIndex {
    tool_idx: std::collections::HashMap<String, usize>,
    perm_req_idx: std::collections::HashMap<String, usize>,
    perm_tool_idx: std::collections::HashMap<String, usize>,
    indexed_len: usize,
    /// Monotonically incremented whenever [`Feed::items`] is mutated (pushed, updated in place,
    /// drained, or replaced by a snapshot). Ignored by `PartialEq` and `serde`.
    items_rev: u64,
    /// Set when `FeedReset` or `TurnReplace` invalidates indices even if a replay grows `items`
    /// back to the same or larger length within the same chunk.
    reset_dirty: bool,
    /// Item indices mutated in place (e.g. `TextDelta` appending to an existing `Item::Text`)
    /// since the last [`Feed::take_invalidation`] call.
    mutated_indices: Vec<usize>,
}

impl PartialEq for FeedIndex {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub items: Vec<Item>,
    /// the model and permission mode of the last turn (`system`/`init`), "" before one
    pub model: String,
    pub permission_mode: String,
    /// tokens in the context after the last turn and the model's window, 0 before one
    pub context: u64,
    pub context_window: u64,
    /// the text the assistant is writing now (`--include-partial-messages` deltas), until
    /// its whole message arrives
    pub partial: String,
    /// slash commands and skills reported by `system`/`init`
    #[serde(default)]
    pub slash_commands: Vec<String>,
    /// working directory reported by `system`/`init`, "" before one
    #[serde(default)]
    pub cwd: String,
    /// live static streaming phase (thinking tokens, preparing tool input, requesting, compacting)
    #[serde(default)]
    pub live: LivePhase,
    /// MCP servers and their statuses reported by `system`/`init`
    #[serde(default)]
    pub mcp_servers: Vec<McpServer>,
    /// ghost next-turn prompt suggestion from `--prompt-suggestions`, cleared on next user turn
    #[serde(default)]
    pub prompt_suggestion: Option<String>,
    /// Typed capabilities advertised by `CanonicalEvent::Init` (drives UI controls directly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<protoagent_protocol::events::SessionCapabilities>,
    /// Normalized ACP/RPC config options (`model`, `mode`, `thought_level`, etc.).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_options: Vec<protoagent_protocol::events::NormalizedConfigOption>,
    /// Slash commands advertised by `CanonicalEvent::CommandsUpdate`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acp_commands: Vec<protoagent_protocol::events::SlashCommandInfo>,
    /// Latest normalized token/cache/cost telemetry from `CanonicalEvent::Usage` or `TurnEnd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<protoagent_protocol::events::TokenUsage>,
    /// Active subagent scopes `(subagent_id, state)` from `CanonicalEvent::SubagentScope`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_scopes: Vec<(String, String)>,
    #[serde(skip)]
    index: FeedIndex,
}

impl Feed {
    /// Monotonic counter incremented whenever [`Self::items`] is pushed, mutated in place,
    /// drained, or replaced by a snapshot. Unchanged by transient streaming updates (`partial`,
    /// `live`, metadata).
    pub fn items_rev(&self) -> u64 {
        self.index.items_rev
    }

    pub(crate) fn bump_items_rev(&mut self) {
        self.index.items_rev = self.index.items_rev.wrapping_add(1);
    }

    pub(crate) fn mark_reset(&mut self) {
        self.index.reset_dirty = true;
        self.index.mutated_indices.clear();
        self.bump_items_rev();
    }

    pub(crate) fn mark_item_mutated(&mut self, idx: usize) {
        if !self.index.reset_dirty && self.index.mutated_indices.last() != Some(&idx) {
            self.index.mutated_indices.push(idx);
        }
        self.bump_items_rev();
    }

    /// Drains per-event cache invalidation signals accumulated since the previous call.
    pub fn take_invalidation(&mut self) -> (bool, Vec<usize>) {
        let reset = std::mem::take(&mut self.index.reset_dirty);
        let mutated = std::mem::take(&mut self.index.mutated_indices);
        (reset, mutated)
    }

    /// A feed of a whole log.
    pub fn from_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        let mut feed = Self::default();
        for line in lines {
            feed.apply(line);
        }
        feed
    }

    /// Zero-reparse hot-path consumer for an in-memory canonical ACP/RPC event.
    pub fn apply_event(
        &mut self,
        scope_id: Option<&str>,
        event: &protoagent_protocol::events::CanonicalEvent,
    ) {
        acp::apply_event(self, scope_id, event);
    }

    /// Folds one stdout line using the explicit backend dialect for `kind`, dispatching
    /// canonical `"proto":"acp"` lines cleanly even inside mixed-transport logs.
    pub fn apply_for(&mut self, kind: crate::agent::AgentKind, line: &str) {
        if acp::is_acp_line(line) {
            acp::apply(self, line);
            return;
        }
        if let Some(hp) = crate::backend::backend(kind).headless() {
            hp.apply_feed_line(self, line);
        }
    }

    /// Folds one stdout line in, sniffing the dialect when the agent kind is unknown.
    /// Lines that are not JSON and events that carry nothing to show (system, stream deltas,
    /// control responses, rate limits) change nothing.
    pub fn apply(&mut self, line: &str) {
        if acp::is_acp_line(line) {
            return acp::apply(self, line);
        }
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // agy's events name themselves with a string `event` (Claude's `stream_event` nests
        // an object there): each CLI's dialect is its own module
        if ev["event"].is_string() {
            return agy::apply(self, &ev, line);
        }
        apply_claude(self, &ev, line);
    }

    fn apply_claude_inner(&mut self, ev: &Value, line: &str) {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match ev["type"].as_str().unwrap_or_default() {
            "user" => {
                self.prompt_suggestion = None;
                let synthetic = ev["isSynthetic"].as_bool().unwrap_or(false)
                    || ev["isMeta"].as_bool().unwrap_or(false);
                match &ev["message"]["content"] {
                    Value::String(text) if synthetic && text.starts_with("[Image:") => {
                        self.attach_image_note(None, text.clone());
                    }
                    Value::String(text) => {
                        if text.trim_start().starts_with("<task-notification>") {
                            let tid = xml_tag(text, "tool-use-id").unwrap_or_default();
                            let task_id = xml_tag(text, "task-id").unwrap_or_default();
                            let status = parse_subagent_status(
                                xml_tag(text, "status").unwrap_or("completed"),
                            );
                            self.resolve_subagent(tid, task_id, status);
                        }
                        let (clean, attachments) = extract_attached_lines(text);
                        let text = unwrap_command_xml(clean).unwrap_or_else(|| clean.to_string());
                        self.push_item(Item::User {
                            text,
                            uuid: s(&ev["uuid"]),
                            attachments,
                        });
                    }
                    Value::Array(blocks) => {
                        let tur = if !ev["tool_use_result"].is_null() {
                            &ev["tool_use_result"]
                        } else {
                            &ev["toolUseResult"]
                        };
                        let patch = parse_structured_patch(tur).unwrap_or_default();
                        let mut last_tool_use_id: Option<&str> = None;
                        let mut user_texts: Vec<std::borrow::Cow<'_, str>> = Vec::new();
                        let mut user_attachments: Vec<UserAttachment> = Vec::new();
                        for b in blocks {
                            match b["type"].as_str() {
                                Some("tool_result") => {
                                    let tid = b["tool_use_id"].as_str().unwrap_or_default();
                                    self.resolve(
                                        tid,
                                        content_text(&b["content"]),
                                        b["is_error"].as_bool().unwrap_or(false),
                                        patch.clone(),
                                        tur,
                                    );
                                    if !tid.is_empty() {
                                        last_tool_use_id = Some(tid);
                                    }
                                }
                                Some("image") => {
                                    let media =
                                        b["source"]["media_type"].as_str().unwrap_or_default();
                                    let data = b["source"]["data"].as_str().unwrap_or_default();
                                    user_attachments.push(UserAttachment {
                                        label: media_type_label(media).to_string(),
                                        size_bytes: decoded_base64_len(data),
                                        is_image: true,
                                    });
                                }
                                Some("text") => {
                                    let text = b["text"].as_str().unwrap_or_default();
                                    if text.starts_with("[Image:")
                                        && (last_tool_use_id.is_some() || synthetic)
                                    {
                                        self.attach_image_note(last_tool_use_id, text.to_string());
                                    } else {
                                        let (clean, atts) = extract_attached_lines(text);
                                        user_attachments.extend(atts);
                                        if !clean.is_empty() {
                                            user_texts.push(unwrap_command_xml(clean).map_or(
                                                std::borrow::Cow::Borrowed(clean),
                                                std::borrow::Cow::Owned,
                                            ));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !user_texts.is_empty() || !user_attachments.is_empty() {
                            self.push_item(Item::User {
                                text: user_texts.join("\n"),
                                uuid: s(&ev["uuid"]),
                                attachments: user_attachments,
                            });
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                if let Some(parent_id) = ev["parent_tool_use_id"].as_str().filter(|p| !p.is_empty())
                {
                    for b in ev["message"]["content"].as_array().into_iter().flatten() {
                        if b["type"].as_str() == Some("tool_use") {
                            let step = SubStep {
                                name: s(&b["name"]),
                                summary: tool_input_summary(&b["input"]),
                            };
                            self.push_substep(parent_id, step);
                        }
                    }
                    return;
                }
                self.partial.clear();
                self.live = LivePhase::Idle;
                for b in ev["message"]["content"].as_array().into_iter().flatten() {
                    let item = match b["type"].as_str() {
                        Some("text") => Item::Text {
                            text: s(&b["text"]),
                            scope_id: None,
                        },
                        Some("thinking") if !s(&b["thinking"]).is_empty() => Item::Thinking {
                            text: s(&b["thinking"]),
                            scope_id: None,
                        },
                        Some("tool_use") => {
                            let name = s(&b["name"]);
                            let kind = ToolKind::from_claude_name(&name);
                            Item::Tool {
                                id: s(&b["id"]),
                                name,
                                kind,
                                input: b["input"].clone(),
                                result: None,
                                is_error: false,
                                patch: Vec::new(),
                                substeps: Vec::new(),
                                subagent_status: None,
                                subagent_task_id: None,
                                output_blob: None,
                                scope_id: None,
                            }
                        }
                        _ => continue,
                    };
                    self.push_item(item);
                }
            }
            "control_request" | "control_cancel_request" => match control(ev) {
                Some(Control::Ask {
                    request_id,
                    tool_name,
                }) => {
                    let r = &ev["request"];
                    let kind = ToolKind::from_claude_name(&tool_name);
                    self.push_item(Item::Permission {
                        request_id,
                        tool_use_id: s(&r["tool_use_id"]),
                        tool_name,
                        kind,
                        input: r["input"].clone(),
                        suggestions: r["permission_suggestions"].clone(),
                        state: PermissionState::Pending,
                        options: Vec::new(),
                    });
                }
                Some(Control::Cancel { request_id }) => {
                    let mut changed = false;
                    if let Some(state) = self.permission_by_request(&request_id) {
                        if *state != PermissionState::Cancelled {
                            *state = PermissionState::Cancelled;
                            changed = true;
                        }
                    }
                    if changed {
                        self.bump_items_rev();
                    }
                }
                // only "control_request" | "control_cancel_request" reach here
                Some(Control::Reply { .. }) | None => {}
            },
            // a subagent's stream (a parent tool use) is not the session's reply
            "stream_event" if ev["parent_tool_use_id"].is_null() => {
                let e = &ev["event"];
                match e["type"].as_str() {
                    Some("message_start") => {
                        self.partial.clear();
                        self.live = LivePhase::Idle;
                    }
                    Some("content_block_start") => {
                        let cb = &e["content_block"];
                        match cb["type"].as_str() {
                            Some("thinking") => {
                                self.live = LivePhase::Thinking { tokens: 0 };
                            }
                            Some("tool_use") => {
                                let name = s(&cb["name"]);
                                if !name.is_empty() {
                                    self.live = LivePhase::ToolInput { name };
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("content_block_delta") => match e["delta"]["type"].as_str() {
                        Some("text_delta") => {
                            self.live = LivePhase::Idle;
                            self.partial
                                .push_str(e["delta"]["text"].as_str().unwrap_or_default());
                        }
                        Some("thinking_delta") => {
                            let est = e["delta"]["estimated_tokens"]
                                .as_u64()
                                .or_else(|| e["estimated_tokens"].as_u64());
                            let prev = match self.live {
                                LivePhase::Thinking { tokens } => tokens,
                                _ => 0,
                            };
                            let tokens = est.unwrap_or_else(|| {
                                let chunk = e["delta"]["thinking"].as_str().unwrap_or_default();
                                prev + (chunk.len() as u64).div_ceil(4)
                            });
                            self.live = LivePhase::Thinking { tokens };
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            "system" if ev["subtype"] == "status" => match ev["status"].as_str() {
                Some("requesting") => self.live = LivePhase::Requesting,
                Some("compacting") => self.live = LivePhase::Compacting,
                Some("") | None => self.live = LivePhase::Idle,
                _ => {}
            },
            "system" if ev["subtype"] == "init" => {
                // Any subagent still marked running before a new `system/init` was cut off by
                // restart/resume and can no longer receive a completion notification.
                self.stop_unfinished_subagents();
                self.model = s(&ev["model"]);
                self.permission_mode = s(&ev["permissionMode"]);
                let cwd = s(&ev["cwd"]);
                if !cwd.is_empty() {
                    self.cwd = cwd;
                }
                let mut cmds: Vec<String> = Vec::new();
                for key in ["slash_commands", "skills"] {
                    for v in ev[key].as_array().into_iter().flatten() {
                        if let Some(name) = v.as_str().filter(|c| !c.is_empty()) {
                            let clean = name.trim_start_matches('/').to_string();
                            if !cmds.iter().any(|c| c == &clean) {
                                cmds.push(clean);
                            }
                        }
                    }
                }
                if !cmds.is_empty() {
                    self.slash_commands = cmds;
                }
                let mcps: Vec<McpServer> = ev["mcp_servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        let name = s(&m["name"]);
                        (!name.is_empty()).then(|| McpServer {
                            name,
                            status: s(&m["status"]),
                        })
                    })
                    .collect();
                if !mcps.is_empty() {
                    self.mcp_servers = mcps;
                }
            }
            "prompt_suggestion" => {
                let sug = ev["suggestion"]
                    .as_str()
                    .or_else(|| ev["prompt"].as_str())
                    .or_else(|| ev["text"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(text) = sug {
                    self.prompt_suggestion = Some(text.to_string());
                }
            }
            "result" => {
                self.partial.clear();
                self.live = LivePhase::Idle;
                // the last model call of the turn holds the whole context
                let u = &ev["usage"];
                let last = u["iterations"]
                    .as_array()
                    .and_then(|a| a.last())
                    .unwrap_or(u);
                let n = |k: &str| last[k].as_u64().unwrap_or(0);
                let used = n("input_tokens")
                    + n("cache_read_input_tokens")
                    + n("cache_creation_input_tokens");
                if used > 0 {
                    self.context = used;
                }
                let window = (ev["modelUsage"].as_object().into_iter().flatten())
                    .filter_map(|(_, m)| m["contextWindow"].as_u64())
                    .max();
                if let Some(w) = window {
                    self.context_window = w;
                }
                let sub = s(&ev["subtype"]);
                self.push_item(Item::TurnEnd {
                    cost_usd: ev["total_cost_usd"].as_f64().unwrap_or(0.0),
                    error: (sub != "success").then_some(sub),
                    error_kind: None,
                });
            }
            "system" if ev["subtype"] == "task_notification" => {
                let tid = s(&ev["tool_use_id"]);
                let task_id = s(&ev["task_id"]);
                let status = parse_subagent_status(ev["status"].as_str().unwrap_or("completed"));
                self.resolve_subagent(&tid, &task_id, status);
            }
            "system" if ev["subtype"] == "task_progress" => {
                let last_tool = s(&ev["last_tool_name"]);
                if !last_tool.is_empty() {
                    let summary = s(&ev["description"])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect();
                    self.push_substep_by_ref(
                        &s(&ev["tool_use_id"]),
                        &s(&ev["task_id"]),
                        SubStep {
                            name: last_tool,
                            summary,
                        },
                    );
                }
            }
            // shapes from the Agent SDK's sdk.d.ts (SDKCompactBoundaryMessage, SDKAPIRetryMessage)
            "system" if ev["subtype"] == "compact_boundary" => {
                let m = &ev["compact_metadata"];
                let k = |v: &Value| format!("{}k", v.as_u64().unwrap_or(0) / 1000);
                let mut text = format!(
                    "context compacted ({}): {}",
                    s(&m["trigger"]),
                    k(&m["pre_tokens"])
                );
                if m["post_tokens"].is_u64() {
                    text += &format!(" → {} tokens", k(&m["post_tokens"]));
                }
                self.push_item(Item::Notice { text });
            }
            "system" if ev["subtype"] == "api_retry" => {
                let status = ev["error_status"]
                    .as_u64()
                    .map(|c| format!(" {c}"))
                    .unwrap_or_default();
                let text = format!(
                    "API error ({}{status}), retry {}/{} in {}s",
                    s(&ev["error"]),
                    ev["attempt"].as_u64().unwrap_or(0),
                    ev["max_retries"].as_u64().unwrap_or(0),
                    ev["retry_delay_ms"].as_u64().unwrap_or(0).div_ceil(1000),
                );
                // one line per retry run: the next attempt replaces the last
                let mut replaced_retry = false;
                let mut same_retry = false;
                if let Some(Item::Notice { text: t }) = self.items.last_mut() {
                    if t.starts_with("API error") {
                        if *t != text {
                            *t = text.clone();
                            replaced_retry = true;
                        } else {
                            same_retry = true;
                        }
                    }
                }
                if replaced_retry {
                    self.bump_items_rev();
                } else if !same_retry {
                    self.push_item(Item::Notice { text });
                }
            }
            // the daemon's copy of a stderr line (`STDERR_TYPE`): the agent's own warnings,
            // e.g. Claude ignoring an untrusted folder's `permissions.allow`
            STDERR_TYPE => self.push_item(Item::Notice {
                text: s(&ev["text"]),
            }),
            "system" | "stream_event" | "control_response" | "rate_limit_event"
            | "tool_progress" => {}
            _ => self.push_item(Item::Unknown(line.to_string())),
        }
    }

    fn index_item(index: &mut FeedIndex, idx: usize, item: &Item) {
        match item {
            Item::Tool { id, .. } if !id.is_empty() => {
                index.tool_idx.insert(id.clone(), idx);
            }
            Item::Permission {
                request_id,
                tool_use_id,
                ..
            } => {
                if !request_id.is_empty() {
                    index.perm_req_idx.insert(request_id.clone(), idx);
                }
                if !tool_use_id.is_empty() {
                    index.perm_tool_idx.insert(tool_use_id.clone(), idx);
                }
            }
            _ => {}
        }
    }

    fn ensure_index(&mut self) {
        if self.index.indexed_len == self.items.len() {
            return;
        }
        if self.index.indexed_len > self.items.len() {
            self.index.tool_idx.clear();
            self.index.perm_req_idx.clear();
            self.index.perm_tool_idx.clear();
            self.index.indexed_len = 0;
        }
        for i in self.index.indexed_len..self.items.len() {
            Self::index_item(&mut self.index, i, &self.items[i]);
        }
        self.index.indexed_len = self.items.len();
    }

    pub(crate) fn push_item(&mut self, item: Item) {
        self.ensure_index();
        let idx = self.items.len();
        Self::index_item(&mut self.index, idx, &item);
        self.items.push(item);
        self.index.indexed_len = self.items.len();
        self.bump_items_rev();
    }

    /// Replaces the latest `Item::Tool` with `id` in O(1) if present, else appends `call`.
    pub(crate) fn upsert_tool(&mut self, id: &str, call: Item) {
        self.ensure_index();
        let mut updated = false;
        let mut matched = false;
        if let Some(&idx) = self.index.tool_idx.get(id) {
            if let Some(existing @ Item::Tool { .. }) = self.items.get_mut(idx) {
                if matches!(existing, Item::Tool { id: tid, .. } if tid == id) {
                    matched = true;
                    if *existing != call {
                        *existing = call.clone();
                        updated = true;
                    }
                }
            }
        }
        if matched {
            if updated {
                self.bump_items_rev();
            }
            return;
        }
        self.push_item(call);
    }

    /// Append a subagent tool call onto its parent `Item::Tool`.
    fn push_substep(&mut self, parent_id: &str, step: SubStep) {
        self.push_substep_by_ref(parent_id, "", step);
    }

    /// Append a subagent progress step matched by `tool_use_id` or background `task_id`.
    fn push_substep_by_ref(&mut self, tool_use_id: &str, task_id: &str, step: SubStep) {
        let Some(idx) = self.find_tool_idx(tool_use_id, task_id) else {
            return;
        };
        if let Some(Item::Tool { substeps, .. }) = self.items.get_mut(idx) {
            substeps.push(step);
            self.bump_items_rev();
        }
    }

    /// Locate a tool item by `tool_use_id` (O(1) via index) or by `subagent_task_id`.
    fn find_tool_idx(&mut self, tool_use_id: &str, task_id: &str) -> Option<usize> {
        if !tool_use_id.is_empty() {
            self.ensure_index();
            if let Some(&idx) = self.index.tool_idx.get(tool_use_id) {
                if matches!(self.items.get(idx), Some(Item::Tool { id, .. }) if id == tool_use_id) {
                    return Some(idx);
                }
            }
        }
        if !task_id.is_empty() {
            return self.items.iter().rposition(|item| {
                matches!(
                    item,
                    Item::Tool {
                        subagent_task_id: Some(tid),
                        ..
                    } if tid == task_id
                )
            });
        }
        None
    }

    /// Update a subagent's lifecycle state from a completion/failure/stop notification.
    fn resolve_subagent(&mut self, tool_use_id: &str, task_id: &str, status: SubagentStatus) {
        let Some(idx) = self.find_tool_idx(tool_use_id, task_id) else {
            return;
        };
        let mut changed = false;
        if let Some(Item::Tool {
            name,
            kind,
            is_error,
            subagent_status,
            ..
        }) = self.items.get_mut(idx)
        {
            if kind.resolve(name) == ToolKind::Subagent {
                *subagent_status = Some(status);
                *is_error = status == SubagentStatus::Failed;
                changed = true;
            }
        }
        if changed {
            self.bump_items_rev();
        }
    }

    /// Mark any subagent still running before a session resume (`system/init`) as stopped.
    fn stop_unfinished_subagents(&mut self) {
        let mut changed = false;
        for item in &mut self.items {
            if let Item::Tool {
                name,
                kind,
                result,
                subagent_status,
                ..
            } = item
            {
                if kind.resolve(name) == ToolKind::Subagent
                    && (*subagent_status == Some(SubagentStatus::Running)
                        || (subagent_status.is_none() && result.is_none()))
                {
                    *subagent_status = Some(SubagentStatus::Stopped);
                    changed = true;
                }
            }
        }
        if changed {
            self.bump_items_rev();
        }
    }

    /// A tool result fills its call and settles a question still pending about it.
    fn resolve(
        &mut self,
        tool_use_id: &str,
        text: String,
        error: bool,
        patch_hunks: Vec<PatchHunk>,
        tool_use_result: &Value,
    ) {
        let mut changed = false;
        if let Some(state) = self.permission_by_tool(tool_use_id) {
            if *state == PermissionState::Pending {
                *state = PermissionState::Resolved;
                changed = true;
            }
        }
        self.ensure_index();
        if let Some(&idx) = self.index.tool_idx.get(tool_use_id) {
            if let Some(Item::Tool {
                id,
                name,
                kind,
                result,
                is_error,
                patch,
                subagent_status,
                subagent_task_id,
                ..
            }) = self.items.get_mut(idx)
            {
                if id == tool_use_id {
                    let is_async_launch = !error
                        && kind.resolve(name) == ToolKind::Subagent
                        && is_async_subagent_launch(tool_use_result, &text);
                    if is_async_launch {
                        *subagent_status = Some(SubagentStatus::Running);
                        let agent_id = tool_use_result["agentId"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| parse_agent_id(&text));
                        if agent_id.is_some() {
                            *subagent_task_id = agent_id;
                        }
                    }
                    *result = Some(text);
                    *is_error = error;
                    if !patch_hunks.is_empty() {
                        *patch = patch_hunks;
                    }
                    changed = true;
                }
            }
        }
        if changed {
            self.bump_items_rev();
        }
    }

    /// Attach a synthetic `[Image: ...]` note from a tool_result message onto its tool item
    /// instead of emitting a fake `Item::User`.
    fn attach_image_note(&mut self, tool_use_id: Option<&str>, note: String) {
        let target = match tool_use_id {
            Some(tid) => {
                self.ensure_index();
                self.index.tool_idx.get(tid).copied().and_then(|idx| {
                    matches!(self.items.get(idx), Some(Item::Tool { id, .. }) if id == tid)
                        .then_some(idx)
                })
            }
            None => self
                .items
                .iter()
                .rposition(|item| matches!(item, Item::Tool { .. })),
        };
        let mut changed = false;
        if let Some(idx) = target {
            if let Some(Item::Tool { result, .. }) = self.items.get_mut(idx) {
                match result {
                    Some(existing) if !existing.is_empty() => {
                        if existing.starts_with("[image") && existing.ends_with(']') {
                            if existing != &note {
                                *existing = note;
                                changed = true;
                            }
                        } else {
                            existing.push('\n');
                            existing.push_str(&note);
                            changed = true;
                        }
                    }
                    _ => {
                        *result = Some(note);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.bump_items_rev();
        }
    }

    /// The state of the latest question matching `request_id`.
    fn permission_by_request(&mut self, req_id: &str) -> Option<&mut PermissionState> {
        self.ensure_index();
        let &idx = self.index.perm_req_idx.get(req_id)?;
        match self.items.get_mut(idx) {
            Some(Item::Permission {
                request_id, state, ..
            }) if request_id == req_id => Some(state),
            _ => None,
        }
    }

    /// The state of the latest question matching `tool_use_id`.
    fn permission_by_tool(&mut self, tid: &str) -> Option<&mut PermissionState> {
        self.ensure_index();
        let &idx = self.index.perm_tool_idx.get(tid)?;
        match self.items.get_mut(idx) {
            Some(Item::Permission {
                tool_use_id, state, ..
            }) if tool_use_id == tid => Some(state),
            _ => None,
        }
    }
}

/// A tool result's content: a string, or blocks whose text and image parts are joined.
fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("image") => {
                    let media = b["source"]["media_type"].as_str().unwrap_or_default();
                    if media.is_empty() {
                        Some("[image]".to_string())
                    } else {
                        Some(format!("[image: {media}]"))
                    }
                }
                _ => b["text"].as_str().map(str::to_string),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Detect a background subagent launch whose immediate `tool_result` confirms start, not completion.
fn is_async_subagent_launch(tool_use_result: &Value, text: &str) -> bool {
    tool_use_result["isAsync"].as_bool() == Some(true)
        || tool_use_result["status"].as_str() == Some("async_launched")
        || text
            .trim_start()
            .starts_with("Async agent launched successfully")
}

/// Extract `agentId: <token>` from a background agent launch message.
fn parse_agent_id(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("agentId:") {
            let tok = rest
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_end_matches(['.', ',', ';', ')']);
            if !tok.is_empty() {
                return Some(tok.to_string());
            }
        }
    }
    None
}

/// Extract the text inside `<tag>...</tag>` from a `<task-notification>` message.
fn xml_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    let val = text[start..end].trim();
    (!val.is_empty()).then_some(val)
}

/// Map a notification status string to [`SubagentStatus`].
fn parse_subagent_status(raw: &str) -> SubagentStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "failed" | "error" => SubagentStatus::Failed,
        "stopped" | "killed" | "cancelled" | "canceled" | "aborted" => SubagentStatus::Stopped,
        _ => SubagentStatus::Completed,
    }
}

/// Short target argument of a tool call for subagent step summaries.
fn tool_input_summary(input: &Value) -> String {
    ["file_path", "command", "pattern", "url", "description"]
        .iter()
        .find_map(|k| input[k].as_str())
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}

/// Extract `structuredPatch` hunks from a `tool_use_result` / `toolUseResult` object.
fn parse_structured_patch(tur: &Value) -> Option<Vec<PatchHunk>> {
    let arr = tur["structuredPatch"].as_array()?;
    let hunks: Vec<PatchHunk> = arr
        .iter()
        .filter_map(|h| {
            let lines: Vec<String> = h["lines"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if lines.is_empty() {
                return None;
            }
            Some(PatchHunk {
                old_start: h["oldStart"].as_u64().unwrap_or(1) as usize,
                new_start: h["newStart"].as_u64().unwrap_or(1) as usize,
                lines,
            })
        })
        .collect();
    (!hunks.is_empty()).then_some(hunks)
}

/// The `type` of the one line that carries a whole feed (`Stream::snapshot`): the daemon
/// sends it in place of a headless session's raw log when a client attaches.
pub const SNAPSHOT: &str = "protoagent_feed";

/// The `type` of a line the daemon adds for each line a headless agent writes to stderr:
/// the feed shows it as a notice.
pub const STDERR_TYPE: &str = "protoagent_stderr";

/// The output line that carries one stderr line (`STDERR_TYPE`), newline included.
///
/// ```
/// let line = protoagent_core::feed::stderr_line(b"careful\n");
/// assert_eq!(line, "{\"text\":\"careful\",\"type\":\"protoagent_stderr\"}\n");
/// ```
pub fn stderr_line(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let v = serde_json::json!({ "type": STDERR_TYPE, "text": text.trim_end() });
    format!("{v}\n")
}

/// Folds one parsed Claude stream-json event into `feed`.
pub(crate) fn apply_claude(feed: &mut Feed, ev: &Value, line: &str) {
    feed.apply_claude_inner(ev, line);
}

/// The feed fed raw output bytes: whole lines fold in, the line not yet ended waits. The
/// daemon keeps one per headless session and the UI one per pane, so both read the stream
/// the same way.
#[derive(Debug, Default, Clone)]
pub struct Stream {
    pub feed: Feed,
    kind: Option<crate::agent::AgentKind>,
    line: Vec<u8>,
}

impl Stream {
    /// Creates a stream that parses output strictly with `kind`'s backend protocol.
    pub fn for_kind(kind: crate::agent::AgentKind) -> Self {
        Self {
            kind: Some(kind),
            ..Self::default()
        }
    }

    /// Sets the explicit agent dialect used to parse subsequent lines.
    pub fn set_kind(&mut self, kind: crate::agent::AgentKind) {
        self.kind = Some(kind);
    }

    /// The explicit agent dialect configured for this stream, if any.
    pub fn kind(&self) -> Option<crate::agent::AgentKind> {
        self.kind
    }

    /// Whether a partial (newline-unterminated) line is currently buffered.
    pub fn has_partial_line(&self) -> bool {
        !self.line.is_empty()
    }

    /// Monotonic revision of [`Feed::items`] on the underlying feed.
    pub fn items_rev(&self) -> u64 {
        self.feed.items_rev()
    }

    /// Drains per-event cache invalidation signals from the underlying feed.
    pub fn take_invalidation(&mut self) -> (bool, Vec<usize>) {
        self.feed.take_invalidation()
    }

    /// Folds `data` in. Only lines that start as a JSON object are parsed, so a terminal's
    /// output costs a scan for newlines. True when a snapshot line replaced the whole feed.
    pub fn push(&mut self, data: &[u8]) -> bool {
        self.push_with(data, |_| {})
    }

    /// Folds `data` in, passing each parsed non-snapshot JSON event value to `on_event` so
    /// callers (e.g. the daemon's headless reader) do not parse every NDJSON line twice.
    pub fn push_with(&mut self, data: &[u8], mut on_event: impl FnMut(&Value)) -> bool {
        // a terminal line this long is no stream-json event worth keeping in memory
        const MAX_LINE: usize = 64 << 20;
        const SNAPSHOT_PREFIX: &[u8] = br#"{"type":"protoagent_feed""#;
        const SHRINK_THRESHOLD: usize = 256 << 10;
        let mut replaced = false;
        let mut rest = data;
        while let Some(nl) = rest.iter().position(|&b| b == b'\n') {
            self.line.extend_from_slice(&rest[..nl]);
            if self.line.starts_with(SNAPSHOT_PREFIX) {
                if let Ok(snap) = serde_json::from_slice::<Snapshot>(&self.line) {
                    let next_rev = self.feed.items_rev().wrapping_add(1);
                    self.feed = snap.feed;
                    self.feed.index.items_rev = next_rev;
                    replaced = true;
                }
            } else if self.line.first() == Some(&b'{') {
                let line = String::from_utf8_lossy(&self.line);
                if let Ok(ev) = serde_json::from_str::<Value>(&line) {
                    on_event(&ev);
                    if ev.get("proto").and_then(Value::as_str) == Some("acp") {
                        acp::apply(&mut self.feed, &line);
                    } else if let Some(kind) = self.kind {
                        if let Some(hp) = crate::backend::backend(kind).headless() {
                            hp.apply_feed_value(&mut self.feed, &ev, &line);
                        }
                    } else if ev["event"].is_string() {
                        agy::apply(&mut self.feed, &ev, &line);
                    } else {
                        apply_claude(&mut self.feed, &ev, &line);
                    }
                }
            }
            self.line.clear();
            if self.line.capacity() > SHRINK_THRESHOLD {
                self.line.shrink_to(0);
            }
            rest = &rest[nl + 1..];
        }
        if self.line.len() + rest.len() <= MAX_LINE {
            self.line.extend_from_slice(rest);
        } else {
            self.line.clear();
            if self.line.capacity() > SHRINK_THRESHOLD {
                self.line.shrink_to(0);
            }
        }
        replaced
    }

    /// What a fresh `Stream` takes to become this one: the feed as one snapshot line, then
    /// the line not yet ended, which the next output completes. Serializes `&self.feed` directly
    /// without cloning.
    pub fn snapshot(&self) -> Vec<u8> {
        let snap = SnapshotRef {
            r#type: SNAPSHOT,
            feed: &self.feed,
        };
        let mut out = serde_json::to_vec(&snap).unwrap_or_default();
        out.push(b'\n');
        out.extend_from_slice(&self.line);
        out
    }
}

/// Borrowed snapshot line serializer (avoids cloning `Feed`).
#[derive(Serialize)]
struct SnapshotRef<'a> {
    r#type: &'static str,
    feed: &'a Feed,
}

/// The snapshot line; `type` first, so a reader tells it by its prefix.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    r#type: String,
    feed: Feed,
}

impl Feed {
    /// Drops all but the last `n` items: what a long session's newest screens show.
    pub fn keep_last(&mut self, n: usize) {
        let extra = self.items.len().saturating_sub(n);
        if extra == 0 {
            return;
        }
        self.items.drain(..extra);
        self.bump_items_rev();
        let shift = |map: &mut std::collections::HashMap<String, usize>| {
            map.retain(|_, idx| {
                if *idx >= extra {
                    *idx -= extra;
                    true
                } else {
                    false
                }
            });
        };
        if self.index.indexed_len >= extra {
            shift(&mut self.index.tool_idx);
            shift(&mut self.index.perm_req_idx);
            shift(&mut self.index.perm_tool_idx);
            self.index.indexed_len -= extra;
        } else {
            self.index.tool_idx.clear();
            self.index.perm_req_idx.clear();
            self.index.perm_tool_idx.clear();
            self.index.indexed_len = 0;
        }
    }
}

/// What a file tool changes, as diff lines (`'-'` removed, `'+'` added, `' '` kept), dispatched
/// on normalized [`ToolKind`]: `Edit` shows each `(old_string, new_string)` edit pair (from
/// `input["edits"]` when present, else `input`), `Write` shows its whole `content` as added.
pub fn diff_lines_for(kind: ToolKind, input: &Value) -> Vec<(char, String)> {
    fn pair(e: &Value) -> (&str, &str) {
        (
            e["old_string"].as_str().unwrap_or_default(),
            e["new_string"].as_str().unwrap_or_default(),
        )
    }
    let mut out = Vec::new();
    match kind {
        ToolKind::Edit => {
            if let Some(arr) = input["edits"].as_array() {
                for e in arr {
                    let (old, new) = pair(e);
                    out.extend(line_diff(old, new));
                }
            } else {
                let (old, new) = pair(input);
                out.extend(line_diff(old, new));
            }
        }
        ToolKind::Write => {
            let new = input["content"].as_str().unwrap_or_default();
            out.extend(line_diff("", new));
        }
        ToolKind::Read
        | ToolKind::Search
        | ToolKind::Shell
        | ToolKind::Subagent
        | ToolKind::Ask
        | ToolKind::Plan
        | ToolKind::Fetch
        | ToolKind::Other => {}
    }
    out
}

/// What a file tool changes, resolving [`ToolKind`] from the raw tool name.
pub fn diff_lines(tool: &str, input: &Value) -> Vec<(char, String)> {
    diff_lines_for(ToolKind::from_tool_name(tool), input)
}

/// A line diff of `old` against `new`: the shared head and tail are kept as is, the middle
/// is aligned by its longest common subsequence of lines.
fn line_diff(old: &str, new: &str) -> Vec<(char, String)> {
    // the LCS table is a × b u32 cells (2 MiB cap); past this a changed block shows as removed then added
    const MAX_CELLS: usize = 500_000;
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = (a[head..].iter().rev())
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let line = |c: char, l: &&str| (c, l.to_string());
    let mut out: Vec<(char, String)> = a[..head].iter().map(|l| line(' ', l)).collect();
    if am.len() * bm.len() > MAX_CELLS {
        out.extend(am.iter().map(|l| line('-', l)));
        out.extend(bm.iter().map(|l| line('+', l)));
    } else {
        // lcs[i][j]: the LCS length of am[i..] and bm[j..]
        let w = bm.len() + 1;
        let mut lcs = vec![0u32; (am.len() + 1) * w];
        for i in (0..am.len()).rev() {
            for j in (0..bm.len()).rev() {
                lcs[i * w + j] = if am[i] == bm[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < am.len() || j < bm.len() {
            if i < am.len() && j < bm.len() && am[i] == bm[j] {
                out.push(line(' ', &am[i]));
                (i, j) = (i + 1, j + 1);
            } else if i < am.len() && (j == bm.len() || lcs[(i + 1) * w + j] >= lcs[i * w + j + 1])
            {
                // removals before additions, as unified diffs show them
                out.push(line('-', &am[i]));
                i += 1;
            } else {
                out.push(line('+', &bm[j]));
                j += 1;
            }
        }
    }
    out.extend(a[a.len() - tail..].iter().map(|l| line(' ', l)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_tools_give_diff_lines() {
        let edit = serde_json::json!({"old_string": "a\nb", "new_string": "c"});
        assert_eq!(
            diff_lines("Edit", &edit),
            [('-', "a".into()), ('-', "b".into()), ('+', "c".into())]
        );
        let multi = serde_json::json!({"edits": [edit, {"old_string": "x", "new_string": "y"}]});
        assert_eq!(diff_lines("MultiEdit", &multi).len(), 5);
        let write = serde_json::json!({"content": "hi\n"});
        assert_eq!(diff_lines("Write", &write), [('+', "hi".into())]);
        assert!(diff_lines("Bash", &serde_json::json!({"command": "ls"})).is_empty());
    }

    /// Unchanged lines inside an edit stay unchanged; only the changed ones are -/+.
    #[test]
    fn an_edit_diffs_line_by_line() {
        let l = |c: char, s: &str| (c, s.to_string());
        assert_eq!(
            line_diff(
                "fn a() {\n    x();\n    y();\n}",
                "fn a() {\n    x();\n    z();\n    y();\n}"
            ),
            [
                l(' ', "fn a() {"),
                l(' ', "    x();"),
                l('+', "    z();"),
                l(' ', "    y();"),
                l(' ', "}")
            ]
        );
        assert_eq!(
            line_diff("a\nb\nc", "a\nc"),
            [l(' ', "a"), l('-', "b"), l(' ', "c")]
        );
        assert_eq!(
            line_diff("a\nb", "c\nd"),
            [l('-', "a"), l('-', "b"), l('+', "c"), l('+', "d")]
        );
        assert_eq!(line_diff("", "x"), [l('+', "x")]);
        // Above MAX_CELLS (500_000), fall back to removed then added without allocating the LCS table.
        let old_big = (0..750)
            .map(|i| format!("old-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let new_big = (0..750)
            .map(|i| format!("new-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let diff_big = line_diff(&old_big, &new_big);
        assert_eq!(diff_big.len(), 1500);
        assert!(diff_big[..750].iter().all(|(c, _)| *c == '-'));
        assert!(diff_big[750..].iter().all(|(c, _)| *c == '+'));
    }

    /// Compaction, API retries and the agent's stderr lines (as the daemon adds them).
    #[test]
    fn compaction_and_retries_are_notices() {
        let warn = stderr_line(b"Ignoring 1 permissions.allow entry\n");
        let f = Feed::from_lines([
            warn.trim_end(),
            r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":500,"error_status":529,"error":"overloaded"}"#,
            r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"retry_delay_ms":1200,"error_status":529,"error":"overloaded"}"#,
            r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":167000,"post_tokens":12000}}"#,
        ]);
        assert_eq!(
            f.items,
            [
                Item::Notice {
                    text: "Ignoring 1 permissions.allow entry".into()
                },
                Item::Notice {
                    text: "API error (overloaded 529), retry 2/10 in 2s".into()
                },
                Item::Notice {
                    text: "context compacted (auto): 167k → 12k tokens".into()
                },
            ]
        );
    }

    /// The CLI's replies to our control requests, success and error (shapes as sent by
    /// claude for `interrupt`).
    #[test]
    fn control_replies_carry_their_result() {
        let ok = serde_json::json!({"type": "control_response", "response":
            {"subtype": "success", "request_id": "pa-1", "response": {"model": "x"}}});
        assert_eq!(
            control(&ok),
            Some(Control::Reply {
                request_id: "pa-1".into(),
                result: Ok(serde_json::json!({"model": "x"})),
            })
        );
        let bad = serde_json::json!({"type": "control_response", "response":
            {"subtype": "error", "request_id": "pa-2", "error": "no such model"}});
        assert_eq!(
            control(&bad),
            Some(Control::Reply {
                request_id: "pa-2".into(),
                result: Err("no such model".into()),
            })
        );
    }

    #[test]
    fn init_captures_slash_commands_skills_and_cwd() {
        let f = Feed::from_lines([
            r#"{"type":"system","subtype":"init","cwd":"/work/app","model":"claude-sonnet-5-5","permissionMode":"default","slash_commands":["/compact","review"],"skills":["review","design"]}"#,
        ]);
        assert_eq!(f.cwd, "/work/app");
        assert_eq!(f.slash_commands, ["compact", "review", "design"]);
    }

    #[test]
    fn tool_result_attaches_structured_patch_hunks() {
        let f = Feed::from_lines([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/a.rs","old_string":"a","new_string":"b"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]},"tool_use_result":{"structuredPatch":[{"oldStart":42,"newStart":42,"lines":[" ctx","-a","+b"]}]}}"#,
        ]);
        let Item::Tool { patch, .. } = &f.items[0] else {
            panic!("expected tool item");
        };
        assert_eq!(
            patch,
            &[PatchHunk {
                old_start: 42,
                new_start: 42,
                lines: vec![" ctx".into(), "-a".into(), "+b".into()],
            }]
        );
    }

    #[test]
    fn tracks_live_streaming_phase_and_resets_on_text_or_result() {
        let mut f = Feed::default();
        f.apply(r#"{"type":"system","subtype":"status","status":"requesting"}"#);
        assert_eq!(f.live, LivePhase::Requesting);
        f.apply(r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_start","content_block":{"type":"thinking"}}}"#);
        assert_eq!(f.live, LivePhase::Thinking { tokens: 0 });
        f.apply(r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"thinking_delta","estimated_tokens":1250}}}"#);
        assert_eq!(f.live, LivePhase::Thinking { tokens: 1250 });
        f.apply(r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Edit"}}}"#);
        assert_eq!(
            f.live,
            LivePhase::ToolInput {
                name: "Edit".into()
            }
        );
        f.apply(r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Done"}}}"#);
        assert_eq!(f.live, LivePhase::Idle);
    }

    #[test]
    fn subagent_tool_calls_aggregate_onto_parent_tool() {
        let f = Feed::from_lines([
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"ag1","name":"Agent","input":{"description":"Check theme tokens"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"sub1","name":"Grep","input":{"pattern":"SYN_"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"ag1","message":{"content":[{"type":"tool_use","id":"sub2","name":"Read","input":{"file_path":"crates/ui/src/theme.rs"}}]}}"#,
        ]);
        assert_eq!(f.items.len(), 1);
        let Item::Tool { substeps, .. } = &f.items[0] else {
            panic!("expected parent Agent tool");
        };
        assert_eq!(
            substeps,
            &[
                SubStep {
                    name: "Grep".into(),
                    summary: "SYN_".into()
                },
                SubStep {
                    name: "Read".into(),
                    summary: "crates/ui/src/theme.rs".into()
                },
            ]
        );
    }

    #[test]
    fn init_mcp_servers_and_prompt_suggestions_are_tracked() {
        let mut f = Feed::from_lines([
            r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","mcp_servers":[{"name":"github","status":"connected"},{"name":"linear","status":"failed"}]}"#,
            r#"{"type":"prompt_suggestion","suggestion":"Run cargo test next"}"#,
        ]);
        assert_eq!(
            f.mcp_servers,
            vec![
                McpServer {
                    name: "github".into(),
                    status: "connected".into(),
                },
                McpServer {
                    name: "linear".into(),
                    status: "failed".into(),
                },
            ]
        );
        assert_eq!(f.prompt_suggestion.as_deref(), Some("Run cargo test next"));
        f.apply(r#"{"type":"user","uuid":"u2","message":{"role":"user","content":"Run cargo test next"}}"#);
        assert_eq!(f.prompt_suggestion, None);
    }

    #[test]
    fn image_tool_result_and_synthetic_note_stay_on_tool() {
        let f = Feed::from_lines([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/tmp/shot.png"}}]}}"#,
            r#"{"type":"user","uuid":"u-img","message":{"content":[{"type":"tool_result","tool_use_id":"r1","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBOR"}}]},{"type":"text","text":"[Image: original 2880x1800, displayed at 2000x1250.]"}]}}"#,
        ]);
        assert_eq!(
            f.items.len(),
            1,
            "synthetic [Image: ...] must not create Item::User"
        );
        let Item::Tool {
            result, is_error, ..
        } = &f.items[0]
        else {
            panic!("expected Tool");
        };
        assert!(!is_error);
        assert_eq!(
            result.as_deref(),
            Some("[Image: original 2880x1800, displayed at 2000x1250.]")
        );
    }

    #[test]
    fn image_tool_result_without_note_keeps_media_type() {
        let f = Feed::from_lines([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"r2","name":"Read","input":{"file_path":"/tmp/shot.png"}}]}}"#,
            r#"{"type":"user","uuid":"u-img2","message":{"content":[{"type":"tool_result","tool_use_id":"r2","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBOR"}}]}]}}"#,
        ]);
        assert_eq!(f.items.len(), 1);
        let Item::Tool { result, .. } = &f.items[0] else {
            panic!("expected Tool");
        };
        assert_eq!(result.as_deref(), Some("[image: image/png]"));
    }

    #[test]
    fn claude_tools_and_permissions_populate_tool_kind_and_backcompat() {
        let cases = [
            ("Edit", ToolKind::Edit),
            ("Write", ToolKind::Write),
            ("Bash", ToolKind::Shell),
            ("Read", ToolKind::Read),
            ("Grep", ToolKind::Search),
            ("Glob", ToolKind::Search),
            ("Agent", ToolKind::Subagent),
            ("Task", ToolKind::Subagent),
            ("AskUserQuestion", ToolKind::Ask),
            ("ExitPlanMode", ToolKind::Plan),
            ("WebFetch", ToolKind::Fetch),
            ("CustomTool", ToolKind::Other),
        ];
        for (idx, (name, expected)) in cases.iter().enumerate() {
            let line = serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{ "type": "tool_use", "id": format!("t{idx}"), "name": name, "input": {} }]
                }
            })
            .to_string();
            let f = Feed::from_lines([line.as_str()]);
            let Item::Tool { kind, .. } = &f.items[0] else {
                panic!("expected Tool for {name}");
            };
            assert_eq!(*kind, *expected, "Claude tool {name}");
        }

        let perm_line = serde_json::json!({
            "type": "control_request",
            "request_id": "p1",
            "request": { "subtype": "can_use_tool", "tool_name": "ExitPlanMode", "tool_use_id": "u1", "input": {} }
        })
        .to_string();
        let fp = Feed::from_lines([perm_line.as_str()]);
        let Item::Permission { kind, .. } = &fp.items[0] else {
            panic!("expected Permission");
        };
        assert_eq!(*kind, ToolKind::Plan);

        // Older snapshot JSON without `kind` deserializes to ToolKind::Other and resolves via raw name.
        let legacy: Item = serde_json::from_str(
            r#"{"Tool":{"id":"x","name":"Bash","input":{"command":"ls"},"result":null,"is_error":false}}"#,
        )
        .unwrap();
        let Item::Tool { name, kind, .. } = legacy else {
            panic!("expected legacy Tool");
        };
        assert_eq!(kind, ToolKind::Other);
        assert_eq!(kind.resolve(&name), ToolKind::Shell);
    }

    #[test]
    fn feed_index_stays_accurate_across_keep_last_and_serde_roundtrip() {
        let mut feed = Feed::from_lines([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"old","name":"Bash","input":{"command":"echo 1"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"keep","name":"Bash","input":{"command":"echo 2"}}]}}"#,
            r#"{"type":"control_request","request_id":"req-keep","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"keep","input":{}}}"#,
        ]);
        // Trim drops "old" and shifts "keep" & "req-keep" indices down by 1.
        feed.keep_last(2);
        assert_eq!(feed.items.len(), 2);

        // Round-trip through serde drops the skipped index; next apply rebuilds it.
        let wire = serde_json::to_string(&feed).unwrap();
        let mut roundtripped: Feed = serde_json::from_str(&wire).unwrap();
        roundtripped.apply(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"keep","content":"done"}]}}"#,
        );
        roundtripped.apply(
            r#"{"type":"assistant","parent_tool_use_id":"keep","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.rs"}}]}}"#,
        );
        let Item::Tool {
            result, substeps, ..
        } = &roundtripped.items[0]
        else {
            panic!("expected Tool at index 0");
        };
        assert_eq!(result.as_deref(), Some("done"));
        assert_eq!(substeps.len(), 1);
        let Item::Permission { state, .. } = &roundtripped.items[1] else {
            panic!("expected Permission at index 1");
        };
        assert_eq!(*state, PermissionState::Resolved);

        // Control::Cancel resolves by request_id via index.
        roundtripped.apply(
            r#"{"type":"control_request","request_id":"req-cancel","request":{"subtype":"can_use_tool","tool_name":"Edit","tool_use_id":"e1","input":{}}}"#,
        );
        roundtripped.apply(r#"{"type":"control_cancel_request","request_id":"req-cancel"}"#);
        let Item::Permission { state, .. } = roundtripped.items.last().unwrap() else {
            panic!("expected cancelled Permission");
        };
        assert_eq!(*state, PermissionState::Cancelled);
    }

    #[test]
    fn stream_line_shrinks_after_large_line_and_snapshot_prefix_matches() {
        let expected_prefix = format!(r#"{{"type":"{SNAPSHOT}""#);
        let mut stream = Stream::for_kind(crate::agent::AgentKind::Claude);
        let snap = stream.snapshot();
        assert!(snap.starts_with(expected_prefix.as_bytes()));

        let big = vec![b'x'; 512 << 10];
        assert!(!stream.push(&big));
        assert!(stream.line.capacity() >= 512 << 10);
        assert!(!stream.push(b"\n"));
        assert!(
            stream.line.capacity() <= 256 << 10,
            "stream line stayed large: {}",
            stream.line.capacity()
        );
    }

    #[test]
    fn format_and_extract_attached_lines_roundtrip() {
        let img_line = format_attached_line(
            "/tmp/protoagent-paste/paste-1-0-shot.png",
            "shot (final, v2).png",
            42 * 1024,
            true,
        );
        let file_line = format_attached_line(
            "/tmp/protoagent-paste/paste-1-1-report.pdf",
            "report.pdf",
            1_572_864,
            false,
        );
        let raw = format!("{img_line}\n{file_line}\nplease inspect");
        let (clean, atts) = extract_attached_lines(&raw);
        assert_eq!(clean, "please inspect");
        assert_eq!(
            atts,
            vec![
                UserAttachment {
                    label: "shot (final, v2).png".into(),
                    size_bytes: 42 * 1024,
                    is_image: true,
                },
                UserAttachment {
                    label: "report.pdf".into(),
                    size_bytes: 1_572_864,
                    is_image: false,
                },
            ]
        );

        let bytes_only = format_attached_line("/tmp/a.txt", "a.txt", 512, false);
        let (c2, a2) = extract_attached_lines(&bytes_only);
        assert_eq!(c2, "");
        assert_eq!(a2[0].size_bytes, 512);
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(42 * 1024), "42 KB");
        assert_eq!(format_byte_size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(format_byte_size(1_572_864), "1.5 MB");
        assert_eq!(parse_byte_size("1e30 MB"), None);
    }

    #[test]
    fn claude_user_message_with_inline_image_emits_user_attachment() {
        let mut feed = Feed::default();
        feed.apply(
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8="}},{"type":"text","text":"check this"}]}}"#,
        );
        feed.apply(
            r#"{"type":"user","uuid":"u2","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/webp","data":"AQID"}}]}}"#,
        );
        assert_eq!(
            feed.items,
            vec![
                Item::User {
                    text: "check this".into(),
                    uuid: "u1".into(),
                    attachments: vec![UserAttachment {
                        label: "PNG image".into(),
                        size_bytes: 5,
                        is_image: true,
                    }],
                },
                Item::User {
                    text: String::new(),
                    uuid: "u2".into(),
                    attachments: vec![UserAttachment {
                        label: "WebP image".into(),
                        size_bytes: 3,
                        is_image: true,
                    }],
                },
            ]
        );
    }

    #[test]
    fn agy_user_message_extracts_attached_files_into_item_attachments() {
        let mut feed = Feed::default();
        let line = serde_json::json!({
            "event": "user",
            "message": {
                "content": format!(
                    "{}\n{}\nexplain both",
                    format_attached_line("/tmp/p/paste-1.png", "paste-1.png", 1024, true),
                    format_attached_line("/tmp/p/paste-2-notes.md", "notes.md", 256, false),
                )
            }
        });
        feed.apply(&line.to_string());
        assert_eq!(
            feed.items,
            vec![Item::User {
                text: "explain both".into(),
                uuid: String::new(),
                attachments: vec![
                    UserAttachment {
                        label: "paste-1.png".into(),
                        size_bytes: 1024,
                        is_image: true,
                    },
                    UserAttachment {
                        label: "notes.md".into(),
                        size_bytes: 256,
                        is_image: false,
                    },
                ],
            }]
        );
    }

    #[test]
    fn items_rev_ignores_streaming_deltas_and_tracks_pushes_and_in_place_updates() {
        let mut feed = Feed::default();
        assert_eq!(feed.items_rev(), 0);

        // Streaming-only deltas and status events must not bump items_rev.
        feed.apply(
            &serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": "hello " }
                }
            })
            .to_string(),
        );
        feed.apply(
            &serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "thinking_delta", "thinking": "pondering" }
                }
            })
            .to_string(),
        );
        feed.apply(
            &serde_json::json!({ "type": "system", "subtype": "status", "status": "requesting" })
                .to_string(),
        );
        assert_eq!(feed.items_rev(), 0);

        // Adding a tool call bumps items_rev.
        feed.apply(
            &serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "t1",
                        "name": "Bash",
                        "input": { "command": "echo hi" }
                    }]
                }
            })
            .to_string(),
        );
        let rev_after_tool = feed.items_rev();
        assert!(rev_after_tool > 0);

        // In-place tool result resolution bumps items_rev.
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "t1",
                        "content": "hi"
                    }]
                }
            })
            .to_string(),
        );
        let rev_after_result = feed.items_rev();
        assert!(rev_after_result > rev_after_tool);

        // Substep appended in place bumps items_rev.
        feed.apply(
            &serde_json::json!({
                "type": "assistant",
                "parent_tool_use_id": "t1",
                "message": {
                    "content": [{
                        "type": "tool_use",
                        "id": "sub1",
                        "name": "Read",
                        "input": { "file_path": "a.rs" }
                    }]
                }
            })
            .to_string(),
        );
        let rev_after_substep = feed.items_rev();
        assert!(rev_after_substep > rev_after_result);

        // Permission creation and cancel in place both bump items_rev.
        feed.apply(
            &serde_json::json!({
                "type": "control_request",
                "request_id": "r1",
                "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {} }
            })
            .to_string(),
        );
        let rev_after_perm = feed.items_rev();
        assert!(rev_after_perm > rev_after_substep);

        feed.apply(
            &serde_json::json!({
                "type": "control_cancel_request",
                "request_id": "r1"
            })
            .to_string(),
        );
        let rev_after_cancel = feed.items_rev();
        assert!(rev_after_cancel > rev_after_perm);

        // keep_last draining bumps items_rev.
        feed.keep_last(1);
        assert!(feed.items_rev() > rev_after_cancel);

        // Snapshot replacement via Stream advances items_rev monotonically.
        let mut stream = Stream::default();
        stream.push(
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "message": { "content": [{ "type": "text", "text": "one" }] }
                })
            )
            .as_bytes(),
        );
        let before_snap = stream.items_rev();
        let snap_bytes = stream.snapshot();
        assert!(stream.push(&snap_bytes));
        assert!(stream.items_rev() > before_snap);
    }

    #[test]
    fn unwraps_claude_command_xml_in_user_events() {
        let mut feed = Feed::default();
        let envelope = "<command-message>pr-merger</command-message>\n<command-name>/pr-merger</command-name>\n<command-args>слей все открытые пр</command-args>";

        // String content form
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "uuid": "u1",
                "message": { "content": envelope }
            })
            .to_string(),
        );
        // Array content form
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "uuid": "u2",
                "message": { "content": [{ "type": "text", "text": envelope }] }
            })
            .to_string(),
        );
        // Without <command-args>
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "uuid": "u3",
                "message": { "content": "<command-name>/effort</command-name>" }
            })
            .to_string(),
        );
        // Empty <command-name> is left untouched
        let empty = "<command-name></command-name>";
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "uuid": "u4",
                "message": { "content": empty }
            })
            .to_string(),
        );
        // Plain prose mentioning <command-name> is untouched
        let prose = "why did it print <command-name>/pr-merger</command-name>?";
        feed.apply(
            &serde_json::json!({
                "type": "user",
                "uuid": "u5",
                "message": { "content": prose }
            })
            .to_string(),
        );

        let texts: Vec<&str> = feed
            .items
            .iter()
            .filter_map(|i| match i {
                Item::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                "/pr-merger слей все открытые пр",
                "/pr-merger слей все открытые пр",
                "/effort",
                empty,
                prose,
            ]
        );
    }

    #[test]
    fn background_subagent_launch_progress_and_notifications() {
        let mut f = Feed::from_lines([
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"bg1","name":"Agent","input":{"description":"Fix parallel","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"bg1","type":"tool_result","content":"Async agent launched successfully.\nagentId: a7f2c1","is_error":false}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"a7f2c1"}}"#,
            r#"{"type":"system","subtype":"task_progress","task_id":"a7f2c1","last_tool_name":"Read","description":"crates/daemon/src/pipeline.rs"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"bg2","name":"Agent","input":{"description":"Check CI","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"bg2","type":"tool_result","content":"Async agent launched successfully.\nagentId: b9e3d4","is_error":false}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"sh1","name":"Bash","input":{"command":"sleep 10","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"sh1","type":"tool_result","content":"Command running in background","is_error":false}]}}"#,
        ]);

        // bg1 stays Running even after its immediate async launch tool_result.
        let Item::Tool {
            subagent_status,
            subagent_task_id,
            substeps,
            ..
        } = &f.items[0]
        else {
            panic!("expected bg1 tool");
        };
        assert_eq!(*subagent_status, Some(SubagentStatus::Running));
        assert_eq!(subagent_task_id.as_deref(), Some("a7f2c1"));
        assert_eq!(substeps.len(), 1);
        assert_eq!(substeps[0].name, "Read");
        assert_eq!(substeps[0].summary, "crates/daemon/src/pipeline.rs");

        // bg2 detected via fallback text + agentId parsing.
        let Item::Tool {
            subagent_status,
            subagent_task_id,
            ..
        } = &f.items[1]
        else {
            panic!("expected bg2 tool");
        };
        assert_eq!(*subagent_status, Some(SubagentStatus::Running));
        assert_eq!(subagent_task_id.as_deref(), Some("b9e3d4"));

        // Non-subagent Bash stays untouched by task_notification.
        f.apply(r#"{"type":"system","subtype":"task_notification","tool_use_id":"sh1","status":"completed"}"#);
        let Item::Tool {
            subagent_status, ..
        } = &f.items[2]
        else {
            panic!("expected sh1 tool");
        };
        assert_eq!(*subagent_status, None);

        // system/task_notification matches bg1 by task_id and marks it Completed.
        f.apply(r#"{"type":"system","subtype":"task_notification","task_id":"a7f2c1","status":"completed"}"#);
        let Item::Tool {
            subagent_status,
            is_error,
            ..
        } = &f.items[0]
        else {
            panic!("expected bg1 tool");
        };
        assert_eq!(*subagent_status, Some(SubagentStatus::Completed));
        assert!(!is_error);

        // <task-notification> user message matches bg2 by <tool-use-id> and marks it Failed.
        f.apply(
            r#"{"type":"user","uuid":"n1","message":{"role":"user","content":"<task-notification>\n<tool-use-id>bg2</tool-use-id>\n<status>failed</status>\n</task-notification>"}}"#,
        );
        let Item::Tool {
            subagent_status,
            is_error,
            ..
        } = &f.items[1]
        else {
            panic!("expected bg2 tool");
        };
        assert_eq!(*subagent_status, Some(SubagentStatus::Failed));
        assert!(*is_error);
    }

    #[test]
    fn subagents_cut_off_by_init_resume_become_stopped() {
        let mut f = Feed::from_lines([
            r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"s_none","name":"Agent","input":{"description":"Killed midway"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"s_bg","name":"Agent","input":{"description":"Background running","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"s_bg","type":"tool_result","content":"Async agent launched successfully.\nagentId: bg9","is_error":false}]},"tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"bg9"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"s_done","name":"Agent","input":{"description":"Finished before crash"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"s_done","type":"tool_result","content":"ok","is_error":false}]}}"#,
        ]);

        // Session resumes with a new system/init event.
        f.apply(r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5"}"#);

        let status = |id: &str| {
            f.items.iter().find_map(|it| match it {
                Item::Tool {
                    id: tid,
                    subagent_status,
                    ..
                } if tid == id => Some(*subagent_status),
                _ => None,
            })
        };
        assert_eq!(status("s_none"), Some(Some(SubagentStatus::Stopped)));
        assert_eq!(status("s_bg"), Some(Some(SubagentStatus::Stopped)));
        assert_eq!(status("s_done"), Some(None));
    }
}
