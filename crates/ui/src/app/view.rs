//! View state: inspector tabs, launch options, the row menu, the project tab, window focus
//! and modifiers.

use crate::*;

/// Where a session menu is open: one session is in the rail, a table and a pane at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAt {
    Row,
    Rail,
    Head,
}

/// View state messages, `Msg::View`.
#[derive(Debug, Clone)]
pub enum ViewMsg {
    ModifiersChanged(keyboard::Modifiers),
    WindowFocused(bool),
    SetAgent(String),
    OpenLaunch,
    SetLaunch(persist::LaunchOpts),
    InspectorTab(InspectorTab),
    /// artifact kind filter in the inspector; None = all
    ArtFilter(Option<String>),
    /// inspector PR group: show all its PRs / only the first three
    InspectorExpand(protoagent_ui_lib::model::PrState),
    /// screen tail of an errored session for the inspector: (run key, lines)
    InspectorTail(String, Vec<(String, bool)>),
    /// the session's Activity turns from its daemon; None: nothing to show
    Activity(SessionKey, Option<crate::ActivityFeed>),
    /// выбрать сессию и открыть её лимиты (вкладка Resources инспектора)
    ShowLimits {
        project: ProjectKey,
        session: SessionKey,
    },
    /// open (Some) / close a session's menu: `⋯` of a table row or the pane header,
    /// right click in the rail
    RowMenu(Option<(SessionKey, MenuAt)>),
    ProjectTab(ProjectTab),
    /// open the screen of a pipeline run: (project, run id)
    OpenRun(ProjectKey, String),
}

impl App {
    pub(crate) fn handle_view(&mut self, msg: ViewMsg) -> Task<Msg> {
        match msg {
            ViewMsg::ModifiersChanged(m) => {
                self.digit_mods_held = self.keys.digit_mods() == Some(m);
                self.shift_held = m.shift();
                Task::none()
            }
            ViewMsg::WindowFocused(on) => {
                self.window_focused = on;
                // a chord half typed elsewhere is not this window's
                if !on {
                    self.rebinding = None;
                }
                // another window on the same daemon may have resized these PTYs to its panes;
                // the focused window sends its sizes again, or its grid and the PTY disagree
                if on {
                    for (key, t) in &self.ws.terms {
                        let mut s = t.shared.lock().unwrap();
                        s.pending_pty = Some((s.cols() as u16, s.rows() as u16));
                        drop(s);
                        crate::term_cmd(key, crate::TermCmd::Wake);
                    }
                }
                // layout changes come from the user, i.e. while focused; unfocused the Tick
                // slows to 10 s, so a crash or logout then would lose them without this
                if !on {
                    self.save_ui();
                }
                Task::none()
            }

            ViewMsg::SetAgent(a) => {
                self.new_agent = a;
                Task::none()
            }
            ViewMsg::OpenLaunch => {
                self.modal = Some(modal::Kind::Launch {
                    agent: self.new_agent.clone(),
                });
                Task::none()
            }
            ViewMsg::SetLaunch(o) => {
                self.launch = o;
                Task::none()
            }
            ViewMsg::InspectorTab(t) => {
                self.inspector_tab = t;
                // the tab fills now, not on the next tick
                self.activity_poll()
            }
            ViewMsg::ArtFilter(k) => {
                self.art_filter = k;
                Task::none()
            }
            ViewMsg::ShowLimits { project, session } => {
                self.selected = Some((project, session));
                self.layout.inspector_open = true;
                self.inspector_tab = InspectorTab::Resources;
                Task::none()
            }
            ViewMsg::InspectorExpand(k) => {
                match self.insp_open.iter().position(|x| *x == k) {
                    Some(i) => {
                        self.insp_open.remove(i);
                    }
                    None => self.insp_open.push(k),
                }
                Task::none()
            }
            ViewMsg::InspectorTail(key, lines) => {
                if self.insp_tail.0 == key {
                    self.insp_tail.1 = lines;
                }
                Task::none()
            }
            ViewMsg::Activity(session, feed) => {
                match feed {
                    Some(f) => self.activity.insert(session, f),
                    None => self.activity.remove(&session),
                };
                Task::none()
            }
            ViewMsg::RowMenu(id) => {
                self.row_menu = id;
                Task::none()
            }
            ViewMsg::ProjectTab(t) => {
                self.project_tab = t;
                Task::none()
            }
            ViewMsg::OpenRun(project, run) => {
                self.screen = Screen::Run(project, run);
                self.runs.sel = None;
                self.run_tail_poll()
            }
        }
    }
}
