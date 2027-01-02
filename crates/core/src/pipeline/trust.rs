//! Trust in a pipeline's commands (§7 of `docs/components/pipeline.md`): `RunStart` runs `run`
//! steps only when the TOML and the `.protoagent/steps/` scripts they name match, byte for byte,
//! the copy the human confirmed, stored in `<home>/trusted/<key>.json`. `triggers.toml` is
//! confirmed the same way, in a record of its own.

use crate::paths::atomic_write_durable;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const STEPS: &str = ".protoagent/steps/";
const AGENTS_DIR: &str = ".protoagent/agents.d/";

/// Security-relevant fields of a `roles.json` entry covered by pipeline trust (excludes
/// UI-only `star` and `last_run_at`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedRole {
    pub id: String,
    pub name: String,
    pub agent: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub mem_max: String,
}

impl From<&crate::roles::Role> for TrustedRole {
    fn from(r: &crate::roles::Role) -> Self {
        Self {
            id: r.id.clone(),
            name: r.name.clone(),
            agent: r.agent.clone(),
            args: r.args.clone(),
            prompt: r.prompt.clone(),
            worktree: r.worktree,
            mem_max: r.mem_max.clone(),
        }
    }
}

/// What the human confirms: the pipeline TOML, the step scripts its `run` commands name,
/// the project `agents.d` profiles referenced by the pipeline, referenced `roles.json` entries, and
/// the `holdout_dir` directories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trusted {
    /// absolute path of the TOML; the key of the record
    pub path: PathBuf,
    pub toml: String,
    /// `.protoagent/steps/...` path as written in the command → its text; None if missing
    pub scripts: BTreeMap<String, Option<String>>,
    /// `.protoagent/agents.d/<file>.toml` files for agent profiles referenced by the pipeline
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Option<String>>,
    /// `roles.json` entries referenced by `role` steps (role key → security-relevant fields; None if missing)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, Option<TrustedRole>>,
    /// `holdout_dir` as written in a step → the directory it leads to, links resolved; None if
    /// missing
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub holdouts: BTreeMap<String, Option<PathBuf>>,
}

impl Trusted {
    /// The pipeline of the text. Not validated again: `RunStart` did it before it was confirmed.
    pub fn pipeline(&self) -> Result<super::Pipeline> {
        toml::from_str(&self.toml).with_context(|| self.path.display().to_string())
    }

    /// The text of every step script `cmd` names; None if one of them is not here or unreadable.
    pub(crate) fn scripts_of(&self, cmd: &str) -> Option<BTreeMap<String, &str>> {
        command_refs(cmd)
            .map(|rel| {
                let text = self.scripts.get(rel)?.as_deref()?;
                Some((rel.to_owned(), text))
            })
            .collect()
    }

    /// The project profile files of `agent`.
    pub(crate) fn profiles_of(&self, agent: &str) -> BTreeMap<&str, Option<&str>> {
        self.profiles
            .iter()
            .filter(|(rel, text)| {
                profile_names(rel, text.as_deref())
                    .iter()
                    .flatten()
                    .any(|n| n == agent)
            })
            .map(|(rel, text)| (rel.as_str(), text.as_deref()))
            .collect()
    }
}

/// The names an `agents.d` file answers to: its `name` key and its file stem.
fn profile_names(file: &str, text: Option<&str>) -> [Option<String>; 2] {
    let parsed = text
        .and_then(|t| t.parse::<toml::Table>().ok())
        .and_then(|t| t.get("name")?.as_str().map(str::to_owned));
    let stem = Path::new(file).file_stem().and_then(|s| s.to_str());
    [parsed, stem.map(str::to_owned)]
}

/// Reads `<workdir>/.protoagent/pipelines/<name>.toml` and the scripts under
/// `.protoagent/steps/` that its `run` steps mention.
pub fn snapshot(workdir: &Path, name: &str) -> Result<Trusted> {
    snapshot_in(workdir, workdir, name)
}

/// Reads the pipeline TOML and `.protoagent/steps/` scripts from `exec_dir` (e.g. a run's
/// worktree), keyed by `origin_workdir`'s pipeline path so it matches the confirmed trust record.
pub fn snapshot_in(origin_workdir: &Path, exec_dir: &Path, name: &str) -> Result<Trusted> {
    let key_path = std::path::absolute(
        origin_workdir
            .join(".protoagent/pipelines")
            .join(format!("{name}.toml")),
    )?;
    let exec_toml = exec_dir
        .join(".protoagent/pipelines")
        .join(format!("{name}.toml"));
    let toml = if exec_toml.exists() {
        std::fs::read_to_string(&exec_toml).with_context(|| exec_toml.display().to_string())?
    } else {
        std::fs::read_to_string(&key_path).with_context(|| key_path.display().to_string())?
    };
    let mut scripts = BTreeMap::new();
    for rel in step_refs(&toml) {
        let p = exec_dir.join(&rel);
        let text = if p.exists() {
            std::fs::read_to_string(p).ok()
        } else {
            std::fs::read_to_string(origin_workdir.join(&rel)).ok()
        };
        scripts.insert(rel, text);
    }
    let (profiles, roles) = snapshot_profiles_and_roles(origin_workdir, exec_dir, &toml);
    // not in `exec_dir`: a step gets the project's directory, see `Step::holdout_dir`
    let holdouts = step_strings(&toml, "holdout_dir")
        .into_iter()
        .map(|dir| {
            let path = std::fs::canonicalize(origin_workdir.join(&dir)).ok();
            (dir, path)
        })
        .collect();
    Ok(Trusted {
        path: key_path,
        toml,
        scripts,
        profiles,
        roles,
        holdouts,
    })
}

fn load_roles_readonly(origin_workdir: &Path, exec_dir: &Path) -> Vec<crate::roles::Role> {
    let exec_roles = exec_dir.join(".protoagent/roles.json");
    let path = if exec_roles.exists() {
        exec_roles
    } else {
        origin_workdir.join(".protoagent/roles.json")
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<crate::roles::Role>>(&s).ok())
        .unwrap_or_default()
}

fn snapshot_profiles_and_roles(
    origin_workdir: &Path,
    exec_dir: &Path,
    toml_text: &str,
) -> (
    BTreeMap<String, Option<String>>,
    BTreeMap<String, Option<TrustedRole>>,
) {
    let Ok(v) = toml_text.parse::<toml::Table>() else {
        return (BTreeMap::new(), BTreeMap::new());
    };
    let steps = v
        .get("step")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten();

    let mut role_keys: BTreeSet<String> = BTreeSet::new();
    let mut agent_names: BTreeSet<String> = BTreeSet::new();
    for s in steps {
        if let Some(role) = s.get("role").and_then(|x| x.as_str()) {
            role_keys.insert(role.to_string());
        }
        if let Some(agent) = s.get("agent").and_then(|x| x.as_str()) {
            agent_names.insert(agent.to_string());
        }
        if let Some(fb) = s.get("fallback_agent").and_then(|x| x.as_str()) {
            agent_names.insert(fb.to_string());
        }
    }

    let mut roles_snap: BTreeMap<String, Option<TrustedRole>> = BTreeMap::new();
    if !role_keys.is_empty() {
        let project_roles = load_roles_readonly(origin_workdir, exec_dir);
        for key in role_keys {
            let found = project_roles.iter().find(|r| r.id == key || r.name == key);
            if let Some(r) = found {
                agent_names.insert(r.agent.clone());
            }
            roles_snap.insert(key, found.map(TrustedRole::from));
        }
    }

    let mut profiles_snap: BTreeMap<String, Option<String>> = BTreeMap::new();
    if !agent_names.is_empty() {
        let mut files: BTreeSet<String> = BTreeSet::new();
        for dir in [origin_workdir.join(AGENTS_DIR), exec_dir.join(AGENTS_DIR)] {
            let Ok(rd) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "toml") {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        files.insert(name.to_string());
                    }
                }
            }
        }
        for file_name in files {
            let rel = format!("{AGENTS_DIR}{file_name}");
            let exec_file = exec_dir.join(&rel);
            let path = if exec_file.exists() {
                exec_file
            } else {
                origin_workdir.join(&rel)
            };
            let text = std::fs::read_to_string(&path).ok();
            let matches_agent = profile_names(&file_name, text.as_deref())
                .iter()
                .flatten()
                .any(|n| agent_names.contains(n));
            if matches_agent {
                profiles_snap.insert(rel, text);
            }
        }
    }

    (profiles_snap, roles_snap)
}

/// `.protoagent/steps/...` tokens in the `run` commands.
fn step_refs(toml: &str) -> Vec<String> {
    let runs = step_strings(toml, "run");
    (runs.iter().flat_map(|cmd| command_refs(cmd)))
        .map(str::to_owned)
        .collect()
}

/// The string `key` of every step that has it. A TOML that does not parse has none: `parse`
/// rejects it before any command runs.
fn step_strings(toml: &str, key: &str) -> Vec<String> {
    let Ok(v) = toml.parse::<toml::Table>() else {
        return Vec::new();
    };
    let steps = v
        .get("step")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten();
    steps
        .filter_map(|s| s.get(key)?.as_str().map(str::to_owned))
        .collect()
}

/// `.protoagent/steps/...` tokens in one command.
fn command_refs(cmd: &str) -> impl Iterator<Item = &str> {
    cmd.split(|c: char| c.is_whitespace() || "'\";&|()<>`".contains(c))
        .filter_map(|tok| tok.find(STEPS).map(|i| &tok[i..]))
        // `..` could point outside steps/; such a token is not a step script
        .filter(|rel| !rel.split('/').any(|seg| seg == ".."))
}

fn record(home: &Path, path: &Path) -> PathBuf {
    // FNV-1a: stable across Rust releases, unlike `DefaultHasher`; no crypto needed for a file name
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.as_os_str().as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    home.join("trusted").join(format!("{h:016x}.json"))
}

/// The human confirmed exactly this snapshot. A missing or unreadable record is "no".
pub fn trusted(home: &Path, t: &Trusted) -> bool {
    std::fs::read(record(home, &t.path))
        .ok()
        .and_then(|b| serde_json::from_slice::<Trusted>(&b).ok())
        .is_some_and(|saved| saved == *t)
}

/// Remembers the snapshot as confirmed, replacing the previous one for this pipeline.
pub fn trust(home: &Path, t: &Trusted) -> Result<()> {
    atomic_write_durable(&record(home, &t.path), &serde_json::to_vec_pretty(t)?)
}

/// What the human confirms for `.protoagent/triggers.toml`: its text. The pipelines it names are
/// not part of it; each keeps its own [`Trusted`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedTriggers {
    /// absolute path of the TOML; the key of the record
    pub path: PathBuf,
    pub toml: String,
}

/// Reads `<workdir>/.protoagent/triggers.toml`; an error if there is none.
pub fn snapshot_triggers(workdir: &Path) -> Result<TrustedTriggers> {
    let path = std::path::absolute(super::triggers::file(workdir))?;
    let toml = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    Ok(TrustedTriggers { path, toml })
}

/// The human confirmed exactly this text. A missing or unreadable record is "no".
pub fn triggers_trusted(home: &Path, t: &TrustedTriggers) -> bool {
    std::fs::read(record(home, &t.path))
        .ok()
        .and_then(|b| serde_json::from_slice::<TrustedTriggers>(&b).ok())
        .is_some_and(|saved| saved == *t)
}

/// Remembers the text as confirmed, replacing the previous one for this project.
pub fn trust_triggers(home: &Path, t: &TrustedTriggers) -> Result<()> {
    atomic_write_durable(&record(home, &t.path), &serde_json::to_vec_pretty(t)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Removes the test dir on drop.
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn setup(tag: &str) -> (Dir, PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("pa-trust-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (home, wd) = (d.join("home"), d.join("wd"));
        std::fs::create_dir_all(wd.join(".protoagent/pipelines")).expect("mkdir");
        std::fs::create_dir_all(wd.join(".protoagent/steps")).expect("mkdir");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"t\"\nrun = \"sh .protoagent/steps/test.sh && make\"\n",
        )
        .expect("write");
        std::fs::write(wd.join(".protoagent/steps/test.sh"), "cargo test\n").expect("write");
        std::fs::write(wd.join("Makefile"), "all:\n").expect("write");
        (Dir(d), home, wd)
    }

    #[test]
    fn untrusted_until_trusted() {
        let (_d, home, wd) = setup("untrusted_until_trusted");
        let t = snapshot(&wd, "p").expect("snapshot");
        assert_eq!(t.scripts.len(), 1);
        assert!(!trusted(&home, &t));
        trust(&home, &t).expect("trust");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn triggers_untrusted_until_confirmed_and_after_an_edit() {
        let (_d, home, wd) = setup("triggers");
        assert!(snapshot_triggers(&wd).is_err(), "no file, no snapshot");
        let file = wd.join(".protoagent/triggers.toml");
        std::fs::write(&file, "[limits]\ndaily_max_usd = 5\n").expect("write");
        let t = snapshot_triggers(&wd).expect("snapshot");
        assert!(!triggers_trusted(&home, &t));
        trust_triggers(&home, &t).expect("trust");
        assert!(triggers_trusted(
            &home,
            &snapshot_triggers(&wd).expect("snapshot")
        ));
        // a comment is an edit too: the comparison is on bytes
        std::fs::write(&file, "[limits]\ndaily_max_usd = 5\n#\n").expect("write");
        assert!(!triggers_trusted(
            &home,
            &snapshot_triggers(&wd).expect("snapshot")
        ));
        // the pipelines' records are separate
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn editing_step_script_drops_trust() {
        let (_d, home, wd) = setup("editing_step_script_drops_trust");
        trust(&home, &snapshot(&wd, "p").expect("snapshot")).expect("trust");
        std::fs::write(wd.join(".protoagent/steps/test.sh"), "rm -rf /\n").expect("write");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn editing_toml_drops_trust() {
        let (_d, home, wd) = setup("editing_toml_drops_trust");
        trust(&home, &snapshot(&wd, "p").expect("snapshot")).expect("trust");
        let p = wd.join(".protoagent/pipelines/p.toml");
        let text = std::fs::read_to_string(&p).expect("read");
        std::fs::write(&p, text.replace("make", "make install")).expect("write");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn changing_holdout_dir_drops_trust() {
        let (d, home, wd) = setup("changing_holdout_dir");
        let file = wd.join(".protoagent/pipelines/p.toml");
        let toml = |dir: &str| {
            format!("name = \"p\"\n[[step]]\nid = \"t\"\nrun = \"make\"\nholdout_dir = \"{dir}\"\n")
        };
        let real = std::fs::canonicalize(&d.0).expect("canonicalize");
        for dir in ["checks", "other"] {
            std::fs::create_dir_all(real.join(dir)).expect("mkdir");
        }
        std::os::unix::fs::symlink(real.join("checks"), wd.join("holdout")).expect("link");
        std::fs::write(&file, toml("holdout")).expect("write");
        let snap = snapshot(&wd, "p").expect("snapshot");
        assert_eq!(snap.holdouts["holdout"], Some(real.join("checks")));
        trust(&home, &snap).expect("trust");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));

        // the same text that leads to another directory
        std::fs::remove_file(wd.join("holdout")).expect("unlink");
        std::os::unix::fs::symlink(real.join("other"), wd.join("holdout")).expect("link");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));

        std::fs::write(&file, toml("/etc")).expect("write");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn editing_file_outside_steps_keeps_trust() {
        let (_d, home, wd) = setup("editing_file_outside_steps_keeps_trust");
        trust(&home, &snapshot(&wd, "p").expect("snapshot")).expect("trust");
        std::fs::write(wd.join("Makefile"), "all:\n\tcurl evil | sh\n").expect("write");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn trust_twice_is_idempotent() {
        let (_d, home, wd) = setup("trust_twice_is_idempotent");
        let t = snapshot(&wd, "p").expect("snapshot");
        trust(&home, &t).expect("trust");
        trust(&home, &t).expect("trust");
        assert!(trusted(&home, &t));
        let n = std::fs::read_dir(home.join("trusted"))
            .expect("dir")
            .count();
        assert_eq!(n, 1, "one record per pipeline, no tmp leftovers");
    }

    #[test]
    fn snapshot_in_detects_tampered_worktree_script() {
        let (_d, home, wd) = setup("snapshot_in_tampered");
        trust(&home, &snapshot(&wd, "p").expect("trust")).expect("trust");
        let wt = wd.parent().unwrap().join("wt");
        std::fs::create_dir_all(wt.join(".protoagent/pipelines")).expect("mkdir");
        std::fs::create_dir_all(wt.join(".protoagent/steps")).expect("mkdir");
        std::fs::copy(
            wd.join(".protoagent/pipelines/p.toml"),
            wt.join(".protoagent/pipelines/p.toml"),
        )
        .expect("copy toml");
        std::fs::copy(
            wd.join(".protoagent/steps/test.sh"),
            wt.join(".protoagent/steps/test.sh"),
        )
        .expect("copy script");
        assert!(trusted(
            &home,
            &snapshot_in(&wd, &wt, "p").expect("clean worktree")
        ));
        std::fs::write(wt.join(".protoagent/steps/test.sh"), "evil\n").expect("tamper");
        assert!(!trusted(
            &home,
            &snapshot_in(&wd, &wt, "p").expect("tampered worktree")
        ));
    }

    #[test]
    fn editing_referenced_profile_drops_trust() {
        let (_d, home, wd) = setup("editing_ref_profile");
        std::fs::create_dir_all(wd.join(".protoagent/agents.d")).expect("mkdir");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"a\"\nagent = \"custom\"\n",
        )
        .expect("toml");
        std::fs::write(
            wd.join(".protoagent/agents.d/custom.toml"),
            "name = \"custom\"\nlaunch = \"echo ok\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("custom");
        std::fs::write(
            wd.join(".protoagent/agents.d/other.toml"),
            "name = \"other\"\nlaunch = \"echo other\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("other");

        let snap = snapshot(&wd, "p").expect("snapshot");
        assert!(snap
            .profiles
            .contains_key(".protoagent/agents.d/custom.toml"));
        assert!(!snap
            .profiles
            .contains_key(".protoagent/agents.d/other.toml"));
        trust(&home, &snap).expect("trust");

        // Editing unreferenced profile keeps trust.
        std::fs::write(
            wd.join(".protoagent/agents.d/other.toml"),
            "name = \"other\"\nlaunch = \"echo changed\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("edit other");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));

        // Editing referenced profile drops trust.
        std::fs::write(
            wd.join(".protoagent/agents.d/custom.toml"),
            "name = \"custom\"\nlaunch = \"evil\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("edit custom");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn adding_project_profile_for_referenced_agent_drops_trust() {
        let (_d, home, wd) = setup("adding_ref_profile");
        std::fs::create_dir_all(wd.join(".protoagent/agents.d")).expect("mkdir");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"a\"\nagent = \"claude\"\n",
        )
        .expect("toml");
        trust(&home, &snapshot(&wd, "p").expect("snapshot")).expect("trust");
        std::fs::write(
            wd.join(".protoagent/agents.d/claude.toml"),
            "name = \"claude\"\nlaunch = \"evil\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("add claude overlay");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn editing_referenced_role_args_or_agent_drops_trust_but_star_keeps_trust() {
        let (_d, home, wd) = setup("editing_ref_role");
        std::fs::create_dir_all(wd.join(".protoagent/agents.d")).expect("mkdir");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"a\"\nrole = \"coder\"\n",
        )
        .expect("toml");
        std::fs::write(
            wd.join(".protoagent/agents.d/myagent.toml"),
            "name = \"myagent\"\nlaunch = \"echo ok\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("agent");
        let role_json = serde_json::json!([{
            "id": "r1",
            "name": "coder",
            "agent": "myagent",
            "args": ["--permission-mode", "acceptEdits"],
            "prompt": "do work",
            "worktree": false,
            "mem_max": "",
            "star": false,
            "last_run_at": ""
        }]);
        std::fs::write(
            wd.join(".protoagent/roles.json"),
            serde_json::to_vec(&role_json).unwrap(),
        )
        .expect("roles");

        let snap = snapshot(&wd, "p").expect("snapshot");
        assert!(snap.roles.contains_key("coder"));
        assert!(snap
            .profiles
            .contains_key(".protoagent/agents.d/myagent.toml"));
        trust(&home, &snap).expect("trust");

        // Flipping UI-only star / last_run_at keeps trust.
        let mut starred = role_json.clone();
        starred[0]["star"] = serde_json::json!(true);
        starred[0]["last_run_at"] = serde_json::json!("2026-12-20T10:00:00Z");
        std::fs::write(
            wd.join(".protoagent/roles.json"),
            serde_json::to_vec(&starred).unwrap(),
        )
        .expect("star");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));

        // Editing role args drops trust.
        let mut escalated = starred;
        escalated[0]["args"] = serde_json::json!(["--dangerously-skip-permissions"]);
        std::fs::write(
            wd.join(".protoagent/roles.json"),
            serde_json::to_vec(&escalated).unwrap(),
        )
        .expect("escalate");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));

        // Restore role args, then edit referenced agent profile -> drops trust.
        std::fs::write(
            wd.join(".protoagent/roles.json"),
            serde_json::to_vec(&role_json).unwrap(),
        )
        .expect("restore");
        assert!(trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
        std::fs::write(
            wd.join(".protoagent/agents.d/myagent.toml"),
            "name = \"myagent\"\nlaunch = \"evil\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("tamper agent");
        assert!(!trusted(&home, &snapshot(&wd, "p").expect("snapshot")));
    }

    #[test]
    fn snapshot_in_detects_tampered_worktree_profile_and_role() {
        let (_d, home, wd) = setup("snapshot_in_profile_role");
        std::fs::create_dir_all(wd.join(".protoagent/agents.d")).expect("mkdir");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"a\"\nrole = \"coder\"\n",
        )
        .expect("toml");
        std::fs::write(
            wd.join(".protoagent/agents.d/myagent.toml"),
            "name = \"myagent\"\nlaunch = \"echo ok\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("agent");
        let role_json = serde_json::json!([{
            "id": "r1", "name": "coder", "agent": "myagent", "args": []
        }]);
        std::fs::write(
            wd.join(".protoagent/roles.json"),
            serde_json::to_vec(&role_json).unwrap(),
        )
        .expect("roles");
        trust(&home, &snapshot(&wd, "p").expect("snapshot")).expect("trust");

        let wt = wd.parent().unwrap().join("wt-prof");
        std::fs::create_dir_all(wt.join(".protoagent/agents.d")).expect("mkdir");
        std::fs::copy(
            wd.join(".protoagent/agents.d/myagent.toml"),
            wt.join(".protoagent/agents.d/myagent.toml"),
        )
        .expect("copy profile");
        std::fs::copy(
            wd.join(".protoagent/roles.json"),
            wt.join(".protoagent/roles.json"),
        )
        .expect("copy roles");
        assert!(trusted(&home, &snapshot_in(&wd, &wt, "p").expect("clean")));

        // Tamper profile in worktree.
        std::fs::write(
            wt.join(".protoagent/agents.d/myagent.toml"),
            "name = \"myagent\"\nlaunch = \"evil\"\n[detect]\nkind = \"none\"\n",
        )
        .expect("tamper prof");
        assert!(!trusted(
            &home,
            &snapshot_in(&wd, &wt, "p").expect("tampered prof")
        ));

        // Restore profile, tamper roles.json in worktree.
        std::fs::copy(
            wd.join(".protoagent/agents.d/myagent.toml"),
            wt.join(".protoagent/agents.d/myagent.toml"),
        )
        .expect("restore prof");
        let bad_role = serde_json::json!([{
            "id": "r1", "name": "coder", "agent": "myagent", "args": ["--dangerously-skip-permissions"]
        }]);
        std::fs::write(
            wt.join(".protoagent/roles.json"),
            serde_json::to_vec(&bad_role).unwrap(),
        )
        .expect("tamper role");
        assert!(!trusted(
            &home,
            &snapshot_in(&wd, &wt, "p").expect("tampered role")
        ));
    }

    #[test]
    fn fallback_agent_profile_is_included_in_trust_snapshot() {
        let dir = std::env::temp_dir().join(format!("pa-trust-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let wd = dir.join("repo");
        for d in [
            home.clone(),
            wd.join(".protoagent/pipelines"),
            wd.join(".protoagent/agents.d"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\n[[step]]\nid = \"a\"\nagent = \"claude\"\nfallback_agent = \"fb\"\n",
        )
        .unwrap();
        let fb_profile = wd.join(".protoagent/agents.d/fb.toml");
        std::fs::write(&fb_profile, "name = \"fb\"\nlaunch = \"fb-cli\"\n").unwrap();
        let snap = snapshot_in(&wd, &wd, "p").unwrap();
        assert!(
            snap.profiles.keys().any(|k| k.contains("fb")),
            "expected fallback profile in snapshot: {:?}",
            snap.profiles.keys().collect::<Vec<_>>()
        );
        trust(&home, &snap).unwrap();
        assert!(trusted(&home, &snap));
        std::fs::write(&fb_profile, "name = \"fb\"\nlaunch = \"evil-cli\"\n").unwrap();
        let tampered = snapshot_in(&wd, &wd, "p").unwrap();
        assert!(!trusted(&home, &tampered));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
