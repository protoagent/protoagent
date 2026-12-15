//! PR screen state and actions: Merge (confirm, then the mutation), Review / Open (browser),
//! Send log (the failed job's tail as input to the session).

use crate::keys_table::Action;
use crate::views::adapt;
use crate::Daemon;
use crate::*;
use protoagent_core::github::{self, Relation, Status};
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::components::PrView;
use protoagent_ui_lib::model::PrState;
use protoagent_ui_lib::termw::input::paste_bytes;
use std::collections::HashSet;

/// Lines of a CI log sent to the agent.
const LOG_LINES: usize = 150;

/// Where a PR row's right-click menu is anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrMenuAt {
    Inspector,
    Prs,
    Home,
    Queue,
}

/// PR screen messages, `Msg::Pr`: the list (search, side, cursor) and the row actions.
#[derive(Debug, Clone)]
pub enum PrMsg {
    Open {
        project: ProjectKey,
        session: SessionKey,
    },
    /// Default PR activation: opens in the browser, or in the built-in viewer when Alt is held.
    Click {
        node: NodeId,
        url: String,
        session: Option<SessionKey>,
        workdir: String,
    },
    /// Context menu: open in the built-in PR viewer.
    OpenInViewer {
        node: NodeId,
        url: String,
        session: Option<SessionKey>,
        workdir: String,
    },
    /// Context menu: open in the external browser.
    OpenInBrowser(String),
    /// Context menu: copy the PR URL to the clipboard.
    CopyLink(String),
    /// Right-click context menu on a PR row (`None` closes it).
    Menu(Option<(PrMenuAt, String)>),
    Query(String),
    /// Open (false) / Merged (true) side of the PR screen
    MergedTab(bool),
    Select(usize),
    Move(i32),
    /// M: read the PR afresh, then ask (the node of the session, url)
    Merge(NodeId, String),
    MergeReady(NodeId, String, Result<github::PrDetail, String>),
    MergeConfirm(NodeId, String, github::PrDetail),
    Merged(NodeId, String, Result<(), String>),
    /// L: failed job's log tail into the session
    SendLog {
        url: String,
        session: SessionKey,
    },
    /// the log went out or failed: (PR url, session, result)
    LogSent(String, SessionKey, Result<String, String>),
    /// M or L on a PR it does not apply to: say why in Events
    Blocked(String),
}

#[derive(Default, Debug, PartialEq)]
pub struct PrsUi {
    pub query: String,
    /// showing the Merged side
    pub merged: bool,
    /// cursor in `App::pr_rows`
    pub sel: usize,
    /// PR urls whose CI log is on its way: a second press must not send it again
    pub sending: HashSet<String>,
    /// Open right-click menu on a PR row
    pub menu: Option<(PrMenuAt, String)>,
}

impl App {
    /// The session's authored PRs, as in the inspector: PRs it only viewed offer no Merge.
    fn session_pr_views(&self, session: &SessionKey) -> Vec<(PrView, &Status)> {
        let Some((_, a)) = self.find(session) else {
            return Vec::new();
        };
        let node = &session.node;
        self.session_prs(node, a)
            .into_iter()
            .filter(|s| self.pr_class(node, a, s).relation == Relation::Authored)
            .filter_map(|s| Some((adapt::pr_view(s)?, s)))
            .collect()
    }

    /// (open, merged) of the session.
    pub fn pr_counts(&self, session: &SessionKey) -> (usize, usize) {
        let all = self.session_pr_views(session);
        let merged = all
            .iter()
            .filter(|(v, _)| v.review == PrState::Merged)
            .count();
        (all.len() - merged, merged)
    }

    /// The rows on screen: current side, search, most urgent first, newest first.
    pub fn pr_rows(&self, session: &SessionKey) -> Vec<(PrView, &Status)> {
        let mut rows: Vec<_> = self
            .session_pr_views(session)
            .into_iter()
            .filter(|(v, _)| (v.review == PrState::Merged) == self.prs.merged)
            .filter(|(v, _)| adapt::pr_matches(v, &self.prs.query))
            .collect();
        let order = crate::views::pr_order;
        rows.sort_by_key(|(v, _)| (order(v.state()), std::cmp::Reverse(v.number)));
        rows
    }

    /// M / R / L / Enter on the selected row. M and L work only where the row offers them.
    pub(crate) fn pr_key(&self, action: Action) -> Option<Msg> {
        let Screen::Prs(_, s) = &self.screen else {
            return None;
        };
        let rows = self.pr_rows(s);
        let (v, st) = rows.get(self.prs.sel)?;
        match action {
            Action::Merge | Action::SendCiLog => Some(
                match key_blocked(
                    action,
                    v.state(),
                    adapt::action_off(v, st),
                    st.number,
                    &st.mergeable,
                ) {
                    Some(why) => Msg::Pr(PrMsg::Blocked(why)),
                    None => adapt::pr_action(v, st, s),
                },
            ),
            _ => Some(Msg::Pr(PrMsg::Click {
                node: s.node.clone(),
                url: st.url.clone(),
                session: Some(s.clone()),
                workdir: String::new(),
            })),
        }
    }

    /// The closing Enter of a log would pick the highlighted answer of the session's menu.
    fn answering(&self, session: &SessionKey) -> bool {
        self.find(session)
            .is_some_and(|(p, a)| p.dot_status(a) == data::SessionState::Waiting)
    }

    /// Whether the configured modifier key for opening a PR in the built-in viewer is held.
    pub(crate) fn pr_viewer_mod_held(&self) -> bool {
        if self.prefs.pr_viewer_mod == "ctrl" {
            self.keys.ctrl_held
        } else {
            self.keys.alt_held
        }
    }

    /// Short hint for the PR context menu (`Alt+Click`, `Option+Click`, or `Ctrl+Click`).
    pub(crate) fn pr_viewer_mod_hint(&self) -> &'static str {
        if self.prefs.pr_viewer_mod == "ctrl" {
            "Ctrl+Click"
        } else if crate::MAC {
            "Option+Click"
        } else {
            "Alt+Click"
        }
    }

    pub(crate) fn handle_prs(&mut self, msg: PrMsg) -> Task<Msg> {
        match msg {
            PrMsg::Open { project, session } => {
                self.set_overlay(Overlay::Closed);
                self.selected = Some((project.clone(), session.clone()));
                self.screen = Screen::Prs(project, session);
                self.prs = PrsUi::default();
            }
            PrMsg::Click {
                node,
                url,
                session,
                workdir,
            } => {
                self.prs.menu = None;
                if self.pr_viewer_mod_held() {
                    return self.handle(Msg::PrViewer(PrViewerMsg::Open {
                        node,
                        url,
                        session,
                        workdir,
                    }));
                }
                return self.handle(Msg::Window(WindowMsg::OpenUrl(url)));
            }
            PrMsg::OpenInViewer {
                node,
                url,
                session,
                workdir,
            } => {
                self.prs.menu = None;
                return self.handle(Msg::PrViewer(PrViewerMsg::Open {
                    node,
                    url,
                    session,
                    workdir,
                }));
            }
            PrMsg::OpenInBrowser(url) => {
                self.prs.menu = None;
                return self.handle(Msg::Window(WindowMsg::OpenUrl(url)));
            }
            PrMsg::CopyLink(url) => {
                self.prs.menu = None;
                let ok = super::window::set_clipboard(url);
                let note = if ok {
                    "PR link copied"
                } else {
                    "clipboard unavailable"
                };
                self.push_event(note, None);
            }
            PrMsg::Menu(m) => self.prs.menu = m,
            PrMsg::Query(q) => {
                self.prs.query = q;
                self.prs.sel = 0;
            }
            PrMsg::MergedTab(m) => {
                self.prs.merged = m;
                self.prs.sel = 0;
            }
            PrMsg::Select(i) => self.prs.sel = i,
            PrMsg::Move(d) => {
                if let Screen::Prs(_, s) = &self.screen {
                    let last = self.pr_rows(s).len().saturating_sub(1) as i32;
                    self.prs.sel = (self.prs.sel as i32 + d).clamp(0, last) as usize;
                }
            }
            // the node of the session merges, with its own token
            PrMsg::Blocked(why) => self.push_event(&why, None),
            PrMsg::Merge(node, url) => {
                let (u, d) = (url.clone(), Daemon::for_node(&node));
                return perform(
                    move || call(&d, |c| protoagent_core::client::daemon::github_pr(c, &u)),
                    move |r| Msg::Pr(PrMsg::MergeReady(node, url, r)),
                );
            }
            PrMsg::MergeReady(node, url, r) => match r.and_then(|d| match d.merge_blocker() {
                Some(why) => Err(why),
                None => Ok(d),
            }) {
                Ok(detail) => {
                    let found = self
                        .gh(&node)
                        .cache
                        .values()
                        .flat_map(|e| &e.prs)
                        .find(|s| s.url == url);
                    self.modal = Some(modal::Kind::Merge {
                        node,
                        number: found.map_or(0, |s| s.number as u32),
                        title: found.map_or_else(|| url.clone(), |s| s.title.clone()),
                        url,
                        detail,
                    });
                }
                Err(e) => self.push_event(&format!("can't merge: {e}"), None),
            },
            PrMsg::MergeConfirm(node, url, detail) => {
                self.modal = None;
                let (u, d) = (url.clone(), Daemon::for_node(&node));
                return perform(
                    move || {
                        call(&d, |c| {
                            protoagent_core::client::daemon::github_merge(c, &u, &detail.head_oid)
                        })
                    },
                    move |r| Msg::Pr(PrMsg::Merged(node, url, r)),
                );
            }
            PrMsg::Merged(node, url, r) => match r {
                Ok(()) => {
                    // refetch on the next poll
                    let cache = self.nodes.get_mut(&node).map(|n| &mut n.gh.cache);
                    for e in cache.into_iter().flat_map(|c| c.values_mut()) {
                        if e.prs.iter().any(|s| s.url == url) {
                            e.fetched_at = 0;
                        }
                    }
                    self.push_event(&format!("merged {url}"), None);
                }
                Err(e) => self.push_event(&format!("merge failed: {e}"), None),
            },
            PrMsg::SendLog { url, session } => {
                if self.answering(&session) {
                    self.push_event("the session is waiting for an answer: log not sent", None);
                    return Task::none();
                }
                if !self.prs.sending.insert(url.clone()) {
                    return Task::none();
                }
                let (u, sid) = (url.clone(), session.id.clone());
                let d = Daemon::for_node(&session.node);
                return perform(
                    move || send_log(&d, &u, &sid),
                    move |r| Msg::Pr(PrMsg::LogSent(url, session, r)),
                );
            }
            PrMsg::LogSent(url, session, r) => {
                self.prs.sending.remove(&url);
                return Task::done(Msg::Done(r, Some(session)));
            }
        }
        Task::none()
    }
}

/// One call to the daemon, its error as text.
fn call<T>(d: &Daemon, f: impl FnOnce(&mut Connection) -> anyhow::Result<T>) -> Result<T, String> {
    d.with_conn(f).map_err(|e| format!("{e:#}"))
}

/// The node fetches the failed job's log; its tail is typed into session `id`, then Enter.
fn send_log(d: &Daemon, url: &str, id: &str) -> Result<String, String> {
    let github::CiLog { job, tail } = call(d, |n| {
        protoagent_core::client::daemon::github_ci_log(n, url, LOG_LINES as u32)
    })?;
    let text = format!("CI job {job} failed on {url}. Last lines of its log:\n{tail}\n");
    let e = |x: anyhow::Error| format!("{x:#}");
    d.with_conn(|conn| {
        // shortcut: always bracketed, the session may have no open terminal to ask; without it
        // every log line would be submitted on its own
        conn.input(id, &paste_bytes(&text, true))?;
        // Enter as its own write, or the TUI takes it as part of the paste
        std::thread::sleep(std::time::Duration::from_millis(200));
        conn.input(id, b"\r")?;
        Ok(())
    })
    .map_err(e)?;
    Ok(format!("sent CI log of job {job} to the agent"))
}

/// Why M (merge) or L (send CI log) does not apply to this PR, None when it does.
/// `off`: approved, but GitHub does not call it mergeable.
fn key_blocked(
    action: Action,
    state: PrState,
    off: bool,
    n: u64,
    mergeable: &str,
) -> Option<String> {
    match action {
        Action::Merge if state != PrState::Approved => Some(format!(
            "can't merge #{n}: {}",
            state.label().to_lowercase()
        )),
        Action::Merge if off => Some(format!("can't merge #{n}: mergeable is {mergeable}")),
        Action::SendCiLog if state != PrState::CiFailing => {
            Some(format!("no failed CI to send on #{n}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::store::Assignment;
    use protoagent_protocol::SessionInfo;

    /// M and L on a PR they don't apply to say why instead of doing nothing.
    #[test]
    fn a_key_that_does_not_apply_says_why() {
        let why = |a, s, off| key_blocked(a, s, off, 7, "CONFLICTING");
        assert_eq!(
            why(Action::Merge, PrState::Approved, true).as_deref(),
            Some("can't merge #7: mergeable is CONFLICTING")
        );
        assert_eq!(
            why(Action::Merge, PrState::ReviewRequired, false).as_deref(),
            Some("can't merge #7: review required")
        );
        assert!(why(Action::Merge, PrState::Approved, false).is_none());
        assert!(why(Action::SendCiLog, PrState::Approved, false).is_some());
        assert!(why(Action::SendCiLog, PrState::CiFailing, false).is_none());
        assert!(why(Action::OpenPr, PrState::Draft, false).is_none());
    }

    /// The list messages change `App::prs` alone: not the screen, the selection or ui.json.
    #[test]
    fn list_msgs_touch_only_the_pr_screen_state() {
        let on = |sel| PrsUi {
            sel,
            ..Default::default()
        };
        type Change = fn(&mut PrsUi);
        let cases: [(PrMsg, Change); 4] = [
            (PrMsg::Query("x".into()), |p| {
                p.query = "x".into();
                p.sel = 0
            }),
            (PrMsg::MergedTab(true), |p| {
                p.merged = true;
                p.sel = 0
            }),
            (PrMsg::Select(1), |p| p.sel = 1),
            // no rows: the cursor stays in range
            (PrMsg::Move(1), |p| p.sel = 0),
        ];
        for (msg, change) in cases {
            let screen = Screen::Prs(ProjectKey::local("/p"), SessionKey::local("s"));
            let mut app = App {
                screen: screen.clone(),
                prs: on(2),
                ..App::default()
            };
            let before = app.ui_state();
            let mut want = on(2);
            change(&mut want);
            let _ = app.update(Msg::Pr(msg.clone()));
            assert_eq!(app.prs, want, "{msg:?}");
            assert_eq!(app.screen, screen, "{msg:?}");
            assert_eq!(app.selected, None, "{msg:?}");
            assert_eq!(app.ui_state(), before, "{msg:?}");
        }
    }

    #[test]
    fn finished_log_can_be_sent_again() {
        let mut app = App::default();
        app.prs.sending.insert("u".into());
        let _ = app.handle_prs(PrMsg::LogSent(
            "u".into(),
            SessionKey::local("s"),
            Ok(String::new()),
        ));
        assert!(app.prs.sending.is_empty());
    }

    #[test]
    fn a_waiting_session_gets_no_log() {
        let mut app = App::default();
        let mut p = data::ProjectState::default();
        p.assignments.push(Assignment {
            id: "s".into(),
            ..Default::default()
        });
        std::sync::Arc::make_mut(&mut p.daemon_status).push(SessionInfo {
            name: "s".into(),
            status: protoagent_protocol::Status::Running,
            waiting_since: "2026-10-27T10:00:00Z".into(),
            ..Default::default()
        });
        app.states.insert(ProjectKey::local("/p"), p);
        assert!(app.answering(&SessionKey::local("s")));
        assert!(!app.answering(&SessionKey::local("other")));
    }
}
