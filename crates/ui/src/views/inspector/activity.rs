//! Activity tab: the session's transcript as turns of notable steps (`core::activity`).

use super::*;
use crate::ActivityFeed;
use iced::widget::column;
use protoagent_core::activity::{Activity, Origin, Step, Turn};
use protoagent_ui_lib::pipeline_view::dur;

/// A command this long is where the turn's time went: its duration is shown.
const LONG_SECS: u64 = 10;

const ACT_CMD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="m5 7 5 5-5 5"/><path d="M12 17h7"/></svg>"##;
const ACT_WAIT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M9.6 9.4a2.5 2.5 0 0 1 4.8.8c0 1.5-2.4 1.8-2.4 3.1"/><circle cx="12" cy="16.8" r="0.9" fill="#fff" stroke="none"/></svg>"##;
const ACT_MODEL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linejoin="round"><path d="M12 3 14.6 9.4 21 12l-6.4 2.6L12 21l-2.6-6.4L3 12l6.4-2.6Z"/></svg>"##;
const ACT_TOOL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/></svg>"##;
const ACT_QUEUE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round"><path d="M4 7h16M4 12h12M4 17h8"/></svg>"##;
const ACT_IN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14"/><path d="m7 14 5 5 5-5"/></svg>"##;
const ACT_OUT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 19V5"/><path d="m7 10 5-5 5 5"/></svg>"##;
const ACT_CTX: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75"><circle cx="12" cy="12" r="8.5"/><path d="M12 3.5a8.5 8.5 0 0 1 0 17Z" fill="#fff" stroke="none"/></svg>"##;
const ACT_SHIELD: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 4.5 6v5.5c0 4.6 3.1 8.4 7.5 9.5 4.4-1.1 7.5-4.9 7.5-9.5V6L12 3Z"/><path d="M12 8.5v4"/><circle cx="12" cy="15.6" r="0.8" fill="#fff" stroke="none"/></svg>"##;
const ACT_EDIT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M16.5 4.5a2.1 2.1 0 0 1 3 3L8 19l-4 1 1-4Z"/></svg>"##;
const ACT_PR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="18" r="2.5"/><path d="M6 8.5v7M13 6h2.5A2.5 2.5 0 0 1 18 8.5v7"/><path d="m15 4-2 2 2 2"/></svg>"##;
const ACT_SUB: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M6 5v7a3 3 0 0 0 3 3h10"/><path d="m15 11 4 4-4 4"/></svg>"##;
const ACT_SKILL: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 4.5 13.5H12L11 22l8.5-11.5H12Z"/></svg>"##;
const ACT_LINK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M7 17 17 7"/><path d="M9 7h8v8"/></svg>"##;
const ACT_CLOCK: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/></svg>"##;
const ACT_ERR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round"><circle cx="12" cy="12" r="8.5"/><path d="m9 9 6 6M15 9l-6 6"/></svg>"##;
const ACT_STOP: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linejoin="round"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>"##;
const ACT_BAN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75"><circle cx="12" cy="12" r="8.5"/><path d="m6.5 6.5 11 11"/></svg>"##;
const ACT_DOT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="2.6" fill="#fff"/></svg>"##;
const ACT_ARROW: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h14"/><path d="m13 6 6 6-6 6"/></svg>"##;

fn glyph_svg(glyph: &str) -> Option<&'static str> {
    match glyph {
        "$" => Some(ACT_CMD),
        "?" => Some(ACT_WAIT),
        "◇" => Some(ACT_MODEL),
        "⚙" => Some(ACT_TOOL),
        "≡" => Some(ACT_QUEUE),
        "↓" => Some(ACT_IN),
        "↑" => Some(ACT_OUT),
        "◐" => Some(ACT_CTX),
        "⚠" => Some(ACT_SHIELD),
        "✎" => Some(ACT_EDIT),
        "⌥" => Some(ACT_PR),
        "↳" => Some(ACT_SUB),
        "✦" => Some(ACT_SKILL),
        "↗" => Some(ACT_LINK),
        "⧗" => Some(ACT_CLOCK),
        "✗" => Some(ACT_ERR),
        "■" => Some(ACT_STOP),
        "⊘" => Some(ACT_BAN),
        "·" => Some(ACT_DOT),
        "→" => Some(ACT_ARROW),
        _ => None,
    }
}

fn seg_bar<'a>(segs: &[(u64, iced::Color)], h: f32, gap: f32) -> Option<El<'a>> {
    let sum: u64 = segs.iter().map(|(v, _)| *v).sum();
    if sum == 0 {
        return None;
    }
    let mut r = row![].spacing(gap).width(Length::Fill).height(h);
    for &(v, c) in segs {
        if v == 0 {
            continue;
        }
        let p = ((v as f64 / sum as f64) * 1000.0).round().max(12.0) as u16;
        let rad = if gap > 0.0 { 2.0 } else { 0.0 };
        r = r.push(
            container(space::horizontal())
                .width(Length::FillPortion(p))
                .height(h)
                .style(move |_| surface(c, iced::Color::TRANSPARENT, rad)),
        );
    }
    let bar = container(r).width(Length::Fill).padding([SP_XS, 0.0]);
    Some(bar.into())
}

pub(super) fn activity<'a>(app: &'a App, session: &SessionKey) -> El<'a> {
    let a = match app.activity.get(session) {
        Some(ActivityFeed::Turns(a)) if !a.turns.is_empty() => a,
        Some(ActivityFeed::OldDaemon) => {
            let why = "This node's daemon is older than the window: restart it (sessions resume)";
            return fit(why, T_BODY, FG_3, SANS);
        }
        _ => return t("No transcript for this session yet", T_BODY, FG_3).into(),
    };
    // a background task that only woke the agent to say "waiting for the others" is chatter
    let turns: Vec<&Turn> = (a.turns.iter())
        .filter(|t| t.from != Origin::Task || !t.steps.is_empty())
        .collect();
    let mut sections: Vec<El<'a>> = Vec::new();
    if let Some(r) = &a.recap {
        let when = t(crate::data::clock(&r.at), T_META, FG_3).into();
        sections.push(
            column![
                sec_head("While you were away", Some(when)),
                t(r.text.clone(), T_META, FG_2).wrapping(iced::widget::text::Wrapping::Word),
            ]
            .spacing(SP1)
            .into(),
        );
    }
    sections.push(totals(a));
    if let Some(c) = cost(a) {
        sections.push(c);
    }
    sections.extend(summary(a, &turns));
    if let Some(s) = subagents(a) {
        sections.push(s);
    }
    if let Some(s) = sources(&turns) {
        sections.push(s);
    }
    sections.push(
        column![
            sec_head(format!("Turns {}", turns.len()), None),
            digest(&turns)
        ]
        .spacing(SP2)
        .into(),
    );

    let cards = sections.into_iter().map(|s| {
        container(s)
            .padding([SP2, SP2])
            .width(Length::Fill)
            .style(|_| surface(RAISED, iced::Color::TRANSPARENT, R_L))
            .into()
    });
    column(cards).spacing(SP2).into()
}

/// Compact section header without extra top margin (spacing is owned by the section container).
fn sec_head<'a>(l: impl Into<String>, right: Option<El<'a>>) -> El<'a> {
    let mut r = row![label(l), space::horizontal()].align_y(Alignment::Center);
    if let Some(x) = right {
        r = r.push(x);
    }
    container(r)
        .padding(Padding {
            top: SP1,
            right: SP1,
            bottom: SP1,
            left: SP1,
        })
        .into()
}

/// Time of all turns (quiet task turns too): to commands, to waiting for the person, to the
/// model and to tools; messages the person queued meanwhile.
fn totals(a: &Activity) -> El<'_> {
    let (mut cmds, mut waited) = (0, 0);
    for s in a.turns.iter().flat_map(|t| &t.steps) {
        match s {
            Step::Command { secs: Some(s), .. } => cmds += s,
            Step::Ask { secs: Some(s), .. } => waited += s,
            _ => {}
        }
    }
    let total: u64 = a.turns.iter().map(|t| t.secs).sum();
    let mut col = column![sec_head("Total time", Some(time(total)))].spacing(SP_XS);
    if let Some(bar) = seg_bar(
        &[
            (a.usage.api_secs, FG_2),
            (a.usage.tool_secs, FG_3),
            (cmds, DECOR),
            (waited, LINE_2),
        ],
        5.0,
        2.0,
    ) {
        col = col.push(bar);
    }
    for (glyph, label, secs) in [
        ("$", "Commands", cmds),
        ("?", "Waiting for you", waited),
        ("◇", "Model", a.usage.api_secs),
        ("⚙", "Tools", a.usage.tool_secs),
    ] {
        if secs > 0 {
            col = col.push(line(glyph, t(label, T_META, FG_2).into(), Some(time(secs))));
        }
    }
    if a.queued > 0 {
        let label = t("Messages queued while busy", T_META, FG_2).into();
        col = col.push(line("≡", label, Some(val(a.queued.to_string()))));
    }
    col.into()
}

/// What the session cost and the tokens behind it, per model; the context now; the mode.
fn cost(a: &Activity) -> Option<El<'_>> {
    let u = &a.usage;
    let mut col = column![].spacing(SP_XS);
    let mut any = false;
    // no `cost-state` yet (a session that has not finished a request): no cost rows
    if u.cost_usd > 0.0 || u.output > 0 {
        any = true;
        let cache_pct = (u.input_total() > 0).then(|| u.cache_read * 100 / u.input_total());
        let cached_el: El<'_> = match cache_pct {
            Some(pct) => t(format!("{pct}% from cache"), T_META, FG_3).into(),
            None => space::horizontal().width(0).into(),
        };
        let header = if u.cost_usd > 0.0 {
            sec_head("Cost", Some(val(format!("${:.2}", u.cost_usd))))
        } else {
            sec_head("Tokens", None)
        };
        col = col.push(header).push(line(
            "↓",
            row![t("Input tokens", T_META, FG_2), cached_el]
                .spacing(SP_S)
                .align_y(Alignment::Center)
                .into(),
            Some(val(tokens(u.input_total()))),
        ));
        if let Some(pct) = cache_pct {
            if let Some(bar) = seg_bar(
                &[(pct, FG_3), (100u64.saturating_sub(pct), LINE_2)],
                3.0,
                2.0,
            ) {
                col = col.push(bar);
            }
        }
        col = col.push(line(
            "↑",
            t("Output tokens", T_META, FG_2).into(),
            Some(val(tokens(u.output))),
        ));
        for m in &a.models {
            let what = if m.cost_usd > 0.0 {
                format!(
                    "${:.2} · {} in · {} out",
                    m.cost_usd,
                    tokens(m.input),
                    tokens(m.output)
                )
            } else {
                format!("{} in · {} out", tokens(m.input), tokens(m.output))
            };
            col = col.push(line(
                "·",
                fit(short_model(&m.name), T_META, FG_2, MONO),
                Some(t(what, T_META, FG_3).into()),
            ));
        }
    }
    if a.context > 0 {
        any = true;
        let label = row![
            t("Context now", T_META, FG_2),
            t(short_model(&a.model), T_META, FG_3).font(MONO)
        ]
        .spacing(SP_S)
        .into();
        col = col.push(line("◐", label, Some(val(tokens(a.context)))));
    }
    if !a.permission_mode.is_empty() {
        any = true;
        let glyph = if a.permission_mode == "bypassPermissions" {
            "⚠"
        } else {
            "·"
        };
        let label = t("Permissions", T_META, FG_2).into();
        let mode = t(a.permission_mode.clone(), T_META, FG_2).font(MONO).into();
        col = col.push(line(glyph, label, Some(mode)));
    }
    any.then(|| col.into())
}

/// The session's subagents from their own transcripts, oldest first.
fn subagents(a: &Activity) -> Option<El<'_>> {
    if a.subagents.is_empty() {
        return None;
    }
    let mut col =
        column![sec_head(format!("Subagents {}", a.subagents.len()), None)].spacing(SP_XS);
    for s in &a.subagents {
        let mut what = vec![];
        if s.files > 0 {
            what.push(format!(
                "{} +{} −{}",
                n(s.files, "file", "files"),
                s.added,
                s.removed
            ));
        }
        if s.commands > 0 {
            what.push(n(s.commands, "cmd", "cmds"));
        }
        if s.failed > 0 {
            what.push(format!("{} failed", s.failed));
        }
        what.push(if s.finished {
            dur(s.secs as i64)
        } else {
            "running".into()
        });
        let mut c = column![fit(s.text.clone(), T_META, FG, SANS)].spacing(SP_XS);
        c = c.push(fit(
            format!("{} · {}", s.kind, what.join(" · ")),
            T_META,
            FG_3,
            SANS,
        ));
        col = col.push(line("↳", c.into(), None));
    }
    Some(col.into())
}

/// Skills the agent ran and pages it fetched, each once.
fn sources<'a>(turns: &[&'a Turn]) -> Option<El<'a>> {
    let mut seen: Vec<&Step> = vec![];
    for s in turns.iter().flat_map(|t| &t.steps) {
        if matches!(s, Step::Skill { .. } | Step::Fetch { .. }) && !seen.contains(&s) {
            seen.push(s);
        }
    }
    if seen.is_empty() {
        return None;
    }
    let mut col = column![sec_head("Skills and sources", None)].spacing(SP_XS);
    for s in seen {
        col = col.push(step_row(s));
    }
    Some(col.into())
}

fn time<'a>(s: u64) -> El<'a> {
    t(dur(s as i64), T_META, FG_2).into()
}

fn val<'a>(s: String) -> El<'a> {
    t(s, T_META, FG_2).into()
}

/// `claude-opus-5-5` → `opus-5-5`
fn short_model(m: &str) -> String {
    m.trim_start_matches("claude-").to_string()
}

/// `950` · `12.4K` · `69.3M`
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}K", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn n(k: usize, one: &str, many: &str) -> String {
    format!("{k} {}", if k == 1 { one } else { many })
}

/// Per turn, newest first: only what changed, failed, asked or shipped; the rest as counts.
fn digest<'a>(turns: &[&'a Turn]) -> El<'a> {
    let mut col = column![].spacing(SP3);
    for turn in turns.iter().rev() {
        let mut c = column![head(turn)].spacing(SP1);
        let mut facts = column![].spacing(SP_XS);
        let (mut cmds, mut reads, mut longest): (usize, usize, Option<(&str, u64)>) = (0, 0, None);
        for s in &turn.steps {
            match s {
                Step::Explore { calls, .. } => reads += calls,
                // a running command stays a row: it is what the agent does now
                Step::Command {
                    text,
                    secs: Some(secs),
                    failed: false,
                } => {
                    cmds += 1;
                    let secs = *secs;
                    if secs >= LONG_SECS && longest.is_none_or(|(_, l)| secs > l) {
                        longest = Some((text, secs));
                    }
                }
                _ => facts = facts.push(step_row(s)),
            }
        }
        if let Some((text, secs)) = longest {
            facts = facts.push(line(
                "⧗",
                fit(text.to_string(), T_META, FG_2, SANS),
                Some(t(dur(secs as i64), T_META, FG_2).into()),
            ));
        }
        c = c.push(facts);
        let mut counts = vec![];
        if cmds > 0 {
            counts.push(n(cmds, "command", "commands"));
        }
        if reads > 0 {
            counts.push(n(reads, "read", "reads"));
        }
        if !counts.is_empty() {
            c = c.push(t(counts.join(" · "), T_META, FG_3));
        }
        if let Some(a) = &turn.answer {
            c = c.push(answer(a));
        }
        col = col.push(c).push(hline());
    }
    col.into()
}

/// The whole session: questions, failures, stops, refusals and PRs, then the changed files.
fn summary<'a>(a: &'a Activity, turns: &[&'a Turn]) -> Vec<El<'a>> {
    let all = || turns.iter().flat_map(|t| &t.steps);
    // file → (added, removed, created), in first-edit order
    let mut files: Vec<(&str, usize, usize, bool)> = vec![];
    for s in all() {
        if let Step::Edit {
            file,
            added,
            removed,
            created,
        } = s
        {
            match files.iter_mut().find(|f| f.0 == file) {
                Some(f) => (f.1, f.2) = (f.1 + added, f.2 + removed),
                None => files.push((file, *added, *removed, *created)),
            }
        }
    }
    let mut out: Vec<El<'a>> = Vec::new();
    let shipped: Vec<&Step> = all()
        .filter(|s| {
            matches!(
                s,
                Step::Pr { .. } | Step::Ask { .. } | Step::Interrupted | Step::Denied { .. }
            ) || failed(s)
        })
        .collect();
    // PRs Claude linked that no `gh` call in the turns showed
    let linked: Vec<_> = (a.prs.iter())
        .filter(|p| {
            !shipped
                .iter()
                .any(|s| matches!(s, Step::Pr { number, .. } if *number == p.number))
        })
        .collect();
    if !shipped.is_empty() || !linked.is_empty() {
        let mut col = column![sec_head("Asked, failed, shipped", None)].spacing(SP_XS);
        for s in shipped {
            col = col.push(step_row(s));
        }
        for p in linked {
            let body = row![
                t(format!("#{}", p.number), T_META, FG).font(MONO),
                t("PR linked", T_META, FG)
            ]
            .spacing(SP_S)
            .into();
            col = col.push(line("⌥", body, None));
        }
        out.push(col.into());
    }
    if !files.is_empty() {
        let (a, r) = files.iter().fold((0, 0), |(a, r), f| (a + f.1, r + f.2));
        let mut col = column![sec_head(
            format!("Changed {}", n(files.len(), "file", "files")),
            Some(diff(a, r, false)),
        )]
        .spacing(SP_XS);
        if let Some(bar) = seg_bar(&[(a as u64, POS), (r as u64, NEG)], 3.0, 2.0) {
            col = col.push(bar);
        }
        for (file, a, r, created) in files {
            col = col.push(line(
                "✎",
                fit(base(file), T_META, FG, MONO),
                Some(diff(a, r, created)),
            ));
        }
        out.push(col.into());
    }
    out
}

// ── pieces ──

/// The prompt (one line) over `HH:MM · took`.
fn head(turn: &Turn) -> El<'_> {
    let at = crate::data::clock(&turn.at);
    let title: El = match turn.from {
        Origin::Task => fit(prompt_text(turn), T_BODY, FG_3, SANS),
        f => row![
            t(from_glyph(f), T_BODY, FG_3),
            container(fit(prompt_text(turn), T_BODY, FG, prompt_font(f))).width(Length::Fill)
        ]
        .spacing(SP_S)
        .into(),
    };
    let mut meta = format!("{at} · {}", dur(turn.secs as i64));
    if turn.output > 0 {
        meta += &format!(" · {} out", tokens(turn.output));
    }
    column![title, t(meta, T_META, FG_3)].spacing(SP_XS).into()
}

fn from_glyph(f: Origin) -> &'static str {
    match f {
        Origin::Person => "›",
        Origin::Command => "/",
        Origin::Task => "⟲",
    }
}

fn prompt_font(f: Origin) -> iced::Font {
    if f == Origin::Command {
        MONO
    } else {
        SANS
    }
}

fn prompt_text(turn: &Turn) -> String {
    let text = turn.text.trim().lines().next().unwrap_or_default();
    match turn.from {
        Origin::Command => text.trim_start_matches('/').to_string(),
        Origin::Task if text.is_empty() => "Background task finished".into(),
        _ => text.to_string(),
    }
}

fn answer(a: &str) -> El<'_> {
    line(
        "→",
        fit(
            a.trim_start_matches('#').trim().to_string(),
            T_META,
            FG_2,
            SANS,
        ),
        None,
    )
}

fn failed(s: &Step) -> bool {
    matches!(s, Step::Command { failed: true, .. })
}

fn step_row(s: &Step) -> El<'_> {
    match s {
        Step::Explore { calls, files } => {
            let what = match files.len() {
                0 => format!("Looked around · {calls}"),
                1 => format!("Read {}", base(&files[0])),
                n => format!("Read {n} files"),
            };
            line("⋯", fit(what, T_META, FG_3, SANS), None)
        }
        Step::Edit {
            file,
            added,
            removed,
            created,
        } => line(
            "✎",
            fit(base(file), T_META, FG, MONO),
            Some(diff(*added, *removed, *created)),
        ),
        Step::Command {
            text,
            secs,
            failed: true,
        } => line(
            "✗",
            fit(text.clone(), T_META, FG, SANS_SEMI),
            Some(
                t(
                    secs.map_or("failed".into(), |s| format!("failed · {}", dur(s as i64))),
                    T_META,
                    FG,
                )
                .into(),
            ),
        ),
        Step::Command { text, secs, .. } => {
            let right: Option<El> = match secs {
                None => Some(t("running", T_META, FG_2).into()),
                Some(s) if *s >= LONG_SECS => Some(t(dur(*s as i64), T_META, FG_2).into()),
                _ => None,
            };
            line("$", fit(text.clone(), T_META, FG_2, SANS), right)
        }
        Step::Ask {
            question,
            answer,
            secs,
        } => {
            let icon_el: El = match answer {
                None => state_mark(SessionState::Waiting),
                Some(_) => components::icon(ACT_WAIT, 13.0, FG_3),
            };
            let mut c = column![fit(question.clone(), T_META, FG, SANS)].spacing(SP_XS);
            if let Some(a) = answer {
                c = c.push(fit(format!("→ {a}"), T_META, FG_3, SANS));
            }
            row![
                container(icon_el).width(SP4).center_x(SP4),
                container(c).width(Length::Fill),
                t(
                    secs.map_or("waiting".into(), |s| dur(s as i64)),
                    T_META,
                    FG_2
                )
            ]
            .spacing(SP_S)
            .into()
        }
        Step::Agent { text } => line(
            "↳",
            fit(format!("Agent · {text}"), T_META, FG_2, SANS),
            None,
        ),
        Step::Interrupted => line("■", t("Stopped by you", T_META, FG).into(), None),
        Step::Denied { text, reason } => line(
            "⊘",
            fit(text.clone(), T_META, FG, SANS_SEMI),
            Some(t(format!("denied · {reason}"), T_META, FG).into()),
        ),
        Step::Skill { name } => line(
            "✦",
            row![
                t("Skill", T_META, FG_2),
                fit(name.clone(), T_META, FG, MONO)
            ]
            .spacing(SP_S)
            .into(),
            None,
        ),
        Step::Fetch { url } => line("↗", fit(url.clone(), T_META, FG_2, MONO), None),
        Step::Pr { number, action, .. } => line(
            "⌥",
            row![
                t(format!("#{number}"), T_META, FG).font(MONO),
                t(format!("PR {action}"), T_META, FG)
            ]
            .spacing(SP_S)
            .into(),
            None,
        ),
    }
}

/// glyph · body · right, on one `T_META` line
fn line<'a>(glyph: &str, body: El<'a>, right: Option<El<'a>>) -> El<'a> {
    let g: El<'a> = match glyph_svg(glyph) {
        Some(src) => components::icon(src, 13.0, FG_3),
        None => t(glyph.to_string(), T_META, FG_3).into(),
    };
    let mut r = row![
        container(g).width(SP4).center_x(SP4),
        container(body).width(Length::Fill)
    ]
    .spacing(SP_S)
    .align_y(Alignment::Center);
    if let Some(x) = right {
        r = r.push(x);
    }
    r.into()
}

fn diff<'a>(added: usize, removed: usize, created: bool) -> El<'a> {
    let mut r = row![].spacing(SP_S);
    if created {
        r = r.push(t("new", T_META, FG_3));
    }
    r = r.push(t(format!("+{added}"), T_META, POS));
    if removed > 0 {
        r = r.push(t(format!("−{removed}"), T_META, NEG));
    }
    r.into()
}

fn base(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

impl App {
    /// Called on every tick while the Activity tab is shown: the inspected session's turns
    /// from its node's daemon, which re-reads the transcript only when it changed.
    pub(crate) fn activity_poll(&mut self) -> Task<Msg> {
        if !self.layout.inspector_open || self.insp.tab != InspectorTab::Activity {
            return Task::none();
        }
        let Some((p, a)) = self.inspected() else {
            return Task::none();
        };
        let session = p.key().session(&a.id);
        let (workdir, key, d) = (
            a.workdir.clone(),
            a.id.clone(),
            crate::Daemon::for_node(&p.key().node),
        );
        crate::perform(
            move || feed(d.with_conn_retry(|c| c.activity(&workdir, &key))),
            move |f| Msg::View(ViewMsg::Activity(session, f)),
        )
    }
}

/// The daemon's answer → what the tab shows; None: an unknown session or no transcript yet.
fn feed(r: anyhow::Result<serde_json::Value>) -> Option<ActivityFeed> {
    match r {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => Some(ActivityFeed::OldDaemon),
        Err(_) => None,
        Ok(v) => serde_json::from_value::<Option<Activity>>(v)
            .ok()?
            .map(|a| ActivityFeed::Turns(Box::new(a))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_protocol::DaemonError;

    #[test]
    fn an_old_daemon_is_told_apart_from_no_transcript() {
        let old = DaemonError {
            code: None,
            message: "unknown variant `activity`, expected one of `list`".into(),
        };
        assert_eq!(feed(Err(old.into())), Some(ActivityFeed::OldDaemon));
        assert_eq!(feed(Err(anyhow::anyhow!("connection refused"))), None);
        assert_eq!(feed(Ok(serde_json::Value::Null)), None, "no transcript yet");
        assert_eq!(
            feed(Ok(serde_json::json!({"turns": []}))),
            Some(ActivityFeed::Turns(Box::default())),
            "a daemon without usage still parses"
        );
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_400), "12.4K");
        assert_eq!(tokens(69_300_000), "69.3M");
    }
}
