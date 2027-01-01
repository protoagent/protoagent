//! Bidirectional pluggable UI card renderers for `CanonicalEvent::Ext` (`Item::Ext`) events.
//!
//! Static registry [`EXT_RENDERERS`] is checked before falling back to [`fallback_ext_card`].
//! Interactive extension actions dispatch outbound `SessionControl::ExtCommand` via
//! [`TermMsg::FeedExtCommand`].

use super::*;
use components::{btn, icon, semi, surface, t, Kind, ICON_INFO};
use iced::widget::{column, row};
use serde_json::value::RawValue;

/// Pluggable card renderer for a specific vendor extension `(namespace, kind)`.
pub trait ExtCardRenderer: Send + Sync {
    fn namespace(&self) -> &'static str;
    fn kind(&self) -> &'static str;
    fn render<'a>(&self, session: SessionKey, payload: &RawValue) -> El<'a>;
}

/// Static registry checked before falling back to [`fallback_ext_card`].
pub const EXT_RENDERERS: &[&dyn ExtCardRenderer] = &[
    // e.g. &QwenA2uiRenderer, &VibeReviewRenderer
];

/// Renders an `Item::Ext` event via [`EXT_RENDERERS`] or [`fallback_ext_card`].
pub(super) fn render_ext_card<'a>(
    session: SessionKey,
    namespace: &str,
    kind: &str,
    payload: &str,
    scope_id: Option<&str>,
) -> El<'a> {
    if let Some(renderer) = EXT_RENDERERS
        .iter()
        .find(|r| r.namespace() == namespace && r.kind() == kind)
    {
        if let Ok(raw) = serde_json::from_str::<Box<RawValue>>(payload) {
            return renderer.render(session, raw.as_ref());
        }
    }
    fallback_ext_card(session, namespace, kind, payload, scope_id)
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
