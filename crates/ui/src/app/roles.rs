//! Roles tab and editor: everything but the view. File writes run in `perform`.

use crate::*;
use iced::widget::text_editor;
use protoagent_core::roles::{self, Role};
use std::collections::BTreeSet;

/// Roles tab and role editor messages, `Msg::Role`.
#[derive(Debug, Clone)]
pub enum RoleMsg {
    /// role editor; role None: a new role
    Edit {
        project: ProjectKey,
        role: Option<String>,
    },
    Query(String),
    Agent(String),
    Worktree(bool),
    Mem(String),
    Launch(persist::LaunchOpts),
    Extra(String),
    Prompt(text_editor::Action),
    /// insert a `/command`, `/skill`, or `@agent` token into the role prompt; if `scoped`,
    /// switch permissions to `dontAsk` (allowed tools come from the command's frontmatter)
    InsertToken {
        token: String,
        scoped: bool,
    },
    /// toggle a `--settings <rel_path>` hook file in the role's extra arguments
    ToggleHook {
        rel_path: String,
    },
    /// `start`: Save & start
    Save {
        start: bool,
    },
    Star {
        project: ProjectKey,
        role: String,
    },
    /// a live session of the role is opened instead
    Start {
        project: ProjectKey,
        role: String,
    },
    /// the session started, or why not
    Started {
        project: ProjectKey,
        role: String,
        result: Result<SessionKey, String>,
    },
    Delete,
}

/// Roles state of the window; the editor's other fields are `App::fields`, like every modal.
#[derive(Default)]
pub struct RolesUi {
    /// prompt of the role editor
    pub prompt: text_editor::Content,
    pub query: String,
    /// the project `query` was typed in: other projects start with an empty search
    pub query_project: Option<ProjectKey>,
    /// roles whose session is being created
    pub starting: BTreeSet<String>,
    /// the last start error of a role, shown on its row until the next start
    pub failed: std::collections::BTreeMap<String, String>,
}

impl App {
    /// The role search of this project.
    pub(crate) fn role_query_of(&self, project: &ProjectKey) -> &str {
        if self.roles.query_project.as_ref() == Some(project) {
            &self.roles.query
        } else {
            ""
        }
    }

    pub(crate) fn handle_roles(&mut self, msg: RoleMsg) -> Task<Msg> {
        match msg {
            RoleMsg::Query(q) => {
                self.roles.query_project = self.current_project();
                self.roles.query = q;
                Task::none()
            }
            RoleMsg::Edit { project, role } => {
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
                    .map(|p| {
                        p.profiles
                            .iter()
                            .filter(|x| x.pickable)
                            .map(|x| x.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                self.fields = match r {
                    Some(r) => modal::Fields {
                        name: r.name.clone(),
                        agent: r.agent.clone(),
                        worktree: r.worktree,
                        mem: r.mem_max.clone(),
                        launch: persist::LaunchOpts::from_args(&r.args, &r.agent),
                        ..Default::default()
                    },
                    None => modal::Fields {
                        agent: self.launch.agent.clone(),
                        // a worktree needs a git repo: on elsewhere, the start fails
                        worktree: self.states.get(&project).is_some_and(|p| p.git),
                        launch: self.launch.opts.clone(),
                        ..Default::default()
                    },
                };
                self.roles.prompt =
                    text_editor::Content::with_text(r.map_or("", |r| r.prompt.as_str()));
                let node = project.node.clone();
                let wd = Some(project.path.clone());
                self.modal = Some(modal::Kind::Role {
                    project,
                    role: r.map(|r| r.id.clone()),
                    agents,
                });
                Task::batch([modal_focus(), self.fetch_agent_catalog(node, wd, false)])
            }
            RoleMsg::Agent(v) => {
                if persist::AgentKind::from_name(&self.fields.agent)
                    != persist::AgentKind::from_name(&v)
                {
                    self.fields.launch.model.clear();
                }
                self.fields.agent = v;
                self.fields.launch.sanitize_for_agent(&self.fields.agent);
                Task::none()
            }
            RoleMsg::Worktree(v) => {
                self.fields.worktree = v;
                Task::none()
            }
            RoleMsg::Mem(v) => {
                self.fields.mem = v;
                Task::none()
            }
            RoleMsg::Launch(o) => {
                self.fields.launch = o;
                Task::none()
            }
            RoleMsg::Extra(v) => {
                self.fields.launch.extra_args = v;
                Task::none()
            }
            RoleMsg::Prompt(a) => {
                self.roles.prompt.perform(a);
                Task::none()
            }
            RoleMsg::InsertToken { token, scoped } => {
                let mut cur = self.roles.prompt.text();
                if !cur.is_empty() && !cur.ends_with('\n') && !cur.ends_with(' ') {
                    cur.push(' ');
                }
                cur.push_str(&token);
                cur.push(' ');
                self.roles.prompt = text_editor::Content::with_text(&cur);
                self.roles
                    .prompt
                    .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                if scoped
                    && persist::agent_caps(&self.fields.agent)
                        .permissions
                        .is_some_and(|p| p.dont_ask_mode.is_some())
                {
                    self.fields.launch.perm = persist::Perm::DontAsk;
                }
                Task::none()
            }
            RoleMsg::ToggleHook { rel_path } => {
                self.fields.launch.extra_args =
                    toggle_settings_arg(&self.fields.launch.extra_args, &rel_path);
                Task::none()
            }
            RoleMsg::Save { start } => {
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
                    prompt: self.roles.prompt.text().trim_end().to_string(),
                    args: f.launch.args(&f.agent),
                    worktree: f.worktree,
                    mem_max: f.mem.trim().to_uppercase(),
                    ..Default::default()
                };
                self.modal = None;
                let (p2, name, d) = (
                    project.path.clone(),
                    role.name.clone(),
                    Daemon::for_node(&project.node),
                );
                let refresh = self.refresh(&project);
                perform(
                    move || role_save(&d, &p2, &role),
                    move |r| match r {
                        Ok(role) if start => Msg::Role(RoleMsg::Start { project, role }),
                        Ok(_) => Msg::Done(Ok(format!("saved role {name}")), None),
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
                .chain(refresh)
            }
            RoleMsg::Star { project, role } => {
                let d = Daemon::for_node(&project.node);
                let refresh = self.refresh(&project);
                perform(
                    move || role_star(&d, &project.path, &role).map(|_| String::new()),
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RoleMsg::Delete => {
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
                let d = Daemon::for_node(&project.node);
                let refresh = self.refresh(&project);
                perform(
                    move || {
                        role_delete(&d, &project.path, &role).map(|_| "role deleted".to_string())
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RoleMsg::Start { project, role } => {
                // a role has one live session: pressing again goes to it
                let live = self
                    .states
                    .get(&project)
                    .and_then(|p| p.live_of(&role))
                    .map(|a| project.session(&a.id));
                if let Some(session) = live {
                    return Task::done(Msg::Session(SessionMsg::OpenTerminal { project, session }));
                }
                self.roles.failed.remove(&role);
                if !self.roles.starting.insert(role.clone()) {
                    return Task::none(); // a worktree takes seconds; no second session meanwhile
                }
                let known = self
                    .states
                    .get(&project)
                    .and_then(|p| p.roles.iter().find(|r| r.id == role))
                    .cloned();
                let (p2, r2, d) = (
                    project.path.clone(),
                    role.clone(),
                    Daemon::for_node(&project.node),
                );
                perform(
                    move || start_role(&d, &p2, &r2, known).map_err(|e| format!("{e:#}")),
                    move |r| {
                        Msg::Role(RoleMsg::Started {
                            result: r.map(|id| project.session(id)),
                            project,
                            role,
                        })
                    },
                )
            }
            RoleMsg::Started {
                project,
                role,
                result,
            } => {
                self.roles.starting.remove(&role);
                let refresh = self.refresh(&project);
                match result {
                    Ok(session) => {
                        self.push_event("role started", Some(session.clone()));
                        self.selected = Some((project, session));
                    }
                    Err(e) => {
                        self.push_event(&format!("role: {e}"), None);
                        self.roles.failed.insert(role, e);
                    }
                }
                refresh
            }
        }
    }
}

fn role_err<T>(
    d: &Daemon,
    r: anyhow::Result<T>,
    local_fallback: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    match r {
        Err(e) if protoagent_protocol::is_unknown_request(&e) => {
            if d.node().is_local() {
                local_fallback()
            } else {
                anyhow::bail!("this node's daemon cannot edit roles yet: update it")
            }
        }
        other => other,
    }
}

fn role_save(d: &Daemon, path: &str, role: &Role) -> anyhow::Result<String> {
    let r = d.with_conn(|c| protoagent_core::client::daemon::role_save(c, path, role));
    role_err(d, r, || roles::save(path, role.clone()))
}

fn role_delete(d: &Daemon, path: &str, id: &str) -> anyhow::Result<()> {
    let r = d.with_conn(|c| protoagent_core::client::daemon::role_delete(c, path, id));
    role_err(d, r, || roles::delete(path, id))
}

fn role_star(d: &Daemon, path: &str, id: &str) -> anyhow::Result<()> {
    let r = d.with_conn(|c| protoagent_core::client::daemon::role_star(c, path, id));
    role_err(d, r, || roles::toggle_star(path, id))
}

/// Starts a session from `known` (loaded in `states`), or fetches the project's roles from the
/// daemon (for example right after `RoleMsg::Save` before `refresh` finishes).
fn start_role(d: &Daemon, path: &str, id: &str, known: Option<Role>) -> anyhow::Result<String> {
    let role = match known {
        Some(r) => Some(r),
        None => {
            let snap = d.with_conn_retry(|c| {
                protoagent_core::client::daemon::project(c, path, false, false)
            })?;
            snap.roles.into_iter().find(|r| r.id == id)
        }
    }
    .ok_or_else(|| anyhow::anyhow!("the role is gone"))?;
    let a = protoagent_core::client::daemon::new_assignment(
        &mut d.connect_or_start()?,
        path,
        role.assignment(),
        true,
        None,
    )?;
    // the session runs either way; a lost "last run" is not worth reporting it as failed
    let r = d.with_conn(|c| protoagent_core::client::daemon::role_mark_run(c, path, id));
    let _ = role_err(d, r, || roles::mark_run(path, id));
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
    let role = role_save(
        d,
        path,
        &Role {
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
        let _ = role_delete(d, path, &role); // a taken name: no orphan in the Roles tab
        return Err(e);
    }
    Ok(())
}

/// Splits a shell-style argument string into unquoted tokens while preserving quoted substrings.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), ch) if ch == q => quote = None,
            (Some(_), ch) => cur.push(ch),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            (None, ch) if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (None, ch) => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn quote_if_needed(tok: &str) -> String {
    if tok.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", tok.replace('"', "\\\""))
    } else {
        tok.to_string()
    }
}

/// Returns `true` if `extra_args` already passes `--settings <rel_path>`.
pub(crate) fn has_settings_arg(extra_args: &str, rel_path: &str) -> bool {
    let toks = split_args(extra_args);
    let mut i = 0;
    while i + 1 < toks.len() {
        if toks[i] == "--settings" && toks[i + 1] == rel_path {
            return true;
        }
        i += 1;
    }
    false
}

/// Toggles `--settings <rel_path>` inside `extra_args`, preserving all other flags.
pub(crate) fn toggle_settings_arg(extra_args: &str, rel_path: &str) -> String {
    let toks = split_args(extra_args);
    let mut kept: Vec<String> = Vec::new();
    let mut removed = false;
    let mut i = 0;
    while i < toks.len() {
        if i + 1 < toks.len() && toks[i] == "--settings" && toks[i + 1] == rel_path {
            removed = true;
            i += 2;
            continue;
        }
        kept.push(quote_if_needed(&toks[i]));
        i += 1;
    }
    if !removed {
        kept.push("--settings".into());
        kept.push(quote_if_needed(rel_path));
    }
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a role message may change, and the rest it must not.
    #[derive(Debug, PartialEq)]
    struct Snap {
        query: String,
        query_project: Option<ProjectKey>,
        prompt: String,
        starting: BTreeSet<String>,
        fields: modal::Fields,
        modal_open: bool,
        screen: Screen,
        ui: persist::UiState,
    }

    fn snap(app: &App) -> Snap {
        Snap {
            query: app.roles.query.clone(),
            query_project: app.roles.query_project.clone(),
            prompt: app.roles.prompt.text(),
            starting: app.roles.starting.clone(),
            fields: app.fields.clone(),
            modal_open: app.modal.is_some(),
            screen: app.screen.clone(),
            ui: app.ui_state(),
        }
    }

    /// The tab and editor inputs write `App::roles` or the editor's `App::fields` alone.
    #[test]
    fn input_msgs_touch_only_the_roles_state() {
        type Change = fn(&mut Snap);
        let typed = text_editor::Action::Edit(text_editor::Edit::Insert('x'));
        let opts = persist::LaunchOpts {
            extra_args: "--y".into(),
            ..Default::default()
        };
        let cases: [(RoleMsg, Change); 7] = [
            (RoleMsg::Query("q".into()), |s| {
                s.query = "q".into();
                s.query_project = Some(ProjectKey::local("/p"));
            }),
            (RoleMsg::Prompt(typed), |s| s.prompt = "x".into()),
            (RoleMsg::Agent("codex".into()), |s| {
                s.fields.agent = "codex".into()
            }),
            (RoleMsg::Worktree(true), |s| s.fields.worktree = true),
            (RoleMsg::Mem("4G".into()), |s| s.fields.mem = "4G".into()),
            (RoleMsg::Launch(opts), |s| {
                s.fields.launch.extra_args = "--y".into()
            }),
            (RoleMsg::Extra("--x".into()), |s| {
                s.fields.launch.extra_args = "--x".into()
            }),
        ];
        for (msg, change) in cases {
            let mut app = App {
                screen: Screen::Project(ProjectKey::local("/p")),
                ..App::default()
            };
            let mut want = snap(&app);
            change(&mut want);
            let _ = app.update(Msg::Role(msg.clone()));
            assert_eq!(snap(&app), want, "{msg:?}");
        }
    }

    /// A failed start is kept on the role until the next start of it.
    #[test]
    fn a_start_error_stays_on_the_role_until_it_starts_again() {
        let mut app = App::default();
        let project = ProjectKey::local("/p");
        app.roles.starting.insert("r".into());
        let _ = app.update(Msg::Role(RoleMsg::Started {
            project: project.clone(),
            role: "r".into(),
            result: Err("not a git repository".into()),
        }));
        assert!(app.roles.starting.is_empty());
        assert_eq!(
            app.roles.failed.get("r").map(String::as_str),
            Some("not a git repository")
        );
        let _ = app.update(Msg::Role(RoleMsg::Start {
            project,
            role: "r".into(),
        }));
        assert!(app.roles.failed.is_empty());
    }

    #[test]
    fn entity_refs_toggle_hook_adds_and_removes_settings_arg() {
        let added = toggle_settings_arg("--add-dir ../shared", ".protoagent/hooks/reflect.json");
        assert_eq!(
            added,
            "--add-dir ../shared --settings .protoagent/hooks/reflect.json"
        );
        assert!(has_settings_arg(&added, ".protoagent/hooks/reflect.json"));
        let removed = toggle_settings_arg(&added, ".protoagent/hooks/reflect.json");
        assert_eq!(removed, "--add-dir ../shared");
        assert!(!has_settings_arg(
            &removed,
            ".protoagent/hooks/reflect.json"
        ));
    }
}
