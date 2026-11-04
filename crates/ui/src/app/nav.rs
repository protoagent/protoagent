//! Navigation: home, projects (open, load, init, pick a folder).

use crate::*;

impl App {
    pub(crate) fn handle_nav(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::GoHome => {
                self.screen = Screen::Home;
                Task::none()
            }
            Msg::OpenGeneral => {
                Task::done(Msg::OpenProject(ProjectKey::local(data::general_path())))
            }
            Msg::OpenProject(project) => {
                if !project_exists(&project.path) && project.path != data::general_path() {
                    self.fields = modal::Fields {
                        name: std::path::Path::new(&project.path)
                            .file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        desc: String::new(),
                        ..Default::default()
                    };
                    self.modal = Some(modal::Kind::Init { project });
                    return modal_focus();
                }
                let d = Daemon::for_node(&project.node);
                perform(
                    move || data::open_project(&d, &project.path),
                    |r| match r {
                        Ok(s) => Msg::ProjectLoaded(s, true),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }
            Msg::ProjectLoaded(mut state, navigate) => {
                let key = state.key();
                if let Some(ord) = self.order.get(&key) {
                    // новые (нет в списке) — сверху, как раньше; остальные — в ручном порядке
                    state
                        .assignments
                        .sort_by_key(|a| ord.iter().position(|x| *x == a.id).map_or(0, |i| i + 1));
                }
                state.set_sessions(&self.node(&key.node).sessions);
                self.states.insert(key.clone(), state);
                if navigate {
                    self.screen = Screen::Project(key);
                    self.selected = None;
                }
                Task::none()
            }
            Msg::ProjectError(e) => {
                self.push_event(&e, None);
                Task::none()
            }
            Msg::PickFolder => Task::perform(pick_folder(), Msg::FolderPicked),
            // a folder of this machine
            Msg::FolderPicked(Ok(path)) => Task::done(Msg::OpenProject(ProjectKey::local(path))),
            Msg::FolderPicked(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
                Task::none()
            }
            Msg::InitProject {
                project,
                name,
                desc,
            } => {
                self.modal = None;
                perform(
                    move || {
                        protoagent_core::store::project_init(
                            &project.path,
                            name.trim(),
                            desc.trim(),
                        )
                        .map(|_| project)
                    },
                    |r| match r {
                        Ok(project) => Msg::OpenProject(project),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }

            _ => Task::none(),
        }
    }
}
