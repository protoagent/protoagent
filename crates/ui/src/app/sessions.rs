//! Session operations: open, adopt, start/stop/restart/delete assignments, rail press/hover.

use crate::*;

impl App {
    pub(crate) fn handle_sessions(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::SelectSession { path, id } => {
                // opening a ready session in the inspector takes it out of `needs_me`
                self.mark_seen(&id);
                self.selected = Some((path, id));
                self.inspector_open = true;
                Task::none()
            }
            Msg::OpenTerminal { path, id } => {
                self.set_overlay(Overlay::Closed);
                let name = self.name_of(&id);
                self.push_event(
                    &format!("open: {name} · attached with full history"),
                    Some(id.clone()),
                );
                self.selected = Some((path.clone(), id.clone()));
                self.screen = Screen::Terminal;
                // уже открыта — переход к панели; иначе новая вкладка или сплит
                let split = self.pending_split.take();
                self.ws.open(&path, &id, split);
                let (p2, i2) = (path.clone(), id.clone());
                Task::batch([
                    perform(
                        move || ensure_unless_failed(&p2, &i2).map(|_| String::new()),
                        move |r| done(r, Some(id)),
                    ),
                    self.refresh(path),
                ])
            }
            Msg::AdoptSession {
                path,
                agent,
                id,
                title,
                fork,
            } => {
                let verb = if fork { "fork" } else { "resume" };
                self.push_event(&format!("{verb} {agent} conversation: {title}"), None);
                let args = self.launch.args(&agent);
                let mem_max = self.launch.mem_max.clone();
                perform(
                    move || adopt_session(&path, &agent, &id, &title, fork, args, mem_max),
                    |r| match r {
                        Ok((id, path)) => Msg::OpenTerminal { path, id },
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            Msg::NewAdhoc { path, agent } => {
                self.push_event(&format!("starting {agent}…"), None);
                let opts = self.launch.clone();
                perform(
                    move || new_adhoc_session(&path, &agent, opts),
                    |r| match r {
                        Ok((id, path)) => Msg::OpenTerminal { path, id },
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            Msg::StopAssignment { path, id } => {
                let name = self.name_of(&id);
                self.push_event(
                    &format!("stop {name}: SIGTERM group → 5s → SIGKILL"),
                    Some(id.clone()),
                );
                let refresh = self.refresh(path);
                let i2 = id.clone();
                perform(
                    move || {
                        client::connect_or_spawn()?.call_stop(&i2)?;
                        Ok(format!("{i2} stopped"))
                    },
                    move |r| done(r.map(|_| "stopped".into()), Some(id)),
                )
                .chain(refresh)
            }
            Msg::RestartAssignment { path, id } => {
                let name = self.name_of(&id);
                self.push_event(
                    &format!("resume {name}: same agent session id"),
                    Some(id.clone()),
                );
                let refresh = self.refresh(path.clone());
                let i2 = id.clone();
                perform(
                    move || {
                        // Restart из терминала работающей сессии = stop + resume
                        if let Ok(mut c) = Connection::connect() {
                            if c.list()?.iter().any(|i| {
                                i.name == i2 && i.status == protoagent_protocol::Status::Running
                            }) {
                                c.call_stop(&i2)?;
                            }
                        }
                        ensure_and_record(&path, &i2).map(|_| "running".to_string())
                    },
                    move |r| done(r, Some(id)),
                )
                .chain(refresh)
            }
            Msg::DeleteAssignment { path, id } => {
                self.modal = None;
                let name = self.name_of(&id);
                self.ws.close_id(&id);
                if self.screen == Screen::Terminal && self.ws.is_empty() {
                    self.screen = Screen::Project(path.clone());
                }
                if self.selected.as_ref().is_some_and(|(_, i)| *i == id) {
                    self.selected = None;
                }
                let refresh = self.refresh(path.clone());
                perform(
                    move || {
                        let a = protoagent_core::daemon::delete_assignment(
                            &mut client::connect_or_spawn()?,
                            &path,
                            &id,
                        )?;
                        Ok(if a.worktree.is_empty() {
                            format!("deleted {name}: JSON + log + daemon session")
                        } else {
                            format!(
                                "deleted {name}; worktree kept (unsaved work): {} on {}",
                                a.worktree, a.branch
                            )
                        })
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            Msg::PinAssignment { path, id, name } => {
                let n = name.trim().to_string();
                if n.is_empty() {
                    return Task::none();
                }
                self.modal = None;
                let refresh = self.refresh(path.clone());
                let i2 = id.clone();
                let a = self
                    .states
                    .get(&path)
                    .and_then(|p| p.assignments.iter().find(|a| a.id == id).cloned());
                perform(
                    move || {
                        super::roles::pin_as_role(&path, &i2, &n, a)?;
                        Ok(format!("pinned as \"{n}\": role saved, session id kept"))
                    },
                    move |r| done(r, Some(id)),
                )
                .chain(refresh)
            }
            Msg::BudgetApply {
                path,
                agent,
                high,
                max,
            } => {
                self.modal = None;
                match profiles::write_project_budget(&path, &agent, &high, &max) {
                    Ok(_) => self.push_event(
                        &format!("budget {agent}: memory.high {high} / memory.max {max} — applies on next start"),
                        None,
                    ),
                    Err(e) => self.push_event(&format!("budget: {e}"), None),
                }
                self.refresh(path)
            }
            Msg::SessPress(id) => {
                self.sess_drag = Some(id);
                self.sess_moved = false;
                Task::none()
            }
            Msg::SessExit(id) => {
                if self.sess_hover.as_deref() == Some(id.as_str()) {
                    self.sess_hover = None;
                }
                Task::none()
            }
            Msg::SessEnter { path, id } => {
                self.sess_hover = Some(id.clone());
                let Some(from) = self.sess_drag.clone().filter(|f| *f != id) else {
                    return Task::none();
                };
                // the rail lists the home card's sessions in the manual order
                let Some(card) = self.home.cards.iter().find(|c| c.path == path) else {
                    return Task::none();
                };
                let mut ids: Vec<String> = data::ordered(&card.assignments, self.order.get(&path))
                    .iter()
                    .map(|a| a.id.clone())
                    .collect();
                // `from` of another project is not in `ids`: no cross-project moves
                if let (Some(i), Some(j)) = (
                    ids.iter().position(|x| *x == from),
                    ids.iter().position(|x| *x == id),
                ) {
                    let a = ids.remove(i);
                    ids.insert(j, a);
                    if let Some(p) = self.states.get_mut(&path) {
                        p.assignments.sort_by_key(|a| {
                            ids.iter().position(|x| *x == a.id).map_or(0, |i| i + 1)
                        });
                    }
                    // в памяти сразу — чтобы фоновое обновление проекта не откатило; на диск при отпускании
                    self.order.insert(path, ids);
                    self.sess_moved = true;
                }
                Task::none()
            }
            Msg::SessRelease { path, id } => {
                self.panel_drag = None;
                let Some(from) = self.sess_drag.take() else {
                    return Task::none();
                };
                if self.sess_moved {
                    data::save_ui_state(&self.ui_state());
                    return Task::none();
                }
                if from == id {
                    return self.update(Msg::OpenTerminal { path, id });
                }
                Task::none()
            }
            Msg::ToggleProject(path) => {
                if !self.collapsed.remove(&path) {
                    self.collapsed.insert(path);
                }
                Task::none()
            }
            Msg::PinProject(path) => {
                if !self.pinned.remove(&path) {
                    self.pinned.insert(path);
                }
                Task::none()
            }
            Msg::ProjPress(path) => {
                self.proj_drag = Some(path);
                self.proj_drop = None;
                Task::none()
            }
            Msg::ProjEnter(path) => {
                self.proj_hover = Some(path.clone());
                if self.proj_drag.as_ref().is_some_and(|d| *d != path) {
                    self.proj_drop = Some(path);
                }
                Task::none()
            }
            Msg::ProjExit(path) => {
                if self.proj_hover.as_ref() == Some(&path) {
                    self.proj_hover = None;
                }
                Task::none()
            }
            Msg::ProjRelease(target) => {
                self.proj_drop = None;
                let Some(from) = self.proj_drag.take() else {
                    return Task::none();
                };
                if from == target {
                    return self.update(Msg::OpenProject(target));
                }
                let mut paths: Vec<String> =
                    self.rail_cards().iter().map(|c| c.path.clone()).collect();
                paths.retain(|p| *p != from);
                let to = paths
                    .iter()
                    .position(|p| *p == target)
                    .unwrap_or(paths.len());
                paths.insert(to, from.clone());
                // dropped among pinned projects pins it, among the rest unpins it
                if self.pinned.contains(&target) {
                    self.pinned.insert(from);
                } else {
                    self.pinned.remove(&from);
                }
                self.project_order = paths;
                Task::none()
            }
            Msg::StepSession(d) => {
                let term = self.screen == Screen::Terminal;
                // in the terminal only sessions with an open pane: stepping must not start agents
                let list: Vec<(String, String)> = self
                    .flat_sessions()
                    .into_iter()
                    .filter(|(_, id)| !term || self.ws.terms.contains_key(id))
                    .collect();
                let cur = if term {
                    self.ws.focused_id().map(str::to_string)
                } else {
                    self.selected.as_ref().map(|(_, id)| id.clone())
                };
                let Some((path, id)) = step(&list, cur.as_deref(), d).cloned() else {
                    return Task::none();
                };
                if term {
                    self.ws.open(&path, &id, None);
                    self.selected = Some((path, id));
                    return Task::none();
                }
                self.update(Msg::SelectSession { path, id })
            }
            _ => Task::none(),
        }
    }
}

/// The item `d` steps from `cur` in `list`, wrapping; no current item: the first (or last).
pub(crate) fn step<'a>(
    list: &'a [(String, String)],
    cur: Option<&str>,
    d: i32,
) -> Option<&'a (String, String)> {
    let n = list.len() as i32;
    let i = match cur.and_then(|c| list.iter().position(|(_, id)| id == c)) {
        Some(i) => (i as i32 + d).rem_euclid(n.max(1)),
        None if d > 0 => 0,
        None => n - 1,
    };
    list.get(usize::try_from(i).ok()?)
}

pub(crate) fn new_adhoc_session(
    path: &str,
    agent: &str,
    opts: data::LaunchOpts,
) -> anyhow::Result<(String, String)> {
    let spec = protoagent_protocol::NewAssignment {
        name: format!("quick-{}", &protoagent_core::store::new_id()[..4]),
        unique_name: true,
        agent: agent.to_string(),
        adhoc: true,
        args: opts.args(agent),
        prompt: if data::claude_only(agent) {
            opts.prompt
        } else {
            String::new()
        },
        worktree: opts.worktree,
        mem_max: opts.mem_max,
        ..Default::default()
    };
    // OpenTerminal starts it right after (ensure + the id the daemon assigns)
    let a = protoagent_core::daemon::new_assignment(
        &mut client::connect_or_spawn()?,
        path,
        spec,
        false,
        None,
    )?;
    Ok((a.id, a.workdir))
}

/// Задание для существующего разговора агента: имя — из его заголовка.
/// Тот же session id уже привязан → открываем существующее задание.
/// `fork` — разговор живой в другом приложении: новое задание продолжает его
/// копией (`claude --resume … --fork-session`), оригинал не трогается.
pub(crate) fn adopt_session(
    path: &str,
    agent: &str,
    sid: &str,
    title: &str,
    fork: bool,
    args: Vec<String>,
    mem_max: String,
) -> anyhow::Result<(String, String)> {
    if !fork {
        let store = Store::open(path)?;
        if let Some(a) = store
            .list()?
            .into_iter()
            .find(|a| a.agent_session_id == sid)
        {
            return Ok((a.id, a.workdir));
        }
    }
    let spec = protoagent_protocol::NewAssignment {
        name: adopt_name(agent, sid, title, fork),
        unique_name: true,
        agent: agent.to_string(),
        // у форка свой id — его найдёт discovery демона и запишет сюда
        agent_session_id: if fork { String::new() } else { sid.to_string() },
        // роль назначает пользователь (Pin), открытый разговор — без роли
        adhoc: true,
        args,
        mem_max,
        ..Default::default()
    };
    let a = protoagent_core::daemon::new_assignment(
        &mut client::connect_or_spawn()?,
        path,
        spec,
        false,
        fork.then(|| sid.to_string()),
    )?;
    Ok((a.id, a.workdir))
}

/// Name of an adopted conversation: its title, at most 32 chars; the daemon makes it unique.
pub(crate) fn adopt_name(agent: &str, sid: &str, title: &str, fork: bool) -> String {
    let title = if fork {
        format!("{} · fork", title.trim())
    } else {
        title.to_string()
    };
    let base: String = title.trim().chars().take(32).collect();
    let base = base.trim();
    if base.is_empty() {
        format!("{agent}-{}", sid.chars().take(8).collect::<String>())
    } else {
        base.to_string()
    }
}

/// ensure сессии; id, назначенный демоном, записывается в задание.
pub(crate) fn ensure_and_record(workdir: &str, key: &str) -> anyhow::Result<()> {
    protoagent_core::daemon::open_assignment(&mut client::connect_or_spawn()?, workdir, key)?;
    Ok(())
}

/// Looking at a session must not restart it: a failed one keeps its state and output until
/// an explicit Restart (`RestartAssignment`).
pub(crate) fn ensure_unless_failed(workdir: &str, key: &str) -> anyhow::Result<()> {
    let mut c = client::connect_or_spawn()?;
    if !has_failed(&c.list()?, key) {
        protoagent_core::daemon::open_assignment(&mut c, workdir, key)?;
    }
    Ok(())
}

fn has_failed(sessions: &[protoagent_protocol::SessionInfo], name: &str) -> bool {
    use protoagent_protocol::Status;
    sessions
        .iter()
        .any(|i| i.name == name && i.status == Status::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failed_session_skips_ensure() {
        use protoagent_protocol::{SessionInfo, Status};
        let s = |name: &str, status| SessionInfo {
            name: name.into(),
            status,
            ..Default::default()
        };
        let list = [s("f", Status::Failed), s("d", Status::Stopped)];
        assert!(has_failed(&list, "f"));
        assert!(!has_failed(&list, "d"));
        assert!(!has_failed(&list, "new"));
    }

    #[test]
    fn step_wraps_and_starts_at_the_ends() {
        let l: Vec<(String, String)> = ["a", "b", "c"]
            .iter()
            .map(|x| ("/p".to_string(), x.to_string()))
            .collect();
        assert_eq!(step(&l, Some("c"), 1).map(|x| x.1.as_str()), Some("a"));
        assert_eq!(step(&l, Some("a"), -1).map(|x| x.1.as_str()), Some("c"));
        assert_eq!(step(&l, None, -1).map(|x| x.1.as_str()), Some("c"));
        assert_eq!(step(&l, Some("gone"), 1).map(|x| x.1.as_str()), Some("a"));
        assert!(step(&[], None, 1).is_none());
    }

    #[test]
    fn adopt_names() {
        assert_eq!(
            adopt_name("opencode", "ses_1", " Проверка работы ", false),
            "Проверка работы"
        );
        assert_eq!(adopt_name("claude", "s", "Plan", true), "Plan · fork");
        assert_eq!(
            adopt_name("opencode", "ses_123456789", "  ", false),
            "opencode-ses_1234"
        );
        assert_eq!(adopt_name("a", "s", &"x".repeat(40), false).len(), 32);
    }
}
