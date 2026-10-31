//! Модалки (SPEC 4.6, прототип `.modal`): Pin / Delete / Budget / Init.
//! Esc или клик мимо — закрыть.

use crate::w::{self, Kind as B};
use iced::widget::{column, container, mouse_area, opaque, row, space, text_input};
use iced::{Alignment, Element, Length, Padding};
use protoagent_ui_lib::{components, theme};

use crate::Msg;

pub const INPUT_ID: &str = "modal-input";

#[derive(Debug, Clone)]
pub enum Kind {
    Pin {
        path: String,
        id: String,
        /// куда сохранится роль (показывается пользователю)
        dest: String,
    },
    Delete {
        path: String,
        id: String,
        name: String,
    },
    Budget {
        path: String,
        id: String,
        agent: String,
        peak_mb: u64,
        limit: Option<String>,
        high: String,
        max: String,
    },
    Init {
        path: String,
    },
    /// настройки + все горячие клавиши (в интерфейсе подсказок нет)
    Settings,
    /// настройки запуска новых сессий claude
    Launch {
        agent: String,
    },
    /// the `?` key sheet
    Keys,
    /// role editor (mockup `.drawer`); id None: a new role
    Role {
        path: String,
        id: Option<String>,
        agents: Vec<String>,
    },
    /// confirm an irreversible merge
    Merge {
        url: String,
        number: u32,
        title: String,
        detail: protoagent_core::github::PrDetail,
    },
}

/// Поля ввода модалки: имя (Pin/Init) и описание (Init).
#[derive(Debug, Clone, Default)]
pub struct Fields {
    pub name: String,
    pub desc: String,
    /// role editor
    pub agent: String,
    pub worktree: bool,
    pub mem: String,
    /// Delete was pressed once
    pub confirm: bool,
}

fn input<'a>(
    placeholder: &str,
    value: &str,
    on: fn(String) -> Msg,
) -> text_input::TextInput<'a, Msg> {
    text_input(placeholder, value)
        .on_input(on)
        .size(13)
        .padding([7, 10])
        .style(|_, status| text_input::Style {
            background: theme::BG.into(),
            border: iced::Border {
                color: if matches!(status, text_input::Status::Focused { .. }) {
                    theme::BLUE
                } else {
                    theme::BORDER
                },
                width: 1.0,
                radius: 6.0.into(),
            },
            icon: theme::FG_DIM,
            placeholder: theme::FG_FAINT,
            value: theme::FG,
            selection: theme::EDGE_BLUE,
        })
}

fn label<'a>(s: &str) -> Element<'a, Msg> {
    w::t(s, 11.0, theme::FG_DIM).into()
}

/// Абзац из цветных кусков с переносом по словам.
fn para<'a>(parts: Vec<(String, iced::Color)>) -> Element<'a, Msg> {
    let spans: Vec<iced::widget::text::Span<'a, Msg, iced::Font>> = parts
        .into_iter()
        .map(|(s, c)| iced::widget::span(s).color(c))
        .collect();
    iced::widget::rich_text(spans)
        .size(12.5)
        .line_height(1.6)
        .into()
}

fn method_name(method: Option<&str>) -> &'static str {
    match method {
        Some("SQUASH") => "squash",
        Some("REBASE") => "rebase",
        _ => "merge commit",
    }
}

fn buttons<'a>(cancel: &str, ok: Element<'a, Msg>) -> Element<'a, Msg> {
    row![
        iced::widget::space::horizontal(),
        w::btn_text(cancel, 13.0, B::Normal).on_press(Msg::CloseModal),
        ok,
    ]
    .spacing(8)
    .into()
}

#[allow(clippy::too_many_arguments)] // one call site; each is a plain App field
pub fn view<'a>(
    kind: &Kind,
    f: &Fields,
    scale: f64,
    ctrl_scroll: u32,
    notify: bool,
    density: protoagent_ui_lib::theme::Density,
    launch: &crate::data::LaunchOpts,
    prompt: &'a iced::widget::text_editor::Content,
) -> Element<'a, Msg> {
    let body: Element<'a, Msg> = match kind {
        Kind::Role { id, agents, .. } => return role_drawer(id.is_some(), agents, f, prompt),
        Kind::Launch { agent } => launch_body(launch, agent),
        Kind::Pin { path, id, dest } => {
            let submit = Msg::PinAssignment {
                path: path.clone(),
                id: id.clone(),
                name: f.name.clone(),
            };
            column![
                w::bold("Pin as assignment", 15.0, theme::FG),
                para(vec![
                    ("Give this ad-hoc session a role. It will be saved as ".into(), theme::FG_DIM),
                    (dest.clone(), theme::CYAN),
                    (" and keep its agent session id.".into(), theme::FG_DIM),
                ]),
                column![
                    label("Name (unique within the folder)"),
                    input("refactor-auth", &f.name, Msg::ModalName)
                        .id(INPUT_ID)
                        .on_submit(submit.clone()),
                ]
                .spacing(5),
                buttons(
                    "Cancel",
                    w::btn_text("Pin", 13.0, B::Primary).on_press(submit).into()
                ),
            ]
            .spacing(12)
            .into()
        }
        Kind::Merge {
            url,
            number,
            title,
            detail,
        } => column![
            w::bold(format!("Merge PR #{number}?"), 15.0, theme::FG),
            para(vec![
                (title.clone(), theme::BLUE),
                (
                    format!(
                        " will be merged by {}. This cannot be undone.",
                        method_name(detail.method)
                    ),
                    theme::FG_DIM
                ),
            ]),
            buttons(
                "Cancel",
                w::btn_text("Merge", 13.0, B::Danger)
                    .on_press(Msg::PrMergeConfirm(url.clone(), detail.clone()))
                    .into(),
            ),
        ]
        .spacing(14)
        .into(),
        Kind::Delete { path, id, name } => column![
            w::bold("Delete session?", 15.0, theme::FG),
            para(vec![
                (name.clone(), theme::BLUE),
                (
                    " will be removed: assignment JSON, output log, artifacts, stats and the daemon session. The conversation itself stays in the agent's own store."
                        .into(),
                    theme::FG_DIM
                ),
            ]),
            buttons(
                "Cancel",
                w::btn_text("Delete", 13.0, B::Danger)
                    .on_press(Msg::DeleteAssignment {
                        path: path.clone(),
                        id: id.clone(),
                    })
                    .into()
            ),
        ]
        .spacing(12)
        .into(),
        Kind::Budget {
            path,
            agent,
            peak_mb,
            limit,
            high,
            max,
            ..
        } => column![
            w::bold("Suggest a memory budget", 15.0, theme::FG),
            para(vec![
                ("Observed peak over recorded runs: ".into(), theme::FG_DIM),
                (format!("{peak_mb} MB"), theme::YELLOW),
                (
                    format!(" (limit: {}).", limit.as_deref().unwrap_or("none")),
                    theme::FG_DIM
                ),
            ]),
            w::panel(
                column![
                    w::t(format!("memory.high = \"{high}\""), 12.0, theme::FG_DIM),
                    row![
                        w::t(format!("memory.max  = \"{max}\""), 12.0, theme::FG_DIM),
                        w::t("  # peak + headroom", 12.0, theme::FG_FAINT),
                    ],
                ]
                .spacing(2),
                theme::BG,
                theme::BORDER,
                6.0,
            )
            .padding([8, 10])
            .width(Length::Fill),
            para(vec![
                ("Will be written to the project profile ".into(), theme::FG_DIM),
                (format!(".protoagent/agents.d/budget-{agent}.toml"), theme::CYAN),
                (". Applies on next start.".into(), theme::FG_DIM),
            ]),
            buttons(
                "Later",
                w::btn_text("Apply in one click", 13.0, B::Primary)
                    .on_press(Msg::BudgetApply {
                        path: path.clone(),
                        agent: agent.clone(),
                        high: high.clone(),
                        max: max.clone(),
                    })
                    .into()
            ),
        ]
        .spacing(12)
        .into(),
        Kind::Settings => {
            use protoagent_ui_lib::theme::Density;
            let mut scales = row![w::t("Interface size", 12.5, theme::FG_DIM), iced::widget::space::horizontal()]
                .spacing(6)
                .align_y(Alignment::Center);
            for (x, label) in [(0.9, "90%"), (1.0, "100%"), (1.15, "115%"), (1.3, "130%")] {
                let on = (scale - x).abs() < 0.01;
                scales = scales.push(w::btn_text(label, 12.0, if on { B::Primary } else { B::Normal }).on_press(Msg::SetScale(x)));
            }
            let mut ctrl = row![w::t("Ctrl + wheel, lines", 12.5, theme::FG_DIM), iced::widget::space::horizontal()]
                .spacing(6)
                .align_y(Alignment::Center);
            for n in [3, 5, 10, 20, 50] {
                let style = if n == ctrl_scroll { B::Primary } else { B::Normal };
                ctrl = ctrl.push(w::btn_text(n.to_string(), 12.0, style).on_press(Msg::SetCtrlScroll(n)));
            }
            let dens = row![
                w::t("Density", 12.5, theme::FG_DIM),
                iced::widget::space::horizontal(),
                w::btn_text(if density == Density::Compact { "compact" } else { "comfortable" }, 12.0, B::Normal)
                    .on_press(Msg::ToggleDensity),
            ]
            .align_y(Alignment::Center);
            let notes = row![
                w::t("Desktop notifications (experimental)", 12.5, theme::FG_DIM),
                iced::widget::space::horizontal(),
                w::btn_text(if notify { "on" } else { "off" }, 12.0, B::Normal).on_press(Msg::ToggleNotify),
            ]
            .align_y(Alignment::Center);
            let mut keys = column![].spacing(6);
            for (k, what) in crate::app::hotkey_list() {
                keys = keys.push(
                    row![container(w::kbd(k)).width(190), w::t(what, 12.0, theme::FG)]
                        .spacing(10)
                        .align_y(Alignment::Center),
                );
            }
            column![
                w::bold("Settings", 15.0, theme::FG),
                scales,
                ctrl,
                dens,
                notes,
                w::hline(theme::BORDER),
                w::h4("Keyboard shortcuts"),
                keys,
                buttons("Close", iced::widget::text("").into()),
            ]
            .spacing(12)
            .into()
        }
        Kind::Keys => keys_sheet(),
        Kind::Init { path } => {
            let submit = Msg::InitProject {
                path: path.clone(),
                name: f.name.clone(),
                desc: f.desc.clone(),
            };
            column![
                w::bold("Initialize project", 15.0, theme::FG),
                para(vec![
                    ("No ".into(), theme::FG_DIM),
                    (".protoagent/".into(), theme::CYAN),
                    (" marker in ".into(), theme::FG_DIM),
                    (path.clone(), theme::FG),
                    (". Create it — open a folder, see its sessions.".into(), theme::FG_DIM),
                ]),
                column![
                    label("Name (prefilled from the folder name)"),
                    input("name", &f.name, Msg::ModalName).id(INPUT_ID),
                ]
                .spacing(5),
                column![
                    label("Description (optional)"),
                    input("…", &f.desc, Msg::ModalDesc).on_submit(submit.clone()),
                ]
                .spacing(5),
                buttons(
                    "Cancel",
                    w::btn_text("Initialize", 13.0, B::Primary)
                        .on_press(submit)
                        .into()
                ),
            ]
            .spacing(12)
            .into()
        }
    };

    let card = w::panel(body, theme::BG_RAISE, theme::BORDER, 10.0)
        .padding(match kind {
            Kind::Keys => 0,
            _ => 20,
        })
        .width(match kind {
            Kind::Settings => 520,
            Kind::Launch { .. } => 380,
            Kind::Keys => 640,
            _ => 440,
        });
    let keys = matches!(kind, Kind::Keys);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(if keys {
                Alignment::Start
            } else {
                Alignment::Center
            })
            .padding(Padding::ZERO.top(if keys { 120 } else { 0 }))
            .style(|_| container::Style {
                background: Some(theme::BACKDROP.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::CloseModal)
    .into()
}

/// `.drawer`: right edge, under the header. A click outside does nothing: it would lose the
/// prompt being written. Esc closes, as the mockup's button says.
fn role_drawer<'a>(
    edit: bool,
    agents: &[String],
    f: &Fields,
    prompt: &'a iced::widget::text_editor::Content,
) -> Element<'a, Msg> {
    use components::{boxed, btn, chip, hline, semi, t, Kind as K};
    use iced::widget::text_editor;
    use theme::{
        CANVAS, FG, FG_2, FG_3, LINE_2, OVERLAY, R_M, SP1, SP2, SP3, SP4, SP5, T_BODY, T_META,
        T_TITLE,
    };
    let field = |name: &str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![t(name, T_META, FG_2), body].spacing(SP1).into()
    };
    let border = |focused: bool| iced::Border {
        color: if focused { FG_3 } else { LINE_2 },
        width: 1.0,
        radius: R_M.into(),
    };
    let line = move |ph: &str, v: &str, on: fn(String) -> Msg| {
        text_input(ph, v)
            .on_input(on)
            .size(T_BODY)
            .padding([SP1 + 2.0, SP3])
            .style(move |_, s| text_input::Style {
                background: CANVAS.into(),
                border: border(matches!(s, text_input::Status::Focused { .. })),
                icon: FG_3,
                placeholder: FG_3,
                value: FG,
                selection: LINE_2,
            })
    };
    let mut pick = row![].spacing(SP1);
    for a in agents {
        pick = pick.push(chip(a, None, *a == f.agent, Msg::RoleAgent(a.clone())));
    }
    let ok = !f.name.trim().is_empty() && protoagent_core::roles::mem_ok(&f.mem);
    let save = |label, kind, start| {
        btn(label, kind, false, None, Msg::Noop)
            .on_press_maybe(ok.then_some(Msg::RoleSave { start }))
    };
    let mut foot = row![].spacing(SP2);
    if edit {
        let del = if f.confirm {
            "Delete for good"
        } else {
            "Delete role"
        };
        foot = foot.push(btn(del, K::Quiet, false, None, Msg::RoleDelete));
    }
    let card = boxed(
        column![
            row![
                semi(if edit { "Edit role" } else { "New role" }, T_TITLE, FG),
                space::horizontal(),
                btn("Esc", K::Quiet, true, None, Msg::CloseModal)
            ]
            .align_y(Alignment::Center)
            .padding([SP4, SP5]),
            hline(),
            column![
                field(
                    "Name",
                    line("e.g. PR reviewer", &f.name, Msg::ModalName)
                        .id(INPUT_ID)
                        .on_submit(Msg::RoleSave { start: false })
                        .into()
                ),
                field("Agent", pick.into()),
                field(
                    "Prompt",
                    column![
                        text_editor(prompt)
                            .placeholder("What this agent does every time it starts")
                            .on_action(Msg::RolePrompt)
                            .size(T_BODY)
                            .height(Length::Fill)
                            .padding(SP2)
                            .style(move |_, s| text_editor::Style {
                                background: CANVAS.into(),
                                border: border(matches!(s, text_editor::Status::Focused { .. })),
                                placeholder: FG_3,
                                value: FG,
                                selection: LINE_2,
                            }),
                        t(
                            "Sent as the first message when a session starts from this role.",
                            T_META,
                            FG_3
                        )
                    ]
                    .spacing(SP1)
                    .height(Length::Fill)
                    .into()
                ),
                chip(
                    "Run in its own git worktree",
                    None,
                    f.worktree,
                    Msg::RoleWorktree(!f.worktree)
                ),
                field(
                    "Memory limit",
                    line("no limit — 4G, 512M", &f.mem, Msg::RoleMem).into()
                ),
            ]
            .spacing(SP4)
            .padding([SP4, SP5])
            .height(Length::Fill),
            hline(),
            foot.push(space::horizontal())
                .push(save("Save", K::Normal, false))
                .push(save("Save & start", K::Primary, true))
                .padding([SP3, SP5]),
        ],
        OVERLAY,
        LINE_2,
        0.0,
    )
    .width(520)
    .height(Length::Fill);
    mouse_area(
        container(opaque(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::End)
            .padding(Padding::ZERO.top(48)),
    )
    .on_press(Msg::Noop)
    .into()
}

/// The `.lspop` of the mockup. Model, effort, permissions and the first message are claude's.
fn launch_body<'a>(launch: &crate::data::LaunchOpts, agent: &str) -> Element<'a, Msg> {
    use crate::data::{LaunchOpts as O, Perm};
    use components::{btn, chip, label, t, Kind as Btn};
    use iced::widget::Column;
    use theme::{CANVAS, FG, FG_3, LINE_2, R_M, SP1, SP2, SP3, T_BODY, T_META};

    let field = |title: &'static str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![label(title), body].spacing(SP1).into()
    };
    let chips = |opts: &[(&'static str, &'static str)],
                 cur: &str,
                 set: fn(&mut O, String)|
     -> Element<'a, Msg> {
        let mut r = row![].spacing(SP1);
        for (val, title) in opts {
            let mut n = launch.clone();
            set(&mut n, val.to_string());
            r = r.push(chip(title, None, cur == *val, Msg::SetLaunch(n)));
        }
        r.into()
    };
    let entry = |hint: &'static str, value: &str, set: fn(&mut O, String)| {
        let o = launch.clone();
        text_input(hint, value)
            .on_input(move |v| {
                let mut n = o.clone();
                set(&mut n, v);
                Msg::SetLaunch(n)
            })
            .on_submit(Msg::CloseModal)
            .size(T_BODY)
            .padding([SP1, SP3])
            .style(|_, s| text_input::Style {
                background: CANVAS.into(),
                border: components::edge(
                    if matches!(s, text_input::Status::Focused { .. }) {
                        FG_3
                    } else {
                        LINE_2
                    },
                    R_M,
                ),
                icon: FG_3,
                placeholder: FG_3,
                value: FG,
                selection: theme::DECOR,
            })
    };

    let mut c: Column<'a, Msg> = column![].spacing(SP3);
    if crate::data::claude_only(agent) {
        let perm = match launch.perm {
            Perm::Ask => "ask",
            Perm::AcceptEdits => "edits",
            Perm::Bypass => "bypass",
        };
        c = c
            .push(field(
                "Model",
                chips(
                    &[
                        ("", "Default"),
                        ("opus", "Opus"),
                        ("sonnet", "Sonnet"),
                        ("haiku", "Haiku"),
                        ("fable", "Fable"),
                    ],
                    &launch.model,
                    |o, v| o.model = v,
                ),
            ))
            .push(field(
                "Effort",
                chips(
                    &[
                        ("", "Auto"),
                        ("low", "Low"),
                        ("medium", "Med"),
                        ("high", "High"),
                        ("xhigh", "XHigh"),
                        ("max", "Max"),
                    ],
                    &launch.effort,
                    |o, v| o.effort = v,
                ),
            ))
            .push(field(
                "Permissions",
                chips(
                    &[
                        ("ask", "Ask"),
                        ("edits", "Accept edits"),
                        ("bypass", "⚠ Bypass"),
                    ],
                    perm,
                    |o, v| {
                        o.perm = match v.as_str() {
                            "ask" => Perm::Ask,
                            "edits" => Perm::AcceptEdits,
                            _ => Perm::Bypass,
                        }
                    },
                ),
            ));
    }
    c = c.push(field(
        "Working tree",
        chips(
            &[("shared", "Shared"), ("worktree", "New git worktree")],
            if launch.worktree {
                "worktree"
            } else {
                "shared"
            },
            |o, v| o.worktree = v == "worktree",
        ),
    ));
    let mem = launch.mem_max.trim();
    let mut limit = column![entry("no limit", &launch.mem_max, |o, v| o.mem_max = v)].spacing(SP1);
    if !mem.is_empty() && !protoagent_core::budgets::parse_size(mem).is_some_and(|b| b > 0) {
        limit = limit.push(t("Use a size such as 4G or 512M", T_META, FG_3));
    }
    c = c.push(field("Memory limit", limit.into()));
    if crate::data::claude_only(agent) {
        c = c.push(field(
            "First message",
            entry(
                "Optional: sent to the agent right after start",
                &launch.prompt,
                |o, v| o.prompt = v,
            )
            .id(INPUT_ID)
            .into(),
        ));
    }
    c.push(field(
        "Extra arguments",
        entry("--add-dir ../shared", &launch.extra_args, |o, v| {
            o.extra_args = v
        })
        .font(theme::MONO)
        .into(),
    ))
    .push(
        row![
            btn(
                "Reset to project defaults",
                Btn::Quiet,
                true,
                None,
                Msg::SetLaunch(O::default())
            ),
            space::horizontal(),
            btn("Done", Btn::Normal, true, None, Msg::CloseModal)
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .into()
}

/// Two columns of `KEYS` groups, as the `.keys` overlay in the mockup.
fn keys_sheet<'a>() -> Element<'a, Msg> {
    use components::{btn, hline, kbd, label, semi, t};
    use theme::{FG, FG_2, SP1, SP3, SP4, SP5, T_META, T_TITLE};
    let block = |(title, rows): (&'static str, Vec<(&'static str, &'static str)>)| {
        let mut c = column![label(title)].spacing(SP1).width(Length::Fill);
        for (key, what) in rows {
            c = c.push(
                row![t(what, T_META, FG_2), space::horizontal(), kbd(key)]
                    .align_y(Alignment::Center)
                    .padding([2.0, 0.0]),
            );
        }
        c
    };
    let mut grid = column![].spacing(SP4);
    let groups = crate::keys_table::sheet();
    for pair in groups.chunks(2) {
        let mut r = row![].spacing(SP5);
        for g in pair {
            r = r.push(block(g.clone()));
        }
        if pair.len() == 1 {
            r = r.push(space::horizontal());
        }
        grid = grid.push(r);
    }
    column![
        row![
            semi("Keyboard", T_TITLE, FG),
            space::horizontal(),
            btn("Esc", components::Kind::Quiet, true, None, Msg::CloseModal)
        ]
        .align_y(Alignment::Center)
        .padding([SP3, SP4]),
        hline(),
        container(grid).padding(SP4)
    ]
    .into()
}
