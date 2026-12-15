//! A tool call card: its header summary, input, result and diff.

use super::*;
use iced::widget::{column, row};

/// A tool call: Edit/MultiEdit/Write render as a rich Unified/Split diff card; Bash highlights
/// the shell command; Agent/Task shows aggregated substeps; others render as compact rows.
#[allow(clippy::too_many_arguments)]
pub(super) fn tool<'a>(
    pane: &'a TermScreen,
    id: &str,
    name: &str,
    input: &Value,
    result: Option<&str>,
    is_error: bool,
    patch: &[PatchHunk],
    substeps: &[SubStep],
    controls: bool,
) -> El<'a> {
    let state = match (result, is_error) {
        (None, _) => SessionState::Running,
        (Some(_), true) => SessionState::Error,
        (Some(_), false) => SessionState::Done,
    };
    let usual = result.is_none() || is_error;
    let hand = pane.toggled.contains(id);
    let open = usual != hand;
    let shown = if hand { OPENED } else { SHOWN };
    let toggle_msg = Msg::Term(TermMsg::FeedFold(pane.session.clone(), id.to_string()));

    if !is_error {
        let diff = diff_from_tool(name, input, patch);
        if !diff.is_empty() {
            let path = input["file_path"].as_str().unwrap_or_default();
            let split = pane.split_diffs.contains(id);
            let split_msg = Msg::Term(TermMsg::FeedSplitDiff(pane.session.clone(), id.to_string()));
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
                state, name, path, &diff, shown, open, split, toggle_msg, split_msg, open_msg,
            );
        }
    }

    let is_bash = matches!(name, "Bash" | "run_command");
    let lines: Vec<&str> = result.unwrap_or_default().lines().collect();
    let total = lines.len();

    let summary_el: El<'a> = if is_bash {
        let cmd = summary(input);
        rich_text(bash_spans(&cmd))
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
    let read_target = matches!(name, "Read" | "read_file" | "view_file")
        .then(|| {
            input["file_path"]
                .as_str()
                .or_else(|| input["path"].as_str())
                .or_else(|| input["AbsolutePath"].as_str())
                .unwrap_or_default()
        })
        .filter(|p| !p.is_empty())
        .map(|p| {
            if p.starts_with('/') || pane.project.path.is_empty() {
                p.to_string()
            } else {
                format!("{}/{}", pane.project.path.trim_end_matches('/'), p)
            }
        });
    let inline_image = read_target.as_ref().filter(|p| {
        is_image_path(p) && pane.session.node.is_local() && std::path::Path::new(p).is_file()
    });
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
    if let Some(img_path) = inline_image {
        let img = iced::widget::image(iced::widget::image::Handle::from_path(img_path))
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

    let out_id = format!("out-{id}");
    let key = &pane.session;
    let selecting = pane.selecting.get(&out_id);
    if let Some(c) = selecting {
        let (k, bid) = (key.clone(), out_id.clone());
        body.push(readonly_editor(c, move |a| {
            Msg::Term(TermMsg::FeedSelectAction(k.clone(), bid.clone(), a))
        }));
    } else {
        for l in lines.iter().take(shown) {
            body.push(
                state_word_at(body_state, l, fs(T_META))
                    .font(MONO)
                    .wrapping(Wrapping::Word)
                    .into(),
            );
        }
        if total > shown {
            body.push(t(format!("… {} more lines", total - shown), fs(T_CAP), FG_3).into());
        }
    }

    let copy_out = result.unwrap_or_default().to_string();
    let select_btn = (!copy_out.is_empty()).then(|| match selecting {
        Some(_) => btn(
            "Done",
            Kind::Normal,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(key.clone(), out_id, None)),
        ),
        None => btn(
            "Select",
            Kind::Quiet,
            true,
            None,
            Msg::Term(TermMsg::FeedSelectToggle(
                key.clone(),
                out_id,
                Some(copy_out.clone()),
            )),
        ),
    });

    let divider = container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        });

    let mut head_bar = row![head_el].spacing(SP1).align_y(Alignment::Center);
    if let Some(sb) = select_btn {
        head_bar = head_bar.push(sb);
    }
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

pub(super) fn is_image_path(path: &str) -> bool {
    let ext = path
        .rsplit('.')
        .next()
        .filter(|e| *e != path)
        .unwrap_or_default();
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}
