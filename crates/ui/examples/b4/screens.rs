//! B4 screens built from the components: header, rail, Today, project, PRs, terminal,
//! inspector and the overlays. Layout numbers follow b4.html.

use crate::fx::{self, PrSt, Session, St, ORDER};
use crate::{App, El, Msg, Ov, PTab, PrF, Screen, Sys};
use iced::widget::{column, container, mouse_area, opaque, row, space, stack, text, text_input};
use iced::{Alignment, Background, Color, Length, Padding};
use protoagent_ui_lib::components::*;
use protoagent_ui_lib::theme::*;

impl App {
    pub fn cx(&self, s: &Session) -> RowCtx<'_, Msg> {
        RowCtx {
            on: s.id == self.sel,
            num: self
                .flat()
                .iter()
                .position(|x| *x == s.id)
                .filter(|&i| i < 10),
            show_num: self.ctrl,
            right: None,
            project: self.proj(s.pid).name,
            press: Msg::Select(s.id),
            action: match s.st {
                St::Waiting | St::Ready => Msg::PeekAt(s.id),
                _ => Msg::Noop,
            },
            terminal: Msg::Terminal(s.id),
        }
    }

    // ── header ──

    pub fn header(&self) -> El<'_> {
        let need = fx::needs(&self.sessions);
        let tally: Vec<(St, usize)> = [St::Waiting, St::Error, St::Ready]
            .into_iter()
            .map(|k| {
                (
                    k,
                    need.iter().filter(|&&i| self.sessions[i].st == k).count(),
                )
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        let mut attn = row![].spacing(SP3).align_y(Alignment::Center);
        if tally.is_empty() {
            attn = attn.push(t("Nothing needs you", T_BODY, FG_2));
        }
        for (k, n) in &tally {
            attn = attn.push(
                row![
                    state_mark(*k),
                    semi(format!("{n} {}", k.label()), T_BODY, FG)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        attn = attn.push(kbd(fx::key_of("Next that needs you")));
        let attn = iced::widget::button(
            container(attn)
                .height(Length::Fill)
                .align_y(Alignment::Center),
        )
        .height(H_CTL)
        .padding(Padding {
            left: SP3,
            right: SP2,
            ..Padding::ZERO
        })
        .style(|_, s| iced::widget::button::Style {
            background: Some(Background::Color(RAISED)),
            border: edge(
                if matches!(s, iced::widget::button::Status::Hovered) {
                    DECOR
                } else {
                    LINE_2
                },
                R_M,
            ),
            ..Default::default()
        })
        .on_press(Msg::Ov(Ov::Queue));
        let daemon: El<'_> = if self.sys == Sys::Offline {
            row![state_mark(St::Error), t("daemon stopped", T_META, FG_2)]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .into()
        } else {
            row![mark(MarkKind::Ok), t("daemon · 36 MB", T_META, FG_2)]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .into()
        };
        let brand = row![
            container(semi("p", T_META, CANVAS).font(MONO_SEMI))
                .center(20)
                .style(|_| surface(FG, FG, R_S)),
            semi("protoagent", T_BODY, FG)
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .width(232);
        let search = boxed(
            row![
                t("⌕  Search sessions, projects, commands", T_BODY, FG_3),
                space::horizontal(),
                kbd("Ctrl P")
            ]
            .align_y(Alignment::Center),
            Color::TRANSPARENT,
            LINE,
            R_M,
        )
        .padding(Padding {
            left: SP3,
            right: SP2,
            ..Padding::ZERO
        })
        .height(H_CTL)
        .align_y(Alignment::Center)
        .width(400);
        let bar = row![
            brand,
            search,
            space::horizontal(),
            attn,
            container(daemon).padding([0.0, SP2]),
            btn("+ New session", Kind::Primary, false, None, Msg::Noop),
            btn("?", Kind::Quiet, false, None, Msg::Ov(Ov::Keys))
        ]
        .spacing(SP2)
        .align_y(Alignment::Center)
        .padding(Padding {
            left: SP4,
            right: SP3,
            ..Padding::ZERO
        })
        .height(48);
        column![bar, hline()].into()
    }

    // ── rail ──

    pub fn rail(&self) -> El<'_> {
        let mut tree = column![].spacing(SP2);
        let sel_pid = self.selected().pid;
        for p in self.order() {
            let ss: Vec<&Session> = self.sessions.iter().filter(|s| s.pid == p.id).collect();
            let open = !self.closed.contains(p.id);
            let mut nm: Vec<&&Session> = ss.iter().filter(|s| fx::needs_me(s)).collect();
            nm.sort_by_key(|s| s.st);
            let badge: El<'_> = match nm.first() {
                Some(top) => row![state_mark(top.st), semi(nm.len().to_string(), T_META, FG)]
                    .spacing(6)
                    .align_y(Alignment::Center)
                    .into(),
                None if !open && !ss.is_empty() => t(ss.len().to_string(), T_META, FG_3).into(),
                None => space::horizontal().width(0).into(),
            };
            let name = if p.pinned {
                format!("★ {}", p.name)
            } else {
                p.name.to_string()
            };
            let head = row![
                container(t(if open { "▼" } else { "▶" }, 9.0, FG_3)).center_x(12),
                fit(
                    name,
                    T_BODY,
                    if sel_pid == p.id { FG } else { FG_2 },
                    SANS_SEMI
                ),
                badge
            ]
            .spacing(SP2)
            .align_y(Alignment::Center)
            .padding(Padding {
                left: SP1,
                right: SP2,
                ..Padding::ZERO
            })
            .height(H_ROW_C);
            let mut g = column![area(head, false, Msg::Toggle(p.id)).width(Length::Fill)];
            if open {
                for s in ss {
                    g = g.push(session_row(&s.view(), Var::Compact, self.cx(s)));
                }
            }
            tree = tree.push(g);
        }
        let run = self.sessions.iter().filter(|s| s.st == St::Running).count();
        let head = row![
            label("Workspace"),
            space::horizontal(),
            btn("⊟", Kind::Quiet, true, None, Msg::Noop),
            btn("+", Kind::Quiet, true, None, Msg::Noop)
        ]
        .align_y(Alignment::Center)
        .padding(Padding {
            top: SP3,
            right: SP3,
            bottom: SP1,
            left: SP4,
        });
        let foot = row![
            t(format!("{run} running"), T_META, FG_3),
            space::horizontal(),
            kbd("Alt ↑↓"),
            kbd("Ctrl 1–0")
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .padding([SP2, SP4]);
        let tree = container(tree)
            .padding(Padding {
                left: SP2,
                right: SP2,
                bottom: SP2,
                ..Padding::ZERO
            })
            .height(Length::Fill);
        let body = column![head, tree, hline(), foot];
        let faded = self.sys == Sys::Offline;
        row![
            container(body)
                .width(263)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    text_color: faded.then_some(FG_3),
                    ..Default::default()
                }),
            vline()
        ]
        .into()
    }

    // ── pages ──

    fn page_title<'a>(&self, title: &str, sub: El<'a>, right: El<'a>) -> El<'a> {
        row![
            semi(title.to_string(), T_PAGE, FG),
            sub,
            space::horizontal(),
            right
        ]
        .spacing(SP3)
        .align_y(Alignment::Center)
        .into()
    }

    pub fn today(&self) -> El<'_> {
        let need = fx::needs(&self.sessions);
        let projects: std::collections::BTreeSet<_> =
            need.iter().map(|&i| self.sessions[i].pid).collect();
        let sub = if need.is_empty() {
            "Nothing needs you".to_string()
        } else {
            format!("{} need you across {} projects", need.len(), projects.len())
        };
        let rows: Vec<El<'_>> = need
            .iter()
            .map(|&i| {
                let s = &self.sessions[i];
                session_row(
                    &s.view(),
                    Var::Queue,
                    RowCtx {
                        on: false,
                        press: Msg::PeekAt(s.id),
                        ..self.cx(s)
                    },
                )
            })
            .collect();
        let need_list = if rows.is_empty() {
            state_block(Block::Empty {
                title: "Nothing needs you".into(),
                why: "Agents that ask, fail or finish show up here.".into(),
                action: None,
            })
        } else {
            boxed_list(rows)
        };
        let mut for_me: Vec<fx::Pr> = self
            .sessions
            .iter()
            .flat_map(|s| fx::prs_of(s, self.prmode))
            .filter(|p| p.state().action().is_some() && p.state() != PrSt::Draft)
            .collect();
        for_me.sort_by_key(|p| ORDER.iter().position(|o| *o == p.state()));
        for_me.truncate(5);
        let prs = gh_box(
            None,
            for_me
                .iter()
                .map(|p| {
                    pr_row(
                        &p.view(),
                        PrOpt {
                            diff: true,
                            ..Default::default()
                        },
                        Msg::Noop,
                        Msg::Noop,
                    )
                })
                .collect(),
        );
        let left = column![
            lhead(format!("Needs you · {}", need.len()), None),
            need_list,
            lhead("Pull requests for you".into(), None),
            prs
        ]
        .spacing(SP2)
        .width(Length::Fill);
        let proj_rows: Vec<El<'_>> = self
            .order()
            .into_iter()
            .map(|p| {
                let ss: Vec<&Session> = self.sessions.iter().filter(|s| s.pid == p.id).collect();
                let mut marks = row![].spacing(SP2).align_y(Alignment::Center);
                let mut any = false;
                for k in [St::Waiting, St::Error, St::Ready, St::Running] {
                    let n = ss.iter().filter(|s| s.st == k).count();
                    if n > 0 {
                        any = true;
                        marks = marks.push(
                            row![state_mark(k), t(n.to_string(), T_META, FG_2)]
                                .spacing(6)
                                .align_y(Alignment::Center),
                        );
                    }
                }
                if !any {
                    marks = marks.push(t("no sessions", T_META, FG_3));
                }
                list_row(
                    t(if p.pinned { "★" } else { "☆" }, T_BODY, FG_2).into(),
                    fit(p.name, T_BODY, FG, SANS_SEMI),
                    Some(fit(p.path, T_META, FG_3, MONO)),
                    row![marks, btn("Open", Kind::Normal, true, None, Msg::Noop)]
                        .spacing(SP3)
                        .align_y(Alignment::Center)
                        .into(),
                    Msg::Noop,
                )
            })
            .collect();
        let right = column![lhead("Projects".into(), None), boxed_list(proj_rows)]
            .spacing(SP2)
            .width(360);
        column![
            self.page_title(
                "Today",
                t(sub, T_BODY, FG_3).into(),
                btn("Add project", Kind::Normal, false, None, Msg::Noop).into()
            ),
            row![left, right].spacing(SP5)
        ]
        .spacing(SP4)
        .padding(SP5)
        .into()
    }

    pub fn project(&self) -> El<'_> {
        let p = self.proj(self.selected().pid);
        let ss: Vec<&Session> = self.sessions.iter().filter(|s| s.pid == p.id).collect();
        let tabs = column![
            row![
                tab(
                    "Sessions",
                    Some(ss.len()),
                    self.ptab == PTab::Sessions,
                    Msg::PTab(PTab::Sessions)
                ),
                tab(
                    "Roles",
                    Some(fx::ROLES.len()),
                    self.ptab == PTab::Roles,
                    Msg::PTab(PTab::Roles)
                ),
                tab(
                    "History",
                    Some(fx::HIST.len()),
                    self.ptab == PTab::History,
                    Msg::PTab(PTab::History)
                )
            ]
            .spacing(SP1),
            hline()
        ];
        let body: El<'_> = match self.ptab {
            PTab::Sessions => {
                let lsum = row![pill("⚠ bypass", true), pill("worktree", false)].spacing(SP1);
                let select = boxed(
                    row![
                        t("claude", T_BODY, FG),
                        space::horizontal(),
                        t("▾", T_META, FG_3)
                    ]
                    .align_y(Alignment::Center),
                    CANVAS,
                    LINE_2,
                    R_M,
                )
                .padding([0.0, SP3])
                .height(H_CTL)
                .width(132)
                .align_y(Alignment::Center);
                let newbar = boxed(
                    row![
                        t("New session", T_BODY, FG_2),
                        select,
                        icon_btn(GEAR, Kind::Normal, Msg::Noop),
                        lsum,
                        space::horizontal(),
                        btn("Start", Kind::Primary, false, None, Msg::Noop)
                    ]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
                    RAISED,
                    LINE,
                    R_L,
                )
                .padding(Padding {
                    top: SP2,
                    right: SP2,
                    bottom: SP2,
                    left: SP3,
                });
                let th = row![
                    space::horizontal().width(8),
                    label("Session").width(Length::Fill),
                    label("Agent · branch").width(150),
                    label("CPU · RAM").width(96),
                    space::horizontal().width(116)
                ]
                .spacing(SP3)
                .padding([SP1, SP3]);
                let mut tbl = column![th].spacing(2);
                for s in &ss {
                    tbl = tbl.push(session_row(&s.view(), Var::Standard, self.cx(s)));
                }
                let faded = self.sys == Sys::Offline;
                let table = container(
                    boxed(tbl, CANVAS, LINE, R_L)
                        .padding(SP1)
                        .width(Length::Fill),
                )
                .style(move |_| container::Style {
                    text_color: faded.then_some(FG_3),
                    ..Default::default()
                });
                let recent: Vec<El<'_>> = fx::HIST.iter().take(4).map(hist_row).collect();
                column![
                    newbar,
                    table,
                    column![
                        lhead("Recent".into(), Some(t("All history", T_META, FG).into())),
                        column(recent).spacing(2)
                    ]
                ]
                .spacing(SP4)
                .into()
            }
            PTab::Roles => {
                let rows: Vec<El<'_>> = fx::ROLES
                    .iter()
                    .map(|(name, agent, prompt, star, sid)| {
                        let live = sid.and_then(|id| self.sessions.iter().find(|s| s.id == id));
                        let state: El<'_> = match live {
                            Some(s) => row![state_mark(s.st), state_word(s.st)]
                                .spacing(6)
                                .align_y(Alignment::Center)
                                .into(),
                            None => t("ran yesterday", T_META, FG_3).into(),
                        };
                        list_row_w(
                            48.0,
                            row![t(if *star { "★" } else { "☆" }, T_BODY, FG_2), ag(agent)]
                                .spacing(SP2)
                                .align_y(Alignment::Center)
                                .into(),
                            fit(*name, T_BODY, FG, SANS),
                            Some(fit(*prompt, T_META, FG_3, SANS)),
                            row![
                                container(state).width(120),
                                btn(
                                    if live.is_some() { "→" } else { "▶" },
                                    Kind::Quiet,
                                    true,
                                    None,
                                    Msg::Noop
                                )
                            ]
                            .align_y(Alignment::Center)
                            .into(),
                            Msg::Noop,
                        )
                    })
                    .collect();
                column![
                    row![
                        boxed(
                            t("Search roles by name or prompt", T_BODY, FG_3),
                            CANVAS,
                            LINE_2,
                            R_M
                        )
                        .padding([0.0, SP3])
                        .height(H_CTL)
                        .width(260)
                        .align_y(Alignment::Center),
                        t("running first, then ★", T_META, FG_3),
                        space::horizontal(),
                        btn("+ New role", Kind::Primary, false, None, Msg::Noop)
                    ]
                    .spacing(SP3)
                    .align_y(Alignment::Center),
                    column(rows).spacing(2)
                ]
                .spacing(SP3)
                .into()
            }
            PTab::History => column(fx::HIST.iter().map(hist_row)).spacing(2).into(),
        };
        column![
            self.page_title(
                p.name,
                id(p.path, FG_3).into(),
                btn("Open folder", Kind::Quiet, false, None, Msg::Noop).into()
            ),
            tabs,
            body
        ]
        .spacing(SP4)
        .padding(SP5)
        .into()
    }

    pub fn prs(&self) -> El<'_> {
        let s = self.selected();
        let list = fx::prs_of(s, self.prmode);
        let open = list.iter().filter(|p| p.s != PrSt::Merged).count();
        let merged = list.len() - open;
        let test = |p: &fx::Pr, f: PrF| match f {
            PrF::All => true,
            PrF::Open => p.s != PrSt::Merged,
            PrF::Is(k) => p.state() == k,
        };
        let mut chips = row![].spacing(SP1);
        let mut filters = vec![(PrF::All, "All".to_string()), (PrF::Open, "Open".into())];
        filters.extend(
            ORDER
                .iter()
                .chain([PrSt::Merged].iter())
                .map(|k| (PrF::Is(*k), k.label().to_string())),
        );
        for (f, l) in filters {
            let n = list.iter().filter(|p| test(p, f)).count();
            if matches!(f, PrF::Is(_)) && n == 0 {
                continue;
            }
            chips = chips.push(chip(&l, Some(n), self.pf == f, Msg::Pf(f)));
        }
        let mut rows: Vec<&fx::Pr> = list.iter().filter(|p| test(p, self.pf)).collect();
        rows.sort_by_key(|p| {
            (
                ORDER.iter().position(|o| *o == p.state()).unwrap_or(9),
                std::cmp::Reverse(p.n),
            )
        });
        let hdr = |icon: &'static str, n: usize, l: &str, on: bool, f: PrF| -> El<'_> {
            let c = if on { FG } else { FG_3 };
            area(
                row![oi(icon, c, 16.0), semi(format!("{n} {l}"), T_BODY, c)]
                    .spacing(6)
                    .align_y(Alignment::Center),
                false,
                Msg::Pf(f),
            )
            .into()
        };
        let head = row![
            hdr(
                "pr",
                open,
                "Open",
                self.pf != PrF::Is(PrSt::Merged),
                PrF::Open
            ),
            hdr(
                "merged",
                merged,
                "Merged",
                self.pf == PrF::Is(PrSt::Merged),
                PrF::Is(PrSt::Merged)
            )
        ]
        .spacing(SP4);
        let body: Vec<El<'_>> = rows
            .iter()
            .map(|p| {
                pr_row(
                    &p.view(),
                    PrOpt {
                        diff: true,
                        kbd: true,
                        ..Default::default()
                    },
                    Msg::Noop,
                    Msg::Noop,
                )
            })
            .collect();
        let hints = row(["Merge", "Review", "Send CI log to agent", "Open"].map(hint)).spacing(SP4);
        column![
            row![
                btn(
                    "← Back",
                    Kind::Quiet,
                    false,
                    None,
                    Msg::Screen(Screen::Project)
                ),
                semi("Pull requests", T_PAGE, FG),
                t(s.name, T_BODY, FG_3)
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
            row![
                chips,
                boxed(
                    t("Filter by title or #number", T_BODY, FG_3),
                    CANVAS,
                    LINE_2,
                    R_M
                )
                .padding([0.0, SP3])
                .height(H_CTL)
                .width(260)
                .align_y(Alignment::Center)
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
            scroll(gh_box(Some(head.into()), body)),
            hints
        ]
        .spacing(SP4)
        .padding(SP5)
        .into()
    }

    pub fn terminal(&self) -> El<'_> {
        let tab = |id: &str, on: bool| -> El<'_> {
            let s = self.by_id(id);
            let c = row![
                state_mark(s.st),
                fit(s.name, T_BODY, if on { FG } else { FG_2 }, SANS)
            ]
            .spacing(SP2)
            .align_y(Alignment::Center);
            container(c)
                .padding([0.0, SP3])
                .height(H_CTL)
                .width(240)
                .align_y(Alignment::Center)
                .style(move |_| {
                    surface(
                        if on { RAISED } else { Color::TRANSPARENT },
                        Color::TRANSPARENT,
                        R_M,
                    )
                })
                .into()
        };
        let tabs = row![
            tab("cc", true),
            tab("wp", false),
            tab("ssh", false),
            space::horizontal(),
            btn(
                if self.insp_term {
                    "Hide inspector"
                } else {
                    "Inspector"
                },
                Kind::Quiet,
                true,
                Some("Ctrl I"),
                Msg::Insp
            )
        ]
        .spacing(SP1)
        .align_y(Alignment::Center)
        .padding([0.0, SP2])
        .height(40);
        let pane = |id: &str, focus: bool, progress: bool| -> El<'_> {
            let s = self.by_id(id);
            let res = t(
                format!("CPU {} · RAM {}", cpu_label(s.view().cpu), s.ram),
                T_META,
                FG_3,
            );
            let head = container(session_row(
                &s.view(),
                Var::Header,
                RowCtx {
                    right: Some(res.into()),
                    ..self.cx(s)
                },
            ))
            .padding([0.0, SP3])
            .height(44)
            .clip(true)
            .style(|_| container::Style {
                background: Some(Background::Color(CANVAS)),
                ..Default::default()
            });
            let mut col = column![head, hline()];
            if progress {
                // running: a still 2 px RUN line under the header (SYSTEM.md § 9: no endless
                // animation; any redraw in iced repaints the whole window)
                col = col.push(
                    container(space::horizontal())
                        .width(Length::Fill)
                        .height(2)
                        .style(|_| surface(RUN, RUN, 0.0)),
                );
            }
            col = col.push(
                container(term_text(s.term, T_BODY, 19.0))
                    .padding(SP3)
                    .height(Length::Fill)
                    .clip(true),
            );
            boxed(col, TERM_BG, if focus { FG_3 } else { LINE }, R_L)
                .clip(true)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };
        column![
            tabs,
            hline(),
            row![pane("cc", true, false), pane("rc", false, true)]
                .spacing(SP2)
                .padding(SP2)
                .height(Length::Fill)
        ]
        .into()
    }

    // ── inspector ──

    pub fn inspector(&self) -> El<'_> {
        let s = self.selected();
        let head = container(session_row(
            &s.view(),
            Var::Header,
            RowCtx {
                right: Some(ag(s.agent)),
                ..self.cx(s)
            },
        ))
        .padding([SP2, SP4]);
        let list = fx::prs_of(s, self.prmode);
        let count = if s.audit { 6 + 28 + 1 } else { list.len() + 1 };
        let tabs = column![
            row![
                tab("Artifacts", Some(count), true, Msg::Noop),
                tab("Resources", None, false, Msg::Noop),
                tab("Events", Some(12), false, Msg::Noop)
            ]
            .spacing(SP1)
            .padding([0.0, SP3]),
            hline()
        ];
        let mut pane = column![].spacing(SP2);
        if s.audit {
            pane = pane.push(
                row![
                    chip("All", Some(35), true, Msg::Noop),
                    chip("Reviewed", Some(6), false, Msg::Noop),
                    chip("Viewed", Some(28), false, Msg::Noop)
                ]
                .spacing(SP1),
            );
            pane = pane.push(self.audit());
        } else {
            pane = pane.push(
                row![
                    chip("All", Some(list.len() + 1), true, Msg::Noop),
                    chip("Pull requests", Some(list.len()), false, Msg::Noop),
                    chip("Links", Some(1), false, Msg::Noop)
                ]
                .spacing(SP1),
            );
            if s.st == St::Error {
                pane = pane.push(state_block(Block::Error {
                    title: s.why.into(),
                    lines: term_lines(s.term),
                    restart: Msg::Noop,
                    terminal: Msg::Noop,
                    fork: Some(Msg::Noop),
                }));
            }
            pane = pane.push(self.pr_area(&list));
        }
        pane = pane.push(list_row(
            t("↗", T_BODY, FG_2).into(),
            t("claude.ai", T_BODY, FG).into(),
            Some(fit(
                "/code/session_01DbXtiJr8CHHyX4GC9nWyyR",
                T_META,
                FG_3,
                MONO,
            )),
            space::horizontal().width(0).into(),
            Msg::Noop,
        ));
        row![
            vline(),
            column![head, hline(), tabs, scroll(container(pane).padding(SP3))].width(343)
        ]
        .into()
    }

    fn pr_area(&self, list: &[fx::Pr]) -> El<'_> {
        if list.is_empty() {
            return state_block(Block::Empty {
                title: "No pull requests yet".into(),
                why: "They show up here when the agent opens one.".into(),
                action: None,
            });
        }
        match self.sys {
            Sys::GhLoad => {
                return state_block(Block::Loading {
                    title: "Loading pull requests…".into(),
                })
            }
            Sys::GhDown => {
                return state_block(Block::Empty {
                    title: "GitHub is unreachable".into(),
                    why: "PR state is from 12 minutes ago.".into(),
                    action: Some(("Retry", Msg::Noop)),
                })
            }
            _ => {}
        }
        let by = |k: PrSt| list.iter().filter(|p| p.state() == k).collect::<Vec<_>>();
        let merged = by(PrSt::Merged);
        let parts: Vec<(PrSt, usize)> = [PrSt::Merged]
            .iter()
            .chain(ORDER.iter())
            .map(|k| (*k, by(*k).len()))
            .filter(|(_, n)| *n > 0)
            .collect();
        let seg = |k: PrSt, portion: u16| -> El<'_> {
            let c = pb_color(k);
            container(space::horizontal())
                .width(Length::FillPortion(portion))
                .height(8)
                // iced has no hatching: changes-requested is an outlined segment instead
                .style(move |_| {
                    if k == PrSt::ChangesRequested {
                        surface(Color { a: 0.35, ..c }, c, 2.0)
                    } else {
                        surface(c, c, 2.0)
                    }
                })
                .into()
        };
        let bar: El<'_> = if list.len() <= 24 {
            row(list.iter().map(|p| seg(p.state(), 1)))
                .spacing(2)
                .into()
        } else {
            row(parts.iter().map(|(k, n)| seg(*k, *n as u16)))
                .spacing(2)
                .into()
        };
        let legend = iced::widget::row(parts.iter().map(|(k, n)| {
            row![
                container(space::horizontal()).width(8).height(8).style({
                    let c = pb_color(*k);
                    move |_| surface(c, c, 2.0)
                }),
                t(format!("{n} {}", first_lower(k.label())), T_META, FG_2)
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        }))
        .spacing(SP3)
        .wrap();
        let mut todo: Vec<El<'_>> = vec![];
        for p in by(PrSt::CiFailing) {
            todo.push(todo_line(format!("#{}", p.n), "CI failing → send log", "L"));
        }
        for p in by(PrSt::ChangesRequested) {
            todo.push(todo_line(
                format!("#{}", p.n),
                &format!("changes requested by {}", p.who),
                "Enter",
            ));
        }
        let ok = by(PrSt::Approved);
        if !ok.is_empty() {
            todo.push(todo_line(
                ok.iter()
                    .map(|p| format!("#{}", p.n))
                    .collect::<Vec<_>>()
                    .join(", "),
                "approved → merge",
                "M",
            ));
        }
        let more = todo.len().saturating_sub(3);
        let mut card = column![
            row![
                semi(format!("{} pull requests", list.len()), T_TITLE, FG),
                t(
                    format!(
                        "{} merged · {} open",
                        merged.len(),
                        list.len() - merged.len()
                    ),
                    T_BODY,
                    FG_3
                )
            ]
            .spacing(SP2)
            .align_y(Alignment::End),
            bar,
            legend
        ]
        .spacing(SP3);
        if !todo.is_empty() {
            let mut next = column![label("Needs action")].spacing(SP1);
            for l in todo.into_iter().take(3) {
                next = next.push(l);
            }
            if more > 0 {
                next = next.push(t(format!("{more} more"), T_META, FG));
            }
            card = card.push(hline()).push(next);
        }
        if list.len() > 12 {
            card = card.push(btn(
                &format!("All {} pull requests", list.len()),
                Kind::Normal,
                true,
                None,
                Msg::Screen(Screen::Prs),
            ));
        }
        let mut col = column![boxed(card, RAISED, LINE, R_L)
            .padding(SP3)
            .width(Length::Fill)]
        .spacing(SP2);
        for k in ORDER {
            let g = by(k);
            if g.is_empty() {
                continue;
            }
            let open = self.expanded.contains(&k);
            col = col.push(lhead(
                k.label().into(),
                Some(t(g.len().to_string(), T_META, FG_3).into()),
            ));
            let shown: Vec<El<'_>> = g
                .iter()
                .take(if open { usize::MAX } else { 3 })
                .map(|p| {
                    pr_row(
                        &p.view(),
                        PrOpt {
                            narrow: true,
                            ..Default::default()
                        },
                        Msg::Noop,
                        Msg::Noop,
                    )
                })
                .collect();
            col = col.push(gh_box(None, shown));
            if g.len() > 3 {
                col = col.push(area(
                    t(
                        if open {
                            "Show less".to_string()
                        } else {
                            format!("Show all {}", g.len())
                        },
                        T_META,
                        FG,
                    ),
                    false,
                    Msg::Expand(k),
                ));
            }
        }
        if !merged.is_empty() {
            let tail: Vec<String> = merged
                .iter()
                .rev()
                .take(3)
                .rev()
                .map(|p| format!("#{}", p.n))
                .collect();
            let r = row![
                oi("merged", GH_MERGED, 16.0),
                column![
                    semi(format!("{} merged", merged.len()), T_BODY, FG),
                    t(
                        tail.join(" ") + if merged.len() > 3 { " …" } else { "" },
                        T_META,
                        FG_3
                    )
                ]
                .spacing(2)
                .width(Length::Fill),
                t("›", T_BODY, FG_3)
            ]
            .spacing(SP2)
            .padding([SP2, SP3]);
            col = col.push(gh_box(
                None,
                vec![area(r, false, Msg::Screen(Screen::Prs))
                    .width(Length::Fill)
                    .into()],
            ));
        }
        col.into()
    }

    fn audit(&self) -> El<'_> {
        let rv = fx::reviewed();
        let c = |v: u8| rv.iter().filter(|r| r.verdict == v).count();
        let verdict = |v: u8| -> (&'static str, Color, &'static str) {
            match v {
                0 => ("check", GH_OPEN, "You approved"),
                1 => ("diff", GH_CLOSED, "You requested changes"),
                _ => ("comment", FG_3, "You commented"),
            }
        };
        let again: Vec<&fx::Reviewed> = rv.iter().filter(|r| r.pushed).collect();
        let mut card = column![
            row![
                semi("Reviewer session", T_TITLE, FG),
                t("no PRs authored here", T_BODY, FG_3)
            ]
            .spacing(SP2)
            .align_y(Alignment::End),
            row![
                row![
                    oi("check", GH_OPEN, 12.0),
                    t(format!("{} approved", c(0)), T_META, GH_OPEN)
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
                row![
                    oi("diff", GH_CLOSED, 12.0),
                    t(format!("{} changes requested", c(1)), T_META, GH_CLOSED)
                ]
                .spacing(SP1)
                .align_y(Alignment::Center),
                row![
                    oi("comment", FG_2, 12.0),
                    t(format!("{} commented", c(2)), T_META, FG_2)
                ]
                .spacing(SP1)
                .align_y(Alignment::Center)
            ]
            .spacing(SP3)
        ]
        .spacing(SP3);
        if !again.is_empty() {
            let mut next = column![label("Re-review")].spacing(SP1);
            for r in again {
                next = next.push(
                    row![
                        semi(format!("{}#{}", r.repo, r.n), T_META, FG),
                        t(
                            format!("{} pushed after the review", r.author),
                            T_META,
                            FG_2
                        )
                    ]
                    .spacing(SP1),
                );
            }
            card = card.push(hline()).push(next);
        }
        let rows: Vec<El<'_>> = rv
            .iter()
            .map(|r| {
                let (ic, col, tx) = verdict(r.verdict);
                let meta = row![
                    oi(ic, col, 12.0),
                    t(tx, T_META, col),
                    t(format!("{} ago ·", r.age), T_META, FG_3),
                    t(format!("{}#{}", r.repo, r.n), T_META, FG_2),
                    t(format!("by {}", r.author), T_META, FG_3).wrapping(text::Wrapping::None)
                ]
                .spacing(SP1)
                .align_y(Alignment::Center);
                let mut right = row![];
                if r.pushed {
                    right = right.push(t("New commits", T_META, GH_PENDING));
                }
                row![
                    if r.merged {
                        oi("merged", GH_MERGED, 16.0)
                    } else {
                        oi("pr", GH_OPEN, 16.0)
                    },
                    column![
                        fit(r.title, T_BODY, FG, SANS_SEMI),
                        container(meta).clip(true)
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    right
                ]
                .spacing(SP2)
                .padding([SP2, SP3])
                .into()
            })
            .collect();
        column![
            boxed(card, RAISED, LINE, R_L)
                .padding(SP3)
                .width(Length::Fill),
            lhead(
                "Reviewed".into(),
                Some(t(rv.len().to_string(), T_META, FG_3).into())
            ),
            gh_box(None, rows),
            lhead("Viewed".into(), Some(t("28", T_META, FG_3).into()))
        ]
        .spacing(SP2)
        .into()
    }

    // ── overlays ──

    pub fn overlay(&self) -> Option<El<'_>> {
        let (panel, top, width, right): (El<'_>, f32, f32, Option<f32>) = match self.ov {
            Ov::None => return None,
            Ov::Queue => (self.queue(), 44.0, 460.0, Some(220.0)),
            Ov::Peek => (self.peek()?, 88.0, 800.0, None),
            Ov::Keys => (self.keys(), 120.0, 640.0, None),
        };
        let panel = container(panel).width(width).style(|_| container::Style {
            background: Some(Background::Color(OVERLAY)),
            border: edge(LINE_2, R_L),
            shadow: iced::Shadow {
                color: Color {
                    a: 0.55,
                    ..Color::BLACK
                },
                offset: iced::Vector::new(0.0, 16.0),
                blur_radius: 40.0,
            },
            ..Default::default()
        });
        let placed = match right {
            Some(r) => container(opaque(panel))
                .padding(Padding {
                    top,
                    right: r,
                    ..Padding::ZERO
                })
                .align_x(Alignment::End),
            None => container(opaque(panel))
                .padding(Padding {
                    top,
                    ..Padding::ZERO
                })
                .center_x(Length::Fill),
        };
        let scrim = mouse_area(
            container(space::horizontal())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(SCRIM)),
                    ..Default::default()
                }),
        )
        .on_press(Msg::Ov(Ov::None));
        Some(stack![scrim, placed.width(Length::Fill).height(Length::Fill)].into())
    }

    fn queue(&self) -> El<'_> {
        let all = fx::needs(&self.sessions);
        let mut chips = row![chip(
            "All",
            Some(all.len()),
            self.qf.is_none(),
            Msg::Qf(None)
        )]
        .spacing(SP1);
        for k in [St::Waiting, St::Error, St::Ready] {
            let n = all.iter().filter(|&&i| self.sessions[i].st == k).count();
            if n > 0 {
                let l = k.label();
                let l = l[..1].to_uppercase() + &l[1..];
                chips = chips.push(chip(&l, Some(n), self.qf == Some(k), Msg::Qf(Some(k))));
            }
        }
        let rows: Vec<El<'_>> = all
            .iter()
            .filter(|&&i| self.qf.is_none_or(|k| self.sessions[i].st == k))
            .map(|&i| {
                let s = &self.sessions[i];
                session_row(
                    &s.view(),
                    Var::Queue,
                    RowCtx {
                        press: Msg::PeekAt(s.id),
                        ..self.cx(s)
                    },
                )
            })
            .collect();
        column![
            container(chips).padding([SP2, SP3]),
            hline_2(),
            container(column(rows).spacing(2)).padding(SP1),
            hline_2(),
            container(
                row(["Peek", "Next that needs you", "Open terminal", "Close"].map(hint))
                    .spacing(SP4)
            )
            .padding([SP2, SP3])
        ]
        .into()
    }

    fn peek(&self) -> Option<El<'_>> {
        let all = fx::needs(&self.sessions);
        if all.is_empty() {
            return None;
        }
        let i = all[self.peek.rem_euclid(all.len() as i32) as usize];
        let s = &self.sessions[i];
        let pos = t(
            format!(
                "{} of {} · {}",
                self.peek.rem_euclid(all.len() as i32) + 1,
                all.len(),
                s.st.label()
            ),
            T_META,
            FG_2,
        );
        let head = container(
            row![
                container(session_row(
                    &s.view(),
                    Var::Header,
                    RowCtx {
                        right: Some(id(self.proj(s.pid).name, FG_3).into()),
                        ..self.cx(s)
                    }
                ))
                .width(Length::Fill),
                pos
            ]
            .spacing(SP3)
            .align_y(Alignment::Center),
        )
        .padding([0.0, SP4]);
        let (body, keys): (El<'_>, &[&str]) = match s.st {
            St::Waiting => {
                let answers = row(s.answers.iter().enumerate().map(|(n, a)| {
                    iced::widget::button(
                        container(
                            row![kbd(&(n + 1).to_string()), semi(a.to_string(), T_BODY, FG)]
                                .spacing(SP2)
                                .align_y(Alignment::Center),
                        )
                        .height(Length::Fill)
                        .align_y(Alignment::Center),
                    )
                    .height(H_CTL)
                    .padding([0.0, SP3])
                    .style(|_, st| iced::widget::button::Style {
                        background: Some(Background::Color(
                            if matches!(st, iced::widget::button::Status::Hovered) {
                                OVERLAY
                            } else {
                                RAISED
                            },
                        )),
                        border: edge(LINE_2, R_M),
                        ..Default::default()
                    })
                    .on_press(Msg::Noop)
                    .into()
                }))
                .spacing(SP2)
                .wrap();
                let reply = row![
                    text_input("Type a reply", "")
                        .size(T_BODY)
                        .padding([7.0, SP3])
                        .font(SANS)
                        .style(|_, _| text_input::Style {
                            background: Background::Color(CANVAS),
                            border: edge(LINE_2, R_M),
                            icon: FG_3,
                            placeholder: FG_3,
                            value: FG,
                            selection: DECOR,
                        }),
                    btn("Send", Kind::Primary, false, None, Msg::Noop)
                ]
                .spacing(SP2);
                (
                    column![
                        container(term_text(s.term, T_META, 18.0))
                            .padding(SP3)
                            .height(280)
                            .width(Length::Fill)
                            .clip(true)
                            .style(|_| container::Style {
                                background: Some(Background::Color(TERM_BG)),
                                ..Default::default()
                            }),
                        column![answers, reply].spacing(SP3).padding([SP3, SP4])
                    ]
                    .into(),
                    &[
                        "Pick an answer",
                        "Send the reply",
                        "Next that needs you",
                        "Open terminal",
                        "Close",
                    ],
                )
            }
            St::Error => (
                container(state_block(Block::Error {
                    title: s.why.into(),
                    lines: term_lines(s.term),
                    restart: Msg::Noop,
                    terminal: Msg::Noop,
                    fork: Some(Msg::Noop),
                }))
                .padding([SP3, SP4])
                .into(),
                &["Next that needs you", "Open terminal", "Close"],
            ),
            _ => (
                container(gh_box(
                    None,
                    fx::prs_of(s, self.prmode)
                        .iter()
                        .map(|p| {
                            pr_row(
                                &p.view(),
                                PrOpt {
                                    diff: true,
                                    kbd: true,
                                    ..Default::default()
                                },
                                Msg::Noop,
                                Msg::Noop,
                            )
                        })
                        .collect(),
                ))
                .padding([SP3, SP4])
                .into(),
                &["Review", "Next that needs you", "Open terminal", "Close"],
            ),
        };
        Some(
            column![
                head,
                hline_2(),
                body,
                hline_2(),
                container(row(keys.iter().map(|a| hint(a))).spacing(SP4)).padding([SP2, SP3])
            ]
            .into(),
        )
    }

    fn keys(&self) -> El<'_> {
        let groups = [
            "Navigate",
            "Selected session",
            "Peek",
            "Pull requests",
            "App",
        ];
        let block = |g: &'static str| -> El<'_> {
            let mut c = column![label(g)].spacing(SP1);
            for k in fx::KEYS.iter().filter(|k| k.0 == g) {
                c = c.push(
                    row![t(k.2, T_META, FG_2), space::horizontal(), kbd(k.1)]
                        .align_y(Alignment::Center)
                        .padding([2.0, 0.0]),
                );
            }
            c.width(Length::Fill).into()
        };
        let mut grid = column![].spacing(SP4);
        for pair in groups.chunks(2) {
            let mut r = row![].spacing(SP5);
            for g in pair {
                r = r.push(block(g));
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
                btn("Esc", Kind::Quiet, true, None, Msg::Ov(Ov::None))
            ]
            .align_y(Alignment::Center)
            .padding([SP3, SP4]),
            hline_2(),
            container(grid).padding(SP4)
        ]
        .into()
    }
}

fn hline_2<'a>() -> El<'a> {
    container(space::horizontal())
        .width(Length::Fill)
        .height(1)
        .style(|_| surface(LINE_2, LINE_2, 0.0))
        .into()
}

pub fn lhead<'a>(l: String, right: Option<El<'a>>) -> El<'a> {
    let mut r = row![label(l), space::horizontal()].align_y(Alignment::Center);
    if let Some(x) = right {
        r = r.push(x);
    }
    container(r)
        .padding(Padding {
            top: SP3,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

fn first_lower(s: &str) -> String {
    if s.starts_with("CI") {
        return s.to_string();
    }
    s[..1].to_lowercase() + &s[1..]
}

pub fn hint<'a>(action: &str) -> El<'a> {
    let l = first_lower(action);
    row![kbd(fx::key_of(action)), t(l, T_META, FG_3)]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
}

fn pill<'a>(l: &str, risk: bool) -> El<'a> {
    boxed(
        t(l.to_string(), T_META, if risk { FG } else { FG_2 }),
        Color::TRANSPARENT,
        if risk { DECOR } else { LINE_2 },
        R_PILL,
    )
    .padding([2.0, SP2])
    .into()
}

fn todo_line<'a>(what: String, tail: &str, key: &str) -> El<'a> {
    row![
        semi(what, T_META, FG),
        t(tail.to_string(), T_META, FG_2),
        kbd(key)
    ]
    .spacing(SP1)
    .align_y(Alignment::Center)
    .into()
}

fn pb_color(k: PrSt) -> Color {
    match k {
        PrSt::Merged => GH_MERGED,
        PrSt::Approved => GH_OPEN,
        PrSt::ReviewRequired => GH_DRAFT,
        PrSt::Draft => LINE_2,
        PrSt::CiFailing | PrSt::ChangesRequested => GH_CLOSED,
    }
}

fn hist_row<'a>(h: &(&'static str, &'static str, &'static str, &'static str, bool)) -> El<'a> {
    let (agent, title, _, when, fork) = *h;
    let title = if fork {
        format!("└ {title}")
    } else {
        title.to_string()
    };
    let when_el: El<'a> = if when == "live" {
        row![state_mark(St::Running), t("running in Warp", T_META, FG_3)]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
    } else {
        t(when, T_META, FG_3).into()
    };
    list_row(
        ag(agent),
        fit(title, T_BODY, FG, SANS),
        None,
        row![
            container(when_el).width(120),
            btn(
                if when == "live" { "Fork" } else { "Open" },
                Kind::Normal,
                true,
                None,
                Msg::Noop
            )
        ]
        .align_y(Alignment::Center)
        .into(),
        Msg::Noop,
    )
}

/// last terminal lines for `Block::Error`: (text, bold)
fn term_lines(src: &str) -> Vec<(String, bool)> {
    fx::parse_term(src)
        .into_iter()
        .map(|l| {
            let s = l.segs.iter().map(|(_, s)| s.as_str()).collect();
            (s, l.segs.iter().any(|(k, _)| *k == fx::Seg::Bold))
        })
        .collect()
}

/// terminal text from the mockup markup; question lines sit in the waiting-tinted box
pub fn term_text<'a>(src: &str, size: f32, line_h: f32) -> El<'a> {
    use fx::Seg;
    let render = |l: &fx::TermLine| -> El<'a> {
        let spans: Vec<iced::widget::text::Span<'a, Msg>> = l
            .segs
            .iter()
            .map(|(k, s)| {
                let (c, f) = match k {
                    Seg::Plain => (TERM_FG, MONO),
                    Seg::Grey => (FG_3, MONO),
                    Seg::Bold => (Color::WHITE, MONO_SEMI),
                    Seg::Cmd => (FG, MONO),
                    Seg::Dim => (FG_2, MONO),
                    Seg::Sel => (FG, MONO_SEMI),
                };
                iced::widget::span(s.clone())
                    .color(c)
                    .font(f)
                    .underline(*k == Seg::Cmd)
            })
            .collect();
        container(
            iced::widget::rich_text(spans)
                .size(size)
                .wrapping(text::Wrapping::None),
        )
        .height(line_h)
        .into()
    };
    let lines = fx::parse_term(src);
    let mut col = column![];
    let mut i = 0;
    while i < lines.len() {
        if lines[i].ask {
            let mut boxl = column![];
            while i < lines.len() && lines[i].ask {
                boxl = boxl.push(render(&lines[i]));
                i += 1;
            }
            // the box: 2 px WAIT bar on the left, WAIT_B outline, TERM_ASK fill
            col = col.push(
                container(stack![
                    container(boxl).padding([SP2, SP3]),
                    container(space::vertical())
                        .width(2)
                        .height(Length::Fill)
                        .style(|_| surface(WAIT, WAIT, 0.0))
                ])
                .style(|_| surface(TERM_ASK, WAIT_B, R_M))
                .clip(true)
                .width(Length::Fill),
            );
        } else {
            col = col.push(render(&lines[i]));
            i += 1;
        }
    }
    col.into()
}

const GEAR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#fff" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="8" r="2.2"/><path d="M8 1.5v1.8M8 12.7v1.8M14.5 8h-1.8M3.3 8H1.5M12.6 3.4l-1.3 1.3M4.7 11.3l-1.3 1.3M12.6 12.6l-1.3-1.3M4.7 4.7L3.4 3.4"/></svg>"##;

/// One mockup view of pipeline.html built on the core run fixture: `(step, state json)` patches,
/// the attempt of `code` and the `returned` items.
fn graph_run(
    patch: &[(usize, serde_json::Value)],
    code_attempt: u32,
    returns: usize,
) -> protoagent_core::pipeline::Run {
    let src = include_str!("../../../core/tests/fixtures/pipeline/run-running.json");
    let mut r: protoagent_core::pipeline::Run = serde_json::from_str(src).expect("run fixture");
    for (i, v) in patch {
        r.steps[*i].state = serde_json::from_value(v.clone()).expect("step state");
    }
    r.steps[2].attempt = code_attempt;
    for _ in 0..returns {
        r.history.push(protoagent_core::pipeline::HistoryItem {
            at: "2026-11-05T10:33:00Z".into(),
            step: "code".into(),
            attempt: 1,
            event: "returned".into(),
            detail: "test".into(),
        });
    }
    r
}

impl App {
    /// PipelineGraph in the four run views of pipeline.html and a pipeline preview
    pub fn pipeline(&self) -> El<'_> {
        use protoagent_ui_lib::pipeline_view::{arcs, nodes, preview_arcs, preview_nodes};
        use serde_json::json;
        let done = |end: &str| json!({"state": "done", "assignment": "a", "ended_at": end});
        let pend = || json!({"state": "pending"});
        let now = 1_762_339_560; // 2026-11-05T10:46:00Z
        let views = [
            (
                "loop",
                graph_run(
                    &[
                        (
                            2,
                            json!({"state": "running", "assignment": "a", "since": "2026-11-05T10:42:00Z"}),
                        ),
                        (3, pend()),
                        (4, pend()),
                    ],
                    1,
                    1,
                ),
            ),
            (
                "gate",
                graph_run(
                    &[
                        (1, json!({"state": "gate", "since": "2026-11-05T10:40:00Z"})),
                        (2, pend()),
                        (3, pend()),
                        (4, pend()),
                    ],
                    0,
                    0,
                ),
            ),
            (
                "err",
                graph_run(
                    &[(
                        4,
                        json!({"state": "failed", "assignment": null, "reason": "exit 1"}),
                    )],
                    3,
                    3,
                ),
            ),
            (
                "done",
                graph_run(
                    &[
                        (4, done("2026-11-05T10:44:40Z")),
                        (5, done("2026-11-05T10:50:00Z")),
                        (6, done("2026-11-05T10:56:00Z")),
                    ],
                    1,
                    1,
                ),
            ),
        ];
        let mut col = column![].spacing(SP5).padding(SP5);
        for (name, r) in &views {
            col = col.push(label(name.to_string()));
            col = col.push(pipeline_graph(&nodes(r, now), &arcs(r), None, |_| {
                Msg::Noop
            }));
        }
        let p = &views[0].1.pipeline;
        col = col.push(label("preview, step 3 picked"));
        col = col.push(pipeline_graph(
            &preview_nodes(p, &views[0].1.roles),
            &preview_arcs(p),
            Some(2),
            |_| Msg::Noop,
        ));
        col.into()
    }
}
