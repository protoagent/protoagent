//! Roles tab and editor: everything but the view. File writes run in `perform`.

use crate::*;
use iced::widget::text_editor;
use protoagent_core::roles::{self, Role};

impl App {
    /// The role search of this project.
    pub(crate) fn role_query_of(&self, project: &ProjectKey) -> &str {
        if self.role_query_project.as_ref() == Some(project) {
            &self.role_query
        } else {
            ""
        }
    }

    pub(crate) fn handle_roles(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::RoleQuery(q) => {
                self.role_query_project = self.current_project();
                self.role_query = q;
                Task::none()
            }
            Msg::ModalRole { project, role } => {
                let r = role.as_ref().and_then(|id| {
                    self.states
                        .get(&project)?
                        .roles
                        .iter()
                        .find(|r| r.id == *id)
                });
                let agents: Vec<String> = self
                    .states
                    .get(&project)
                    .map(|p| p.profiles.iter().map(|x| x.name.clone()).collect())
                    .unwrap_or_default();
                self.fields = match r {
                    Some(r) => modal::Fields {
                        name: r.name.clone(),
                        agent: r.agent.clone(),
                        worktree: r.worktree,
                        mem: r.mem_max.clone(),
                        launch: data::LaunchOpts::from_args(&r.args, &r.agent),
                        ..Default::default()
                    },
                    None => modal::Fields {
                        agent: self.new_agent.clone(),
                        worktree: true,
                        launch: self.launch.clone(),
                        ..Default::default()
                    },
                };
                self.role_prompt =
                    text_editor::Content::with_text(r.map_or("", |r| r.prompt.as_str()));
                self.modal = Some(modal::Kind::Role {
                    project,
                    role: r.map(|r| r.id.clone()),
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
            Msg::RoleLaunch(o) => {
                self.fields.launch = o;
                Task::none()
            }
            Msg::RoleExtra(v) => {
                self.fields.launch.extra_args = v;
                Task::none()
            }
            Msg::RolePrompt(a) => {
                self.role_prompt.perform(a);
                Task::none()
            }
            Msg::RoleSave { start } => {
                let Some(modal::Kind::Role { project, role, .. }) = self.modal.clone() else {
                    return Task::none();
                };
                let f = &self.fields;
                if f.name.trim().is_empty() || !roles::mem_ok(&f.mem) {
                    return Task::none(); // the buttons are off in this state; Enter gets here
                }
                let role = Role {
                    id: role.unwrap_or_default(),
                    name: f.name.trim().to_string(),
                    agent: f.agent.clone(),
                    prompt: self.role_prompt.text().trim_end().to_string(),
                    args: f.launch.args(&f.agent),
                    worktree: f.worktree,
                    mem_max: f.mem.trim().to_uppercase(),
                    ..Default::default()
                };
                self.modal = None;
                let (p2, name) = (project.path.clone(), role.name.clone());
                let refresh = self.refresh(&project);
                perform(
                    move || roles::save(&p2, role),
                    move |r| match r {
                        Ok(role) if start => Msg::RoleStart { project, role },
                        Ok(_) => Msg::Done(Ok(format!("saved role {name}")), None),
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
                .chain(refresh)
            }
            Msg::RoleStar { project, role } => {
                let refresh = self.refresh(&project);
                perform(
                    move || roles::toggle_star(&project.path, &role).map(|_| String::new()),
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
                    project,
                    role: Some(role),
                    ..
                }) = self.modal.take()
                else {
                    return Task::none();
                };
                let refresh = self.refresh(&project);
                perform(
                    move || roles::delete(&project.path, &role).map(|_| "role deleted".to_string()),
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            Msg::RoleStart { project, role } => {
                // a role has one live session: pressing again goes to it
                let live = self
                    .states
                    .get(&project)
                    .and_then(|p| p.live_of(&role))
                    .map(|a| project.session(&a.id));
                if let Some(session) = live {
                    return Task::done(Msg::OpenTerminal { project, session });
                }
                if !self.role_starting.insert(role.clone()) {
                    return Task::none(); // a worktree takes seconds; no second session meanwhile
                }
                let (p2, r2, d) = (
                    project.path.clone(),
                    role.clone(),
                    Daemon::for_node(&project.node),
                );
                perform(
                    move || start_role(&d, &p2, &r2).map_err(|e| format!("{e:#}")),
                    move |r| Msg::RoleStarted {
                        result: r.map(|id| project.session(id)),
                        project,
                        role,
                    },
                )
            }
            Msg::RoleStarted {
                project,
                role,
                result,
            } => {
                self.role_starting.remove(&role);
                let refresh = self.refresh(&project);
                match result {
                    Ok(session) => {
                        self.push_event("role started", Some(session.clone()));
                        self.selected = Some((project, session));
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
fn start_role(d: &Daemon, path: &str, id: &str) -> anyhow::Result<String> {
    let role = roles::load(path)
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| anyhow::anyhow!("the role is gone"))?;
    let a = protoagent_core::client::daemon::new_assignment(
        &mut d.connect_or_start()?,
        path,
        role.assignment(),
        true,
        None,
    )?;
    // the session runs either way; a lost "last run" is not worth reporting it as failed
    let _ = roles::mark_run(path, id);
    Ok(a.id)
}

/// Pin: the session gets a role with its own settings, so the Roles tab can start it again.
pub(crate) fn pin_as_role(
    d: &Daemon,
    path: &str,
    id: &str,
    name: &str,
    a: Option<protoagent_core::store::Assignment>,
) -> anyhow::Result<()> {
    let a = a.ok_or_else(|| anyhow::anyhow!("the session is gone"))?;
    let role = roles::save(
        path,
        Role {
            name: name.into(),
            agent: a.agent,
            prompt: a.prompt,
            args: a.args,
            worktree: !a.worktree.is_empty(),
            mem_max: a.mem_max,
            ..Default::default()
        },
    )?;
    let patch = protoagent_protocol::AssignmentPatch {
        name: Some(name.into()),
        adhoc: Some(false),
        role: Some(role.clone()),
        ..Default::default()
    };
    let pinned = protoagent_core::client::daemon::update_assignment(
        &mut d.connect_or_start()?,
        path,
        id,
        patch,
    );
    if let Err(e) = pinned {
        let _ = roles::delete(path, &role); // a taken name: no orphan in the Roles tab
        return Err(e);
    }
    Ok(())
}
