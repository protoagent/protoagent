//! Resources tab: live CPU/RAM/disk of the session, its totals and limits.

use super::*;
use iced::widget::column;

pub(in crate::views) fn mb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.1} GB", kb as f64 / 1024.0 / 1024.0)
    } else {
        format!("{} MB", kb / 1024)
    }
}

/// Output size: KB up to a megabyte, then MB.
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

fn kv<'a>(k: &str, v: String) -> El<'a> {
    row![
        t(k.to_string(), T_BODY, FG_2),
        space::horizontal(),
        t(v, T_BODY, FG)
    ]
    .padding([theme::SP_XS, 0.0])
    .into()
}

fn h5<'a>(s: &str, first: bool) -> El<'a> {
    container(label(s.to_string()))
        .padding(Padding {
            top: if first { 0.0 } else { SP4 },
            bottom: SP2,
            ..Padding::ZERO
        })
        .into()
}

fn storage_section_title(kind: protoagent_core::agent::AgentKind) -> &'static str {
    use protoagent_core::agent::AgentKind;
    match kind {
        AgentKind::Claude => "Claude storage",
        AgentKind::Agy => "Agy storage",
        AgentKind::Codex => "Codex storage",
        AgentKind::Opencode => "OpenCode storage",
        AgentKind::Generic => "Agent storage",
    }
}

fn entry_open_target(entry: &protoagent_protocol::StorageEntry) -> String {
    if entry.is_dir {
        return entry.path.clone();
    }
    std::path::Path::new(&entry.path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| entry.path.clone())
}

pub(super) fn resources<'a>(
    p: &'a ProjectState,
    a: &'a Assignment,
    latency_ms: Option<u64>,
) -> El<'a> {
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
    let budget = Msg::Modal(ModalMsg::Budget {
        project: p.key(),
        session: p.key().session(&a.id),
    });

    // ── now: the process with all its children
    let mut col = column![h5("Now · agent + all child processes", true)];
    match running {
        Some(i) => col = running_rows(col, i, limit.as_deref(), limit_kb, peak),
        None => col = col.push(t("not running", T_BODY, FG_3)),
    }
    if let Some(ms) = latency_ms {
        col = col.push(kv("Node latency", format!("{ms} ms")));
    }

    // ── totals of the session
    let cpu_run = running.map(|i| i.cpu_ms).unwrap_or(0);
    let cpu_total = p.cpu_hist.get(&a.id).copied().unwrap_or(0) + cpu_run;
    col = col
        .push(h5("Totals", false))
        .push(kv("CPU time, all runs", duration(cpu_total)))
        .push(kv("RAM peak", if peak > 0 { mb(peak) } else { "—".into() }))
        .push(kv(
            "Stored data (log, artifacts, stats)",
            bytes(p.data_bytes.get(&a.id).copied().unwrap_or(0)),
        ));
    let node = &p.key().node;
    let open_dir = |dir: String| {
        if node.is_local() {
            Msg::Window(WindowMsg::OpenUrl(dir))
        } else {
            Msg::Files(crate::FilesMsg::OpenAt(node.clone(), dir))
        }
    };
    let storage: &[protoagent_protocol::StorageEntry] = live
        .map(|i| i.storage.as_slice())
        .filter(|s| !s.is_empty())
        .or_else(|| p.storage.get(&a.id).map(Vec::as_slice))
        .unwrap_or(&[]);
    if storage.is_empty() {
        if let Some(i) = live.filter(|i| !i.tmp_dir.is_empty()) {
            col = col.push(kv("Temp folder", bytes(i.tmp_bytes))).push(
                area(
                    fit(i.tmp_dir.clone(), T_META, FG_2, MONO),
                    false,
                    open_dir(i.tmp_dir.clone()),
                )
                .width(Length::Fill),
            );
        }
    }

    // the daemon's cwd is set for any worktree session; the assignment field may be empty
    let wt = live
        .map(|i| i.cwd.as_str())
        .filter(|c| !c.is_empty())
        .unwrap_or(&a.worktree);
    if !wt.is_empty() {
        let n = live.map_or(0, |i| i.worktree_bytes);
        col = col
            .push(kv("Worktree", if n > 0 { bytes(n) } else { "—".into() }))
            .push(
                area(
                    fit(wt.to_string(), T_META, FG_2, MONO),
                    false,
                    open_dir(wt.to_string()),
                )
                .width(Length::Fill),
            );
    }

    if !storage.is_empty() {
        let kind = protoagent_core::agent::AgentKind::from_name(&a.agent);
        col = col.push(h5(storage_section_title(kind), false));
        for entry in storage {
            col = col.push(kv(&entry.label, bytes(entry.bytes))).push(
                area(
                    fit(entry.path.clone(), T_META, FG_2, MONO),
                    false,
                    open_dir(entry_open_target(entry)),
                )
                .width(Length::Fill),
            );
        }
    }

    // ── limits
    col = col.push(h5("Limits", false)).push(kv(
        "RAM limit",
        limit.clone().unwrap_or_else(|| "none".into()),
    ));
    col = col.push(
        container(btn("Set limits…", Kind::Normal, true, None, budget.clone()))
            .padding(Padding::ZERO.top(SP2)),
    );
    if limit.is_none() && peak > 0 {
        let (_, max) = protoagent_core::store::suggest_budget(peak / 1024);
        col = col.push(
            container(btn(
                &format!("Peak was {} — set a {max} limit?", mb(peak)),
                Kind::Normal,
                true,
                None,
                budget,
            ))
            .padding(Padding::ZERO.top(SP2)),
        );
    }
    col.into()
}

/// CPU, RAM against the limit, disk and processes of the running session.
fn running_rows<'a>(
    mut col: Column<'a, Msg>,
    i: &protoagent_protocol::SessionInfo,
    limit: Option<&str>,
    limit_kb: Option<u64>,
    peak: u64,
) -> Column<'a, Msg> {
    let ram = match limit {
        Some(l) => format!("{} of {l}", mb(i.rss_kb)),
        None => mb(i.rss_kb),
    };
    let denom = limit_kb.unwrap_or(peak.max(1)) as f32;
    let pct = (i.rss_kb as f32 / denom * 100.0).clamp(0.0, 100.0) as u16;
    let meter = boxed(
        frac(
            container(space::horizontal())
                .width(Length::Fill)
                .height(4)
                .style(|_| surface(FG_3, FG_3, R_S)),
            pct,
        ),
        OVERLAY,
        OVERLAY,
        R_S,
    )
    .width(Length::Fill);
    col = col
        .push(kv("CPU", format!("{}% of a core", i.cpu_pct)))
        .push(kv("RAM", ram))
        .push(container(meter).padding([SP1, 0.0]));
    if i.shmem_kb > 0 {
        col = col.push(kv("  of it in /tmp files", mb(i.shmem_kb)));
    }
    col.push(kv(
        "Disk read / written",
        format!("{} / {}", bytes(i.disk_read), bytes(i.disk_write)),
    ))
    .push(kv("Processes", i.pids.to_string()))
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
