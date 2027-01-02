//! Trigger spec: `.protoagent/triggers.toml`, which queues of a project start which pipelines
//! and within what limits. Only parsing and validation; `trust` confirms the file, and nothing
//! here polls a queue or starts a run.

use super::metrics::{to_micro_usd, MICRO_USD};
use super::spec::{duration_opt, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Shortest `interval` of a trigger.
pub const MIN_INTERVAL: Duration = Duration::from_secs(30);
/// Free-disk threshold below which [`preflight`] emits a `low_disk` warning (2 GiB).
pub const LOW_DISK_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Read-only preflight result shared by `protoagent queue` and the daemon's `IntakeStatus`.
#[derive(Debug, Clone, Default)]
pub struct PreflightReport {
    pub has_triggers_file: bool,
    pub triggers_config: Option<TriggersConfig>,
    pub triggers_trusted: bool,
    pub paused: bool,
    pub halted: bool,
    pub in_recent: bool,
    pub findings: Vec<protoagent_protocol::IntakeFinding>,
}

impl PreflightReport {
    /// Returns `true` when any finding is a blocker.
    pub fn has_blockers(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.level == protoagent_protocol::IntakeFindingLevel::Blocker)
    }
}

fn finding(
    code: &str,
    level: protoagent_protocol::IntakeFindingLevel,
    message: impl Into<String>,
    fix_cmd: Option<impl Into<String>>,
) -> protoagent_protocol::IntakeFinding {
    protoagent_protocol::IntakeFinding {
        code: code.into(),
        level,
        message: message.into(),
        fix_cmd: fix_cmd.map(Into::into),
    }
}

/// Shared blocker finding when wave packs exist (or are queried) without a `local_waves` trigger.
pub fn no_local_waves_finding() -> protoagent_protocol::IntakeFinding {
    finding(
        "no_local_waves_trigger",
        protoagent_protocol::IntakeFindingLevel::Blocker,
        ".protoagent/triggers.toml has no local_waves trigger",
        Some("Add a [[trigger]] with source = \"local_waves\" to .protoagent/triggers.toml then run: protoagent triggers trust"),
    )
}

/// Runs read-only intake preflight checks without spawning the daemon or mutating files.
pub fn preflight(home: &Path, workdir: &Path, require_local_waves: bool) -> PreflightReport {
    preflight_with_disk(home, workdir, require_local_waves, None)
}

/// Same as [`preflight`] with an injectable free-space reading (in bytes) for deterministic tests.
pub fn preflight_with_disk(
    home: &Path,
    workdir: &Path,
    require_local_waves: bool,
    free_disk_bytes: Option<u64>,
) -> PreflightReport {
    use protoagent_protocol::IntakeFindingLevel::{Blocker, Warning};
    use std::collections::BTreeSet;

    let wd = std::fs::canonicalize(workdir)
        .or_else(|_| std::path::absolute(workdir))
        .unwrap_or_else(|_| workdir.to_path_buf());
    let mut report = PreflightReport::default();

    let triggers_path = file(&wd);
    report.has_triggers_file = triggers_path.exists();
    if !report.has_triggers_file {
        report.findings.push(finding(
            "triggers_missing",
            Blocker,
            ".protoagent/triggers.toml is missing",
            Some("Add .protoagent/triggers.toml with a [[trigger]] (source = \"local_waves\") then run: protoagent triggers trust"),
        ));
    } else {
        match super::trust::snapshot_triggers(&wd) {
            Err(e) => {
                report.findings.push(finding(
                    "triggers_invalid",
                    Blocker,
                    format!("cannot read .protoagent/triggers.toml: {e:#}"),
                    Some("protoagent triggers check"),
                ));
            }
            Ok(snap) => match parse(&snap.toml) {
                Err(e) => {
                    report.findings.push(finding(
                        "triggers_invalid",
                        Blocker,
                        format!(".protoagent/triggers.toml is invalid: {e}"),
                        Some("protoagent triggers check"),
                    ));
                }
                Ok(cfg) => {
                    report.triggers_trusted = super::trust::triggers_trusted(home, &snap);
                    if !report.triggers_trusted {
                        report.findings.push(finding(
                            "triggers_untrusted",
                            Blocker,
                            ".protoagent/triggers.toml is not trusted",
                            Some("protoagent triggers trust"),
                        ));
                    }
                    let has_local_waves = cfg
                        .triggers
                        .iter()
                        .any(|t| t.source == TriggerKind::LocalWaves);
                    if require_local_waves && !has_local_waves {
                        report.findings.push(no_local_waves_finding());
                    }
                    let pipelines: BTreeSet<&str> = cfg
                        .triggers
                        .iter()
                        .filter(|t| !require_local_waves || t.source == TriggerKind::LocalWaves)
                        .flat_map(TriggerSpec::pipelines)
                        .collect();
                    if !pipelines.is_empty() {
                        let wd_str = wd.to_string_lossy();
                        let roles = crate::roles::load_readonly(&wd_str);
                        let (profiles, _) = crate::profiles::load_all(home, Some(&wd));
                        for name in pipelines {
                            if name.is_empty()
                                || name.contains(['/', '\\'])
                                || name == "."
                                || name == ".."
                            {
                                report.findings.push(finding(
                                    "pipeline_invalid",
                                    Blocker,
                                    format!("pipeline name `{name}` is invalid"),
                                    Some("protoagent triggers check"),
                                ));
                                continue;
                            }
                            match super::trust::snapshot(&wd, name) {
                                Err(_) => {
                                    report.findings.push(finding(
                                        "pipeline_missing",
                                        Blocker,
                                        format!(
                                            "pipeline `{name}` not found (.protoagent/pipelines/{name}.toml)"
                                        ),
                                        Some("protoagent pipelines"),
                                    ));
                                }
                                Ok(psnap) => {
                                    match super::spec::parse_with_profiles(
                                        &psnap.toml,
                                        &roles,
                                        &profiles,
                                    ) {
                                        Err(e) => {
                                            report.findings.push(finding(
                                                "pipeline_invalid",
                                                Blocker,
                                                format!("pipeline `{name}` is invalid: {e}"),
                                                Some("protoagent pipelines"),
                                            ));
                                        }
                                        Ok(_) if !super::trust::trusted(home, &psnap) => {
                                            report.findings.push(finding(
                                                "pipeline_untrusted",
                                                Blocker,
                                                format!("pipeline `{name}` is not trusted"),
                                                Some(format!("protoagent pipelines trust {name}")),
                                            ));
                                        }
                                        Ok(_) => {}
                                    }
                                }
                            }
                        }
                    }
                    report.triggers_config = Some(cfg);
                }
            },
        }
    }

    report.paused = wd.join(".protoagent/PAUSE").exists();
    if report.paused {
        report.findings.push(finding(
            "paused",
            Blocker,
            "project intake is paused (.protoagent/PAUSE exists)",
            Some("rm .protoagent/PAUSE"),
        ));
    }

    report.halted = crate::paths::halted_file(home).exists();
    if report.halted {
        report.findings.push(finding(
            "halted",
            Blocker,
            "all daemon work is halted",
            Some("protoagent halt off"),
        ));
    }

    report.in_recent = crate::store::recent_load(home)
        .projects
        .iter()
        .any(|p| std::fs::canonicalize(&p.path).ok().as_deref() == Some(wd.as_path()));
    if !report.in_recent {
        report.findings.push(finding(
            "not_in_recent",
            Blocker,
            "project is not in recent.json (trigger-loop only polls recent projects)",
            Some("protoagent init"),
        ));
    }

    let free = free_disk_bytes.or_else(|| {
        let (used, total) = protoagent_sys::disk_usage(&wd);
        (total > 0).then_some(total.saturating_sub(used))
    });
    if let Some(bytes) = free.filter(|&b| b < LOW_DISK_THRESHOLD_BYTES) {
        report.findings.push(finding(
            "low_disk",
            Warning,
            format!(
                "low free disk space ({} free on project volume; worktrees may fail)",
                protoagent_protocol::format_size(bytes)
            ),
            Option::<String>::None,
        ));
    }

    report
}

/// `<workdir>/.protoagent/triggers.toml`.
pub fn file(workdir: &Path) -> PathBuf {
    workdir.join(".protoagent/triggers.toml")
}

/// The whole file. Unknown keys are errors: a misspelled limit must not mean "no limit".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggersConfig {
    #[serde(default)]
    pub limits: TriggerLimits,
    #[serde(default, rename = "trigger")]
    pub triggers: Vec<TriggerSpec>,
}

/// Guardrails shared by all triggers of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TriggerLimits {
    pub max_concurrent_runs: usize,
    /// `daily_max_usd` in the file, a number of USD; None = no limit
    #[serde(
        rename = "daily_max_usd",
        with = "usd_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub daily_max_micro_usd: Option<u64>,
    pub max_consecutive_failures: u32,
}

impl Default for TriggerLimits {
    fn default() -> Self {
        Self {
            max_concurrent_runs: 2,
            daily_max_micro_usd: None,
            max_consecutive_failures: 3,
        }
    }
}

/// Where a trigger takes its work from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    GithubIssues,
    GithubPrs,
    LinearIssues,
    Cron,
    LocalWaves,
}

/// How an item is claimed before its run starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimMode {
    #[default]
    None,
    /// by creating the item's branch on the remote
    Branch,
}

/// One `[[trigger]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerSpec {
    /// unique in the file, `[a-z0-9-]+`
    pub id: String,
    pub source: TriggerKind,
    /// time between polls, at least [`MIN_INTERVAL`]; required unless `source` is `cron`
    #[serde(
        default,
        with = "duration_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub interval: Option<Duration>,
    /// only items with this label
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Linear team key ("CAN"); required for `linear_issues`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Linear workflow state name; required for `linear_issues`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// required for `cron`: see [`super::cron::Schedule`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// local directory of wave packs (relative to project root); default `.protoagent/changes`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// pipeline to start when no label of the item is in `route_by_label`
    pub pipeline: String,
    /// item label → pipeline
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub route_by_label: BTreeMap<String, String>,
    /// Refinery mode: one run of this trigger at a time
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub serial: bool,
    #[serde(default)]
    pub claim: ClaimMode,
}

impl TriggerSpec {
    /// Every pipeline this trigger may start; may repeat a name.
    pub fn pipelines(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.pipeline)
            .chain(self.route_by_label.values())
            .map(String::as_str)
    }

    /// Directory containing local wave packs for a `local_waves` trigger.
    pub fn waves_dir(&self, workdir: &Path) -> PathBuf {
        workdir.join(self.dir.as_deref().unwrap_or(super::waves::DEFAULT_DIR))
    }
}

/// Why `triggers.toml` was rejected. Trigger variants name the trigger.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum TriggerSpecError {
    #[error("cannot read {path}: {reason}")]
    Read { path: String, reason: String },
    #[error("invalid triggers TOML: {0}")]
    Toml(String),
    #[error("no [[trigger]] is defined")]
    NoTriggers,
    #[error("limits: invalid daily_max_usd `{0}`, expected a number > 0")]
    BadDailyMaxUsd(String),
    #[error("limits: {0} must be at least 1")]
    ZeroLimit(&'static str),
    #[error("trigger `{0}`: invalid id, expected [a-z0-9-]+")]
    BadId(String),
    #[error("trigger `{0}`: duplicate id")]
    DuplicateId(String),
    #[error("trigger `{trigger}`: {reason}")]
    Invalid { trigger: String, reason: String },
    #[error("trigger `{trigger}`: interval {secs}s is too short, expected at least 30s")]
    ShortInterval { trigger: String, secs: u64 },
    #[error("trigger `{trigger}`: `{field}` is required for this source")]
    MissingField {
        trigger: String,
        field: &'static str,
    },
}

fn toml_err(e: toml::de::Error) -> TriggerSpecError {
    TriggerSpecError::Toml(e.to_string().trim_end().to_owned())
}

/// Parses and validates the text of `triggers.toml`. Triggers are read one by one, so that serde's
/// errors (an unknown source or key, a wrong type) can name theirs.
pub fn parse(toml: &str) -> Result<TriggersConfig, TriggerSpecError> {
    let mut table: toml::Table = toml.parse().map_err(toml_err)?;
    let raw = match table.remove("trigger") {
        None => Vec::new(),
        Some(toml::Value::Array(a)) => a,
        Some(_) => {
            return Err(TriggerSpecError::Toml(
                "`trigger` must be an array of tables".into(),
            ))
        }
    };
    let raw_usd = (table.get("limits"))
        .and_then(|l| l.get("daily_max_usd"))
        .map(ToString::to_string);
    let mut cfg: TriggersConfig = toml::Value::Table(table).try_into().map_err(toml_err)?;
    // `to_micro_usd` maps everything that is not a positive finite amount to 0
    if cfg.limits.daily_max_micro_usd == Some(0) {
        return Err(TriggerSpecError::BadDailyMaxUsd(
            raw_usd.unwrap_or_default(),
        ));
    }
    if cfg.limits.max_concurrent_runs == 0 {
        return Err(TriggerSpecError::ZeroLimit("max_concurrent_runs"));
    }
    if cfg.limits.max_consecutive_failures == 0 {
        return Err(TriggerSpecError::ZeroLimit("max_consecutive_failures"));
    }
    if raw.is_empty() {
        return Err(TriggerSpecError::NoTriggers);
    }
    for (i, v) in raw.into_iter().enumerate() {
        let id = (v.get("id").and_then(|id| id.as_str()))
            .ok_or_else(|| {
                TriggerSpecError::Toml(format!("trigger #{}: missing string `id`", i + 1))
            })?
            .to_owned();
        if !valid_id(&id) {
            return Err(TriggerSpecError::BadId(id));
        }
        if cfg.triggers.iter().any(|t| t.id == id) {
            return Err(TriggerSpecError::DuplicateId(id));
        }
        let t: TriggerSpec =
            v.try_into()
                .map_err(|e: toml::de::Error| TriggerSpecError::Invalid {
                    trigger: id,
                    reason: e.to_string().trim_end().to_owned(),
                })?;
        validate(&t)?;
        cfg.triggers.push(t);
    }
    Ok(cfg)
}

fn validate(t: &TriggerSpec) -> Result<(), TriggerSpecError> {
    if let Some(d) = t.interval.filter(|d| *d < MIN_INTERVAL) {
        return Err(TriggerSpecError::ShortInterval {
            trigger: t.id.clone(),
            secs: d.as_secs(),
        });
    }
    if let Some(dir) = &t.dir {
        if t.source != TriggerKind::LocalWaves {
            return Err(TriggerSpecError::Invalid {
                trigger: t.id.clone(),
                reason: "`dir` is only valid for `local_waves`".into(),
            });
        }
        super::waves::validate_relative_dir(dir).map_err(|reason| TriggerSpecError::Invalid {
            trigger: t.id.clone(),
            reason,
        })?;
    }
    let interval = ("interval", t.interval.is_some());
    let set = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
    let required: &[(&'static str, bool)] = match t.source {
        TriggerKind::GithubIssues | TriggerKind::GithubPrs | TriggerKind::LocalWaves => &[interval],
        TriggerKind::LinearIssues => &[interval, ("team", set(&t.team)), ("state", set(&t.state))],
        TriggerKind::Cron => &[("schedule", set(&t.schedule))],
    };
    match required.iter().find(|(_, present)| !present) {
        Some((field, _)) => Err(TriggerSpecError::MissingField {
            trigger: t.id.clone(),
            field,
        }),
        None => match (t.source, &t.schedule) {
            (TriggerKind::Cron, Some(s)) => {
                super::cron::Schedule::parse(s).map(drop).map_err(|reason| {
                    TriggerSpecError::Invalid {
                        trigger: t.id.clone(),
                        reason,
                    }
                })
            }
            _ => Ok(()),
        },
    }
}

/// The project's triggers; None when it has no `triggers.toml`. Code that acts on them parses the
/// text of a trusted `trust::snapshot_triggers` instead: a second read could see another file.
pub fn load(workdir: &Path) -> Result<Option<TriggersConfig>, TriggerSpecError> {
    let path = file(workdir);
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(TriggerSpecError::Read {
            path: path.display().to_string(),
            reason: e.to_string(),
        }),
    }
}

/// Serde for micro-USD in memory as a number of USD in the file.
mod usd_opt {
    use super::{to_micro_usd, MICRO_USD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(micro) => s.serialize_some(&(*micro as f64 / MICRO_USD)),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        Ok(Option::<f64>::deserialize(d)?.map(to_micro_usd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUES: &str =
        "[[trigger]]\nid = \"a\"\nsource = \"github_issues\"\ninterval = \"30s\"\npipeline = \"p\"\n";

    fn err(toml: &str) -> TriggerSpecError {
        parse(toml).expect_err(toml)
    }

    #[test]
    fn valid_config() {
        let text = r#"
[limits]
max_concurrent_runs = 4
daily_max_usd = 12.5

[[trigger]]
id = "ready-issues"
source = "github_issues"
interval = "2m"
label = "ready"
pipeline = "feature"
route_by_label = { bug = "fix" }
claim = "branch"

[[trigger]]
id = "refinery"
source = "github_prs"
interval = "30s"
pipeline = "pr-merge"
serial = true

[[trigger]]
id = "linear"
source = "linear_issues"
interval = "1h"
team = "CAN"
state = "Ready"
pipeline = "feature"

[[trigger]]
id = "nightly"
source = "cron"
schedule = "0 3 * * *"
pipeline = "audit"
"#;
        let c = parse(text).expect("valid");
        assert_eq!(
            c.limits,
            TriggerLimits {
                max_concurrent_runs: 4,
                daily_max_micro_usd: Some(12_500_000),
                max_consecutive_failures: 3,
            }
        );
        let [issues, prs, linear, cron] = &c.triggers[..] else {
            panic!("{c:?}");
        };
        assert_eq!(issues.source, TriggerKind::GithubIssues);
        assert_eq!(issues.interval, Some(Duration::from_secs(120)));
        assert_eq!(issues.label.as_deref(), Some("ready"));
        assert_eq!(issues.claim, ClaimMode::Branch);
        assert_eq!(issues.pipelines().collect::<Vec<_>>(), ["feature", "fix"]);
        assert!(prs.serial && !issues.serial);
        assert_eq!(prs.claim, ClaimMode::None);
        assert_eq!(linear.team.as_deref(), Some("CAN"));
        assert_eq!(cron.interval, None);
        // what is written back parses to the same config
        let again = toml::to_string(&c).expect("serialize");
        assert_eq!(parse(&again).expect(&again), c);
    }

    #[test]
    fn limits_have_defaults() {
        let limits = parse(ISSUES).expect("valid").limits;
        assert_eq!(limits, TriggerLimits::default());
        assert_eq!(
            (limits.max_concurrent_runs, limits.max_consecutive_failures),
            (2, 3)
        );
        assert_eq!(limits.daily_max_micro_usd, None);
    }

    #[test]
    fn invalid_limits() {
        for bad in ["0", "0.0", "-1", "nan", "inf", "-inf", "0.0000001"] {
            let e = err(&format!("[limits]\ndaily_max_usd = {bad}\n{ISSUES}"));
            assert!(
                matches!(e, TriggerSpecError::BadDailyMaxUsd(_)),
                "{bad}: {e}"
            );
        }
        let whole = parse(&format!("[limits]\ndaily_max_usd = 5\n{ISSUES}")).expect("integer");
        assert_eq!(whole.limits.daily_max_micro_usd, Some(5_000_000));
        for key in ["max_concurrent_runs", "max_consecutive_failures"] {
            let e = err(&format!("[limits]\n{key} = 0\n{ISSUES}"));
            assert_eq!(e, TriggerSpecError::ZeroLimit(key));
        }
        let typo = err(&format!("[limits]\ndaily_max_us = 5\n{ISSUES}"));
        assert!(typo.to_string().contains("daily_max_us"), "{typo}");
    }

    #[test]
    fn ids_are_valid_and_unique() {
        assert_eq!(
            err(&format!("{ISSUES}{ISSUES}")),
            TriggerSpecError::DuplicateId("a".into())
        );
        assert_eq!(
            err(&ISSUES.replace("\"a\"", "\"A b\"")),
            TriggerSpecError::BadId("A b".into())
        );
        let e = err(&ISSUES.replace("id = \"a\"\n", ""));
        assert!(e.to_string().contains("trigger #1"), "{e}");
    }

    #[test]
    fn interval_is_at_least_30s() {
        assert_eq!(
            err(&ISSUES.replace("30s", "29s")),
            TriggerSpecError::ShortInterval {
                trigger: "a".into(),
                secs: 29
            }
        );
        let e = err(&ISSUES.replace("30s", "soon"));
        assert!(e.to_string().starts_with("trigger `a`: "), "{e}");
    }

    #[test]
    fn empty_triggers() {
        for text in ["", "trigger = []\n", "[limits]\nmax_concurrent_runs = 1\n"] {
            assert_eq!(err(text), TriggerSpecError::NoTriggers, "{text:?}");
        }
    }

    #[test]
    fn unknown_source_and_key_name_the_trigger() {
        for (bad, word) in [
            (ISSUES.replace("github_issues", "jira"), "jira"),
            (format!("{ISSUES}serail = true\n"), "serail"),
        ] {
            let e = err(&bad).to_string();
            assert!(e.starts_with("trigger `a`: ") && e.contains(word), "{e}");
        }
    }

    #[test]
    fn each_source_needs_its_fields() {
        let missing = |toml: &str| match err(toml) {
            TriggerSpecError::MissingField { field, .. } => field,
            e => panic!("{e}"),
        };
        assert_eq!(
            missing(&ISSUES.replace("interval = \"30s\"\n", "")),
            "interval"
        );
        let linear = ISSUES.replace("github_issues", "linear_issues");
        assert_eq!(missing(&linear), "team");
        assert_eq!(missing(&format!("{linear}team = \"CAN\"\n")), "state");
        assert_eq!(
            missing(&ISSUES.replace("github_issues", "cron")),
            "schedule"
        );
        let cron = ISSUES.replace("github_issues", "cron");
        let e = err(&format!("{cron}schedule = \"0 25 * * *\"\n")).to_string();
        assert!(e.starts_with("trigger `a`: ") && e.contains("25"), "{e}");
    }

    #[test]
    fn load_tells_a_missing_file_from_a_bad_one() {
        let wd = std::env::temp_dir().join(format!("pa-triggers-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wd);
        std::fs::create_dir_all(wd.join(".protoagent")).expect("mkdir");
        assert_eq!(load(&wd), Ok(None));
        std::fs::write(file(&wd), ISSUES).expect("write");
        assert_eq!(load(&wd), parse(ISSUES).map(Some));
        std::fs::write(file(&wd), [0xff]).expect("write");
        assert!(matches!(load(&wd), Err(TriggerSpecError::Read { .. })));
        let _ = std::fs::remove_dir_all(&wd);
    }

    #[test]
    fn local_waves_spec_and_dir_validation() {
        let base = "[[trigger]]\nid = \"w\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"feature-wave-draft\"\n";
        let cfg = parse(base).expect("valid default dir");
        assert_eq!(cfg.triggers[0].source, TriggerKind::LocalWaves);
        assert_eq!(
            cfg.triggers[0].waves_dir(Path::new("/repo")),
            PathBuf::from("/repo").join(super::super::waves::DEFAULT_DIR)
        );
        let roundtrip = toml::to_string(&cfg).expect("serialize");
        assert_eq!(parse(&roundtrip).expect(&roundtrip), cfg);

        let custom = parse(&format!("{base}dir = \"custom/epics\"\n")).expect("valid custom dir");
        assert_eq!(
            custom.triggers[0].waves_dir(Path::new("/repo")),
            PathBuf::from("/repo/custom/epics")
        );
        let roundtrip = toml::to_string(&custom).expect("serialize");
        assert_eq!(parse(&roundtrip).expect(&roundtrip), custom);

        assert_eq!(
            err(&base.replace("interval = \"30s\"\n", "")),
            TriggerSpecError::MissingField {
                trigger: "w".into(),
                field: "interval"
            }
        );
        for bad in ["", " custom", "custom ", "/tmp/waves", "../waves", "a/../b"] {
            let e = err(&format!("{base}dir = \"{bad}\"\n"));
            assert!(matches!(e, TriggerSpecError::Invalid { .. }), "{bad}: {e}");
        }
        let wrong_source = err(&format!("{ISSUES}dir = \"custom\"\n"));
        assert!(
            wrong_source
                .to_string()
                .contains("only valid for `local_waves`"),
            "{wrong_source}"
        );
    }

    #[test]
    fn preflight_reports_all_blockers_warnings_and_clean_state() {
        use protoagent_protocol::IntakeFindingLevel;
        let root = std::env::temp_dir().join(format!("pa-preflight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, wd) = (root.join("home"), root.join("proj"));
        std::fs::create_dir_all(wd.join(".protoagent/pipelines")).expect("mkdir");
        std::fs::create_dir_all(&home).expect("mkdir");
        let wd = std::fs::canonicalize(&wd).expect("canonical");

        let codes = |r: &PreflightReport| -> Vec<String> {
            r.findings.iter().map(|f| f.code.clone()).collect()
        };

        // Missing triggers.toml + not in recent.json + low disk warning.
        let r = preflight_with_disk(&home, &wd, true, Some(512 * 1024 * 1024));
        assert!(r.has_blockers());
        assert!(!r.has_triggers_file);
        assert!(!r.in_recent);
        assert_eq!(codes(&r), ["triggers_missing", "not_in_recent", "low_disk"]);
        assert_eq!(r.findings[2].level, IntakeFindingLevel::Warning);

        // Non-local_waves triggers.toml + untrusted + missing pipeline.
        std::fs::write(file(&wd), ISSUES).expect("write");
        let r = preflight_with_disk(&home, &wd, true, Some(10 * LOW_DISK_THRESHOLD_BYTES));
        let c = codes(&r);
        assert!(c.contains(&"triggers_untrusted".into()), "{c:?}");
        assert!(c.contains(&"no_local_waves_trigger".into()), "{c:?}");
        assert!(c.contains(&"not_in_recent".into()), "{c:?}");
        assert!(!c.contains(&"low_disk".into()), "{c:?}");

        // Valid local_waves trigger, untrusted pipeline, PAUSE, and halted.
        let lw = "[[trigger]]\nid = \"waves\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"p\"\n";
        std::fs::write(file(&wd), lw).expect("write");
        let p_toml = "name = \"p\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n";
        std::fs::write(wd.join(".protoagent/pipelines/p.toml"), p_toml).expect("write");
        std::fs::write(wd.join(".protoagent/PAUSE"), "").expect("pause");
        std::fs::write(crate::paths::halted_file(&home), "").expect("halt");
        let tsnap = super::super::trust::snapshot_triggers(&wd).expect("tsnap");
        super::super::trust::trust_triggers(&home, &tsnap).expect("trust triggers");
        let r = preflight_with_disk(&home, &wd, true, Some(10 * LOW_DISK_THRESHOLD_BYTES));
        let c = codes(&r);
        assert!(c.contains(&"pipeline_untrusted".into()), "{c:?}");
        assert!(c.contains(&"paused".into()), "{c:?}");
        assert!(c.contains(&"halted".into()), "{c:?}");
        assert!(c.contains(&"not_in_recent".into()), "{c:?}");
        let p_finding = r
            .findings
            .iter()
            .find(|f| f.code == "pipeline_untrusted")
            .expect("pipeline_untrusted");
        assert_eq!(
            p_finding.fix_cmd.as_deref(),
            Some("protoagent pipelines trust p")
        );

        // Clear all blockers -> clean report.
        let psnap = super::super::trust::snapshot(&wd, "p").expect("psnap");
        super::super::trust::trust(&home, &psnap).expect("trust pipeline");
        std::fs::remove_file(wd.join(".protoagent/PAUSE")).expect("unpause");
        std::fs::remove_file(crate::paths::halted_file(&home)).expect("unhalt");
        crate::store::recent_add(&home, &wd.to_string_lossy(), &Default::default())
            .expect("recent");
        let r = preflight_with_disk(&home, &wd, true, Some(10 * LOW_DISK_THRESHOLD_BYTES));
        assert!(!r.has_blockers(), "{:?}", r.findings);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        assert!(r.triggers_trusted && r.in_recent && !r.paused && !r.halted);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn preflight_does_not_rename_damaged_roles_json() {
        let root = std::env::temp_dir().join(format!("pa-preflight-roles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, wd) = (root.join("home"), root.join("proj"));
        std::fs::create_dir_all(wd.join(".protoagent/pipelines")).expect("mkdir");
        std::fs::create_dir_all(&home).expect("mkdir");
        let wd = std::fs::canonicalize(&wd).expect("canonical");

        let lw = "[[trigger]]\nid = \"waves\"\nsource = \"local_waves\"\ninterval = \"30s\"\npipeline = \"p\"\n";
        std::fs::write(file(&wd), lw).expect("write triggers");
        std::fs::write(
            wd.join(".protoagent/pipelines/p.toml"),
            "name = \"p\"\nworktree = true\n[[step]]\nid = \"s\"\nrun = \"true\"\n",
        )
        .expect("write pipeline");
        let roles_path = wd.join(".protoagent/roles.json");
        std::fs::write(&roles_path, b"[{").expect("write damaged roles");

        let _ = preflight_with_disk(&home, &wd, true, Some(10 * LOW_DISK_THRESHOLD_BYTES));
        assert_eq!(std::fs::read(&roles_path).expect("roles intact"), b"[{");
        assert!(!wd.join(".protoagent/roles.json.bad").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
