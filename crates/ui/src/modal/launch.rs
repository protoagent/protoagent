//! The role drawer and the launch modal with their agent and model fields.

use super::*;
use iced::widget::column;

/// `.drawer`: right edge, under the header. A click outside does nothing: it would lose the
/// prompt being written. Esc closes, as the mockup's button says.
pub(super) fn role_drawer<'a>(
    edit: bool,
    agents: &[String],
    f: &Fields,
    prompt: &'a iced::widget::text_editor::Content,
    catalogs: Option<
        &std::collections::HashMap<
            protoagent_core::agent::AgentKind,
            protoagent_protocol::AgentCatalog,
        >,
    >,
    project_commands: &[protoagent_core::project::ProjectCommand],
    project_config: Option<&protoagent_core::project_config::ProjectConfig>,
) -> Element<'a, Msg> {
    use components::{chip, entity_pill_btn, Kind as K};
    use iced::widget::text_editor;
    use protoagent_core::project_config::{ConfigScope, SkillKind};
    use theme::{EXT_CODE, EXT_DOC, EXT_SHELL, SP4};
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
            .style(|_, s| components::input_style(s))
    };
    let mut pick = row![].spacing(SP1);
    for a in agents {
        pick = pick.push(chip(
            a,
            None,
            *a == f.agent,
            Msg::Role(RoleMsg::Agent(a.clone())),
        ));
    }
    let ok = !f.name.trim().is_empty() && protoagent_core::roles::mem_ok(&f.mem);
    let save = |label, kind, start| {
        btn(label, kind, false, None, Msg::Noop)
            .on_press_maybe(ok.then_some(Msg::Role(RoleMsg::Save { start })))
    };
    let mut foot = row![].spacing(SP2);
    if edit {
        let del = if f.confirm {
            "Delete for good"
        } else {
            "Delete role"
        };
        foot = foot.push(btn(del, K::Quiet, false, None, Msg::Role(RoleMsg::Delete)));
    }
    let card = boxed(
        column![
            row![
                semi(if edit { "Edit role" } else { "New role" }, T_TITLE, FG),
                space::horizontal(),
                btn("Esc", K::Quiet, true, None, Msg::Modal(ModalMsg::Close))
            ]
            .align_y(Alignment::Center)
            .padding([SP4, SP5]),
            hline(),
            scrollable(
                column![
                field(
                    "Name",
                    line("e.g. PR reviewer", &f.name, |m| Msg::Modal(ModalMsg::Name(m)))
                        .id(INPUT_ID)
                        .on_submit(Msg::Role(RoleMsg::Save { start: false }))
                        .into()
                ),
                field("Agent", pick.into()),
                field(
                    "Prompt",
                    column![
                        text_editor(prompt)
                            .placeholder("What this agent does every time it starts")
                            .on_action(|x| Msg::Role(RoleMsg::Prompt(x)))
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
                            if crate::persist::agent_caps(&f.agent).user_prompt {
                                "Sent as the first message when a session starts from this role."
                            } else {
                                "This agent does not take a first message on the command line."
                            },
                            T_META,
                            FG_3
                        ),
                        if crate::persist::agent_caps(&f.agent).user_prompt {
                            let mut pills = iced::widget::Row::new().spacing(SP1);
                            let mut shown = 0usize;
                            if let Some(cfg) = project_config {
                                for s in cfg.skills.iter().take(16) {
                                    let (svg, accent, prefix) = match s.kind {
                                        SkillKind::Skill => {
                                            (components::ICON_SPARK, EXT_DOC, "/")
                                        }
                                        SkillKind::Command => {
                                            (components::ICON_SLASH, EXT_CODE, "/")
                                        }
                                        SkillKind::Agent => {
                                            (components::ICON_AT, EXT_CODE, "@")
                                        }
                                    };
                                    let token = format!("{prefix}{}", s.name);
                                    let scoped = !s.allowed_tools.is_empty();
                                    let label = if scoped {
                                        format!("{token} · scoped")
                                    } else {
                                        token.clone()
                                    };
                                    pills = pills.push(entity_pill_btn(
                                        Some(svg),
                                        label,
                                        Some(accent),
                                        true,
                                        Msg::Role(RoleMsg::InsertToken { token, scoped }),
                                    ));
                                    shown += 1;
                                }
                            }
                            if shown == 0 {
                                for cmd in project_commands.iter().take(12) {
                                    let (svg, accent, prefix) = if cmd.kind == "agent" {
                                        (components::ICON_AT, EXT_CODE, "@")
                                    } else if cmd.kind == "command" {
                                        (components::ICON_SLASH, EXT_CODE, "/")
                                    } else {
                                        (components::ICON_SPARK, EXT_DOC, "/")
                                    };
                                    let token = format!("{prefix}{}", cmd.name);
                                    let scoped = !cmd.allowed_tools.is_empty();
                                    let label = if scoped {
                                        format!("{token} · scoped")
                                    } else {
                                        token.clone()
                                    };
                                    pills = pills.push(entity_pill_btn(
                                        Some(svg),
                                        label,
                                        Some(accent),
                                        true,
                                        Msg::Role(RoleMsg::InsertToken { token, scoped }),
                                    ));
                                    shown += 1;
                                }
                            }
                            if shown > 0 {
                                Element::from(
                                    column![
                                        t("Project skills, commands & agents (scoped sets dontAsk):", theme::T_CAP, FG_3),
                                        pills.wrap().vertical_spacing(SP1),
                                    ]
                                    .spacing(SP1),
                                )
                            } else {
                                Element::from(space::horizontal().width(0))
                            }
                        } else {
                            Element::from(space::horizontal().width(0))
                        }
                    ]
                    .spacing(SP1)
                    .into()
                ),
                chip(
                    "Run in its own git worktree",
                    None,
                    f.worktree,
                    Msg::Role(RoleMsg::Worktree(!f.worktree))
                ),
                field(
                    "Memory limit",
                    line("no limit — 4G, 512M", &f.mem, |x| Msg::Role(RoleMsg::Mem(x))).into()
                ),
                agent_fields(
                    &f.agent,
                    &f.launch,
                    catalogs,
                    |x| Msg::Role(RoleMsg::Launch(x)),
                    field,
                ),
                if let Some(cfg) = project_config {
                    let mut seen_hooks = std::collections::BTreeSet::new();
                    let mut hook_pills = iced::widget::Row::new().spacing(SP1);
                    let mut any_hooks = false;
                    for h in cfg.hooks.iter().filter(|h| h.scope == ConfigScope::Project) {
                        if !seen_hooks.insert(h.rel_path.as_str()) {
                            continue;
                        }
                        let active = crate::app::has_settings_arg(&f.launch.extra_args, &h.rel_path);
                        let fname = std::path::Path::new(&h.rel_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&h.rel_path);
                        let text = if active {
                            format!("{fname} · on")
                        } else {
                            fname.to_string()
                        };
                        hook_pills = hook_pills.push(entity_pill_btn(
                            Some(components::ICON_HOOK),
                            text,
                            active.then_some(EXT_SHELL),
                            true,
                            Msg::Role(RoleMsg::ToggleHook {
                                rel_path: h.rel_path.clone(),
                            }),
                        ));
                        any_hooks = true;
                    }
                    if any_hooks {
                        Element::from(
                            column![
                                t("Project hooks (--settings)", T_META, FG_2),
                                hook_pills.wrap().vertical_spacing(SP1),
                            ]
                            .spacing(SP1),
                        )
                    } else {
                        Element::from(space::horizontal().width(0))
                    }
                } else {
                    Element::from(space::horizontal().width(0))
                },
                field(
                    "Extra arguments",
                    line("--add-dir ../shared", &f.launch.extra_args, |x| Msg::Role(RoleMsg::Extra(x)))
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
            .padding(Padding::ZERO.top(theme::header_height(crate::MAC))),
    )
    .on_press(Msg::Noop)
    .into()
}

/// Chips that set one launch option; `on` says where the changed settings go.
pub(super) fn launch_chips<'a>(
    launch: &crate::persist::LaunchOpts,
    opts: &[(&str, &str)],
    cur: &str,
    set: fn(&mut crate::persist::LaunchOpts, String),
    on: fn(crate::persist::LaunchOpts) -> Msg,
) -> Element<'a, Msg> {
    let mut r = row![].spacing(SP1);
    for (val, title) in opts {
        let mut n = launch.clone();
        set(&mut n, (*val).to_string());
        r = r.push(components::chip(title, None, cur == *val, on(n)));
    }
    r.wrap().vertical_spacing(SP1).into()
}

/// Model chips for an agent family (UI-owned labels; domain flags stay in `protoagent_core`).
pub(crate) fn model_chips(
    kind: crate::persist::AgentKind,
    models: &[protoagent_protocol::CatalogModel],
) -> Vec<(String, String)> {
    if !models.is_empty() {
        let mut out = vec![(String::new(), "Default".into())];
        out.extend(models.iter().map(|m| (m.id.clone(), m.label.clone())));
        return out;
    }
    components::agent_ui_spec(kind)
        .default_models
        .iter()
        .map(|(v, l)| ((*v).to_string(), (*l).to_string()))
        .collect()
}

/// Effort chips `(cli_value, label)` for an agent family.
pub(crate) fn effort_chips(
    kind: crate::persist::AgentKind,
) -> &'static [(&'static str, &'static str)] {
    components::agent_ui_spec(kind).effort_options
}

/// One launch setting: its title, the options with the settings each one gives, and which one
/// is on now.
pub(crate) struct LaunchField {
    pub title: &'static str,
    pub opts: Vec<(String, crate::persist::LaunchOpts)>,
    pub cur: usize,
}

/// Model, effort, permissions, sandbox, and custom `--agent` that `agent` takes.
pub(crate) fn launch_fields(
    agent: &str,
    launch: &crate::persist::LaunchOpts,
    catalogs: Option<
        &std::collections::HashMap<
            protoagent_core::agent::AgentKind,
            protoagent_protocol::AgentCatalog,
        >,
    >,
) -> Vec<LaunchField> {
    use crate::persist::{AgentKind, LaunchOpts, Perm};
    let kind = AgentKind::from_name(agent);
    let caps = kind.caps();
    let field = |title, opts: &[(&str, &str)], cur: &str, set: &dyn Fn(&mut LaunchOpts, String)| {
        LaunchField {
            title,
            opts: opts
                .iter()
                .map(|(val, label)| {
                    let mut n = launch.clone();
                    set(&mut n, (*val).to_string());
                    ((*label).to_string(), n)
                })
                .collect(),
            cur: opts.iter().position(|(v, _)| *v == cur).unwrap_or(0),
        }
    };
    let perm = match launch.perm {
        Perm::Ask => "ask",
        Perm::AcceptEdits => "edits",
        Perm::Auto => {
            if caps.permissions.is_some_and(|p| p.auto_mode.is_some()) {
                "auto"
            } else {
                "edits"
            }
        }
        Perm::DontAsk => {
            if caps.permissions.is_some_and(|p| p.dont_ask_mode.is_some()) {
                "dont_ask"
            } else {
                "edits"
            }
        }
        Perm::Bypass => "bypass",
    };
    let mut out = Vec::new();
    let catalog = catalogs.and_then(|m| m.get(&kind));
    let cat_models = catalog.map(|c| c.models.as_slice()).unwrap_or(&[]);
    let custom_agents = catalog.map(|c| c.custom_agents.as_slice()).unwrap_or(&[]);
    let models = model_chips(kind, cat_models);
    if caps.supports_model && !models.is_empty() {
        let refs: Vec<(&str, &str)> = models
            .iter()
            .map(|(v, l)| (v.as_str(), l.as_str()))
            .collect();
        out.push(field("Model", &refs, &launch.model, &|o, v| {
            o.model = v;
            if !kind.model_supports_effort(&o.model) {
                o.effort.clear();
            }
        }));
    }
    if kind.model_supports_effort(&launch.model) {
        let opts = effort_chips(kind);
        out.push(field("Effort", opts, &launch.effort, &|o, v| o.effort = v));
    }
    if let Some(perms) = caps.permissions {
        let mut perm_opts: Vec<(&str, &str)> = vec![("ask", "Ask"), ("edits", "Accept edits")];
        if perms.auto_mode.is_some() {
            perm_opts.push(("auto", "Auto"));
        }
        if perms.dont_ask_mode.is_some() {
            perm_opts.push(("dont_ask", "Don't ask"));
        }
        perm_opts.push(("bypass", "⚠ Bypass"));
        out.push(field("Permissions", &perm_opts, perm, &|o, v| {
            o.perm = match v.as_str() {
                "ask" => Perm::Ask,
                "edits" => Perm::AcceptEdits,
                "auto" => Perm::Auto,
                "dont_ask" => Perm::DontAsk,
                _ => Perm::Bypass,
            }
        }));
    }
    if caps.supports_sandbox {
        out.push(field(
            "Sandbox",
            &[("off", "Off"), ("on", "Sandbox")],
            if launch.sandbox { "on" } else { "off" },
            &|o, v| o.sandbox = v == "on",
        ));
    }
    if caps.supports_custom_agent && !custom_agents.is_empty() {
        let mut opts: Vec<(&str, &str)> = vec![("", "Default")];
        for name in custom_agents {
            opts.push((name.as_str(), name.as_str()));
        }
        out.push(field(
            "Agent profile",
            &opts,
            &launch.custom_agent,
            &|o, v| o.custom_agent = v,
        ));
    }
    out
}

/// `launch_fields` as chips: the launch popover and role editor.
pub(super) fn agent_fields<'a>(
    agent: &str,
    launch: &crate::persist::LaunchOpts,
    catalogs: Option<
        &std::collections::HashMap<
            protoagent_core::agent::AgentKind,
            protoagent_protocol::AgentCatalog,
        >,
    >,
    on: fn(crate::persist::LaunchOpts) -> Msg,
    field: impl Fn(&'static str, Element<'a, Msg>) -> Element<'a, Msg>,
) -> Element<'a, Msg> {
    let mut c = column![].spacing(SP3);
    for f in launch_fields(agent, launch, catalogs) {
        let mut r = row![].spacing(SP1);
        for (i, (label, n)) in f.opts.into_iter().enumerate() {
            r = r.push(components::chip(&label, None, i == f.cur, on(n)));
        }
        c = c.push(field(f.title, r.wrap().vertical_spacing(SP1).into()));
    }
    c.into()
}

/// The `.lspop` of the mockup.
pub(super) fn launch_body<'a>(
    launch: &crate::persist::LaunchOpts,
    agent: &str,
    catalogs: Option<
        &std::collections::HashMap<
            protoagent_core::agent::AgentKind,
            protoagent_protocol::AgentCatalog,
        >,
    >,
    node_clients: Option<&[protoagent_core::project_config::InstalledClient]>,
) -> Element<'a, Msg> {
    use crate::persist::LaunchOpts as O;
    use components::{label, Kind as Btn};
    use iced::widget::Column;

    let field = |title: &'static str, body: Element<'a, Msg>| -> Element<'a, Msg> {
        column![label(title), body].spacing(SP1).into()
    };
    let chips = |opts: &[(&str, &str)], cur: &str, set: fn(&mut O, String)| {
        launch_chips(launch, opts, cur, set, |m| Msg::View(ViewMsg::SetLaunch(m)))
    };
    let entry = |hint: &'static str, value: &str, set: fn(&mut O, String)| {
        let o = launch.clone();
        text_input(hint, value)
            .on_input(move |v| {
                let mut n = o.clone();
                set(&mut n, v);
                Msg::View(ViewMsg::SetLaunch(n))
            })
            .on_submit(Msg::Modal(ModalMsg::Close))
            .size(T_BODY)
            .padding([SP1, SP3])
            .style(|_, s| text_input::Style {
                selection: theme::DECOR,
                ..components::input_style(s)
            })
    };

    let caps = crate::persist::agent_caps(agent);
    let mut c: Column<'a, Msg> = column![].spacing(SP3);
    if caps.supports_model || caps.supports_effort || caps.permissions.is_some() {
        c = c.push(agent_fields(
            agent,
            launch,
            catalogs,
            |m| Msg::View(ViewMsg::SetLaunch(m)),
            field,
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
    if caps.headless {
        c = c.push(field(
            "View",
            chips(
                &[("pty", "Terminal"), ("headless", "Feed (experimental)")],
                if launch.headless { "headless" } else { "pty" },
                |o, v| o.headless = v == "headless",
            ),
        ));
    }
    if caps.supports_no_settings {
        c = c.push(field(
            "Settings",
            chips(
                &[
                    ("all", "User, project, local"),
                    ("none", "None: no hooks or plugins"),
                ],
                if launch.no_settings { "none" } else { "all" },
                |o, v| o.no_settings = v == "none",
            ),
        ));
    }
    let mem = launch.mem_max.trim();
    let mut limit = column![entry("no limit", &launch.mem_max, |o, v| o.mem_max = v)].spacing(SP1);
    if !mem.is_empty() && !protoagent_core::budgets::parse_size(mem).is_some_and(|b| b > 0) {
        limit = limit.push(t("Use a size such as 4G or 512M", T_META, FG_3));
    }
    c = c.push(field("Memory limit", limit.into()));
    if caps.user_prompt {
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
    .push(acp_profile_groups_view(agent, node_clients))
    .push(
        row![
            btn(
                "Reset to project defaults",
                Btn::Quiet,
                true,
                None,
                Msg::View(ViewMsg::SetLaunch(O::default()))
            ),
            space::horizontal(),
            btn("Done", Btn::Normal, true, None, Msg::Modal(ModalMsg::Close))
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    )
    .into()
}

/// Partitioned ACP profiles for the Launch Modal: First-Class profiles first, Generic/Community
/// profiles folded below, separated into installed vs missing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AcpProfileGroups {
    pub first_class_installed: Vec<String>,
    pub first_class_missing: Vec<String>,
    pub generic_installed: Vec<String>,
    pub generic_missing: Vec<String>,
}

/// Groups ACP profile names using `protoagent_core::pipeline::preflight::is_first_class_acp_profile`.
pub(crate) fn group_acp_profiles(
    profiles: &[String],
    is_installed: impl Fn(&str) -> bool,
) -> AcpProfileGroups {
    let mut g = AcpProfileGroups::default();
    for name in profiles {
        let fc = protoagent_core::pipeline::preflight::is_first_class_acp_profile(name);
        let inst = is_installed(name);
        match (fc, inst) {
            (true, true) => g.first_class_installed.push(name.clone()),
            (true, false) => g.first_class_missing.push(name.clone()),
            (false, true) => g.generic_installed.push(name.clone()),
            (false, false) => g.generic_missing.push(name.clone()),
        }
    }
    g
}

fn readiness_badge<'a>(label: &'static str) -> Element<'a, Msg> {
    container(t(label, theme::T_CAP, FG_2))
        .padding([theme::SP_XS, SP2])
        .style(|_| components::surface(CANVAS, LINE_2, theme::R_PILL))
        .into()
}

fn acp_status_pill<'a>(name: &str, status: &str, active: bool) -> Element<'a, Msg> {
    let border = if active { FG_2 } else { LINE_2 };
    container(
        row![
            t(
                name.to_string(),
                theme::T_CAP,
                if active { FG } else { FG_2 }
            ),
            t(status.to_string(), theme::T_CAP, FG_3),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center),
    )
    .padding([theme::SP_XS, SP2])
    .style(move |_| components::surface(CANVAS, border, theme::R_PILL))
    .into()
}

fn acp_profile_groups_view<'a>(
    active_agent: &str,
    node_clients: Option<&[protoagent_core::project_config::InstalledClient]>,
) -> Element<'a, Msg> {
    use protoagent_core::pipeline::preflight::{
        check_profile_readiness, is_first_class_acp_profile, ProfileReadiness,
    };
    let mut all_acp: Vec<String> = protoagent_core::profiles::BUILTIN
        .iter()
        .filter(|n| is_first_class_acp_profile(n))
        .map(|n| (*n).to_string())
        .collect();
    if let Some(clients) = node_clients {
        for c in clients {
            if !all_acp.contains(&c.id) && c.id != "claude" && c.id != "codex" && c.id != "shell" {
                all_acp.push(c.id.clone());
            }
        }
    }
    let Some(clients) = node_clients else {
        return column![
            components::label("ACP profiles · First-Class"),
            row![
                readiness_badge("Checking…"),
                t(all_acp.join(", "), theme::T_CAP, FG_3),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ]
        .spacing(SP1)
        .into();
    };
    let groups = group_acp_profiles(&all_acp, |name| {
        clients
            .iter()
            .find(|c| c.id == name)
            .is_some_and(|c| c.installed)
    });
    let mut col = column![components::label("ACP profiles · First-Class")].spacing(SP1);
    if !groups.first_class_installed.is_empty() {
        let mut row_inst = row![].spacing(SP1).align_y(Alignment::Center);
        for name in &groups.first_class_installed {
            let client = clients.iter().find(|c| c.id == *name);
            let status = protoagent_core::profiles::Profile::builtin(name)
                .map(|prof| {
                    let installed = client.is_some_and(|c| c.installed);
                    let ver = client.and_then(|c| c.version.as_deref());
                    check_profile_readiness(&prof, installed, ver, |k| {
                        std::env::var_os(k).is_some_and(|v| !v.is_empty())
                    })
                    .label()
                })
                .unwrap_or(ProfileReadiness::Ready.label());
            row_inst = row_inst.push(acp_status_pill(name, status, name == active_agent));
        }
        col = col.push(row_inst.wrap().vertical_spacing(SP1));
    }
    if !groups.first_class_missing.is_empty() {
        let missing = groups.first_class_missing.join(", ");
        col = col.push(
            row![
                readiness_badge("Not installed"),
                t(missing, theme::T_CAP, FG_3),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        );
    }
    if !groups.generic_installed.is_empty() || !groups.generic_missing.is_empty() {
        let total = groups.generic_installed.len() + groups.generic_missing.len();
        let names = groups
            .generic_installed
            .iter()
            .chain(groups.generic_missing.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        col = col.push(t(
            format!("Generic / Community ACP ({total}) — {names}"),
            theme::T_CAP,
            FG_3,
        ));
    }
    col.into()
}
