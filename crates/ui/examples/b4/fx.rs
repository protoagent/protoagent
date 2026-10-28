//! Fixtures and the state model, copied from the data block of docs/ui/mockup/b4.html.
//! The model part (`St`, `Pr`, `needs`) is what stage 2 of REDESIGN.md moves into the app.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum St {
    Run,
    Wait,
    Ready,
    Err,
    Done,
}

impl St {
    /// SYSTEM.md § 7: the one table of session state names
    pub fn label(self) -> &'static str {
        match self {
            St::Run => "running",
            St::Wait => "waiting",
            St::Ready => "ready",
            St::Err => "error",
            St::Done => "done",
        }
    }
    pub fn rank(self) -> u8 {
        match self {
            St::Wait => 0,
            St::Err => 1,
            St::Ready => 2,
            St::Run => 3,
            St::Done => 4,
        }
    }
}

/// PR state as the row shows it (CI failing wins over the review state)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrSt {
    Fail,
    Changes,
    Review,
    Approved,
    Draft,
    Merged,
}

pub const ORDER: [PrSt; 5] = [
    PrSt::Fail,
    PrSt::Changes,
    PrSt::Review,
    PrSt::Approved,
    PrSt::Draft,
];

impl PrSt {
    pub fn label(self) -> &'static str {
        match self {
            PrSt::Draft => "Draft",
            PrSt::Fail => "CI failing",
            PrSt::Changes => "Changes requested",
            PrSt::Review => "Review required",
            PrSt::Approved => "Approved",
            PrSt::Merged => "Merged",
        }
    }
    /// our action and its key (SYSTEM.md § 8)
    pub fn action(self) -> Option<(&'static str, &'static str)> {
        match self {
            PrSt::Fail => Some(("Send log", "L")),
            PrSt::Changes | PrSt::Draft => Some(("Open", "Enter")),
            PrSt::Review => Some(("Review", "R")),
            PrSt::Approved => Some(("Merge", "M")),
            PrSt::Merged => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ci {
    None,
    Ok,
    Fail,
    Run,
}

#[derive(Debug, Clone)]
pub struct Pr {
    pub n: u32,
    pub title: &'static str,
    /// review state; `Fail` is never stored here, CI decides it
    pub s: PrSt,
    pub ci: Ci,
    pub add: u32,
    pub del: u32,
    pub age: String,
    pub who: &'static str,
    pub comments: u32,
}

impl Pr {
    pub fn state(&self) -> PrSt {
        match (self.s, self.ci) {
            (PrSt::Merged, _) => PrSt::Merged,
            (_, Ci::Fail) => PrSt::Fail,
            (s, _) => s,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: &'static str,
    pub pid: &'static str,
    pub name: &'static str,
    pub st: St,
    pub age: &'static str,
    pub why: &'static str,
    pub agent: &'static str,
    pub branch: &'static str,
    pub prs: Option<Vec<Pr>>,
    pub many_prs: bool,
    pub sub: Option<(u32, u32)>,
    pub cpu: u32,
    pub ram: &'static str,
    pub term: &'static str,
    pub answers: &'static [&'static str],
    pub audit: bool,
    pub seen: bool,
}

pub struct Project {
    pub id: &'static str,
    pub name: &'static str,
    pub path: &'static str,
    pub pinned: bool,
}

pub const CORES: u32 = 16;
pub const ME: &str = "mikeshukshin";

pub fn projects() -> Vec<Project> {
    let p = |id, name, path, pinned| Project {
        id,
        name,
        path,
        pinned,
    };
    vec![
        p(
            "protoagent",
            "protoagent",
            "~/projects/mike/protoagent · main",
            true,
        ),
        p(
            "meta",
            "cancore-meta",
            "~/projects/cancore-meta · dev",
            false,
        ),
        p("general", "General", "~ · one-off questions", false),
        p("xyro", "xyro", "~/projects/xyro · main", false),
    ]
}

const Q_CC: &str = "<g>● Update(crates/ui/src/views.rs)</g>\n  ⎿  Updated <b>crates/ui/src/views.rs</b> with 42 additions and 9 removals\n\n● Теперь прогоню тесты и clippy по UI.\n\n<q><b>Bash command</b>\n\n  <c>cargo clippy -p protoagent-ui --all-targets -- -D warnings</c>\n  Lint the UI crate\n\n<b>Do you want to proceed?</b>\n<s>❯ 1. Yes</s>\n  2. Yes, and don't ask again for cargo clippy commands\n  3. No, and tell Claude what to do differently (esc)</q>";
const Q_WT: &str = "● Тест удаления грязного worktree проходит. Остался вопрос по поведению.\n\n<q>  Если в ветке задания есть коммиты, которых нет на remote,\n  сейчас worktree <b>остаётся</b> на диске. Варианты:\n\n  <b>A.</b> оставить как есть и писать причину в лог\n  <b>B.</b> спрашивать пользователя в UI перед удалением\n  <b>C.</b> пушить ветку и удалять worktree</q>";
const Q_MG: &str = "<g>● Write(migrations/0042_events_v2.sql)</g>\n  ⎿  Wrote 64 lines\n\n● Миграция готова. Для проверки нужно применить её к dev-базе.\n\n<q><b>Bash command</b>\n\n  <c>psql $DEV_DATABASE_URL -f migrations/0042_events_v2.sql</c>\n  Apply migration to the dev database\n\n<b>Do you want to proceed?</b>\n<s>❯ 1. Yes</s>\n  2. Yes, and don't ask again for psql commands\n  3. No, and tell Claude what to do differently (esc)</q>";
const T_SSH: &str = "$ ssh-add ~/.ssh/id_ed25519\n<b>Could not open a connection to your authentication agent.</b>\n$ eval $(ssh-agent -s)\n<b>ssh-agent: /run/user/1000/ssh-agent.sock: Permission denied</b>";
pub const T_RC: &str = "<g>● Read(crates/daemon/src/registry.rs)</g>\n  ⎿  Read 412 lines\n\n● Счётчики CPU берутся из cgroup <c>cpu.stat</c>, добавлю\n  накопление по запускам в stats.json.\n\n<g>● Update(crates/core/src/stats.rs)</g>\n  ⎿  Updated with 58 additions and 3 removals\n\n<o>✻ Brewing… (1m 12s · ↓ 2.1k tokens)</o>";

pub fn sessions() -> Vec<Session> {
    let base = Session {
        id: "",
        pid: "protoagent",
        name: "",
        st: St::Run,
        age: "",
        why: "",
        agent: "claude",
        branch: "",
        prs: None,
        many_prs: false,
        sub: None,
        cpu: 0,
        ram: "—",
        term: "",
        answers: &[],
        audit: false,
        seen: false,
    };
    vec![
        Session {
            id: "cc",
            name: "Командный центр для терминала",
            st: St::Wait,
            age: "2m",
            why: "Wants to run cargo clippy -p protoagent-ui",
            branch: "pa/command-center",
            many_prs: true,
            sub: Some((2, 3)),
            cpu: 3,
            ram: "2.3 GB",
            term: Q_CC,
            answers: &[
                "Yes",
                "Yes, don't ask again for cargo clippy",
                "No, tell Claude what to do",
            ],
            ..base.clone()
        },
        Session {
            id: "wt",
            name: "Тесты для worktree",
            st: St::Wait,
            age: "6m",
            why: "Какой вариант выбрать? A / B / C",
            branch: "pa/worktree-tests",
            ram: "410 MB",
            term: Q_WT,
            answers: &["A", "B", "C"],
            ..base.clone()
        },
        Session {
            id: "rc",
            name: "Отслеживание затрат ресурсов",
            st: St::Run,
            age: "12m",
            why: "Edit crates/core/src/stats.rs",
            branch: "pa/resource-costs",
            sub: Some((0, 2)),
            cpu: 412,
            ram: "176 MB",
            term: T_RC,
            ..base.clone()
        },
        Session {
            id: "wp",
            name: "Задержка при наборе в Warp",
            st: St::Ready,
            age: "1h",
            why: "PR #47 review required",
            branch: "pa/warp-latency",
            prs: Some(vec![Pr {
                n: 47,
                title: "Batch PTY writes",
                s: PrSt::Review,
                ci: Ci::Ok,
                add: 18,
                del: 6,
                age: "1h".into(),
                who: "",
                comments: 0,
            }]),
            ram: "96 MB",
            ..base.clone()
        },
        Session {
            id: "ap",
            name: "Запуск приложения",
            st: St::Done,
            age: "3h",
            why: "No changes",
            agent: "opencode",
            branch: "main",
            ..base.clone()
        },
        Session {
            id: "mg",
            pid: "meta",
            name: "Миграция схемы событий",
            st: St::Wait,
            age: "1m",
            why: "Wants to run psql -f migrations/0042_events_v2.sql",
            branch: "pa/events-v2",
            cpu: 1,
            ram: "520 MB",
            term: Q_MG,
            answers: &[
                "Yes",
                "Yes, don't ask again for psql",
                "No, tell Claude what to do",
            ],
            ..base.clone()
        },
        Session {
            id: "au",
            pid: "meta",
            name: "Аудит PR команды",
            st: St::Run,
            age: "8m",
            why: "Reviewing cancore/web#819",
            branch: "main",
            audit: true,
            sub: Some((4, 6)),
            cpu: 22,
            ram: "310 MB",
            ..base.clone()
        },
        Session {
            id: "idx",
            pid: "meta",
            name: "Индексы для отчётов",
            st: St::Run,
            age: "4m",
            why: "Bash cargo test -p reports",
            agent: "opencode",
            branch: "pa/report-indexes",
            cpu: 96,
            ram: "240 MB",
            ..base.clone()
        },
        Session {
            id: "ssh",
            pid: "general",
            name: "Почему не стартует ssh-agent",
            st: St::Err,
            age: "40s",
            why: "Exited with code 1 after 40s",
            branch: "~",
            term: T_SSH,
            ..base
        },
    ]
}

fn age_sec(a: &str) -> u64 {
    let (n, u) = a.split_at(a.len().saturating_sub(1));
    let k = match u {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => 0,
    };
    n.parse::<u64>().unwrap_or(0) * k
}

pub fn needs_me(s: &Session) -> bool {
    matches!(s.st, St::Wait | St::Err) || (s.st == St::Ready && !s.seen)
}

/// SYSTEM.md § 5: the one definition, ordered waiting > error > ready, longest waiting first
pub fn needs(all: &[Session]) -> Vec<usize> {
    let mut v: Vec<usize> = (0..all.len()).filter(|&i| needs_me(&all[i])).collect();
    v.sort_by(|&a, &b| {
        let (a, b) = (&all[a], &all[b]);
        a.st.rank()
            .cmp(&b.st.rank())
            .then(age_sec(b.age).cmp(&age_sec(a.age)))
    });
    v
}

const TITLES: &[&str] = &[
    "Five session states",
    "Agent icons instead of names",
    "Peek: answer a waiting agent inline",
    "Attention queue",
    "Rail: project → sessions tree",
    "UI: show when an agent is working vs waiting",
    "Notifications off by default",
    "Artifact cards with kind filter",
    "GitHub PR/issue status badges",
    "Kitty keyboard encoder",
    "Worktree per assignment",
    "Inspector scrolls on overflow",
    "PR stack summary",
    "Project reorder by drag",
    "Pin projects to the top",
    "Through-going hotkeys",
    "Daemon: OSC 9 notifications",
    "Hooks: protoagent notify",
    "Archive removes worktree",
    "Auto-archive on merge",
    "Diff panel with line comments",
    "Send CI log to agent",
    "Ready-to-merge checklist",
    "Session tree for forks",
    "Theme tokens",
    "Geist for UI text",
    "Status bar totals",
    "Waiting pane ring",
    "OSC 9;4 progress bar",
    "Compact density mode",
    "Search across sessions",
    "Command palette actions",
    "Settings: per-project agent",
    "Budget presets",
    "cgroup cpu.weight",
    "Snapshot history trim",
    "Home from watch",
    "Termworker without polling",
    "Release artifacts in CI",
    "Packaging: AppImage",
    "Fleet: node pairing",
    "Fleet: TLS transport",
    "Fleet: node rail",
    "Docs: UI research",
    "Docs: mockup variants",
    "Fix flaky daemon lock test",
    "Clippy 1.99 lints",
];

/// the mockup's PR stack for the "cc" session: 10 or 47 PRs
pub fn make_prs(total: u32) -> Vec<Pr> {
    let (m, fail, ch, rv, ok, dr) = if total == 10 {
        (5, 1, 1, 1, 2, 0)
    } else {
        (31, 3, 2, 7, 3, 1)
    };
    let mut out: Vec<Pr> = Vec::new();
    let mut n = 101 - total;
    let mut push = |out: &mut Vec<Pr>, s, ci, age: String, who, comments| {
        let i = out.len() as u32;
        out.push(Pr {
            n,
            title: TITLES[i as usize % TITLES.len()],
            s,
            ci,
            add: 20 + (i * 37) % 380,
            del: 3 + (i * 13) % 90,
            age,
            who,
            comments,
        });
        n += 1;
    };
    for i in 0..m {
        push(&mut out, PrSt::Merged, Ci::Ok, format!("{}h", i + 1), "", 0);
    }
    for _ in 0..fail {
        push(&mut out, PrSt::Review, Ci::Fail, "6m".into(), "", 0);
    }
    for i in 0..ch {
        push(
            &mut out,
            PrSt::Changes,
            Ci::Ok,
            format!("{}m", 20 + i * 5),
            "AK",
            2 + i,
        );
    }
    for i in 0..rv {
        let ci = if i % 3 == 0 { Ci::Run } else { Ci::Ok };
        push(
            &mut out,
            PrSt::Review,
            ci,
            format!("{}m", 10 + i * 7),
            "",
            0,
        );
    }
    for _ in 0..ok {
        push(&mut out, PrSt::Approved, Ci::Ok, "1h".into(), "MS", 0);
    }
    for _ in 0..dr {
        push(&mut out, PrSt::Draft, Ci::None, "2d".into(), "", 0);
    }
    out
}

pub fn prs_of(s: &Session, total: u32) -> Vec<Pr> {
    if s.many_prs {
        make_prs(total)
    } else {
        s.prs.clone().unwrap_or_default()
    }
}

/// reviewer session: PRs it did not author
pub struct Reviewed {
    pub n: u32,
    pub repo: &'static str,
    pub title: &'static str,
    pub author: &'static str,
    /// 0 approved, 1 changes requested, 2 commented
    pub verdict: u8,
    pub pushed: bool,
    pub merged: bool,
    pub age: String,
}

pub fn reviewed() -> Vec<Reviewed> {
    const REPOS: [&str; 4] = [
        "cancore/api",
        "cancore/web",
        "cancore/contracts",
        "cancore/infra",
    ];
    const AUTHORS: [&str; 6] = [
        "ivanov",
        "petrova",
        "k.smirnov",
        "dmitry-l",
        "olga.v",
        "tsar-bomba",
    ];
    const T: [&str; 6] = [
        "Add rate limiter to /orders",
        "Fix race in settlement worker",
        "Bump viem to 2.21",
        "Refactor fee calculator",
        "Arbitrum HTLC refund path",
        "Retry policy for RPC calls",
    ];
    [0u8, 1, 1, 2, 0, 1]
        .iter()
        .enumerate()
        .map(|(i, &v)| Reviewed {
            n: 812 + i as u32 * 7,
            repo: REPOS[i % 4],
            title: T[i],
            author: AUTHORS[i % 6],
            verdict: v,
            pushed: i == 1 || i == 3,
            merged: i == 4,
            age: format!("{}h", i * 2 + 1),
        })
        .collect()
}

/// (agent, title, id, when, is a fork)
pub const HIST: &[(&str, &str, &str, &str, bool)] = &[
    (
        "claude",
        "Задержка при наборе текста в Warp",
        "7e5555eb-651b",
        "live",
        false,
    ),
    (
        "claude",
        "Задержка при наборе · fork",
        "49ebcef2-7fdd",
        "yesterday",
        true,
    ),
    (
        "claude",
        "Конфликт в PR protoagent #6",
        "12e6243b-fd43",
        "yesterday",
        false,
    ),
    (
        "claude",
        "Дублирование сессий при спаме",
        "55bcb339-73f4",
        "2 days ago",
        false,
    ),
    (
        "opencode",
        "Update command request",
        "ses_e96951c71",
        "3 days ago",
        false,
    ),
    (
        "claude",
        "Замена видеокарты на RTX 3090",
        "6aef6230-5acc",
        "4 days ago",
        false,
    ),
];

/// (name, agent, prompt, starred, live session)
pub const ROLES: &[(&str, &str, &str, bool, Option<&str>)] = &[
    ("Test writer", "claude", "Покрывай тестами изменения в текущей ветке. Сначала интеграционные тесты демона, затем юнит-тесты.", true, Some("wt")),
    ("Resource tracker", "claude", "Следи за затратами CPU/RAM сессий, собирай статистику по запускам в stats.json и предлагай лимиты.", true, Some("rc")),
    ("PR reviewer", "claude", "Проверь открытые PR проекта: корректность, тесты, CLAUDE.md. Оставляй ревью через gh pr review, не мержи.", true, None),
    ("Release manager", "claude", "Собери changelog с прошлого тега, проверь CI на main, подготовь тег и черновик релиза.", true, None),
    ("Refactor: UI", "claude", "Дроби большие функции в crates/ui, логику не меняй. Один PR на домен.", false, None),
    ("Docs keeper", "opencode", "Синхронизируй docs/components с кодом после каждого мержа в main.", false, None),
];

/// keymap: every hint is rendered from this table (SYSTEM.md § 8)
pub const KEYS: &[(&str, &str, &str)] = &[
    ("Navigate", "Alt ↑↓", "Previous / next session"),
    ("Navigate", "Ctrl 1–0", "Session by number"),
    ("Navigate", "Ctrl ⇧ J", "Next that needs you"),
    ("Navigate", "Ctrl ⇧ K", "Previous that needs you"),
    ("Selected session", "Space", "Peek"),
    ("Selected session", "Ctrl T", "Open terminal"),
    ("Selected session", "Ctrl I", "Show / hide inspector"),
    ("Selected session", "Esc", "Close"),
    ("Peek", "1 2 3", "Pick an answer"),
    ("Peek", "Enter", "Send the reply"),
    ("Pull requests", "M", "Merge"),
    ("Pull requests", "R", "Review"),
    ("Pull requests", "L", "Send CI log to agent"),
    ("Pull requests", "Enter", "Open"),
    ("App", "Ctrl P", "Search"),
    ("App", "?", "This list"),
];

pub fn key_of(action: &str) -> &'static str {
    KEYS.iter()
        .find(|k| k.2 == action)
        .map(|k| k.1)
        .expect("every hint names an action from KEYS")
}

/// Terminal text in the mockup's markup: <g> grey, <b> bold, <c> command, <o> dim,
/// <s> selected option, <q> the question box (spans whole lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seg {
    Plain,
    Grey,
    Bold,
    Cmd,
    Dim,
    Sel,
}

pub struct TermLine {
    pub ask: bool,
    pub segs: Vec<(Seg, String)>,
}

pub fn parse_term(src: &str) -> Vec<TermLine> {
    let mut lines = vec![TermLine {
        ask: false,
        segs: vec![],
    }];
    let (mut ask, mut seg) = (false, Seg::Plain);
    let mut rest = src;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('<') {
            let end = r.find('>').expect("tags are closed in fixtures");
            let tag = &r[..end];
            rest = &r[end + 1..];
            match tag {
                "q" => {
                    ask = true;
                    lines.last_mut().expect("one line").ask = true;
                }
                "/q" => ask = false,
                "g" => seg = Seg::Grey,
                "b" => seg = Seg::Bold,
                "c" => seg = Seg::Cmd,
                "o" => seg = Seg::Dim,
                "s" => seg = Seg::Sel,
                _ => seg = Seg::Plain,
            }
            continue;
        }
        let stop = rest.find(['<', '\n']).unwrap_or(rest.len());
        if stop > 0 {
            lines
                .last_mut()
                .expect("one line")
                .segs
                .push((seg, rest[..stop].to_string()));
            rest = &rest[stop..];
        } else {
            rest = &rest[1..];
            lines.push(TermLine { ask, segs: vec![] });
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_me_order() {
        let s = sessions();
        let ids: Vec<&str> = needs(&s).iter().map(|&i| s[i].id).collect();
        // waiting (longest first), then error, then unseen ready
        assert_eq!(ids, ["wt", "cc", "mg", "ssh", "wp"]);
    }

    #[test]
    fn term_markup() {
        let l = parse_term("a <b>x</b>\n<q>q1\n<s>q2</s></q>\nz");
        assert_eq!(l.len(), 4);
        assert!(!l[0].ask && l[1].ask && l[2].ask && !l[3].ask);
        assert_eq!(l[0].segs[1], (Seg::Bold, "x".into()));
        assert_eq!(l[2].segs[0].0, Seg::Sel);
    }
}
