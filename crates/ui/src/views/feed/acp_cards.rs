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
        buttons = buttons.push(btn(label, kind, true, None, Msg::Noop));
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
pub(super) fn elicitation_card<'a>(message: &str, schema: &Value) -> El<'a> {
    let mut body = column![prose(message, fs(T_BODY), FG)].spacing(SP2);

    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        let mut fields = column![].spacing(SP1);
        for (k, v) in props.iter().take(4) {
            let desc = v
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| v.get("type").and_then(Value::as_str))
                .unwrap_or("text");
            fields = fields.push(
                container(
                    row![
                        t(k.clone(), fs(T_CAP), FG_2).font(MONO),
                        space::horizontal(),
                        t(desc.to_string(), fs(T_CAP), FG_3),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([SP1 + SP_XS, SP2])
                .width(Length::Fill)
                .style(|_| surface(DEPTH, LINE, R_S)),
            );
        }
        body = body.push(fields);
    }

    body = body.push(
        row![
            btn("Submit", Kind::Primary, true, None, Msg::Noop),
            btn("Decline", Kind::Normal, true, None, Msg::Noop),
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
    message: &str,
    auth_methods: &[AuthMethod],
    terminal_cmd: Option<&str>,
) -> El<'a> {
    let mut body = column![prose(message, fs(T_META), FG_2)].spacing(SP2);

    if let Some(cmd) = terminal_cmd.filter(|c| !c.is_empty()) {
        body = body.push(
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
        );
    }

    let mut buttons = row![].spacing(SP2).align_y(Alignment::Center);
    if auth_methods.is_empty() {
        buttons = buttons.push(btn("Authenticate", Kind::Primary, true, None, Msg::Noop));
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
                Msg::Noop,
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
pub(super) fn loop_warning_card<'a>(text: &str) -> El<'a> {
    let body = row![
        icon(ICON_WARN, 14.0, FG_2),
        t(text.to_string(), fs(T_META), FG)
            .wrapping(Wrapping::Word)
            .width(Length::Fill),
        btn("Stop", Kind::Danger, true, None, Msg::Noop),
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
