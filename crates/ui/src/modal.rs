//! Modals (SPEC 4.6, mockup `.modal`): Pin / Delete / Budget / Init.
//! Esc or clicking outside closes.

use iced::widget::{column, container, mouse_area, opaque, row, scrollable, space, text_input};
use iced::{Alignment, Element, Length, Padding};
use protoagent_ui_lib::components::{self, boxed, btn, hline, kbd, semi, t, Kind as B};
use protoagent_ui_lib::theme::{
    self, CANVAS, FG, FG_2, FG_3, LINE, LINE_2, OVERLAY, R_L, R_M, SP1, SP2, SP3, SP5, SP_S, SP_XS,
    T_BODY, T_META, T_TITLE,
};

use crate::{
    ModalMsg, Msg, NavMsg, NodeId, PrMsg, ProjectKey, RoleMsg, RunMsg, SessionKey, SessionMsg,
    ViewMsg,
};
use protoagent_protocol::RunVerb;

mod session;
use session::*;
mod project;
use project::*;
mod launch;
pub(crate) use launch::*;

pub const INPUT_ID: &str = "modal-input";

#[derive(Debug, Clone)]
pub enum Kind {
    Pin {
        project: ProjectKey,
        session: SessionKey,
        /// where the role will be saved (shown to the user)
        dest: String,
    },
    Delete {
        project: ProjectKey,
        session: SessionKey,
        name: String,
    },
    DeleteConversation {
        project: ProjectKey,
        agent: String,
        conversation: String,
        title: String,
    },
    Rename {
        project: ProjectKey,
        session: SessionKey,
    },
    Budget {
        project: ProjectKey,
        session: SessionKey,
        agent: String,
        peak_mb: u64,
        limit: Option<String>,
        high: String,
        max: String,
    },
    Init {
        project: ProjectKey,
    },
    /// launch settings for new claude sessions
    Launch {
        agent: String,
    },
    /// the `?` key sheet
    Keys,
    /// role editor (mockup `.drawer`); role None: a new role
    Role {
        project: ProjectKey,
        role: Option<String>,
        agents: Vec<String>,
    },
    /// confirm an irreversible merge
    Merge {
        /// the node that merges
        node: NodeId,
        url: String,
        number: u32,
        title: String,
        detail: protoagent_core::github::PrDetail,
    },
    /// `RunStart` answered `ERR_UNTRUSTED`: the commands to confirm before running
    Trust {
        project: ProjectKey,
        pipeline: String,
        /// the daemon's text: a line, then one command per line
        commands: String,
    },
    /// Reject… at a gate: the reason goes to the step it returns to
    Reject {
        project: ProjectKey,
        run: String,
    },
    /// Remove… on a project row
    Forget {
        project: ProjectKey,
        name: String,
    },
    /// Delete run…
    RunDelete {
        project: ProjectKey,
        run: String,
    },
    PipelineDelete {
        project: ProjectKey,
        name: String,
    },
    RunsClear {
        project: ProjectKey,
        pipeline: Option<String>,
        count: usize,
    },
    /// Move to… on a session; the target project's path on `to` is `Fields::name`
    Move {
        project: ProjectKey,
        session: SessionKey,
        name: String,
        /// the target node
        to: NodeId,
        /// the nodes it can go to (every node but the source's), with their host names
        targets: Vec<(NodeId, String)>,
        /// the projects of `to`: (name, path)
        projects: Vec<(String, String)>,
        /// what the move carries; None while the source answers
        plan: Option<protoagent_protocol::MovePlan>,
        /// None: not started; Some((i, detail)): `MOVE_STEPS[i]` is running
        step: Option<(usize, String)>,
        /// the plan or the move failed: why
        error: Option<String>,
    },
}

/// What a move does, in order; the dialog shows the running one.
pub const MOVE_STEPS: [&str; 3] = [
    "Stop and pack on {node}",
    "Copy to this machine",
    "Start here",
];

/// Modal input fields: name (Pin/Init) and description (Init).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields {
    pub name: String,
    pub desc: String,
    /// role editor
    pub agent: String,
    pub worktree: bool,
    pub mem: String,
    /// role editor: permissions, model, effort and extra arguments
    pub launch: crate::persist::LaunchOpts,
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
        .style(|_, s| components::input_style(s))
}

fn label<'a>(s: &str) -> Element<'a, Msg> {
    t(s.to_string(), T_META, FG_2).into()
}

/// Word-wrapped paragraph of colored spans.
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
        btn(cancel, B::Normal, false, None, Msg::Modal(ModalMsg::Close)),
        ok,
    ]
    .spacing(SP2)
    .into()
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    kind: &Kind,
    f: &Fields,
    launch: &crate::persist::LaunchOpts,
    prompt: &'a iced::widget::text_editor::Content,
    keys: &crate::keys_table::Keymap,
    catalogs: Option<
        &std::collections::HashMap<
            protoagent_core::agent::AgentKind,
            protoagent_protocol::AgentCatalog,
        >,
    >,
    project_commands: &[protoagent_core::project::ProjectCommand],
    project_config: Option<&protoagent_core::project_config::ProjectConfig>,
    node_clients: Option<&[protoagent_core::project_config::InstalledClient]>,
) -> Element<'a, Msg> {
    let body: Element<'a, Msg> = match kind {
        Kind::Role { role, agents, .. } => {
            return role_drawer(
                role.is_some(),
                agents,
                f,
                prompt,
                catalogs,
                project_commands,
                project_config,
            )
        }
        Kind::Launch { agent } => launch_body(launch, agent, catalogs, node_clients),
        Kind::Pin {
            project,
            session,
            dest,
        } => pin_body(project, session, dest, f),
        Kind::Rename { project, session } => rename_body(project, session, f),
        Kind::Merge {
            node,
            url,
            number,
            title,
            detail,
        } => merge_body(node, url, *number, title, detail),
        Kind::Delete {
            project,
            session,
            name,
        } => delete_body(project, session, name),
        Kind::DeleteConversation {
            project,
            agent,
            conversation,
            title,
        } => delete_conversation_body(project, agent, conversation, title),
        Kind::Budget {
            project,
            agent,
            peak_mb,
            limit,
            high,
            max,
            ..
        } => budget_body(project, agent, *peak_mb, limit.as_deref(), high, max),
        Kind::Keys => keys_sheet(keys),
        Kind::Trust {
            project,
            pipeline,
            commands,
        } => trust_body(project, pipeline, commands),
        Kind::Reject { project, run } => reject_body(project, run, f),
        Kind::RunDelete { project, run } => run_delete_body(project, run),
        Kind::PipelineDelete { project, name } => pipeline_delete_body(project, name),
        Kind::RunsClear {
            project,
            pipeline,
            count,
        } => runs_clear_body(project, pipeline.as_deref(), *count),
        Kind::Forget { project, name } => forget_body(project, name),
        Kind::Init { project } => init_body(project, f),
        Kind::Move {
            project,
            session,
            name,
            to,
            targets,
            projects,
            plan,
            step,
            error,
        } => move_body(
            project,
            session,
            name,
            MoveTarget {
                to,
                targets,
                projects,
            },
            plan.as_ref(),
            step,
            error,
            f,
        ),
    };

    let card = boxed(body, OVERLAY, LINE, R_L)
        .padding(match kind {
            Kind::Keys => 0.0,
            _ => SP5,
        })
        .width(match kind {
            Kind::Launch { .. } => 380,
            Kind::Keys => 640,
            Kind::Trust { .. } => 560,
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
                _ => Padding::ZERO,
            })
            .style(|_| container::Style {
                background: Some(theme::SCRIM.into()),
                ..Default::default()
            }),
    )
    .on_press(Msg::Modal(ModalMsg::Close))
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
            btn(
                "Esc",
                components::Kind::Quiet,
                true,
                None,
                Msg::Modal(ModalMsg::Close)
            )
        ]
        .align_y(Alignment::Center)
        .padding([SP3, SP4]),
        hline(),
        container(grid).padding(SP4)
    ]
    .into()
}
