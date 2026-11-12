//! Activity tab: the session's transcript as turns of notable steps (`core::activity`).

use super::*;
use crate::ActivityFeed;
use iced::widget::column;
use protoagent_core::activity::{Activity, Origin, Step, Turn, Usage};
use protoagent_ui_lib::pipeline_view::dur;

/// A command this long is where the turn's time went: its duration is shown.
const LONG_SECS: u64 = 10;

pub(super) fn activity<'a>(app: &'a App, session: &SessionKey) -> El<'a> {
    let (all, usage) = match app.activity.get(session) {
        Some(ActivityFeed::Turns(a)) if !a.turns.is_empty() => (&a.turns, &a.usage),
        Some(ActivityFeed::OldDaemon) => {
            let why = "This node's daemon is older than the window: restart it (sessions resume)";
            return fit(why, T_BODY, FG_3, SANS);
        }
        _ => return t("No transcript for this session yet", T_BODY, FG_3).into(),
    };
    // a background task that only woke the agent to say "waiting for the others" is chatter
    let turns: Vec<&Turn> = all
        .iter()
        .filter(|t| t.from != Origin::Task || !t.steps.is_empty())
        .collect();
    column![
        totals(all, usage),
        summary(&turns),
        lhead(format!("Turns {}", turns.len()), None),
        digest(&turns)
    ]
    .spacing(SP1)
    .into()
}

/// Time of all turns (quiet task turns too), how much of it went to commands and to waiting
/// for the person; what the session cost and the tokens behind it.
fn totals<'a>(turns: &'a [Turn], usage: &Usage) -> El<'a> {
    let (mut cmds, mut waited) = (0, 0);
    for s in turns.iter().flat_map(|t| &t.steps) {
        match s {
            Step::Command { secs: Some(s), .. } => cmds += s,
            Step::Ask { secs: Some(s), .. } => waited += s,
            _ => {}
        }
    }
    let total: u64 = turns.iter().map(|t| t.secs).sum();
    let time = |s: u64| -> El<'_> { t(dur(s as i64), T_META, FG_2).into() };
    let mut col = column![lhead("Total time", Some(time(total)))].spacing(SP_XS);
    if cmds > 0 {
        col = col.push(line(
            "$",
            t("Commands", T_META, FG_2).into(),
            Some(time(cmds)),
        ));
    }
    if waited > 0 {
        let label = t("Waiting for you", T_META, FG_2).into();
        col = col.push(line("?", label, Some(time(waited))));
    }
    // no `cost-state` yet (a session that has not finished a request): nothing to show
    if usage.cost_usd > 0.0 || usage.output > 0 {
        let val = |s: String| -> El<'_> { t(s, T_META, FG_2).into() };
        let cached = (usage.input_total() > 0).then(|| {
            let pct = usage.cache_read * 100 / usage.input_total();
            format!("{pct}% from cache")
        });
        col = col
            .push(lhead("Cost", Some(val(format!("${:.2}", usage.cost_usd)))))
            .push(line(
                "↓",
                row![
                    t("Input tokens", T_META, FG_2),
                    t(cached.unwrap_or_default(), T_META, FG_3)
                ]
                .spacing(SP_S)
                .into(),
                Some(val(tokens(usage.input_total()))),
            ))
            .push(line(
                "↑",
                t("Output tokens", T_META, FG_2).into(),
                Some(val(tokens(usage.output))),
            ));
    }
    col.into()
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

/// The whole session: questions, failures and PRs, then the changed files.
fn summary<'a>(turns: &[&'a Turn]) -> El<'a> {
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
    let mut col = column![].spacing(SP1);
    let shipped: Vec<&Step> = all()
        .filter(|s| matches!(s, Step::Pr { .. } | Step::Ask { .. }) || failed(s))
        .collect();
    if !shipped.is_empty() {
        col = col.push(lhead("Asked, failed, shipped", None));
        for s in shipped {
            col = col.push(step_row(s));
        }
    }
    if !files.is_empty() {
        let (a, r) = files.iter().fold((0, 0), |(a, r), f| (a + f.1, r + f.2));
        col = col.push(lhead(
            format!("Changed {}", n(files.len(), "file", "files")),
            Some(diff(a, r, false)),
        ));
        for (file, a, r, created) in files {
            col = col.push(line(
                "✎",
                fit(base(file), T_META, FG, MONO),
                Some(diff(a, r, created)),
            ));
        }
    }
    col.into()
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
    column![
        title,
        t(format!("{at} · {}", dur(turn.secs as i64)), T_META, FG_3)
    ]
    .spacing(SP_XS)
    .into()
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
            let icon: El = match answer {
                None => state_mark(SessionState::Waiting),
                Some(_) => t("?", T_META, FG_2).into(),
            };
            let mut c = column![fit(question.clone(), T_META, FG, SANS)].spacing(SP_XS);
            if let Some(a) = answer {
                c = c.push(fit(format!("→ {a}"), T_META, FG_3, SANS));
            }
            row![
                container(icon).width(SP4).center_x(SP4),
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
    let mut r = row![
        container(t(glyph.to_string(), T_META, FG_3))
            .width(SP4)
            .center_x(SP4),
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
        if !self.layout.inspector_open || self.inspector_tab != InspectorTab::Activity {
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
            move || feed(d.connect().and_then(|mut c| c.activity(&workdir, &key))),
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
            .map(ActivityFeed::Turns),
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
            Some(ActivityFeed::Turns(Activity::default())),
            "a daemon without usage still parses"
        );
        assert_eq!(tokens(950), "950");
        assert_eq!(tokens(12_400), "12.4K");
        assert_eq!(tokens(69_300_000), "69.3M");
    }
}
