use super::*;
use iced::widget::column;

// ═══ inspector ═══

pub(super) fn inspector(app: &App) -> El<'_> {
    let fit = |px: f32, size: f32| ((app.insp_w - px) / (0.6 * size)).max(4.0) as usize;
    let sel = app.inspected();
    let ctx: El = match &sel {
        Some((p, a)) => column![
            // полный заголовок с переносом, без обрезки
            w::bold(session_label(p, a).0, 12.5, theme::FG),
            row![
                w::dot(p.dot_status(a)),
                w::t(
                    data::state_word(p.dot_status(a), p.info_of(&a.id), data::now_secs()),
                    11.0,
                    theme::status_color(p.dot_status(a))
                ),
                w::t(short(&p.info.name, fit(220.0, 11.0)), 11.0, theme::FG_DIM),
                w::tag(&a.agent, false),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(4)
        .into(),
        None => w::t("—", 11.0, theme::FG_DIM).into(),
    };

    let tab = |label: &str, t: InspectorTab| -> El {
        let active = app.inspector_tab == t;
        column![
            container(w::btn_text(label, 12.0, B::Item { active }).on_press(Msg::InspectorTab(t)))
                .center_x(Length::Fill)
                .padding([4, 0]),
            container(iced::widget::text(""))
                .width(Length::Fill)
                .height(2)
                .style(move |_| container::Style {
                    background: active.then_some(theme::BLUE.into()),
                    ..Default::default()
                }),
        ]
        .width(Length::FillPortion(1))
        .into()
    };
    let tabs = row![
        tab("Artifacts", InspectorTab::Artifacts),
        tab("Resources", InspectorTab::Resources),
        tab("Events", InspectorTab::Events),
    ];

    let pane: El = match app.inspector_tab {
        InspectorTab::Artifacts => inspector_artifacts(app, &sel),
        InspectorTab::Resources => inspector_resources(app, &sel),
        InspectorTab::Events => inspector_events(app, &sel),
    };

    container(column![
        container(ctx).padding([8, 14]).width(Length::Fill),
        w::hline(theme::BORDER_SOFT),
        tabs,
        w::hline(theme::BORDER),
        w::scroll(container(pane).padding(14).width(Length::Fill)).height(Length::Fill),
    ])
    .width(app.insp_w)
    .height(Length::Fill)
    .style(|_| container::Style {
        background: Some(theme::BG_DEEP.into()),
        ..Default::default()
    })
    .into()
}

type Sel<'a> = Option<(&'a ProjectState, &'a Assignment)>;

fn h5<'a>(s: &str, first: bool) -> El<'a> {
    container(w::h4(s))
        .padding(
            Padding::ZERO
                .top(if first { 0.0 } else { 14.0 })
                .bottom(8.0),
        )
        .into()
}

fn kv<'a>(k: &str, v: String, color: iced::Color) -> El<'a> {
    row![
        w::t(k.to_string(), 12.0, theme::FG_DIM),
        space::horizontal(),
        w::t(v, 12.0, color)
    ]
    .padding([3, 0])
    .into()
}

/// Artifact kinds in filter order: (kind, icon, filter label). Unknown kinds go last.
const ART_KINDS: [(&str, &str, &str); 5] = [
    ("pr", "⌥", "PRs"),
    ("issue", "◎", "Issues"),
    ("link", "↗", "Links"),
    ("file", "▤", "Files"),
    ("todo", "□", "TODO"),
];

fn art_icon(kind: &str) -> &'static str {
    ART_KINDS
        .iter()
        .find(|(k, ..)| *k == kind)
        .map_or("◇", |(_, i, _)| *i)
}

fn inspector_artifacts<'a>(app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let mut col = column![].spacing(6);
    let Some((p, a)) = sel else {
        return col
            .push(w::t("select a session", 12.0, theme::FG_FAINT))
            .into();
    };
    let arts: Vec<_> = p.artifacts.iter().filter(|x| x.assign == a.id).collect();
    if arts.is_empty() {
        return col
            .push(w::t(
                "no artifacts yet — the agent has not produced any",
                11.5,
                theme::FG_FAINT,
            ))
            .into();
    }

    // kinds present, in ART_KINDS order, then the rest by name
    let mut kinds: Vec<&str> = arts.iter().map(|x| x.kind.as_str()).collect();
    kinds.sort_by_key(|k| {
        (
            ART_KINDS
                .iter()
                .position(|(n, ..)| n == k)
                .unwrap_or(usize::MAX),
            *k,
        )
    });
    kinds.dedup();
    // a filter for a kind this session doesn't have shows everything
    let filter = app.art_filter.as_deref().filter(|f| kinds.contains(f));
    if kinds.len() > 1 {
        let chip = |label: String, k: Option<&str>| -> El<'a> {
            let active = filter == k;
            w::btn_text(label, 11.0, B::Item { active })
                .padding([2, 8])
                .on_press(Msg::ArtFilter(k.map(str::to_string)))
                .into()
        };
        let mut chips = row![chip(format!("All {}", arts.len()), None)].spacing(2);
        for k in &kinds {
            let n = arts.iter().filter(|x| x.kind == *k).count();
            let name = ART_KINDS
                .iter()
                .find(|(n, ..)| n == k)
                .map_or(*k, |(.., l)| *l);
            chips = chips.push(chip(format!("{} {name} {n}", art_icon(k)), Some(k)));
        }
        col = col
            .push(row![chips].wrap())
            .push(container(w::hline(theme::BORDER_SOFT)).padding([4, 0]));
    }

    for x in arts
        .into_iter()
        .filter(|x| filter.is_none_or(|f| x.kind == f))
    {
        let st = app
            .gh
            .get(&x.url)
            .and_then(|(_, s)| s.as_ref())
            .map(Option::as_ref);
        col = col.push(art_card(x, st));
    }
    col.into()
}

/// One artifact as a clickable card: icon, short title, details underneath.
fn art_card<'a>(
    x: &'a crate::data::UiArtifact,
    st: Option<Option<&'a protoagent_core::github::Status>>,
) -> El<'a> {
    use iced::widget::text::Wrapping;
    let (head, sub): (El<'a>, Option<El<'a>>) = match protoagent_core::github::short_ref(&x.url) {
        Some(r) if x.kind == "pr" || x.kind == "issue" => {
            let mut c = column![w::t(
                st.flatten().map_or(String::new(), |s| s.title.clone()),
                11.5,
                theme::FG_DIM
            )
            .wrapping(Wrapping::WordOrGlyph)]
            .spacing(4);
            c = c.push(match st {
                Some(Some(st)) => gh_status_row(st),
                // gh failed: an example link from the transcript, a deleted repo or no network
                Some(None) => w::t("status unavailable", 10.5, theme::FG_FAINT).into(),
                None => w::t("loading…", 10.5, theme::FG_FAINT).into(),
            });
            (w::bold(r, 12.5, theme::FG).into(), Some(c.into()))
        }
        _ if x.url.starts_with("http") => {
            let rest = x.url.split_once("://").map_or(x.url.as_str(), |(_, r)| r);
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let path = (!path.is_empty()).then(|| {
                El::from(
                    w::t(format!("/{path}"), 11.0, theme::FG_DIM).wrapping(Wrapping::WordOrGlyph),
                )
            });
            (w::bold(host.to_string(), 12.0, theme::FG).into(), path)
        }
        _ => (
            w::t(x.text.clone(), 12.0, theme::FG)
                .wrapping(Wrapping::WordOrGlyph)
                .into(),
            None,
        ),
    };
    let icon_color = match st.flatten().map(|s| s.state) {
        Some(protoagent_core::github::State::Open) => theme::GREEN,
        Some(protoagent_core::github::State::Merged) => theme::MAGENTA,
        Some(protoagent_core::github::State::Closed) => theme::RED,
        _ => theme::FG_FAINT,
    };
    let mut body = column![head].spacing(3).width(Length::Fill);
    if let Some(sub) = sub {
        body = body.push(sub);
    }
    let card = row![
        container(w::t(art_icon(&x.kind), 14.0, icon_color)).padding([1, 0]),
        body
    ]
    .spacing(10);
    let b = w::btn(card, B::Card { default: false }).padding([8, 10]);
    if x.url.is_empty() {
        b.into()
    } else {
        hinted(b.on_press(Msg::OpenUrl(x.url.clone())).into(), &x.url)
    }
}

/// PR/issue state pill, CI result, approvals and change requests with counts.
fn gh_status_row<'a>(st: &protoagent_core::github::Status) -> El<'a> {
    use protoagent_core::github::{Checks, State};
    let (label, fg, edge) = match st.state {
        State::Open => ("open", theme::GREEN, theme::EDGE_GREEN),
        State::Draft => ("draft", theme::FG_DIM, theme::BORDER),
        State::Merged => ("merged", theme::MAGENTA, theme::EDGE_MAGENTA),
        State::Closed => ("closed", theme::RED, theme::EDGE_RED),
    };
    let pill = container(w::t(label, 10.0, fg))
        .padding([1, 6])
        .style(move |_| container::Style {
            border: iced::border::rounded(999).color(edge).width(1),
            ..Default::default()
        });
    let mut r = row![pill].spacing(10).align_y(Alignment::Center);
    if let Some(c) = st.checks {
        let (c, l) = match c {
            Checks::Pass => (theme::GREEN, "CI passed"),
            Checks::Fail => (theme::RED, "CI failed"),
            Checks::Pending => (theme::YELLOW, "CI running"),
        };
        r = r.push(row![w::t("●", 10.0, c), w::t(l, 10.5, theme::FG_DIM)].spacing(3));
    }
    if st.approvals > 0 {
        r = r.push(w::t(format!("✓ {}", st.approvals), 11.0, theme::GREEN));
    }
    if st.changes > 0 {
        r = r.push(w::t(format!("✗ {}", st.changes), 11.0, theme::RED));
    }
    r.into()
}

pub(super) fn mb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / 1024.0 / 1024.0)
    } else {
        format!("{} MB", kb / 1024)
    }
}

/// Объём вывода: KB до мегабайта, дальше MB.
pub(super) fn bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{} KB", n / 1024)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", n as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

fn inspector_resources<'a>(_app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let Some((p, a)) = sel else {
        return w::t("select a session", 12.0, theme::FG_FAINT).into();
    };
    let live = p.info_of(&a.id);
    let running = live.filter(|i| i.status == protoagent_protocol::Status::Running);
    let peak = p.peaks.get(&a.id).copied().unwrap_or(0);
    let limit = live
        .map(|i| i.mem_limit.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| p.mem_max(&a.agent).map(String::from));
    let limit_kb = limit
        .as_deref()
        .and_then(protoagent_core::budgets::parse_size)
        .map(|b| b / 1024);
    let dash = || "—".to_string();

    // ── сейчас: процесс со всеми потомками
    let mut col = column![h5("Now · agent + all child processes", true)];
    match running {
        Some(i) => {
            let ram = match &limit {
                Some(l) => format!("{} of {l}", mb(i.rss_kb)),
                None => mb(i.rss_kb),
            };
            let denom = limit_kb.unwrap_or(peak.max(1)) as f32;
            col = col
                .push(kv("CPU", format!("{}%", i.cpu_pct), theme::FG))
                .push(kv("RAM", ram, theme::FG))
                .push(container(w::meter(i.rss_kb as f32 / denom, theme::BLUE)).padding([4, 0]));
            if i.shmem_kb > 0 {
                col = col.push(kv("  of it in /tmp files", mb(i.shmem_kb), theme::FG_DIM));
            }
            col = col
                .push(kv(
                    "Disk read / written",
                    format!("{} / {}", bytes(i.disk_read), bytes(i.disk_write)),
                    theme::FG,
                ))
                .push(kv("Processes", i.pids.to_string(), theme::FG));
        }
        None => col = col.push(w::t("not running", 12.0, theme::FG_FAINT)),
    }

    // ── итого по заданию
    let cpu_run = running.map(|i| i.cpu_ms).unwrap_or(0);
    let cpu_total = p.cpu_hist.get(&a.id).copied().unwrap_or(0) + cpu_run;
    col = col
        .push(h5("Totals", false))
        .push(kv("CPU time, all runs", duration(cpu_total), theme::FG))
        .push(kv(
            "RAM peak",
            if peak > 0 { mb(peak) } else { dash() },
            theme::FG,
        ))
        .push(kv(
            "Stored data (log, artifacts, stats)",
            bytes(p.data_bytes.get(&a.id).copied().unwrap_or(0)),
            theme::YELLOW,
        ));
    if let Some(i) = live.filter(|i| !i.tmp_dir.is_empty()) {
        col = col
            .push(kv("Temp folder", bytes(i.tmp_bytes), theme::YELLOW))
            .push(
                w::link_mono(short(&i.tmp_dir, 48), 11.0).on_press(Msg::OpenUrl(i.tmp_dir.clone())),
            );
    }

    // ── лимиты
    col = col.push(h5("Limits", false)).push(match &limit {
        Some(l) => kv("RAM limit", l.clone(), theme::GREEN),
        None => kv("RAM limit", "none".into(), theme::FG_DIM),
    });
    col = col.push(
        container(
            w::btn_text("⊘ Set limits…", 12.0, B::Normal).on_press(Msg::ModalBudget {
                path: p.path.clone(),
                id: a.id.clone(),
            }),
        )
        .padding(Padding::ZERO.top(8)),
    );
    if limit.is_none() && peak > 0 {
        let (_, max) = protoagent_core::store::suggest_budget(peak / 1024);
        col = col.push(
            container(
                w::btn(
                    w::t(
                        format!("💡 peak was {} — set a {max} limit?", mb(peak)),
                        12.0,
                        theme::FG,
                    ),
                    B::Card { default: false },
                )
                .width(Length::Fill)
                .padding(12)
                .on_press(Msg::ModalBudget {
                    path: p.path.clone(),
                    id: a.id.clone(),
                }),
            )
            .padding(Padding::ZERO.top(12)),
        );
    }
    col.into()
}

/// 5.5 s · 12m 03s · 2h 14m
fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{:.1} s", ms as f64 / 1000.0),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

fn inspector_events<'a>(app: &'a App, sel: &Sel<'a>) -> El<'a> {
    let id = sel.map(|(_, a)| a.id.clone());
    let mut col = Column::new();
    let mut any = false;
    for e in app.events.iter().rev() {
        // события выбранной сессии + общие (без привязки)
        if e.id.is_some() && e.id != id {
            continue;
        }
        any = true;
        col = col
            .push(
                column![
                    w::t(e.time.clone(), 10.0, theme::FG_FAINT),
                    w::t(e.text.clone(), 11.5, theme::FG)
                ]
                .spacing(2)
                .padding([7, 0]),
            )
            .push(w::hline(theme::BORDER_SOFT));
    }
    if !any {
        col = col.push(w::t("no events in this window yet", 11.5, theme::FG_FAINT));
    }
    col.into()
}
