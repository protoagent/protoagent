//! Per-agent PTY [`HookAdapter`] implementations, strict allowlist payload parsing,
//! fail-safe config rendering, and secret redaction for hook logs and turn messages.
//!
//! Supported native hook adapters: Claude Code, OpenAI Codex CLI (14-event TOML hook engine
//! alongside legacy `notify`), Gemini CLI (11 events), Qwen Code (23 Claude-compatible events
//! with `agent_id`), Kimi Code CLI (20 TOML events), Cursor CLI (21 events), and Mistral Vibe
//! (9 `hooks.toml` events). Cline `--hooks-dir` / `CLINE_HOOKS_DIR` is intentionally skipped
//! because upstream Cline `3.0.77` never reads `CLINE_HOOKS_DIR`.

use super::HookAdapter;
use regex::Captures;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Maximum raw hook payload size scanned for JSON redaction (64 KiB).
const MAX_REDACT_LOG_BYTES: usize = 64 * 1024;

/// Maximum accepted length for a hook-reported session ID.
const MAX_HOOK_SESSION_ID_LEN: usize = 256;

/// Maximum total bytes scanned across embedded JSON candidate blocks per message string.
const MAX_EMBEDDED_JSON_SCAN_BYTES: usize = 256 * 1024;

/// Maximum recursion depth for embedded JSON inside string values.
const MAX_EMBEDDED_JSON_DEPTH: u8 = 8;

/// Separator- and case-normalized substrings identifying secret JSON keys and `{name|key, value}` pairs.
const SECRET_KEYS_NORM: &[&str] = &[
    "token",
    "secret",
    "apikey",
    "authorization",
    "bearer",
    "cookie",
    "answers",
    "password",
    "passwd",
    "privatekey",
    "credential",
    "xauth",
    "accesskey",
    "oauth",
    "authcode",
    "authkey",
    "authheader",
];

/// Lowercase non-secret token-count/limit keys that should not be redacted in prose.
const NON_SECRET_TOKEN_COUNT_KEYS: &[&str] = &[
    "max_tokens",
    "max_output_tokens",
    "max_input_tokens",
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "cache_tokens",
    "total_tokens",
    "context_tokens",
    "reasoning_tokens",
    "token_count",
    "token_limit",
    "token_budget",
    "num_tokens",
];

/// Plain English stopwords that follow `Bearer` in prose (e.g. "Authorization: Bearer on all routes?").
const BEARER_PROSE_STOPWORDS: &[&str] = &[
    "on", "for", "with", "from", "into", "that", "this", "token", "tokens", "auth", "header",
    "headers", "scheme", "mode", "flow", "only", "all", "route", "routes", "check", "checks",
    "support", "format", "value", "string", "prefix", "type", "option", "flag",
];

/// Plain English prose words that follow CLI flag names in questions (e.g. "add the --password flag?").
const FLAG_PROSE_STOPWORDS: &[&str] = &[
    "flag",
    "flags",
    "option",
    "options",
    "arg",
    "args",
    "argument",
    "arguments",
    "param",
    "params",
    "parameter",
    "parameters",
    "field",
    "fields",
    "setting",
    "settings",
    "mode",
    "modes",
    "support",
    "handling",
    "check",
    "checks",
    "header",
    "headers",
    "instead",
    "here",
    "too",
    "either",
    "please",
    "now",
    "first",
    "before",
    "after",
    "when",
    "where",
    "with",
    "without",
    "from",
    "into",
    "onto",
    "about",
    "over",
    "under",
    "and",
    "or",
    "but",
    "to",
    "for",
    "in",
    "on",
    "of",
    "as",
    "is",
    "are",
    "was",
    "be",
    "by",
    "at",
];

/// Allowlisted "answer me" notification types (excludes `idle_prompt`, `auth_success`, etc.).
const ANSWER_ME_NOTIFICATION_TYPES: &[&str] = &[
    "permission_prompt",
    "worker_permission_prompt",
    "elicitation_dialog",
    "elicitation_url_dialog",
    "agent_needs_input",
];

/// Regex-style matcher string for [`ANSWER_ME_NOTIFICATION_TYPES`].
const ANSWER_ME_NOTIFICATION_MATCHER: &str =
    "permission_prompt|worker_permission_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input";

/// On-disk configuration format consumed by an agent's native hook engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookConfigFormat {
    Json,
    Toml,
}

impl HookConfigFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Toml => "toml",
        }
    }
}

/// How an agent interprets non-zero exit codes or failures from a command hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookExitPolicy {
    /// Exit code `2` blocks; other non-zero exit codes fail open (unless overridden per hook).
    Exit2Blocks,
    /// Plain-text fallback treats exit codes other than `0` and `1` (including `2`/`127`) as deny.
    NonZeroExceptOneDenies,
    /// No exit-code-2 convention; `strict = true` controls fail-closed behavior per hook.
    StrictBoolFailClosed,
    /// Controlled per handler via `onFailure = "continue" | "block"`.
    OnFailurePolicy,
}

impl HookExitPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exit2Blocks => "exit-2-blocks",
            Self::NonZeroExceptOneDenies => "non-zero-except-1-denies",
            Self::StrictBoolFailClosed => "strict-bool-fail-closed",
            Self::OnFailurePolicy => "on-failure-policy",
        }
    }
}

/// Who a hook event speaks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAsker {
    /// The main agent thread/session (its prompt ends with its turn).
    Main,
    /// A subagent, teammate, or child session identified by `id` (empty if unnamed).
    Agent(String),
}

/// Turn-lifecycle signal derived from a validated agent hook payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookSignal {
    Prompt { asker: HookAsker, message: String },
    Denied { asker: HookAsker },
    AgentDone { agent_id: String },
    TurnEnd { message: String },
    Submit,
}

/// Parsed, allowlist-validated, and secret-redacted representation of one agent hook payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHook {
    pub source: &'static str,
    pub event_name: String,
    pub session_id: Option<String>,
    pub signal: Option<HookSignal>,
}

/// Static Claude Code hook adapter (`{hooks}` CLI injection via `--settings`).
pub static CLAUDE_HOOKS: ClaudeHooks = ClaudeHooks;
/// Static OpenAI Codex CLI hook adapter (14-event TOML engine + legacy `{codex_hooks}` `notify`).
pub static CODEX_HOOKS: CodexHooks = CodexHooks;
/// Static Gemini CLI hook adapter (`.gemini/settings.json`, 11 events).
pub static GEMINI_HOOKS: GeminiHooks = GeminiHooks;
/// Static Qwen Code hook adapter (`.qwen/settings.json`, 23 Claude-compatible events).
pub static QWEN_HOOKS: QwenHooks = QwenHooks;
/// Static Kimi Code CLI hook adapter (`~/.kimi-code/config.toml`, 20 TOML events).
pub static KIMI_HOOKS: KimiHooks = KimiHooks;
/// Static Cursor CLI hook adapter (`.cursor/hooks.json`, 21 events).
pub static CURSOR_HOOKS: CursorHooks = CursorHooks;
/// Static Mistral Vibe hook adapter (`hooks.toml`, 9 events).
pub static VIBE_HOOKS: VibeHooks = VibeHooks;

const CLAUDE_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "PermissionRequest",
    "PermissionDenied",
    "Notification",
    "UserPromptSubmit",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
];

const GEMINI_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "BeforeAgent",
    "AfterAgent",
    "BeforeModel",
    "AfterModel",
    "BeforeToolSelection",
    "BeforeTool",
    "AfterTool",
    "PreCompress",
    "Notification",
];

const QWEN_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "SessionStart",
    "SessionEnd",
    "SessionDelete",
    "MessageDisplay",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "Notification",
    "PermissionRequest",
    "PermissionDenied",
    "TodoCreated",
    "TodoCompleted",
    "InstructionsLoaded",
    "FileChanged",
];

const KIMI_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionResult",
    "UserPromptSubmit",
    "UserPromptQueued",
    "TurnStarted",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionStart",
    "SessionEnd",
    "SessionHeartbeat",
    "SubagentStart",
    "SubagentStop",
    "TaskStarted",
    "PreCompact",
    "PostCompact",
    "Notification",
];

const CURSOR_EVENTS: &[&str] = &[
    "beforeShellExecution",
    "beforeMCPExecution",
    "afterShellExecution",
    "afterMCPExecution",
    "beforeReadFile",
    "afterFileEdit",
    "beforeTabFileRead",
    "afterTabFileEdit",
    "stop",
    "beforeSubmitPrompt",
    "afterAgentResponse",
    "afterAgentThought",
    "sessionStart",
    "sessionEnd",
    "preCompact",
    "subagentStart",
    "subagentStop",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "workspaceOpen",
];

const VIBE_EVENTS: &[&str] = &[
    "pre_tool",
    "post_tool",
    "pre_agent",
    "pre_llm",
    "post_llm",
    "post_agent",
    "notification",
    "session_start",
    "session_end",
];

const CODEX_EVENTS: &[&str] = &[
    "preModelRequest",
    "postModelRequest",
    "preToolUse",
    "permissionRequest",
    "postToolUse",
    "preCompact",
    "postCompact",
    "sessionStart",
    "sessionEnd",
    "userPromptSubmit",
    "subagentStart",
    "subagentStop",
    "stop",
    "interrupt",
];

/// Returns all registered PTY [`HookAdapter`] implementations (Cline intentionally omitted).
pub fn all_hook_adapters() -> &'static [&'static dyn HookAdapter] {
    static ALL: [&dyn HookAdapter; 7] = [
        &CLAUDE_HOOKS,
        &CODEX_HOOKS,
        &GEMINI_HOOKS,
        &QWEN_HOOKS,
        &KIMI_HOOKS,
        &CURSOR_HOOKS,
        &VIBE_HOOKS,
    ];
    &ALL
}

fn matches_profile_prefix(profile_name: &str, prefix: &str) -> bool {
    let lower = profile_name.trim().to_ascii_lowercase();
    lower == prefix
        || lower
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
}

/// Returns true if `profile_name` refers to Cline (`cline`, `cline-*`, or `cline_*`),
/// whose `--hooks-dir` / `CLINE_HOOKS_DIR` hook injection is intentionally skipped.
pub fn is_cline_profile(profile_name: &str) -> bool {
    matches_profile_prefix(profile_name, "cline")
}

/// Resolves the registered [`HookAdapter`] for a profile name (exact or `-`/`_` prefix).
///
/// Explicitly returns `None` for `cline` because upstream Cline `3.0.77` ignores
/// `CLINE_HOOKS_DIR` / `--hooks-dir`.
pub fn hook_adapter_for(profile_name: &str) -> Option<&'static dyn HookAdapter> {
    if is_cline_profile(profile_name) {
        return None;
    }
    if matches_profile_prefix(profile_name, "claude") {
        Some(&CLAUDE_HOOKS)
    } else if matches_profile_prefix(profile_name, "codex") {
        Some(&CODEX_HOOKS)
    } else if matches_profile_prefix(profile_name, "gemini") {
        Some(&GEMINI_HOOKS)
    } else if matches_profile_prefix(profile_name, "qwen") {
        Some(&QWEN_HOOKS)
    } else if matches_profile_prefix(profile_name, "kimi") {
        Some(&KIMI_HOOKS)
    } else if matches_profile_prefix(profile_name, "cursor") {
        Some(&CURSOR_HOOKS)
    } else if matches_profile_prefix(profile_name, "vibe") {
        Some(&VIBE_HOOKS)
    } else {
        None
    }
}

/// Parses a raw hook JSON string using strict profile-hint isolation when known,
/// or deterministic auto-detection when `profile_hint` is absent or unknown.
///
/// A known profile hint never falls through to another adapter, and `cline` always returns `None`.
pub fn parse_hook_payload(profile_hint: Option<&str>, raw: &str) -> Option<ParsedHook> {
    let v: Value = serde_json::from_str(raw).ok()?;
    if !v.is_object() {
        return None;
    }
    if let Some(hint) = profile_hint {
        if is_cline_profile(hint) {
            return None;
        }
        if let Some(adapter) = hook_adapter_for(hint) {
            return adapter.parse_payload(&v);
        }
    }
    auto_detect_payload(&v)
}

fn auto_detect_payload(v: &Value) -> Option<ParsedHook> {
    let has_event_field = has_non_empty_str(v, "hook_event_name")
        || has_non_empty_str(v, "hookEventName")
        || has_non_empty_str(v, "event");

    // 1. Legacy Codex `notify` (`{"type":"agent-turn-complete",...}`).
    if v["type"].as_str() == Some("agent-turn-complete") && !has_event_field {
        return CODEX_HOOKS.parse_payload(v);
    }

    // 2. Codex-exclusive markers MUST precede Cursor because Codex `includeWorkspaceRoots`
    //    emits `workspace_roots` and subagents can carry `subagent_id` alongside `thread_id`.
    if has_any_key(
        v,
        &[
            "thread_id",
            "thread-id",
            "threadId",
            "turn-id",
            "turnId",
            "last-assistant-message",
            "lastAssistantMessage",
            "child_thread_id",
            "childThreadId",
        ],
    ) {
        if let Some(parsed) = CODEX_HOOKS.parse_payload(v) {
            return Some(parsed);
        }
    }

    // 3. Cursor-specific markers.
    if has_any_key(
        v,
        &[
            "cursor_version",
            "conversation_id",
            "parent_conversation_id",
            "generation_id",
            "workspace_roots",
            "subagent_id",
        ],
    ) {
        if let Some(parsed) = CURSOR_HOOKS.parse_payload(v) {
            return Some(parsed);
        }
    }

    // 4. Kimi-specific markers (`agent_name` without `agent_id`, or `session_title` with PascalCase event).
    let event_str = v["hook_event_name"].as_str().unwrap_or("");
    let pascal_event = event_str
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_uppercase());
    let kimi_agent_name = has_non_empty_str(v, "agent_name") && !has_non_empty_str(v, "agent_id");
    let kimi_session_title = v.get("session_title").is_some() && pascal_event;
    if kimi_agent_name || kimi_session_title {
        if let Some(parsed) = KIMI_HOOKS.parse_payload(v) {
            return Some(parsed);
        }
    }

    // 5. Qwen-specific marker (`source_type`).
    if v.get("source_type").is_some() {
        if let Some(parsed) = QWEN_HOOKS.parse_payload(v) {
            return Some(parsed);
        }
    }

    // 6. Fallback sweep preserving Claude precedence for unhinted Claude-compatible payloads.
    for adapter in [
        &CLAUDE_HOOKS as &dyn HookAdapter,
        &GEMINI_HOOKS,
        &QWEN_HOOKS,
        &KIMI_HOOKS,
        &CURSOR_HOOKS,
        &VIBE_HOOKS,
        &CODEX_HOOKS,
    ] {
        if let Some(parsed) = adapter.parse_payload(v) {
            return Some(parsed);
        }
    }
    None
}

/// Validates a hook-reported session ID against a strict character and prefix allowlist.
pub fn validate_hook_session_id(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > MAX_HOOK_SESSION_ID_LEN
        || raw.starts_with('-')
        || raw.starts_with('.')
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return None;
    }
    Some(raw.to_string())
}

/// Wraps a hook command so it always exits `0` even if `protoagent` is missing or fails.
pub fn fail_safe_hook_command(hook_cmd: &str) -> String {
    let trimmed = hook_cmd.trim();
    if trimmed.is_empty() {
        return protoagent_protocol::client::sibling_bin("protoagent")
            .ok()
            .filter(|p| p.exists())
            .map_or_else(
                || "protoagent hook 2>/dev/null || true".to_string(),
                |p| {
                    format!(
                        "{} hook 2>/dev/null || protoagent hook 2>/dev/null || true",
                        crate::budgets::shell_quote(&p.to_string_lossy())
                    )
                },
            );
    }
    if trimmed.ends_with("|| true") {
        trimmed.to_string()
    } else if trimmed.contains("2>/dev/null") {
        format!("{trimmed} || true")
    } else {
        format!("{trimmed} 2>/dev/null || true")
    }
}

fn closing_question_line(reply: &str) -> Option<(&str, char)> {
    let line = reply.lines().rfind(|l| !l.trim().is_empty())?.trim();
    let trimmed = line.trim_end_matches(['*', '_', '`', '"', ')']);
    let last = trimmed.chars().next_back()?;
    matches!(last, '?' | '？').then_some((line, last))
}

fn trailing_question_suffix(s: &str) -> &str {
    let t = s.trim_end();
    let core = t.trim_end_matches(['*', '_', '`', '"', ')']);
    if core.ends_with(['?', '？']) {
        let q_len = core.chars().next_back().map_or(0, char::len_utf8);
        &t[core.len() - q_len..]
    } else {
        ""
    }
}

fn split_trailing_closing_punct(val: &str) -> (&str, &str) {
    let core = val.trim_end_matches(['?', '？', '`', ')', '"', '\'', ',', ';', '}', ']']);
    (core, &val[core.len()..])
}

fn is_quoted_val(val: &str) -> bool {
    (val.len() >= 2 && val.starts_with('"') && val.ends_with('"'))
        || (val.len() >= 2 && val.starts_with('\'') && val.ends_with('\''))
        || (val.len() >= 3 && val.starts_with("$\"") && val.ends_with('"'))
        || (val.len() >= 3 && val.starts_with("$'") && val.ends_with('\''))
}

/// Extracts only the closing question line from a `TurnEnd` reply and redacts it, returning an
/// empty string when the reply does not end on a question. `Turn::apply` inspects a `TurnEnd`
/// reply exclusively via `closing_question`, so dropping non-question text prevents multi-line
/// secrets from reaching `Turn`, `[turn]` debug logs, or legacy `Notify`.
fn redact_turn_end_reply(raw: &str) -> String {
    let Some((line, qch)) = closing_question_line(raw) else {
        return String::new();
    };
    let mut redacted = redact_hook_text(line);
    if closing_question_line(&redacted).is_none() {
        redacted.push(qch);
    }
    redacted
}

/// Redacts only the first line of a `Prompt` message (`Turn::ask` displays only `one_line`),
/// preventing multi-line secrets after line 1 from reaching `Turn`, `[turn]` debug logs, or
/// legacy `Notify`.
fn redact_prompt_message(raw: &str) -> String {
    let first = raw.lines().next().unwrap_or("");
    if first.is_empty() {
        return String::new();
    }
    redact_hook_text(first)
}

fn is_basic_credential_shaped(val: &str) -> bool {
    if val.len() < 6 {
        return false;
    }
    let has_digit = val.bytes().any(|b| b.is_ascii_digit());
    let has_upper = val.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = val.bytes().any(|b| b.is_ascii_lowercase());
    let has_sym = val
        .bytes()
        .any(|b| matches!(b, b'+' | b'/' | b'=' | b'_' | b'-' | b'.'));
    has_digit || (has_upper && has_lower) || has_sym
}

enum BalancedJsonScan {
    Found(usize),
    Unbalanced,
    BudgetExhausted,
}

fn looks_like_json_start(bytes: &[u8], start: usize) -> bool {
    let Some(&open) = bytes.get(start) else {
        return false;
    };
    let mut j = start + 1;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let Some(&next) = bytes.get(j) else {
        return false;
    };
    let is_escaped_quote = next == b'\\' && bytes.get(j + 1) == Some(&b'"');
    match open {
        b'{' => next == b'"' || is_escaped_quote,
        b'[' => matches!(next, b'"' | b'{' | b'[') || is_escaped_quote,
        _ => false,
    }
}

/// Finds the end byte offset (exclusive) of a balanced `{...}` or `[...]` block starting at `start`.
/// Handles both normal JSON strings (`"..."`) and escaped JSON-in-strings (`\"...\"`).
fn find_balanced_json_end(s: &str, start: usize, budget: &mut usize) -> BalancedJsonScan {
    let bytes = s.as_bytes();
    let Some(&open) = bytes.get(start) else {
        return BalancedJsonScan::Unbalanced;
    };
    let close = match open {
        b'{' => b'}',
        b'[' => b']',
        _ => return BalancedJsonScan::Unbalanced,
    };
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped_mode = false;
    let mut i = start;
    while i < bytes.len() {
        if *budget == 0 {
            return BalancedJsonScan::BudgetExhausted;
        }
        let b = bytes[i];
        if in_str {
            if escaped_mode {
                if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    in_str = false;
                    escaped_mode = false;
                    *budget = budget.saturating_sub(2);
                    i += 2;
                    continue;
                }
                if b == b'\\' && i + 1 < bytes.len() {
                    *budget = budget.saturating_sub(2);
                    i += 2;
                    continue;
                }
            } else {
                if b == b'\\' && i + 1 < bytes.len() {
                    *budget = budget.saturating_sub(2);
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            }
            *budget = budget.saturating_sub(1);
            i += 1;
            continue;
        }
        match b {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1] == b'"' => {
                in_str = true;
                escaped_mode = true;
                *budget = budget.saturating_sub(2);
                i += 2;
                continue;
            }
            b'"' => {
                in_str = true;
                escaped_mode = false;
            }
            c if c == open => depth += 1,
            c if c == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    *budget = budget.saturating_sub(1);
                    return BalancedJsonScan::Found(i + 1);
                }
            }
            _ => {}
        }
        *budget = budget.saturating_sub(1);
        i += 1;
    }
    BalancedJsonScan::Unbalanced
}

fn redact_embedded_json_with_budget(text: &str, mut budget: usize, depth: u8) -> String {
    if !text.contains('{') && !text.contains('[') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    if depth >= MAX_EMBEDDED_JSON_DEPTH {
        return if (0..bytes.len()).any(|idx| looks_like_json_start(bytes, idx)) {
            format!("[REDACTED]{}", trailing_question_suffix(text))
        } else {
            text.to_string()
        };
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if !looks_like_json_start(bytes, i) {
            i += 1;
            continue;
        }
        if budget == 0 {
            out.push_str(&text[cursor..i]);
            out.push_str("[REDACTED]");
            out.push_str(trailing_question_suffix(&text[i..]));
            return out;
        }
        match find_balanced_json_end(text, i, &mut budget) {
            BalancedJsonScan::BudgetExhausted => {
                out.push_str(&text[cursor..i]);
                out.push_str("[REDACTED]");
                out.push_str(trailing_question_suffix(&text[i..]));
                return out;
            }
            BalancedJsonScan::Unbalanced => {
                i += 1;
                continue;
            }
            BalancedJsonScan::Found(end) => {
                let slice = &text[i..end];
                if let Ok(mut val) = serde_json::from_str::<Value>(slice) {
                    if val.is_object() || val.is_array() {
                        let mut changed = false;
                        redact_json_value_inner(&mut val, false, depth + 1, &mut changed);
                        if changed {
                            if let Ok(re) = serde_json::to_string(&val) {
                                out.push_str(&text[cursor..i]);
                                out.push_str(&re);
                                cursor = end;
                            }
                        }
                        i = end;
                        continue;
                    }
                } else if slice.contains(r#"\""#) {
                    budget = budget.saturating_sub(slice.len());
                    let unescaped = slice.replace(r#"\\"#, "\\").replace(r#"\""#, "\"");
                    if let Ok(mut val) = serde_json::from_str::<Value>(&unescaped) {
                        if val.is_object() || val.is_array() {
                            let mut changed = false;
                            redact_json_value_inner(&mut val, false, depth + 1, &mut changed);
                            if changed {
                                if let Ok(re) = serde_json::to_string(&val) {
                                    let reescaped = re.replace('\\', r#"\\"#).replace('"', r#"\""#);
                                    out.push_str(&text[cursor..i]);
                                    out.push_str(&reescaped);
                                    cursor = end;
                                }
                            }
                            i = end;
                            continue;
                        }
                    }
                }
                i += 1;
            }
        }
    }
    if cursor == 0 {
        text.to_string()
    } else {
        out.push_str(&text[cursor..]);
        out
    }
}

/// Redacts embedded JSON, PEM keys, URL userinfo, `curl -u`, auth/cookie/API-key headers,
/// credential-shaped bearer/basic schemes, quoted secret pairs, CLI secret flags, secret
/// key/value pairs, and well-known token prefixes while preserving ordinary prose and closing
/// question marks.
pub fn redact_hook_text(text: &str) -> String {
    redact_hook_text_inner(text, 0)
}

fn redact_hook_text_inner(text: &str, depth: u8) -> String {
    static PEM_RE: OnceLock<regex::Regex> = OnceLock::new();
    static URL_USERINFO_RE: OnceLock<regex::Regex> = OnceLock::new();
    static CURL_USER_RE: OnceLock<regex::Regex> = OnceLock::new();
    static HEADER_RE: OnceLock<regex::Regex> = OnceLock::new();
    static SCHEME_RE: OnceLock<regex::Regex> = OnceLock::new();
    static QUOTED_KV_RE: OnceLock<regex::Regex> = OnceLock::new();
    static FLAG_RE: OnceLock<regex::Regex> = OnceLock::new();
    static KV_RE: OnceLock<regex::Regex> = OnceLock::new();
    static TOKEN_PREFIX_RE: OnceLock<regex::Regex> = OnceLock::new();

    if text.is_empty() {
        return String::new();
    }

    let pem_re = PEM_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?is)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
        )
        .expect("valid static hook redaction regex")
    });
    let url_userinfo_re = URL_USERINFO_RE.get_or_init(|| {
        regex::Regex::new(r#"(?i)\b([a-z][a-z0-9+.-]*://)([^/\s@"']+)@"#)
            .expect("valid static hook redaction regex")
    });
    let curl_user_re = CURL_USER_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(^|[\s"'(])(-u[ \t]+|--user(?:[ \t]+|=))(?:"([^"\r\n:]*):([^"\r\n]*)"|'([^'\r\n:]*):([^'\r\n]*)'|([^\s:;,\r\n"']*):(\$?"(?:[^"\\\r\n]|\\.)*"|\$?'(?:[^'\\\r\n]|\\.)*'|[^\s]*))"#,
        )
        .expect("valid static hook redaction regex")
    });
    let header_re = HEADER_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(authorization|proxy-authorization|cookie|set-cookie|x-[a-z0-9-]*api-?key|x-[a-z0-9-]*auth[a-z0-9-]*|x-[a-z0-9-]*token[a-z0-9-]*)\s*:\s*([^\r\n]+)",
        )
        .expect("valid static hook redaction regex")
    });
    let scheme_re = SCHEME_RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(bearer|basic)\s+([A-Za-z0-9._~+/=-]{4,})")
            .expect("valid static hook redaction regex")
    });
    let quoted_kv_re = QUOTED_KV_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(\\?["'])([A-Za-z0-9_-]*(?:api[-_]?key|secret|token|pass(?:word|wd)|private[-_]?key|access[-_]?key|credential|x[-_]?auth|oauth|authorization|cookie|bearer|auth[-_](?:code|key|token|header)|auth(?:code|key|token|header))[A-Za-z0-9_-]*|auth|[A-Za-z0-9_-]*[-_]pat(?:[-_][A-Za-z0-9_-]*)?|pat[-_][A-Za-z0-9_-]*)(\\?["'])[ \t]*(=>|:)[ \t]*(?:(?:![^\s]+|&[^\s]+)[ \t]+)?(?:\$?"(?:[^"\\\r\n]|\\.)*"|\\"(?:[^"\\\r\n]|\\[^"\r\n])*\\"|\$?'(?:[^'\\\r\n]|\\.)*'|\[(?:"(?:[^"\\\r\n]|\\.)*"|\\"(?:[^"\\\r\n]|\\[^"\r\n])*\\"|'(?:[^'\\\r\n]|\\.)*'|[^\]\\\r\n"']|\\.)*\]|\{(?:"(?:[^"\\\r\n]|\\.)*"|\\"(?:[^"\\\r\n]|\\[^"\r\n])*\\"|'(?:[^'\\\r\n]|\\.)*'|[^}\\\r\n"']|\\.)*\}|[^\s,}\]\r\n]+)"#,
        )
        .expect("valid static hook redaction regex")
    });
    let flag_re = FLAG_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(^|[\s"'(])(--?(?:[A-Za-z0-9_-]*(?:api[-_]?key|secret|token|pass(?:word|wd)|private[-_]?key|access[-_]?key|credential|cookie|bearer|authorization|oauth|x[-_]?auth)[A-Za-z0-9_-]*|auth(?:[-_]?(?:token|key|code|secret|header))?|[A-Za-z0-9_-]*[-_]pat(?:[-_][A-Za-z0-9_-]*)?|pat[-_][A-Za-z0-9_-]*))\s+(\$?"(?:[^"\\\r\n]|\\.)*"|\$?'(?:[^'\\\r\n]|\\.)*'|[^\s]+)"#,
        )
        .expect("valid static hook redaction regex")
    });
    let kv_re = KV_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b([A-Za-z0-9_-]*(?:api[-_]?key|secret|token|pass(?:word|wd)|private[-_]?key|access[-_]?key|credential|x[-_]?auth|oauth|authorization|cookie|bearer|auth[-_](?:code|key|token|header)|auth(?:code|key|token|header))[A-Za-z0-9_-]*|auth|[A-Za-z0-9_-]*[-_]pat(?:[-_][A-Za-z0-9_-]*)?|pat[-_][A-Za-z0-9_-]*)[ \t]*(=>|:=|===?|[=:])[ \t]*(?:(?:![^\s]+|&[^\s]+)[ \t]+)?(\$?"(?:[^"\\\r\n]|\\.)*"|\$?'(?:[^'\\\r\n]|\\.)*'|\[(?:"(?:[^"\\\r\n]|\\.)*"|'(?:[^'\\\r\n]|\\.)*'|[^\]\\\r\n"']|\\.)*\]|\{(?:"(?:[^"\\\r\n]|\\.)*"|'(?:[^'\\\r\n]|\\.)*'|[^}\\\r\n"']|\\.)*\}|\[[^\r\n]+|\{[^\r\n]+|[^\s]+)"#,
        )
        .expect("valid static hook redaction regex")
    });
    let token_prefix_re = TOKEN_PREFIX_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?:^|(?P<pre>[^A-Za-z0-9_]))(?:sk-|gh[pousr]_|github_pat_|xox[bpar]-|AKIA|AIza|glpat-|npm_)[A-Za-z0-9._-]{4,}",
        )
        .expect("valid static hook redaction regex")
    });

    // Pass 1: embedded JSON objects/arrays (including escaped JSON-in-strings).
    let s = redact_embedded_json_with_budget(text, MAX_EMBEDDED_JSON_SCAN_BYTES, depth);
    // Pass 2: PEM private key blocks.
    let s = pem_re.replace_all(&s, "[REDACTED]");
    // Pass 3: URL userinfo (`scheme://user:pass@host`, `scheme://token:@host`, and `scheme://token@host`).
    let s = url_userinfo_re.replace_all(&s, |caps: &Captures<'_>| {
        let scheme = caps.get(1).map_or("", |m| m.as_str());
        let userinfo = caps.get(2).map_or("", |m| m.as_str());
        if let Some((user, pass)) = userinfo.split_once(':') {
            if pass.is_empty() && !user.is_empty() {
                format!("{scheme}[REDACTED]:@")
            } else {
                format!("{scheme}{user}:[REDACTED]@")
            }
        } else {
            format!("{scheme}[REDACTED]@")
        }
    });
    // Pass 4: `curl -u user:pass` / `--user user:pass` / `--user=token:`.
    let s = curl_user_re.replace_all(&s, |caps: &Captures<'_>| {
        let pre = caps.get(1).map_or("", |m| m.as_str());
        let flag_sep = caps.get(2).map_or("", |m| m.as_str());
        if let Some(u) = caps.get(3) {
            let pass = caps.get(4).map_or("", |m| m.as_str());
            if pass.is_empty() && !u.as_str().is_empty() {
                format!("{pre}{flag_sep}\"[REDACTED]:\"")
            } else {
                format!("{pre}{flag_sep}\"{}:[REDACTED]\"", u.as_str())
            }
        } else if let Some(u) = caps.get(5) {
            let pass = caps.get(6).map_or("", |m| m.as_str());
            if pass.is_empty() && !u.as_str().is_empty() {
                format!("{pre}{flag_sep}'[REDACTED]:'")
            } else {
                format!("{pre}{flag_sep}'{}:[REDACTED]'", u.as_str())
            }
        } else {
            let u = caps.get(7).map_or("", |m| m.as_str());
            let pass = caps.get(8).map_or("", |m| m.as_str());
            if is_quoted_val(pass) {
                format!("{pre}{flag_sep}{u}:[REDACTED]")
            } else {
                let (core, trail) = split_trailing_closing_punct(pass);
                if core.is_empty() && !u.is_empty() {
                    format!("{pre}{flag_sep}[REDACTED]:{trail}")
                } else if core.is_empty() {
                    format!("{pre}{flag_sep}:[REDACTED]{trail}")
                } else {
                    format!("{pre}{flag_sep}{u}:[REDACTED]{trail}")
                }
            }
        }
    });
    // Pass 5: Auth/Cookie/X-API-Key headers to EOL while keeping trailing closing question marks.
    let s = header_re.replace_all(&s, |caps: &Captures<'_>| {
        let name = caps.get(1).map_or("", |m| m.as_str());
        let val = caps.get(2).map_or("", |m| m.as_str());
        let suffix = trailing_question_suffix(val);
        format!("{name}: [REDACTED]{suffix}")
    });
    // Pass 6: Standalone Bearer / Basic requiring credential-shaped values.
    let s = scheme_re.replace_all(&s, |caps: &Captures<'_>| {
        let scheme = caps.get(1).map_or("", |m| m.as_str());
        let val = caps.get(2).map_or("", |m| m.as_str());
        if scheme.eq_ignore_ascii_case("basic") {
            if is_basic_credential_shaped(val) {
                format!("{scheme} [REDACTED]")
            } else {
                caps.get(0).map_or("", |m| m.as_str()).to_string()
            }
        } else if BEARER_PROSE_STOPWORDS.contains(&val.to_ascii_lowercase().as_str()) {
            caps.get(0).map_or("", |m| m.as_str()).to_string()
        } else {
            format!("{scheme} [REDACTED]")
        }
    });
    // Pass 7: Quoted JSON-in-string secret keys (defense-in-depth for partial/escaped JSON).
    let s = quoted_kv_re.replace_all(&s, |caps: &Captures<'_>| {
        let q1 = caps.get(1).map_or("\"", |m| m.as_str());
        let key = caps.get(2).map_or("", |m| m.as_str());
        let q2 = caps.get(3).map_or("\"", |m| m.as_str());
        let sep = caps.get(4).map_or(":", |m| m.as_str());
        format!("{q1}{key}{q2}{sep} {q1}[REDACTED]{q2}")
    });
    // Pass 8: CLI secret flag-value args (keeping prose nouns like `flag`/`option` and trailing punct).
    let s = flag_re.replace_all(&s, |caps: &Captures<'_>| {
        let pre = caps.get(1).map_or("", |m| m.as_str());
        let flag = caps.get(2).map_or("", |m| m.as_str());
        let val = caps.get(3).map_or("", |m| m.as_str());
        if is_quoted_val(val) {
            format!("{pre}{flag} [REDACTED]")
        } else {
            let (core, trail) = split_trailing_closing_punct(val);
            if core.is_empty()
                || matches!(core, "=" | "=>" | ":=" | ":")
                || (core.bytes().all(|b| b.is_ascii_lowercase())
                    && FLAG_PROSE_STOPWORDS.contains(&core))
            {
                caps.get(0).map_or("", |m| m.as_str()).to_string()
            } else {
                format!("{pre}{flag} [REDACTED]{trail}")
            }
        }
    });
    // Pass 9: Key-value pairs with `=>`, `:=`, `===`, `==`, `=`, or `:` (preserving token-count
    // settings, prior `[REDACTED]`, and trailing closing punctuation).
    let s = kv_re.replace_all(&s, |caps: &Captures<'_>| {
        let key = caps.get(1).map_or("", |m| m.as_str());
        let sep = caps.get(2).map_or("=", |m| m.as_str());
        let val = caps.get(3).map_or("", |m| m.as_str());
        if NON_SECRET_TOKEN_COUNT_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
            return caps.get(0).map_or("", |m| m.as_str()).to_string();
        }
        let is_delimited = is_quoted_val(val)
            || (val.len() >= 2 && val.starts_with('[') && val.ends_with(']'))
            || (val.len() >= 2 && val.starts_with('{') && val.ends_with('}'));
        if is_delimited {
            if val == "[REDACTED]" {
                caps.get(0).map_or("", |m| m.as_str()).to_string()
            } else {
                format!("{key}{sep}[REDACTED]")
            }
        } else {
            let (core, trail) = split_trailing_closing_punct(val);
            if core.is_empty() || core == "[REDACTED]" {
                caps.get(0).map_or("", |m| m.as_str()).to_string()
            } else {
                format!("{key}{sep}[REDACTED]{trail}")
            }
        }
    });
    // Pass 10: Well-known token prefixes.
    token_prefix_re
        .replace_all(&s, "${pre}[REDACTED]")
        .into_owned()
}

/// Redacts secrets from a raw hook JSON string before diagnostic logging.
///
/// Matches `driver_runtime.rs`'s whole-string rule for strings containing secret keys/values.
/// Oversized or malformed payloads never echo raw bytes.
pub fn redact_hook_json(raw: &str) -> String {
    if raw.len() > MAX_REDACT_LOG_BYTES {
        return format!("[truncated hook payload, {} bytes]", raw.len());
    }
    let Ok(mut val) = serde_json::from_str::<Value>(raw) else {
        return format!("[REDACTED non-JSON hook payload, {} bytes]", raw.len());
    };
    redact_json_value(&mut val, true);
    serde_json::to_string(&val).unwrap_or_else(|_| "[REDACTED hook payload]".to_string())
}

fn contains_ascii_ci(buf: &[u8], needle: &[u8]) -> bool {
    let nlen = needle.len();
    buf.len() >= nlen && buf.windows(nlen).any(|w| w.eq_ignore_ascii_case(needle))
}

fn key_is_secret(key: &str) -> bool {
    let mut norm = String::with_capacity(key.len());
    for b in key.bytes() {
        if !matches!(b, b'-' | b'_' | b' ' | b'\t') {
            norm.push(b.to_ascii_lowercase() as char);
        }
    }
    if norm == "auth" || SECRET_KEYS_NORM.iter().any(|needle| norm.contains(needle)) {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    lower.starts_with("auth_")
        || lower.starts_with("auth-")
        || lower.ends_with("_auth")
        || lower.ends_with("-auth")
        || lower.contains("_auth_")
        || lower.contains("-auth-")
        || lower.starts_with("pat_")
        || lower.starts_with("pat-")
        || lower.ends_with("_pat")
        || lower.ends_with("-pat")
        || lower.contains("_pat_")
        || lower.contains("-pat-")
}

fn is_secret_cli_flag(arg: &str) -> bool {
    if arg.len() < 2 || !arg.starts_with('-') || arg.contains('=') {
        return false;
    }
    let body = arg.trim_start_matches('-');
    if body.is_empty()
        || body.eq_ignore_ascii_case("auth-type")
        || body.eq_ignore_ascii_case("auth_type")
    {
        return false;
    }
    key_is_secret(body)
}

fn string_has_secret_for_log(s: &str) -> bool {
    key_is_secret(s)
        || contains_ascii_ci(s.as_bytes(), b"bearer ")
        || contains_ascii_ci(s.as_bytes(), b"basic ")
        || redact_hook_text(s) != s
}

fn redact_json_value(val: &mut Value, whole_string_for_logs: bool) {
    let mut changed = false;
    redact_json_value_inner(val, whole_string_for_logs, 0, &mut changed);
}

fn redact_json_value_inner(
    val: &mut Value,
    whole_string_for_logs: bool,
    depth: u8,
    changed: &mut bool,
) {
    match val {
        Value::Object(map) => {
            let is_auth_method = map
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("authenticate"));
            let secret_pair = ["name", "key"].into_iter().any(|field| {
                map.get(field)
                    .and_then(Value::as_str)
                    .is_some_and(key_is_secret)
            });
            for (k, v) in map.iter_mut() {
                if is_auth_method && k == "method" {
                    continue;
                }
                if (is_auth_method && k == "params")
                    || (secret_pair && k == "value")
                    || key_is_secret(k)
                {
                    if v.as_str() != Some("[REDACTED]") {
                        *v = Value::String("[REDACTED]".into());
                        *changed = true;
                    }
                } else {
                    redact_json_value_inner(v, whole_string_for_logs, depth, changed);
                }
            }
        }
        Value::Array(arr) => {
            let mut i = 0;
            while i < arr.len() {
                let flag_opt = arr[i].as_str().map(str::to_string);
                if let Some(flag) = flag_opt {
                    if flag.eq_ignore_ascii_case("--auth-type")
                        || flag.eq_ignore_ascii_case("--auth_type")
                    {
                        i += 1;
                        continue;
                    }
                    if is_secret_cli_flag(&flag) && i + 1 < arr.len() {
                        if arr[i + 1].as_str() != Some("[REDACTED]") {
                            arr[i + 1] = Value::String("[REDACTED]".into());
                            *changed = true;
                        }
                        i += 2;
                        continue;
                    }
                    if (flag == "-u" || flag == "--user") && i + 1 < arr.len() {
                        if let Some(next_str) = arr[i + 1].as_str() {
                            if let Some((user, pass)) = next_str.split_once(':') {
                                let replacement = if whole_string_for_logs {
                                    "[REDACTED]".to_string()
                                } else if pass.is_empty() && !user.is_empty() {
                                    "[REDACTED]:".to_string()
                                } else {
                                    format!("{user}:[REDACTED]")
                                };
                                if arr[i + 1].as_str() != Some(replacement.as_str()) {
                                    arr[i + 1] = Value::String(replacement);
                                    *changed = true;
                                }
                                i += 2;
                                continue;
                            }
                        }
                    }
                }
                redact_json_value_inner(&mut arr[i], whole_string_for_logs, depth, changed);
                i += 1;
            }
        }
        Value::String(s) => {
            if whole_string_for_logs {
                if string_has_secret_for_log(s) && s != "[REDACTED]" {
                    *s = "[REDACTED]".into();
                    *changed = true;
                }
            } else {
                let redacted = redact_hook_text_inner(s, depth);
                if redacted != *s {
                    *s = redacted;
                    *changed = true;
                }
            }
        }
        _ => {}
    }
}

fn has_any_key(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|obj| keys.iter().any(|k| obj.contains_key(*k)))
}

fn has_non_empty_str(v: &Value, key: &str) -> bool {
    v.get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn first_non_empty<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(Value::as_str) {
            if !s.is_empty() {
                return s;
            }
        }
    }
    ""
}

fn is_worker_notification_type(v: &Value) -> bool {
    matches!(
        v.get("notification_type").and_then(Value::as_str),
        Some("worker_permission_prompt" | "agent_needs_input")
    )
}

fn is_answer_me_notification_type(nt: &str) -> bool {
    ANSWER_ME_NOTIFICATION_TYPES.contains(&nt)
}

fn claude_asker(v: &Value) -> HookAsker {
    match v.get("agent_id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => HookAsker::Agent(id.to_string()),
        _ if is_worker_notification_type(v) => HookAsker::Agent(String::new()),
        _ => HookAsker::Main,
    }
}

fn root_session_id(v: &Value, keys: &[&str]) -> Option<String> {
    if has_non_empty_str(v, "agent_id") {
        return None;
    }
    let raw = first_non_empty(v, keys);
    validate_hook_session_id(raw)
}

fn allowlisted_event<'a>(v: &'a Value, keys: &[&str], allowed: &[&str]) -> Option<&'a str> {
    let ev = first_non_empty(v, keys);
    (!ev.is_empty() && allowed.contains(&ev)).then_some(ev)
}

fn render_json_pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string())
}

fn render_toml_hooks(entries: Vec<BTreeMap<&'static str, toml::Value>>) -> String {
    let mut root = toml::map::Map::new();
    let arr = entries
        .into_iter()
        .map(|m| {
            let tbl: toml::map::Map<String, toml::Value> =
                m.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
            toml::Value::Table(tbl)
        })
        .collect();
    root.insert("hooks".to_string(), toml::Value::Array(arr));
    toml::to_string_pretty(&toml::Value::Table(root)).unwrap_or_default()
}

/// Claude Code PTY hook adapter.
pub struct ClaudeHooks;

impl HookAdapter for ClaudeHooks {
    fn agent_name(&self) -> &'static str {
        "claude"
    }

    fn placeholder(&self) -> &'static str {
        "{hooks}"
    }

    fn expand(&self) -> String {
        crate::profiles::claude_hooks()
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Json
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &[".claude/settings.json", "~/.claude/settings.json"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::Exit2Blocks
    }

    fn supports_subagent_id(&self) -> bool {
        true
    }

    fn events(&self) -> &'static [&'static str] {
        CLAUDE_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let entry = |matcher: &str| {
            json!([{
                "matcher": matcher,
                "hooks": [{"type": "command", "command": cmd}],
            }])
        };
        render_json_pretty(&json!({
            "hooks": {
                "Notification": entry(ANSWER_ME_NOTIFICATION_MATCHER),
                "PermissionRequest": entry(""),
                "PermissionDenied": entry(""),
                "SubagentStop": entry(""),
                "Stop": entry(""),
                "UserPromptSubmit": entry(""),
            }
        }))
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], CLAUDE_EVENTS)?;
        let child_id = first_non_empty(v, &["agent_id"]);
        let (session_id, signal) = match event {
            "Notification" => {
                let nt = first_non_empty(v, &["notification_type"]);
                // Preserve backwards compatibility when notification_type is omitted; reject
                // non-allowlisted types such as `idle_prompt` and `auth_success`.
                if !nt.is_empty() && !is_answer_me_notification_type(nt) {
                    (None, None)
                } else {
                    (
                        None,
                        Some(HookSignal::Prompt {
                            asker: claude_asker(v),
                            message: redact_prompt_message(&str_field(v, "message")),
                        }),
                    )
                }
            }
            "PermissionRequest" => (
                None,
                Some(HookSignal::Prompt {
                    asker: claude_asker(v),
                    message: redact_prompt_message(&format!(
                        "Claude needs your permission to use {}",
                        str_field(v, "tool_name")
                    )),
                }),
            ),
            "PermissionDenied" => (
                None,
                Some(HookSignal::Denied {
                    asker: claude_asker(v),
                }),
            ),
            "SubagentStop" => (
                None,
                Some(HookSignal::AgentDone {
                    agent_id: str_field(v, "agent_id"),
                }),
            ),
            "Stop" => {
                if !child_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_session_id(v, &["session_id"]),
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(&str_field(v, "last_assistant_message")),
                        }),
                    )
                }
            }
            "UserPromptSubmit" => {
                if !child_id.is_empty() {
                    (None, None)
                } else {
                    (
                        root_session_id(v, &["session_id"]),
                        Some(HookSignal::Submit),
                    )
                }
            }
            "StopFailure" => {
                if !child_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_session_id(v, &["session_id"]),
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["error", "error_details", "message"],
                            )),
                        }),
                    )
                }
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "claude",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// Google Gemini CLI PTY hook adapter (`.gemini/settings.json`, 11 events).
///
/// Plain-text exit codes other than `0` and `1` (including `2` and `127`) deny execution,
/// and `agent_id` is omitted from hook payloads.
pub struct GeminiHooks;

impl HookAdapter for GeminiHooks {
    fn agent_name(&self) -> &'static str {
        "gemini"
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Json
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &[".gemini/settings.json", "~/.gemini/settings.json"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::NonZeroExceptOneDenies
    }

    fn supports_subagent_id(&self) -> bool {
        false
    }

    fn events(&self) -> &'static [&'static str] {
        GEMINI_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let mut hooks = serde_json::Map::new();
        // Intentionally skip `AfterModel` because it fires on every output chunk.
        for event in ["SessionStart", "BeforeAgent", "AfterAgent", "Notification"] {
            hooks.insert(
                event.to_string(),
                json!([{
                    "hooks": [{
                        "type": "command",
                        "command": cmd,
                        // Gemini command timeouts are in milliseconds.
                        "timeout": 5000,
                    }]
                }]),
            );
        }
        render_json_pretty(&json!({ "hooks": hooks }))
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], GEMINI_EVENTS)?;
        let child_id = first_non_empty(v, &["agent_id"]);
        let root_sid = root_session_id(v, &["session_id"]);
        let (session_id, signal) = match event {
            "SessionStart" => (root_sid, None),
            "BeforeAgent" => {
                if !child_id.is_empty() {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "AfterAgent" => {
                if !child_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &[
                                    "prompt_response",
                                    "last_assistant_message",
                                    "response",
                                    "message",
                                ],
                            )),
                        }),
                    )
                }
            }
            "Notification" => {
                let nt = first_non_empty(v, &["notification_type"]);
                if matches!(nt, "idle_prompt" | "auth_success") {
                    (None, None)
                } else {
                    (
                        None,
                        Some(HookSignal::Prompt {
                            // Gemini omits `agent_id`; default to Main unless explicitly tagged.
                            asker: claude_asker(v),
                            message: redact_prompt_message(first_non_empty(
                                v,
                                &["message", "details", "notification_type"],
                            )),
                        }),
                    )
                }
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "gemini",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// Qwen Code PTY hook adapter (`.qwen/settings.json`, 23 Claude-compatible events with `agent_id`).
pub struct QwenHooks;

impl HookAdapter for QwenHooks {
    fn agent_name(&self) -> &'static str {
        "qwen"
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Json
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &[".qwen/settings.json", "~/.qwen/settings.json"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::Exit2Blocks
    }

    fn supports_subagent_id(&self) -> bool {
        true
    }

    fn events(&self) -> &'static [&'static str] {
        QWEN_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let mut hooks = serde_json::Map::new();
        for event in [
            "SessionStart",
            "UserPromptSubmit",
            "Notification",
            "PermissionRequest",
            "PermissionDenied",
            "SubagentStop",
            "Stop",
            "StopFailure",
        ] {
            let matcher = if event == "Notification" {
                ANSWER_ME_NOTIFICATION_MATCHER
            } else {
                ""
            };
            hooks.insert(
                event.to_string(),
                json!([{
                    "matcher": matcher,
                    "hooks": [{
                        "type": "command",
                        "command": cmd,
                        // Qwen timeouts < 1000 are in seconds.
                        "timeout": 5,
                        "onFailure": "continue",
                    }]
                }]),
            );
        }
        render_json_pretty(&json!({ "hooks": hooks }))
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], QWEN_EVENTS)?;
        let child_id = first_non_empty(v, &["agent_id"]);
        let asker = claude_asker(v);
        let root_sid = root_session_id(v, &["session_id"]);
        let (session_id, signal) = match event {
            "SessionStart" => (root_sid, None),
            "UserPromptSubmit" => {
                if !child_id.is_empty() {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "Notification" => {
                let nt = first_non_empty(v, &["notification_type"]);
                if !is_answer_me_notification_type(nt) {
                    (None, None)
                } else {
                    (
                        None,
                        Some(HookSignal::Prompt {
                            asker,
                            message: redact_prompt_message(&str_field(v, "message")),
                        }),
                    )
                }
            }
            "PermissionRequest" => {
                let raw_msg = first_non_empty(v, &["message"]);
                let msg = if !raw_msg.is_empty() {
                    raw_msg.to_string()
                } else {
                    let tool = first_non_empty(v, &["tool_name"]);
                    if !tool.is_empty() {
                        format!("Qwen needs your permission to use {tool}")
                    } else {
                        "Qwen needs your permission".to_string()
                    }
                };
                (
                    None,
                    Some(HookSignal::Prompt {
                        asker,
                        message: redact_prompt_message(&msg),
                    }),
                )
            }
            "PermissionDenied" => (None, Some(HookSignal::Denied { asker })),
            "SubagentStop" => (
                None,
                Some(HookSignal::AgentDone {
                    agent_id: str_field(v, "agent_id"),
                }),
            ),
            "Stop" => {
                if !child_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["last_assistant_message", "response", "message"],
                            )),
                        }),
                    )
                }
            }
            "StopFailure" => {
                if !child_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["error", "error_details", "message"],
                            )),
                        }),
                    )
                }
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "qwen",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// Kimi Code CLI PTY hook adapter (`~/.kimi-code/config.toml` `[[hooks]]`, 20 events).
pub struct KimiHooks;

fn kimi_subagent(v: &Value) -> Option<String> {
    let id = first_non_empty(v, &["agent_id", "agent_name"]);
    (!id.is_empty()).then(|| id.to_string())
}

fn kimi_permission_denied(v: &Value) -> bool {
    if v.get("allowed").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    let outcome = first_non_empty(v, &["decision", "result", "outcome", "status"]);
    matches!(
        outcome.to_ascii_lowercase().as_str(),
        "deny" | "denied" | "reject" | "rejected" | "cancel" | "cancelled"
    )
}

impl HookAdapter for KimiHooks {
    fn agent_name(&self) -> &'static str {
        "kimi"
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Toml
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &["~/.kimi-code/config.toml"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::Exit2Blocks
    }

    fn supports_subagent_id(&self) -> bool {
        false
    }

    fn events(&self) -> &'static [&'static str] {
        KIMI_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let entries = [
            "SessionStart",
            "UserPromptSubmit",
            "TurnStarted",
            "PermissionRequest",
            "PermissionResult",
            "Notification",
            "SubagentStop",
            "Stop",
            "StopFailure",
            "Interrupt",
        ]
        .into_iter()
        .map(|event| {
            let mut m = BTreeMap::new();
            m.insert("event", toml::Value::String(event.to_string()));
            m.insert("command", toml::Value::String(cmd.clone()));
            m.insert("timeout", toml::Value::Integer(5));
            m
        })
        .collect();
        render_toml_hooks(entries)
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], KIMI_EVENTS)?;
        let subagent = kimi_subagent(v);
        let asker = match &subagent {
            Some(id) => HookAsker::Agent(id.clone()),
            None if is_worker_notification_type(v) => HookAsker::Agent(String::new()),
            None => HookAsker::Main,
        };
        let root_sid = if subagent.is_some() {
            None
        } else {
            validate_hook_session_id(first_non_empty(v, &["session_id"]))
        };
        let (session_id, signal) = match event {
            "SessionStart" => (root_sid, None),
            "UserPromptSubmit" | "TurnStarted" => {
                if subagent.is_some() {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "PermissionRequest" => {
                let raw_msg = first_non_empty(v, &["message"]);
                let msg = if !raw_msg.is_empty() {
                    raw_msg.to_string()
                } else {
                    let tool = first_non_empty(v, &["tool_name"]);
                    if !tool.is_empty() {
                        format!("Kimi needs your permission to use {tool}")
                    } else {
                        "Kimi needs your permission".to_string()
                    }
                };
                (
                    None,
                    Some(HookSignal::Prompt {
                        asker,
                        message: redact_prompt_message(&msg),
                    }),
                )
            }
            "PermissionResult" => {
                let sig = kimi_permission_denied(v).then_some(HookSignal::Denied { asker });
                (None, sig)
            }
            "Notification" => (
                None,
                Some(HookSignal::Prompt {
                    asker,
                    message: redact_prompt_message(&str_field(v, "message")),
                }),
            ),
            "SubagentStop" => (
                None,
                Some(HookSignal::AgentDone {
                    agent_id: subagent.unwrap_or_default(),
                }),
            ),
            "Stop" => {
                if let Some(agent_id) = subagent {
                    (None, Some(HookSignal::AgentDone { agent_id }))
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["last_assistant_message", "response", "message"],
                            )),
                        }),
                    )
                }
            }
            "StopFailure" => {
                if let Some(agent_id) = subagent {
                    (None, Some(HookSignal::AgentDone { agent_id }))
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["error", "message"],
                            )),
                        }),
                    )
                }
            }
            "Interrupt" => {
                if let Some(agent_id) = subagent {
                    (None, Some(HookSignal::AgentDone { agent_id }))
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["reason", "message"],
                            )),
                        }),
                    )
                }
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "kimi",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// Cursor CLI PTY hook adapter (`.cursor/hooks.json`, 21 events).
pub struct CursorHooks;

impl HookAdapter for CursorHooks {
    fn agent_name(&self) -> &'static str {
        "cursor"
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Json
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &[".cursor/hooks.json", "~/.cursor/hooks.json"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::Exit2Blocks
    }

    fn supports_subagent_id(&self) -> bool {
        true
    }

    fn events(&self) -> &'static [&'static str] {
        CURSOR_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let mut hooks = serde_json::Map::new();
        for event in ["sessionStart", "beforeSubmitPrompt", "subagentStop", "stop"] {
            hooks.insert(
                event.to_string(),
                json!([{
                    "type": "command",
                    "command": cmd,
                    "timeout": 5,
                    "failClosed": false,
                }]),
            );
        }
        render_json_pretty(&json!({
            "version": 1,
            "hooks": hooks,
        }))
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], CURSOR_EVENTS)?;
        let subagent_id = first_non_empty(v, &["subagent_id", "agent_id"]);
        let is_subagent = !subagent_id.is_empty() || has_non_empty_str(v, "parent_conversation_id");
        let child_id = if !subagent_id.is_empty() {
            subagent_id
        } else {
            first_non_empty(v, &["conversation_id", "session_id"])
        };
        let root_sid = if is_subagent {
            None
        } else {
            validate_hook_session_id(first_non_empty(v, &["session_id", "conversation_id"]))
        };
        let (session_id, signal) = match event {
            "sessionStart" => (root_sid, None),
            "beforeSubmitPrompt" => {
                if is_subagent {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "stop" => {
                if is_subagent {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: child_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["last_assistant_message", "response", "message"],
                            )),
                        }),
                    )
                }
            }
            "subagentStop" => (
                None,
                Some(HookSignal::AgentDone {
                    agent_id: child_id.to_string(),
                }),
            ),
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "cursor",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// Mistral Vibe PTY hook adapter (`hooks.toml`, 9 events).
///
/// `post_agent` is the sole owner of turn-end transitions so `notification` (`turn_completed` /
/// `turn_failed`) never double-counts `turn_seq` or clears closing questions.
pub struct VibeHooks;

impl HookAdapter for VibeHooks {
    fn agent_name(&self) -> &'static str {
        "vibe"
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Toml
    }

    fn config_paths(&self) -> &'static [&'static str] {
        &[".vibe/hooks.toml", "~/.vibe/hooks.toml"]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::StrictBoolFailClosed
    }

    fn supports_subagent_id(&self) -> bool {
        false
    }

    fn events(&self) -> &'static [&'static str] {
        VIBE_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let entries = ["session_start", "pre_agent", "post_agent", "notification"]
            .into_iter()
            .map(|event| {
                let mut m = BTreeMap::new();
                m.insert("name", toml::Value::String(format!("protoagent-{event}")));
                m.insert("type", toml::Value::String(event.to_string()));
                m.insert("command", toml::Value::String(cmd.clone()));
                m.insert("timeout", toml::Value::Integer(5));
                m.insert("strict", toml::Value::Boolean(false));
                m
            })
            .collect();
        render_toml_hooks(entries)
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let event = allowlisted_event(v, &["hook_event_name"], VIBE_EVENTS)?;
        let is_child = has_non_empty_str(v, "parent_session_id");
        let child_id = first_non_empty(v, &["agent_name", "session_id"]).to_string();
        let asker = if is_child {
            HookAsker::Agent(child_id.clone())
        } else {
            HookAsker::Main
        };
        let root_sid = if is_child {
            None
        } else {
            validate_hook_session_id(first_non_empty(v, &["session_id"]))
        };
        let (session_id, signal) = match event {
            "session_start" => (root_sid, None),
            "pre_agent" => {
                if is_child {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "post_agent" => {
                if is_child {
                    (None, Some(HookSignal::AgentDone { agent_id: child_id }))
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["last_assistant_message", "response", "message"],
                            )),
                        }),
                    )
                }
            }
            "notification" => {
                let kind = first_non_empty(v, &["notification_type", "kind", "event_type", "type"]);
                // `post_agent` is the single owner for turn end / child completion; ignore
                // `turn_completed`, `turn_failed`, and unknown/missing notification types.
                let sig = match kind {
                    "approval_requested" => {
                        let raw = first_non_empty(v, &["message"]);
                        let msg = if raw.is_empty() {
                            "Vibe needs approval"
                        } else {
                            raw
                        };
                        Some(HookSignal::Prompt {
                            asker,
                            message: redact_prompt_message(msg),
                        })
                    }
                    "question_asked" => {
                        let raw = first_non_empty(v, &["message"]);
                        let msg = if raw.is_empty() {
                            "Vibe asked a question"
                        } else {
                            raw
                        };
                        Some(HookSignal::Prompt {
                            asker,
                            message: redact_prompt_message(msg),
                        })
                    }
                    _ => None,
                };
                (None, sig)
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "vibe",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

/// OpenAI Codex CLI PTY hook adapter (14-event TOML engine alongside legacy `notify`).
pub struct CodexHooks;

impl HookAdapter for CodexHooks {
    fn agent_name(&self) -> &'static str {
        "codex"
    }

    fn placeholder(&self) -> &'static str {
        "{codex_hooks}"
    }

    fn expand(&self) -> String {
        crate::profiles::codex_hooks()
    }

    fn config_format(&self) -> HookConfigFormat {
        HookConfigFormat::Toml
    }

    fn config_paths(&self) -> &'static [&'static str] {
        // Codex loads `HooksToml` from its configured `HookSource` layers; do not advertise an
        // unverified hardcoded `.codex/hooks.toml` path.
        &[]
    }

    fn exit_policy(&self) -> HookExitPolicy {
        HookExitPolicy::OnFailurePolicy
    }

    fn supports_subagent_id(&self) -> bool {
        true
    }

    fn events(&self) -> &'static [&'static str] {
        CODEX_EVENTS
    }

    fn render_config(&self, hook_cmd: &str) -> String {
        let cmd = fail_safe_hook_command(hook_cmd);
        let mut hooks_tbl = toml::map::Map::new();
        for event in [
            "sessionStart",
            "userPromptSubmit",
            "permissionRequest",
            "subagentStop",
            "stop",
            "interrupt",
        ] {
            let mut handler = toml::map::Map::new();
            handler.insert("type".to_string(), toml::Value::String("command".into()));
            handler.insert("command".to_string(), toml::Value::String(cmd.clone()));
            handler.insert("timeoutSec".to_string(), toml::Value::Integer(5));
            handler.insert(
                "onFailure".to_string(),
                toml::Value::String("continue".into()),
            );
            hooks_tbl.insert(
                event.to_string(),
                toml::Value::Array(vec![toml::Value::Table(handler)]),
            );
        }
        let mut root = toml::map::Map::new();
        root.insert("hooks".to_string(), toml::Value::Table(hooks_tbl));
        toml::to_string_pretty(&toml::Value::Table(root)).unwrap_or_default()
    }

    fn parse_payload(&self, v: &Value) -> Option<ParsedHook> {
        let has_event_field = has_non_empty_str(v, "hook_event_name")
            || has_non_empty_str(v, "hookEventName")
            || has_non_empty_str(v, "event");

        // Path 1: Legacy `notify` callback (`{"type":"agent-turn-complete",...}`).
        if v.get("type").and_then(Value::as_str) == Some("agent-turn-complete") && !has_event_field
        {
            return Some(ParsedHook {
                source: "codex",
                event_name: "agent-turn-complete".to_string(),
                session_id: validate_hook_session_id(first_non_empty(v, &["thread-id"])),
                signal: Some(HookSignal::TurnEnd {
                    message: redact_turn_end_reply(&str_field(v, "last-assistant-message")),
                }),
            });
        }

        // Path 2: 14-event TOML hook engine.
        let event = allowlisted_event(
            v,
            &["hook_event_name", "hookEventName", "event"],
            CODEX_EVENTS,
        )?;
        let subagent_id = first_non_empty(
            v,
            &[
                "agent_id",
                "agentId",
                "subagent_id",
                "subagentId",
                "child_thread_id",
                "childThreadId",
            ],
        );
        let asker = if subagent_id.is_empty() {
            HookAsker::Main
        } else {
            HookAsker::Agent(subagent_id.to_string())
        };
        let root_sid = if subagent_id.is_empty() {
            validate_hook_session_id(first_non_empty(
                v,
                &[
                    "thread_id",
                    "thread-id",
                    "threadId",
                    "session_id",
                    "sessionId",
                ],
            ))
        } else {
            None
        };
        let (session_id, signal) = match event {
            "sessionStart" => (root_sid, None),
            "userPromptSubmit" => {
                if !subagent_id.is_empty() {
                    (None, None)
                } else {
                    (root_sid, Some(HookSignal::Submit))
                }
            }
            "permissionRequest" => {
                let raw_msg = first_non_empty(v, &["message"]);
                let msg = if !raw_msg.is_empty() {
                    raw_msg.to_string()
                } else {
                    let tool = first_non_empty(v, &["tool_name", "toolName"]);
                    if !tool.is_empty() {
                        format!("Codex needs your permission to use {tool}")
                    } else {
                        "Codex needs your permission".to_string()
                    }
                };
                (
                    None,
                    Some(HookSignal::Prompt {
                        asker,
                        message: redact_prompt_message(&msg),
                    }),
                )
            }
            "subagentStop" => (
                None,
                Some(HookSignal::AgentDone {
                    agent_id: subagent_id.to_string(),
                }),
            ),
            "stop" => {
                if !subagent_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: subagent_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &[
                                    "last_assistant_message",
                                    "last-assistant-message",
                                    "lastAssistantMessage",
                                    "response",
                                    "message",
                                ],
                            )),
                        }),
                    )
                }
            }
            "interrupt" => {
                if !subagent_id.is_empty() {
                    (
                        None,
                        Some(HookSignal::AgentDone {
                            agent_id: subagent_id.to_string(),
                        }),
                    )
                } else {
                    (
                        root_sid,
                        Some(HookSignal::TurnEnd {
                            message: redact_turn_end_reply(first_non_empty(
                                v,
                                &["reason", "message"],
                            )),
                        }),
                    )
                }
            }
            _ => (None, None),
        };
        Some(ParsedHook {
            source: "codex",
            event_name: event.to_string(),
            session_id,
            signal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_allowlist_counts_match_dossiers_and_cline_is_skipped() {
        assert_eq!(GEMINI_HOOKS.events().len(), 11);
        assert_eq!(QWEN_HOOKS.events().len(), 23);
        assert_eq!(KIMI_HOOKS.events().len(), 20);
        assert_eq!(CURSOR_HOOKS.events().len(), 21);
        assert_eq!(VIBE_HOOKS.events().len(), 9);
        assert_eq!(CODEX_HOOKS.events().len(), 14);
        assert_eq!(all_hook_adapters().len(), 7);
        assert!(all_hook_adapters()
            .iter()
            .all(|a| a.agent_name() != "cline"));
        assert!(hook_adapter_for("cline").is_none());
        assert!(hook_adapter_for("cline-alt").is_none());
        assert!(hook_adapter_for("cline_work").is_none());
        assert!(is_cline_profile("cline"));
        assert!(is_cline_profile("cline-alt"));
        assert!(is_cline_profile("cline_work"));
        assert!(!is_cline_profile("claude"));

        // Cline payload is rejected with and without a hint.
        let cline_payload = r#"{"clineVersion":"3.0.77","hookName":"TaskComplete","taskId":"t1"}"#;
        assert!(parse_hook_payload(None, cline_payload).is_none());
        assert!(parse_hook_payload(Some("cline"), cline_payload).is_none());

        // Stray Claude Stop on a cline session is strictly rejected.
        let claude_stop =
            r#"{"hook_event_name":"Stop","session_id":"bad-leak","last_assistant_message":"x"}"#;
        assert!(parse_hook_payload(Some("cline"), claude_stop).is_none());
        assert!(parse_hook_payload(Some("cline-alt"), claude_stop).is_none());
        assert!(parse_hook_payload(Some("cline_work"), claude_stop).is_none());

        let cline_profile = crate::profiles::Profile::builtin("cline").expect("cline builtin");
        assert!(!cline_profile.launch.contains("--hooks-dir"));
        assert!(!cline_profile.launch.contains("CLINE_HOOKS_DIR"));
    }

    #[test]
    fn known_profile_hint_isolates_foreign_hook_events() {
        let gemini_after = r#"{"hook_event_name":"AfterAgent","session_id":"nested-gemini","prompt_response":"Done."}"#;
        assert!(parse_hook_payload(Some("claude"), gemini_after).is_none());

        let claude_stop = r#"{"hook_event_name":"Stop","session_id":"nested-claude","last_assistant_message":"Done."}"#;
        assert!(parse_hook_payload(Some("gemini"), claude_stop).is_none());

        // Codex 14-event with workspace_roots or subagent_id alongside thread_id stays Codex.
        let codex_with_roots = r#"{"hook_event_name":"stop","thread_id":"cx-roots","workspace_roots":["/repo"],"last_assistant_message":"Done."}"#;
        let parsed = parse_hook_payload(None, codex_with_roots).expect("codex with roots");
        assert_eq!(parsed.source, "codex");
        assert_eq!(parsed.session_id.as_deref(), Some("cx-roots"));

        let codex_with_subagent =
            r#"{"hook_event_name":"stop","thread_id":"cx-root","subagent_id":"cx-sub"}"#;
        let parsed =
            parse_hook_payload(Some("my-codex"), codex_with_subagent).expect("codex with subagent");
        assert_eq!(parsed.source, "codex");
        assert_eq!(parsed.session_id, None);
        assert_eq!(
            parsed.signal,
            Some(HookSignal::AgentDone {
                agent_id: "cx-sub".into()
            })
        );
    }

    #[test]
    fn render_config_produces_valid_fail_safe_configs_for_all_adapters() {
        for adapter in all_hook_adapters() {
            let rendered = adapter.render_config("protoagent hook");
            assert!(
                rendered.contains("|| true"),
                "{} config must be fail-safe: {rendered}",
                adapter.agent_name()
            );
            match adapter.config_format() {
                HookConfigFormat::Json => {
                    let v: Value = serde_json::from_str(&rendered)
                        .unwrap_or_else(|e| panic!("{} invalid JSON: {e}", adapter.agent_name()));
                    assert!(v.get("hooks").is_some(), "{}", adapter.agent_name());
                }
                HookConfigFormat::Toml => {
                    let v: toml::Value = toml::from_str(&rendered)
                        .unwrap_or_else(|e| panic!("{} invalid TOML: {e}", adapter.agent_name()));
                    assert!(v.get("hooks").is_some(), "{}", adapter.agent_name());
                }
            }
        }

        let gem: Value =
            serde_json::from_str(&GEMINI_HOOKS.render_config("protoagent hook")).unwrap();
        assert_eq!(gem["hooks"]["BeforeAgent"][0]["hooks"][0]["timeout"], 5000);
        assert!(gem["hooks"].get("AfterModel").is_none());

        let qwen: Value =
            serde_json::from_str(&QWEN_HOOKS.render_config("protoagent hook")).unwrap();
        assert_eq!(
            qwen["hooks"]["PermissionRequest"][0]["hooks"][0]["onFailure"],
            "continue"
        );
        assert_eq!(
            qwen["hooks"]["Notification"][0]["matcher"],
            ANSWER_ME_NOTIFICATION_MATCHER
        );

        let cur: Value =
            serde_json::from_str(&CURSOR_HOOKS.render_config("protoagent hook")).unwrap();
        assert_eq!(cur["version"], 1);
        assert_eq!(cur["hooks"]["stop"][0]["failClosed"], false);

        let vibe: toml::Value =
            toml::from_str(&VIBE_HOOKS.render_config("protoagent hook")).unwrap();
        assert_eq!(vibe["hooks"][0]["strict"].as_bool(), Some(false));

        let codex: toml::Value =
            toml::from_str(&CODEX_HOOKS.render_config("protoagent hook")).unwrap();
        assert_eq!(
            codex["hooks"]["stop"][0]["onFailure"].as_str(),
            Some("continue")
        );
        assert!(CODEX_HOOKS.config_paths().is_empty());
        assert!(CODEX_HOOKS.expand().contains("notify="));
        assert_eq!(CODEX_HOOKS.placeholder(), "{codex_hooks}");

        // Already fail-safe command is not double-wrapped.
        assert_eq!(
            fail_safe_hook_command("my-bin hook 2>/dev/null || true"),
            "my-bin hook 2>/dev/null || true"
        );
        assert_eq!(
            fail_safe_hook_command("my-bin hook 2>/dev/null"),
            "my-bin hook 2>/dev/null || true"
        );
    }

    #[test]
    fn gemini_all_11_events_missing_agent_id_and_exit_policy() {
        assert_eq!(
            GEMINI_HOOKS.exit_policy(),
            HookExitPolicy::NonZeroExceptOneDenies
        );
        assert!(!GEMINI_HOOKS.supports_subagent_id());

        for ev in GEMINI_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "gem-s1",
                "message": "Notice",
                "prompt_response": "All set.",
                "extra_unknown": {"nested": [1, 2, 3]}
            })
            .to_string();
            let parsed = parse_hook_payload(Some("gemini"), &raw)
                .unwrap_or_else(|| panic!("gemini event {ev} failed to parse"));
            assert_eq!(parsed.source, "gemini");
            assert_eq!(parsed.event_name, *ev);
            match *ev {
                "SessionStart" => {
                    assert_eq!(parsed.session_id.as_deref(), Some("gem-s1"));
                    assert_eq!(parsed.signal, None);
                }
                "BeforeAgent" => {
                    assert_eq!(parsed.session_id.as_deref(), Some("gem-s1"));
                    assert_eq!(parsed.signal, Some(HookSignal::Submit));
                }
                "AfterAgent" => {
                    assert_eq!(parsed.session_id.as_deref(), Some("gem-s1"));
                    assert_eq!(
                        parsed.signal,
                        Some(HookSignal::TurnEnd {
                            message: String::new()
                        })
                    );
                }
                "Notification" => {
                    assert_eq!(parsed.session_id, None);
                    assert_eq!(
                        parsed.signal,
                        Some(HookSignal::Prompt {
                            asker: HookAsker::Main,
                            message: "Notice".into()
                        })
                    );
                }
                _ => {
                    assert_eq!(parsed.session_id, None);
                    assert_eq!(parsed.signal, None);
                }
            }
        }

        for noise in ["idle_prompt", "auth_success"] {
            let raw = serde_json::json!({
                "hook_event_name": "Notification",
                "notification_type": noise,
                "message": "ignored"
            })
            .to_string();
            assert_eq!(
                parse_hook_payload(Some("gemini"), &raw)
                    .expect("valid gemini event")
                    .signal,
                None
            );
        }

        let gem_q = r#"{"hook_event_name":"AfterAgent","session_id":"gem-s1","prompt_response":"All set. Deploy?"}"#;
        assert_eq!(
            parse_hook_payload(Some("gemini"), gem_q)
                .expect("gemini question")
                .signal,
            Some(HookSignal::TurnEnd {
                message: "All set. Deploy?".into()
            })
        );
    }

    #[test]
    fn qwen_all_23_events_notification_allowlist_and_agent_id_isolation() {
        assert_eq!(QWEN_HOOKS.exit_policy(), HookExitPolicy::Exit2Blocks);
        assert!(QWEN_HOOKS.supports_subagent_id());

        for ev in QWEN_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "qwen-root",
                "source_type": "acp",
                "unknown_field": 42
            })
            .to_string();
            let parsed = parse_hook_payload(None, &raw)
                .unwrap_or_else(|| panic!("qwen event {ev} failed to parse"));
            assert_eq!(parsed.source, "qwen");
            assert_eq!(parsed.event_name, *ev);
        }

        // Notification allowlist filters out idle_prompt, auth_success, unknown, and missing types.
        for ignored in [
            None,
            Some(""),
            Some("idle_prompt"),
            Some("auth_success"),
            Some("other"),
        ] {
            let mut obj = serde_json::json!({
                "hook_event_name": "Notification",
                "message": "noise"
            });
            if let Some(nt) = ignored {
                obj["notification_type"] = Value::String(nt.into());
            }
            assert_eq!(
                parse_hook_payload(Some("qwen"), &obj.to_string())
                    .expect("valid qwen event")
                    .signal,
                None,
                "expected filtered notification_type={ignored:?}"
            );
        }
        for allowed in ANSWER_ME_NOTIFICATION_TYPES {
            let raw = serde_json::json!({
                "hook_event_name": "Notification",
                "notification_type": allowed,
                "message": "Need input"
            })
            .to_string();
            assert!(matches!(
                parse_hook_payload(Some("qwen"), &raw)
                    .expect("valid qwen event")
                    .signal,
                Some(HookSignal::Prompt { .. })
            ));
        }

        // Subagent Stop, StopFailure, and UserPromptSubmit never touch root session_id or turn.
        for end_ev in ["Stop", "StopFailure"] {
            let sub_end = serde_json::json!({
                "hook_event_name": end_ev,
                "session_id": "child-sid",
                "agent_id": "sub-7",
                "source_type": "cli"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("qwen"), &sub_end).expect("sub end");
            assert_eq!(parsed.session_id, None);
            assert_eq!(
                parsed.signal,
                Some(HookSignal::AgentDone {
                    agent_id: "sub-7".into()
                })
            );
        }

        let sub_submit =
            r#"{"hook_event_name":"UserPromptSubmit","session_id":"child-sid","agent_id":"sub-7"}"#;
        let parsed = parse_hook_payload(Some("qwen"), sub_submit).expect("sub submit");
        assert_eq!(parsed.session_id, None);
        assert_eq!(parsed.signal, None);

        let sub_perm =
            r#"{"hook_event_name":"PermissionRequest","agent_id":"sub-7","tool_name":"Shell"}"#;
        let parsed = parse_hook_payload(Some("qwen"), sub_perm).expect("sub perm");
        assert_eq!(
            parsed.signal,
            Some(HookSignal::Prompt {
                asker: HookAsker::Agent("sub-7".into()),
                message: "Qwen needs your permission to use Shell".into()
            })
        );
    }

    #[test]
    fn kimi_all_20_events_agent_name_and_permission_result() {
        assert_eq!(KIMI_HOOKS.config_format(), HookConfigFormat::Toml);
        assert!(!KIMI_HOOKS.supports_subagent_id());

        for ev in KIMI_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "kimi-s1",
                "session_title": "Fix bug",
                "unknown": true
            })
            .to_string();
            let parsed = parse_hook_payload(None, &raw)
                .unwrap_or_else(|| panic!("kimi event {ev} failed to parse"));
            assert_eq!(parsed.source, "kimi");
            assert_eq!(parsed.event_name, *ev);
        }

        for end_ev in ["Stop", "StopFailure", "Interrupt"] {
            let raw = serde_json::json!({
                "hook_event_name": end_ev,
                "session_id": "child-1",
                "agent_name": "planner"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("kimi"), &raw).expect("kimi child end");
            assert_eq!(parsed.session_id, None);
            assert_eq!(
                parsed.signal,
                Some(HookSignal::AgentDone {
                    agent_id: "planner".into()
                })
            );
        }
        for start_ev in ["UserPromptSubmit", "TurnStarted"] {
            let raw = serde_json::json!({
                "hook_event_name": start_ev,
                "session_id": "child-1",
                "agent_name": "planner"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("kimi"), &raw).expect("kimi child submit");
            assert_eq!(parsed.session_id, None);
            assert_eq!(parsed.signal, None);
        }

        let denied =
            r#"{"hook_event_name":"PermissionResult","agent_name":"reviewer","decision":"deny"}"#;
        let parsed = parse_hook_payload(None, denied).expect("kimi deny");
        assert_eq!(parsed.source, "kimi");
        assert_eq!(parsed.session_id, None);
        assert_eq!(
            parsed.signal,
            Some(HookSignal::Denied {
                asker: HookAsker::Agent("reviewer".into())
            })
        );

        let allowed = r#"{"hook_event_name":"PermissionResult","decision":"allow"}"#;
        assert_eq!(
            parse_hook_payload(Some("kimi"), allowed)
                .expect("kimi allow")
                .signal,
            None
        );

        let allowed_bool = r#"{"hook_event_name":"PermissionResult","allowed":false}"#;
        assert_eq!(
            parse_hook_payload(Some("kimi"), allowed_bool)
                .expect("kimi allowed=false")
                .signal,
            Some(HookSignal::Denied {
                asker: HookAsker::Main
            })
        );
    }

    #[test]
    fn cursor_all_21_events_and_subagent_id_isolation() {
        for ev in CURSOR_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "cursor_version": "2026.12.23-045d656",
                "conversation_id": "cur-1",
                "workspace_roots": ["/repo"]
            })
            .to_string();
            let parsed = parse_hook_payload(None, &raw)
                .unwrap_or_else(|| panic!("cursor event {ev} failed to parse"));
            assert_eq!(parsed.source, "cursor");
            assert_eq!(parsed.event_name, *ev);
        }

        for extra in [
            serde_json::json!({"subagent_id": "sa-9", "parent_conversation_id": "cur-1"}),
            serde_json::json!({"parent_conversation_id": "cur-1", "conversation_id": "child-1"}),
        ] {
            let mut stop = extra.clone();
            stop["hook_event_name"] = Value::String("stop".into());
            let parsed = parse_hook_payload(Some("cursor"), &stop.to_string()).expect("child stop");
            assert_eq!(parsed.session_id, None);
            assert!(matches!(parsed.signal, Some(HookSignal::AgentDone { .. })));

            let mut submit = extra;
            submit["hook_event_name"] = Value::String("beforeSubmitPrompt".into());
            let parsed =
                parse_hook_payload(Some("cursor"), &submit.to_string()).expect("child submit");
            assert_eq!(parsed.session_id, None);
            assert_eq!(parsed.signal, None);
        }

        let root_submit =
            r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"cur-root"}"#;
        let parsed = parse_hook_payload(Some("cursor"), root_submit).expect("cursor submit");
        assert_eq!(parsed.session_id.as_deref(), Some("cur-root"));
        assert_eq!(parsed.signal, Some(HookSignal::Submit));
    }

    #[test]
    fn vibe_all_9_events_child_isolation_and_single_turn_end_owner() {
        assert_eq!(
            VIBE_HOOKS.exit_policy(),
            HookExitPolicy::StrictBoolFailClosed
        );
        assert_eq!(VIBE_HOOKS.config_format(), HookConfigFormat::Toml);

        for ev in VIBE_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "vibe-root"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("vibe"), &raw)
                .unwrap_or_else(|| panic!("vibe event {ev} failed to parse"));
            assert_eq!(parsed.source, "vibe");
            assert_eq!(parsed.event_name, *ev);
        }

        // Child session never overwrites root session_id or triggers main Submit.
        let child_pre = r#"{"hook_event_name":"pre_agent","session_id":"child-9","parent_session_id":"root-1","agent_name":"helper"}"#;
        let parsed = parse_hook_payload(Some("vibe"), child_pre).expect("vibe child pre");
        assert_eq!(parsed.session_id, None);
        assert_eq!(parsed.signal, None);

        let child_post = r#"{"hook_event_name":"post_agent","session_id":"child-9","parent_session_id":"root-1","agent_name":"helper"}"#;
        let parsed = parse_hook_payload(Some("vibe"), child_post).expect("vibe child post");
        assert_eq!(parsed.session_id, None);
        assert_eq!(
            parsed.signal,
            Some(HookSignal::AgentDone {
                agent_id: "helper".into()
            })
        );

        for (kind, expected) in [
            (
                "approval_requested",
                Some(HookSignal::Prompt {
                    asker: HookAsker::Main,
                    message: "Vibe needs approval".into(),
                }),
            ),
            (
                "question_asked",
                Some(HookSignal::Prompt {
                    asker: HookAsker::Main,
                    message: "Vibe asked a question".into(),
                }),
            ),
            // `post_agent` owns turn end; notification turn_completed/turn_failed emit no signal.
            ("turn_completed", None),
            ("turn_failed", None),
            ("other_info", None),
        ] {
            let raw = serde_json::json!({
                "hook_event_name": "notification",
                "notification_type": kind,
                "message": if matches!(kind, "other_info") { "noise" } else { "" }
            })
            .to_string();
            let parsed = parse_hook_payload(Some("vibe"), &raw).expect("vibe notification");
            assert_eq!(parsed.signal, expected, "kind={kind}");
        }
    }

    #[test]
    fn codex_all_14_events_child_isolation_and_legacy_notify_compat() {
        assert_eq!(CODEX_HOOKS.exit_policy(), HookExitPolicy::OnFailurePolicy);
        assert_eq!(CODEX_HOOKS.config_format(), HookConfigFormat::Toml);

        for ev in CODEX_EVENTS {
            let raw = serde_json::json!({
                "hook_event_name": ev,
                "thread_id": "th-root",
                "last_assistant_message": "Done."
            })
            .to_string();
            let parsed = parse_hook_payload(None, &raw)
                .unwrap_or_else(|| panic!("codex event {ev} failed to parse"));
            assert_eq!(parsed.source, "codex");
            assert_eq!(parsed.event_name, *ev);
        }

        for end_ev in ["stop", "interrupt"] {
            let raw = serde_json::json!({
                "hookEventName": end_ev,
                "threadId": "cx-root",
                "childThreadId": "cx-child"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("codex"), &raw).expect("codex child end");
            assert_eq!(parsed.session_id, None);
            assert_eq!(
                parsed.signal,
                Some(HookSignal::AgentDone {
                    agent_id: "cx-child".into()
                })
            );
        }
        let child_submit =
            r#"{"hookEventName":"userPromptSubmit","threadId":"cx-root","subagent_id":"cx-child"}"#;
        let parsed = parse_hook_payload(Some("codex"), child_submit).expect("codex child submit");
        assert_eq!(parsed.session_id, None);
        assert_eq!(parsed.signal, None);

        // Legacy `notify` remains intact (non-question text dropped from TurnEnd).
        let legacy = r#"{"type":"agent-turn-complete","thread-id":"th-99","turn-id":"t1","last-assistant-message":"Finished."}"#;
        let parsed = parse_hook_payload(None, legacy).expect("legacy codex notify");
        assert_eq!(parsed.source, "codex");
        assert_eq!(parsed.event_name, "agent-turn-complete");
        assert_eq!(parsed.session_id.as_deref(), Some("th-99"));
        assert_eq!(
            parsed.signal,
            Some(HookSignal::TurnEnd {
                message: String::new()
            })
        );
        let legacy_q = r#"{"type":"agent-turn-complete","thread-id":"th-99","turn-id":"t2","last-assistant-message":"Ready to merge?"}"#;
        assert_eq!(
            parse_hook_payload(None, legacy_q)
                .expect("legacy codex question")
                .signal,
            Some(HookSignal::TurnEnd {
                message: "Ready to merge?".into()
            })
        );

        // Subagent permissionRequest uses camelCase fields and never overwrites root session_id.
        let perm = r#"{"hookEventName":"permissionRequest","threadId":"child-th","childThreadId":"child-th","toolName":"shell"}"#;
        let parsed = parse_hook_payload(Some("codex"), perm).expect("codex perm");
        assert_eq!(parsed.session_id, None);
        assert_eq!(
            parsed.signal,
            Some(HookSignal::Prompt {
                asker: HookAsker::Agent("child-th".into()),
                message: "Codex needs your permission to use shell".into()
            })
        );
    }

    #[test]
    fn claude_child_events_and_notification_filtering() {
        for end_ev in ["Stop", "StopFailure"] {
            let raw = serde_json::json!({
                "hook_event_name": end_ev,
                "session_id": "child-sid",
                "agent_id": "a1"
            })
            .to_string();
            let parsed = parse_hook_payload(Some("claude"), &raw).expect("claude child end");
            assert_eq!(parsed.session_id, None);
            assert_eq!(
                parsed.signal,
                Some(HookSignal::AgentDone {
                    agent_id: "a1".into()
                })
            );
        }

        let child_submit =
            r#"{"hook_event_name":"UserPromptSubmit","session_id":"child-sid","agent_id":"a1"}"#;
        let parsed = parse_hook_payload(Some("claude"), child_submit).expect("claude child submit");
        assert_eq!(parsed.session_id, None);
        assert_eq!(parsed.signal, None);

        for noise in ["idle_prompt", "auth_success"] {
            let raw = serde_json::json!({
                "hook_event_name": "Notification",
                "notification_type": noise,
                "message": "noise"
            })
            .to_string();
            assert_eq!(
                parse_hook_payload(Some("claude"), &raw)
                    .expect("valid claude event")
                    .signal,
                None
            );
        }
    }

    #[test]
    fn malformed_unknown_and_wrong_typed_payloads_fail_safely() {
        for bad in [
            "",
            "not json",
            "[]",
            "null",
            "123",
            r#"{"hook_event_name":"UnknownFutureEvent"}"#,
            r#"{"hook_event_name":123,"session_id":true,"message":["oops"]}"#,
        ] {
            assert!(
                parse_hook_payload(None, bad).is_none(),
                "expected None for {bad}"
            );
        }

        // Wrong field types on a valid event must not panic.
        let weird = r#"{"hook_event_name":"Stop","session_id":42,"last_assistant_message":{"nested":true},"agent_id":[]}"#;
        let parsed = parse_hook_payload(Some("claude"), weird).expect("valid event name");
        assert_eq!(parsed.session_id, None);
        assert_eq!(
            parsed.signal,
            Some(HookSignal::TurnEnd {
                message: String::new()
            })
        );
    }

    #[test]
    fn session_id_allowlist_rejects_injection_and_traversal() {
        assert_eq!(
            validate_hook_session_id("abc-123_XYZ.1:2").as_deref(),
            Some("abc-123_XYZ.1:2")
        );
        for bad in [
            "",
            "--last",
            "-x",
            ".hidden",
            "../etc/passwd",
            "a/b",
            "a\\b",
            "bad\nid",
            "has space",
            "null\0byte",
        ] {
            assert_eq!(validate_hook_session_id(bad), None, "must reject {bad:?}");
        }
        let too_long = "a".repeat(MAX_HOOK_SESSION_ID_LEN + 1);
        assert_eq!(validate_hook_session_id(&too_long), None);
    }

    #[test]
    fn closing_questions_and_plain_prose_survive_redaction() {
        for exact in [
            "**Merge it?**",
            "Check auth flow?",
            "Should I add the --password flag?",
            "Should I rename --token option?",
            "Keep `max_tokens=4096`?",
            "Should I go with the basic approach?",
        ] {
            assert_eq!(redact_hook_text(exact), exact, "prose altered: {exact:?}");
            assert_eq!(redact_turn_end_reply(exact), exact);
        }

        for exact in [
            "Claude needs your permission to use Bash",
            "Queue is full.",
            "Author: Alice",
            "Done.",
            "qwen --auth-type openai",
            r#"{"z":1,"a":2}"#,
            "path=/tmp/a",
            "pattern=*.rs",
            "patch=1",
            "Author: Pat",
            "https://example.com/path/a@b",
        ] {
            assert_eq!(redact_hook_text(exact), exact, "prose altered: {exact:?}");
            assert_eq!(redact_turn_end_reply(exact), "");
        }

        // Multi-line reply keeps only the redacted closing question line.
        assert_eq!(
            redact_turn_end_reply("Plan is ready.\n\ntokens:\n  - SECRET\n\n**Merge it?**\n"),
            "**Merge it?**"
        );

        // Multi-line non-question secret forms drop completely from TurnEnd.
        for ml in [
            "tokens:\n  - S",
            "password: |\n  S",
            "token:\n  value: S",
            "secrets: [\n  \"S\"\n]",
            "secret = \"\"\"\nS\n\"\"\"",
            "--token \\\n  S",
        ] {
            assert_eq!(redact_turn_end_reply(ml), "", "expected empty for {ml:?}");
        }

        for (q, leak) in [
            ("Which token: staging?", None),
            ("Do you want Authorization: Bearer on all routes?", None),
            ("Use Cookie: a=1; session=secret99?", Some("secret99")),
            ("Use `DB_PASSWORD=ab?cdSECRET`?", Some("cdSECRET")),
            ("Use (password: ab)cdSECRET)?", Some("cdSECRET")),
            ("Use PASSWORD=ab,cdS?", Some("cdS")),
            ("Use PASSWORD=$'S'?", Some("$'S'")),
            ("Use password: !vault S?", Some("vault S")),
            ("Use https://SEC11:@api.stripe.com/v1?", Some("SEC11")),
            (r#"Run {"args":["curl","-u","SEC10:"]}?"#, Some("SEC10")),
        ] {
            let out = redact_turn_end_reply(q);
            assert!(out.ends_with('?'), "lost closing question: {out:?}");
            if let Some(needle) = leak {
                assert!(!out.contains(needle), "leaked {needle} in {out:?}");
            }
        }
    }

    #[test]
    fn secret_redaction_covers_embedded_json_urls_curl_flags_arrays_and_pairs() {
        let cases = [
            (
                "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
                "eyJhbGciOiJIUzI1NiJ9",
            ),
            (
                "Cookie: a=1; session=supersecretvalue123",
                "supersecretvalue123",
            ),
            (
                "Authorization: Digest username=\"u\", response=\"digestresp99\"",
                "digestresp99",
            ),
            ("x-api-key: xapikeyval123", "xapikeyval123"),
            ("x-goog-api-key: googkeyval456", "googkeyval456"),
            ("Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
            ("curl --token clitoken99", "clitoken99"),
            ("cli --api-key cliapikey88", "cliapikey88"),
            ("cli --password clipass77", "clipass77"),
            ("cli --authorization cliauth99", "cliauth99"),
            ("cli --oauth clioauth88", "clioauth88"),
            ("cli --auth-header clihdr77", "clihdr77"),
            ("api_key=my_secret_value_1234", "my_secret_value_1234"),
            ("secret_key=skeyval11", "skeyval11"),
            ("TOKEN_VALUE=tokval22", "tokval22"),
            ("PASSWORD_PROD=prodpass33", "prodpass33"),
            ("API_KEY_PROD=prodkey44", "prodkey44"),
            ("CREDENTIALS=credval55", "credval55"),
            ("AUTH_CODE=authcode66", "authcode66"),
            ("Authorization=authval11", "authval11"),
            ("AUTHORIZATION=authval22", "authval22"),
            ("cookie=cookval33", "cookval33"),
            ("COOKIE=cookval44", "cookval44"),
            ("BEARER=bearval55", "bearval55"),
            (
                "GEMINI_API_KEY=AIzaSySecretKey123456",
                "AIzaSySecretKey123456",
            ),
            ("token: sk-proj-abc123def456", "sk-proj-abc123def456"),
            ("github ghp_1234567890abcdef", "ghp_1234567890abcdef"),
            ("aws AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
            ("password=\"hunter2\"", "hunter2"),
            ("{\"token\":\"jsonintext99\"}", "jsonintext99"),
            ("{\"api_key\": \"jsonapikey88\"}", "jsonapikey88"),
            ("{\"Cookie\":\"s=jsoncook77\"}", "jsoncook77"),
            ("{\"Authorization\": \"Digest jsondig66\"}", "jsondig66"),
            ("{\"authorization\": \"Custom jsoncust55\"}", "jsoncust55"),
            ("{\"bearer\": \"jsonbear44\"}", "jsonbear44"),
            (
                "{\"name\":\"API_KEY\",\"value\":\"jsonpair33\"}",
                "jsonpair33",
            ),
            (r#"{\"token\":\"esctok22\"}"#, "esctok22"),
            ("postgres://u:pgpass99@host", "pgpass99"),
            ("postgres://u:ab?cdSECRET@host/db", "cdSECRET"),
            ("https://SEC11:@api.stripe.com/v1", "SEC11"),
            ("https://S@host", "S@host"),
            ("https://ghp_tok123@github.com/org/repo", "ghp_tok123"),
            ("DB_PASSWORD=ab?cdSECRET", "cdSECRET"),
            ("PASSWORD=ab,cdS", "cdS"),
            ("PASSWORD=ab;cdS", "cdS"),
            ("PASSWORD=$'SEC_ANSI'", "SEC_ANSI"),
            ("PASSWORD=$'a b SEC_SP'", "SEC_SP"),
            ("password: !vault VAULTSEC", "VAULTSEC"),
            ("password: ab)cdSECRET", "cdSECRET"),
            ("--password ab`cdSECRET", "cdSECRET"),
            ("--password ab,cdS", "cdS"),
            ("--token $'FLAGSEC'", "FLAGSEC"),
            ("curl -u user:curlpass88", "curlpass88"),
            ("curl -u user:ab?cdSECRET", "cdSECRET"),
            ("curl -u user:ab)cdSECRET", "cdSECRET"),
            ("curl -u user:ab`cdSECRET", "cdSECRET"),
            ("curl -u user:ab,cdS", "cdS"),
            ("curl -u user:$'CURLSEC'", "CURLSEC"),
            ("curl --user=STRIPE12:", "STRIPE12"),
            ("curl -u stripekey99:", "stripekey99"),
            (r#"{"args":["curl","-u","SEC10:"]}"#, "SEC10"),
            (r#"secrets: ["S"]"#, "\"S\""),
            (r#"secrets: ["S1", "S2"]"#, "S2"),
            (r#"secrets: ["a]b", "S3"]"#, "S3"),
            (r#"secrets: ["unclosedS"#, "unclosedS"),
            (r#""secrets": ["Q1", "Q2"]"#, "Q2"),
            ("token => S", " S"),
            ("token => \"S\"", "\"S\""),
            ("token => ab?cdSECRET", "cdSECRET"),
            ("token := S", " S"),
            ("GITHUB_PAT=patsec99", "patsec99"),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
                "MIIEowIBAAKCAQEA",
            ),
            (
                "-----BEGIN PRIVATE KEY-----\ntruncated",
                "BEGIN PRIVATE KEY",
            ),
        ];
        for (raw, leak) in cases {
            let out = redact_hook_text(raw);
            assert!(
                out.contains("[REDACTED]"),
                "expected redaction for {raw:?}, got {out:?}"
            );
            assert!(!out.contains(leak), "leaked {leak} in {out:?}");
        }
        assert_eq!(
            redact_hook_text("https://SEC11:@api.stripe.com/v1"),
            "https://[REDACTED]:@api.stripe.com/v1"
        );
        assert_eq!(
            redact_hook_text(r#"{"args":["curl","-u","SEC10:"]}"#),
            r#"{"args":["curl","-u","[REDACTED]:"]}"#
        );
        assert!(!redact_hook_json(r#"{"args":["curl","-u","SEC10:"]}"#).contains("SEC10"));

        let json_raw = r#"{
            "hook_event_name":"Notification",
            "author_note":"Author: Alice",
            "message":"Author: Alice token=sk-abc12345",
            "x-api-key":"xsec1",
            "api-key":"xsec2",
            "x-goog-api-key":"xsec3",
            "privateKey":"xsec4",
            "private-key":"xsec5",
            "accessKey":"xsec6",
            "access-key":"xsec7",
            "CREDENTIALS":"xsec8",
            "AUTH_CODE":"xsec9",
            "GITHUB_PAT":"xsec10",
            "answers":{"q1":"yes"},
            "args":["--token","arrtok1","--api-key","arrkey2","--authorization","arrauth3","--oauth","arroauth4","--auth-header","arrhdr5","-u","user:arrpass6","--auth-type","openai"],
            "env":[
                {"name":"X-Api-Key","value":"pair1"},
                {"name":"db","key":"password","value":"pair2"},
                {"name":"GITHUB_PAT","value":"pair3"},
                {"name":"Author","value":"Alice"}
            ],
            "method":"authenticate",
            "params":{"code":"oauth-code"}
        }"#;
        let out = redact_hook_json(json_raw);
        assert!(
            out.contains(r#""author_note":"Author: Alice""#),
            "kept prose: {out}"
        );
        assert!(
            out.contains(r#""value":"Alice""#),
            "kept benign pair: {out}"
        );
        assert!(
            out.contains(r#""--auth-type","openai""#),
            "kept --auth-type: {out}"
        );
        assert!(
            out.contains(r#""method":"authenticate""#),
            "kept method: {out}"
        );
        // Whole-string rule for logs redacts the entire string containing a secret key/token.
        assert!(
            out.contains(r#""message":"[REDACTED]""#),
            "whole-string log rule: {out}"
        );
        for leak in [
            "sk-abc12345",
            "xsec1",
            "xsec2",
            "xsec3",
            "xsec4",
            "xsec5",
            "xsec6",
            "xsec7",
            "xsec8",
            "xsec9",
            "xsec10",
            "yes",
            "arrtok1",
            "arrkey2",
            "arrauth3",
            "arroauth4",
            "arrhdr5",
            "arrpass6",
            "pair1",
            "pair2",
            "pair3",
            "oauth-code",
        ] {
            assert!(!out.contains(leak), "leaked {leak} in {out}");
        }

        // Malformed non-JSON payload never echoes raw bytes.
        let malformed = redact_hook_json("Authorization: Bearer supersecret");
        assert!(malformed.contains("REDACTED"));
        assert!(!malformed.contains("supersecret"));

        // Oversized payload is truncated without parsing.
        let big = "x".repeat(MAX_REDACT_LOG_BYTES + 10);
        assert!(redact_hook_json(&big).starts_with("[truncated hook payload,"));
    }

    #[test]
    fn embedded_json_redaction_skips_markdown_and_fails_closed_on_budget() {
        let mut md = "- [x] item `{a}`\n".repeat(60);
        md.push_str(r#"{"name":"API_KEY","value":"MDSECRET99"}"#);

        let redacted = redact_hook_text(&md);
        assert!(redacted.contains("[REDACTED]"), "{redacted}");
        assert!(!redacted.contains("MDSECRET99"), "{redacted}");

        let stop = serde_json::json!({
            "hook_event_name": "Stop",
            "session_id": "s-md",
            "last_assistant_message": md,
        })
        .to_string();
        let parsed = parse_hook_payload(Some("claude"), &stop).expect("Stop event");
        assert_eq!(
            parsed.signal,
            Some(HookSignal::TurnEnd {
                message: String::new()
            })
        );

        let md_q = format!("{md}?");
        let stop_q = serde_json::json!({
            "hook_event_name": "Stop",
            "session_id": "s-md-q",
            "last_assistant_message": md_q,
        })
        .to_string();
        let parsed_q = parse_hook_payload(Some("claude"), &stop_q).expect("Stop question event");
        match parsed_q.signal {
            Some(HookSignal::TurnEnd { message }) => {
                assert!(message.contains("[REDACTED]"), "{message}");
                assert!(message.ends_with('?'), "{message}");
                assert!(!message.contains("MDSECRET99"), "{message}");
            }
            other => panic!("unexpected signal: {other:?}"),
        }

        let repeated = format!(
            "{} {{\"name\":\"API_KEY\",\"value\":\"BUDGETSECRET\"}}?",
            "{\"a\":\"1234567890\"} ".repeat(6)
        );
        let bounded = redact_embedded_json_with_budget(&repeated, 64, 0);
        assert!(bounded.contains("[REDACTED]"), "{bounded}");
        assert!(!bounded.contains("BUDGETSECRET"), "{bounded}");
        assert!(bounded.ends_with('?'), "{bounded}");
    }
}
