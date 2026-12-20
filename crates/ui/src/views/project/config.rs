//! Project `Config` tab (Variant B): 2-column layout with a `204px` category sidebar,
//! `Show user (~)` scope toggle, expandable multi-file skill bundles with `Open folder` and
//! `Run` actions, hooks, client settings/MCP/profiles, and write-only `.env.proto` integrations.

use super::*;
use crate::app::{ConfigMsg, ConfigSection, NewTemplateKind};
use components::{
    area, boxed, btn, entity_pill, entity_pill_btn, hline, icon, icon_btn_s, id, label, scope_pill,
    semi, state_block, surface, t, vline, Block, Kind,
};
use iced::widget::{button, column, text_input};
use iced::{Background, Color};
use protoagent_core::project_config::{
    ClientConfigEntry, ClientConfigKind, ConfigScope, HookEntry, InstructionEntry,
    IntegrationStatus, SkillEntry, SkillFile, SkillFileKind, SkillKind,
};
use theme::{
    CANVAS, DECOR, EXT_CODE, EXT_DATA, EXT_DOC, EXT_SHELL, FG, FG_2, FG_3, HOVER, LINE, LINE_2,
    OVERLAY, PICKED, POS, RAISED, R_L, R_M, R_S, SP1, SP2, SP3, SP4, SP_S, SP_XS, T_BODY, T_CAP,
    T_META, T_TITLE,
};

const SIDEBAR_W: f32 = 204.0;

fn visible_scope(scope: ConfigScope, show_user: bool) -> bool {
    show_user || scope == ConfigScope::Project
}

/// Count shown on the `Config` project tab.
pub(super) fn tab_count(p: &ProjectState, show_user: bool) -> usize {
    let cfg = &p.config;
    cfg.instructions
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
        .count()
        + cfg
            .skills
            .iter()
            .filter(|e| visible_scope(e.scope, show_user))
            .count()
        + cfg
            .hooks
            .iter()
            .filter(|e| visible_scope(e.scope, show_user))
            .count()
        + cfg
            .client_configs
            .iter()
            .filter(|e| visible_scope(e.scope, show_user))
            .count()
        + cfg.integrations.iter().filter(|i| i.configured).count()
}

pub(super) fn view<'a>(app: &'a App, p: &'a ProjectState) -> El<'a> {
    let show_user = app.config.show_user;
    let cfg = &p.config;
    let n_instr = cfg
        .instructions
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
        .count();
    let n_skills = cfg
        .skills
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
        .count();
    let n_hooks = cfg
        .hooks
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
        .count();
    let n_client = cfg
        .client_configs
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
        .count();
    let n_integ = cfg.integrations.len();

    let cur = app.config.section;
    let sidebar = column![
        nav_item(
            components::ICON_BOOK,
            "Instructions",
            n_instr,
            cur == ConfigSection::Instructions,
            ConfigSection::Instructions,
        ),
        nav_item(
            components::ICON_SPARK,
            "Skills & Commands",
            n_skills,
            cur == ConfigSection::Skills,
            ConfigSection::Skills,
        ),
        nav_item(
            components::ICON_HOOK,
            "Hooks",
            n_hooks,
            cur == ConfigSection::Hooks,
            ConfigSection::Hooks,
        ),
        nav_item(
            components::ICON_SLIDERS,
            "Settings & MCP",
            n_client,
            cur == ConfigSection::SettingsMcp,
            ConfigSection::SettingsMcp,
        ),
        container(hline()).padding([SP1, SP2]),
        nav_item(
            components::ICON_PLUG,
            "Integrations",
            n_integ,
            cur == ConfigSection::Integrations,
            ConfigSection::Integrations,
        ),
        space::vertical().height(SP3),
        scope_toggle(show_user),
        iced::widget::text("User configs from ~/.claude, ~/.codex, ~/.gemini appear with a badge.")
            .size(T_CAP)
            .color(FG_3)
            .width(Length::Fill),
    ]
    .spacing(SP1)
    .width(SIDEBAR_W);

    let detail = match cur {
        ConfigSection::Instructions => instructions_section(p, show_user),
        ConfigSection::Skills => skills_section(app, p, show_user),
        ConfigSection::Hooks => hooks_section(app, p, show_user),
        ConfigSection::SettingsMcp => client_section(p, show_user),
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
        Msg::Config(ConfigMsg::SelectSection(section)),
    )
    .width(Length::Fill);
    iced::widget::stack![entry, bar].into()
}

fn scope_toggle<'a>(on: bool) -> El<'a> {
    button(
        row![
            icon(components::ICON_EYE, 13.0, if on { FG } else { FG_3 }),
            t("Show user (~)", T_META, if on { FG } else { FG_2 }),
            space::horizontal(),
            container(t(
                if on { "on" } else { "off" },
                T_CAP,
                if on { CANVAS } else { FG_3 }
            ))
            .padding([1.0, 5.0])
            .style(move |_| surface(if on { FG } else { CANVAS }, LINE_2, R_S)),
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
    .on_press(Msg::Config(ConfigMsg::ToggleShowUser))
    .into()
}

fn section_header<'a>(
    title: &'static str,
    subtitle: String,
    cta: Option<(&'static str, Kind, Msg)>,
) -> El<'a> {
    let right: El<'a> = match cta {
        Some((label_txt, kind, msg)) => btn(label_txt, kind, true, None, msg).into(),
        None => space::horizontal().width(0).into(),
    };
    row![
        column![semi(title, T_TITLE, FG), t(subtitle, T_META, FG_3)]
            .spacing(SP_XS)
            .width(Length::Fill),
        right,
    ]
    .spacing(SP3)
    .align_y(Alignment::Center)
    .into()
}

fn card_group<'a>(title: &'static str, count: usize, rows: Vec<El<'a>>) -> El<'a> {
    let mut col = Column::new();
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            col = col.push(hline());
        }
        col = col.push(r);
    }
    let head = row![label(title), t(count.to_string(), T_CAP, FG_3)]
        .spacing(SP2)
        .align_y(Alignment::Center);
    column![
        head,
        boxed(col, RAISED, Color::TRANSPARENT, R_L).width(Length::Fill)
    ]
    .spacing(SP2)
    .into()
}

fn icon_tile<'a>(svg_icon: &'static str, fg: Color) -> El<'a> {
    container(icon(svg_icon, 14.0, fg))
        .width(28)
        .height(28)
        .center_x(28)
        .center_y(28)
        .style(|_| surface(OVERLAY, LINE, R_M))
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
    let form = app.config.new_form.as_ref()?;
    if form.project != p.key() || !kinds.contains(&form.kind) {
        return None;
    }
    let ph = match form.kind {
        NewTemplateKind::Skill => "e.g. deploy-check",
        NewTemplateKind::Command => "e.g. release-notes",
        NewTemplateKind::Hook => "e.g. post-test",
    };
    let mut c = column![
        semi(format!("New {}", form.kind.label()), T_BODY, FG),
        row![
            text_input(ph, &form.name)
                .on_input(|s| Msg::Config(ConfigMsg::NewName(s)))
                .on_submit(Msg::Config(ConfigMsg::SubmitNew))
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
                Msg::Config(ConfigMsg::SubmitNew),
            ),
            btn(
                "Cancel",
                Kind::Quiet,
                true,
                None,
                Msg::Config(ConfigMsg::CancelNew)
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

fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

// ── Instructions & Rules ──

fn instructions_section<'a>(p: &'a ProjectState, show_user: bool) -> El<'a> {
    let items: Vec<&InstructionEntry> = p
        .config
        .instructions
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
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
        let rows = items
            .into_iter()
            .map(|e| {
                let is_user = e.scope == ConfigScope::User;
                container(
                    row![
                        icon_tile(components::ICON_BOOK, EXT_DOC),
                        column![
                            row![
                                semi(e.name.clone(), T_BODY, FG),
                                scope_pill(if is_user { "user ~" } else { "project" }, is_user),
                                entity_pill(None, e.client.clone(), None, true),
                                t(
                                    format!("{} lines · {}", e.lines, fmt_bytes(e.size)),
                                    T_CAP,
                                    FG_3
                                ),
                            ]
                            .spacing(SP_S)
                            .align_y(Alignment::Center),
                            components::fit(e.summary.clone(), T_META, FG_2, theme::SANS),
                        ]
                        .spacing(SP_XS)
                        .width(Length::Fill),
                        row![
                            id(e.rel_path.clone(), FG_3),
                            btn(
                                "Open",
                                Kind::Quiet,
                                true,
                                None,
                                Msg::Config(ConfigMsg::OpenFile(p.node.clone(), e.path.clone())),
                            ),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(SP3)
                    .align_y(Alignment::Center),
                )
                .padding([SP2, SP3])
                .width(Length::Fill)
                .into()
            })
            .collect();
        card_group(
            "Instruction files",
            p.config
                .instructions
                .iter()
                .filter(|e| visible_scope(e.scope, show_user))
                .count(),
            rows,
        )
    };
    column![head, body].spacing(SP3).into()
}

// ── Skills, Commands & Subagents ──

fn skills_section<'a>(app: &'a App, p: &'a ProjectState, show_user: bool) -> El<'a> {
    let items: Vec<&SkillEntry> = p
        .config
        .skills
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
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
            why: "Create a skill under .claude/skills/<name>/SKILL.md or turn on Show user (~)."
                .into(),
            action: None,
        })
    } else {
        let count = items.len();
        let rows = items
            .into_iter()
            .map(|s| skill_bundle_row(app, p, s))
            .collect();
        card_group("Skills, commands & subagents", count, rows)
    };
    c.push(body).into()
}

fn bundle_summary(files: &[SkillFile]) -> String {
    let n = files.len();
    if n <= 1 {
        return "1 file".into();
    }
    let scripts = files
        .iter()
        .filter(|f| f.kind == SkillFileKind::Script)
        .count();
    let refs = files
        .iter()
        .filter(|f| f.kind == SkillFileKind::Reference)
        .count();
    let mut parts = vec![format!("{n} files")];
    if scripts > 0 {
        parts.push(if scripts == 1 {
            "1 script".into()
        } else {
            format!("{scripts} scripts")
        });
    }
    if refs > 0 {
        parts.push(if refs == 1 {
            "1 ref".into()
        } else {
            format!("{refs} refs")
        });
    }
    parts.join(" · ")
}

fn skill_bundle_row<'a>(app: &'a App, p: &'a ProjectState, s: &'a SkillEntry) -> El<'a> {
    let is_user = s.scope == ConfigScope::User;
    let is_bundle = s.files.len() > 1;
    let expanded = is_bundle && app.config.expanded_skills.contains(&s.entry_path);
    let (kind_icon, kind_accent) = match s.kind {
        SkillKind::Skill => (components::ICON_SPARK, EXT_DOC),
        SkillKind::Command => (components::ICON_SLASH, EXT_CODE),
        SkillKind::Agent => (components::ICON_AT, EXT_CODE),
    };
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

    let chev: El<'a> = if is_bundle {
        icon_btn_s(
            if expanded {
                components::ICON_CHEV_DOWN
            } else {
                components::ICON_CHEV_RIGHT
            },
            Kind::Quiet,
            Msg::Config(ConfigMsg::ToggleSkillBundle(s.entry_path.clone())),
        )
        .into()
    } else {
        space::horizontal().width(theme::H_CTL_S).into()
    };

    let mut meta_row = row![
        semi(s.name.clone(), T_BODY, FG),
        scope_pill(if is_user { "user ~" } else { "project" }, is_user),
        entity_pill(Some(kind_icon), s.client.clone(), Some(kind_accent), true),
        entity_pill(None, bundle_summary(&s.files), None, false),
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);

    if !expanded {
        if let Some(script) = s.files.iter().find(|f| f.kind == SkillFileKind::Script) {
            meta_row = meta_row.push(entity_pill_btn(
                None,
                script.rel_path.clone(),
                Some(EXT_SHELL),
                true,
                Msg::Config(ConfigMsg::OpenFile(p.node.clone(), script.abs_path.clone())),
            ));
        }
    }
    if !s.allowed_tools.is_empty() {
        meta_row = meta_row.push(entity_pill(None, "scoped", Some(EXT_DATA), false));
    }

    let mut mid = column![
        meta_row.wrap().vertical_spacing(SP1),
        components::fit(
            if s.description.is_empty() {
                s.rel_path.clone()
            } else {
                s.description.clone()
            },
            T_META,
            FG_2,
            theme::SANS,
        ),
    ]
    .spacing(SP_XS)
    .width(Length::Fill);
    if let Some(ub) = used_by_row(p, &s.used_by) {
        mid = mid.push(ub);
    }

    let mut acts = row![].spacing(SP1).align_y(Alignment::Center);
    if s.kind == SkillKind::Skill {
        acts = acts.push(icon_btn_s(
            components::ICON_FOLDER,
            Kind::Quiet,
            Msg::Config(ConfigMsg::OpenFolder(p.node.clone(), s.dir_path.clone())),
        ));
    }
    acts = acts.push(btn(
        "Open",
        Kind::Quiet,
        true,
        None,
        Msg::Config(ConfigMsg::OpenFile(p.node.clone(), s.entry_path.clone())),
    ));
    acts = acts.push(run_entity_btn(Msg::Session(SessionMsg::RunEntity {
        project: p.key(),
        name: s.name.clone(),
        token,
        role_id: linked_role_id,
        scoped: !s.allowed_tools.is_empty(),
    })));

    let header = container(
        row![chev, icon_tile(kind_icon, kind_accent), mid, acts]
            .spacing(SP2)
            .align_y(Alignment::Center),
    )
    .padding([SP2, SP3])
    .width(Length::Fill);

    if !expanded {
        return header.into();
    }

    let mut files_col = Column::new().spacing(SP_XS);
    for f in &s.files {
        let (f_icon, f_accent, f_label) = match f.kind {
            SkillFileKind::Entry => (components::ICON_FILE, EXT_DOC, "entry"),
            SkillFileKind::Script => (components::ICON_FILE_CODE, EXT_SHELL, "script"),
            SkillFileKind::Reference => (components::ICON_FILE, EXT_DOC, "ref"),
            SkillFileKind::Asset => (components::ICON_FILE, FG_3, "asset"),
        };
        files_col = files_col.push(
            container(
                row![
                    space::horizontal().width(32),
                    icon(f_icon, 12.0, f_accent),
                    t(f.rel_path.clone(), T_CAP, FG_2).font(theme::MONO),
                    entity_pill(None, f_label, Some(f_accent), false),
                    space::horizontal(),
                    t(fmt_bytes(f.size), T_CAP, FG_3),
                    btn(
                        "Open",
                        Kind::Quiet,
                        true,
                        None,
                        Msg::Config(ConfigMsg::OpenFile(p.node.clone(), f.abs_path.clone())),
                    ),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            )
            .padding([SP1, SP3])
            .width(Length::Fill),
        );
    }

    let tray = container(files_col.padding([SP1, 0.0]))
        .style(|_| surface(CANVAS, Color::TRANSPARENT, 0.0))
        .width(Length::Fill);

    column![header, hline(), tray].spacing(0).into()
}

fn run_entity_btn<'a>(msg: Msg) -> El<'a> {
    button(
        row![
            icon(components::ICON_PLAY, 11.0, FG),
            semi("Run", T_CAP, FG)
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([4.0, 10.0])
    .style(|_, s| {
        let hot = matches!(s, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(Background::Color(if hot { PICKED } else { OVERLAY })),
            text_color: FG,
            border: components::edge(if hot { DECOR } else { LINE_2 }, R_M),
            ..Default::default()
        }
    })
    .on_press(msg)
    .into()
}

// ── Hooks ──

fn hooks_section<'a>(app: &'a App, p: &'a ProjectState, show_user: bool) -> El<'a> {
    let items: Vec<&HookEntry> = p
        .config
        .hooks
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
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
            .map(|h| {
                let is_user = h.scope == ConfigScope::User;
                let file_name = std::path::Path::new(&h.source_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&h.rel_path);
                let mut meta = row![
                    semi(format!("{} -> {file_name}", h.event), T_BODY, FG),
                    scope_pill(if is_user { "user ~" } else { "project" }, is_user),
                    entity_pill(
                        Some(components::ICON_HOOK),
                        h.event.clone(),
                        Some(EXT_SHELL),
                        true
                    ),
                ]
                .spacing(SP_S)
                .align_y(Alignment::Center);
                if !h.matcher.is_empty() {
                    meta = meta.push(entity_pill(None, h.matcher.clone(), None, true));
                }
                if let Some(script) = &h.script_path {
                    let sname = std::path::Path::new(script)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(script.as_str())
                        .to_string();
                    meta = meta.push(entity_pill_btn(
                        Some(components::ICON_FILE_CODE),
                        sname,
                        Some(EXT_SHELL),
                        true,
                        Msg::Config(ConfigMsg::OpenFile(p.node.clone(), script.clone())),
                    ));
                }
                let mut mid = column![
                    meta.wrap().vertical_spacing(SP1),
                    components::fit(h.command.clone(), T_META, FG_2, theme::MONO),
                ]
                .spacing(SP_XS)
                .width(Length::Fill);
                if let Some(ub) = used_by_row(p, &h.used_by) {
                    mid = mid.push(ub);
                }
                container(
                    row![
                        icon_tile(components::ICON_HOOK, EXT_SHELL),
                        mid,
                        row![
                            id(h.rel_path.clone(), FG_3),
                            btn(
                                "Open",
                                Kind::Quiet,
                                true,
                                None,
                                Msg::Config(ConfigMsg::OpenFile(
                                    p.node.clone(),
                                    h.source_path.clone()
                                )),
                            ),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(SP3)
                    .align_y(Alignment::Center),
                )
                .padding([SP2, SP3])
                .width(Length::Fill)
                .into()
            })
            .collect();
        card_group("Hooks bound to this project", count, rows)
    };
    c.push(body).into()
}

// ── Client Settings, MCP & Profiles ──

fn client_section<'a>(p: &'a ProjectState, show_user: bool) -> El<'a> {
    let items: Vec<&ClientConfigEntry> = p
        .config
        .client_configs
        .iter()
        .filter(|e| visible_scope(e.scope, show_user))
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
            .map(|e| {
                let is_user = e.scope == ConfigScope::User;
                let svg = match e.kind {
                    ClientConfigKind::Settings => components::ICON_SLIDERS,
                    ClientConfigKind::Mcp => components::ICON_PLUG,
                    ClientConfigKind::Profile => components::ICON_GEAR,
                };
                let mut meta = row![
                    semi(e.name.clone(), T_BODY, FG),
                    scope_pill(if is_user { "user ~" } else { "project" }, is_user),
                    entity_pill(None, e.client.clone(), None, true),
                ]
                .spacing(SP_S)
                .align_y(Alignment::Center);
                for srv in e.servers.iter().take(4) {
                    meta = meta.push(entity_pill(None, srv.clone(), Some(EXT_DATA), true));
                }
                container(
                    row![
                        icon_tile(svg, EXT_DATA),
                        column![
                            meta.wrap().vertical_spacing(SP1),
                            components::fit(e.summary.clone(), T_META, FG_2, theme::SANS),
                        ]
                        .spacing(SP_XS)
                        .width(Length::Fill),
                        row![
                            id(e.rel_path.clone(), FG_3),
                            btn(
                                "Open",
                                Kind::Quiet,
                                true,
                                None,
                                Msg::Config(ConfigMsg::OpenFile(p.node.clone(), e.path.clone())),
                            ),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center),
                    ]
                    .spacing(SP3)
                    .align_y(Alignment::Center),
                )
                .padding([SP2, SP3])
                .width(Length::Fill)
                .into()
            })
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

    if let Some(form) = &app.config.secret_form {
        if form.project == p.key() {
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
                        .on_input(|s| Msg::Config(ConfigMsg::SecretKeyInput(s)))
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
                        .on_input(|s| Msg::Config(ConfigMsg::SecretValueInput(s)))
                        .on_submit(Msg::Config(ConfigMsg::SubmitSecret))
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
                    Msg::Config(ConfigMsg::SubmitSecret),
                ))
                .push(btn(
                    "Cancel",
                    Kind::Quiet,
                    true,
                    None,
                    Msg::Config(ConfigMsg::CancelSecretForm),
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
        let busy = app.config.secret_busy.contains(&k.key);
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
