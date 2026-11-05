//! Pipeline spec: the TOML a project keeps in `.protoagent/pipelines/<name>.toml`.

use crate::roles::Role;
use serde::{Deserialize, Serialize};
use std::time::Duration;

fn default_max_minutes() -> u32 {
    240
}

/// A pipeline: an ordered list of steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// one worktree + branch `pa/<slug>` per run
    #[serde(default)]
    pub worktree: bool,
    /// limit of the whole run
    #[serde(default = "default_max_minutes")]
    pub max_minutes: u32,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

/// One step: an id, its kind and the failure policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// unique in the pipeline, `[a-z0-9-]+`
    pub id: String,
    #[serde(flatten)]
    pub kind: StepKind,
    /// None: the kind's default (agent 120m, run 30m)
    #[serde(
        default,
        with = "duration_opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<Duration>,
    /// id of an earlier step to return to on failure
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_fail: Option<String>,
    /// returns allowed via `on_fail`; `parse` fills 3 when `on_fail` is set
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

/// Exactly one of `role` / `agent` / `run` / `gate`; validated by `parse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepKind {
    /// agent step from a role in `roles.json` (id or name)
    Role { role: String },
    /// agent step with inline `Role` fields
    Agent {
        agent: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        mem_max: String,
    },
    /// command for `sh -c` in the run's worktree
    Run { run: String },
    /// question to the human
    Gate { gate: String },
}

/// Why a pipeline TOML was rejected. Step variants name the step.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum SpecError {
    #[error("invalid pipeline TOML: {0}")]
    Toml(String),
    #[error("pipeline has no steps")]
    NoSteps,
    #[error("step `{0}`: invalid id, expected [a-z0-9-]+")]
    BadId(String),
    #[error("step `{0}`: duplicate id")]
    DuplicateId(String),
    #[error("step `{0}`: none of role / agent / run / gate is set")]
    NoKind(String),
    #[error("step `{0}`: more than one of role / agent / run / gate is set")]
    ManyKinds(String),
    #[error("step `{step}`: on_fail `{target}` is not an earlier step")]
    OnFailForward { step: String, target: String },
    #[error("step `{step}`: unknown role `{role}`")]
    UnknownRole { step: String, role: String },
    #[error("step `{step}`: invalid timeout `{value}`, expected e.g. 90s, 20m, 2h (> 0)")]
    BadTimeout { step: String, value: String },
}

/// Parses and validates: unique ids, one kind per step, `on_fail` names an earlier step,
/// `role` exists in `roles`, timeouts > 0. Fills defaults.
pub fn parse(_toml: &str, _roles: &[Role]) -> Result<Pipeline, SpecError> {
    // Stub until T2 (#171): an explicit exception to the unwrap rule; no test calls it.
    unimplemented!("T2")
}

/// Serde for `Option<Duration>` as `"90s"`, `"20m"`, `"2h"`. Serializes in the largest unit
/// that divides the value exactly (`7200s` → `"2h"`, `90s` → `"90s"`).
pub mod duration_opt {
    use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    /// `"<n>s"`, `"<n>m"` or `"<n>h"` with decimal digits `n`; None otherwise or on overflow.
    pub fn from_str(s: &str) -> Option<Duration> {
        let unit = match s.as_bytes().last()? {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            _ => return None,
        };
        let n = &s[..s.len() - 1];
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n.parse::<u64>()
            .ok()?
            .checked_mul(unit)
            .map(Duration::from_secs)
    }

    /// None for a duration with a sub-second part, which the format cannot hold.
    pub fn to_string(d: Duration) -> Option<String> {
        if d.subsec_nanos() != 0 {
            return None;
        }
        let s = d.as_secs();
        Some(match s {
            0 => "0s".into(),
            _ if s.is_multiple_of(3600) => format!("{}h", s / 3600),
            _ if s.is_multiple_of(60) => format!("{}m", s / 60),
            _ => format!("{s}s"),
        })
    }

    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            None => s.serialize_none(),
            Some(d) => match to_string(*d) {
                Some(v) => s.serialize_str(&v),
                None => Err(S::Error::custom(format!("{d:?} is not whole seconds"))),
            },
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(v) => from_str(&v).map(Some).ok_or_else(|| {
                D::Error::custom(format!(
                    "invalid duration `{v}`, expected e.g. 90s, 20m, 2h"
                ))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::duration_opt::{from_str, to_string};
    use std::time::Duration;

    #[test]
    fn duration_parse_edges() {
        for (s, secs) in [
            ("90s", 90),
            ("20m", 1200),
            ("2h", 7200),
            ("0s", 0),
            ("0m", 0),
            ("1s", 1),
            ("007m", 420),
        ] {
            assert_eq!(from_str(s), Some(Duration::from_secs(secs)), "{s}");
        }
        for bad in [
            "",
            "s",
            "m",
            "20",
            "20d",
            "-5m",
            "+5m",
            "1.5h",
            " 5m",
            "5 m",
            "5M",
            "５m",
            "99999999999999999999s",
            "6000000000000000h",
        ] {
            assert_eq!(from_str(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn duration_serializes_in_largest_exact_unit() {
        for (secs, s) in [
            (0, "0s"),
            (1, "1s"),
            (59, "59s"),
            (60, "1m"),
            (90, "90s"),
            (3600, "1h"),
            (5400, "90m"),
            (7200, "2h"),
        ] {
            assert_eq!(to_string(Duration::from_secs(secs)).as_deref(), Some(s));
            assert_eq!(from_str(s), Some(Duration::from_secs(secs)));
        }
        assert_eq!(to_string(Duration::from_millis(1500)), None);
    }
}
