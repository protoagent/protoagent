//! B4 gallery: the mockup docs/ui/mockup/b4.html rebuilt in iced on fixture data, with no
//! daemon and no GitHub. Checks that docs/ui/SYSTEM.md is expressible in iced before the
//! screens of the app are rebuilt (docs/ui/REDESIGN.md, phase 2).
//!
//! `cargo run -p protoagent-ui --example b4`
//! `B4_SHOT=<dir> cargo run …` renders every state to `<dir>/NN-name.ppm` and exits.

mod c;
mod fx;
mod screens;
mod tokens;

use c::*;
use iced::widget::{column, container, row, space, stack};
use iced::{keyboard, Alignment, Background, Element, Length, Subscription, Task};
use std::collections::HashSet;
use std::time::Instant;
use tokens::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Today,
    Project,
    Prs,
    Terminal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ov {
    None,
    Queue,
    Peek,
    Keys,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sys {
    Ok,
    Offline,
    GhLoad,
    GhDown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PTab {
    Sessions,
    Roles,
    History,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrF {
    All,
    Open,
    Is(fx::PrSt),
}

#[derive(Debug, Clone)]
pub enum Msg {
    Noop,
    Select(&'static str),
    PeekAt(&'static str),
    Terminal(&'static str),
    Screen(Screen),
    Ov(Ov),
    Sys(Sys),
    PrMode(u32),
    Pulse(bool),
    Toggle(&'static str),
    PTab(PTab),
    Expand(fx::PrSt),
    Pf(PrF),
    Qf(Option<fx::St>),
    Insp,
    Key(keyboard::Key, keyboard::Modifiers),
    Ctrl(bool),
    Frame(Instant),
    ShotNext,
    Shot(iced::window::Screenshot),
}

/// a named gallery state for B4_SHOT: how to get there from a fresh app
type Shot = (&'static str, fn(&mut App));

pub struct App {
    pub sessions: Vec<fx::Session>,
    pub projects: Vec<fx::Project>,
    pub closed: HashSet<&'static str>,
    pub screen: Screen,
    pub ov: Ov,
    pub sys: Sys,
    pub sel: &'static str,
    pub peek: i32,
    pub qf: Option<fx::St>,
    pub prmode: u32,
    pub ptab: PTab,
    pub pf: PrF,
    pub expanded: HashSet<fx::PrSt>,
    pub insp_term: bool,
    pub ctrl: bool,
    pub pulse: bool,
    pub phase: f32,
    t0: Instant,
    frames: (Instant, u32, f32),
    shots: Vec<Shot>,
    shot_i: usize,
}

impl App {
    fn new() -> (Self, Task<Msg>) {
        let mut app = App::fresh();
        app.pulse = !matches!(c::pulse_mode(), "off" | "canvas" | "canvas15");
        let task = if std::env::var_os("B4_SHOT").is_some() {
            app.shots = shot_plan();
            app.pulse = false;
            (app.shots[0].1)(&mut app);
            settle()
        } else {
            Task::none()
        };
        (app, task)
    }

    fn fresh() -> Self {
        App {
            sessions: fx::sessions(),
            projects: fx::projects(),
            closed: ["xyro"].into_iter().collect(),
            screen: Screen::Project,
            ov: Ov::None,
            sys: Sys::Ok,
            sel: "cc",
            peek: 0,
            qf: None,
            prmode: 10,
            ptab: PTab::Sessions,
            pf: PrF::Open,
            expanded: HashSet::new(),
            insp_term: false,
            ctrl: false,
            pulse: true,
            phase: 0.0,
            t0: Instant::now(),
            frames: (Instant::now(), 0, 0.0),
            shots: vec![],
            shot_i: 0,
        }
    }

    pub fn by_id(&self, id: &str) -> &fx::Session {
        self.sessions
            .iter()
            .find(|s| s.id == id)
            .expect("fixture session ids are known")
    }
    pub fn selected(&self) -> &fx::Session {
        self.by_id(self.sel)
    }
    pub fn proj(&self, id: &str) -> &fx::Project {
        self.projects
            .iter()
            .find(|p| p.id == id)
            .expect("fixture project ids are known")
    }
    pub fn order(&self) -> Vec<&fx::Project> {
        let mut v: Vec<&fx::Project> = self.projects.iter().collect();
        v.sort_by_key(|p| !p.pinned);
        v
    }
    /// sessions in rail order: the numbers Ctrl 1–0 follow it
    pub fn flat(&self) -> Vec<&'static str> {
        self.order()
            .iter()
            .flat_map(|p| {
                self.sessions
                    .iter()
                    .filter(move |s| s.pid == p.id)
                    .map(|s| s.id)
            })
            .collect()
    }
    fn waiting(&self) -> bool {
        self.sessions.iter().any(|s| s.st == fx::St::Wait)
    }

    fn update(&mut self, m: Msg) -> Task<Msg> {
        match m {
            Msg::Noop => {}
            Msg::Select(id) => {
                self.sel = id;
                if self.screen == Screen::Today {
                    self.screen = Screen::Project;
                }
                self.ptab = PTab::Sessions;
            }
            Msg::PeekAt(id) => {
                let all = fx::needs(&self.sessions);
                self.peek = all
                    .iter()
                    .position(|&i| self.sessions[i].id == id)
                    .unwrap_or(0) as i32;
                self.open_peek();
            }
            Msg::Terminal(id) => {
                self.sel = id;
                self.screen = Screen::Terminal;
                self.ov = Ov::None;
            }
            Msg::Screen(s) => {
                self.screen = s;
                self.ov = Ov::None;
            }
            Msg::Ov(o) => {
                self.ov = o;
                if o == Ov::Peek {
                    self.open_peek();
                }
            }
            Msg::Sys(s) => self.sys = s,
            Msg::PrMode(n) => {
                self.prmode = n;
                self.expanded.clear();
            }
            Msg::Pulse(on) => self.pulse = on,
            Msg::Toggle(p) => {
                if !self.closed.remove(p) {
                    self.closed.insert(p);
                }
            }
            Msg::PTab(t) => self.ptab = t,
            Msg::Expand(k) => {
                if !self.expanded.remove(&k) {
                    self.expanded.insert(k);
                }
            }
            Msg::Pf(f) => self.pf = f,
            Msg::Qf(f) => self.qf = f,
            Msg::Insp => self.insp_term = !self.insp_term,
            Msg::Ctrl(on) => self.ctrl = on,
            Msg::Key(k, mods) => self.key(k, mods),
            Msg::Frame(now) => {
                self.phase = (now - self.t0).as_secs_f32() / 1.6 % 1.0;
                let (since, n, _) = self.frames;
                let n = n + 1;
                let dt = (now - since).as_secs_f32();
                self.frames = if dt >= 1.0 {
                    (now, 0, n as f32 / dt)
                } else {
                    (since, n, self.frames.2)
                };
            }
            Msg::ShotNext => {
                return iced::window::latest()
                    .and_then(iced::window::screenshot)
                    .map(Msg::Shot);
            }
            Msg::Shot(s) => {
                let dir = std::env::var("B4_SHOT").unwrap_or_default();
                let name = self.shots[self.shot_i].0;
                save_ppm(&format!("{dir}/{:02}-{name}.ppm", self.shot_i + 1), &s);
                self.shot_i += 1;
                if self.shot_i == self.shots.len() {
                    return iced::exit();
                }
                *self = App {
                    shots: std::mem::take(&mut self.shots),
                    shot_i: self.shot_i,
                    ..App::fresh()
                };
                self.pulse = false;
                (self.shots[self.shot_i].1)(self);
                return settle();
            }
        }
        Task::none()
    }

    fn open_peek(&mut self) {
        let all = fx::needs(&self.sessions);
        if all.is_empty() {
            self.ov = Ov::None;
            return;
        }
        self.ov = Ov::Peek;
        let i = all[self.peek.rem_euclid(all.len() as i32) as usize];
        self.sel = self.sessions[i].id;
    }

    fn key(&mut self, k: keyboard::Key, m: keyboard::Modifiers) {
        use keyboard::key::Named;
        use keyboard::Key;
        match k.as_ref() {
            Key::Named(Named::Escape) => self.ov = Ov::None,
            Key::Character(c) if m.control() && m.shift() && (c == "j" || c == "J") => {
                self.peek += if self.ov == Ov::Peek { 1 } else { 0 };
                self.open_peek();
            }
            Key::Character(c) if m.control() && m.shift() && (c == "k" || c == "K") => {
                self.peek -= 1;
                self.open_peek();
            }
            Key::Character("i") if m.control() => self.insp_term = !self.insp_term,
            Key::Character("t") if m.control() => self.screen = Screen::Terminal,
            Key::Character(c)
                if m.control() && c.len() == 1 && c.as_bytes()[0].is_ascii_digit() =>
            {
                let n = (c.as_bytes()[0] - b'0') as usize;
                let i = if n == 0 { 9 } else { n - 1 };
                if let Some(id) = self.flat().get(i) {
                    self.sel = id;
                }
            }
            Key::Character("?") => {
                self.ov = if self.ov == Ov::Keys {
                    Ov::None
                } else {
                    Ov::Keys
                }
            }
            Key::Named(Named::Space) if self.ov == Ov::None => {
                let all = fx::needs(&self.sessions);
                self.peek = all
                    .iter()
                    .position(|&i| self.sessions[i].id == self.sel)
                    .unwrap_or(0) as i32;
                self.open_peek();
            }
            _ => {}
        }
    }

    fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![iced::event::listen_with(|e, status, _| match (e, status) {
            (
                iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }),
                iced::event::Status::Ignored,
            ) => Some(Msg::Key(key, modifiers)),
            (iced::Event::Keyboard(keyboard::Event::ModifiersChanged(m)), _) => {
                Some(Msg::Ctrl(m.control() && !m.shift()))
            }
            _ => None,
        })];
        // the pulse and the progress bar need frames; only while something animates
        if self.pulse && (self.waiting() || self.screen == Screen::Terminal) {
            // 15 Hz is enough for a 1.6 s pulse; every frame (window::frames) costs ~14 % of a core
            if std::env::var("B4_PULSE").as_deref() == Ok("frames") {
                subs.push(iced::window::frames().map(Msg::Frame));
            } else {
                subs.push(
                    iced::time::every(std::time::Duration::from_millis(66))
                        .map(|_| Msg::Frame(Instant::now())),
                );
            }
        }
        Subscription::batch(subs)
    }

    fn view(&self) -> Element<'_, Msg> {
        let t0 = Instant::now();
        let v = self.view_inner();
        c::prof::add(&c::prof::VIEW_NS, &c::prof::VIEW_N, t0);
        v
    }

    fn view_inner(&self) -> Element<'_, Msg> {
        let main: El<'_> = match self.screen {
            Screen::Today => self.today(),
            Screen::Project => self.project(),
            Screen::Prs => self.prs(),
            Screen::Terminal => self.terminal(),
        };
        let mut main_col = column![];
        if self.sys == Sys::Offline {
            main_col = main_col.push(banner(self.phase));
        }
        let main_col = main_col.push(container(main).height(Length::Fill).clip(true));
        // the inspector belongs to the session list; in the terminal it is shown on Ctrl I
        let insp = (self.screen == Screen::Project && self.ptab == PTab::Sessions)
            || (self.screen == Screen::Terminal && self.insp_term);
        let mut body = row![self.rail(), container(main_col).width(Length::Fill)];
        if insp {
            body = body.push(self.inspector());
        }
        let app = column![self.header(), body.height(Length::Fill)];
        let mut layers =
            stack![container(app)
                .width(1440)
                .height(1000)
                .style(|_| container::Style {
                    background: Some(Background::Color(CANVAS)),
                    text_color: Some(FG),
                    ..Default::default()
                })];
        if let Some(o) = self.overlay() {
            layers = layers.push(container(o).width(1440).height(1000));
        }
        column![
            self.strip(),
            container(layers).width(1440).height(1000).clip(true)
        ]
        .into()
    }

    /// mockup strip: switches screens, overlays and system states (not part of the app)
    fn strip(&self) -> El<'_> {
        let b = |l: &'static str, on: bool, m: Msg| chip(l, None, on, m);
        let grp = |name: &'static str, items: Vec<El<'static>>| -> El<'static> {
            let mut r = row![t(name, T_META, FG_3)]
                .spacing(S1)
                .align_y(Alignment::Center);
            for i in items {
                r = r.push(i);
            }
            r.into()
        };
        let fps = if self.pulse && (self.waiting() || self.screen == Screen::Terminal) {
            format!("{:.0} fps", self.frames.2)
        } else {
            "idle".into()
        };
        let s = self.screen;
        container(
            row![
                semi("protoagent · B4 gallery", T_BODY, FG),
                grp(
                    "Screen",
                    vec![
                        b("Today", s == Screen::Today, Msg::Screen(Screen::Today)),
                        b(
                            "Project",
                            s == Screen::Project,
                            Msg::Screen(Screen::Project)
                        ),
                        b("PRs", s == Screen::Prs, Msg::Screen(Screen::Prs)),
                        b(
                            "Terminal",
                            s == Screen::Terminal,
                            Msg::Screen(Screen::Terminal)
                        ),
                    ]
                ),
                grp(
                    "Overlay",
                    vec![
                        b("None", self.ov == Ov::None, Msg::Ov(Ov::None)),
                        b("Queue", self.ov == Ov::Queue, Msg::Ov(Ov::Queue)),
                        b("Peek", self.ov == Ov::Peek, Msg::Ov(Ov::Peek)),
                        b("Keys", self.ov == Ov::Keys, Msg::Ov(Ov::Keys)),
                    ]
                ),
                grp(
                    "PRs",
                    vec![
                        b("10", self.prmode == 10, Msg::PrMode(10)),
                        b("47", self.prmode == 47, Msg::PrMode(47))
                    ]
                ),
                grp(
                    "System",
                    vec![
                        b("ok", self.sys == Sys::Ok, Msg::Sys(Sys::Ok)),
                        b(
                            "daemon offline",
                            self.sys == Sys::Offline,
                            Msg::Sys(Sys::Offline)
                        ),
                        b(
                            "GitHub loading",
                            self.sys == Sys::GhLoad,
                            Msg::Sys(Sys::GhLoad)
                        ),
                        b(
                            "GitHub down",
                            self.sys == Sys::GhDown,
                            Msg::Sys(Sys::GhDown)
                        ),
                    ]
                ),
                grp(
                    "App tick",
                    vec![
                        b("on", self.pulse, Msg::Pulse(true)),
                        b("off", !self.pulse, Msg::Pulse(false))
                    ]
                ),
                space::horizontal(),
                t(fps, T_META, FG_3).font(MONO)
            ]
            .spacing(S4)
            .align_y(Alignment::Center),
        )
        .padding([S2, S3])
        .height(40)
        .width(1440)
        .style(|_| container::Style {
            background: Some(Background::Color(PAGE)),
            ..Default::default()
        })
        .into()
    }
}

fn settle() -> Task<Msg> {
    Task::perform(
        async { tokio::time::sleep(std::time::Duration::from_millis(400)).await },
        |_| Msg::ShotNext,
    )
}

/// RGBA screenshot → PPM (P6), as the app's own `save_ppm`; convert to PNG outside
fn save_ppm(path: &str, s: &iced::window::Screenshot) {
    let (w, h) = (s.size.width as usize, s.size.height as usize);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in s.rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&px[..3]);
    }
    let _ = std::fs::write(path, out);
}

/// every state the mockup strip can show, the same list as the mockup screenshots
fn shot_plan() -> Vec<Shot> {
    vec![
        ("today", |a| a.screen = Screen::Today),
        ("project", |_| {}),
        ("project-ctrl", |a| a.ctrl = true),
        ("project-47", |a| a.prmode = 47),
        ("project-ready", |a| a.sel = "wp"),
        ("project-error", |a| {
            a.sel = "ssh";
        }),
        ("project-audit", |a| a.sel = "au"),
        ("roles", |a| a.ptab = PTab::Roles),
        ("history", |a| a.ptab = PTab::History),
        ("prs", |a| a.screen = Screen::Prs),
        ("prs-47", |a| {
            a.screen = Screen::Prs;
            a.prmode = 47;
        }),
        ("terminal", |a| a.screen = Screen::Terminal),
        ("terminal-inspector", |a| {
            a.screen = Screen::Terminal;
            a.insp_term = true;
        }),
        ("queue", |a| a.ov = Ov::Queue),
        ("peek-wait", |a| {
            a.peek = 0;
            a.open_peek();
        }),
        ("peek-error", |a| {
            a.peek = 3;
            a.open_peek();
        }),
        ("peek-ready", |a| {
            a.peek = 4;
            a.open_peek();
        }),
        ("keys", |a| a.ov = Ov::Keys),
        ("offline", |a| a.sys = Sys::Offline),
        ("gh-loading", |a| a.sys = Sys::GhLoad),
        ("gh-down", |a| a.sys = Sys::GhDown),
        ("project-collapsed", |a| {
            a.closed.insert("meta");
            a.closed.insert("general");
        }),
    ]
}

fn main() -> iced::Result {
    if std::env::var_os("B4_PROF").is_some() {
        std::thread::spawn(|| {
            use c::prof::*;
            use std::sync::atomic::Ordering::Relaxed;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let (vn, vt, cn, ct, dn) = (
                    VIEW_N.swap(0, Relaxed),
                    VIEW_NS.swap(0, Relaxed),
                    CUT_N.swap(0, Relaxed),
                    CUT_NS.swap(0, Relaxed),
                    DRAW_N.swap(0, Relaxed),
                );
                eprintln!(
                    "per s: view {:.0}× {:.2} ms each, of it cut {:.0}× ({:.2} ms per view) | mark draws {:.0}",
                    vn as f64 / 2.0,
                    vt as f64 / vn.max(1) as f64 / 1e6,
                    cn as f64 / 2.0,
                    ct as f64 / vn.max(1) as f64 / 1e6,
                    dn as f64 / 2.0
                );
            }
        });
    }
    use protoagent_ui_lib::theme;
    iced::application(App::new, App::update, App::view)
        .title("protoagent · B4 gallery")
        .theme(|_: &App| iced::Theme::Dark)
        .font(theme::FONT_REGULAR)
        .font(theme::FONT_BOLD)
        .font(theme::FONTS_SANS[0])
        .font(theme::FONTS_SANS[2])
        .default_font(SANS)
        .subscription(App::subscription)
        .window(iced::window::Settings {
            size: iced::Size::new(1440.0, 1040.0),
            resizable: false,
            ..Default::default()
        })
        .run()
}
