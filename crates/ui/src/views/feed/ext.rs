//! Bidirectional pluggable UI card renderers for `CanonicalEvent::Ext` (`Item::Ext`) events.
//!
//! Static registry [`EXT_RENDERERS`] is checked before falling back to [`fallback_ext_card`].
//! All renderers are strictly declarative (zero code execution), use only neutral
//! `docs/ui/SYSTEM.md` tokens, and never branch on `AgentKind`. Interactive extension actions
//! dispatch outbound `SessionControl::ExtCommand` via [`TermMsg::FeedExtCommand`].

use super::*;
use components::{btn, icon, semi, surface, t, Kind, ICON_INFO, ICON_OUTLINE, ICON_SPARK};
use iced::widget::{column, row};
use serde_json::value::RawValue;
use serde_json::{json, Value};

/// Maximum declarative rows, fields, or findings rendered inside one extension card.
const MAX_EXT_ITEMS: usize = 16;
/// Maximum interactive action buttons rendered inside one extension card.
const MAX_EXT_ACTIONS: usize = 8;
/// Maximum text length rendered for extension card titles, labels, and body previews.
const MAX_EXT_TEXT_CHARS: usize = 1024;
/// Maximum text length rendered in the enhanced prompt preview (Apply sends the full prompt).
const MAX_ENHANCED_PROMPT_CHARS: usize = 8192;

/// Pluggable card renderer for a specific vendor extension `(namespace, kind)`.
pub trait ExtCardRenderer: Send + Sync {
    fn namespace(&self) -> &'static str;
    fn kind(&self) -> &'static str;
    fn render<'a>(&self, session: SessionKey, payload: &RawValue) -> El<'a>;
}

/// Static registry checked before falling back to [`fallback_ext_card`].
pub const EXT_RENDERERS: &[&dyn ExtCardRenderer] = &[
    &QwenA2uiRenderer,
    &VibeReviewRenderer,
    &AuggieEnhancePromptRenderer,
];

/// Looks up a registered [`ExtCardRenderer`] by exact `(namespace, kind)` or
/// underscore-normalized namespace (so both `"_auggie"` and `"auggie"` match `"_auggie"`).
pub fn find_ext_renderer(namespace: &str, kind: &str) -> Option<&'static dyn ExtCardRenderer> {
    let norm_ns = namespace.trim_start_matches('_');
    EXT_RENDERERS
        .iter()
        .copied()
        .find(|r| r.namespace() == namespace && r.kind() == kind)
        .or_else(|| {
            EXT_RENDERERS.iter().copied().find(|r| {
                !norm_ns.is_empty()
                    && r.namespace().trim_start_matches('_') == norm_ns
                    && r.kind() == kind
            })
        })
}

/// Renders an `Item::Ext` event via [`EXT_RENDERERS`] or [`fallback_ext_card`].
pub(super) fn render_ext_card<'a>(
    session: SessionKey,
    namespace: &str,
    kind: &str,
    payload: &str,
    scope_id: Option<&str>,
) -> El<'a> {
    if let Some(renderer) = find_ext_renderer(namespace, kind) {
        if let Ok(raw) = serde_json::from_str::<Box<RawValue>>(payload) {
            return renderer.render(session, raw.as_ref());
        }
    }
    fallback_ext_card(session, namespace, kind, payload, scope_id)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn neutral_pill<'a>(label: String, emphasized: bool) -> El<'a> {
    let border = if emphasized { theme::DECOR } else { LINE_2 };
    let fg = if emphasized { FG } else { FG_2 };
    container(t(label, fs(T_CAP), fg).font(SANS_SEMI))
        .padding([SP_XS, SP2])
        .style(move |_| surface(OVERLAY, border, R_PILL))
        .into()
}

fn card_shell<'a>(
    header_icon: &'static str,
    title: String,
    right_pill: Option<El<'a>>,
    body: El<'a>,
) -> El<'a> {
    let mut hdr = row![
        icon(header_icon, 13.0, FG_2),
        semi(title, fs(T_META), FG).wrapping(Wrapping::Word),
        space::horizontal(),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if let Some(pill) = right_pill {
        hdr = hdr.push(pill);
    }
    container(column![hdr, body].spacing(SP2))
        .padding(SP3)
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE_2, R_L))
        .into()
}

fn value_to_display(v: &Value) -> String {
    match v {
        Value::String(s) => truncate_chars(s, MAX_EXT_TEXT_CHARS),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "-".into(),
        other => truncate_chars(&other.to_string(), MAX_EXT_TEXT_CHARS),
    }
}

fn parse_action_kind(style: Option<&str>) -> Kind {
    match style.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("primary") => Kind::Primary,
        Some("danger") => Kind::Danger,
        Some("quiet") => Kind::Quiet,
        _ => Kind::Normal,
    }
}

// ---------------------------------------------------------------------------
// Qwen A2UI (`qwen/a2ui`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct A2uiField {
    label: String,
    value: String,
}

#[derive(Debug, Clone, PartialEq)]
struct A2uiAction {
    id: String,
    label: String,
    kind: Kind,
    payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
struct A2uiCardModel {
    title: String,
    subtitle: Option<String>,
    body: Option<String>,
    fields: Vec<A2uiField>,
    items: Vec<String>,
    truncated_items: usize,
    actions: Vec<A2uiAction>,
}

fn parse_qwen_a2ui(raw: &RawValue) -> Option<A2uiCardModel> {
    let val: Value = serde_json::from_str(raw.get()).ok()?;
    let obj = val.as_object()?;
    let title_opt = non_empty_str(obj, &["title", "heading", "name", "component"])
        .map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));
    let subtitle = non_empty_str(obj, &["subtitle", "status", "badge"])
        .map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));
    let body = non_empty_str(obj, &["body", "message", "text", "description"])
        .map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));

    let mut fields = Vec::new();
    for key in ["fields", "metrics"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for entry in arr.iter().take(MAX_EXT_ITEMS.saturating_sub(fields.len())) {
                if let Some(m) = entry.as_object() {
                    if let Some(label) = non_empty_str(m, &["label", "name", "key"]) {
                        let v = m
                            .get("value")
                            .map(value_to_display)
                            .unwrap_or_else(|| "-".into());
                        fields.push(A2uiField {
                            label: truncate_chars(label, MAX_EXT_TEXT_CHARS),
                            value: v,
                        });
                    }
                }
            }
        } else if let Some(map) = obj.get(key).and_then(Value::as_object) {
            for (k, v) in map.iter().take(MAX_EXT_ITEMS.saturating_sub(fields.len())) {
                fields.push(A2uiField {
                    label: truncate_chars(k, MAX_EXT_TEXT_CHARS),
                    value: value_to_display(v),
                });
            }
        }
    }

    let mut items = Vec::new();
    let mut truncated_items = 0usize;
    for key in ["items", "rows"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for entry in arr {
                let text = match entry {
                    Value::String(s) => s.trim().to_string(),
                    Value::Object(m) => non_empty_str(m, &["text", "label", "title", "message"])
                        .unwrap_or("")
                        .to_string(),
                    _ => String::new(),
                };
                if text.is_empty() {
                    continue;
                }
                if items.len() < MAX_EXT_ITEMS {
                    items.push(truncate_chars(&text, MAX_EXT_TEXT_CHARS));
                } else {
                    truncated_items += 1;
                }
            }
        }
    }

    let mut actions = Vec::new();
    for key in ["actions", "buttons"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for entry in arr
                .iter()
                .take(MAX_EXT_ACTIONS.saturating_sub(actions.len()))
            {
                let Some(m) = entry.as_object() else {
                    continue;
                };
                let Some(id) = non_empty_str(m, &["id", "action", "name"]) else {
                    continue;
                };
                let label = non_empty_str(m, &["label", "title", "text"]).unwrap_or(id);
                let style = non_empty_str(m, &["style", "kind", "variant"]);
                actions.push(A2uiAction {
                    id: truncate_chars(id, 128),
                    label: truncate_chars(label, 128),
                    kind: parse_action_kind(style),
                    payload: m.get("payload").cloned(),
                });
            }
        }
    }

    if title_opt.is_none()
        && subtitle.is_none()
        && body.is_none()
        && fields.is_empty()
        && items.is_empty()
        && actions.is_empty()
    {
        return None;
    }

    Some(A2uiCardModel {
        title: title_opt.unwrap_or_else(|| "Qwen A2UI".into()),
        subtitle,
        body,
        fields,
        items,
        truncated_items,
        actions,
    })
}

fn a2ui_action_payload(action: &A2uiAction) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("action".into(), Value::String(action.id.clone()));
    if let Some(p) = &action.payload {
        obj.insert("payload".into(), p.clone());
    }
    Value::Object(obj).to_string()
}

struct QwenA2uiRenderer;

impl ExtCardRenderer for QwenA2uiRenderer {
    fn namespace(&self) -> &'static str {
        "qwen"
    }

    fn kind(&self) -> &'static str {
        "a2ui"
    }

    fn render<'a>(&self, session: SessionKey, payload: &RawValue) -> El<'a> {
        let Some(model) = parse_qwen_a2ui(payload) else {
            return fallback_ext_card(session, "qwen", "a2ui", payload.get(), None);
        };
        let pill = model
            .subtitle
            .map(|s| neutral_pill(s, false))
            .or_else(|| Some(neutral_pill("a2ui".into(), false)));

        let mut body = column![].spacing(SP2);
        if let Some(text) = model.body {
            body = body.push(prose(&text, fs(T_META), FG_2).wrapping(Wrapping::Word));
        }
        if !model.fields.is_empty() {
            let mut grid = column![].spacing(SP1);
            for f in model.fields {
                grid = grid.push(
                    row![
                        t(f.label, fs(T_CAP), FG_3),
                        space::horizontal(),
                        t(f.value, fs(T_CAP), FG).font(MONO),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                );
            }
            body = body.push(
                container(grid)
                    .padding([SP1 + SP_XS, SP2])
                    .width(Length::Fill)
                    .style(|_| surface(DEPTH, LINE, R_M)),
            );
        }
        if !model.items.is_empty() {
            let mut list = column![].spacing(SP_XS);
            for item in model.items {
                list = list
                    .push(t(format!("- {item}"), fs(T_CAP), FG_2).wrapping(Wrapping::WordOrGlyph));
            }
            if model.truncated_items > 0 {
                list = list.push(t(
                    format!("+{} more", model.truncated_items),
                    fs(T_CAP),
                    FG_3,
                ));
            }
            body = body.push(
                container(list)
                    .padding([SP1 + SP_XS, SP2])
                    .width(Length::Fill)
                    .style(|_| surface(DEPTH, LINE, R_M)),
            );
        }
        if !model.actions.is_empty() {
            let mut btns = row![].spacing(SP2).align_y(Alignment::Center);
            for action in &model.actions {
                let json_payload = a2ui_action_payload(action);
                btns = btns.push(btn(
                    &action.label,
                    action.kind,
                    true,
                    None,
                    ext_command_msg(session.clone(), "qwen", "a2ui", &json_payload),
                ));
            }
            body = body.push(btns.wrap().vertical_spacing(SP1));
        }

        card_shell(ICON_OUTLINE, model.title, pill, body.into())
    }
}

// ---------------------------------------------------------------------------
// Vibe Review (`vibe/review`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct VibeFinding {
    severity: Option<String>,
    location: Option<String>,
    message: String,
}

#[derive(Debug, Clone, PartialEq)]
struct VibeReviewModel {
    title: String,
    status: String,
    summary: Option<String>,
    files_changed: Option<u64>,
    findings: Vec<VibeFinding>,
    truncated_findings: usize,
}

fn parse_vibe_review(raw: &RawValue) -> Option<VibeReviewModel> {
    let val: Value = serde_json::from_str(raw.get()).ok()?;
    let obj = val.as_object()?;
    let title_opt = non_empty_str(obj, &["title"]).map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));
    let status_opt =
        non_empty_str(obj, &["status", "state", "verdict"]).map(|s| truncate_chars(s, 64));
    let summary =
        non_empty_str(obj, &["summary", "message"]).map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));
    let files_changed = obj
        .get("files_changed")
        .or_else(|| obj.get("filesChanged"))
        .and_then(Value::as_u64);

    let mut findings = Vec::new();
    let mut truncated_findings = 0usize;
    for key in ["findings", "hunks", "comments", "issues"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for entry in arr {
                let finding = match entry {
                    Value::String(s) if !s.trim().is_empty() => VibeFinding {
                        severity: None,
                        location: None,
                        message: truncate_chars(s.trim(), MAX_EXT_TEXT_CHARS),
                    },
                    Value::Object(m) => {
                        let msg = non_empty_str(m, &["message", "summary", "title", "description"])
                            .unwrap_or("");
                        if msg.is_empty() {
                            continue;
                        }
                        let severity =
                            non_empty_str(m, &["severity", "level"]).map(|s| truncate_chars(s, 32));
                        let file = non_empty_str(m, &["file", "path"]);
                        let line = m.get("line").and_then(Value::as_u64);
                        let location = match (file, line) {
                            (Some(f), Some(l)) => {
                                Some(truncate_chars(&format!("{f}:{l}"), MAX_EXT_TEXT_CHARS))
                            }
                            (Some(f), None) => Some(truncate_chars(f, MAX_EXT_TEXT_CHARS)),
                            (None, Some(l)) => Some(format!(":{l}")),
                            (None, None) => None,
                        };
                        VibeFinding {
                            severity,
                            location,
                            message: truncate_chars(msg, MAX_EXT_TEXT_CHARS),
                        }
                    }
                    _ => continue,
                };
                if findings.len() < MAX_EXT_ITEMS {
                    findings.push(finding);
                } else {
                    truncated_findings += 1;
                }
            }
        }
    }

    if title_opt.is_none()
        && status_opt.is_none()
        && summary.is_none()
        && files_changed.is_none()
        && findings.is_empty()
    {
        return None;
    }

    Some(VibeReviewModel {
        title: title_opt.unwrap_or_else(|| "Vibe review".into()),
        status: status_opt.unwrap_or_else(|| "pending".into()),
        summary,
        files_changed,
        findings,
        truncated_findings,
    })
}

struct VibeReviewRenderer;

impl ExtCardRenderer for VibeReviewRenderer {
    fn namespace(&self) -> &'static str {
        "vibe"
    }

    fn kind(&self) -> &'static str {
        "review"
    }

    fn render<'a>(&self, session: SessionKey, payload: &RawValue) -> El<'a> {
        let Some(model) = parse_vibe_review(payload) else {
            return fallback_ext_card(session, "vibe", "review", payload.get(), None);
        };
        let meta = match model.files_changed {
            Some(1) => format!("{} · 1 file", model.status),
            Some(n) => format!("{} · {n} files", model.status),
            None => model.status.clone(),
        };
        let pill = Some(neutral_pill(meta, !model.findings.is_empty()));

        let mut body = column![].spacing(SP2);
        if let Some(summary) = model.summary {
            body = body.push(prose(&summary, fs(T_META), FG_2).wrapping(Wrapping::Word));
        }
        if !model.findings.is_empty() {
            let mut list = column![].spacing(SP1);
            for f in model.findings {
                let mut hdr = row![].spacing(SP2).align_y(Alignment::Center);
                let mut has_hdr = false;
                if let Some(sev) = f.severity {
                    hdr = hdr.push(t(sev, fs(T_CAP), FG).font(SANS_SEMI));
                    has_hdr = true;
                }
                if let Some(loc) = f.location {
                    hdr = hdr.push(t(loc, fs(T_CAP), FG_3).font(MONO));
                    has_hdr = true;
                }
                let mut item = column![].spacing(SP_XS);
                if has_hdr {
                    item = item.push(hdr);
                }
                item =
                    item.push(prose(&f.message, fs(T_CAP), FG_2).wrapping(Wrapping::WordOrGlyph));
                list = list.push(item);
            }
            if model.truncated_findings > 0 {
                list = list.push(t(
                    format!("+{} more findings", model.truncated_findings),
                    fs(T_CAP),
                    FG_3,
                ));
            }
            body = body.push(
                container(list)
                    .padding([SP1 + SP_XS, SP2])
                    .width(Length::Fill)
                    .style(|_| surface(DEPTH, LINE, R_M)),
            );
        }

        card_shell(ICON_INFO, model.title, pill, body.into())
    }
}

// ---------------------------------------------------------------------------
// Auggie Enhance Prompt (`_auggie/enhancePrompt`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct AuggieEnhancePromptModel {
    enhanced_prompt: String,
    original_draft: Option<String>,
    request_id: Option<String>,
}

fn parse_auggie_enhance_prompt(raw: &RawValue) -> Option<AuggieEnhancePromptModel> {
    let val: Value = serde_json::from_str(raw.get()).ok()?;
    let obj = val.as_object()?;
    let enhanced = ["enhancedPrompt", "enhanced_prompt", "prompt"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())?;
    let original = non_empty_str(
        obj,
        &["draft", "originalDraft", "original_draft", "original"],
    )
    .map(|s| truncate_chars(s, MAX_EXT_TEXT_CHARS));
    let request_id =
        non_empty_str(obj, &["requestId", "request_id", "id"]).map(|s| truncate_chars(s, 128));
    Some(AuggieEnhancePromptModel {
        enhanced_prompt: enhanced.to_string(),
        original_draft: original,
        request_id,
    })
}

fn auggie_action_payload(
    action: &str,
    enhanced_prompt: Option<&str>,
    request_id: Option<&str>,
) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("action".into(), Value::String(action.to_string()));
    if let Some(prompt) = enhanced_prompt {
        obj.insert("enhancedPrompt".into(), Value::String(prompt.to_string()));
    }
    if let Some(id) = request_id {
        obj.insert("requestId".into(), Value::String(id.to_string()));
    }
    json!(Value::Object(obj)).to_string()
}

struct AuggieEnhancePromptRenderer;

impl ExtCardRenderer for AuggieEnhancePromptRenderer {
    fn namespace(&self) -> &'static str {
        "_auggie"
    }

    fn kind(&self) -> &'static str {
        "enhancePrompt"
    }

    fn render<'a>(&self, session: SessionKey, payload: &RawValue) -> El<'a> {
        let Some(model) = parse_auggie_enhance_prompt(payload) else {
            return fallback_ext_card(session, "_auggie", "enhancePrompt", payload.get(), None);
        };
        let mut body = column![].spacing(SP2);
        if let Some(orig) = model.original_draft {
            body = body
                .push(t(format!("Draft: {orig}"), fs(T_CAP), FG_3).wrapping(Wrapping::WordOrGlyph));
        }
        let preview_truncated = model.enhanced_prompt.chars().count() > MAX_ENHANCED_PROMPT_CHARS;
        let preview = truncate_chars(&model.enhanced_prompt, MAX_ENHANCED_PROMPT_CHARS);
        body = body.push(
            container(prose(&preview, fs(T_META), FG).wrapping(Wrapping::WordOrGlyph))
                .padding([SP1 + SP_XS, SP2])
                .width(Length::Fill)
                .style(|_| surface(DEPTH, LINE, R_M)),
        );
        if preview_truncated {
            body = body.push(t(
                "Preview truncated · Apply uses full prompt",
                fs(T_CAP),
                FG_3,
            ));
        }
        let apply_payload = auggie_action_payload(
            "apply",
            Some(&model.enhanced_prompt),
            model.request_id.as_deref(),
        );
        let dismiss_payload = auggie_action_payload("dismiss", None, model.request_id.as_deref());
        let actions = row![
            btn(
                "Apply",
                Kind::Primary,
                true,
                None,
                ext_command_msg(session.clone(), "_auggie", "enhancePrompt", &apply_payload),
            ),
            btn(
                "Dismiss",
                Kind::Normal,
                true,
                None,
                ext_command_msg(session, "_auggie", "enhancePrompt", &dismiss_payload),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center);
        body = body.push(actions);

        card_shell(
            ICON_SPARK,
            "Enhanced prompt".into(),
            Some(neutral_pill("preview".into(), false)),
            body.into(),
        )
    }
}

/// Default fallback renderer for unrecognized `(namespace, kind)` extension payloads.
pub(super) fn fallback_ext_card<'a>(
    session: SessionKey,
    namespace: &str,
    kind: &str,
    payload: &str,
    scope_id: Option<&str>,
) -> El<'a> {
    let preview: String = payload.chars().take(240).collect();
    let title = format!("{namespace}:{kind}");
    let mut hdr = row![
        icon(ICON_INFO, 13.0, FG_2),
        semi(title, fs(T_META), FG),
        space::horizontal(),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if let Some(scope) = scope_id.filter(|s| !s.is_empty()) {
        hdr = hdr.push(t(format!("scope {scope}"), fs(T_CAP), FG_3).font(MONO));
    }
    let body = column![
        container(
            t(preview, fs(T_CAP), FG_2)
                .font(MONO)
                .wrapping(Wrapping::WordOrGlyph)
        )
        .padding([SP1 + SP_XS, SP2])
        .width(Length::Fill)
        .style(|_| surface(DEPTH, LINE, R_M)),
        row![btn(
            "Acknowledge",
            Kind::Normal,
            true,
            None,
            ext_command_msg(session, namespace, kind, r#"{"action":"ack"}"#),
        )]
        .spacing(SP2)
        .align_y(Alignment::Center),
    ]
    .spacing(SP2);

    container(column![hdr, body].spacing(SP2))
        .padding(SP3)
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE_2, R_L))
        .into()
}

/// Builds an outbound `SessionControl::ExtCommand` UI message.
pub(super) fn ext_command_msg(
    session: SessionKey,
    namespace: &str,
    kind: &str,
    payload: &str,
) -> Msg {
    Msg::Term(TermMsg::FeedExtCommand {
        session,
        namespace: namespace.to_string(),
        kind: kind.to_string(),
        payload: payload.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::acp::AcpProfileCfg;
    use protoagent_core::driver::{DriverAction, DriverCommand, SessionDriver, StartContext};
    use protoagent_protocol::SessionControl;

    fn test_session() -> SessionKey {
        SessionKey {
            node: crate::ids::NodeId::local(),
            id: "s1".into(),
        }
    }

    #[test]
    fn ext_renderers_dispatch_known_and_fallback_unknown() {
        assert_eq!(EXT_RENDERERS.len(), 3);
        assert_eq!(
            find_ext_renderer("qwen", "a2ui").map(|r| (r.namespace(), r.kind())),
            Some(("qwen", "a2ui"))
        );
        assert_eq!(
            find_ext_renderer("vibe", "review").map(|r| (r.namespace(), r.kind())),
            Some(("vibe", "review"))
        );
        assert_eq!(
            find_ext_renderer("_auggie", "enhancePrompt").map(|r| (r.namespace(), r.kind())),
            Some(("_auggie", "enhancePrompt"))
        );
        assert_eq!(
            find_ext_renderer("auggie", "enhancePrompt").map(|r| (r.namespace(), r.kind())),
            Some(("_auggie", "enhancePrompt"))
        );
        assert!(find_ext_renderer("unknown", "widget").is_none());
        assert!(find_ext_renderer("qwen", "unknown").is_none());
    }

    #[test]
    fn ext_parsers_handle_valid_malformed_and_bounded_payloads() {
        // qwen/a2ui valid + bounds + strict style allowlist
        let mut items = Vec::new();
        for i in 0..25 {
            items.push(format!("item-{i}"));
        }
        let mut actions = Vec::new();
        for i in 0..12 {
            actions.push(json!({
                "id": format!("a{i}"),
                "label": format!("Action {i}"),
                "style": if i == 0 { "primary" } else if i == 1 { "danger" } else { "bogus" }
            }));
        }
        let raw_qwen = RawValue::from_string(
            json!({
                "title": "Select Target",
                "subtitle": "ready",
                "body": "Choose an environment.",
                "fields": [{ "label": "region", "value": "eu-west-1" }],
                "items": items,
                "actions": actions
            })
            .to_string(),
        )
        .expect("raw");
        let parsed_qwen = parse_qwen_a2ui(&raw_qwen).expect("qwen parsed");
        assert_eq!(parsed_qwen.title, "Select Target");
        assert_eq!(parsed_qwen.items.len(), MAX_EXT_ITEMS);
        assert_eq!(parsed_qwen.truncated_items, 9);
        assert_eq!(parsed_qwen.actions.len(), MAX_EXT_ACTIONS);
        assert_eq!(parsed_qwen.actions[0].kind, Kind::Primary);
        assert_eq!(parsed_qwen.actions[1].kind, Kind::Danger);
        assert_eq!(parsed_qwen.actions[2].kind, Kind::Normal);

        // vibe/review valid + bounds
        let findings: Vec<Value> = (0..20)
            .map(|i| json!({ "severity": "warn", "file": "src/lib.rs", "line": i + 1, "message": format!("note {i}") }))
            .collect();
        let raw_vibe = RawValue::from_string(
            json!({
                "status": "changes_requested",
                "summary": "Two issues found",
                "files_changed": 3,
                "reviewId": "rev-7",
                "findings": findings
            })
            .to_string(),
        )
        .expect("raw");
        let parsed_vibe = parse_vibe_review(&raw_vibe).expect("vibe parsed");
        assert_eq!(parsed_vibe.findings.len(), MAX_EXT_ITEMS);
        assert_eq!(parsed_vibe.truncated_findings, 4);
        assert_eq!(parsed_vibe.files_changed, Some(3));

        // _auggie/enhancePrompt valid and missing enhancedPrompt rejected
        let raw_auggie = RawValue::from_string(
            json!({
                "draft": "fix bug",
                "enhancedPrompt": "Fix the null handling bug in parser.rs with a unit test.",
                "requestId": "req-1"
            })
            .to_string(),
        )
        .expect("raw");
        let parsed_auggie = parse_auggie_enhance_prompt(&raw_auggie).expect("auggie parsed");
        assert_eq!(parsed_auggie.original_draft.as_deref(), Some("fix bug"));
        assert!(parsed_auggie.enhanced_prompt.contains("parser.rs"));

        let missing_auggie = RawValue::from_string(r#"{"draft":"hi"}"#.into()).expect("raw");
        assert!(parse_auggie_enhance_prompt(&missing_auggie).is_none());

        // Malformed JSON is rejected by RawValue; valid non-object or empty/unrecognized JSON
        // returns None cleanly so render_ext_card falls back to fallback_ext_card.
        assert!(RawValue::from_string("not-json".into()).is_err());
        for bad in ["[]", "null", "42", r#""text""#, "{}", r#"{"unrelated":1}"#] {
            let raw = RawValue::from_string(bad.into()).expect("raw");
            assert!(parse_qwen_a2ui(&raw).is_none());
            assert!(parse_vibe_review(&raw).is_none());
            assert!(parse_auggie_enhance_prompt(&raw).is_none());
        }
    }

    #[test]
    fn render_ext_card_handles_all_renderers_malformed_and_unknown_without_panicking() {
        let s = test_session();
        let _ = render_ext_card(
            s.clone(),
            "qwen",
            "a2ui",
            r#"{"title":"Card","actions":[{"id":"ok","label":"Confirm","style":"primary"}]}"#,
            None,
        );
        let _ = render_ext_card(
            s.clone(),
            "vibe",
            "review",
            r#"{"status":"ok","findings":[{"file":"a.rs","line":1,"message":"check"}]}"#,
            None,
        );
        let _ = render_ext_card(
            s.clone(),
            "_auggie",
            "enhancePrompt",
            r#"{"enhancedPrompt":"Better prompt"}"#,
            None,
        );
        let _ = render_ext_card(s.clone(), "qwen", "a2ui", "{broken json", None);
        let _ = render_ext_card(s, "vendor", "unknown", r#"{"x":1}"#, Some("sub-1"));
    }

    #[test]
    fn ext_command_round_trips_through_protocol_and_acp_driver() {
        let s = test_session();
        let cases = [
            (
                "qwen",
                "a2ui",
                a2ui_action_payload(&A2uiAction {
                    id: "deploy".into(),
                    label: "Deploy".into(),
                    kind: Kind::Primary,
                    payload: Some(json!({ "env": "staging" })),
                }),
                "_qwen/a2ui",
            ),
            (
                "_auggie",
                "enhancePrompt",
                auggie_action_payload("apply", Some("Polished prompt"), Some("req-3")),
                "_auggie/enhancePrompt",
            ),
        ];

        let mut drv = protoagent_core::driver::acp::AcpDriver::new(AcpProfileCfg::default());
        let mut out = Vec::new();
        drv.on_start(&StartContext::default(), &mut out);
        drv.on_stdout(
            br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"t"}}}"#,
            &mut out,
        );
        drv.on_stdout(b"\n", &mut out);
        drv.on_stdout(
            br#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-ext"}}"#,
            &mut out,
        );
        drv.on_stdout(b"\n", &mut out);

        for (ns, kind, payload, expected_method) in cases {
            let msg = ext_command_msg(s.clone(), ns, kind, &payload);
            let Msg::Term(TermMsg::FeedExtCommand {
                namespace,
                kind,
                payload,
                ..
            }) = msg
            else {
                panic!("expected FeedExtCommand");
            };
            let raw = RawValue::from_string(payload).expect("valid raw json");
            let ctrl = SessionControl::ExtCommand {
                namespace,
                kind,
                payload: raw,
            };
            let encoded = serde_json::to_string(&ctrl).expect("encode ExtCommand");
            let decoded: SessionControl =
                serde_json::from_str(&encoded).expect("decode ExtCommand");
            assert_eq!(decoded, ctrl);

            out.clear();
            drv.on_command(DriverCommand::Control { control: decoded }, &mut out);
            let sent: Vec<Value> = out
                .iter()
                .filter_map(|a| match a {
                    DriverAction::WriteStdin { bytes, .. } => serde_json::from_slice(bytes).ok(),
                    _ => None,
                })
                .collect();
            assert_eq!(sent.len(), 1, "expected 1 RPC for {expected_method}");
            assert_eq!(sent[0]["method"], expected_method);
            assert_eq!(sent[0]["params"]["sessionId"], "sid-ext");
        }
    }

    #[test]
    fn auggie_enhance_prompt_apply_preserves_full_prompt_beyond_preview_cap() {
        let full_prompt = "a".repeat(9_000);
        let raw = RawValue::from_string(
            json!({
                "enhancedPrompt": full_prompt,
                "requestId": "req-long"
            })
            .to_string(),
        )
        .expect("raw");
        let parsed = parse_auggie_enhance_prompt(&raw).expect("parsed");
        assert_eq!(parsed.enhanced_prompt.chars().count(), 9_000);
        assert_eq!(
            truncate_chars(&parsed.enhanced_prompt, MAX_ENHANCED_PROMPT_CHARS)
                .chars()
                .count(),
            MAX_ENHANCED_PROMPT_CHARS
        );
        let apply_json = auggie_action_payload(
            "apply",
            Some(&parsed.enhanced_prompt),
            parsed.request_id.as_deref(),
        );
        let apply_val: Value = serde_json::from_str(&apply_json).expect("valid apply json");
        assert_eq!(
            apply_val["enhancedPrompt"]
                .as_str()
                .map(|s| s.chars().count()),
            Some(9_000)
        );
        assert_eq!(
            apply_val["enhancedPrompt"].as_str(),
            Some(full_prompt.as_str())
        );
        let _ = render_ext_card(test_session(), "_auggie", "enhancePrompt", raw.get(), None);
    }
}
