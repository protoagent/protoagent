//! Fleet views (docs/ui/FLEET-DESIGN.md, mockup docs/ui/mockup/fleet.html): the node screen,
//! the add-node / remove / new-session dialogs, the pane hold card and the toast.

use super::*;
use crate::app::{
    AddNode, Dialog, FleetMsg, NewProjectForm, ADD_INPUT, LOOK_INPUT, NEW_INPUT, PROJECTS_INPUT,
    PROJECT_NAME_INPUT, PROJECT_NEW_FOLDER_INPUT,
};
use crate::NodeId;
use components::{
    area, boxed, btn, hline, kbd, label, node_mark, node_word, notice, semi, session_row, step, t,
    Kind, NodeTone, Part, RowCtx, Var,
};
use iced::widget::{column, mouse_area, opaque, text_input};
use protoagent_core::client::nodes::{NodeState, Step};
use protoagent_protocol::Machine;
use protoagent_ui_lib::model::SessionState;
use theme::{
    CANVAS, FG, FG_2, FG_3, H_CTL, LINE, LINE_2, MONO, MONO_SEMI, OVERLAY, RAISED, R_L, R_M, SP1,
    SP2, SP3, SP4, SP5, SP_S, T_BODY, T_META, T_PAGE, T_TITLE,
};

mod agents;
mod node;
pub(super) use node::*;
mod dialogs;
use dialogs::*;
mod new_session;
use new_session::*;
mod projects;
use projects::*;

/// How a node's state reads everywhere: tone, the word, the rail's "why".
pub(super) struct Look {
    pub tone: NodeTone,
    pub word: String,
    /// rail: right of the host; empty when nothing is to say
    pub why: String,
    pub live: bool,
}

pub(super) fn look(app: &App, id: &NodeId) -> Look {
    if id.is_local() {
        return if app.local().ok {
            Look {
                tone: NodeTone::Ok,
                word: "connected".into(),
                why: "this machine".into(),
                live: true,
            }
        } else {
            Look {
                tone: NodeTone::Err,
                word: "daemon stopped".into(),
                why: "daemon stopped".into(),
                live: false,
            }
        };
    }
    let Some(v) = app.fl.fleet.get(id) else {
        return Look {
            tone: NodeTone::Quiet,
            word: "removed".into(),
            why: "removed".into(),
            live: false,
        };
    };
    let tone = match &v.state {
        NodeState::Connected => NodeTone::Ok,
        s if s.needs_user() => NodeTone::Err,
        _ => NodeTone::Quiet,
    };
    let word = v.state.word().to_string();
    let why = match &v.state {
        NodeState::Connected => String::new(),
        _ => word.clone(),
    };
    Look {
        tone,
        word,
        why,
        live: v.live(),
    }
}

/// The install command the notices show: the CLI and the daemon, from the repository.
/// `cargo install` puts both in `~/.cargo/bin`, next to each other, as the CLI expects.
pub(super) fn install_cmd(host: &str) -> String {
    format!(
        "ssh {host} cargo install --locked --git https://github.com/protoagent/protoagent protoagent-cli protoagent-daemon"
    )
}

/// Compact single-row status strip for transient/manual-reconnect node states on the Node screen,
/// where the header owns the Primary `Connect` button.
pub(super) fn offline_strip<'a>(st: &NodeState) -> Option<El<'a>> {
    let now = data::now_secs();
    let inner = match st {
        NodeState::Reconnecting {
            retry_at, error, ..
        } => {
            let mut inner = row![
                node_mark(NodeTone::Quiet),
                t(
                    format!(
                        "The tunnel dropped; trying once more in {}s",
                        (*retry_at as i64 - now).max(0)
                    ),
                    T_META,
                    FG_2
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            let err = last_error_line(error);
            if !err.is_empty() {
                inner = inner.push(t("·", T_META, FG_3)).push(components::fit(
                    err.to_string(),
                    T_META,
                    FG_3,
                    MONO,
                ));
            }
            inner
        }
        NodeState::Offline { error, last_seen } => {
            let err = last_error_line(error);
            let mut inner = row![node_mark(NodeTone::Quiet)]
                .spacing(SP2)
                .align_y(Alignment::Center);
            if *last_seen > 0 {
                inner = inner.push(t(
                    format!("Last seen {}", data::rel_secs(*last_seen as i64)),
                    T_META,
                    FG_2,
                ));
                if !err.is_empty() {
                    inner = inner.push(t("·", T_META, FG_3));
                }
            }
            if !err.is_empty() {
                inner = inner.push(components::fit(err.to_string(), T_META, FG_3, MONO));
            } else if *last_seen == 0 {
                inner = inner.push(t(
                    "Unreachable · reconnect manually when the node is available.",
                    T_META,
                    FG_3,
                ));
            }
            inner
        }
        _ => return None,
    };
    Some(
        boxed(inner, RAISED, LINE, R_M)
            .padding([SP2, SP3])
            .width(Length::Fill)
            .into(),
    )
}

/// The StateBlock of a node that is not fine, None when it is. `retry` is "Test again".
pub(super) fn problem<'a>(host: &str, st: &NodeState, retry: Msg) -> Option<El<'a>> {
    let shell = |label: String| {
        (
            label,
            Kind::Primary,
            Msg::Fleet(FleetMsg::Shell(host.into())),
        )
    };
    let again = ("Test again".to_string(), Kind::Normal, retry);
    let now = data::now_secs();
    Some(match st {
        NodeState::Connected | NodeState::Connecting => return None,
        NodeState::Reconnecting {
            retry_at, error, ..
        } => {
            let mut parts = vec![Part::Text(format!(
                "The tunnel dropped; trying once more in {}s. Agents keep running on the node.",
                (*retry_at as i64 - now).max(0)
            ))];
            let err = error.trim();
            if !err.is_empty() {
                parts.push(Part::Cmd(err.to_string()));
            }
            notice(
                false,
                Some(NodeTone::Quiet),
                format!("Reconnecting to {host}"),
                parts,
                vec![again],
            )
        }
        NodeState::Offline { error, last_seen } => {
            let err = error.trim();
            let parts = if err.is_empty() {
                vec![Part::Text("The node did not answer.".into())]
            } else {
                vec![Part::Cmd(err.to_string())]
            };
            notice(
                false,
                Some(NodeTone::Quiet),
                if *last_seen > 0 {
                    format!(
                        "{host} is offline · last seen {}",
                        data::rel_secs(*last_seen as i64)
                    )
                } else {
                    format!("{host} is unreachable")
                },
                parts,
                vec![again],
            )
        }
        NodeState::AuthFailed { error } => {
            notice(
                true,
                Some(NodeTone::Err),
                format!("{host} refused the key"),
                vec![
                Part::Cmd(error.clone()),
                Part::Text(
                    "protoagent runs ssh in batch mode: no password prompts. Load the key into \
                     your agent or install it on the node:"
                        .into(),
                ),
                Part::Cmd(format!("ssh-add ~/.ssh/id_ed25519      # or: ssh-copy-id {host}")),
            ],
                vec![again],
            )
        }
        NodeState::HostKeyUnknown { error } => notice(
            false,
            Some(NodeTone::Quiet),
            format!("{host} is not in known_hosts"),
            vec![
                Part::Text(
                    "protoagent never accepts a host key itself. Check the fingerprint ssh shows \
                     with whoever runs the server, then connect once in a shell and answer “yes”."
                        .into(),
                ),
                Part::Cmd(error.clone()),
            ],
            vec![shell(format!("Open shell: ssh {host}")), again],
        ),
        NodeState::NoProtoagent { error } => notice(
            true,
            Some(NodeTone::Err),
            "protoagent is not on the node's PATH".into(),
            vec![
                Part::Cmd(error.clone()),
                Part::Text(format!(
                    "Install it on {host}. Non-interactive ssh must find it, so ~/.cargo/bin has \
                     to be on PATH from ~/.bashrc before its interactive check."
                )),
                Part::Cmd(install_cmd(host)),
            ],
            vec![
                (
                    "Copy command".into(),
                    Kind::Primary,
                    Msg::Window(WindowMsg::CopyText(install_cmd(host), "command copied")),
                ),
                (
                    format!("Open shell on {host}"),
                    Kind::Normal,
                    Msg::Fleet(FleetMsg::Shell(host.into())),
                ),
                again,
            ],
        ),
        NodeState::Outdated {
            node_version,
            node_proto,
        } => {
            let ours = protoagent_protocol::PROTO_VERSION;
            let newer = node_proto.is_some_and(|p| p > ours);
            let v = if node_version.is_empty() {
                "protoagent".to_string()
            } else {
                format!("protoagent {node_version}")
            };
            let theirs = node_proto.map_or("an older one".into(), |p| p.to_string());
            notice(
                true,
                Some(NodeTone::Err),
                if newer {
                    format!("{v} on {host} is newer than this app")
                } else {
                    format!("{v} on {host} is too old")
                },
                vec![
                    Part::Text(if newer {
                        format!("This app speaks protocol {ours}, the node speaks {theirs}. Update this machine, or install the same version on the node:")
                    } else {
                        format!("This app speaks protocol {ours}, the node speaks {theirs}. Update it on the node:")
                    }),
                    Part::Cmd(install_cmd(host)),
                ],
                vec![
                    (
                        "Copy command".into(),
                        Kind::Primary,
                        Msg::Window(WindowMsg::CopyText(install_cmd(host), "command copied")),
                    ),
                    again,
                ],
            )
        }
    })
}

/// A dimmed copy of `el`: CANVAS at half alpha over it (`opacity: .5` on the canvas).
pub(super) fn dim<'a>(el: El<'a>, on: bool) -> El<'a> {
    if !on {
        return el;
    }
    iced::widget::Stack::with_children([
        el,
        container(space::horizontal())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(CANVAS.scale_alpha(0.5).into()),
                ..Default::default()
            })
            .into(),
    ])
    .into()
}

// ═══ dialogs (fleet/dialogs.rs, fleet/new_session.rs, fleet/projects.rs) ═══

pub fn dialog(app: &App) -> Option<El<'_>> {
    Some(match app.fl.dialog.as_ref()? {
        Dialog::Add(a) => add_dialog(app, a),
        Dialog::Remove(id) => remove_dialog(app, id),
        Dialog::Look { id, label, icon } => look_dialog(id, label, icon),
        Dialog::NewSession { filter, sel, setup } => new_session(app, filter, *sel, *setup),
        Dialog::Projects {
            filter,
            sel,
            create,
        } => projects_dialog(app, filter, *sel, create.as_ref()),
    })
}

// ═══ terminal: hold and where ═══

fn last_error_line(error: &str) -> &str {
    error
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

fn short_error(error: &str) -> &str {
    let line = last_error_line(error);
    line.rsplit(':')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(line)
}

fn offline_summary(state: &NodeState) -> String {
    match state {
        NodeState::Offline { error, last_seen } => {
            let short = short_error(error);
            if *last_seen > 0 {
                format!("Last seen {} · {short}", data::rel_secs(*last_seen as i64))
            } else if short.is_empty() {
                "Node is unreachable.".into()
            } else {
                short.to_string()
            }
        }
        NodeState::Connecting => "Opening SSH tunnel…".into(),
        NodeState::Reconnecting { retry_at, .. } => format!(
            "The tunnel dropped; trying once more in {}s.",
            (*retry_at as i64 - data::now_secs()).max(0)
        ),
        s => {
            let detail = s.detail();
            let short = short_error(&detail);
            if short.is_empty() {
                format!("Node needs attention: {}.", s.word())
            } else {
                short.to_string()
            }
        }
    }
}

/// PaneHold: the tunnel of this pane's node is down; output stays frozen under a scrim,
/// typing is blocked until it is back (decision 2: not buffered).
pub(super) fn hold<'a>(app: &'a App, session: &SessionKey) -> Option<El<'a>> {
    let node = &session.node;
    let v = app.fl.fleet.get(node)?;
    if v.live() {
        return None;
    }
    let host = app.node_host(node);
    let summary = offline_summary(&v.state);
    let close = btn(
        "Close tab",
        Kind::Quiet,
        true,
        None,
        Msg::Pane(PaneMsg::Close(Some(session.clone()))),
    );
    let details = |kind: Kind| {
        btn(
            "Node details",
            kind,
            true,
            None,
            Msg::Fleet(FleetMsg::Open(node.clone())),
        )
    };
    let (title, meta, actions) = match &v.state {
        NodeState::Connected => return None,
        NodeState::Offline { .. } => (
            format!("{host} is offline"),
            "Typing is paused until reconnected.",
            row![
                btn(
                    "Connect",
                    Kind::Primary,
                    true,
                    None,
                    Msg::Fleet(FleetMsg::Retry(node.clone()))
                ),
                details(Kind::Quiet),
                close,
            ]
            .spacing(SP2),
        ),
        NodeState::Connecting => (
            format!("Connecting to {host}…"),
            "Typing is paused until connected.",
            row![details(Kind::Quiet), close].spacing(SP2),
        ),
        NodeState::Reconnecting { .. } => (
            format!("Reconnecting to {host}…"),
            "Typing is paused until connected.",
            row![
                btn(
                    "Connect",
                    Kind::Primary,
                    true,
                    None,
                    Msg::Fleet(FleetMsg::Retry(node.clone()))
                ),
                details(Kind::Quiet),
                close,
            ]
            .spacing(SP2),
        ),
        s @ (NodeState::AuthFailed { .. }
        | NodeState::HostKeyUnknown { .. }
        | NodeState::NoProtoagent { .. }
        | NodeState::Outdated { .. }) => (
            format!("{host}: {}", s.word()),
            "Typing is paused until fixed.",
            row![details(Kind::Primary), close].spacing(SP2),
        ),
    };
    let card = boxed(
        column![
            row![node_mark(NodeTone::Quiet), semi(title, T_TITLE, FG)]
                .spacing(SP2)
                .align_y(Alignment::Center),
            components::fit(summary, T_BODY, FG_2, theme::SANS),
            t(meta, T_META, FG_3),
            actions,
        ]
        .spacing(SP2),
        OVERLAY,
        LINE_2,
        R_L,
    )
    .padding(SP4)
    .width(380);
    Some(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .center(Length::Fill)
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            })
            .into(),
    )
}

/// A remote node that is not live: its state word ("offline"), shown beside its glyph.
pub(super) fn where_text(app: &App, node: &NodeId) -> Option<&'static str> {
    let v = app.fl.fleet.get(node)?;
    (!v.live()).then(|| v.state.word())
}

/// Width in px of `node_glyph(app, node, size, _)`, or `0.0` when `node_glyph` returns `None`.
pub(super) fn node_glyph_width(app: &App, node: &NodeId, size: f32) -> f32 {
    if !node.is_local() && app.fl.fleet.get(node).is_none() {
        return 0.0;
    }
    let (_, icon) = app.node_look(node);
    match components::node_icon(icon) {
        Some(_) => size,
        None if node.is_local() => 0.0,
        None => {
            let letter = (app.node_host(node).chars().next()).map(|c| c.to_uppercase().to_string());
            components::text_width(letter.as_deref().unwrap_or(""), T_META, theme::MONO_SEMI)
        }
    }
}

/// A node's mark at `size`: its icon (`NODE_ICONS`), else a remote's first letter of its name.
/// None on this machine without an icon, and on an unknown node.
pub(crate) fn node_glyph<'a>(
    app: &App,
    node: &NodeId,
    size: f32,
    color: iced::Color,
) -> Option<El<'a>> {
    if !node.is_local() {
        app.fl.fleet.get(node)?;
    }
    let (_, icon) = app.node_look(node);
    let mark: El = match components::node_icon(icon) {
        Some(svg) => components::icon(svg, size, color),
        None if node.is_local() => return None,
        None => {
            let letter = (app.node_host(node).chars().next()).map(|c| c.to_uppercase().to_string());
            t(letter.unwrap_or_default(), T_META, color)
                .font(theme::MONO_SEMI)
                .into()
        }
    };
    Some(container(mark).center(size).into())
}

/// Non-live state label for a remote node's tooltip; `None` for local or live nodes.
fn node_tooltip_state(fleet: &crate::fleet::Fleet, node: &NodeId) -> Option<&'static str> {
    if node.is_local() {
        return None;
    }
    match fleet.get(node) {
        None => Some("removed"),
        Some(v) => (!v.live()).then(|| v.state.word()),
    }
}

/// Hover tooltip for a node icon: `"Runs on <host>"` plus non-live state when applicable.
pub(super) fn node_tooltip<'a>(
    app: &'a App,
    node: &NodeId,
    content: El<'a>,
    pos: iced::widget::tooltip::Position,
) -> El<'a> {
    let state = node_tooltip_state(&app.fl.fleet, node);
    let mut tip = row![
        t("Runs on", T_META, FG_2),
        t(app.node_host(node), T_META, FG).font(MONO)
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    if let Some(st) = state {
        tip = tip.push(t(format!("· {st}"), T_META, FG_3));
    }
    let tip_box = boxed(container(tip).padding([SP1, SP2]), OVERLAY, LINE_2, R_M);
    iced::widget::tooltip(content, tip_box, pos)
        .gap(SP1)
        .snap_within_viewport(true)
        .into()
}

/// Header: "● 3 of 4 nodes"; a click sends `msg` (the halt popover, which leads to `worst_node`).
pub(super) fn nodes_button(app: &App, msg: Msg) -> El<'_> {
    let looks = looks(app);
    let up = looks.iter().filter(|(_, l)| l.live).count();
    let tone = if looks.iter().any(|(_, l)| l.tone == NodeTone::Err) {
        NodeTone::Err
    } else if up == looks.len() {
        NodeTone::Ok
    } else {
        NodeTone::Quiet
    };
    area(
        row![
            node_mark(tone),
            t(
                match app.halted_nodes().len() {
                    0 => format!("{up} of {} nodes", looks.len()),
                    _ if app.halted() => format!("{up} of {} nodes · all stopped", looks.len()),
                    k => format!("{up} of {} nodes · {k} stopped", looks.len()),
                },
                T_META,
                FG_2
            )
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding([SP1, SP2]),
        false,
        msg,
    )
    .into()
}

fn looks(app: &App) -> Vec<(NodeId, Look)> {
    (app.node_ids().into_iter())
        .map(|i| {
            let l = look(app, &i);
            (i, l)
        })
        .collect()
}

/// The node the fleet indicator leads to: the first in trouble, else the first away, else the
/// first.
pub(super) fn worst_node(app: &App) -> NodeId {
    let looks = looks(app);
    let worst = looks
        .iter()
        .find(|(_, l)| l.tone == NodeTone::Err)
        .or_else(|| looks.iter().find(|(_, l)| !l.live))
        .unwrap_or(&looks[0]);
    worst.0.clone()
}

/// The toast layer, if any.
pub fn toast(app: &App) -> Option<El<'_>> {
    let (text, _) = app.fl.toast.as_ref()?;
    Some(components::toast(
        NodeTone::Ok,
        text.clone(),
        Msg::Fleet(FleetMsg::ToastClose),
    ))
}

#[cfg(test)]
mod tooltip_tests {
    use super::*;
    use protoagent_core::client::nodes::{Node, NodeState};

    fn remote(id: &str, state: NodeState) -> crate::fleet::Remote {
        crate::fleet::Remote {
            node: Node {
                id: id.into(),
                host: "10.0.0.2".into(),
                socket: "/s".into(),
                label: "GPU".into(),
                icon: String::new(),
            },
            state,
            latency_ms: 0,
            machine: None,
            seen: 0,
            busy: false,
            last_polled: None,
            last_machine_rev: None,
        }
    }

    #[test]
    fn tooltip_state_covers_local_removed_live_and_offline() {
        let mut fleet = crate::fleet::Fleet::default();
        fleet.nodes.push(remote("live", NodeState::Connected));
        fleet.nodes.push(remote(
            "down",
            NodeState::Offline {
                last_seen: 0,
                error: "timeout".into(),
            },
        ));

        assert_eq!(node_tooltip_state(&fleet, &NodeId::local()), None);
        assert_eq!(
            node_tooltip_state(&fleet, &NodeId::new("missing")),
            Some("removed")
        );
        assert_eq!(node_tooltip_state(&fleet, &NodeId::new("live")), None);
        assert_eq!(
            node_tooltip_state(&fleet, &NodeId::new("down")),
            Some("offline")
        );
    }

    #[test]
    fn last_error_line_handles_single_line_multiline_trailing_ws_and_empty() {
        assert_eq!(
            last_error_line("ssh: connect to host 192.168.31.181 port 22: No route to host"),
            "ssh: connect to host 192.168.31.181 port 22: No route to host"
        );
        assert_eq!(
            last_error_line(
                "Warning: Permanently added\n\n  ssh: connect to host box port 22: Connection timed out  \n  \n"
            ),
            "ssh: connect to host box port 22: Connection timed out"
        );
        assert_eq!(last_error_line("   \n  "), "");
        assert_eq!(last_error_line(""), "");
    }

    #[test]
    fn offline_strip_matches_only_offline_and_reconnecting() {
        assert!(offline_strip(&NodeState::Offline {
            error: "Warning: banner\nssh: No route to host\n".into(),
            last_seen: 123,
        })
        .is_some());
        assert!(offline_strip(&NodeState::Offline {
            error: "   \n".into(),
            last_seen: 0,
        })
        .is_some());
        assert!(offline_strip(&NodeState::Offline {
            error: String::new(),
            last_seen: 123,
        })
        .is_some());
        assert!(offline_strip(&NodeState::Reconnecting {
            attempt: 1,
            retry_at: 0,
            error: "banner\nConnection reset".into(),
        })
        .is_some());

        for st in [
            NodeState::Connected,
            NodeState::Connecting,
            NodeState::AuthFailed {
                error: "denied".into(),
            },
            NodeState::HostKeyUnknown {
                error: "unknown".into(),
            },
            NodeState::NoProtoagent {
                error: "missing".into(),
            },
            NodeState::Outdated {
                node_version: "0.1.0".into(),
                node_proto: Some(1),
            },
        ] {
            assert!(offline_strip(&st).is_none(), "expected None for {st:?}");
        }
    }

    #[test]
    fn short_error_handles_single_line_multiline_trailing_ws_and_empty() {
        assert_eq!(
            short_error("ssh: connect to host 192.168.31.181 port 22: No route to host"),
            "No route to host"
        );
        assert_eq!(
            short_error(
                "banner line\n\nssh: connect to host box port 22: Connection timed out\n  \n"
            ),
            "Connection timed out"
        );
        assert_eq!(short_error("timeout:   "), "timeout:");
        assert_eq!(short_error("   \n  "), "");
    }
}
