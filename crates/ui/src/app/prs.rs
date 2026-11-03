//! PR screen state and actions: Merge (confirm, then the mutation), Review / Open (browser),
//! Send log (the failed job's tail as input to the session).

use crate::keys_table::Action;
use crate::views::adapt;
use crate::*;
use protoagent_core::github::{self, Relation, Status};
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::components::PrView;
use protoagent_ui_lib::model::PrState;
use protoagent_ui_lib::termw::input::paste_bytes;
use std::collections::HashSet;

/// Lines of a CI log sent to the agent.
const LOG_LINES: usize = 150;

#[derive(Default)]
pub struct PrsUi {
    pub query: String,
    /// showing the Merged side
    pub merged: bool,
    /// cursor in `App::pr_rows`
    pub sel: usize,
    /// PR urls whose CI log is on its way: a second press must not send it again
    pub sending: HashSet<String>,
}

impl App {
    /// The session's authored PRs, as in the inspector: PRs it only viewed offer no Merge.
    fn session_pr_views(&self, id: &str) -> Vec<(PrView, &Status)> {
        let Some(a) = self
            .states
            .values()
            .flat_map(|p| &p.assignments)
            .find(|a| a.id == id)
        else {
            return Vec::new();
        };
        self.session_prs(a)
            .into_iter()
            .filter(|s| self.pr_class(a, s).relation == Relation::Authored)
            .filter_map(|s| Some((adapt::pr_view(s)?, s)))
            .collect()
    }

    /// (open, merged) of the session.
    pub fn pr_counts(&self, id: &str) -> (usize, usize) {
        let all = self.session_pr_views(id);
        let merged = all
            .iter()
            .filter(|(v, _)| v.review == PrState::Merged)
            .count();
        (all.len() - merged, merged)
    }

    /// The rows on screen: current side, search, most urgent first, newest first.
    pub fn pr_rows(&self, id: &str) -> Vec<(PrView, &Status)> {
        let mut rows: Vec<_> = self
            .session_pr_views(id)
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
        let Screen::Prs(_, id) = &self.screen else {
            return None;
        };
        let rows = self.pr_rows(id);
        let (v, st) = rows.get(self.prs.sel)?;
        match action {
            Action::Merge | Action::SendCiLog => {
                let want = if action == Action::Merge {
                    PrState::Approved
                } else {
                    PrState::CiFailing
                };
                (v.state() == want && !adapt::action_off(v, st))
                    .then(|| adapt::pr_action(v, st, id))
            }
            _ => Some(Msg::OpenUrl(st.url.clone())),
        }
    }

    /// The closing Enter of a log would pick the highlighted answer of the session's menu.
    fn answering(&self, id: &str) -> bool {
        self.find(id)
            .is_some_and(|(p, a)| p.dot_status(a) == data::SessionState::Waiting)
    }

    pub(crate) fn handle_prs(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::OpenPrs { path, id } => {
                self.set_overlay(Overlay::Closed);
                self.selected = Some((path.clone(), id.clone()));
                self.screen = Screen::Prs(path, id);
                self.prs = PrsUi::default();
            }
            Msg::PrQuery(q) => {
                self.prs.query = q;
                self.prs.sel = 0;
            }
            Msg::PrMergedTab(m) => {
                self.prs.merged = m;
                self.prs.sel = 0;
            }
            Msg::PrSelect(i) => self.prs.sel = i,
            Msg::PrMove(d) => {
                if let Screen::Prs(_, id) = &self.screen {
                    let last = self.pr_rows(id).len().saturating_sub(1) as i32;
                    self.prs.sel = (self.prs.sel as i32 + d).clamp(0, last) as usize;
                }
            }
            Msg::PrMerge(url) => {
                let gh = match self.gh_actor() {
                    Ok(g) => g,
                    Err(e) => {
                        self.push_event(e, None);
                        return Task::none();
                    }
                };
                let u = url.clone();
                return perform(
                    move || match gh {
                        None => node(|c| protoagent_core::daemon::github_pr(c, &u)),
                        Some(c) => github::pr_detail(&c, &u),
                    },
                    move |r| Msg::PrMergeReady(url, r),
                );
            }
            Msg::PrMergeReady(url, r) => match r.and_then(|d| match d.merge_blocker() {
                Some(why) => Err(why),
                None => Ok(d),
            }) {
                Ok(detail) => {
                    let found = self
                        .gh
                        .cache
                        .values()
                        .flat_map(|e| &e.prs)
                        .find(|s| s.url == url);
                    self.modal = Some(modal::Kind::Merge {
                        number: found.map_or(0, |s| s.number as u32),
                        title: found.map_or_else(|| url.clone(), |s| s.title.clone()),
                        url,
                        detail,
                    });
                }
                Err(e) => self.push_event(&format!("can't merge: {e}"), None),
            },
            Msg::PrMergeConfirm(url, detail) => {
                self.modal = None;
                let gh = match self.gh_actor() {
                    Ok(g) => g,
                    Err(e) => {
                        self.push_event(e, None);
                        return Task::none();
                    }
                };
                let u = url.clone();
                return perform(
                    move || match gh {
                        None => {
                            node(|c| protoagent_core::daemon::github_merge(c, &u, &detail.head_oid))
                        }
                        Some(c) => github::merge(&c, &detail),
                    },
                    move |r| Msg::PrMerged(url, r),
                );
            }
            Msg::PrMerged(url, r) => match r {
                Ok(()) => {
                    // refetch on the next poll
                    for e in self.gh.cache.values_mut() {
                        if e.prs.iter().any(|s| s.url == url) {
                            e.fetched_at = 0;
                        }
                    }
                    self.push_event(&format!("merged {url}"), None);
                }
                Err(e) => self.push_event(&format!("merge failed: {e}"), None),
            },
            Msg::PrSendLog { url, id } => {
                if self.answering(&id) {
                    self.push_event("the session is waiting for an answer: log not sent", None);
                    return Task::none();
                }
                let gh = match self.gh_actor() {
                    Ok(g) => g,
                    Err(e) => {
                        self.push_event(e, None);
                        return Task::none();
                    }
                };
                if !self.prs.sending.insert(url.clone()) {
                    return Task::none();
                }
                let (u, sid) = (url.clone(), id.clone());
                return perform(
                    move || send_log(gh, &u, &sid),
                    move |r| Msg::PrLogSent(url, id, r),
                );
            }
            Msg::PrLogSent(url, id, r) => {
                self.prs.sending.remove(&url);
                return Task::done(Msg::Done(r, Some(id)));
            }
            _ => {}
        }
        Task::none()
    }
}

impl App {
    /// Who runs a GitHub action: the node (None) when it answers `github` polls, else the
    /// window's own client. shortcut: the local client goes with remote nodes (M6 stage 4).
    fn gh_actor(&self) -> Result<Option<github::Client>, &'static str> {
        if self.gh.via_node {
            return Ok(None);
        }
        self.gh
            .client
            .clone()
            .map(Some)
            .ok_or("GitHub is not connected")
    }
}

/// One call to the daemon, its error as text.
fn node<T>(f: impl FnOnce(&mut Connection) -> anyhow::Result<T>) -> Result<T, String> {
    Connection::connect()
        .and_then(|mut c| f(&mut c))
        .map_err(|e| format!("{e:#}"))
}

/// Fetches the failed job's log (the node does, or the local client `c`) and types its tail
/// into session `id`, then Enter.
fn send_log(c: Option<github::Client>, url: &str, id: &str) -> Result<String, String> {
    let github::CiLog { job, tail } = match c {
        None => node(|n| protoagent_core::daemon::github_ci_log(n, url, LOG_LINES as u32))?,
        Some(c) => github::ci_log(&c, url, LOG_LINES)?,
    };
    let text = format!("CI job {job} failed on {url}. Last lines of its log:\n{tail}\n");
    let e = |x: anyhow::Error| format!("{x:#}");
    let mut conn = Connection::connect().map_err(e)?;
    // shortcut: always bracketed, the session may have no open terminal to ask; without it
    // every log line would be submitted on its own
    conn.input(id, &paste_bytes(&text, true)).map_err(e)?;
    // Enter as its own write, or the TUI takes it as part of the paste
    std::thread::sleep(std::time::Duration::from_millis(200));
    conn.input(id, b"\r").map_err(e)?;
    Ok(format!("sent CI log of job {job} to the agent"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::store::Assignment;
    use protoagent_protocol::SessionInfo;

    #[test]
    fn finished_log_can_be_sent_again() {
        let mut app = App::default();
        app.prs.sending.insert("u".into());
        let _ = app.handle_prs(Msg::PrLogSent("u".into(), "s".into(), Ok(String::new())));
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
        p.daemon_status.push(SessionInfo {
            name: "s".into(),
            status: protoagent_protocol::Status::Running,
            waiting_since: "2026-10-27T10:00:00Z".into(),
            ..Default::default()
        });
        app.states.insert("/p".into(), p);
        assert!(app.answering("s"));
        assert!(!app.answering("other"));
    }
}
