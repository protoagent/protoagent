//! Assignment files have one writer — the daemon. Clients (window, CLI) send these requests
//! and only read the files; every read-modify-write runs under `Manager::assign_lock`, so a
//! pin from the window and a session id found by discovery no longer overwrite each other.

use crate::manager::Manager;
use protoagent_core::store::{new_id, Assignment, AssignmentStatus, Store};
use protoagent_protocol::{now_rfc3339, AssignmentPatch, NewAssignment};
use std::collections::BTreeMap;

impl Manager {
    pub fn assignment_new(
        &self,
        workdir: &str,
        spec: NewAssignment,
        start: bool,
        fork_from: Option<String>,
    ) -> anyhow::Result<Assignment> {
        self.resolve_profile(workdir, &spec.agent)?; // unknown agent fails before anything is written
        let store = Store::open(workdir)?;
        let a = {
            let _guard = self.assign_lock.lock().unwrap();
            let name = spec.name.trim();
            anyhow::ensure!(!name.is_empty(), "assignment name is empty");
            let mut unique = name.to_string();
            let mut n = 2;
            while store.name_taken(&unique) {
                anyhow::ensure!(spec.unique_name, "assignment \"{name}\" already exists");
                unique = format!("{name} ({n})");
                n += 1;
            }
            let now = now_rfc3339();
            let a = Assignment {
                id: new_id(),
                name: unique,
                agent: spec.agent,
                agent_session_id: spec.agent_session_id,
                workdir: store.workdir.to_string_lossy().to_string(),
                status: AssignmentStatus::Created,
                adhoc: spec.adhoc,
                created_at: now.clone(),
                last_opened_at: now,
                args: spec.args,
                prompt: spec.prompt,
                ..Default::default()
            };
            store.save(&a)?;
            a
        };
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

    pub fn assignment_open(&self, workdir: &str, key: &str) -> anyhow::Result<Assignment> {
        let store = Store::open(workdir)?;
        let a = store.get(key)?;
        // the spawn happens outside the lock: discovery of another session must not wait on it
        let info = self.ensure(
            &a.id,
            &a.agent,
            &a.workdir,
            Some(a.agent_session_id),
            BTreeMap::new(),
        )?;
        let _guard = self.assign_lock.lock().unwrap();
        let mut a = store.get(&a.id)?;
        if a.agent_session_id.is_empty() && !info.agent_session_id.is_empty() {
            a.agent_session_id = info.agent_session_id;
        }
        a.last_opened_at = now_rfc3339();
        a.status = AssignmentStatus::Running;
        store.save(&a)?;
        Ok(a)
    }

    pub fn assignment_update(
        &self,
        workdir: &str,
        key: &str,
        patch: AssignmentPatch,
    ) -> anyhow::Result<Assignment> {
        let store = Store::open(workdir)?;
        let _guard = self.assign_lock.lock().unwrap();
        let mut a = store.get(key)?;
        if let Some(name) = patch.name {
            let name = name.trim();
            anyhow::ensure!(!name.is_empty(), "assignment name is empty");
            anyhow::ensure!(
                name == a.name || !store.name_taken(name),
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
        store.save(&a)?;
        Ok(a)
    }

    pub fn assignment_delete(&self, workdir: &str, key: &str) -> anyhow::Result<Assignment> {
        let store = Store::open(workdir)?;
        let id = store.get(key)?.id;
        self.delete(&id)?;
        let _guard = self.assign_lock.lock().unwrap();
        store.delete(&id)
    }
}
