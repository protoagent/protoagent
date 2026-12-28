//! `/command` and `@file` completion shared by the prompt editors (the headless feed's composer
//! and the Pipelines task composer): the token under the cursor, its candidates, the popover and
//! the popover's keys. Highlighting of the same tokens is `feed::highlight`.

use super::feed::split_path;
use super::El;
use crate::workspace::SlashCmd;
use crate::Msg;
use iced::keyboard::{self, key};
use iced::widget::text_editor::{self, KeyPress};
use iced::widget::{container, mouse_area, row, space, Column};
use iced::{Alignment, Background, Border, Color, Length, Shadow, Vector};
use protoagent_ui_lib::components::{edge, icon, t, ICON_FILE_CODE};
use protoagent_ui_lib::theme::{
    FG, FG_2, FG_3, LINE_2, MONO, MONO_SEMI, OVERLAY, PICKED, R_M, R_S, SANS_SEMI, SCRIM, SP1, SP2,
    SP_S, SP_XS, SYN_FN, SYN_KW, T_CAP, T_META,
};

/// Max completion candidates shown in the floating popover.
const MAX_POPUP_ITEMS: usize = 7;

/// An active `/command` or `@file` completion token at the editor's cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Query {
    Slash {
        line: usize,
        start: usize,
        end: usize,
        prefix: String,
    },
    File {
        line: usize,
        start: usize,
        end: usize,
        prefix: String,
    },
}

impl Query {
    fn span(&self) -> (usize, usize, usize) {
        match self {
            Self::Slash {
                line, start, end, ..
            }
            | Self::File {
                line, start, end, ..
            } => (*line, *start, *end),
        }
    }

    /// The token as typed; a dismissed popover stays closed while it is unchanged.
    pub(crate) fn raw_key(&self) -> String {
        match self {
            Self::Slash { prefix, .. } => format!("/{prefix}"),
            Self::File { prefix, .. } => format!("@{prefix}"),
        }
    }
}

/// Detect whether the cursor sits at the end of a `/prefix` or `@prefix` token.
pub(crate) fn active_query(content: &text_editor::Content) -> Option<Query> {
    let cursor = content.cursor();
    let line_idx = cursor.position.line;
    let col = cursor.position.column;
    let line = content.line(line_idx)?;
    let line_str = line.text;
    let end = col.min(line_str.len());
    if !line_str.is_char_boundary(end) {
        return None;
    }
    let before = &line_str[..end];
    let token_start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    if let Some(rest) = token.strip_prefix('/') {
        if !rest.contains('/') {
            return Some(Query::Slash {
                line: line_idx,
                start: token_start,
                end,
                prefix: rest.to_string(),
            });
        }
    } else if let Some(rest) = token.strip_prefix('@') {
        return Some(Query::File {
            line: line_idx,
            start: token_start,
            end,
            prefix: rest.to_string(),
        });
    }
    None
}

/// A rendered item inside the completion popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Candidate {
    Command(SlashCmd),
    File(String),
}

impl Candidate {
    pub(crate) fn replacement(&self) -> String {
        match self {
            Self::Command(c) => format!("/{} ", c.name),
            Self::File(path) => format!("@{path} "),
        }
    }
}

/// The commands whose name or description contains `prefix`, names starting with it first.
pub(crate) fn match_commands(commands: Vec<SlashCmd>, prefix: &str) -> Vec<Candidate> {
    let needle = prefix.to_ascii_lowercase();
    let mut filtered: Vec<SlashCmd> = commands
        .into_iter()
        .filter(|c| {
            needle.is_empty()
                || c.name.to_ascii_lowercase().contains(&needle)
                || c.description.to_ascii_lowercase().contains(&needle)
        })
        .collect();
    filtered.sort_by_cached_key(|c| {
        let low = c.name.to_ascii_lowercase();
        (!low.starts_with(&needle), low)
    });
    filtered
        .into_iter()
        .take(MAX_POPUP_ITEMS)
        .map(Candidate::Command)
        .collect()
}

/// The paths that contain `prefix`: file names starting with it first, then shorter paths.
pub(crate) fn match_files(files: &[String], prefix: &str) -> Vec<Candidate> {
    let needle = prefix.to_ascii_lowercase();
    let mut matched: Vec<&String> = files
        .iter()
        .filter(|f| needle.is_empty() || f.to_ascii_lowercase().contains(&needle))
        .collect();
    matched.sort_by_cached_key(|f| {
        let (_, name) = split_path(f);
        let name_low = name.to_ascii_lowercase();
        (
            !name_low.starts_with(&needle),
            !name_low.contains(&needle),
            f.len(),
        )
    });
    matched
        .into_iter()
        .take(MAX_POPUP_ITEMS)
        .map(|f| Candidate::File(f.clone()))
        .collect()
}

/// Replaces the `/prefix` or `@prefix` token at the cursor with `replacement` and leaves the
/// cursor after it. False if there is no such token.
pub(crate) fn complete(content: &mut text_editor::Content, replacement: &str) -> bool {
    let Some(q) = active_query(content) else {
        return false;
    };
    let (line, start, end) = q.span();
    let at = |column| text_editor::Position { line, column };
    content.move_to(text_editor::Cursor {
        position: at(end),
        selection: Some(at(start)),
    });
    content.perform(text_editor::Action::Edit(text_editor::Edit::Paste(
        replacement.to_string().into(),
    )));
    true
}

/// What a key does while the popover is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PopupKey {
    Move(i32),
    Pick,
    Dismiss,
}

pub(crate) fn popup_key(kp: &KeyPress) -> Option<PopupKey> {
    let keyboard::Key::Named(named) = kp.key.as_ref() else {
        return None;
    };
    match named {
        key::Named::ArrowUp => Some(PopupKey::Move(-1)),
        key::Named::ArrowDown => Some(PopupKey::Move(1)),
        key::Named::Tab => Some(PopupKey::Pick),
        key::Named::Enter if !kp.modifiers.shift() => Some(PopupKey::Pick),
        key::Named::Escape => Some(PopupKey::Dismiss),
        _ => None,
    }
}

/// The selection `delta` rows from `idx` in a popover of `count` rows; it wraps around.
pub(crate) fn step(idx: usize, count: usize, delta: i32) -> usize {
    if count == 0 {
        return 0;
    }
    (idx.min(count - 1) as isize + delta as isize).rem_euclid(count as isize) as usize
}

/// Floating autocomplete menu for `/` slash commands and `@` file mentions.
///
/// `scale` is the caller's text scale; `pick` makes the message that inserts a replacement.
pub(crate) fn completion_popup<'a>(
    items: &[Candidate],
    selected: usize,
    query: Option<&Query>,
    scale: f32,
    pick: impl Fn(String) -> Msg,
) -> El<'a> {
    let fs = |px: f32| px * scale;
    let title = match query {
        Some(Query::Slash { .. }) => "Commands",
        Some(Query::File { .. }) => "Files",
        None => "",
    };
    let mut rows: Vec<El<'a>> = Vec::with_capacity(items.len() + 1);
    rows.push(
        container(
            row![
                t(title.to_string(), fs(T_CAP), FG_3).font(SANS_SEMI),
                space::horizontal(),
                t("Tab to complete", fs(T_CAP), FG_3),
            ]
            .align_y(Alignment::Center),
        )
        .padding([SP1, SP2 + SP_XS])
        .into(),
    );

    for (idx, item) in items.iter().enumerate() {
        let is_sel = idx == selected;
        let rep = item.replacement();
        let row_body: El<'a> = match item {
            Candidate::Command(cmd) => {
                let mut r = row![t(format!("/{}", cmd.name), fs(T_META), SYN_KW).font(MONO_SEMI)]
                    .spacing(SP2)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);
                if !cmd.argument_hint.is_empty() {
                    r = r.push(t(cmd.argument_hint.clone(), fs(T_CAP), FG_3).font(MONO));
                }
                if !cmd.description.is_empty() {
                    let desc = crate::views::short(cmd.description.trim(), 68);
                    r = r.push(
                        container(
                            t(desc, fs(T_CAP), if is_sel { FG_2 } else { FG_3 })
                                .wrapping(iced::widget::text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .align_x(Alignment::End)
                        .clip(true),
                    );
                }
                r.into()
            }
            Candidate::File(path) => {
                let (dir, name) = split_path(path);
                let mut r = row![
                    icon(ICON_FILE_CODE, 13.0, SYN_FN),
                    t(name.to_string(), fs(T_META), FG).font(MONO_SEMI),
                ]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .width(Length::Fill);
                if !dir.is_empty() {
                    r = r.push(
                        container(
                            t(dir.to_string(), fs(T_CAP), FG_3)
                                .font(MONO)
                                .wrapping(iced::widget::text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .clip(true),
                    );
                }
                r.into()
            }
        };

        let item_el = mouse_area(
            container(row_body)
                .padding([SP_S, SP2 + SP_XS])
                .width(Length::Fill)
                .clip(true)
                .style(move |_| container::Style {
                    background: Some(Background::Color(if is_sel {
                        PICKED
                    } else {
                        Color::TRANSPARENT
                    })),
                    border: Border {
                        radius: R_S.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        )
        .on_press(pick(rep))
        .interaction(iced::mouse::Interaction::Pointer);

        rows.push(item_el.into());
    }

    container(Column::with_children(rows).spacing(1.0).padding(SP1))
        .width(Length::Fill)
        .clip(true)
        .style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: edge(LINE_2, R_M),
            shadow: Shadow {
                color: SCRIM,
                offset: Vector::new(0.0, -2.0),
                blur_radius: 12.0,
            },
            ..Default::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_end(text: &str) -> text_editor::Content {
        let mut c = text_editor::Content::with_text(text);
        c.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        c
    }

    #[test]
    fn detects_slash_and_file_queries_at_cursor() {
        let mut c = text_editor::Content::with_text("/com");
        c.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        assert_eq!(
            active_query(&c),
            Some(Query::Slash {
                line: 0,
                start: 0,
                end: 4,
                prefix: "com".into(),
            })
        );

        let mut c2 = text_editor::Content::with_text("check @src/main");
        c2.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        assert_eq!(
            active_query(&c2),
            Some(Query::File {
                line: 0,
                start: 6,
                end: 15,
                prefix: "src/main".into(),
            })
        );
    }

    #[test]
    fn a_path_a_finished_token_and_plain_text_are_not_queries() {
        for text in ["", "fix it", "/usr/bin", "/spec ", "a/b", "me@host"] {
            assert_eq!(active_query(&at_end(text)), None, "{text:?}");
        }
        // only the line of the cursor counts
        assert_eq!(active_query(&at_end("/spec\nplain")), None);
        assert!(active_query(&at_end("plain\n/spec")).is_some());
        // multi-byte text before the token
        let q = active_query(&at_end("задача\u{a0}@src")).expect("a file query");
        assert_eq!(q.raw_key(), "@src");
    }

    #[test]
    fn completing_replaces_the_token_and_keeps_the_rest() {
        let mut c = text_editor::Content::with_text("run /sp now\nlast line");
        c.move_to(text_editor::Cursor {
            position: text_editor::Position { line: 0, column: 7 },
            selection: None,
        });
        assert!(complete(&mut c, "/spec "));
        assert_eq!(c.text(), "run /spec  now\nlast line");
        // the cursor stays after the token, not at the end of the text
        let pos = c.cursor().position;
        assert_eq!((pos.line, pos.column), (0, 10));
        assert!(c.selection().is_none());
        assert!(!complete(&mut c, "/spec "), "the token is finished");
    }

    #[test]
    fn commands_and_files_that_start_with_the_prefix_come_first() {
        let cmd = |name: &str, description: &str| SlashCmd {
            name: name.into(),
            description: description.into(),
            argument_hint: String::new(),
        };
        let all = vec![
            cmd("a", "no"),
            cmd("epic-spec", ""),
            cmd("spec", ""),
            cmd("b", "a spec"),
        ];
        let got: Vec<String> = match_commands(all, "SPEC")
            .iter()
            .map(Candidate::replacement)
            .collect();
        assert_eq!(got, ["/spec ", "/b ", "/epic-spec "]);

        let files = ["src/run/mod.rs", "docs/prune.md", "src/run.rs", "a.txt"].map(String::from);
        let got: Vec<String> = match_files(&files, "run")
            .iter()
            .map(Candidate::replacement)
            .collect();
        assert_eq!(got, ["@src/run.rs ", "@docs/prune.md ", "@src/run/mod.rs "]);
        let many: Vec<String> = (0..50).map(|i| format!("f{i}")).collect();
        assert_eq!(match_files(&many, "").len(), MAX_POPUP_ITEMS);
    }

    #[test]
    fn the_selection_wraps() {
        assert_eq!(step(0, 3, -1), 2);
        assert_eq!(step(2, 3, 1), 0);
        // the list got shorter under the selection
        assert_eq!(step(9, 3, -1), 1);
        assert_eq!(step(4, 0, 1), 0);
    }
}
