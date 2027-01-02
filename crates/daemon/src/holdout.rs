//! Which `holdout_dir` directories (`docs/components/pipeline.md` §3.6) a step session may use. The
//! daemon decides it once, as the engine creates the step, and keeps it in
//! `<home>/holdouts/<assignment id>.json`: the sandbox hides the daemon home, while an agent can
//! write `run.json` and, in a run without a worktree, the assignment files too.

use anyhow::Context;
use protoagent_core::pipeline::Pipeline;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Access of one step session. Paths are absolute, links resolved.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Holdout {
    /// the step's own directory
    pub(crate) read_only: Option<PathBuf>,
    /// the directories of the other steps
    pub(crate) deny: Vec<PathBuf>,
    /// their copies in the run's worktree; one that is gone is not an error
    copies: Vec<PathBuf>,
    pub(crate) needs_sandbox: bool,
}

impl Holdout {
    /// The access of step `step_id` of `pipeline`; a step it does not have gets that of an agent.
    /// None for a pipeline without holdouts. Relative paths start at `project`: in the run's
    /// `worktree` (empty: none) an agent could put checks of its own there.
    pub(crate) fn new(
        pipeline: &Pipeline,
        step_id: &str,
        project: &Path,
        worktree: &str,
    ) -> anyhow::Result<Option<Self>> {
        if pipeline.holdout_dirs().next().is_none() {
            return Ok(None);
        }
        let resolve = |dir: &str| {
            let path = project.join(dir);
            std::fs::canonicalize(&path).with_context(|| format!("holdout_dir {}", path.display()))
        };
        let step = pipeline.steps.iter().find(|s| s.id == step_id);
        let own = step.and_then(|s| s.holdout_dir.as_deref());
        let mut out = Self {
            read_only: own.map(resolve).transpose()?,
            needs_sandbox: step.is_none_or(|s| pipeline.holdout_needs_sandbox(s)),
            ..Self::default()
        };
        for dir in pipeline.holdout_dirs().filter(|d| Some(*d) != own) {
            out.deny.push(resolve(dir)?);
            if !worktree.is_empty() && Path::new(dir).is_relative() {
                out.copies
                    .extend(std::fs::canonicalize(Path::new(worktree).join(dir)));
            }
        }
        Ok(Some(out))
    }

    /// Everything to hide from the session.
    pub(crate) fn hidden(&self) -> Vec<PathBuf> {
        let copies = self.copies.iter().filter(|c| c.is_dir());
        let mut all: Vec<PathBuf> = self.deny.iter().chain(copies).cloned().collect();
        all.sort();
        all.dedup();
        all
    }

    /// Fails when a directory is gone, now leads elsewhere, or contains one of `needed`.
    pub(crate) fn check(&self, needed: &[&Path]) -> anyhow::Result<()> {
        for dir in self.read_only.iter().chain(&self.deny) {
            let now = std::fs::canonicalize(dir)
                .with_context(|| format!("holdout_dir {}", dir.display()))?;
            anyhow::ensure!(now == *dir, "holdout_dir {} was replaced", dir.display());
        }
        for dir in self.read_only.iter().chain(&self.hidden()) {
            for p in needed {
                let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                anyhow::ensure!(
                    !p.starts_with(dir),
                    "holdout_dir {} contains {}, which the step needs",
                    dir.display(),
                    p.display()
                );
            }
        }
        Ok(())
    }

    pub(crate) fn save(&self, home: &Path, assignment: &str) -> anyhow::Result<()> {
        protoagent_core::paths::atomic_write_durable(
            &file(home, assignment),
            &serde_json::to_vec(self)?,
        )
    }

    /// None if the session has no record; a damaged one is an error.
    pub(crate) fn load(home: &Path, assignment: &str) -> anyhow::Result<Option<Self>> {
        let path = file(home, assignment);
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .with_context(|| format!("read {}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    pub(crate) fn remove(home: &Path, assignment: &str) {
        let _ = std::fs::remove_file(file(home, assignment));
    }
}

fn file(home: &Path, assignment: &str) -> PathBuf {
    home.join("holdouts").join(format!("{assignment}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holdout_is_hidden_from_every_step_but_its_own() {
        let base = std::env::temp_dir().join(format!("pa-holdout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["proj/h", "wt/h", "abs"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let base = std::fs::canonicalize(base).unwrap();
        let (proj, wt) = (base.join("proj"), base.join("wt"));
        let toml = format!(
            "name = \"p\"\n[[step]]\nid = \"code\"\nagent = \"fake\"\n\
             [[step]]\nid = \"check\"\nrun = \"x\"\nholdout_dir = \"h\"\n\
             [[step]]\nid = \"check2\"\nrun = \"x\"\nholdout_dir = \"{}\"\n\
             [[step]]\nid = \"pr\"\nrun = \"x\"\nsandbox = false\n",
            base.join("abs").display()
        );
        let p = protoagent_core::pipeline::parse(&toml, &[]).unwrap();
        let of = |id: &str| Holdout::new(&p, id, &proj, wt.to_str().unwrap());
        let get = |id: &str| of(id).unwrap().unwrap();

        let code = get("code");
        assert_eq!(code.read_only, None);
        assert_eq!(
            code.hidden(),
            [base.join("abs"), proj.join("h"), wt.join("h")]
        );
        assert!(code.needs_sandbox);
        assert_eq!(get("ghost"), code, "an unknown step is an agent");
        // the project's directory, not the copy an agent can write
        let check = get("check");
        assert_eq!(check.read_only, Some(proj.join("h")));
        assert_eq!(check.hidden(), [base.join("abs")]);
        assert!(check.needs_sandbox);
        assert!(!get("pr").needs_sandbox);

        code.check(&[&wt, &proj]).unwrap();
        assert!(code.check(&[&base.join("abs/run")]).is_err(), "too broad");

        // the record is what counts later, and it must read back
        code.save(&base, "a1").unwrap();
        assert_eq!(Holdout::load(&base, "a1").unwrap(), Some(code.clone()));
        std::fs::write(file(&base, "a1"), "{").unwrap();
        assert!(Holdout::load(&base, "a1").is_err(), "a damaged record");
        Holdout::remove(&base, "a1");
        assert_eq!(Holdout::load(&base, "a1").unwrap(), None);

        std::fs::remove_dir_all(wt.join("h")).unwrap();
        code.check(&[&wt]).unwrap();
        assert_eq!(code.hidden().len(), 2, "a copy may go");
        std::fs::remove_dir_all(proj.join("h")).unwrap();
        std::os::unix::fs::symlink(base.join("abs"), proj.join("h")).unwrap();
        assert!(code.check(&[]).is_err(), "replaced by a link");
        std::fs::remove_file(proj.join("h")).unwrap();
        assert!(code.check(&[]).is_err() && of("code").is_err(), "missing");
        let _ = std::fs::remove_dir_all(&base);
    }
}
