//! The new-session dialog.

use super::*;

impl App {
    /// The new-session dialog: filter, pick, setup step and start.
    pub(in crate::app::fleet) fn handle_new_session(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::NewOpen => {
                self.palette.close();
                let cur = self.current_project();
                let sel = self
                    .new_session_rows("")
                    .iter()
                    .position(|w| Some(&w.project) == cur.as_ref())
                    .unwrap_or(0);
                self.fl.dialog = Some(Dialog::NewSession {
                    filter: String::new(),
                    sel,
                    setup: None,
                });
                return iced::widget::operation::focus(NEW_INPUT);
            }
            FleetMsg::NewFilter(f) => {
                if let (Some(a), _) = self.split_new_query(&f) {
                    self.launch.set_agent(a);
                }
                if let Some(Dialog::NewSession { filter, sel, .. }) = &mut self.fl.dialog {
                    *filter = f;
                    *sel = 0;
                }
            }
            FleetMsg::NewPick(i) => {
                if let Some(Dialog::NewSession { sel, .. }) = &mut self.fl.dialog {
                    *sel = i;
                }
            }
            FleetMsg::NewStart => {
                let Some(Dialog::NewSession { filter, sel, .. }) = &self.fl.dialog else {
                    return Task::none();
                };
                let rows = self.new_session_rows(filter);
                let Some(w) = rows.get(*sel).filter(|w| w.live) else {
                    return Task::none();
                };
                let msg = Msg::Session(SessionMsg::NewAdhoc {
                    project: w.project.clone(),
                    agent: self.launch.agent.clone(),
                });
                self.fl.dialog = None;
                return Task::done(msg);
            }
            FleetMsg::NewSetup(open) => {
                let pick = self.new_session_pick().map(|w| w.project);
                if let Some(Dialog::NewSession { setup, .. }) = &mut self.fl.dialog {
                    match (open, setup.is_some()) {
                        (true, false) => {
                            if let Some(project) = pick {
                                *setup = Some(0);
                                return self.fetch_agent_catalog(
                                    project.node,
                                    Some(project.path),
                                    false,
                                );
                            }
                        }
                        (false, true) => {
                            *setup = None;
                            return iced::widget::operation::focus(NEW_INPUT);
                        }
                        (false, false) => self.fl.dialog = None,
                        _ => {}
                    }
                }
            }
            FleetMsg::NewCycle(d) => {
                let Some(Dialog::NewSession {
                    setup: Some(at), ..
                }) = self.fl.dialog
                else {
                    return Task::none();
                };
                let mut rows = self.setup_rows();
                // a narrower agent picked with the mouse leaves `at` past its rows
                let at = at.min(rows.len() - 1);
                if let Some(row) = rows.get_mut(at) {
                    let to = (row.cur as i32 + d).clamp(0, row.opts.len() as i32 - 1) as usize;
                    if to != row.cur {
                        let msg = row.opts.swap_remove(to).1;
                        return Task::done(msg);
                    }
                }
            }
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }
}
