//! Navigation: home, projects (open, load, init, pick a folder).

use crate::*;

impl App {
    pub(crate) fn handle_nav(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::GoHome => {
                self.screen = Screen::Home;
                Task::none()
            }
            Msg::OpenGeneral => Task::done(Msg::OpenProject(data::general_path())),
            Msg::OpenProject(path) => {
                if !project_exists(&path) && path != data::general_path() {
                    self.fields = modal::Fields {
                        name: std::path::Path::new(&path)
                            .file_name()
                            .map(|x| x.to_string_lossy().to_string())
                            .unwrap_or_default(),
                        desc: String::new(),
                        ..Default::default()
                    };
                    self.modal = Some(modal::Kind::Init { path });
                    return modal_focus();
                }
                let d = self.daemon.clone();
                perform(
                    move || data::open_project(&d, &path),
                    |r| match r {
                        Ok(s) => Msg::ProjectLoaded(s, true),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }
            Msg::ProjectLoaded(mut state, navigate) => {
                let path = state.path.clone();
                if let Some(ord) = self.order.get(&path) {
                    // новые (нет в списке) — сверху, как раньше; остальные — в ручном порядке
                    state
                        .assignments
                        .sort_by_key(|a| ord.iter().position(|x| *x == a.id).map_or(0, |i| i + 1));
                }
                state.set_sessions(&self.sessions);
                self.states.insert(path.clone(), state);
                if navigate {
                    self.screen = Screen::Project(path);
                    self.selected = None;
                }
                Task::none()
            }
            Msg::ProjectError(e) => {
                self.push_event(&e, None);
                Task::none()
            }
            Msg::PickFolder => Task::perform(pick_folder(), Msg::FolderPicked),
            Msg::FolderPicked(Ok(path)) => Task::done(Msg::OpenProject(path)),
            Msg::FolderPicked(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
                Task::none()
            }
            Msg::InitProject { path, name, desc } => {
                self.modal = None;
                perform(
                    move || {
                        protoagent_core::store::project_init(&path, name.trim(), desc.trim())
                            .map(|_| path)
                    },
                    |r| match r {
                        Ok(path) => Msg::OpenProject(path),
                        Err(e) => Msg::ProjectError(format!("{e:#}")),
                    },
                )
            }

            _ => Task::none(),
        }
    }
}
