//! Roles: saved agent templates of a project, in `.protoagent/roles.json`. Project settings
//! like `ProjectInfo`, not assignments: the window writes them here, not through the daemon.

use anyhow::Result;
use protoagent_protocol::NewAssignment;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub agent: String,
    /// first message of a session started from this role
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub worktree: bool,
    /// empty: the profile's limit applies
    #[serde(default)]
    pub mem_max: String,
    #[serde(default)]
    pub star: bool,
    /// RFC 3339; empty: never run
    #[serde(default)]
    pub last_run_at: String,
}

impl Role {
    /// The assignment a start of this role creates. Only agents with `user_prompt` take a prompt
    /// on their command line: opencode would read it as a project directory.
    pub fn assignment(&self) -> NewAssignment {
        NewAssignment {
            name: self.name.clone(),
            unique_name: true,
            agent: self.agent.clone(),
            args: self.args.clone(),
            prompt: if crate::agent::AgentKind::from_name(&self.agent)
                .caps()
                .user_prompt
            {
                self.prompt.clone()
            } else {
                String::new()
            },
            worktree: self.worktree,
            mem_max: self.mem_max.clone(),
            role: self.id.clone(),
            ..Default::default()
        }
    }
}

/// Read-modify-write of the file happens under this lock: star clicks run on parallel tasks.
static WRITE: Mutex<()> = Mutex::new(());

fn file(workdir: &str) -> PathBuf {
    Path::new(workdir).join(".protoagent").join("roles.json")
}

/// Roles of the project; a damaged file is set aside as `roles.json.bad`.
pub fn load(workdir: &str) -> Vec<Role> {
    crate::paths::read_json_or_set_aside(&file(workdir)).unwrap_or_default()
}

/// Roles of the project without mutating disk; a missing or damaged file reads as empty.
pub fn load_readonly(workdir: &str) -> Vec<Role> {
    std::fs::read(file(workdir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn edit<T>(workdir: &str, f: impl FnOnce(&mut Vec<Role>) -> T) -> Result<T> {
    let _guard = WRITE.lock().unwrap();
    let mut list = load(workdir);
    let out = f(&mut list);
    crate::paths::atomic_write(&file(workdir), &serde_json::to_vec_pretty(&list)?)?;
    Ok(out)
}

/// Saves the fields of the editor: `r.id` empty adds a role. Star and the last run are not in
/// the editor and stay. Returns the role's id.
pub fn save(workdir: &str, mut r: Role) -> Result<String> {
    if crate::profiles::Profile::builtin(&r.agent).is_some_and(|p| !crate::profiles::pickable(&p)) {
        anyhow::bail!("a role cannot use the `{}` agent", r.agent);
    }
    edit(workdir, |list| {
        if r.id.is_empty() {
            r.id = crate::store::new_id();
        }
        let id = r.id.clone();
        match list.iter_mut().find(|x| x.id == r.id) {
            Some(x) => {
                r.star = x.star;
                r.last_run_at = std::mem::take(&mut x.last_run_at);
                *x = r;
            }
            None => list.push(r),
        }
        id
    })
}

pub fn delete(workdir: &str, id: &str) -> Result<()> {
    edit(workdir, |list| list.retain(|r| r.id != id))
}

pub fn toggle_star(workdir: &str, id: &str) -> Result<()> {
    edit(workdir, |list| {
        if let Some(r) = list.iter_mut().find(|r| r.id == id) {
            r.star = !r.star;
        }
    })
}

pub fn mark_run(workdir: &str, id: &str) -> Result<()> {
    edit(workdir, |list| {
        if let Some(r) = list.iter_mut().find(|r| r.id == id) {
            r.last_run_at = protoagent_protocol::now_rfc3339();
        }
    })
}

/// Empty, or a positive size in G / M: a bare number would mean bytes and kill the agent.
pub fn mem_ok(s: &str) -> bool {
    let s = s.trim();
    s.is_empty()
        || (s.to_uppercase().ends_with(['G', 'M'])
            && crate::budgets::parse_size(s).is_some_and(|n| n > 0))
}

/// Roles matching `query` by name or prompt: running first, then starred, then by name.
pub fn visible<'a>(
    roles: &'a [Role],
    query: &str,
    running: impl Fn(&Role) -> bool,
) -> Vec<&'a Role> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<&Role> = roles
        .iter()
        .filter(|r| r.name.to_lowercase().contains(&q) || r.prompt.to_lowercase().contains(&q))
        .collect();
    out.sort_by_cached_key(|r| (!running(r), !r.star, r.name.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str, prompt: &str, star: bool) -> Role {
        Role {
            id: name.into(),
            name: name.into(),
            prompt: prompt.into(),
            star,
            ..Default::default()
        }
    }

    #[test]
    fn running_then_star_then_name() {
        let l = [
            role("b", "", false),
            role("a", "", false),
            role("c", "", true),
            role("d", "", false),
        ];
        let names: Vec<_> = visible(&l, "", |r| r.name == "d")
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["d", "c", "a", "b"]);
    }

    #[test]
    fn search_looks_at_name_and_prompt() {
        let l = [
            role("Test writer", "", false),
            role("x", "пиши ТЕСТЫ", false),
            role("y", "z", false),
        ];
        assert_eq!(visible(&l, "test", |_| false).len(), 1);
        assert_eq!(visible(&l, "тесты", |_| false).len(), 1);
        assert_eq!(visible(&l, " ", |_| false).len(), 3);
    }

    #[test]
    fn memory_limit_needs_a_unit() {
        for ok in ["", " ", "4G", "512m"] {
            assert!(mem_ok(ok), "{ok}");
        }
        for bad in ["4", "0G", "G", "4K", "none", "x"] {
            assert!(!mem_ok(bad), "{bad}");
        }
    }

    #[test]
    fn file_round_trip_keeps_what_the_editor_lacks() {
        let dir = std::env::temp_dir().join(format!("pa-roles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wd = dir.to_str().unwrap();
        assert!(load(wd).is_empty());
        let id = save(wd, role("", "p", false)).unwrap();
        assert!(!id.is_empty());
        toggle_star(wd, &id).unwrap();
        mark_run(wd, &id).unwrap();
        let ran = load(wd)[0].last_run_at.clone();
        assert!(!ran.is_empty());
        let edited = Role {
            id: id.clone(),
            name: "new".into(),
            agent: "claude".into(),
            prompt: "p".into(),
            args: vec!["--model".into(), "opus".into()],
            ..Default::default()
        };
        save(wd, edited).unwrap();
        let got = &load(wd)[0];
        assert_eq!((got.name.as_str(), got.star), ("new", true));
        assert_eq!(got.last_run_at, ran);
        let spec = got.assignment();
        assert_eq!((&spec.args, spec.prompt.as_str()), (&got.args, "p"));
        let other = Role {
            agent: "opencode".into(),
            ..got.clone()
        };
        assert_eq!(other.assignment().prompt, "");
        assert_eq!(
            (spec.role.as_str(), spec.unique_name, spec.adhoc),
            (id.as_str(), true, false)
        );

        // a damaged file is left untouched by load_readonly and kept aside by load
        std::fs::write(file(wd), b"[{\"id\"").unwrap();
        assert!(load_readonly(wd).is_empty());
        assert_eq!(std::fs::read(file(wd)).unwrap(), b"[{\"id\"");
        assert!(!dir.join(".protoagent/roles.json.bad").exists());
        assert!(load(wd).is_empty());
        assert_eq!(
            std::fs::read(dir.join(".protoagent/roles.json.bad")).unwrap(),
            b"[{\"id\""
        );
        delete(wd, &id).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
