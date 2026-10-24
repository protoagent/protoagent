//! Инспектор (SPEC 4.4): Artifacts / Resources / Events выбранной сессии.

use crate::theme;
use iced::widget::{button, column, container, row, scrollable, text};
use iced::{alignment, Element, Length};

use crate::Msg;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Artifacts,
    Resources,
    Events,
}

impl Tab {
    pub fn toggle_next(self) -> Self {
        match self {
            Tab::Artifacts => Tab::Resources,
            Tab::Resources => Tab::Events,
            Tab::Events => Tab::Artifacts,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub assign: String,
    pub kind: String,
    pub text: String,
    pub url: String,
    pub count: u32,
}

#[derive(Default, Clone)]
pub struct Ctx<'a> {
    pub name: String,
    pub tab: Tab,
    pub artifacts: Vec<Row>,
    pub peak_mb: u64,
    pub out_kb: u64,
    pub status: String,
    pub events: &'a [(String, String)],
}

pub fn make_ctx<'a>(
    name: &str,
    tab: Tab,
    rows: Vec<Row>,
    peak_mb: u64,
    out_kb: u64,
    status: &str,
    events: &'a [(String, String)],
) -> Ctx<'a> {
    Ctx {
        name: name.into(),
        tab,
        artifacts: rows,
        peak_mb,
        out_kb,
        status: status.into(),
        events,
    }
}

pub fn view<'a>(ctx: &Ctx<'a>) -> Element<'a, Msg> {
    let mut col = column![
        text(ctx.name.clone()).size(14),
        text(format!("status: {}", ctx.status))
            .size(12)
            .color(theme::FG_DIM),
    ]
    .spacing(6);

    match ctx.tab {
        Tab::Artifacts => {
            col = col.push(text("Artifacts").size(13).color(theme::BLUE));
            if ctx.artifacts.is_empty() {
                col = col.push(
                    text("nothing extracted yet")
                        .size(12)
                        .color(theme::FG_FAINT),
                );
            }
            for a in ctx.artifacts.iter().take(30) {
                let kind = match a.kind.as_str() {
                    "pr" => "PR",
                    "issue" => "issue",
                    "todo" => "todo",
                    _ => "link",
                };
                let xc = if a.count > 1 {
                    format!(" ×{}", a.count)
                } else {
                    String::new()
                };
                let btn: Element<'a, Msg> = if a.url.is_empty() {
                    text("").size(11).into()
                } else {
                    button(text("↗").size(11))
                        .on_press(Msg::OpenUrl(a.url.clone()))
                        .into()
                };
                col = col.push(
                    row![
                        text(format!("[{kind}{xc}]")).size(11).color(theme::BLUE),
                        text(short(&a.text, 34)).size(11),
                        btn,
                    ]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center),
                );
            }
        }
        Tab::Resources => {
            col = col.push(text("Resources").size(13).color(theme::BLUE));
            col = col.push(
                text(format!("peak memory: {} MB", ctx.peak_mb))
                    .size(12)
                    .color(theme::FG_DIM),
            );
            col = col.push(
                text(format!("output: {} KB", ctx.out_kb))
                    .size(12)
                    .color(theme::FG_DIM),
            );
        }
        Tab::Events => {
            col = col.push(text("Events").size(13).color(theme::BLUE));
            for (t, e) in ctx.events.iter().rev().take(20) {
                col = col.push(text(format!("{t} · {e}")).size(11).color(theme::FG_DIM));
            }
        }
    }

    scrollable(container(col).padding(10))
        .height(Length::Fill)
        .into()
}

fn short(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() > n {
        format!("{}…", c[..n].iter().collect::<String>())
    } else {
        s.to_string()
    }
}
