//! ACP feed cards (`A` Calm + `Plan` from `C` Minimal): structured plan checklist on a quiet
//! `2px` rail, blocking cards (`Permission` with dynamic options and neutral `PermissionScope`
//! risk badge, `Elicitation`, `AuthRequired`) as calm `RAISED` cards with a `3px` inset `WAIT`
//! accent bar, `Compaction` divider, `Loop guard` strip, and a docked `RAISED` usage pill.

use super::*;
use components::{
    ICON_GAUGE, ICON_HISTORY, ICON_INFO, ICON_KEY, ICON_OUTLINE, ICON_SHIELD, ICON_WARN,
};
use iced::widget::{column, row};
use protoagent_protocol::control::PermissionScope;
use protoagent_protocol::events::{AuthMethod, PermissionOption, PlanEntry};

fn scope_badge(scope: PermissionScope) -> Option<(&'static str, bool)> {
    match scope {
        PermissionScope::Once => None,
        PermissionScope::CommandPrefix => Some(("prefix", false)),
        PermissionScope::ToolKindSession => Some(("session", false)),
        PermissionScope::WorkspacePersistent => Some(("workspace · persistent", true)),
        PermissionScope::UnknownWide => Some(("wide scope", true)),
    }
}

fn scope_chip<'a>(scope: PermissionScope) -> Option<El<'a>> {
    let (label, risky) = scope_badge(scope)?;
    let border_col = if risky { theme::DECOR } else { LINE_2 };
    let fg = if risky { FG } else { FG_2 };
    let mut r = row![].spacing(SP1).align_y(Alignment::Center);
    if risky {
        r = r.push(icon(ICON_WARN, 11.0, FG_2));
    }
    r = r.push(t(label, fs(T_CAP), fg).font(SANS_SEMI));
    Some(
        container(r)
            .padding([SP_XS, SP2])
            .style(move |_| surface(OVERLAY, border_col, R_PILL))
            .into(),
    )
}

fn accent_bar<'a>(color: iced::Color, width: f32) -> El<'a> {
    container(space::vertical())
        .width(width)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            border: Border {
                radius: R_PILL.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

fn calm_card<'a>(
    wait_accent: bool,
    header_icon: &'static str,
    title: impl Into<String>,
    right_meta: Option<El<'a>>,
    body: El<'a>,
) -> El<'a> {
    let title = title.into();
    let accent = wait_accent.then(|| wait_ring(SessionState::Waiting).unwrap_or(LINE_2));
    let mut hdr = row![
        icon(header_icon, 14.0, FG_2),
        if wait_accent {
            state_word_at(SessionState::Waiting, &title, fs(T_BODY)).wrapping(Wrapping::Word)
        } else {
            semi(title, fs(T_BODY), FG).wrapping(Wrapping::Word)
        },
        space::horizontal(),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if let Some(m) = right_meta {
        hdr = hdr.push(m);
    }
    let inner = container(column![hdr, body].spacing(SP2))
        .padding(SP3)
        .width(Length::Fill);
    let content: El<'a> = match accent {
        Some(col) => row![accent_bar(col, 3.0), inner]
            .height(Length::Shrink)
            .width(Length::Fill)
            .into(),
        None => inner.into(),
    };
    container(content)
        .padding(if accent.is_some() {
            Padding::ZERO.left(SP1).top(SP1).bottom(SP1)
        } else {
            Padding::ZERO
        })
        .width(Length::Fill)
        .style(|_| surface(RAISED, LINE_2, R_L))
        .into()
}

/// Structured ACP plan checklist (`Item::Plan`) rendered on a quiet borderless `2px` rail.
pub(super) fn plan_card<'a>(entries: &[PlanEntry]) -> El<'a> {
    let done = entries
        .iter()
        .filter(|e| e.status == "completed" || e.status == "done")
        .count();
    let meta = t(format!("{done}/{} done", entries.len()), fs(T_CAP), FG_3).font(SANS_SEMI);

    let mut list = column![].spacing(SP1);
    for e in entries {
        let is_done = e.status == "completed" || e.status == "done";
        let is_active = e.status == "in_progress" || e.status == "running";
        let mark: El<'a> = if is_done {
            state_mark(SessionState::Done)
        } else if is_active {
            state_mark(SessionState::Running)
        } else {
            container(space::horizontal())
                .width(14)
                .height(14)
                .style(|_| surface(CANVAS, theme::DECOR, R_PILL))
                .into()
        };
        let label_col = if is_done {
            FG_3
        } else if is_active {
            FG
        } else {
            FG_2
        };
        let mut r = row![mark, t(e.content.clone(), fs(T_META), label_col)]
            .spacing(SP2)
            .align_y(Alignment::Center);
        if let Some(p) = e.priority.as_deref().filter(|p| !p.is_empty()) {
            r = r.push(space::horizontal()).push(t(p, fs(T_CAP), FG_3));
        }
        list = list.push(r);
    }

    let hdr = row![
        icon(ICON_OUTLINE, 13.0, FG_3),
        semi("Plan", fs(T_META), FG_2),
        space::horizontal(),
        meta,
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    row![
        accent_bar(LINE_2, 2.0),
        container(column![hdr, list].spacing(SP1 + SP_XS))
            .padding(Padding::from([SP_XS, SP3]))
            .width(Length::Fill),
    ]
    .height(Length::Shrink)
    .width(Length::Fill)
    .into()
}

/// Dynamic ACP permission card rendered when `Item::Permission.options` is non-empty.
pub(super) fn acp_permission_card<'a>(
    session: SessionKey,
    request_id: &str,
    tool_name: &str,
    target: &str,
    options: &[PermissionOption],
    state: PermissionState,
) -> El<'a> {
    if state != PermissionState::Pending {
        let word = match state {
            PermissionState::Resolved => "answered",
            PermissionState::Cancelled => "cancelled",
            PermissionState::Pending => "",
        };
        return t(format!("{word}: {tool_name} {target}"), fs(T_CAP), FG_3)
            .font(MONO)
            .into();
    }

    let widest_scope = options
        .iter()
        .map(|o| o.scope)
        .max_by_key(|s| match s {
            PermissionScope::Once => 0,
            PermissionScope::CommandPrefix => 1,
            PermissionScope::ToolKindSession => 2,
            PermissionScope::WorkspacePersistent => 3,
            PermissionScope::UnknownWide => 4,
        })
        .unwrap_or(PermissionScope::Once);

    let mut body = column![].spacing(SP2);
    if !target.is_empty() {
        body = body.push(
            container(t(target.to_string(), fs(T_META), FG_2).font(MONO))
                .padding([SP1 + SP_XS, SP2])
                .width(Length::Fill)
                .style(|_| surface(DEPTH, LINE, R_M)),
        );
    }

    let mut buttons = row![].spacing(SP2).align_y(Alignment::Center);
    for opt in options {
        let kind = if opt.kind.starts_with("reject") {
            Kind::Danger
        } else if opt.kind == "allow_once" {
            Kind::Primary
        } else {
            Kind::Normal
        };
        let label = if opt.name.is_empty() {
            opt.option_id.as_str()
        } else {
            opt.name.as_str()
        };
        buttons = buttons.push(btn(
            label,
            kind,
            true,
            None,
            Msg::Term(TermMsg::FeedPermissionSelect {
                session: session.clone(),
                request_id: request_id.to_string(),
                option_id: opt.option_id.clone(),
            }),
        ));
    }
    body = body.push(buttons);

    if widest_scope != PermissionScope::Once {
        let hint = if matches!(
            widest_scope,
            PermissionScope::WorkspacePersistent | PermissionScope::UnknownWide
        ) {
            "Wide grant — saved beyond this turn."
        } else {
            "Scoped grant applies for this session."
        };
        body = body.push(
            row![icon(ICON_SHIELD, 12.0, FG_3), t(hint, fs(T_CAP), FG_3)]
                .spacing(SP1)
                .align_y(Alignment::Center),
        );
    }

    calm_card(
        true,
        ICON_SHIELD,
        format!("Allow {tool_name}?"),
        scope_chip(widest_scope),
        body.into(),
    )
}

/// Structured elicitation prompt (`Item::Elicitation`).
///
/// When `schema.properties` defines fields, renders one `text_input` per property (stored in
/// `drafts` under `"{request_id}\0{key}"`), validates `required` fields, and strictly coerces
/// `integer` / `number` / `boolean` / `string` values before enabling `Submit`.
pub(super) fn elicitation_card<'c, 'e>(
    session: SessionKey,
    request_id: &str,
    message: &str,
    schema: &Value,
    draft_of: impl Fn(&str) -> &'c str,
) -> El<'e> {
    let mut body = column![prose(message, fs(T_BODY), FG)].spacing(SP2);
    let props = schema.get("properties").and_then(Value::as_object);
    let has_props = props.is_some_and(|p| !p.is_empty());

    let validated = if let Some(p) = props.filter(|p| !p.is_empty()) {
        let required: std::collections::HashSet<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut fields = column![].spacing(SP1 + SP_XS);
        for (k, v) in p.iter() {
            let is_req = required.contains(k.as_str());
            let label = if is_req { format!("{k} *") } else { k.clone() };
            let placeholder = v
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| v.get("type").and_then(Value::as_str))
                .unwrap_or("value");
            let field_key = elicitation_field_key(request_id, k);
            let field_val = draft_of(&field_key);
            let draft_session = session.clone();
            fields = fields.push(
                column![
                    t(label, fs(T_CAP), FG_2).font(MONO),
                    iced::widget::text_input(placeholder, field_val)
                        .on_input(move |val| {
                            Msg::Term(TermMsg::FeedElicitationDraft(
                                draft_session.clone(),
                                field_key.clone(),
                                val,
                            ))
                        })
                        .size(fs(T_META))
                        .padding([SP1 + SP_XS, SP2])
                        .style(|_, s| components::input_style(s)),
                ]
                .spacing(SP_XS),
            );
        }
        body = body.push(fields);
        build_elicitation_fields_payload(schema, request_id, &draft_of).map(Some)
    } else {
        let draft = draft_of(request_id);
        let draft_session = session.clone();
        let draft_rid = request_id.to_string();
        body = body.push(
            iced::widget::text_input("Enter response…", draft)
                .on_input(move |v| {
                    Msg::Term(TermMsg::FeedElicitationDraft(
                        draft_session.clone(),
                        draft_rid.clone(),
                        v,
                    ))
                })
                .size(fs(T_META))
                .padding([SP1 + SP_XS, SP2])
                .style(|_, s| components::input_style(s)),
        );
        if draft.is_empty() {
            Ok(None)
        } else {
            build_elicitation_payload(schema, draft).map(Some)
        }
    };

    let (submit_content, validation_err) = match validated {
        Ok(v) => (v, None),
        Err(e) => (None, Some(e)),
    };
    let submit_enabled = validation_err.is_none();
    if has_props {
        if let Some(err) = validation_err {
            body = body.push(t(err, fs(T_CAP), FG_3));
        }
    } else if let Some(err) = validation_err {
        body = body.push(t(err, fs(T_CAP), FG_3));
    }
    let submit_msg = submit_enabled.then(|| {
        Msg::Term(TermMsg::FeedElicitationReply {
            session: session.clone(),
            request_id: request_id.to_string(),
            action: "accept".to_string(),
            content: submit_content.clone(),
        })
    });
    body = body.push(
        row![
            btn(
                "Submit",
                Kind::Primary,
                submit_enabled,
                None,
                Msg::Term(TermMsg::FeedElicitationReply {
                    session: session.clone(),
                    request_id: request_id.to_string(),
                    action: "accept".to_string(),
                    content: submit_content,
                }),
            )
            .on_press_maybe(submit_msg),
            btn(
                "Decline",
                Kind::Normal,
                true,
                None,
                Msg::Term(TermMsg::FeedElicitationReply {
                    session,
                    request_id: request_id.to_string(),
                    action: "decline".to_string(),
                    content: None,
                }),
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    );

    calm_card(
        true,
        ICON_INFO,
        "Input requested",
        Some(t("elicitation", fs(T_CAP), FG_3).font(MONO).into()),
        body.into(),
    )
}

/// Authentication required prompt (`Item::AuthRequired`).
pub(super) fn auth_required_card<'a>(
    session: SessionKey,
    message: &str,
    auth_methods: &[AuthMethod],
    terminal_cmd: Option<&str>,
) -> El<'a> {
    let mut body = column![prose(message, fs(T_META), FG_2)].spacing(SP2);

    if let Some(cmd) = terminal_cmd.filter(|c| !c.is_empty()) {
        body = body.push(
            mouse_area(
                container(
                    row![
                        icon(ICON_TERM, 12.0, FG_3),
                        t(cmd.to_string(), fs(T_META), FG).font(MONO),
                        space::horizontal(),
                        t("copy", fs(T_CAP), FG_3),
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                )
                .padding([SP1 + SP_XS, SP2])
                .width(Length::Fill)
                .style(|_| surface(DEPTH, LINE, R_M)),
            )
            .on_press(Msg::Term(TermMsg::FeedCopy(cmd.to_string()))),
        );
    }

    let mut buttons = row![].spacing(SP2).align_y(Alignment::Center);
    if auth_methods.is_empty() {
        buttons = buttons.push(btn(
            "Authenticate",
            Kind::Primary,
            true,
            None,
            Msg::Term(TermMsg::FeedAuthenticate {
                session,
                method_id: "default".to_string(),
            }),
        ));
    } else {
        for (i, m) in auth_methods.iter().take(3).enumerate() {
            let label = if m.name.is_empty() {
                m.id.as_str()
            } else {
                m.name.as_str()
            };
            buttons = buttons.push(btn(
                label,
                if i == 0 { Kind::Primary } else { Kind::Normal },
                true,
                None,
                Msg::Term(TermMsg::FeedAuthenticate {
                    session: session.clone(),
                    method_id: m.id.clone(),
                }),
            ));
        }
    }
    body = body.push(buttons);

    calm_card(
        true,
        ICON_KEY,
        "Authentication required",
        Some(t("login needed", fs(T_CAP), FG_3).into()),
        body.into(),
    )
}

/// Compaction divider (`Compaction` notice).
pub(super) fn compaction_divider<'a>(text: &str) -> El<'a> {
    let rule = || {
        container(space::horizontal())
            .height(1)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(LINE)),
                ..Default::default()
            })
    };
    let center = row![
        icon(ICON_HISTORY, 12.0, FG_3),
        t(text.to_string(), fs(T_CAP), FG_3),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center);
    row![rule(), center, rule()]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
}

/// LoopDetector warning banner (`Loop guard` notice).
pub(super) fn loop_warning_card<'a>(session: SessionKey, text: &str) -> El<'a> {
    let body = row![
        icon(ICON_WARN, 14.0, FG_2),
        t(text.to_string(), fs(T_META), FG)
            .wrapping(Wrapping::Word)
            .width(Length::Fill),
        btn(
            "Stop",
            Kind::Danger,
            true,
            None,
            Msg::Term(TermMsg::FeedStop(session)),
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    container(
        row![
            accent_bar(theme::DECOR, 3.0),
            container(body).padding([SP2, SP3]).width(Length::Fill),
        ]
        .height(Length::Shrink)
        .width(Length::Fill),
    )
    .padding(Padding::ZERO.left(SP1).top(SP1).bottom(SP1))
    .width(Length::Fill)
    .style(|_| surface(RAISED, theme::DECOR, R_L))
    .into()
}

pub(super) fn elicitation_field_key(request_id: &str, field: &str) -> String {
    format!("{request_id}\0{field}")
}

fn coerce_schema_field(
    props: Option<&serde_json::Map<String, Value>>,
    key: &str,
    raw: &str,
) -> Result<Value, String> {
    let ty = props
        .and_then(|p| p.get(key))
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str);
    match ty {
        Some("integer") => raw
            .trim()
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| format!("`{key}` must be an integer")),
        Some("number") => raw
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| format!("`{key}` must be a number")),
        Some("boolean") => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Value::Bool(true)),
            "false" | "0" | "no" => Ok(Value::Bool(false)),
            _ => Err(format!("`{key}` must be true or false")),
        },
        _ => Ok(Value::String(raw.to_string())),
    }
}

/// Builds and validates a schema-typed JSON object from per-field elicitation inputs.
pub(super) fn build_elicitation_fields_payload<'a>(
    schema: &Value,
    request_id: &str,
    draft_of: &impl Fn(&str) -> &'a str,
) -> Result<Value, String> {
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| "schema has no properties".to_string())?;
    let required: std::collections::HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut map = serde_json::Map::new();
    for key in props.keys() {
        let field_key = elicitation_field_key(request_id, key);
        let raw = draft_of(&field_key);
        if raw.trim().is_empty() {
            if required.contains(key.as_str()) {
                return Err(format!("`{key}` is required"));
            }
            continue;
        }
        map.insert(key.clone(), coerce_schema_field(Some(props), key, raw)?);
    }
    if map.is_empty() && !required.is_empty() {
        return Err("fill required fields before submitting".into());
    }
    Ok(Value::Object(map))
}

/// Builds a schema-typed elicitation response payload from the user's draft text.
///
/// Supports:
/// - A raw JSON object (`{"region":"us-east-1","timeout_s":30}`)
/// - Multi-field newline-separated `key=value` lines (commas inside values like `region=a,b` stay
///   intact), strictly coerced by `schema.properties[k].type` (`integer`, `number`, `boolean`,
///   `string`)
/// - Single-property schemas strictly coerced from the plain draft string
/// - Fallback `{ "value": draft }` only when the schema declares no `properties`
pub(super) fn build_elicitation_payload(schema: &Value, draft: &str) -> Result<Value, String> {
    let props = schema.get("properties").and_then(Value::as_object);
    if let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(draft) {
        return Ok(parsed);
    }
    if let Some(p) = props {
        if p.len() == 1 {
            if let Some(key) = p.keys().next() {
                let raw = draft
                    .trim()
                    .strip_prefix(&format!("{key}="))
                    .unwrap_or(draft);
                return Ok(serde_json::json!({ key: coerce_schema_field(props, key, raw)? }));
            }
        }
        if !p.is_empty() {
            let mut map = serde_json::Map::new();
            for line in draft.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some((k, v)) = trimmed.split_once('=') else {
                    return Err("enter one key=value per line or a JSON object".into());
                };
                let key = k.trim();
                if key.is_empty() {
                    return Err("field name cannot be empty".into());
                }
                if !p.contains_key(key) {
                    return Err(format!("unknown field `{key}`"));
                }
                map.insert(key.to_string(), coerce_schema_field(props, key, v.trim())?);
            }
            if map.is_empty() {
                return Err("enter one key=value per line or a JSON object".into());
            }
            return Ok(Value::Object(map));
        }
    }
    Ok(serde_json::json!({ "value": draft }))
}

/// Token, cache hit-ratio, and estimated USD cost pill docked above the composer.
pub(super) fn usage_pill<'a>(
    tokens_str: Option<&str>,
    cache_pct: Option<u8>,
    cost_usd: f64,
    est: bool,
) -> Option<El<'a>> {
    let mut r = row![icon(ICON_GAUGE, 12.0, FG_3)]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center);
    let mut any = false;
    if let Some(tok) = tokens_str {
        r = r.push(t(tok.to_string(), fs(T_CAP), FG_2).font(MONO));
        any = true;
    }
    if let Some(pct) = cache_pct {
        if any {
            r = r.push(t("·", fs(T_CAP), FG_3));
        }
        r = r.push(t(format!("{pct}% cache"), fs(T_CAP), FG_2).font(MONO));
        any = true;
    }
    if cost_usd > 0.0 {
        if any {
            r = r.push(t("·", fs(T_CAP), FG_3));
        }
        let cost_s = if est {
            format!("~${cost_usd:.4}")
        } else {
            format!("${cost_usd:.4}")
        };
        r = r.push(t(cost_s, fs(T_CAP), FG_2).font(MONO));
        any = true;
    }
    if !any {
        return None;
    }
    let pill = container(r)
        .padding([SP_XS, SP2])
        .style(|_| surface(RAISED, LINE_2, R_PILL));
    Some(
        container(row![space::horizontal(), pill].width(Length::Fill))
            .padding(Padding::from([SP1, SP4]))
            .width(Length::Fill)
            .max_width(read_width() + 2.0 * SP4)
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_elicitation_payload_coerces_types_and_multi_field() {
        let single_int = serde_json::json!({
            "properties": { "timeout_s": { "type": "integer" } }
        });
        assert_eq!(
            build_elicitation_payload(&single_int, "30"),
            Ok(serde_json::json!({ "timeout_s": 30 }))
        );
        assert!(build_elicitation_payload(&single_int, "abc").is_err());

        let single_bool = serde_json::json!({
            "properties": { "confirm": { "type": "boolean" } }
        });
        assert_eq!(
            build_elicitation_payload(&single_bool, "true"),
            Ok(serde_json::json!({ "confirm": true }))
        );

        let multi = serde_json::json!({
            "properties": {
                "region": { "type": "string" },
                "timeout_s": { "type": "integer" },
                "dry_run": { "type": "boolean" }
            }
        });
        assert_eq!(
            build_elicitation_payload(&multi, "region=a,b\ntimeout_s=45\ndry_run=false"),
            Ok(serde_json::json!({
                "region": "a,b",
                "timeout_s": 45,
                "dry_run": false
            }))
        );
        assert!(build_elicitation_payload(&multi, "plain text without equals").is_err());
        assert!(build_elicitation_payload(&multi, "regoin=us-east-1").is_err());
        assert_eq!(
            build_elicitation_payload(&multi, r#"{"region":"eu-central-1","timeout_s":15}"#),
            Ok(serde_json::json!({ "region": "eu-central-1", "timeout_s": 15 }))
        );
    }

    #[test]
    fn build_elicitation_fields_payload_validates_required_and_coerces_types() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["region"],
            "properties": {
                "region": { "type": "string" },
                "timeout_s": { "type": "integer" },
                "dry_run": { "type": "boolean" }
            }
        });
        let mut drafts = BTreeMap::new();
        assert!(build_elicitation_fields_payload(&schema, "r1", &|k| {
            drafts.get(k).map_or("", String::as_str)
        })
        .is_err());

        drafts.insert(elicitation_field_key("r1", "region"), "a,b".into());
        drafts.insert(elicitation_field_key("r1", "timeout_s"), "abc".into());
        assert!(build_elicitation_fields_payload(&schema, "r1", &|k| {
            drafts.get(k).map_or("", String::as_str)
        })
        .is_err());

        drafts.insert(elicitation_field_key("r1", "timeout_s"), "45".into());
        drafts.insert(elicitation_field_key("r1", "dry_run"), "true".into());
        assert_eq!(
            build_elicitation_fields_payload(&schema, "r1", &|k| {
                drafts.get(k).map_or("", String::as_str)
            }),
            Ok(serde_json::json!({
                "region": "a,b",
                "timeout_s": 45,
                "dry_run": true
            }))
        );
    }
}
