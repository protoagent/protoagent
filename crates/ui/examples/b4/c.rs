//! B4 components (SYSTEM.md § 4): StateMark, StateWord, SessionRow, PrRow, Row, StateBlock,
//! Banner and the small parts they share. Read tokens only.

use crate::fx::{self, Ci, Pr, PrSt, Session, St};
use crate::tokens::*;
use crate::Msg;
use iced::widget::{
    button, canvas, column, container, responsive, row, space, svg, text, Button, Container, Text,
};
use iced::{mouse, Alignment, Background, Border, Color, Element, Length, Padding, Rectangle};

pub type El<'a> = Element<'a, Msg>;

// ── text ──

/// Single line by default: B4 has no wrapped text outside prompts and terminal output, and
/// iced wraps by default, which squeezes rows into two lines at narrow widths. Long text goes
/// through `fit` (ellipsis).
pub fn t<'a>(s: impl Into<String>, size: f32, color: Color) -> Text<'a> {
    let s = s.into();
    let shaping = if s.is_ascii() {
        text::Shaping::Basic
    } else {
        text::Shaping::Advanced
    };
    text(s)
        .size(size)
        .color(color)
        .shaping(shaping)
        .font(SANS)
        .wrapping(text::Wrapping::None)
}
pub fn semi<'a>(s: impl Into<String>, size: f32, color: Color) -> Text<'a> {
    t(s, size, color).font(SEMI)
}
/// identifiers only: paths, branches, commands, #numbers
pub fn id<'a>(s: impl Into<String>, color: Color) -> Text<'a> {
    t(s, T_META, color).font(MONO)
}
pub fn label<'a>(s: impl Into<String>) -> Text<'a> {
    semi(s, T_META, FG_3)
}

/// One line that fills its width and ends with "…" when it does not fit (measured, not guessed).
pub fn fit<'a>(s: impl Into<String>, size: f32, color: Color, font: iced::Font) -> El<'a> {
    let s = s.into();
    container(responsive(move |sz| {
        t(cut(&s, sz.width, size, font), size, color)
            .font(font)
            .wrapping(text::Wrapping::None)
            .into()
    }))
    .width(Length::Fill)
    .height((size * 1.38).ceil())
    .clip(true)
    .into()
}

/// profiling counters: view() and cut() time / calls, printed by main every 2 s (B4_PROF=1)
pub mod prof {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub static VIEW_NS: AtomicU64 = AtomicU64::new(0);
    pub static VIEW_N: AtomicU64 = AtomicU64::new(0);
    pub static CUT_NS: AtomicU64 = AtomicU64::new(0);
    pub static CUT_N: AtomicU64 = AtomicU64::new(0);
    pub static DRAW_N: AtomicU64 = AtomicU64::new(0);
    pub fn add(ns: &AtomicU64, n: &AtomicU64, t: std::time::Instant) {
        ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
        n.fetch_add(1, Relaxed);
    }
}

/// Animation mode from B4_PULSE (CPU measured at 144 Hz, docs in the PR):
/// off (default) — static ring, no redraws: 0; canvas15 — the mark redraws itself at 15 Hz,
/// the app gets no message: ~1.8 %; canvas — same on every frame: ~12 %; on — app tick at
/// 15 Hz: ~3.6 %; frames — app message every frame: ~29 %. iced_wgpu has no damage
/// tracking, so every redraw repaints the whole window: SYSTEM.md § 9 keeps the UI still.
pub fn pulse_mode() -> &'static str {
    static M: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    M.get_or_init(|| std::env::var("B4_PULSE").unwrap_or_else(|_| "off".into()))
}

fn cut(s: &str, max: f32, size: f32, font: iced::Font) -> String {
    let t0 = std::time::Instant::now();
    // B4_FITCACHE=0 turns the cache off for comparison: layout then re-measures every visible
    // line by binary search on every frame (0.9 ms per frame here vs 0.02 ms cached)
    let r = if std::env::var("B4_FITCACHE").as_deref() != Ok("0") {
        // same text, width and size give the same cut: measure once
        type Key = (String, u32, u32, iced::Font);
        thread_local!(static CACHE: std::cell::RefCell<std::collections::HashMap<Key, String>> = Default::default());
        let k = (s.to_string(), max.to_bits(), size.to_bits(), font);
        CACHE.with(|c| {
            c.borrow_mut()
                .entry(k)
                .or_insert_with(|| cut_measured(s, max, size, font))
                .clone()
        })
    } else {
        cut_measured(s, max, size, font)
    };
    prof::add(&prof::CUT_NS, &prof::CUT_N, t0);
    r
}

fn cut_measured(s: &str, max: f32, size: f32, font: iced::Font) -> String {
    use iced::advanced::text::{self as at, Paragraph as _};
    let width = |t: &str| {
        <iced::Renderer as at::Renderer>::Paragraph::with_text(at::Text {
            content: t,
            bounds: iced::Size::INFINITE,
            size: size.into(),
            line_height: Default::default(),
            font,
            align_x: Default::default(),
            align_y: iced::alignment::Vertical::Top,
            shaping: at::Shaping::Advanced,
            wrapping: at::Wrapping::None,
        })
        .min_width()
    };
    if width(s) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let p: String = chars[..mid].iter().collect::<String>() + "…";
        if width(&p) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

// ── surfaces ──

pub fn edge(color: Color, radius: f32) -> Border {
    Border {
        color,
        width: 1.0,
        radius: radius.into(),
    }
}

pub fn surface(bg: Color, line: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: edge(line, radius),
        ..Default::default()
    }
}

pub fn boxed<'a>(
    content: impl Into<El<'a>>,
    bg: Color,
    line: Color,
    radius: f32,
) -> Container<'a, Msg> {
    container(content).style(move |_| surface(bg, line, radius))
}

pub fn hline<'a>() -> El<'a> {
    container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        })
        .into()
}
pub fn vline<'a>() -> El<'a> {
    container(space::vertical())
        .width(1)
        .height(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE)),
            ..Default::default()
        })
        .into()
}

// ── StateMark: hue + shape ──

#[derive(Debug, Clone, Copy)]
pub enum MarkKind {
    S(St),
    Ok,
}

struct Mark {
    kind: MarkKind,
    /// 0..1 phase of the waiting pulse
    phase: f32,
}

fn self_animated() -> bool {
    pulse_mode().starts_with("canvas")
}

impl canvas::Program<Msg> for Mark {
    type State = ();
    /// canvas modes: the waiting mark animates itself by asking for redraws; the app gets no
    /// message, so view() and layout do not run, only drawing
    fn update(
        &self,
        _: &mut (),
        event: &canvas::Event,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> Option<canvas::Action<Msg>> {
        if !(self_animated() && matches!(self.kind, MarkKind::S(St::Wait))) {
            return None;
        }
        match event {
            canvas::Event::Window(iced::window::Event::RedrawRequested(now)) => {
                Some(if pulse_mode() == "canvas15" {
                    canvas::Action::request_redraw_at(*now + std::time::Duration::from_millis(66))
                } else {
                    canvas::Action::request_redraw()
                })
            }
            _ => None,
        }
    }
    fn draw(
        &self,
        _: &(),
        renderer: &iced::Renderer,
        _: &iced::Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        use canvas::{Path, Stroke};
        prof::DRAW_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let phase = if self_animated() {
            static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            T0.get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f32()
                / 1.6
                % 1.0
        } else {
            self.phase
        };
        let mut f = canvas::Frame::new(renderer, b.size());
        let c = f.center();
        match self.kind {
            MarkKind::Ok => f.fill(&Path::circle(c, 4.0), OK),
            MarkKind::S(St::Run) => f.fill(&Path::circle(c, 4.0), RUN),
            MarkKind::S(St::Wait) => {
                // canvas clips to its 8 px box, so the pulse breathes inside the ring instead
                // of the CSS halo outside it
                let a = 0.35 * (1.0 - (phase * std::f32::consts::TAU).cos()) / 2.0;
                f.fill(&Path::circle(c, 3.0), Color { a, ..WAIT });
                f.stroke(
                    &Path::circle(c, 3.0),
                    Stroke::default().with_color(WAIT).with_width(2.0),
                );
            }
            MarkKind::S(St::Ready) => f.fill(
                &Path::rounded_rectangle(iced::Point::ORIGIN, b.size(), 2.0.into()),
                READY,
            ),
            MarkKind::S(St::Err) => {
                let p = Path::new(|p| {
                    p.move_to(iced::Point::new(c.x, 0.6));
                    p.line_to(iced::Point::new(b.width - 0.6, c.y));
                    p.line_to(iced::Point::new(c.x, b.height - 0.6));
                    p.line_to(iced::Point::new(0.6, c.y));
                    p.close();
                });
                f.fill(&p, ERR);
            }
            MarkKind::S(St::Done) => f.fill(&Path::circle(c, 2.4), DONE),
        }
        vec![f.into_geometry()]
    }
}

pub fn mark<'a>(kind: MarkKind, phase: f32) -> El<'a> {
    canvas(Mark { kind, phase }).width(8).height(8).into()
}
pub fn sm<'a>(s: St, phase: f32) -> El<'a> {
    mark(MarkKind::S(s), phase)
}

/// StateWord: the only coloured text
pub fn word<'a>(s: St) -> Text<'a> {
    let c = match s {
        St::Run => RUN_T,
        St::Wait => WAIT_T,
        St::Ready => READY_T,
        St::Err => ERR_T,
        St::Done => FG_3,
    };
    semi(s.label(), T_META, c)
}

// ── controls ──

pub fn kbd<'a>(k: &str) -> El<'a> {
    container(t(k.to_string(), T_META, FG_2).font(MONO))
        .padding([0.0, S1])
        .style(|_| surface(CANVAS, LINE_2, R_S))
        .into()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Normal,
    Primary,
    Quiet,
}

fn btn_style(kind: Kind, status: button::Status) -> button::Style {
    let hot = matches!(status, button::Status::Hovered | button::Status::Pressed);
    let (bg, line, fg) = match kind {
        Kind::Normal => (
            if hot { OVERLAY } else { RAISED },
            if hot { DECOR } else { LINE_2 },
            FG,
        ),
        Kind::Primary => (
            if hot { Color::WHITE } else { FG },
            if hot { Color::WHITE } else { FG },
            CANVAS,
        ),
        Kind::Quiet => (
            if hot { HOVER } else { Color::TRANSPARENT },
            Color::TRANSPARENT,
            if hot { FG } else { FG_2 },
        ),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: fg,
        border: edge(line, R_M),
        ..Default::default()
    }
}

/// `.btn`: 28 high (24 when small), 600, optional key hint inside
pub fn btn<'a>(
    label: &str,
    kind: Kind,
    small: bool,
    key: Option<&str>,
    msg: Msg,
) -> Button<'a, Msg> {
    let size = if small { T_META } else { T_BODY };
    let fg = if kind == Kind::Primary { CANVAS } else { FG };
    let mut r = row![semi(
        label.to_string(),
        size,
        if kind == Kind::Quiet { FG_2 } else { fg }
    )]
    .spacing(S2)
    .align_y(Alignment::Center);
    if let Some(k) = key {
        r = r.push(kbd(k));
    }
    // iced's button does not centre its content vertically: a full-height container does
    button(container(r).height(Length::Fill).align_y(Alignment::Center))
        .height(if small { H_CTL_S } else { H_CTL })
        .padding(Padding::from([0.0, if small { S2 } else { S3 }]))
        .style(move |_, s| btn_style(kind, s))
        .on_press(msg)
}

/// plain clickable area with the hover tint
pub fn area<'a>(content: impl Into<El<'a>>, on: bool, msg: Msg) -> Button<'a, Msg> {
    button(content)
        .padding(0)
        .style(move |_, s| button::Style {
            background: Some(Background::Color(if on {
                RAISED
            } else if matches!(s, button::Status::Hovered | button::Status::Pressed) {
                HOVER
            } else {
                Color::TRANSPARENT
            })),
            text_color: FG,
            border: Border {
                radius: R_M.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .on_press(msg)
}

pub fn chip<'a>(label: &str, n: Option<usize>, on: bool, msg: Msg) -> El<'a> {
    let fg = if on { CANVAS } else { FG_2 };
    let mut r = row![t(label.to_string(), T_META, fg)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(n) = n {
        r = r.push(t(n.to_string(), T_META, Color { a: 0.75, ..fg }));
    }
    button(container(r).height(Length::Fill).align_y(Alignment::Center))
        .height(H_CTL_S)
        .padding([0.0, S2])
        .style(move |_, s| {
            let hot = matches!(s, button::Status::Hovered);
            button::Style {
                background: on.then_some(Background::Color(FG)),
                text_color: fg,
                border: edge(
                    if on {
                        FG
                    } else if hot {
                        DECOR
                    } else {
                        LINE
                    },
                    R_PILL,
                ),
                ..Default::default()
            }
        })
        .on_press(msg)
        .into()
}

/// agent glyph: claude ✻, opencode "oc" (9 px mono — the one size outside the scale, as in the mockup)
pub fn ag<'a>(agent: &str) -> El<'a> {
    let inner: Text<'a> = if agent == "opencode" {
        t("oc", 9.0, FG).font(MONO_SEMI)
    } else {
        semi("✻", T_META, FG)
    };
    container(inner)
        .center(18)
        .style(|_| surface(LINE_2, LINE_2, R_S))
        .into()
}

pub fn avatar<'a>(who: &str) -> El<'a> {
    container(semi(who.to_string(), 9.0, FG))
        .center(20)
        .style(|_| container::Style {
            background: Some(Background::Color(LINE_2)),
            border: Border {
                color: CANVAS,
                width: 2.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        })
        .into()
}

// ── SessionRow: one component, three variants ──

#[derive(Clone, Copy, PartialEq)]
pub enum Var {
    /// rail: mark, name, age while it needs you, Ctrl number
    Compact,
    /// table: every slot
    Standard,
    /// queue / Today: standard without secondary and resources, project name on the right
    Queue,
    /// inspector, peek, terminal pane: two lines, fixed height
    Header,
}

fn line2<'a>(s: &Session) -> El<'a> {
    row![
        word(s.st),
        t(s.age, T_META, FG_3),
        fit(s.why, T_META, FG_2, SANS)
    ]
    .spacing(S2)
    .align_y(Alignment::Center)
    .into()
}

pub fn cpu_pct(s: &Session) -> String {
    let v = s.cpu as f32 / fx::CORES as f32;
    if v >= 10.0 {
        format!("{v:.0}%")
    } else {
        format!("{v:.1}%")
    }
}

pub struct RowCtx<'a> {
    pub on: bool,
    pub phase: f32,
    pub num: Option<usize>,
    pub show_num: bool,
    pub right: Option<El<'a>>,
    pub project: &'a str,
}

pub fn session_row<'a>(s: &Session, v: Var, cx: RowCtx<'a>) -> El<'a> {
    let m = sm(s.st, cx.phase);
    match v {
        Var::Compact => {
            let age = if matches!(s.st, St::Wait | St::Err) {
                s.age
            } else {
                ""
            };
            let num: El<'a> = match (cx.show_num, cx.num) {
                (true, Some(n)) => kbd(&((n + 1) % 10).to_string()),
                _ => space::horizontal().width(0).into(),
            };
            let r = row![m, fit(s.name, T_BODY, FG, SANS), t(age, T_META, FG_2), num]
                .spacing(S2)
                .align_y(Alignment::Center)
                .padding(Padding {
                    left: S3,
                    right: S2,
                    ..Padding::ZERO
                })
                .height(H_ROW_C);
            area(sel_bar(r.into(), cx.on), cx.on, Msg::Select(s.id))
                .width(Length::Fill)
                .into()
        }
        Var::Header => {
            let main = column![fit(s.name, T_TITLE, FG, SEMI), line2(s)].spacing(2);
            let mut r = row![m, container(main).width(Length::Fill)]
                .spacing(S3)
                .align_y(Alignment::Center)
                .height(H_ROW);
            if let Some(x) = cx.right {
                r = r.push(x);
            }
            r.into()
        }
        Var::Queue => {
            let main = column![fit(s.name, T_BODY, FG, SANS), line2(s)].spacing(2);
            let r = row![
                m,
                container(main).width(Length::Fill),
                id(cx.project.to_string(), FG_3)
            ]
            .spacing(S3)
            .align_y(Alignment::Center)
            .padding([S2, S3]);
            area(
                container(r).height(H_ROW).align_y(Alignment::Center),
                cx.on,
                Msg::PeekAt(s.id),
            )
            .width(Length::Fill)
            .into()
        }
        Var::Standard => {
            let main = column![fit(s.name, T_BODY, FG, SANS), line2(s)].spacing(2);
            let mut sec = row![ag(s.agent), fit(s.branch, T_META, FG_3, MONO)]
                .spacing(S2)
                .align_y(Alignment::Center);
            if let Some((a, n)) = s.sub {
                let tx = if a > 0 {
                    format!("↳ {a}/{n}")
                } else {
                    format!("↳ {n}")
                };
                sec = sec.push(t(tx, T_META, FG_3));
            }
            let share = s.cpu as f32 / fx::CORES as f32;
            // the bar fills `share` % of its track: a portion row does it without measuring
            let track = row![
                container(space::horizontal())
                    .width(Length::FillPortion(
                        (share.clamp(0.0, 100.0) * 10.0) as u16 + 1
                    ))
                    .height(3)
                    .style(move |_| surface(
                        if share > 50.0 { FG } else { FG_3 },
                        Color::TRANSPARENT,
                        2.0
                    )),
                space::horizontal().width(Length::FillPortion(
                    ((100.0 - share.clamp(0.0, 100.0)) * 10.0) as u16 + 1
                )),
            ];
            let res = column![
                t(format!("{} · {}", cpu_pct(s), s.ram), T_META, FG_2),
                container(track)
                    .width(Length::Fill)
                    .style(|_| surface(LINE, LINE, 2.0))
            ]
            .spacing(S1)
            .width(96);
            let mut acts = row![].spacing(S1).align_y(Alignment::Center);
            match s.st {
                St::Wait => {
                    acts = acts.push(btn("Answer", Kind::Normal, true, None, Msg::PeekAt(s.id)))
                }
                St::Err => acts = acts.push(btn("Restart", Kind::Normal, true, None, Msg::Noop)),
                St::Ready => {
                    acts = acts.push(btn("Review", Kind::Normal, true, None, Msg::PeekAt(s.id)))
                }
                _ => {}
            }
            acts = acts.push(icon_btn(ICON_TERM, Msg::Terminal(s.id)));
            let r = row![
                m,
                container(main).width(Length::Fill),
                container(sec).width(150),
                res,
                container(acts).width(116).align_x(Alignment::End)
            ]
            .spacing(S3)
            .align_y(Alignment::Center)
            .padding([S2, S3]);
            area(
                sel_bar(
                    container(r).height(H_ROW).align_y(Alignment::Center).into(),
                    cx.on,
                ),
                cx.on,
                Msg::Select(s.id),
            )
            .width(Length::Fill)
            .into()
        }
    }
}

/// selected row: 2 px bar in FG on the left edge
fn sel_bar<'a>(content: El<'a>, on: bool) -> El<'a> {
    if !on {
        return content;
    }
    row![
        container(space::vertical())
            .width(2)
            .height(Length::Fill)
            .style(|_| surface(FG, FG, 0.0)),
        content
    ]
    .height(Length::Shrink)
    .into()
}

pub const ICON_TERM: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="1.5" y="2.5" width="13" height="11" rx="2"/><path d="M4.5 6.5l2 1.5-2 1.5M8.5 10h3"/></svg>"##;

pub fn icon_btn<'a>(svg_src: &'static str, msg: Msg) -> El<'a> {
    button(
        container(
            svg(svg::Handle::from_memory(svg_src.as_bytes()))
                .width(15)
                .height(15)
                .style(|_, _| svg::Style { color: Some(FG_2) }),
        )
        .center(H_CTL),
    )
    .padding(0)
    .style(|_, s| button::Style {
        background: matches!(s, button::Status::Hovered).then_some(Background::Color(HOVER)),
        border: Border {
            radius: R_M.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .on_press(msg)
    .into()
}

// ── octicons (16 px, MIT, github.com/primer/octicons) ──

pub fn oct_path(name: &str) -> &'static str {
    match name {
        "pr" => "M1.5 3.25a2.25 2.25 0 1 1 3 2.122v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.25 2.25 0 0 1 1.5 3.25Zm5.677-.177L9.573.677A.25.25 0 0 1 10 .854V2.5h1A2.5 2.5 0 0 1 13.5 5v5.628a2.251 2.251 0 1 1-1.5 0V5a1 1 0 0 0-1-1h-1v1.646a.25.25 0 0 1-.427.177L7.177 3.427a.25.25 0 0 1 0-.354ZM3.75 2.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm0 9.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm8.25.75a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0Z",
        "merged" => "M5.45 5.154A4.25 4.25 0 0 0 9.25 7.5h1.378a2.251 2.251 0 1 1 0 1.5H9.25A5.734 5.734 0 0 1 5 7.123v3.505a2.25 2.25 0 1 1-1.5 0V5.372a2.25 2.25 0 1 1 1.95-.218ZM4.25 13.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Zm8.5-4.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5ZM5 3.25a.75.75 0 1 0 0 .005V3.25Z",
        "draft" => "M3.25 1A2.25 2.25 0 0 1 4 5.372v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.251 2.251 0 0 1 3.25 1Zm9.5 14a2.25 2.25 0 1 1 0-4.5 2.25 2.25 0 0 1 0 4.5ZM2.5 3.25a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0ZM3.25 12a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm9.5 0a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5ZM14 7.5a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Zm0-4.25a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Z",
        "check" => "M13.78 4.22a.75.75 0 0 1 0 1.06l-7.25 7.25a.75.75 0 0 1-1.06 0L2.22 9.28a.751.751 0 0 1 .018-1.042.751.751 0 0 1 1.042-.018L6 10.94l6.72-6.72a.75.75 0 0 1 1.06 0Z",
        "x" => "M3.72 3.72a.75.75 0 0 1 1.06 0L8 6.94l3.22-3.22a.749.749 0 0 1 1.275.326.749.749 0 0 1-.215.734L9.06 8l3.22 3.22a.749.749 0 0 1-.326 1.275.749.749 0 0 1-.734-.215L8 9.06l-3.22 3.22a.751.751 0 0 1-1.042-.018.751.751 0 0 1-.018-1.042L6.94 8 3.72 4.78a.75.75 0 0 1 0-1.06Z",
        "diff" => "M1 1.75C1 .784 1.784 0 2.75 0h7.586c.464 0 .909.184 1.237.513l2.914 2.914c.329.328.513.773.513 1.237v9.586A1.75 1.75 0 0 1 13.25 16H2.75A1.75 1.75 0 0 1 1 14.25Zm1.75-.25a.25.25 0 0 0-.25.25v12.5c0 .138.112.25.25.25h10.5a.25.25 0 0 0 .25-.25V4.664a.25.25 0 0 0-.073-.177l-2.914-2.914a.25.25 0 0 0-.177-.073ZM8 3.25a.75.75 0 0 1 .75.75v1.5h1.5a.75.75 0 0 1 0 1.5h-1.5v1.5a.75.75 0 0 1-1.5 0V7h-1.5a.75.75 0 0 1 0-1.5h1.5V4A.75.75 0 0 1 8 3.25Zm-3 8a.75.75 0 0 1 .75-.75h4.5a.75.75 0 0 1 0 1.5h-4.5a.75.75 0 0 1-.75-.75Z",
        "comment" => "M1 2.75C1 1.784 1.784 1 2.75 1h10.5c.966 0 1.75.784 1.75 1.75v7.5A1.75 1.75 0 0 1 13.25 12H9.06l-2.573 2.573A1.458 1.458 0 0 1 4 13.543V12H2.75A1.75 1.75 0 0 1 1 10.25Zm1.75-.25a.25.25 0 0 0-.25.25v7.5c0 .138.112.25.25.25h2a.75.75 0 0 1 .75.75v2.19l2.72-2.72a.749.749 0 0 1 .53-.22h4.5a.25.25 0 0 0 .25-.25v-7.5a.25.25 0 0 0-.25-.25Z",
        _ => "",
    }
}

/// An octicon tinted with `color`. The SVG is built once per name and cached by iced's handle id.
pub fn oi<'a>(name: &'static str, color: Color, size: f32) -> El<'a> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<&'static str, svg::Handle>>> = OnceLock::new();
    let h = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(name)
        .or_insert_with(|| {
            let body = if name == "dot" {
                r#"<circle cx="8" cy="8" r="4"/>"#.to_string()
            } else {
                format!(r#"<path d="{}"/>"#, oct_path(name))
            };
            svg::Handle::from_memory(
                format!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="#fff">{body}</svg>"##)
                    .into_bytes(),
            )
        })
        .clone();
    svg(h)
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

// ── PrRow: GitHub's list item ──

pub fn pr_icon<'a>(p: &Pr) -> El<'a> {
    match p.s {
        PrSt::Merged => oi("merged", GH_MERGED, 16.0),
        PrSt::Draft => oi("draft", GH_DRAFT, 16.0),
        _ => oi("pr", GH_OPEN, 16.0),
    }
}

fn ci_icon<'a>(ci: Ci) -> Option<El<'a>> {
    match ci {
        Ci::Ok => Some(oi("check", GH_OPEN, 14.0)),
        Ci::Fail => Some(oi("x", GH_CLOSED, 14.0)),
        Ci::Run => Some(oi("dot", GH_PENDING, 14.0)),
        Ci::None => None,
    }
}

/// review state in GitHub's words: (icon, text, colour)
fn review<'a>(p: &Pr) -> Option<El<'a>> {
    let (ic, tx, c) = match p.s {
        PrSt::Approved => (Some("check"), "Approved", GH_OPEN),
        PrSt::Changes => (Some("diff"), "Changes requested", GH_CLOSED),
        PrSt::Review => (None, "Review required", FG_3),
        PrSt::Draft => (None, "Draft", FG_3),
        _ => return None,
    };
    let mut r = row![].spacing(S1).align_y(Alignment::Center);
    if let Some(ic) = ic {
        r = r.push(oi(ic, c, 12.0));
    }
    Some(r.push(t(tx, T_META, c)).into())
}

#[derive(Clone, Copy, Default)]
pub struct PrOpt {
    /// inspector: the author is always you, the review state goes first
    pub narrow: bool,
    pub diff: bool,
    pub kbd: bool,
}

pub fn pr_row<'a>(p: &Pr, o: PrOpt) -> El<'a> {
    let st = p.state();
    let mut title = row![fit(p.title, T_BODY, FG, SEMI)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(ci) = ci_icon(p.ci) {
        title = title.push(ci);
    }
    let meta_txt = if o.narrow {
        let kind = if review(p).is_some() {
            String::new()
        } else if p.s == PrSt::Merged {
            " · merged".into()
        } else {
            " · open".into()
        };
        format!("#{}{kind} {} ago", p.n, p.age)
    } else if p.s == PrSt::Merged {
        format!("#{} by {} was merged {} ago", p.n, fx::ME, p.age)
    } else {
        format!("#{} opened {} ago by {}", p.n, p.age, fx::ME)
    };
    let mut meta = row![].spacing(S1).align_y(Alignment::Center);
    let dot = || t(" · ", T_META, FG_3);
    if o.narrow {
        if let Some(r) = review(p) {
            meta = meta.push(r).push(dot());
        }
        meta = meta.push(t(meta_txt, T_META, FG_3).wrapping(text::Wrapping::None));
    } else {
        meta = meta.push(t(meta_txt, T_META, FG_3).wrapping(text::Wrapping::None));
        if let Some(r) = review(p) {
            meta = meta.push(dot()).push(r);
        }
    }
    if o.diff {
        meta = meta
            .push(dot())
            .push(t(format!("+{}", p.add), T_META, POS))
            .push(t(format!("−{}", p.del), T_META, NEG));
    }
    let mut right = row![].spacing(S3).align_y(Alignment::Center);
    if p.comments > 0 {
        right = right.push(
            row![
                oi("comment", FG_3, 14.0),
                t(p.comments.to_string(), T_META, FG_3)
            ]
            .spacing(S1)
            .align_y(Alignment::Center),
        );
    }
    if !p.who.is_empty() && !o.narrow {
        right = right.push(avatar(p.who));
    }
    if let Some((a, k)) = st.action() {
        right = right.push(btn(a, Kind::Normal, true, o.kbd.then_some(k), Msg::Noop));
    }
    let body = column![title, container(meta).clip(true)]
        .spacing(2)
        .width(Length::Fill);
    let r = row![
        container(pr_icon(p)).padding(Padding {
            top: 1.0,
            ..Padding::ZERO
        }),
        body,
        right
    ]
    .spacing(S2)
    .align_y(Alignment::Start)
    .padding([S2, S3]);
    area(r, false, Msg::Noop).width(Length::Fill).into()
}

/// GitHub's bordered list: rows split by lines, optional header strip
pub fn gh_box<'a>(head: Option<El<'a>>, rows: Vec<El<'a>>) -> El<'a> {
    let mut col = column![];
    let has_head = head.is_some();
    if let Some(h) = head {
        col = col.push(
            container(h)
                .padding([S3, S4])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(RAISED)),
                    ..Default::default()
                }),
        );
    }
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 || has_head {
            col = col.push(hline());
        }
        col = col.push(r);
    }
    boxed(col, CANVAS, LINE, R_M)
        .width(Length::Fill)
        .clip(true)
        .into()
}

// ── Row: everything that is not a session ──

pub fn list_row<'a>(icon: El<'a>, title: El<'a>, sub: Option<El<'a>>, right: El<'a>) -> El<'a> {
    let two = sub.is_some();
    let mut tx = column![title].spacing(2).width(Length::Fill);
    if let Some(s) = sub {
        tx = tx.push(s);
    }
    let r = row![container(icon).center_x(20), tx, right]
        .spacing(S3)
        .align_y(Alignment::Center)
        .padding([S2, S3]);
    // `.row { min-height: 44px }`: iced has no min-height, so one-line rows get 44 and two-line ones grow
    let h = if two {
        Length::Shrink
    } else {
        Length::Fixed(44.0)
    };
    area(
        container(r).height(h).align_y(Alignment::Center),
        false,
        Msg::Noop,
    )
    .width(Length::Fill)
    .into()
}

/// `.list.boxed`
pub fn boxed_list<'a>(rows: Vec<El<'a>>) -> El<'a> {
    boxed(column(rows).spacing(2), RAISED, LINE, R_L)
        .padding(S1)
        .width(Length::Fill)
        .into()
}

/// a fraction of the width: `pct` % filled, the rest empty (iced has no percentage widths)
pub fn frac<'a>(content: impl Into<El<'a>>, pct: u16) -> El<'a> {
    row![
        container(content).width(Length::FillPortion(pct.max(1))),
        space::horizontal().width(Length::FillPortion((100 - pct.min(99)).max(1)))
    ]
    .into()
}

/// A tab: label with a 2 px underline as wide as the label. `stack` sizes to its first layer,
/// so the underline layer can fill without stretching the tab.
pub fn tab<'a>(label: &str, n: Option<usize>, on: bool, msg: Msg) -> El<'a> {
    let mut r = row![semi(label.to_string(), T_BODY, if on { FG } else { FG_3 })].spacing(6);
    if let Some(n) = n {
        r = r.push(t(n.to_string(), T_BODY, FG_3));
    }
    let line = container(
        container(space::horizontal())
            .width(Length::Fill)
            .height(2)
            .style(move |_| {
                surface(
                    if on { FG } else { Color::TRANSPARENT },
                    Color::TRANSPARENT,
                    0.0,
                )
            }),
    )
    .height(Length::Fill)
    .align_y(Alignment::End);
    area(
        iced::widget::stack![container(r).padding([S2, S3]), line],
        false,
        msg,
    )
    .into()
}

/// thin neutral scrollbar (iced's default one takes the theme accent, a hue the system forbids)
pub fn scroll<'a>(content: impl Into<El<'a>>) -> El<'a> {
    use iced::widget::scrollable::{self, Direction, Rail, Scrollbar, Scroller};
    let rail = |c: Color| Rail {
        background: None,
        border: Border::default(),
        scroller: Scroller {
            background: Background::Color(c),
            border: Border {
                radius: 3.0.into(),
                ..Default::default()
            },
        },
    };
    iced::widget::scrollable(content)
        .direction(Direction::Vertical(
            Scrollbar::new().width(6).scroller_width(6).margin(2),
        ))
        .style(move |_, st| {
            let hot = !matches!(st, scrollable::Status::Active { .. });
            let r = rail(if hot { DECOR } else { LINE_2 });
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: r,
                horizontal_rail: r,
                gap: None,
                auto_scroll: scrollable::AutoScroll {
                    background: Background::Color(OVERLAY),
                    border: Border::default(),
                    shadow: iced::Shadow::default(),
                    icon: FG_2,
                },
            }
        })
        .height(Length::Fill)
        .into()
}

// ── StateBlock: empty | loading | error ──

pub enum Block<'a> {
    Empty {
        title: String,
        why: String,
        action: Option<(&'a str, Msg)>,
    },
    Loading {
        title: String,
    },
    Error {
        title: String,
        tail: &'a str,
        phase: f32,
    },
}

pub fn state_block<'a>(b: Block<'a>) -> El<'a> {
    match b {
        Block::Empty { title, why, action } => {
            let mut c = column![semi(title, T_BODY, FG), t(why, T_BODY, FG_2)].spacing(S2);
            if let Some((l, m)) = action {
                c = c.push(btn(l, Kind::Normal, true, None, m));
            }
            // iced draws no dashed border: a solid LINE_2 one stands in
            boxed(c, Color::TRANSPARENT, LINE_2, R_L)
                .padding(S4)
                .width(Length::Fill)
                .into()
        }
        Block::Loading { title } => {
            // skeleton lines at 60 / 100 / 80 % of the width
            let bar = |pct| {
                frac(
                    container(space::horizontal())
                        .width(Length::Fill)
                        .height(10)
                        .style(|_| surface(OVERLAY, OVERLAY, R_S)),
                    pct,
                )
            };
            boxed(
                column![label(title), bar(60), bar(100), bar(80)].spacing(S2),
                RAISED,
                LINE,
                R_L,
            )
            .padding(S3)
            .width(Length::Fill)
            .into()
        }
        Block::Error { title, tail, phase } => {
            let lines = column(fx::parse_term(tail).into_iter().map(|l| {
                let s: String = l.segs.iter().map(|(_, s)| s.as_str()).collect();
                let bold = l.segs.iter().any(|(k, _)| *k == fx::Seg::Bold);
                t(s, T_META, if bold { FG } else { FG_2 })
                    .font(MONO)
                    .wrapping(text::Wrapping::None)
                    .into()
            }));
            let c = column![
                row![sm(St::Err, phase), semi(title, T_BODY, ERR_T)]
                    .spacing(S2)
                    .align_y(Alignment::Center),
                boxed(lines, CANVAS, CANVAS, R_M)
                    .padding([S2, S3])
                    .width(Length::Fill)
                    .clip(true),
                row![
                    btn("Restart", Kind::Primary, true, None, Msg::Noop),
                    btn("Open terminal", Kind::Normal, true, None, Msg::Noop),
                    btn("Fork", Kind::Quiet, true, None, Msg::Noop)
                ]
                .spacing(S2)
            ]
            .spacing(S2);
            boxed(c, ERR_B, ERR_B, R_L)
                .padding(S4)
                .width(Length::Fill)
                .into()
        }
    }
}

pub fn banner<'a>(phase: f32) -> El<'a> {
    container(
        row![
            sm(St::Err, phase),
            semi("Daemon is not running", T_BODY, ERR_T),
            t(
                "Sessions keep their state on disk and resume on start.",
                T_BODY,
                FG_2
            ),
            space::horizontal(),
            btn("Start daemon", Kind::Normal, true, None, Msg::Noop)
        ]
        .spacing(S3)
        .align_y(Alignment::Center),
    )
    .padding([S2, S5])
    .width(Length::Fill)
    .style(|_| container::Style {
        background: Some(Background::Color(ERR_B)),
        ..Default::default()
    })
    .into()
}
