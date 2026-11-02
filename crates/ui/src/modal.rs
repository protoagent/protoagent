//! Модалки (SPEC 4.6, прототип `.modal`): Pin / Delete / Budget / Init.
//! Esc или клик мимо — закрыть.

use iced::widget::{column, container, mouse_area, opaque, row, scrollable, space, text_input};
use iced::{Alignment, Element, Length, Padding};
use protoagent_ui_lib::components::{self, boxed, btn, hline, kbd, semi, t, Kind as B};
use protoagent_ui_lib::theme::{
    self, CANVAS, FG, FG_2, FG_3, LINE, LINE_2, OVERLAY, R_L, R_M, SP1, SP2, SP3, SP5, SP_S, SP_XS,
    T_BODY, T_META, T_TITLE,
};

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
    /// role editor: permissions, model, effort and extra arguments
    pub launch: crate::data::LaunchOpts,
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
        .size(T_BODY)
        .padding([SP_S, SP3])
        .style(|_, status| text_input::Style {
            background: CANVAS.into(),
            border: components::edge(
                if matches!(status, text_input::Status::Focused { .. }) {
                    FG_3
                } else {
                    LINE_2
                },
                R_M,
            ),
            icon: FG_3,
            placeholder: FG_3,
            value: FG,
            selection: LINE_2,
        })
}

fn label<'a>(s: &str) -> Element<'a, Msg> {
    t(s.to_string(), T_META, FG_2).into()
}

/// Абзац из цветных кусков с переносом по словам.
fn para<'a>(parts: Vec<(String, iced::Color)>) -> Element<'a, Msg> {
    let spans: Vec<iced::widget::text::Span<'a, Msg, iced::Font>> = parts
        .into_iter()
        .map(|(s, c)| iced::widget::span(s).color(c))
        .collect();
    iced::widget::rich_text(spans)
        .size(T_BODY)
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
        btn(cancel, B::Normal, false, None, Msg::CloseModal),
        ok,
    ]
    .spacing(SP2)
    .into()
}

#[allow(clippy::too_many_arguments)] // one call site; each is a plain App field
pub fn view<'a>(
    kind: &Kind,
    f: &Fields,
    scale: f64,
    term_font: f32,
    ctrl_scroll: u32,
    notify: bool,
    option_as_meta: bool,
    density: protoagent_ui_lib::theme::Density,
    launch: &crate::data::LaunchOpts,
    prompt: &'a iced::widget::text_editor::Content,
    keys: &crate::keys_table::Keymap,
    key_warnings: &[String],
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
                semi("Pin as assignment", T_TITLE, FG),
                para(vec![
                    ("Give this ad-hoc session a role. It will be saved as ".into(), FG_2),
                    (dest.clone(), FG),
                    (" and keep its agent session id.".into(), FG_2),
                ]),
                column![
                    label("Name (unique within the folder)"),
                    input("refactor-auth", &f.name, Msg::ModalName)
                        .id(INPUT_ID)
                        .on_submit(submit.clone()),
                ]
                .spacing(SP1),
                buttons(
                    "Cancel",
                    btn("Pin", B::Primary, false, None, submit).into()
                ),
            ]
            .spacing(SP3)
            .into()
        }
        Kind::Merge {
            url,
            number,
            title,
            detail,
        } => column![
            semi(format!("Merge PR #{number}?"), T_TITLE, FG),
            para(vec![
                (title.clone(), FG),
                (
                    format!(
                        " will be merged by {}. This cannot be undone.",
                        method_name(detail.method)
                    ),
                    FG_2
                ),
            ]),
            buttons(
                "Cancel",
                btn("Merge", B::Danger, false, None, Msg::PrMergeConfirm(url.clone(), detail.clone()))
                    .into(),
            ),
        ]
        .spacing(SP3)
        .into(),
        Kind::Delete { path, id, name } => column![
            semi("Delete session?", T_TITLE, FG),
            para(vec![
                (name.clone(), FG),
                (
                    " will be removed: assignment JSON, output log, artifacts, stats and the daemon session. The conversation itself stays in the agent's own store."
                        .into(),
                    FG_2
                ),
            ]),
            buttons(
                "Cancel",
                btn("Delete", B::Danger, false, None, Msg::DeleteAssignment {
                        path: path.clone(),
                        id: id.clone(),
                    })
                    .into()
            ),
        ]
        .spacing(SP3)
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
            semi("Suggest a memory budget", T_TITLE, FG),
            para(vec![
                ("Observed peak over recorded runs: ".into(), FG_2),
                (format!("{peak_mb} MB"), FG),
                (
                    format!(" (limit: {}).", limit.as_deref().unwrap_or("none")),
                    FG_2
                ),
            ]),
            boxed(
                column![
                    t(format!("memory.high = \"{high}\""), T_META, FG_2),
                    row![
                        t(format!("memory.max  = \"{max}\""), T_META, FG_2),
                        t("  # peak + headroom", T_META, FG_3),
                    ],
                ]
                .spacing(SP_XS),
                CANVAS,
                LINE,
                R_M,
            )
            .padding([SP2, SP3])
            .width(Length::Fill),
            para(vec![
                ("Will be written to the project profile ".into(), FG_2),
                (format!(".protoagent/agents.d/budget-{agent}.toml"), FG),
                (". Applies on next start.".into(), FG_2),
            ]),
            buttons(
                "Later",
                btn("Apply in one click", B::Primary, false, None, Msg::BudgetApply {
                        path: path.clone(),
                        agent: agent.clone(),
                        high: high.clone(),
                        max: max.clone(),
                    })
                    .into()
            ),
        ]
        .spacing(SP3)
        .into(),
        Kind::Settings => {
            use protoagent_ui_lib::theme::Density;
            let mut scales = row![t("Interface size", T_BODY, FG_2), iced::widget::space::horizontal()]
                .spacing(SP_S)
                .align_y(Alignment::Center);
            for (x, label) in [(0.9, "90%"), (1.0, "100%"), (1.15, "115%"), (1.3, "130%")] {
                let on = (scale - x).abs() < 0.01;
                scales = scales.push(btn(label, if on { B::Primary } else { B::Normal }, true, None, Msg::SetScale(x)));
            }
            let mut fonts = row![t("Terminal font", T_BODY, FG_2), iced::widget::space::horizontal()]
                .spacing(SP_S)
                .align_y(Alignment::Center);
            for (px, label) in [(13.0, "13 px"), (14.0, "14 px"), (15.0, "15 px"), (16.0, "16 px"), (18.0, "18 px")] {
                let on = (term_font - px).abs() < 0.01;
                fonts = fonts.push(btn(label, if on { B::Primary } else { B::Normal }, true, None, Msg::SetTermFont(px)));
            }
            let wheel = format!("{} + wheel, lines", keys.mouse_label());
            let mut ctrl = row![t(wheel, T_BODY, FG_2), iced::widget::space::horizontal()]
                .spacing(SP_S)
                .align_y(Alignment::Center);
            for n in [3, 5, 10, 20, 50] {
                let style = if n == ctrl_scroll { B::Primary } else { B::Normal };
                ctrl = ctrl.push(btn(&n.to_string(), style, true, None, Msg::SetCtrlScroll(n)));
            }
            let dens = row![
                t("Density", T_BODY, FG_2),
                iced::widget::space::horizontal(),
                btn(if density == Density::Compact { "compact" } else { "comfortable" }, B::Normal, true, None, Msg::ToggleDensity),
            ]
            .align_y(Alignment::Center);
            let notes = row![
                t("Desktop notifications (experimental)", T_BODY, FG_2),
                iced::widget::space::horizontal(),
                btn(if notify { "on" } else { "off" }, B::Normal, true, None, Msg::ToggleNotify),
            ]
            .align_y(Alignment::Center);
            let mut key_rows = column![].spacing(SP_S);
            // what ui.json → keys had that could not apply
            for w in key_warnings {
                key_rows = key_rows.push(t(format!("ui.json keys: {w}"), T_META, FG_2));
            }
            for (k, what) in crate::app::hotkey_list(keys) {
                key_rows = key_rows.push(
                    row![container(kbd(&k)).width(190), t(what, T_META, FG)]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                );
            }
            let meta = row![
                t("Option key as Meta in the terminal", T_BODY, FG_2),
                iced::widget::space::horizontal(),
                btn(if option_as_meta { "on" } else { "off" }, B::Normal, true, None, Msg::ToggleOptionMeta),
            ]
            .align_y(Alignment::Center);
            let mut prefs = column![scales, fonts, ctrl, dens, notes].spacing(SP3);
            // the Option key exists on a Mac only
            if cfg!(target_os = "macos") {
                prefs = prefs.push(meta);
            }
            column![
                semi("Settings", T_TITLE, FG),
                prefs,
                hline(),
                components::label("Keyboard shortcuts"),
                // the list is longer than a laptop window: it scrolls, Close stays in view
                scrollable(key_rows).height(Length::Fill),
                buttons("Close", iced::widget::text("").into()),
            ]
            .spacing(SP3)
            .into()
        }
        Kind::Keys => keys_sheet(keys),
        Kind::Init { path } => {
            let submit = Msg::InitProject {
                path: path.clone(),
                name: f.name.clone(),
                desc: f.desc.clone(),
            };
            column![
                semi("Initialize project", T_TITLE, FG),
                para(vec![
                    ("No ".into(), FG_2),
                    (".protoagent/".into(), FG),
                    (" marker in ".into(), FG_2),
                    (path.clone(), FG),
                    (". Create it — open a folder, see its sessions.".into(), FG_2),
                ]),
                column![
                    label("Name (prefilled from the folder name)"),
                    input("name", &f.name, Msg::ModalName).id(INPUT_ID),
                ]
                .spacing(SP1),
                column![
                    label("Description (optional)"),
                    input("…", &f.desc, Msg::ModalDesc).on_submit(submit.clone()),
                ]
                .spacing(SP1),
                buttons(
                    "Cancel",
                    btn("Initialize", B::Primary, false, None, submit)
                        .into()
                ),
            ]
            .spacing(SP3)
            .into()
        }
    };

    let card = boxed(body, OVERLAY, LINE, R_L)
        .padding(match kind {
            Kind::Keys => 0.0,
            _ => SP5,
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
            .padding(match kind {
                Kind::Keys => Padding::ZERO.top(120),
                // the scrolling key list fills the card: keep it off the window edges
                Kind::Settings => Padding::from([48.0, 0.0]),
                _ => Padding::ZERO,
            })
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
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
    use components::{chip, Kind as K};
    use iced::widget::text_editor;
    use theme::SP4;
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
            .padding([SP_S, SP3])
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
            scrollable(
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
                            .height(220)
                            .padding(SP2)
                            .style(move |_, s| text_editor::Style {
                                background: CANVAS.into(),
                                border: border(matches!(s, text_editor::Status::Focused { .. })),
                                placeholder: FG_3,
                                value: FG,
                                selection: LINE_2,
                            }),
                        t(
                            if crate::data::claude_only(&f.agent) {
                                "Sent as the first message when a session starts from this role."
                            } else {
                                "Only claude takes a first message: this agent starts without it."
                            },
                            T_META,
                            FG_3
                        )
                    ]
                    .spacing(SP1)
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
                if crate::data::claude_only(&f.agent) {
                    claude_fields(&f.launch, Msg::RoleLaunch, field)
                } else {
                    column![].into()
                },
                field(
                    "Extra arguments",
                    line("--add-dir ../shared", &f.launch.extra_args, Msg::RoleExtra)
                        .font(theme::MONO)
                        .into()
                ),
            ]
                .spacing(SP4)
                .padding([SP4, SP5])
            )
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
            .padding(Padding::ZERO.top(theme::H_HEADER)),
    )
    .on_press(Msg::Noop)
    .into()
}

/// Chips that set one launch option; `on` says where the changed settings go.
fn launch_chips<'a>(
    launch: &crate::data::LaunchOpts,
    opts: &[(&'static str, &'static str)],
    cur: &str,
    set: fn(&mut crate::data::LaunchOpts, String),
    on: fn(crate::data::LaunchOpts) -> Msg,
) -> Element<'a, Msg> {
    let mut r = row![].spacing(SP1);
    for (val, title) in opts {
        let mut n = launch.clone();
        set(&mut n, val.to_string());
        r = r.push(components::chip(title, None, cur == *val, on(n)));
    }
    r.into()
}

/// Model, effort and permissions: the launch popover and the role editor.
fn claude_fields<'a>(
    launch: &crate::data::LaunchOpts,
    on: fn(crate::data::LaunchOpts) -> Msg,
    field: impl Fn(&'static str, Element<'a, Msg>) -> Element<'a, Msg>,
) -> Element<'a, Msg> {
    use crate::data::Perm;
    let chips = |opts: &[(&'static str, &'static str)], cur: &str, set| {
        launch_chips(launch, opts, cur, set, on)
    };
    let perm = match launch.perm {
        Perm::Ask => "ask",
        Perm::AcceptEdits => "edits",
        Perm::Bypass => "bypass",
    };
    column![]
        .spacing(SP3)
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
        ))
        .into()
}

/// The `.lspop` of the mockup. Model, effort, permissions and the first message are claude's.
fn launch_body<'a>(launch: &crate::data::LaunchOpts, agent: &str) -> Element<'a, Msg> {
    use crate::data::LaunchOpts as O;
    use components::{label, Kind as Btn};
    use iced::widget::Column;

    let field = |title: &'static str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![label(title), body].spacing(SP1).into()
    };
    let chips = |opts: &[(&'static str, &'static str)], cur: &str, set: fn(&mut O, String)| {
        launch_chips(launch, opts, cur, set, Msg::SetLaunch)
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
        c = c.push(claude_fields(launch, Msg::SetLaunch, field));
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

/// Two columns of key table groups, as the `.keys` overlay in the mockup.
fn keys_sheet<'a>(keys: &crate::keys_table::Keymap) -> Element<'a, Msg> {
    use components::label;
    use theme::SP4;
    let block = |(title, rows): (&'static str, Vec<(String, &'static str)>)| {
        let mut c = column![label(title)].spacing(SP1).width(Length::Fill);
        for (key, what) in rows {
            c = c.push(
                row![t(what, T_META, FG_2), space::horizontal(), kbd(&key)]
                    .align_y(Alignment::Center)
                    .padding([SP_XS, 0.0]),
            );
        }
        c
    };
    let mut grid = column![].spacing(SP4);
    let groups = keys.sheet();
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
