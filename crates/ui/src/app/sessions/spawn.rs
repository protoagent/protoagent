//! Creating, adopting and ensuring sessions; the helpers `handle_sessions` shares.

use super::*;

/// A session just created or adopted on `project`'s node: open its terminal. The daemon
/// answers (id, workdir); the terminal's project is that workdir, as before the keys.
pub(super) fn open_new(
    project: &ProjectKey,
    after: Option<String>,
    r: anyhow::Result<(String, String)>,
) -> Msg {
    match r {
        Ok((id, path)) => Msg::Session(SessionMsg::Created {
            session: project.session(id),
            project: ProjectKey {
                node: project.node.clone(),
                path,
            },
            after,
        }),
        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
    }
}

/// `ids` with `new` right after `after`; at the end when `after` is not in `ids`.
pub(super) fn place_after(mut ids: Vec<String>, new: &str, after: Option<&str>) -> Vec<String> {
    ids.retain(|x| x != new);
    let at = after
        .and_then(|a| ids.iter().position(|x| x == a))
        .map_or(ids.len(), |i| i + 1);
    ids.insert(at, new.to_string());
    ids
}

/// The item `d` steps from `cur` in `list`, wrapping; no current item: the first (or last).
pub(crate) fn step<'a, K: PartialEq>(
    list: &'a [(ProjectKey, K)],
    cur: Option<&K>,
    d: i32,
) -> Option<&'a (ProjectKey, K)> {
    let n = list.len() as i32;
    let i = match cur.and_then(|c| list.iter().position(|(_, s)| s == c)) {
        Some(i) => (i as i32 + d).rem_euclid(n.max(1)),
        None if d > 0 => 0,
        None => n - 1,
    };
    list.get(usize::try_from(i).ok()?)
}

/// Builds the [`protoagent_protocol::NewAssignment`] used when pressing `Run` on a skill or
/// command in the Config tab: uses the user's default agent and launch options, attaches a linked
/// role if present, and switches `Default` permissions to `DontAsk` for scoped entities.
pub(crate) fn entity_run_assignment(
    name: &str,
    agent: &str,
    mut opts: persist::LaunchOpts,
    token: String,
    role_id: Option<String>,
    scoped: bool,
) -> protoagent_protocol::NewAssignment {
    opts.sanitize_for_agent(agent);
    if scoped
        && persist::agent_caps(agent)
            .permissions
            .is_some_and(|p| p.dont_ask_mode.is_some())
    {
        opts.perm = persist::Perm::DontAsk;
    }
    let caps = persist::agent_caps(agent);
    let args = opts.args(agent);
    let adhoc = role_id.is_none();
    protoagent_protocol::NewAssignment {
        name: name.to_string(),
        unique_name: true,
        agent: agent.to_string(),
        adhoc,
        args,
        prompt: if caps.user_prompt {
            token
        } else {
            String::new()
        },
        worktree: opts.worktree,
        mem_max: opts.mem_max,
        headless: opts.headless && caps.headless,
        role: role_id.unwrap_or_default(),
        ..Default::default()
    }
}

pub(crate) fn new_adhoc_session(
    d: &Daemon,
    path: &str,
    agent: &str,
    opts: persist::LaunchOpts,
) -> anyhow::Result<(String, String)> {
    let caps = persist::agent_caps(agent);
    let spec = protoagent_protocol::NewAssignment {
        name: format!("{agent}-{}", &protoagent_core::store::new_id()[..4]),
        unique_name: true,
        agent: agent.to_string(),
        adhoc: true,
        args: opts.args(agent),
        prompt: if caps.user_prompt {
            opts.prompt
        } else {
            String::new()
        },
        worktree: opts.worktree,
        mem_max: opts.mem_max,
        headless: opts.headless && caps.headless,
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

/// Assignment for an existing agent conversation: name comes from its title.
/// Same session id already attached → open the existing assignment.
/// `fork` — conversation is live in another app: the new assignment continues it
/// as a copy (`claude --resume … --fork-session`), leaving the original untouched.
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
    let mut conn = d.connect_or_start()?;
    if !fork {
        if let Ok(list) = protoagent_core::client::daemon::assignments(&mut conn, path) {
            if let Some(a) = list.into_iter().find(|a| a.agent_session_id == sid) {
                return Ok((a.id, a.workdir));
            }
        }
    }
    let spec = protoagent_protocol::NewAssignment {
        name: adopt_name(agent, sid, title, fork),
        unique_name: true,
        agent: agent.to_string(),
        // a fork gets its own id — daemon discovery will find and record it here
        agent_session_id: if fork { String::new() } else { sid.to_string() },
        // role is assigned by the user (Pin); an open conversation starts without a role
        adhoc: true,
        args,
        mem_max,
        ..Default::default()
    };
    let a = protoagent_core::client::daemon::new_assignment(
        &mut conn,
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

/// Ensures the session exists; the daemon-assigned id is recorded on the assignment.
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

/// Opening a pane: start the session only if the daemon has none under `key`. A stopped
/// one shows its history; only a key in the pane resumes it (termworker).
pub(crate) fn ensure_listed(d: &Daemon, workdir: &str, key: &str) -> anyhow::Result<()> {
    let mut c = d.connect_or_start()?;
    if !is_listed(&c.list()?, key) {
        protoagent_core::client::daemon::open_assignment(&mut c, workdir, key)?;
    }
    Ok(())
}

pub(super) fn is_listed(sessions: &[protoagent_protocol::SessionInfo], name: &str) -> bool {
    sessions.iter().any(|i| i.name == name)
}

pub(super) fn has_failed(sessions: &[protoagent_protocol::SessionInfo], name: &str) -> bool {
    use protoagent_protocol::Status;
    sessions
        .iter()
        .any(|i| i.name == name && i.status == Status::Failed)
}

/// Close (true) or reopen (false) an assignment through the daemon.
pub(super) fn set_closed(
    c: &mut protoagent_protocol::client::Connection,
    path: &str,
    id: &str,
    closed: bool,
) -> anyhow::Result<()> {
    let patch = protoagent_protocol::AssignmentPatch {
        closed: Some(closed),
        ..Default::default()
    };
    protoagent_core::client::daemon::update_assignment(c, path, id, patch)?;
    Ok(())
}

impl App {
    /// A session just took its place in a group: it becomes the selection, the node keeps it
    /// listed, its project refreshes.
    pub(crate) fn attached(&mut self, project: ProjectKey, session: SessionKey) -> Task<Msg> {
        let refresh = self.refresh(&project);
        let (path, id, d) = (
            project.path.clone(),
            session.id.clone(),
            Daemon::for_node(&session.node),
        );
        self.selected = Some((project, session.clone()));
        Task::batch([
            perform(
                move || ensure_listed(&d, &path, &id).map(|_| String::new()),
                move |r| done(r, Some(session)),
            ),
            refresh,
        ])
    }
}
