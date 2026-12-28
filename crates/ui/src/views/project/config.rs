//! Project `Config` tab (Variant B): 2-column layout with a `204px` category sidebar,
//! project-scoped expandable multi-file skill bundles with `Open folder` and `Run` actions,
//! hooks, client settings/MCP/profiles, write-only `.env.proto` integrations, and a footer
//! link to the Node `Agents` tab for installed CLI binaries and user (`~`) configs.

use super::*;
use crate::app::{ConfigMsg, ConfigSection, FleetMsg, NewTemplateKind};
use crate::views::config_rows::{
    card_group, client_config_row, hook_row, icon_tile, instruction_row, section_header,
    skill_bundle_row, SkillRowOpts,
};
use components::{
    area, boxed, btn, entity_pill, entity_pill_btn, hline, icon, label, semi, state_block, surface,
    t, vline, Block, Kind,
};
use iced::widget::{button, column, text_input};
use iced::{Background, Color};
use protoagent_core::project_config::{
    ClientConfigEntry, ConfigScope, HookEntry, InstructionEntry, IntegrationStatus, SkillEntry,
    SkillKind,
};
use theme::{
    DECOR, EXT_CODE, EXT_DATA, EXT_DOC, EXT_SHELL, FG, FG_2, FG_3, HOVER, LINE_2, POS, RAISED, R_L,
    R_M, SP1, SP2, SP3, SP4, SP_S, SP_XS, T_BODY, T_CAP, T_META,
};

const SIDEBAR_W: f32 = 204.0;

fn is_project(scope: ConfigScope) -> bool {
    scope == ConfigScope::Project
}

/// Count shown on the `Config` project tab.
pub(super) fn tab_count(p: &ProjectState) -> usize {
    let cfg = &p.config;
    cfg.instructions
        .iter()
        .filter(|e| is_project(e.scope))
        .count()
        + cfg.skills.iter().filter(|e| is_project(e.scope)).count()
        + cfg.hooks.iter().filter(|e| is_project(e.scope)).count()
        + cfg
            .client_configs
            .iter()
            .filter(|e| is_project(e.scope))
            .count()
        + cfg.integrations.iter().filter(|i| i.configured).count()
}

/// Workspace panel wrapping project `Config` inside a `:config:<path>` tool tab.
pub(in crate::views) fn panel<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let key = p.key();
    let general = (app.node(&key.node).home.cards.iter()).any(|c| c.general && c.key() == key);
    let path_shown = if general {
        "~".to_string()
    } else {
        tilde(&p.path)
    };
    let head = row![
        semi(p.info.name.clone(), theme::T_PAGE, FG),
        iced::widget::mouse_area(id(path_shown, FG_3))
            .on_press(Msg::Window(WindowMsg::CopyText(
                p.path.clone(),
                "path copied"
            )))
            .interaction(iced::mouse::Interaction::Pointer),
        space::horizontal(),
    ]
    .spacing(SP3)
    .align_y(Alignment::Center);
    components::scroll(
        column![head, hline(), view(app, p)]
            .spacing(SP4)
            .padding(theme::SP5)
            .width(Length::Fill),
    )
}

pub(super) fn view<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let pk = p.key();
    let ui = app.config_of(&pk);
    let cfg = &p.config;
    let n_instr = cfg
        .instructions
        .iter()
        .filter(|e| is_project(e.scope))
        .count();
    let n_skills = cfg.skills.iter().filter(|e| is_project(e.scope)).count();
    let n_hooks = cfg.hooks.iter().filter(|e| is_project(e.scope)).count();
    let n_client = cfg
        .client_configs
        .iter()
        .filter(|e| is_project(e.scope))
        .count();
    let n_integ = cfg.integrations.len();

    let cur = ui.section;
    let sidebar = column![
        nav_item(
            &pk,
            components::ICON_BOOK,
            "Instructions",
            n_instr,
            cur == ConfigSection::Instructions,
            ConfigSection::Instructions,
        ),
        nav_item(
            &pk,
            components::ICON_SPARK,
            "Skills & Commands",
            n_skills,
            cur == ConfigSection::Skills,
            ConfigSection::Skills,
        ),
        nav_item(
            &pk,
            components::ICON_HOOK,
            "Hooks",
            n_hooks,
            cur == ConfigSection::Hooks,
            ConfigSection::Hooks,
        ),
        nav_item(
            &pk,
            components::ICON_SLIDERS,
            "Settings & MCP",
            n_client,
            cur == ConfigSection::SettingsMcp,
            ConfigSection::SettingsMcp,
        ),
        container(hline()).padding([SP1, SP2]),
        nav_item(
            &pk,
            components::ICON_PLUG,
            "Integrations",
            n_integ,
            cur == ConfigSection::Integrations,
            ConfigSection::Integrations,
        ),
        space::vertical().height(SP3),
        node_config_link(p.node.clone()),
        iced::widget::text("Global client binaries and user (~) configs live on the node screen.")
            .size(T_CAP)
            .color(FG_3)
            .width(Length::Fill),
    ]
    .spacing(SP1)
    .width(SIDEBAR_W);

    let detail = match cur {
        ConfigSection::Instructions => instructions_section(p),
        ConfigSection::Skills => skills_section(app, p),
        ConfigSection::Hooks => hooks_section(app, p),
        ConfigSection::SettingsMcp => client_section(p),
        ConfigSection::Integrations => integrations_section(app, p),
    };

    row![
        sidebar,
        container(vline()).height(Length::Fill),
        container(detail).width(Length::Fill),
    ]
    .spacing(SP4)
    .align_y(Alignment::Start)
    .width(Length::Fill)
    .into()
}

fn nav_item<'a>(
    project: &ProjectKey,
    svg_icon: &'static str,
    name: &'static str,
    count: usize,
    active: bool,
    section: ConfigSection,
) -> El<'a> {
    let fg = if active { FG } else { FG_2 };
    let bar = container(space::horizontal())
        .width(theme::SP_XS)
        .height(Length::Fill)
        .style(move |_| {
            surface(
                if active { FG } else { Color::TRANSPARENT },
                Color::TRANSPARENT,
                0.0,
            )
        });
    let entry = area(
        container(
            row![
                icon(svg_icon, 13.0, fg),
                t(name, T_BODY, fg),
                space::horizontal(),
                t(count.to_string(), T_CAP, FG_3),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        )
        .padding([SP2, SP3])
        .width(Length::Fill),
        active,
        Msg::Config(ConfigMsg::SelectSection(project.clone(), section)),
    )
    .width(Length::Fill);
    iced::widget::stack![entry, bar].into()
}

fn node_config_link<'a>(node: crate::NodeId) -> El<'a> {
    button(
        row![
            icon(components::ICON_SLIDERS, 13.0, FG_2),
            components::fit("Node config (~)", T_META, FG_2, theme::SANS),
            icon(components::ICON_ARROW_RIGHT, 12.0, FG_3),
        ]
        .spacing(SP_S)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding([SP1, SP2])
    .width(Length::Fill)
    .style(|_, s| {
        let hot = matches!(s, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hot { HOVER } else { theme::BTN_BG })),
            text_color: FG,
            border: components::edge(if hot { DECOR } else { LINE_2 }, R_M),
            ..Default::default()
        }
    })
    .on_press(Msg::Fleet(FleetMsg::OpenTab(node, crate::NodeTab::Agents)))
    .into()
}

fn used_by_row<'a>(p: &ProjectState, used_by: &'a [String]) -> Option<El<'a>> {
    if used_by.is_empty() {
        return None;
    }
    let mut r = row![t("Used by", T_CAP, FG_3)]
        .spacing(SP1)
        .align_y(Alignment::Center);
    for owner in used_by {
        let is_pipeline = owner.starts_with("pipeline:");
        if is_pipeline {
            r = r.push(entity_pill(
                Some(components::ICON_SYMLINK),
                owner.clone(),
                Some(EXT_CODE),
                false,
            ));
        } else {
            r = r.push(entity_pill_btn(
                Some(components::ICON_SYMLINK),
                owner.clone(),
                Some(EXT_CODE),
                false,
                Msg::Config(ConfigMsg::RunUsedByRole {
                    project: p.key(),
                    role_name: owner.clone(),
                }),
            ));
        }
    }
    Some(r.wrap().vertical_spacing(SP1).into())
}

fn new_template_card<'a>(
    app: &'a App,
    p: &'a ProjectState,
    kinds: &[NewTemplateKind],
) -> Option<El<'a>> {
    let pk = p.key();
    let form = app.config_of(&pk).new_form.as_ref()?;
    if !kinds.contains(&form.kind) {
        return None;
    }
    let pk_in = pk.clone();
    let ph = match form.kind {
        NewTemplateKind::Skill => "e.g. deploy-check",
        NewTemplateKind::Command => "e.g. release-notes",
        NewTemplateKind::Hook => "e.g. post-test",
    };
    let mut c = column![
        semi(format!("New {}", form.kind.label()), T_BODY, FG),
        row![
            text_input(ph, &form.name)
                .on_input(move |s| Msg::Config(ConfigMsg::NewName(pk_in.clone(), s)))
                .on_submit(Msg::Config(ConfigMsg::SubmitNew(pk.clone())))
                .size(T_BODY)
                .font(theme::MONO)
                .padding([SP1, SP3])
                .width(280)
                .style(|_, s| components::input_style(s)),
            btn(
                if form.creating {
                    "Creating…"
                } else {
                    "Create & open"
                },
                Kind::Primary,
                true,
                None,
                Msg::Config(ConfigMsg::SubmitNew(pk.clone())),
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                true,
                None,
                Msg::Config(ConfigMsg::CancelNew(pk))
            ),
        ]
        .spacing(SP2)
        .align_y(Alignment::Center),
    ]
    .spacing(SP2);
    if let Some(err) = &form.error {
        c = c.push(components::broken_pill(
            Some(components::ICON_WARN),
            err.clone(),
        ));
    }
    Some(
        boxed(c, RAISED, LINE_2, R_L)
            .padding(SP3)
            .width(Length::Fill)
            .into(),
    )
}

// ── Instructions & Rules ──

fn instructions_section<'a>(p: &'a ProjectState) -> El<'a> {
    let items: Vec<&InstructionEntry> = p
        .config
        .instructions
        .iter()
        .filter(|e| is_project(e.scope))
        .collect();
    let head = section_header(
        "Instructions & Rules",
        "Markdown context loaded automatically by agents (CLAUDE.md, AGENTS.md, rules).".into(),
        None,
    );
    let body: El = if items.is_empty() {
        state_block(Block::Empty {
            title: "No instruction files found".into(),
            why: "Add CLAUDE.md, AGENTS.md, or .claude/rules/*.md to guide agents in this project."
                .into(),
            action: None,
        })
    } else {
        let count = items.len();
        let rows = items
            .into_iter()
            .map(|e| instruction_row(&p.node, e, true))
            .collect();
        card_group("Instruction files", count, rows)
    };
    column![head, body].spacing(SP3).into()
}

// ── Skills, Commands & Subagents ──

fn skills_section<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let items: Vec<&SkillEntry> = p
        .config
        .skills
        .iter()
        .filter(|e| is_project(e.scope))
        .collect();
    let default_agent = if app.launch.agent.is_empty() {
        "default agent"
    } else {
        app.launch.agent.as_str()
    };
    let head = section_header(
        "Skills & Commands",
        format!("Run opens a session on your default agent ({default_agent}) in this project with the skill or role attached."),
        Some((
            "+ New skill",
            Kind::Primary,
            Msg::Config(ConfigMsg::OpenNew(p.key(), NewTemplateKind::Skill)),
        )),
    );
    let mut c = column![head].spacing(SP3);
    if let Some(card) =
        new_template_card(app, p, &[NewTemplateKind::Skill, NewTemplateKind::Command])
    {
        c = c.push(card);
    }
    let body: El = if items.is_empty() {
        state_block(Block::Empty {
            title: "No skills or commands found".into(),
            why: "Create a skill under .claude/skills/<name>/SKILL.md or open Node config (~) for user skills."
                .into(),
            action: None,
        })
    } else {
        let count = items.len();
        let rows = items
            .into_iter()
            .map(|s| {
                let token = if s.kind == SkillKind::Agent {
                    format!("@{}", s.name)
                } else {
                    format!("/{}", s.name)
                };
                let linked_role_id = s.used_by.iter().find_map(|owner| {
                    p.roles
                        .iter()
                        .find(|r| r.name == *owner)
                        .map(|r| r.id.clone())
                });
                let pk = p.key();
                skill_bundle_row(
                    &p.node,
                    s,
                    app.config_of(&pk).expanded_skills.contains(&s.entry_path),
                    SkillRowOpts {
                        show_client: true,
                        show_folder: true,
                        toggle_msg: Msg::Config(ConfigMsg::ToggleSkillBundle(
                            pk.clone(),
                            s.entry_path.clone(),
                        )),
                        run_msg: Some(Msg::Session(SessionMsg::RunEntity {
                            project: pk,
                            name: s.name.clone(),
                            token,
                            role_id: linked_role_id,
                            scoped: !s.allowed_tools.is_empty(),
                        })),
                        used_by: used_by_row(p, &s.used_by),
                    },
                )
            })
            .collect();
        card_group("Skills, commands & subagents", count, rows)
    };
    c.push(body).into()
}

// ── Hooks ──

fn hooks_section<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let items: Vec<&HookEntry> = p
        .config
        .hooks
        .iter()
        .filter(|e| is_project(e.scope))
        .collect();
    let head = section_header(
        "Hooks",
        "Event hooks from Claude settings, .protoagent/hooks/*.json, and Codex notify.".into(),
        Some((
            "+ New hook",
            Kind::Primary,
            Msg::Config(ConfigMsg::OpenNew(p.key(), NewTemplateKind::Hook)),
        )),
    );
    let mut c = column![head].spacing(SP3);
    if let Some(card) = new_template_card(app, p, &[NewTemplateKind::Hook]) {
        c = c.push(card);
    }
    let body: El = if items.is_empty() {
        state_block(Block::Empty {
            title: "No hooks found".into(),
            why: "Add a hook JSON under .protoagent/hooks/ or configure hooks in .claude/settings.json.".into(),
            action: None,
        })
    } else {
        let count = items.len();
        let rows = items
            .into_iter()
            .map(|h| hook_row(&p.node, h, used_by_row(p, &h.used_by)))
            .collect();
        card_group("Hooks bound to this project", count, rows)
    };
    c.push(body).into()
}

// ── Client Settings, MCP & Profiles ──

fn client_section<'a>(p: &'a ProjectState) -> El<'a> {
    let items: Vec<&ClientConfigEntry> = p
        .config
        .client_configs
        .iter()
        .filter(|e| is_project(e.scope))
        .collect();
    let head = section_header(
        "Settings & MCP",
        "Client configuration manifests, MCP server lists (no env secrets shown), and profile budgets.".into(),
        None,
    );
    let body: El = if items.is_empty() {
        state_block(Block::Empty {
            title: "No client settings or MCP files found".into(),
            why: "Add .mcp.json, .claude/settings.json, or .protoagent/agents.d/*.toml.".into(),
            action: None,
        })
    } else {
        let count = items.len();
        let rows = items
            .into_iter()
            .map(|e| client_config_row(&p.node, e, true))
            .collect();
        card_group("Client settings, MCP & profiles", count, rows)
    };
    column![head, body].spacing(SP3).into()
}

// ── Integrations (.env.proto, write-only) ──

fn integrations_section<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let head = section_header(
        "Integrations",
        "Stored in <project>/.env.proto with mode 0600. Values are write-only and never leave the node.".into(),
        Some((
            "+ Custom key",
            Kind::Primary,
            Msg::Config(ConfigMsg::OpenSecretForm {
                project: p.key(),
                key: String::new(),
                label: "Custom key".into(),
                is_custom: true,
            }),
        )),
    );
    let mut c = column![head].spacing(SP3);

    let pk = p.key();
    if let Some(form) = &app.config_of(&pk).secret_form {
        let pk_k = pk.clone();
        let pk_v = pk.clone();
        let mut fc = column![semi(
            if form.is_custom {
                "Set custom .env.proto key".into()
            } else {
                format!("Set {} ({})", form.key, form.label)
            },
            T_BODY,
            FG
        )]
        .spacing(SP2);
        let mut inputs = row![].spacing(SP2).align_y(Alignment::Center);
        if form.is_custom {
            inputs = inputs.push(
                text_input("KEY_NAME", &form.key)
                    .on_input(move |s| Msg::Config(ConfigMsg::SecretKeyInput(pk_k.clone(), s)))
                    .size(T_BODY)
                    .font(theme::MONO)
                    .padding([SP1, SP3])
                    .width(200)
                    .style(|_, s| components::input_style(s)),
            );
        }
        inputs = inputs
            .push(
                text_input("Paste secret value", &form.value)
                    .on_input(move |s| Msg::Config(ConfigMsg::SecretValueInput(pk_v.clone(), s)))
                    .on_submit(Msg::Config(ConfigMsg::SubmitSecret(pk.clone())))
                    .secure(true)
                    .size(T_BODY)
                    .font(theme::MONO)
                    .padding([SP1, SP3])
                    .width(Length::Fill)
                    .style(|_, s| components::input_style(s)),
            )
            .push(btn(
                if form.saving { "Saving…" } else { "Save" },
                Kind::Primary,
                true,
                None,
                Msg::Config(ConfigMsg::SubmitSecret(pk.clone())),
            ))
            .push(btn(
                "Cancel",
                Kind::Quiet,
                true,
                None,
                Msg::Config(ConfigMsg::CancelSecretForm(pk)),
            ));
        fc = fc.push(inputs);
        if let Some(err) = &form.error {
            fc = fc.push(components::broken_pill(
                Some(components::ICON_WARN),
                err.clone(),
            ));
        }
        c = c.push(
            boxed(fc, RAISED, LINE_2, R_L)
                .padding(SP3)
                .width(Length::Fill),
        );
    }

    if p.config.integrations.is_empty() {
        c = c.push(state_block(Block::Empty {
            title: "No integrations reported yet".into(),
            why: "Refresh this project or update the daemon to manage .env.proto keys.".into(),
            action: None,
        }));
    } else {
        for integ in &p.config.integrations {
            c = c.push(integration_card(app, p, integ));
        }
    }
    c.into()
}

fn integration_card<'a>(app: &'a App, p: &'a ProjectState, integ: &'a IntegrationStatus) -> El<'a> {
    let status_pill = if integ.configured {
        entity_pill(Some(components::ICON_KEY), "Configured", Some(POS), false)
    } else {
        entity_pill(Some(components::ICON_KEY), "Not set", None, false)
    };
    let mut inner = Column::new();
    inner = inner.push(
        container(
            row![
                icon_tile(components::ICON_PLUG, FG_2),
                column![
                    row![semi(integ.name.clone(), T_BODY, FG), status_pill]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    t(integ.description.clone(), T_META, FG_3),
                ]
                .spacing(SP_XS)
                .width(Length::Fill),
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
        )
        .padding([SP2, SP3])
        .width(Length::Fill),
    );
    for k in &integ.keys {
        let busy = app.config_of(&p.key()).secret_busy.contains(&k.key);
        let mut acts = row![].spacing(SP1).align_y(Alignment::Center);
        acts = acts.push(btn(
            if busy {
                "Saving…"
            } else if k.configured {
                "Rotate"
            } else {
                "Set"
            },
            Kind::Normal,
            true,
            None,
            Msg::Config(ConfigMsg::OpenSecretForm {
                project: p.key(),
                key: k.key.clone(),
                label: k.label.clone(),
                is_custom: false,
            }),
        ));
        if k.configured && !busy {
            acts = acts.push(btn(
                "Clear",
                Kind::Quiet,
                true,
                None,
                Msg::Config(ConfigMsg::ClearSecret {
                    project: p.key(),
                    key: k.key.clone(),
                }),
            ));
        }
        inner = inner.push(hline()).push(
            container(
                row![
                    space::horizontal().width(40),
                    t(k.key.clone(), T_CAP, FG_2).font(theme::MONO),
                    t(k.label.clone(), T_CAP, FG_3),
                    if k.configured {
                        entity_pill(None, "set", Some(POS), false)
                    } else {
                        entity_pill(None, "missing", None, false)
                    },
                    space::horizontal(),
                    acts,
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            )
            .padding([SP2, SP3])
            .width(Length::Fill),
        );
    }
    boxed(inner, RAISED, Color::TRANSPARENT, R_L)
        .width(Length::Fill)
        .into()
}

/// Renders R2 category-tinted clickable entity pills for resolved `Role` or `Pipeline` refs.
pub(crate) fn entity_ref_pills<'a>(
    project: &ProjectKey,
    refs: &'a [protoagent_core::project_config::EntityRef],
) -> Option<El<'a>> {
    use protoagent_core::project_config::EntityRefKind;
    if refs.is_empty() {
        return None;
    }
    let mut row_el = Row::new().spacing(SP1).align_y(Alignment::Center);
    for r in refs {
        if r.broken || r.kind == EntityRefKind::Broken {
            let ic = if r.label.starts_with("hook:") {
                components::ICON_HOOK
            } else {
                components::ICON_WARN
            };
            row_el = row_el.push(components::broken_pill(Some(ic), r.label.clone()));
            continue;
        }
        let (svg, accent, mono) = match r.kind {
            EntityRefKind::Skill => (Some(components::ICON_SPARK), Some(EXT_DOC), true),
            EntityRefKind::Command => (Some(components::ICON_SLASH), Some(EXT_CODE), true),
            EntityRefKind::Agent => (Some(components::ICON_AT), Some(EXT_CODE), true),
            EntityRefKind::Hook => (Some(components::ICON_HOOK), Some(EXT_SHELL), true),
            EntityRefKind::Role => (Some(components::ICON_SYMLINK), Some(EXT_CODE), false),
            EntityRefKind::Model => (None, Some(EXT_DATA), true),
            EntityRefKind::Effort => (None, None, false),
            EntityRefKind::Worktree => (Some(components::ICON_SYMLINK), None, false),
            EntityRefKind::Broken => (Some(components::ICON_WARN), None, true),
        };
        let pill = if r.kind == EntityRefKind::Role {
            entity_pill_btn(
                svg,
                r.label.clone(),
                accent,
                mono,
                Msg::View(ViewMsg::ProjectTab(ProjectTab::Roles)),
            )
        } else if let Some(path) = &r.target_path {
            entity_pill_btn(
                svg,
                r.label.clone(),
                accent,
                mono,
                Msg::Config(ConfigMsg::OpenFile(project.node.clone(), path.clone())),
            )
        } else {
            entity_pill(svg, r.label.clone(), accent, mono)
        };
        row_el = row_el.push(pill);
    }
    Some(row_el.wrap().vertical_spacing(SP1).into())
}

/// Compact card listing available project skills, commands, agents, and hooks for Pipelines.
pub(crate) fn project_entities_card<'a>(p: &'a ProjectState) -> Option<El<'a>> {
    let mut pills = Row::new().spacing(SP1).align_y(Alignment::Center);
    let mut count = 0usize;
    for s in p
        .config
        .skills
        .iter()
        .filter(|s| s.scope == ConfigScope::Project)
        .take(12)
    {
        let (svg, accent, prefix) = match s.kind {
            SkillKind::Skill => (components::ICON_SPARK, EXT_DOC, "/"),
            SkillKind::Command => (components::ICON_SLASH, EXT_CODE, "/"),
            SkillKind::Agent => (components::ICON_AT, EXT_CODE, "@"),
        };
        pills = pills.push(entity_pill_btn(
            Some(svg),
            format!("{prefix}{}", s.name),
            Some(accent),
            true,
            Msg::Config(ConfigMsg::OpenFile(p.node.clone(), s.entry_path.clone())),
        ));
        count += 1;
    }
    let mut seen_hooks = std::collections::BTreeSet::new();
    for h in p
        .config
        .hooks
        .iter()
        .filter(|h| h.scope == ConfigScope::Project)
    {
        if !seen_hooks.insert(h.source_path.as_str()) {
            continue;
        }
        let fname = std::path::Path::new(&h.source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&h.rel_path);
        pills = pills.push(entity_pill_btn(
            Some(components::ICON_HOOK),
            format!("hook: {fname}"),
            Some(EXT_SHELL),
            true,
            Msg::Config(ConfigMsg::OpenFile(p.node.clone(), h.source_path.clone())),
        ));
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let head = row![
        label("Project entities"),
        space::horizontal(),
        btn(
            "Open Config",
            Kind::Quiet,
            true,
            None,
            Msg::View(ViewMsg::ProjectTab(ProjectTab::Config)),
        ),
    ]
    .align_y(Alignment::Center);
    Some(
        column![
            head,
            boxed(
                pills.wrap().vertical_spacing(SP1),
                RAISED,
                Color::TRANSPARENT,
                R_L
            )
            .padding([SP2, SP3])
            .width(Length::Fill),
        ]
        .spacing(SP2)
        .into(),
    )
}
