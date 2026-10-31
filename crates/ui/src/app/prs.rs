//! PR screen state and actions: Merge (confirm, then the mutation), Review / Open (browser),
//! Send log (the failed job's tail as input to the session).

use crate::keys_table::Action;
use crate::views::adapt;
use crate::*;
use protoagent_core::github::{self, Status};
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::components::PrView;
use protoagent_ui_lib::model::PrState;
use protoagent_ui_lib::termw::input::paste_bytes;

/// Lines of a CI log sent to the agent.
const LOG_LINES: usize = 150;

#[derive(Default)]
pub struct PrsUi {
    pub query: String,
    /// showing the Merged side
    pub merged: bool,
    /// cursor in `App::pr_rows`
    pub sel: usize,
}

impl App {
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

    pub(crate) fn handle_prs(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::OpenPrs { path, id } => {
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
                let Some(c) = self.gh.client.clone() else {
                    self.push_event("GitHub is not connected", None);
                    return Task::none();
                };
                let u = url.clone();
                return perform(
                    move || github::pr_detail(&c, &u),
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
                let Some(c) = self.gh.client.clone() else {
                    return Task::none();
                };
                return perform(
                    move || github::merge(&c, &detail),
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
                let Some(c) = self.gh.client.clone() else {
                    self.push_event("GitHub is not connected", None);
                    return Task::none();
                };
                let sid = id.clone();
                return perform(
                    move || send_log(&c, &url, &sid),
                    move |r| Msg::Done(r, Some(id)),
                );
            }
            _ => {}
        }
        Task::none()
    }
}

/// Fetches the failed job's log and types its tail into session `id`, then Enter.
fn send_log(c: &github::Client, url: &str, id: &str) -> Result<String, String> {
    let job = github::pr_detail(c, url)?
        .failed_job
        .ok_or("no failed Actions job on the head commit")?;
    let tail = github::log_tail(&github::job_log(c, url, job)?, LOG_LINES);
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
