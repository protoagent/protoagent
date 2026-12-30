//! A tool call card: its header summary, input, result and diff.

use super::*;
use iced::widget::{column, row};

/// Borrowed fields of a single [`Item::Tool`] entry passed to [`tool`].
pub(super) struct ToolCall<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub kind: ToolKind,
    pub input: &'a Value,
    pub result: Option<&'a str>,
    pub is_error: bool,
    pub patch: &'a [PatchHunk],
    pub substeps: &'a [SubStep],
}

/// A tool call: Edit/MultiEdit/Write render as a rich Unified/Split diff card; Bash highlights
/// the shell command; Agent/Task shows aggregated substeps; others render as compact rows.
pub(super) fn tool<'c, 'e>(rcx: CardRenderCtx<'c, 'e>, idx: usize, call: ToolCall<'_>) -> El<'e> {
    let ctx = rcx.state;
    let cache = rcx.cache;
    let controls = rcx.controls;
    let ToolCall {
        id,
        name,
        kind,
        input,
        result,
        is_error,
        patch,
        substeps,
    } = call;
    let kind = kind.resolve(name);
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    let hand = ctx.is_toggled(id);
    let open = ctx.is_tool_open(id, result, is_error);
    let shown = if hand { OPENED } else { SHOWN };
    let session = ctx.session();
    let project_path = ctx.project_path();
    let toggle_msg = Msg::Term(TermMsg::FeedFold(session.clone(), id.to_string()));

    if !is_error {
        let card = if !open {
            tool_diff_header_stats(kind, name, input, patch)
                .map(|(added, removed)| (added, removed, None))
        } else {
            cache
                .diffs
                .get(&idx)
                .filter(|d| !d.is_empty())
                .map(|pre| (pre.added, pre.removed, Some(pre.as_ref())))
        };
        if let Some((added, removed, body)) = card {
            let path = input["file_path"].as_str().unwrap_or_default();
            let split = ctx.is_split_diff(id);
            let split_msg = Msg::Term(TermMsg::FeedSplitDiff(session.clone(), id.to_string()));
            let copy_msg = Msg::Term(TermMsg::FeedCopyToolDiff(session.clone(), id.to_string()));
            let open_msg = (!path.is_empty()).then(|| {
                let target = if path.starts_with('/') || project_path.is_empty() {
                    path.to_string()
                } else {
                    format!("{}/{}", project_path.trim_end_matches('/'), path)
                };
                Msg::Files(crate::app::FilesMsg::Editor(
                    crate::app::EditorMsg::OpenOn {
                        node: session.node.clone(),
                        path: target,
                        line: None,
                    },
                ))
            });
            return tool_diff_card(
                state, name, path, added, removed, body, shown, open, split, toggle_msg, split_msg,
                copy_msg, open_msg,
            );
        }
    }

    let is_bash = kind == ToolKind::Shell;
    let lines: Vec<&str> = result.unwrap_or_default().lines().collect();
    let total = lines.len();

    let summary_el: El<'e> = if is_bash {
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

    let is_running_subagent = controls && result.is_none() && kind == ToolKind::Subagent;
    let read_target = resolve_read_target(kind, name, input, project_path);
    let inline_image: Option<iced::widget::image::Handle> = read_target
        .as_ref()
        .filter(|p| session.node.is_local() && is_image_path(p))
        .and_then(|p| cache.image_probes.get(p))
        .and_then(Clone::clone);
    let open_btn: Option<El<'e>> = read_target.as_ref().map(|target| {
        icon_btn_s(
            ICON_EXTERNAL,
            Kind::Quiet,
            Msg::Files(crate::app::FilesMsg::Editor(
                crate::app::EditorMsg::OpenOn {
                    node: session.node.clone(),
                    path: target.clone(),
                    line: None,
                },
            )),
        )
        .into()
    });

    let head_el: El<'e> = if is_running_subagent || open_btn.is_some() {
        let mut r = row![container(head).width(Length::Fill)]
            .spacing(SP1)
            .align_y(Alignment::Center)
            .width(Length::Fill);
        if let Some(btn) = open_btn {
            r = r.push(btn);
        }
        if is_running_subagent {
            let stop_btn: El<'e> = if ctx.is_stopping_task(id) {
                t("stopping…", fs(T_CAP), FG_3).into()
            } else {
                icon_btn_s(
                    ICON_STOP,
                    Kind::Quiet,
                    Msg::Term(TermMsg::FeedStopTask(session.clone(), id.to_string())),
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
        let is_subagent = kind == ToolKind::Subagent || !substeps.is_empty();
        if !is_bash && !is_subagent && !is_error {
            return container(head_el)
                .padding([SP1, SP1])
                .width(Length::Fill)
                .into();
        }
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
    let mut body: Vec<El<'e>> = Vec::new();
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
