//! The dialog frame and its parts, and the add-node / remove dialogs.

use super::*;
use iced::widget::column;

/// `.dlg`: the overlay frame at dialog width, header · body · footer, over the scrim.
pub(super) fn frame<'a>(title: String, esc: bool, body: El<'a>, foot: El<'a>, w: f32) -> El<'a> {
    let mut head = row![semi(title, T_TITLE, FG), space::horizontal()].align_y(Alignment::Center);
    if esc {
        head = head.push(btn(
            "Esc",
            Kind::Quiet,
            true,
            None,
            Msg::Fleet(FleetMsg::DialogClose),
        ));
    }
    let card = boxed(
        column![
            container(head).padding([SP3, SP4]),
            hline_2(),
            container(body).padding(SP4),
            hline_2(),
            container(foot).padding([SP3, SP4]),
        ],
        OVERLAY,
        LINE_2,
        R_L,
    )
    .width(w);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .padding(Padding::ZERO.top(88))
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::Fleet(FleetMsg::DialogClose))
    .into()
}

pub(super) fn hline_2<'a>() -> El<'a> {
    container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| components::surface(LINE_2, LINE_2, 0.0))
        .into()
}

pub(super) fn hints<'a>(keys: &[(&str, &str)]) -> El<'a> {
    Row::with_children(keys.iter().map(|(k, what)| {
        row![kbd(k), t(what.to_string(), T_META, FG_3)]
            .spacing(SP_S)
            .align_y(Alignment::Center)
            .into()
    }))
    .spacing(SP4)
    .into()
}

pub(super) fn input<'a>(ph: &str, v: &str, mono: bool) -> text_input::TextInput<'a, Msg> {
    let mut i = text_input(ph, v)
        .size(T_BODY)
        .padding([SP_S, SP3])
        .style(|_, s| components::input_style(s));
    if mono {
        i = i.font(MONO);
    }
    i
}

/// A selectable row of a dialog list: `.row`, `.row.on`, `.row:disabled`.
pub(super) fn pick_row<'a>(
    icon: El<'a>,
    title: El<'a>,
    sub: El<'a>,
    right: El<'a>,
    on: bool,
    msg: Option<Msg>,
) -> El<'a> {
    let r = row![
        container(icon).center_x(20),
        column![title, sub].spacing(2).width(Length::Fill),
        right
    ]
    .spacing(SP3)
    .align_y(Alignment::Center)
    .padding([SP2, SP3]);
    let body: El = if on {
        row![
            container(space::vertical())
                .width(2)
                .height(Length::Fill)
                .style(|_| components::surface(FG, FG, 0.0)),
            r
        ]
        .height(Length::Shrink)
        .into()
    } else {
        r.into()
    };
    match msg {
        Some(m) => area(body, on, m).width(Length::Fill).into(),
        None => container(body).width(Length::Fill).into(),
    }
}

pub(super) const STEPS: [Step; 4] = [Step::Ssh, Step::Protoagent, Step::Version, Step::Socket];

pub(super) fn add_dialog<'a>(app: &'a App, a: &'a AddNode) -> El<'a> {
    let f = Msg::Fleet;
    let field = column![
        semi("SSH host", T_META, FG_2),
        input("alias from ~/.ssh/config or user@host", &a.host, true)
            .id(ADD_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::AddHost(s)))
            .on_submit(f(FleetMsg::Enter)),
        t(
            "Your ssh config and agent do the login. protoagent stores the host name and the \
             remote socket path, no keys.",
            T_META,
            FG_3
        )
        .wrapping(iced::widget::text::Wrapping::Word),
    ]
    .spacing(SP1);
    let id_problem = app.add_id_problem(a);
    let mut name = column![
        semi("Name", T_META, FG_2),
        input(&crate::fleet::id_for(&a.host), &a.name, true)
            .on_input(|s| Msg::Fleet(FleetMsg::AddName(s)))
            .on_submit(f(FleetMsg::Enter)),
    ]
    .spacing(SP1);
    if let Some(p) = id_problem.filter(|_| !a.name.trim().is_empty()) {
        name = name.push(t(p, T_META, FG_3));
    }
    let mut body = column![field, name].spacing(SP3);
    let started = a.testing || a.result.is_some();
    if !started {
        if !a.suggestions.is_empty() {
            body = body.push(label("From ~/.ssh/config"));
            let rows: Vec<El> = a
                .suggestions
                .iter()
                .enumerate()
                .map(|(i, (h, tgt))| {
                    let added = app.is_node(h);
                    let fg = if added { FG_3 } else { FG };
                    pick_row(
                        t("⌂", T_BODY, FG_2).into(),
                        t(h.clone(), T_BODY, fg).font(MONO).into(),
                        id_text(tgt.clone()).into(),
                        t(if added { "already a node" } else { "" }, T_META, FG_3).into(),
                        a.sel == Some(i),
                        (!added).then(|| f(FleetMsg::AddPick(i))),
                    )
                })
                .collect();
            body = body.push(components::boxed_list(rows));
        }
    } else {
        let mut steps = column![].spacing(theme::SP_XS);
        let mut waiting = a.testing;
        for s in STEPS {
            let label = if s == Step::Ssh {
                format!("ssh {}", a.host)
            } else {
                s.label().to_string()
            };
            let done = a.steps.iter().find(|(x, _)| *x == s);
            let el = match done {
                Some((_, Ok(r))) => step(Some(NodeTone::Ok), label, r.clone()),
                Some((_, Err(_))) => {
                    let quiet = matches!(
                        a.result,
                        Some(Err(
                            NodeState::HostKeyUnknown { .. } | NodeState::Offline { .. }
                        ))
                    );
                    step(
                        Some(if quiet {
                            NodeTone::Quiet
                        } else {
                            NodeTone::Err
                        }),
                        label,
                        "failed".into(),
                    )
                }
                None if waiting => {
                    waiting = false;
                    step(None, label, "running…".into())
                }
                None => {
                    // the first check failed before reporting a step (ssh itself)
                    let first_failed = s == Step::Ssh && a.steps.is_empty() && a.result.is_some();
                    if first_failed {
                        step(Some(NodeTone::Err), label, "failed".into())
                    } else {
                        step(None, label, String::new())
                    }
                }
            };
            steps = steps.push(el);
        }
        body = body.push(steps);
        match &a.result {
            Some(Ok(n)) => {
                let ver = a
                    .steps
                    .iter()
                    .find(|(s, _)| *s == Step::Protoagent)
                    .and_then(|(_, r)| r.clone().ok())
                    .unwrap_or_default();
                body = body.push(
                    boxed(
                        column![
                            row![
                                node_mark(NodeTone::Ok),
                                semi(format!("{} is ready", a.host), T_BODY, FG)
                            ]
                            .spacing(SP2)
                            .align_y(Alignment::Center),
                            t(format!("{ver} · daemon socket {}", n.socket), T_META, FG_2)
                                .wrapping(iced::widget::text::Wrapping::Word),
                        ]
                        .spacing(SP1),
                        RAISED,
                        LINE,
                        R_L,
                    )
                    .padding(SP3)
                    .width(Length::Fill),
                );
            }
            Some(Err(st)) => {
                if let Some(p) = problem(&a.host, st, f(FleetMsg::AddTest)) {
                    body = body.push(p);
                }
            }
            None => {}
        }
    }
    // a disabled primary reads as one (mockup `:disabled`, opacity .45)
    let off = |l: &str| -> El {
        container(semi(l.to_string(), T_BODY, FG_3))
            .height(H_CTL)
            .padding([0.0, SP3])
            .align_y(Alignment::Center)
            .style(|_| components::surface(RAISED, LINE, R_M))
            .into()
    };
    let foot: El = if !started {
        row![
            hints(&[("↑↓", "choose"), ("Enter", "test connection")]),
            space::horizontal(),
            btn(
                "Test connection",
                Kind::Primary,
                false,
                Some("Enter"),
                f(FleetMsg::AddTest)
            )
            .on_press_maybe((!a.host.is_empty()).then(|| f(FleetMsg::AddTest))),
        ]
        .align_y(Alignment::Center)
        .into()
    } else {
        let ok = matches!(a.result, Some(Ok(_)));
        let main = if a.testing {
            off("Testing…")
        } else if ok && id_problem.is_none() {
            btn(
                "Add node",
                Kind::Primary,
                false,
                Some("Enter"),
                f(FleetMsg::AddSave),
            )
            .into()
        } else {
            off("Add node")
        };
        row![
            space::horizontal(),
            btn("Cancel", Kind::Quiet, false, None, f(FleetMsg::DialogClose)),
            main
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .into()
    };
    frame("Add node".into(), true, body.into(), foot, 560.0)
}

/// A remote node's display name and icon; the id (`--node`, tunnels) stays.
pub(super) fn look_dialog<'a>(id: &NodeId, label: &'a str, icon: &str) -> El<'a> {
    let f = Msg::Fleet;
    // an empty name shows as the id, this machine's as its host name
    let (title, default) = match id.is_local() {
        true => ("This machine".to_string(), crate::fleet::hostname()),
        false => (format!("Node {id}"), id.to_string()),
    };
    let body = column![
        semi("Name", T_META, FG_2),
        input(&default, label, true)
            .id(LOOK_INPUT)
            .on_input(|s| Msg::Fleet(FleetMsg::LookLabel(s)))
            .on_submit(f(FleetMsg::Enter)),
        semi("Icon", T_META, FG_2),
        // the chosen one is raised; a second press clears it
        Row::with_children(components::NODE_ICONS.iter().map(|&(key, _, svg)| {
            let on = icon == key;
            let next = if on { String::new() } else { key.to_string() };
            components::icon_btn_s(
                svg,
                if on { Kind::Normal } else { Kind::Quiet },
                f(FleetMsg::LookIcon(next)),
            )
            .into()
        }))
        .spacing(SP1),
        t(
            "The icon marks the node in the rail and in its sessions' tabs. Empty: the default \
             name; no icon (a remote node shows its name's first letter).",
            T_META,
            FG_3
        )
        .wrapping(iced::widget::text::Wrapping::Word),
    ]
    .spacing(SP1);
    let foot = row![
        space::horizontal(),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            Some("Esc"),
            f(FleetMsg::DialogClose)
        ),
        btn(
            "Save",
            Kind::Primary,
            false,
            Some("Enter"),
            f(FleetMsg::LookSave)
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    frame(title, false, body.into(), foot.into(), 460.0)
}

pub(super) fn remove_dialog<'a>(app: &'a App, id: &NodeId) -> El<'a> {
    let n = node_sessions(app, id).len();
    let body = t(
        format!(
            "The tunnel closes and its {} leave the rail. They keep running on the \
             node, and nothing on {id} is deleted. Add the node back to see them again.",
            protoagent_ui_lib::components::count(n, "session", "sessions")
        ),
        T_BODY,
        FG_2,
    )
    .wrapping(iced::widget::text::Wrapping::Word);
    let foot = row![
        space::horizontal(),
        btn(
            "Cancel",
            Kind::Quiet,
            false,
            Some("Esc"),
            Msg::Fleet(FleetMsg::DialogClose)
        ),
        // reversible (nothing on the node goes): a plain primary, not the danger exception
        btn(
            "Remove node",
            Kind::Primary,
            false,
            Some("Enter"),
            Msg::Fleet(FleetMsg::RemoveConfirm(id.clone()))
        ),
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    frame(
        format!("Remove {id}?"),
        false,
        body.into(),
        foot.into(),
        460.0,
    )
}
