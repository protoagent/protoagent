//! Shared row and card builders for agent configuration views (Project `Config` tab and
//! Node `Agents` tab).

use super::*;
use crate::app::ConfigMsg;
use crate::NodeId;
use components::{
    boxed, btn, entity_pill, entity_pill_btn, hline, icon, icon_btn_s, id, label, scope_pill, semi,
    surface, t, Kind,
};
use iced::widget::{button, column};
use iced::{Background, Color};
use protoagent_core::project_config::{
    ClientConfigEntry, ClientConfigKind, ConfigScope, HookEntry, InstructionEntry, SkillEntry,
    SkillFile, SkillFileKind, SkillKind,
};
use theme::{
    CANVAS, DECOR, EXT_CODE, EXT_DATA, EXT_DOC, EXT_SHELL, FG, FG_2, FG_3, LINE, LINE_2, OVERLAY,
    PICKED, R_L, R_M, SP1, SP2, SP3, SP_S, SP_XS, T_BODY, T_CAP, T_META, T_TITLE,
};

pub(in crate::views) fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(in crate::views) fn section_header<'a>(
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

pub(in crate::views) fn card_group<'a>(
    title: &'static str,
    count: usize,
    rows: Vec<El<'a>>,
) -> El<'a> {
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
        boxed(col, RAISED_BG, Color::TRANSPARENT, R_L).width(Length::Fill)
    ]
    .spacing(SP2)
    .into()
}

const RAISED_BG: Color = theme::RAISED;

pub(in crate::views) fn icon_tile<'a>(svg_icon: &'static str, fg: Color) -> El<'a> {
    container(icon(svg_icon, 14.0, fg))
        .width(28)
        .height(28)
        .center_x(28)
        .center_y(28)
        .style(|_| surface(OVERLAY, LINE, R_M))
        .into()
}

pub(in crate::views) fn bundle_summary(files: &[SkillFile]) -> String {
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

pub(in crate::views) fn instruction_row<'a>(
    node: &NodeId,
    e: &'a InstructionEntry,
    show_client: bool,
) -> El<'a> {
    let is_user = e.scope == ConfigScope::User;
    let mut meta = row![
        semi(e.name.clone(), T_BODY, FG),
        scope_pill(if is_user { "user ~" } else { "project" }, is_user),
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    if show_client {
        meta = meta.push(entity_pill(None, e.client.clone(), None, true));
    }
    meta = meta.push(t(
        format!("{} lines · {}", e.lines, fmt_bytes(e.size)),
        T_CAP,
        FG_3,
    ));
    container(
        row![
            icon_tile(components::ICON_BOOK, EXT_DOC),
            column![
                meta,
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
                    Msg::Config(ConfigMsg::OpenFile(node.clone(), e.path.clone())),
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
}

pub(in crate::views) struct SkillRowOpts<'a> {
    pub show_client: bool,
    pub show_folder: bool,
    pub toggle_msg: Msg,
    pub run_msg: Option<Msg>,
    pub used_by: Option<El<'a>>,
}

pub(in crate::views) fn skill_bundle_row<'a>(
    node: &NodeId,
    s: &'a SkillEntry,
    expanded: bool,
    opts: SkillRowOpts<'a>,
) -> El<'a> {
    let is_user = s.scope == ConfigScope::User;
    let is_bundle = s.files.len() > 1;
    let expanded = is_bundle && expanded;
    let (kind_icon, kind_accent) = match s.kind {
        SkillKind::Skill => (components::ICON_SPARK, EXT_DOC),
        SkillKind::Command => (components::ICON_SLASH, EXT_CODE),
        SkillKind::Agent => (components::ICON_AT, EXT_CODE),
    };

    let chev: El<'a> = if is_bundle {
        icon_btn_s(
            if expanded {
                components::ICON_CHEV_DOWN
            } else {
                components::ICON_CHEV_RIGHT
            },
            Kind::Quiet,
            opts.toggle_msg,
        )
        .into()
    } else {
        space::horizontal().width(theme::H_CTL_S).into()
    };

    let mut meta_row = row![
        semi(s.name.clone(), T_BODY, FG),
        scope_pill(if is_user { "user ~" } else { "project" }, is_user),
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    if opts.show_client {
        meta_row = meta_row.push(entity_pill(
            Some(kind_icon),
            s.client.clone(),
            Some(kind_accent),
            true,
        ));
    }
    meta_row = meta_row.push(entity_pill(None, bundle_summary(&s.files), None, false));

    if !expanded {
        if let Some(script) = s.files.iter().find(|f| f.kind == SkillFileKind::Script) {
            meta_row = meta_row.push(entity_pill_btn(
                None,
                script.rel_path.clone(),
                Some(EXT_SHELL),
                true,
                Msg::Config(ConfigMsg::OpenFile(node.clone(), script.abs_path.clone())),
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
    if let Some(ub) = opts.used_by {
        mid = mid.push(ub);
    }

    let mut acts = row![].spacing(SP1).align_y(Alignment::Center);
    if !is_bundle && !opts.show_client {
        acts = acts.push(id(s.rel_path.clone(), FG_3));
    }
    if opts.show_folder && s.kind == SkillKind::Skill {
        acts = acts.push(icon_btn_s(
            components::ICON_FOLDER,
            Kind::Quiet,
            Msg::Config(ConfigMsg::OpenFolder(node.clone(), s.dir_path.clone())),
        ));
    }
    acts = acts.push(btn(
        "Open",
        Kind::Quiet,
        true,
        None,
        Msg::Config(ConfigMsg::OpenFile(node.clone(), s.entry_path.clone())),
    ));
    if let Some(run_msg) = opts.run_msg {
        acts = acts.push(run_entity_btn(run_msg));
    }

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
                    space::horizontal().width(12),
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
                        Msg::Config(ConfigMsg::OpenFile(node.clone(), f.abs_path.clone())),
                    ),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center),
            )
            .padding([SP1, SP2])
            .width(Length::Fill),
        );
    }

    let well = container(files_col.padding([SP1, 0.0]))
        .style(|_| surface(CANVAS, LINE, R_M))
        .width(Length::Fill);
    let tray = container(well).padding(iced::Padding {
        top: 0.0,
        right: SP3,
        bottom: SP3,
        left: SP3,
    });

    column![header, tray].spacing(0).into()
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

pub(in crate::views) fn hook_row<'a>(
    node: &NodeId,
    h: &'a HookEntry,
    used_by: Option<El<'a>>,
) -> El<'a> {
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
            Msg::Config(ConfigMsg::OpenFile(node.clone(), script.clone())),
        ));
    }
    let mut mid = column![
        meta.wrap().vertical_spacing(SP1),
        components::fit(h.command.clone(), T_META, FG_2, theme::MONO),
    ]
    .spacing(SP_XS)
    .width(Length::Fill);
    if let Some(ub) = used_by {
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
                    Msg::Config(ConfigMsg::OpenFile(node.clone(), h.source_path.clone())),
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
}

pub(in crate::views) fn client_config_row<'a>(
    node: &NodeId,
    e: &'a ClientConfigEntry,
    show_client: bool,
) -> El<'a> {
    let is_user = e.scope == ConfigScope::User;
    let svg = match e.kind {
        ClientConfigKind::Settings => components::ICON_SLIDERS,
        ClientConfigKind::Mcp => components::ICON_PLUG,
        ClientConfigKind::Profile => components::ICON_GEAR,
    };
    let mut meta = row![
        semi(e.name.clone(), T_BODY, FG),
        scope_pill(if is_user { "user ~" } else { "project" }, is_user),
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    if show_client {
        meta = meta.push(entity_pill(None, e.client.clone(), None, true));
    }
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
                    Msg::Config(ConfigMsg::OpenFile(node.clone(), e.path.clone())),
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
}
