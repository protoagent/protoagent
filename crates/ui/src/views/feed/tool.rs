//! A tool call card: its header summary, input, result and diff.

use super::*;
use iced::widget::{column, row};

/// A tool call: Edit/MultiEdit/Write render as a rich Unified/Split diff card; Bash highlights
/// the shell command; Agent/Task shows aggregated substeps; others render as compact rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn tool<'a>(
    pane: &'a TermScreen,
    idx: usize,
    id: &str,
    name: &str,
    input: &Value,
    result: Option<&str>,
    is_error: bool,
    patch: &[PatchHunk],
    substeps: &[SubStep],
    cache: &FeedRenderCache,
    controls: bool,
) -> El<'a> {
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    let hand = pane.toggled.contains(id);
    let open = is_tool_open(pane, id, result, is_error);
    let shown = if hand { OPENED } else { SHOWN };
    let toggle_msg = Msg::Term(TermMsg::FeedFold(pane.session.clone(), id.to_string()));

    if !is_error {
        if !open {
            if let Some((added, removed)) = tool_diff_header_stats(name, input, patch) {
                let path = input["file_path"].as_str().unwrap_or_default();
                let split = pane.split_diffs.contains(id);
                let split_msg =
                    Msg::Term(TermMsg::FeedSplitDiff(pane.session.clone(), id.to_string()));
                let copy_msg = Msg::Term(TermMsg::FeedCopyToolDiff(
                    pane.session.clone(),
                    id.to_string(),
                ));
                let open_msg = (!path.is_empty()).then(|| {
                    let target = if path.starts_with('/') || pane.project.path.is_empty() {
                        path.to_string()
                    } else {
                        format!("{}/{}", pane.project.path.trim_end_matches('/'), path)
                    };
                    Msg::Files(crate::app::FilesMsg::Editor(
                        crate::app::EditorMsg::OpenOn {
                            node: pane.session.node.clone(),
                            path: target,
                        },
                    ))
                });
                return tool_diff_card(
                    state, name, path, added, removed, None, shown, false, split, toggle_msg,
                    split_msg, copy_msg, open_msg,
                );
            }
        } else if let Some(pre) = cache.diffs.get(&idx).filter(|d| !d.is_empty()) {
            let path = input["file_path"].as_str().unwrap_or_default();
            let split = pane.split_diffs.contains(id);
            let split_msg = Msg::Term(TermMsg::FeedSplitDiff(pane.session.clone(), id.to_string()));
            let copy_msg = Msg::Term(TermMsg::FeedCopyToolDiff(
                pane.session.clone(),
                id.to_string(),
            ));
            let open_msg = (!path.is_empty()).then(|| {
                let target = if path.starts_with('/') || pane.project.path.is_empty() {
                    path.to_string()
                } else {
                    format!("{}/{}", pane.project.path.trim_end_matches('/'), path)
                };
                Msg::Files(crate::app::FilesMsg::Editor(
                    crate::app::EditorMsg::OpenOn {
                        node: pane.session.node.clone(),
                        path: target,
                    },
                ))
            });
            return tool_diff_card(
                state,
                name,
                path,
                pre.added,
                pre.removed,
                Some(pre.as_ref()),
                shown,
                true,
                split,
                toggle_msg,
                split_msg,
                copy_msg,
                open_msg,
            );
        }
    }

    let is_bash = matches!(name, "Bash" | "run_command");
    let lines: Vec<&str> = result.unwrap_or_default().lines().collect();
    let total = lines.len();

    let summary_el: El<'a> = if is_bash {
        let cmd = summary(input);
        selectable::selectable_rich(bash_spans(&cmd))
            .selection(current_selection())
            .size(fs(T_META))
            .wrapping(Wrapping::Word)
            .into()
    } else {
        t(summary(input), fs(T_META), FG_2)
            .font(MONO)
            .wrapping(Wrapping::Word)
            .into()
    };

    let mut head = row![chevron(open), state_mark(state)]
        .spacing(SP1 + SP_XS)
        .align_y(Alignment::Center);

    if is_bash {
        head = head.push(icon(ICON_TERM, 13.0, FG_3));
    }
    head = head
        .push(t(name.to_string(), fs(T_META), FG).font(MONO_SEMI))
        .push(container(summary_el).width(Length::Fill));

    if !substeps.is_empty() {
        let last = substeps.last();
        let label = match last {
            Some(s) if !s.summary.is_empty() => format!(
                "{} step{} · {} {}",
                substeps.len(),
                if substeps.len() == 1 { "" } else { "s" },
                s.name,
                s.summary
            ),
            Some(s) => format!(
                "{} step{} · {}",
                substeps.len(),
                if substeps.len() == 1 { "" } else { "s" },
                s.name
            ),
            None => String::new(),
        };
        head = head.push(t(label, fs(T_CAP), FG_3).font(MONO));
    } else if !open && total > 0 {
        let n = if total == 1 {
            "1 line".to_string()
        } else {
            format!("{total} lines")
        };
        head = head.push(t(n, fs(T_CAP), FG_3).font(MONO));
    }

    let head = mouse_area(head)
        .on_press(toggle_msg)
        .interaction(iced::mouse::Interaction::Pointer);

    let is_running_subagent =
        controls && result.is_none() && matches!(name, "Agent" | "Task" | "invoke_subagent");
    let read_target = resolve_read_target(name, input, &pane.project.path);
    let inline_image: Option<iced::widget::image::Handle> = read_target
        .as_ref()
        .filter(|p| pane.session.node.is_local() && is_image_path(p))
        .and_then(|p| cache.image_probes.get(p))
        .and_then(Clone::clone);
    let open_btn: Option<El<'a>> = read_target.as_ref().map(|target| {
        icon_btn_s(
            ICON_EXTERNAL,
            Kind::Quiet,
            Msg::Files(crate::app::FilesMsg::Editor(
                crate::app::EditorMsg::OpenOn {
                    node: pane.session.node.clone(),
                    path: target.clone(),
                },
            )),
        )
        .into()
    });

    let head_el: El<'a> = if is_running_subagent || open_btn.is_some() {
        let mut r = row![container(head).width(Length::Fill)]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if let Some(btn) = open_btn {
            r = r.push(btn);
        }
        if is_running_subagent {
            let stop_btn: El<'a> = if pane.stopping_tasks.contains(id) {
                t("stopping…", fs(T_CAP), FG_3).into()
            } else {
                icon_btn_s(
                    ICON_STOP,
                    Kind::Quiet,
                    Msg::Term(TermMsg::FeedStopTask(pane.session.clone(), id.to_string())),
                )
                .into()
            };
            r = r.push(stop_btn);
        }
        r.into()
    } else {
        head.into()
    };

    let has_body = !lines.is_empty() || !substeps.is_empty() || inline_image.is_some();
    if !open || !has_body {
        return container(head_el)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, LINE, R_M))
            .into();
    }

    let body_state = if is_error {
        SessionState::Error
    } else {
        SessionState::Done
    };
    let mut body: Vec<El<'a>> = Vec::new();
    if let Some(handle) = inline_image {
        let img = iced::widget::image(handle)
            .content_fit(iced::ContentFit::ScaleDown)
            .width(Length::Shrink);
        body.push(container(img).max_height(320).padding([SP1, 0.0]).into());
    }
    for s in substeps.iter().take(shown) {
        let mut r = row![
            t("↳".to_string(), fs(T_CAP), FG_3),
            t(s.name.clone(), fs(T_CAP), FG_2).font(MONO_SEMI),
        ]
        .spacing(SP1)
        .align_y(Alignment::Center);
        if !s.summary.is_empty() {
            r = r.push(t(s.summary.clone(), fs(T_CAP), FG_3).font(MONO));
        }
        body.push(r.into());
    }

    let _ = body_state;
    for l in lines.iter().take(shown) {
        let color = if is_error { theme::ERR } else { FG_2 };
        body.push(
            selectable::selectable_rich(vec![iced::widget::text::Span::<()>::new(l.to_string())
                .font(MONO)
                .color(color)])
            .selection(current_selection())
            .size(fs(T_META))
            .wrapping(Wrapping::Word)
            .into(),
        );
    }
    if total > shown {
        body.push(t(format!("… {} more lines", total - shown), fs(T_CAP), FG_3).into());
    }

    let copy_out = result.unwrap_or_default().to_string();

    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    let mut head_bar = row![head_el].spacing(SP1).align_y(Alignment::Center);
    if !copy_out.is_empty() {
        head_bar = head_bar.push(icon_btn_s(
            ICON_COPY,
            Kind::Quiet,
            Msg::Term(TermMsg::FeedCopy(copy_out)),
        ));
    }

    container(column![
        container(head_bar)
            .padding([SP1 + SP_XS, SP2])
            .width(Length::Fill),
        divider,
        container(Column::with_children(body).spacing(1.0))
            .padding([SP2, SP3])
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(DEPTH)),
                ..Default::default()
            }),
    ])
    .width(Length::Fill)
    .clip(true)
    .style(|_| surface(RAISED, LINE, R_M))
    .into()
}

/// The argument that tells calls of one tool apart.
pub(super) fn summary(input: &Value) -> String {
    ["file_path", "command", "pattern", "url", "description"]
        .iter()
        .find_map(|k| input[k].as_str())
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}
