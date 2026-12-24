//! The new-session dialog.

use super::*;

impl App {
    /// The new-session dialog: filter, pick, setup step and start.
    pub(in crate::app::fleet) fn handle_new_session(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::NewOpen => {
                self.palette.close();
                let cur = self.current_project();
                let rows = self.new_session_rows("");
                let sel = rows
                    .iter()
                    .position(|w| Some(&w.project) == cur.as_ref())
                    .unwrap_or(0);
                let pick = rows.get(sel).filter(|w| w.live).map(|w| w.project.clone());
                self.fl.dialog = Some(Dialog::NewSession {
                    filter: String::new(),
                    sel,
                    setup: None,
                });
                let focus = iced::widget::operation::focus(NEW_INPUT);
                return match pick {
                    Some(project) => Task::batch([
                        focus,
                        self.ensure_node_config(project.node.clone(), false),
                        self.fetch_agent_catalog(project.node, Some(project.path), false),
                    ]),
                    None => focus,
                };
            }
            FleetMsg::NewFilter(f) => {
                let parsed = self.parse_new_query(&f);
                if let Some(a) = parsed.agent {
                    if a != self.launch.agent {
                        self.launch.set_agent(a);
                    }
                }
                let mut next = self.launch.opts.clone();
                if parsed.worktree {
                    next.worktree = true;
                }
                if let Some(model) = parsed.model {
                    next.model = model;
                }
                if let Some(effort) = parsed.effort {
                    next.effort = effort;
                }
                let sel = self
                    .new_session_rows(&f)
                    .iter()
                    .position(|w| w.live)
                    .unwrap_or(0);
                if let Some(Dialog::NewSession {
                    filter,
                    sel: cur_sel,
                    ..
                }) = &mut self.fl.dialog
                {
                    *filter = f;
                    *cur_sel = sel;
                }
                if next != self.launch.opts {
                    return Task::done(Msg::View(ViewMsg::SetLaunch(next)));
                }
            }
            FleetMsg::NewPick(i) => {
                let prev_node = self.new_session_pick().map(|w| w.project.node);
                if let Some(Dialog::NewSession { sel, .. }) = &mut self.fl.dialog {
                    *sel = i;
                }
                if let Some(w) = self.new_session_pick() {
                    if prev_node.as_ref() != Some(&w.project.node) {
                        return Task::batch([
                            self.ensure_node_config(w.project.node.clone(), false),
                            self.fetch_agent_catalog(w.project.node, Some(w.project.path), false),
                        ]);
                    }
                }
            }
            FleetMsg::NewPickNode(target) => {
                let cur_filter = match &self.fl.dialog {
                    Some(Dialog::NewSession { filter, .. }) => filter.clone(),
                    _ => return Task::none(),
                };
                let rows = self.new_session_rows(&cur_filter);
                let (next_filter, pos) =
                    match rows.iter().position(|w| w.live && w.project.node == target) {
                        Some(i) => (cur_filter, Some(i)),
                        None => (
                            String::new(),
                            self.new_session_rows("")
                                .iter()
                                .position(|w| w.live && w.project.node == target),
                        ),
                    };
                let Some(idx) = pos else {
                    return Task::none();
                };
                let (avail, _) = self.new_session_node_agents(&target);
                if !avail.is_empty() && !avail.contains(&self.launch.agent) {
                    self.launch.set_agent(avail[0].clone());
                }
                if let Some(Dialog::NewSession { filter, sel, .. }) = &mut self.fl.dialog {
                    *filter = next_filter;
                    *sel = idx;
                }
                if let Some(w) = self.new_session_pick() {
                    return Task::batch([
                        self.ensure_node_config(w.project.node.clone(), false),
                        self.fetch_agent_catalog(w.project.node, Some(w.project.path), false),
                    ]);
                }
            }
            FleetMsg::NewCycleNode(d) => {
                let live: Vec<NodeId> = self
                    .node_ids()
                    .into_iter()
                    .filter(|n| self.node_live(n))
                    .collect();
                if live.is_empty() {
                    return Task::none();
                }
                let cur = self
                    .new_session_pick()
                    .map(|w| w.project.node)
                    .unwrap_or_else(NodeId::local);
                let at = live.iter().position(|n| n == &cur).unwrap_or(0) as i32;
                let to = (at + d).rem_euclid(live.len() as i32) as usize;
                return self.handle_new_session(FleetMsg::NewPickNode(live[to].clone()));
            }
            FleetMsg::NewPickIndex(idx) => {
                let Some(Dialog::NewSession { filter, sel, .. }) = &self.fl.dialog else {
                    return Task::none();
                };
                let rows = self.new_session_rows(filter);
                let active_node = rows
                    .get(*sel)
                    .filter(|w| w.live)
                    .map(|w| w.project.node.clone())
                    .unwrap_or_else(NodeId::local);
                if let Some((global_i, _)) = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.live && w.project.node == active_node)
                    .nth(idx)
                {
                    return self.handle_new_session(FleetMsg::NewPick(global_i));
                }
            }
            FleetMsg::NewCycleModel => {
                let node = self
                    .new_session_pick()
                    .map(|w| w.project.node)
                    .unwrap_or_else(NodeId::local);
                let fields = crate::modal::launch_fields(
                    &self.launch.agent,
                    &self.launch.opts,
                    self.launch.node_catalogs(&node),
                );
                if let Some(mf) = fields.into_iter().find(|fl| fl.title == "Model") {
                    if !mf.opts.is_empty() {
                        let next = (mf.cur + 1) % mf.opts.len();
                        return Task::done(Msg::View(ViewMsg::SetLaunch(mf.opts[next].1.clone())));
                    }
                }
            }
            FleetMsg::NewToggleWorktree => {
                let mut next = self.launch.opts.clone();
                next.worktree = !next.worktree;
                return Task::done(Msg::View(ViewMsg::SetLaunch(next)));
            }
            FleetMsg::NewAttachClipboard => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Ok(text) = cb.get_text() {
                        let text = text.trim();
                        if !text.is_empty() {
                            let mut next = self.launch.opts.clone();
                            if !next.prompt.is_empty() && !next.prompt.ends_with(' ') {
                                next.prompt.push(' ');
                            }
                            next.prompt.push_str(text);
                            return Task::done(Msg::View(ViewMsg::SetLaunch(next)));
                        }
                    }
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
