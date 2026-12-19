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

/// Inspector pane state: active tab, artifact filter, expanded PR groups, and error tail.
#[derive(Debug, Default)]
pub struct InspectorUi {
    pub tab: InspectorTab,
    pub art_filter: Option<String>,
    /// inspector PR groups shown in full
    pub open: Vec<protoagent_ui_lib::model::PrState>,
    /// screen tail of the inspected errored session: (run key, lines)
    pub tail: (String, Vec<(String, bool)>),
    /// reads of `tail`'s key so far (an empty answer is retried a few times)
    pub tail_tries: u8,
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
    /// select a session and open its limits (inspector Resources tab)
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
    /// dynamically discovered `agy models` pairs `(id, label)`
    AgyModelsLoaded(Vec<protoagent_core::detect::AgyModel>),
}

impl App {
    pub(crate) fn handle_view(&mut self, msg: ViewMsg) -> Task<Msg> {
        match msg {
            ViewMsg::ModifiersChanged(m) => {
                self.keys.digit_mods_held = self.keys.map.digit_mods() == Some(m);
                self.keys.shift_held = m.shift();
                self.keys.cmd_held = m.command() || m.control();
                self.keys.ctrl_held = m.control();
                self.keys.alt_held = m.alt();
                Task::none()
            }
            ViewMsg::WindowFocused(on) => {
                self.window_focused = on;
                // a chord half typed elsewhere is not this window's
                if !on {
                    self.keys.rebinding = None;
                    self.files.drag = super::files::FileDrag::Idle;
                }
                // another window on the same daemon may have resized these PTYs to its panes;
                // the focused window sends its sizes again, or its grid and the PTY disagree
                if on {
                    for (key, t) in &self.ws.terms {
                        let mut s = t.shared.lock().unwrap();
                        s.pending_pty = Some(s.want());
                        drop(s);
                        crate::term_cmd(key, crate::TermCmd::Wake);
                    }
                    return self.check_active_tab_external();
                }
                // layout changes come from the user, i.e. while focused; unfocused the Tick
                // slows to 10 s, so a crash or logout then would lose them without this
                if !on {
                    self.save_ui();
                }
                Task::none()
            }

            ViewMsg::SetAgent(a) => {
                self.launch.set_agent(a);
                Task::none()
            }
            ViewMsg::OpenLaunch => {
                let wd = self
                    .current_project()
                    .filter(|p| p.node.is_local())
                    .map(|p| std::path::PathBuf::from(p.path));
                self.launch.agy_custom_agents =
                    protoagent_core::detect::agy_custom_agents(wd.as_deref());
                self.modal = Some(modal::Kind::Launch {
                    agent: self.launch.agent.clone(),
                });
                Task::none()
            }
            ViewMsg::SetLaunch(mut o) => {
                o.sanitize_for_agent(&self.launch.agent);
                self.launch.opts = o;
                Task::none()
            }
            ViewMsg::InspectorTab(t) => {
                self.insp.tab = t;
                // the tab fills now, not on the next tick
                self.activity_poll()
            }
            ViewMsg::ArtFilter(k) => {
                self.insp.art_filter = k;
                Task::none()
            }
            ViewMsg::ShowLimits { project, session } => {
                self.selected = Some((project, session));
                self.layout.inspector_open = true;
                self.insp.tab = InspectorTab::Resources;
                Task::none()
            }
            ViewMsg::InspectorExpand(k) => {
                match self.insp.open.iter().position(|x| *x == k) {
                    Some(i) => {
                        self.insp.open.remove(i);
                    }
                    None => self.insp.open.push(k),
                }
                Task::none()
            }
            ViewMsg::InspectorTail(key, lines) => {
                if self.insp.tail.0 == key {
                    self.insp.tail.1 = lines;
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
                self.rail.row_menu = id;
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
            ViewMsg::AgyModelsLoaded(models) => {
                if !models.is_empty() {
                    self.launch.agy_models = models;
                    self.launch.agy_models_gen = self.launch.agy_models_gen.wrapping_add(1);
                }
                Task::none()
            }
        }
    }
}
