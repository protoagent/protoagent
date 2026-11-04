//! Session operations: open, adopt, start/stop/restart/delete assignments, rail fold/pin.

use crate::*;

impl App {
    pub(crate) fn handle_sessions(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::SelectSession { path, id } => {
                // opening a ready session in the inspector takes it out of `needs_me`
                self.mark_seen(&id);
                self.selected = Some((ProjectKey::local(path), SessionKey::local(id)));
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
                let key = (ProjectKey::local(&path), SessionKey::local(&id));
                self.screen = Screen::Terminal;
                // уже открыта — переход к панели; иначе новая вкладка или сплит
                let split = self.pending_split.take();
                self.ws.open(&key.0, &key.1, split);
                self.selected = Some(key);
                let (p2, i2, d) = (path.clone(), id.clone(), self.daemon.clone());
                Task::batch([
                    perform(
                        move || ensure_unless_failed(&d, &p2, &i2).map(|_| String::new()),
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
                let d = self.daemon.clone();
                perform(
                    move || adopt_session(&d, &path, &agent, &id, &title, fork, args, mem_max),
                    |r| match r {
                        Ok((id, path)) => Msg::OpenTerminal { path, id },
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            Msg::NewAdhoc { path, agent } => {
                self.push_event(&format!("starting {agent}…"), None);
                let (opts, d) = (self.launch.clone(), self.daemon.clone());
                perform(
                    move || new_adhoc_session(&d, &path, &agent, opts),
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
                let (i2, d) = (id.clone(), self.daemon.clone());
                perform(
                    move || {
                        d.connect_or_start()?.call_stop(&i2)?;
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
                let (i2, d) = (id.clone(), self.daemon.clone());
                perform(
                    move || {
                        // Restart из терминала работающей сессии = stop + resume
                        if let Ok(mut c) = d.connect() {
                            if c.list()?.iter().any(|i| {
                                i.name == i2 && i.status == protoagent_protocol::Status::Running
                            }) {
                                c.call_stop(&i2)?;
                            }
                        }
                        ensure_and_record(&d, &path, &i2).map(|_| "running".to_string())
                    },
                    move |r| done(r, Some(id)),
                )
                .chain(refresh)
            }
            Msg::DeleteAssignment { path, id } => {
                self.modal = None;
                let name = self.name_of(&id);
                self.ws.close_session(&SessionKey::local(&id));
                if self.screen == Screen::Terminal && self.ws.is_empty() {
                    self.screen = Screen::Project(ProjectKey::local(&path));
                }
                if self.selected.as_ref().is_some_and(|(_, s)| s.id == id) {
                    self.selected = None;
                }
                let refresh = self.refresh(path.clone());
                let d = self.daemon.clone();
                perform(
                    move || {
                        let a = protoagent_core::client::daemon::delete_assignment(
                            &mut d.connect_or_start()?,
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
                let (i2, d) = (id.clone(), self.daemon.clone());
                let a = self
                    .states
                    .get(&ProjectKey::local(&path))
                    .and_then(|p| p.assignments.iter().find(|a| a.id == id).cloned());
                perform(
                    move || {
                        super::roles::pin_as_role(&d, &path, &i2, &n, a)?;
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
            Msg::ToggleProject(path) => {
                let key = ProjectKey::local(path);
                if !self.collapsed.remove(&key) {
                    self.collapsed.insert(key);
                }
                Task::none()
            }
            Msg::PinProject(path) => {
                let key = ProjectKey::local(path);
                if !self.pinned.remove(&key) {
                    self.pinned.insert(key);
                }
                Task::none()
            }
            Msg::StepSession(d) => {
                let term = self.screen == Screen::Terminal;
                // in the terminal only sessions with an open pane: stepping must not start agents
                let list: Vec<(ProjectKey, SessionKey)> = self
                    .flat_sessions()
                    .into_iter()
                    .filter(|(_, s)| !term || self.ws.terms.contains_key(s))
                    .collect();
                let cur = if term {
                    self.ws.focused_key().cloned()
                } else {
                    self.selected.as_ref().map(|(_, s)| s.clone())
                };
                let Some((project, session)) = step(&list, cur.as_ref(), d).cloned() else {
                    return Task::none();
                };
                if term {
                    self.ws.open(&project, &session, None);
                    self.selected = Some((project, session));
                    return Task::none();
                }
                self.update(Msg::SelectSession {
                    path: project.path,
                    id: session.id,
                })
            }
            _ => Task::none(),
        }
    }
}

/// The item `d` steps from `cur` in `list`, wrapping; no current item: the first (or last).
pub(crate) fn step<'a>(
    list: &'a [(ProjectKey, SessionKey)],
    cur: Option<&SessionKey>,
    d: i32,
) -> Option<&'a (ProjectKey, SessionKey)> {
    let n = list.len() as i32;
    let i = match cur.and_then(|c| list.iter().position(|(_, s)| s == c)) {
        Some(i) => (i as i32 + d).rem_euclid(n.max(1)),
        None if d > 0 => 0,
        None => n - 1,
    };
    list.get(usize::try_from(i).ok()?)
}

pub(crate) fn new_adhoc_session(
    d: &Daemon,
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
    let a = protoagent_core::client::daemon::new_assignment(
        &mut d.connect_or_start()?,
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn adopt_session(
    d: &Daemon,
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
    let a = protoagent_core::client::daemon::new_assignment(
        &mut d.connect_or_start()?,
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
pub(crate) fn ensure_and_record(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    protoagent_core::client::daemon::open_assignment(&mut d.connect_or_start()?, workdir, key)?;
    Ok(())
}

/// Looking at a session must not restart it: a failed one keeps its state and output until
/// an explicit Restart (`RestartAssignment`).
pub(crate) fn ensure_unless_failed(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    let mut c = d.connect_or_start()?;
    if !has_failed(&c.list()?, key) {
        protoagent_core::client::daemon::open_assignment(&mut c, workdir, key)?;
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
        let p = ProjectKey::local("/p");
        let l: Vec<_> = ["a", "b", "c"].map(|x| (p.clone(), p.session(x))).into();
        let at = |id: &str| Some(p.session(id));
        let id = |x: Option<&(ProjectKey, SessionKey)>| x.map(|x| x.1.id.clone());
        assert_eq!(id(step(&l, at("c").as_ref(), 1)).as_deref(), Some("a"));
        assert_eq!(id(step(&l, at("a").as_ref(), -1)).as_deref(), Some("c"));
        assert_eq!(id(step(&l, None, -1)).as_deref(), Some("c"));
        assert_eq!(id(step(&l, at("gone").as_ref(), 1)).as_deref(), Some("a"));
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
