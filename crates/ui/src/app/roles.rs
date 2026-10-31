//! Roles tab and editor: everything but the view. File writes run in `perform`.

use crate::*;
use iced::widget::text_editor;
use protoagent_core::roles::{self, Role};

impl App {
    pub(crate) fn handle_roles(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::RoleQuery(q) => {
                self.role_query = q;
                Task::none()
            }
            Msg::ModalRole { path, id } => {
                let r = id
                    .as_ref()
                    .and_then(|id| self.states.get(&path)?.roles.iter().find(|r| r.id == *id));
                let agents: Vec<String> = self
                    .states
                    .get(&path)
                    .map(|p| p.profiles.iter().map(|x| x.name.clone()).collect())
                    .unwrap_or_default();
                self.fields = match r {
                    Some(r) => modal::Fields {
                        name: r.name.clone(),
                        agent: r.agent.clone(),
                        worktree: r.worktree,
                        mem: r.mem_max.clone(),
                        ..Default::default()
                    },
                    None => modal::Fields {
                        agent: self.new_agent.clone(),
                        worktree: true,
                        ..Default::default()
                    },
                };
                self.role_prompt =
                    text_editor::Content::with_text(r.map_or("", |r| r.prompt.as_str()));
                self.modal = Some(modal::Kind::Role {
                    path,
                    id: r.map(|r| r.id.clone()),
                    agents,
                });
                modal_focus()
            }
            Msg::RoleAgent(v) => {
                self.fields.agent = v;
                Task::none()
            }
            Msg::RoleWorktree(v) => {
                self.fields.worktree = v;
                Task::none()
            }
            Msg::RoleMem(v) => {
                self.fields.mem = v;
                Task::none()
            }
            Msg::RolePrompt(a) => {
                self.role_prompt.perform(a);
                Task::none()
            }
            Msg::RoleSave { start } => {
                let Some(modal::Kind::Role { path, id, .. }) = self.modal.clone() else {
                    return Task::none();
                };
                let f = &self.fields;
                if f.name.trim().is_empty() || !roles::mem_ok(&f.mem) {
                    return Task::none(); // the buttons are off in this state; Enter gets here
                }
                let role = Role {
                    id: id.unwrap_or_default(),
                    name: f.name.trim().to_string(),
                    agent: f.agent.clone(),
                    prompt: self.role_prompt.text().trim_end().to_string(),
                    worktree: f.worktree,
                    mem_max: f.mem.trim().to_uppercase(),
                    ..Default::default()
                };
                self.modal = None;
                let (p2, name) = (path.clone(), role.name.clone());
                let refresh = self.refresh(path.clone());
                perform(
                    move || roles::save(&p2, role),
                    move |r| match r {
                        Ok(id) if start => Msg::RoleStart { path, id },
                        Ok(_) => Msg::Done(Ok(format!("saved role {name}")), None),
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
                .chain(refresh)
            }
            Msg::RoleStar { path, id } => {
                let refresh = self.refresh(path.clone());
                perform(
                    move || roles::toggle_star(&path, &id).map(|_| String::new()),
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            Msg::RoleDelete => {
                // irreversible and the prompt can be long: the first press only arms the button
                if !self.fields.confirm {
                    self.fields.confirm = true;
                    return Task::none();
                }
                let Some(modal::Kind::Role {
                    path, id: Some(id), ..
                }) = self.modal.take()
                else {
                    return Task::none();
                };
                let refresh = self.refresh(path.clone());
                perform(
                    move || roles::delete(&path, &id).map(|_| "role deleted".to_string()),
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            Msg::RoleStart { path, id } => {
                // a role has one live session: pressing again goes to it
                let live = self
                    .states
                    .get(&path)
                    .and_then(|p| p.live_of(&id))
                    .map(|a| a.id.clone());
                if let Some(id) = live {
                    return Task::done(Msg::OpenTerminal { path, id });
                }
                if !self.role_starting.insert(id.clone()) {
                    return Task::none(); // a worktree takes seconds; no second session meanwhile
                }
                let (p2, i2) = (path.clone(), id.clone());
                perform(
                    move || start_role(&p2, &i2).map_err(|e| format!("{e:#}")),
                    move |result| Msg::RoleStarted { path, id, result },
                )
            }
            Msg::RoleStarted { path, id, result } => {
                self.role_starting.remove(&id);
                let refresh = self.refresh(path.clone());
                match result {
                    Ok(aid) => {
                        self.push_event("role started", Some(aid.clone()));
                        self.selected = Some((path, aid));
                    }
                    Err(e) => self.push_event(&format!("role: {e}"), None),
                }
                refresh
            }
            _ => Task::none(),
        }
    }
}

/// Starts a session from the role on disk (just saved roles are not in `states` yet).
fn start_role(path: &str, id: &str) -> anyhow::Result<String> {
    let role = roles::load(path)
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| anyhow::anyhow!("the role is gone"))?;
    let a = protoagent_core::daemon::new_assignment(
        &mut client::connect_or_spawn()?,
        path,
        role.assignment(),
        true,
        None,
    )?;
    // the session runs either way; a lost "last run" is not worth reporting it as failed
    let _ = roles::mark_run(path, id);
    Ok(a.id)
}
