//! Assignment files have one writer — the daemon. Clients (window, CLI) send these requests
//! and only read the files; every read-modify-write runs under `Manager::assign_lock`, so a
//! pin from the window and a session id found by discovery no longer overwrite each other.

use crate::manager::Manager;
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::{now_rfc3339, AssignmentPatch, NewAssignment, Status};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

impl Manager {
    pub fn assignment_new(
        &self,
        workdir: &str,
        spec: NewAssignment,
        start: bool,
        fork_from: Option<String>,
    ) -> anyhow::Result<Assignment> {
        let resolved_kind = self
            .resolve_profile(workdir, &spec.agent)
            .map(|p| protoagent_core::agent::for_profile(&p))
            .unwrap_or_else(|_| protoagent_core::agent::AgentKind::from_name(&spec.agent));
        anyhow::ensure!(
            !spec.headless || resolved_kind.caps().headless,
            "headless mode is not supported for agent \"{}\"",
            spec.agent
        );
        // before the file and worktree exist: a refused start would leave them behind
        if start || fork_from.is_some() {
            self.refuse_if_halted()?;
        }
        let a = self.assignment_create(workdir, spec, None)?;
        match (start, fork_from) {
            // the fork gets its own id later — discovery writes it into the assignment
            (_, Some(from)) => {
                self.fork(&a.id, &a.agent, &a.workdir, &from, BTreeMap::new())?;
                Ok(a)
            }
            (true, None) => self.assignment_open(workdir, &a.id),
            (false, None) => Ok(a),
        }
    }

    /// A pipeline step: an assignment of run `run_id` in the run's `worktree`/`branch`.
    /// Unlike `assignment_new` it ignores the one-live-session-per-role rule, creates no
    /// worktree of its own and does not start; the engine opens it.
    #[allow(clippy::too_many_arguments)]
    pub fn assignment_new_step(
        &self,
        workdir: &str,
        spec: NewAssignment,
        run_id: &str,
        step_id: &str,
        worktree: &str,
        branch: &str,
        sandbox: Option<bool>,
    ) -> anyhow::Result<Assignment> {
        anyhow::ensure!(!run_id.is_empty(), "step assignment without a run id");
        self.assignment_create(
            workdir,
            spec,
            Some((run_id, step_id, worktree, branch, sandbox)),
        )
    }

    /// Writes a new assignment file; `step` is (run id, step id, worktree, branch, sandbox) of a pipeline run.
    fn assignment_create(
        &self,
        workdir: &str,
        spec: NewAssignment,
        step: Option<(&str, &str, &str, &str, Option<bool>)>,
    ) -> anyhow::Result<Assignment> {
        self.resolve_profile(workdir, &spec.agent)?; // unknown agent fails before anything is written
        let store = Store::open_in(&self.reg.home, workdir)?;
        let name = spec.name.trim();
        anyhow::ensure!(!name.is_empty(), "assignment name is empty");
        // one live session per role, whatever a client's stale list says. Outside the lock:
        // a create starts no session, so holding it would not make this check atomic anyway
        if !spec.role.is_empty() && step.is_none() {
            let live = store.list()?.into_iter().find(|a| {
                a.role == spec.role
                    && a.run.is_empty()
                    && self
                        .reg
                        .get(&a.id)
                        .is_ok_and(|s| matches!(s.status(), Status::Running | Status::Restarting))
            });
            if let Some(a) = live {
                return Ok(a);
            }
        }
        let mem_max = spec.mem_max.trim();
        anyhow::ensure!(
            mem_max.is_empty()
                || protoagent_core::budgets::parse_size(mem_max).is_some_and(|b| b > 0),
            "invalid memory limit \"{mem_max}\": use a size such as 4G or 512M"
        );
        let id = new_id();
        let add_worktree_for = step.is_none() && spec.worktree;
        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let unique = {
            let mut creating = proj_lock.lock().unwrap();
            let existing = store.taken_names();
            let taken = |n: &str| existing.contains(n) || creating.contains(n);
            let mut unique = name.to_string();
            let mut n = 2;
            while taken(&unique) {
                anyhow::ensure!(spec.unique_name, "assignment \"{name}\" already exists");
                unique = format!("{name} ({n})");
                n += 1;
            }
            // reserved until saved: the lock is let go in between (a worktree's git checkout
            // can take long), and an unsaved name is not on disk for `taken_names` to see
            creating.insert(unique.clone());
            unique
        };
        // the slug comes from the unique name; nothing is saved on failure
        let added = add_worktree_for.then(|| add_worktree(&store.workdir, &unique, &id));
        let mut creating = proj_lock.lock().unwrap();
        let (run, step_id, worktree, branch, sandbox) = match (step, added) {
            (Some((run, step_id, wt, br, sandbox)), _) => (
                run.to_string(),
                step_id.to_string(),
                wt.to_string(),
                br.to_string(),
                sandbox,
            ),
            (None, Some(added)) => match added {
                Ok((wt, br)) => (String::new(), String::new(), wt, br, None),
                Err(e) => {
                    creating.remove(&unique);
                    return Err(e);
                }
            },
            (None, None) => Default::default(),
        };
        let now = now_rfc3339();
        let a = Assignment {
            id,
            run,
            step: step_id,
            worktree,
            branch,
            sandbox,
            name: unique.clone(),
            agent: spec.agent,
            agent_session_id: spec.agent_session_id,
            workdir: store.workdir.to_string_lossy().to_string(),
            status: AssignmentStatus::Created,
            adhoc: spec.adhoc,
            created_at: now.clone(),
            last_opened_at: now,
            args: spec.args,
            prompt: spec.prompt,
            mem_max: spec.mem_max.trim().to_string(),
            role: spec.role,
            headless: spec.headless,
            fork_at: spec.fork_at,
            ..Default::default()
        };
        let saved = store.save(&a);
        // saved: `taken_names` sees it on disk; failed: the name is free again
        creating.remove(&unique);
        drop(creating);
        saved?;
        self.reg.projects_changed();
        Ok(a)
    }

    pub fn assignment_open(&self, workdir: &str, key: &str) -> anyhow::Result<Assignment> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        // the spawn happens outside the lock: discovery of another session must not wait on it
        let info = self.ensure(
            &a.id,
            &a.agent,
            &a.workdir,
            Some(a.agent_session_id),
            BTreeMap::new(),
        )?;
        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let a = {
            let _guard = proj_lock.lock().unwrap();
            let mut a = store.get(&a.id)?;
            if a.agent_session_id.is_empty() && !info.agent_session_id.is_empty() {
                a.agent_session_id = info.agent_session_id;
            }
            a.last_opened_at = now_rfc3339();
            a.status = AssignmentStatus::Running;
            a.moved_to.clear();
            store.save(&a)?;
            a
        };
        self.reg.projects_changed();
        Ok(a)
    }

    pub fn assignment_update(
        &self,
        workdir: &str,
        key: &str,
        patch: AssignmentPatch,
    ) -> anyhow::Result<Assignment> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let a = {
            let creating = proj_lock.lock().unwrap();
            let mut a = store.get(key)?;
            if let Some(name) = patch.name {
                let name = name.trim();
                anyhow::ensure!(!name.is_empty(), "assignment name is empty");
                // a create adding its worktree outside the lock has reserved its name
                let reserved = creating.contains(name);
                anyhow::ensure!(
                    name == a.name || !(store.name_taken(name) || reserved),
                    "name \"{name}\" is already taken"
                );
                a.name = name.to_string();
            }
            if let Some(adhoc) = patch.adhoc {
                a.adhoc = adhoc;
            }
            if let Some(sid) = patch.agent_session_id {
                a.agent_session_id = sid;
            }
            if let Some(role) = patch.role {
                a.role = role;
            }
            if let Some(closed) = patch.closed {
                a.closed = closed;
            }
            if let Some(title) = patch.title {
                a.title = title.trim().to_string();
            }
            if let Some(to) = patch.moved_to {
                a.moved_to = to;
            }
            if let Some(args) = patch.args {
                a.args = args;
            }
            store.save(&a)?;
            a
        };
        self.reg.projects_changed();
        Ok(a)
    }

    pub fn assignment_delete(&self, workdir: &str, key: &str) -> anyhow::Result<Assignment> {
        let store = Store::open_in(&self.reg.home, workdir)?;
        let a = store.get(key)?;
        self.delete(&a.id)?; // the agent is stopped before its worktree is touched
                             // a run's worktree belongs to the run, not to its step
        let kept = (!a.worktree.is_empty() && a.run.is_empty())
            .then(|| remove_worktree(&a).err())
            .flatten();
        let proj_lock = self.assign_lock.for_project(&store.workdir);
        let gone = {
            let _guard = proj_lock.lock().unwrap();
            let mut gone = store.delete(&a.id)?;
            crate::holdout::Holdout::remove(&self.reg.home, &a.id);
            match kept {
                Some(why) => dwarn!(
                    "daemon",
                    "assignment {}: worktree {} kept: {why:#}",
                    a.id,
                    a.worktree
                ),
                None if a.run.is_empty() => gone.worktree.clear(),
                None => {}
            }
            gone
        };
        self.reg.projects_changed();
        Ok(gone)
    }
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = protoagent_sys::OwnCommand::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `git worktree add -b pa/<slug>` from HEAD at `<repo>/../<repo>-wt/<slug>`: next to the repo,
/// so the user sees it and it is on the same disk, yet outside the main checkout's tree.
/// Returns (the agent's cwd inside the worktree, branch).
pub(crate) fn add_worktree(
    workdir: &Path,
    name: &str,
    id: &str,
) -> anyhow::Result<(String, String)> {
    let (base, prefix) = worktree_base(workdir)?;
    let mut slug: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(40)
        .collect();
    let branch_exists = |s: &str| {
        let r = format!("refs/heads/pa/{s}");
        git(workdir, &["rev-parse", "--verify", "--quiet", &r]).is_ok()
    };
    // a kept branch or folder of an earlier assignment with this name: add the id
    if slug.is_empty() || base.join(&slug).exists() || branch_exists(&slug) {
        slug = format!("{slug}-{id}").trim_start_matches('-').to_string();
    }
    let path = base.join(&slug);
    let branch = format!("pa/{slug}");
    git(
        workdir,
        &["worktree", "add", "-b", &branch, &path.to_string_lossy()],
    )?;
    Ok((worktree_cwd(path, &prefix), branch))
}

/// Where worktrees of the repo holding `workdir` go (`<repo>/../<repo>-wt`), and the
/// project's subfolder in the repo ("" or `sub/`).
pub(crate) fn worktree_base(workdir: &Path) -> anyhow::Result<(PathBuf, String)> {
    let top = git(workdir, &["rev-parse", "--show-toplevel"]).map_err(|e| {
        anyhow::anyhow!(
            "worktree: {} is not in a git repository ({e:#})",
            workdir.display()
        )
    })?;
    let top = PathBuf::from(top);
    // a project in a subfolder of the repo runs in the same subfolder of the worktree
    let prefix = git(workdir, &["rev-parse", "--show-prefix"])?;
    let repo = top.file_name().unwrap_or_default().to_string_lossy();
    let base = top.parent().unwrap_or(&top).join(format!("{repo}-wt"));
    Ok((base, prefix))
}

/// The agent's cwd in the worktree at `path`: the project's subfolder `prefix` of it.
pub(crate) fn worktree_cwd(path: PathBuf, prefix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    let cwd = if prefix.is_empty() {
        path
    } else {
        path.join(prefix)
    };
    cwd.to_string_lossy().to_string()
}

/// Removes the worktree only if nothing in it can be lost: plain `git worktree remove` refuses
/// modified or untracked files, and a branch with commits on no other branch or remote keeps
/// it too. The branch itself always stays.
pub(crate) fn remove_worktree(a: &Assignment) -> anyhow::Result<()> {
    let top = git(Path::new(&a.worktree), &["rev-parse", "--show-toplevel"])?;
    let repo = Path::new(&a.workdir);
    let exclude = format!("--exclude={}", a.branch);
    let only_here = git(
        repo,
        &[
            "rev-list",
            "--count",
            &a.branch,
            "--not",
            &exclude,
            "--branches",
            "--remotes",
        ],
    )?;
    anyhow::ensure!(
        only_here == "0",
        "branch {} has {only_here} commit(s) not on any other branch or remote",
        a.branch
    );
    git(repo, &["worktree", "remove", &top])?;
    Ok(())
}
