//! Node `Agents` tab (Variant C2 — client-first): left sidebar lists CLI clients on the node
//! with installed status and item counts; right pane shows the selected client's header card,
//! a compact `components::seg` filter, and that client's user-level (`~`) agent configs.

use super::*;
use crate::app::{ConfigMsg, NodeClientFilter, NodeConfigStatus};
use crate::views::config_rows::{
    card_group, client_config_row, hook_row, instruction_row, skill_bundle_row, SkillRowOpts,
};
use iced::widget::column;
use iced::Color;
use protoagent_core::project_config::{InstalledClient, NodeAgentConfig};
use theme::{DECOR, HOVER, T_CAP};

const SIDEBAR_W: f32 = 216.0;

pub(super) fn agents_view<'a>(app: &'a App, id: &'a NodeId, live: bool) -> El<'a> {
    let host = app.node_host(id);
    let busy = app.fl.node_config_busy.contains(id);

    match app.fl.node_configs.get(id) {
        Some(NodeConfigStatus::Loaded(cfg)) => {
            let content = loaded_view(app, id, cfg, busy);
            dim(content, !live)
        }
        Some(NodeConfigStatus::OldDaemon) => components::state_block(components::Block::Empty {
            title: format!("Update protoagent on {host}"),
            why: "This node's daemon does not support inspecting installed CLI clients and user (~) configs yet."
                .into(),
            action: None,
        }),
        Some(NodeConfigStatus::Error(err)) => components::state_block(components::Block::Empty {
            title: format!("Could not read agent configs on {host}"),
            why: err.clone(),
            action: Some((
                "Retry",
                Msg::Fleet(FleetMsg::RefreshNodeConfig(id.clone())),
            )),
        }),
        Some(NodeConfigStatus::Loading) | None if !live && !id.is_local() => {
            components::state_block(components::Block::Empty {
                title: format!("{host} is offline"),
                why: "Connect to the node to inspect installed CLI clients and user (~) configs."
                    .into(),
                action: None,
            })
        }
        Some(NodeConfigStatus::Loading) | None => {
            components::state_block(components::Block::Empty {
                title: format!("Scanning clients on {host}…"),
                why: "Probing PATH binaries and reading user (~) agent configs on this node."
                    .into(),
                action: None,
            })
        }
    }
}

fn loaded_view<'a>(app: &'a App, id: &'a NodeId, cfg: &'a NodeAgentConfig, busy: bool) -> El<'a> {
    let active_id = if !app.fl.node_client.is_empty()
        && cfg.clients.iter().any(|c| c.id == app.fl.node_client)
    {
        app.fl.node_client.as_str()
    } else {
        cfg.clients.first().map(|c| c.id.as_str()).unwrap_or("")
    };

    let mut nav = column![label("Clients")].spacing(theme::SP1);
    for c in &cfg.clients {
        nav = nav.push(client_nav_item(c, c.id == active_id));
    }

    let footer = column![
        hline(),
        space::vertical().height(theme::SP1),
        row![
            t("Home:", T_CAP, FG_3),
            components::fit(cfg.home.clone(), T_CAP, FG_2, MONO),
        ]
        .spacing(theme::SP1)
        .align_y(Alignment::Center),
        refresh_btn(id.clone(), busy),
        iced::widget::text("Probes PATH binaries and ~ configs on this node.")
            .size(T_CAP)
            .color(FG_3)
            .width(Length::Fill),
    ]
    .spacing(SP2);

    let sidebar = column![nav, space::vertical().height(SP3), footer]
        .spacing(theme::SP1)
        .width(SIDEBAR_W);

    let detail: El<'a> = match cfg.clients.iter().find(|c| c.id == active_id) {
        Some(client) => client_detail(app, id, cfg, client),
        None => components::state_block(components::Block::Empty {
            title: "No clients reported".into(),
            why: "Refresh to probe CLI agent binaries on this node.".into(),
            action: None,
        }),
    };

    row![
        sidebar,
        container(components::vline()).height(Length::Fill),
        container(detail).width(Length::Fill),
    ]
    .spacing(SP4)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

fn client_nav_item<'a>(c: &'a InstalledClient, active: bool) -> El<'a> {
    let fg = if active {
        FG
    } else if c.installed {
        FG_2
    } else {
        FG_3
    };
    let bar = container(space::horizontal())
        .width(theme::SP_XS)
        .height(Length::Fill)
        .style(move |_| {
            components::surface(
                if active { FG } else { Color::TRANSPARENT },
                Color::TRANSPARENT,
                0.0,
            )
        });
    let tone = if c.installed {
        NodeTone::Ok
    } else {
        NodeTone::Quiet
    };
    let total = c.total_items();
    let count_txt = if total > 0 {
        total.to_string()
    } else {
        "—".into()
    };
    let entry = area(
        container(
            row![
                components::ag(&c.id),
                components::fit(c.short_label.clone(), T_BODY, fg, theme::SANS),
                node_mark(tone),
                container(t(count_txt, T_CAP, FG_3))
                    .width(16)
                    .align_x(iced::alignment::Horizontal::Right),
            ]
            .spacing(SP_S)
            .align_y(Alignment::Center),
        )
        .padding([SP2, SP3])
        .width(Length::Fill),
        active,
        Msg::Fleet(FleetMsg::SelectAgentClient(c.id.clone())),
    )
    .width(Length::Fill);
    iced::widget::stack![entry, bar].into()
}

fn refresh_btn<'a>(id: NodeId, busy: bool) -> El<'a> {
    let inner = row![
        components::icon(
            components::ICON_RESTART,
            12.0,
            if busy { FG_3 } else { FG_2 }
        ),
        t(
            if busy { "Refreshing…" } else { "Refresh" },
            T_META,
            if busy { FG_3 } else { FG },
        ),
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    let b = iced::widget::button(container(inner).center_x(Length::Fill))
        .padding([theme::SP1, SP2])
        .width(Length::Fill)
        .style(|_, s| {
            let hot = matches!(
                s,
                iced::widget::button::Status::Hovered | iced::widget::button::Status::Pressed
            );
            iced::widget::button::Style {
                background: Some(iced::Background::Color(if hot {
                    HOVER
                } else {
                    theme::BTN_BG
                })),
                text_color: FG,
                border: components::edge(if hot { DECOR } else { LINE_2 }, R_M),
                ..Default::default()
            }
        });
    b.on_press_maybe((!busy).then_some(Msg::Fleet(FleetMsg::RefreshNodeConfig(id))))
        .into()
}

fn client_header<'a>(node: &NodeId, c: &'a InstalledClient) -> El<'a> {
    let tone = if c.installed {
        NodeTone::Ok
    } else {
        NodeTone::Quiet
    };
    let mut top = row![
        components::ag(&c.id),
        semi(
            c.label.clone(),
            T_TITLE,
            if c.installed { FG } else { FG_2 }
        ),
        node_mark(tone),
        t(
            if c.installed {
                "installed"
            } else {
                "not found"
            },
            T_CAP,
            if c.installed { FG_2 } else { FG_3 },
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    if let Some(ver) = c.version.as_deref().filter(|v| !v.is_empty()) {
        top = top.push(components::entity_pill(None, ver.to_string(), None, true));
    }

    let bin_txt = c
        .binary_path
        .as_deref()
        .unwrap_or("Not found in PATH")
        .to_string();
    let cfg_txt = if c.config_exists {
        c.config_rel_path.clone()
    } else {
        format!("{} (missing)", c.config_rel_path)
    };
    let sub = row![
        t(bin_txt, T_META, if c.installed { FG_2 } else { FG_3 }).font(MONO),
        t("·", T_META, FG_3),
        t(cfg_txt, T_META, FG_3).font(MONO),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);

    let action: El<'a> = if c.config_exists && c.id != "shell" {
        if let Some(path) = &c.config_path {
            btn(
                "Open config",
                Kind::Quiet,
                true,
                None,
                Msg::Config(ConfigMsg::OpenFile(node.clone(), path.clone())),
            )
            .into()
        } else {
            space::horizontal().width(0).into()
        }
    } else {
        space::horizontal().width(0).into()
    };

    boxed(
        row![
            column![top, sub].spacing(theme::SP1).width(Length::Fill),
            action,
        ]
        .spacing(SP3)
        .align_y(Alignment::Center)
        .padding([SP3, SP4]),
        RAISED,
        LINE,
        R_L,
    )
    .width(Length::Fill)
    .into()
}

fn client_detail<'a>(
    app: &'a App,
    node: &'a NodeId,
    cfg: &'a NodeAgentConfig,
    c: &'a InstalledClient,
) -> El<'a> {
    let instr: Vec<_> = cfg
        .instructions
        .iter()
        .filter(|e| e.client == c.id)
        .collect();
    let skills: Vec<_> = cfg.skills.iter().filter(|e| e.client == c.id).collect();
    let hooks: Vec<_> = cfg.hooks.iter().filter(|e| e.client == c.id).collect();
    let settings: Vec<_> = cfg
        .client_configs
        .iter()
        .filter(|e| e.client == c.id)
        .collect();
    let total = instr.len() + skills.len() + hooks.len() + settings.len();

    let mut col = column![client_header(node, c)].spacing(SP3);

    if total == 0 {
        let (title, why) = if !c.installed {
            (
                format!("{} is not installed on this node", c.short_label),
                format!(
                    "No `{}` binary was found in PATH, and {} does not exist. If user config files appear without the binary, they will still be shown here.",
                    c.id, c.config_rel_path
                ),
            )
        } else if c.id == "shell" {
            (
                "Login shell detected".into(),
                " protoagent launches this shell for plain terminal sessions. No agent-specific instructions, skills, or hooks apply."
                    .trim_start()
                    .into(),
            )
        } else {
            (
                format!("No user (~) configs found for {}", c.short_label),
                format!(
                    "The binary is available, but no user instructions, skills, hooks, or settings were found under {}.",
                    c.config_rel_path
                ),
            )
        };
        return col
            .push(components::state_block(components::Block::Empty {
                title,
                why,
                action: None,
            }))
            .into();
    }

    // Build segmented filter containing only non-empty categories for this client (Variant C2).
    let filter = app.fl.node_filter;
    let mut segs = vec![(
        format!("All · {total}"),
        filter == NodeClientFilter::All,
        Msg::Fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::All)),
    )];
    if !instr.is_empty() {
        segs.push((
            format!("Instructions · {}", instr.len()),
            filter == NodeClientFilter::Instructions,
            Msg::Fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::Instructions)),
        ));
    }
    if !skills.is_empty() {
        segs.push((
            format!("Skills & Commands · {}", skills.len()),
            filter == NodeClientFilter::Skills,
            Msg::Fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::Skills)),
        ));
    }
    if !hooks.is_empty() {
        segs.push((
            format!("Hooks · {}", hooks.len()),
            filter == NodeClientFilter::Hooks,
            Msg::Fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::Hooks)),
        ));
    }
    if !settings.is_empty() {
        segs.push((
            format!("Settings & MCP · {}", settings.len()),
            filter == NodeClientFilter::SettingsMcp,
            Msg::Fleet(FleetMsg::SelectAgentFilter(NodeClientFilter::SettingsMcp)),
        ));
    }
    if segs.len() > 2 {
        col = col.push(components::seg(segs));
    }

    let show_all = filter == NodeClientFilter::All;
    if (show_all || filter == NodeClientFilter::Instructions) && !instr.is_empty() {
        let rows = instr
            .iter()
            .map(|e| instruction_row(node, e, false))
            .collect();
        col = col.push(card_group("Instructions", instr.len(), rows));
    }
    if (show_all || filter == NodeClientFilter::Skills) && !skills.is_empty() {
        let is_local = node.is_local();
        let node_scope = ProjectKey {
            node: node.clone(),
            path: String::new(),
        };
        let rows = skills
            .iter()
            .map(|s| {
                skill_bundle_row(
                    node,
                    s,
                    app.config_of(&node_scope)
                        .expanded_skills
                        .contains(&s.entry_path),
                    SkillRowOpts {
                        show_client: false,
                        show_folder: is_local,
                        toggle_msg: Msg::Config(ConfigMsg::ToggleSkillBundle(
                            node_scope.clone(),
                            s.entry_path.clone(),
                        )),
                        run_msg: None,
                        used_by: None,
                    },
                )
            })
            .collect();
        col = col.push(card_group("Skills & Commands", skills.len(), rows));
    }
    if (show_all || filter == NodeClientFilter::Hooks) && !hooks.is_empty() {
        let rows = hooks.iter().map(|h| hook_row(node, h, None)).collect();
        col = col.push(card_group("Hooks", hooks.len(), rows));
    }
    if (show_all || filter == NodeClientFilter::SettingsMcp) && !settings.is_empty() {
        let rows = settings
            .iter()
            .map(|e| client_config_row(node, e, false))
            .collect();
        col = col.push(card_group("Settings & MCP", settings.len(), rows));
    }

    col.into()
}
