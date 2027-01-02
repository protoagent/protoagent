//! Structured review verdicts (`V4` in `docs/components/verification.md`): strict validation
//! for both CLI flags (`--verdict`/`--finding`) and structured JSON findings files in `run_dir`.

use protoagent_protocol::HandoffDeliverable as Deliverable;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

/// Maximum number of findings allowed on a single verdict.
pub const MAX_FINDINGS: usize = 50;
/// Maximum UTF-8 byte length of a single finding entry.
pub const MAX_FINDING_BYTES: usize = 2048;
/// Maximum byte size accepted for a findings file.
pub const MAX_FINDINGS_FILE_BYTES: u64 = 128 * 1024;
/// Maximum number of structured deliverables allowed on a single verdict.
pub const MAX_DELIVERABLES: usize = 32;
/// Maximum UTF-8 byte length of a deliverable `path` or `summary` field.
pub const MAX_DELIVERABLE_FIELD_BYTES: usize = 2048;
/// Maximum UTF-8 byte length of a deliverable `label` field.
pub const MAX_DELIVERABLE_LABEL_BYTES: usize = 256;

/// Validated verdict recorded on a pipeline step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<Deliverable>,
}

impl Verdict {
    /// Machine-prefixed reason text suitable for `StepState::Failed` and feedback files.
    pub fn format_reason(&self) -> String {
        if self.ok {
            return "verdict: ok".into();
        }
        let mut out = String::from("verdict: rejected");
        for f in &self.findings {
            out.push_str("\n- ");
            out.push_str(f);
        }
        out
    }
}

/// Severity level of a structured finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    #[default]
    Warning,
    Info,
}

/// Structured review finding accepted in `findings.json` and used for consensus clustering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default)]
    pub severity: Severity,
    pub message: String,
}

impl Finding {
    /// Parses a plain finding line such as `"crates/foo.rs:42 missing check"` into a structured
    /// [`Finding`], preserving the original text as `message` when no `file:line` prefix matches.
    pub fn parse_plain(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Some((head, rest)) = trimmed.split_once(' ') {
            let head = head.trim_end_matches(':');
            if let Some((file, line_s)) = head.rsplit_once(':') {
                if !file.is_empty() && !file.contains(' ') {
                    if let Ok(line) = line_s.parse::<u32>() {
                        return Self {
                            file: Some(file.to_string()),
                            line: Some(line),
                            severity: Severity::Warning,
                            message: rest.trim().to_string(),
                        };
                    }
                }
            }
        }
        Self {
            file: None,
            line: None,
            severity: Severity::Warning,
            message: trimmed.to_string(),
        }
    }

    /// Formats this finding as a compact single-line string for `Verdict.findings` and feedback.
    pub fn to_line(&self) -> String {
        match (&self.file, self.line) {
            (Some(f), Some(l)) => format!("{f}:{l} {}", self.message),
            (Some(f), None) => format!("{f} {}", self.message),
            _ => self.message.clone(),
        }
    }
}

/// Back-compatible entry inside [`FindingsFile::findings`]: accepts either a plain string or a
/// structured [`Finding`] object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RawFinding {
    Plain(String),
    Structured(Finding),
}

impl RawFinding {
    pub fn to_line(&self) -> String {
        match self {
            RawFinding::Plain(s) => s.clone(),
            RawFinding::Structured(f) => f.to_line(),
        }
    }
}

/// Attribution tag identifying which step/client/model emitted a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingSource {
    pub step: String,
    pub client: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
}

/// Deduplicated finding cluster with attribution ("Found By") and consensus flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedFinding {
    pub canonical: Finding,
    pub found_by: Vec<FindingSource>,
    pub consensus: bool,
}

fn findings_match(a: &Finding, b: &Finding) -> bool {
    match (&a.file, a.line, &b.file, b.line) {
        (Some(fa), Some(la), Some(fb), Some(lb)) if fa == fb && la.abs_diff(lb) <= 3 => true,
        _ => {
            let na = a.message.trim().to_ascii_lowercase();
            let nb = b.message.trim().to_ascii_lowercase();
            !na.is_empty() && na == nb
        }
    }
}

/// Deterministically clusters findings across parallel auditors.
/// Two findings merge when they reference the same file within `±3` lines or have identical
/// normalized messages. Output is sorted with consensus items first, then severity, then `file:line`.
pub fn cluster_findings(sources: &[(FindingSource, &[Finding])]) -> Vec<MergedFinding> {
    let mut clusters: Vec<MergedFinding> = Vec::new();
    for (src, items) in sources {
        for item in *items {
            if let Some(existing) = clusters
                .iter_mut()
                .find(|c| findings_match(&c.canonical, item))
            {
                if item.severity < existing.canonical.severity {
                    existing.canonical.severity = item.severity;
                }
                if !existing.found_by.contains(src) {
                    existing.found_by.push(src.clone());
                }
                existing.consensus = existing.found_by.len() >= 2;
            } else {
                clusters.push(MergedFinding {
                    canonical: item.clone(),
                    found_by: vec![src.clone()],
                    consensus: false,
                });
            }
        }
    }
    clusters.sort_by(|a, b| {
        b.consensus
            .cmp(&a.consensus)
            .then_with(|| a.canonical.severity.cmp(&b.canonical.severity))
            .then_with(|| a.canonical.file.cmp(&b.canonical.file))
            .then_with(|| a.canonical.line.cmp(&b.canonical.line))
            .then_with(|| a.canonical.message.cmp(&b.canonical.message))
    });
    clusters
}

/// Structured findings JSON file schema accepted via `--findings-file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingsFile {
    #[serde(default)]
    pub verdict: Option<String>,
    #[serde(default)]
    pub findings: Vec<RawFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<Deliverable>,
}

/// Why a verdict input was rejected.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum VerdictError {
    #[error("invalid verdict `{0}`: expected `ok` or `reject`")]
    BadValue(String),
    #[error("verdict `reject` requires at least one finding")]
    EmptyReject,
    #[error("verdict `ok` must not include findings")]
    OkWithFindings,
    #[error("finding #{index} is empty")]
    EmptyFinding { index: usize },
    #[error("too many findings ({count} > max {max})")]
    TooManyFindings { count: usize, max: usize },
    #[error("finding #{index} exceeds size limit ({bytes} > max {max} bytes)")]
    FindingTooLarge {
        index: usize,
        bytes: usize,
        max: usize,
    },
    #[error("findings file exceeds size limit ({bytes} > max {max} bytes)")]
    FileTooLarge { bytes: u64, max: u64 },
    #[error("invalid findings file path: {0}")]
    BadFilePath(String),
    #[error("invalid findings file schema: {0}")]
    InvalidSchema(String),
    #[error(
        "missing verdict: provide `--verdict ok|reject` or a `verdict` field in findings file"
    )]
    MissingVerdict,
    #[error("conflicting verdicts: CLI `--verdict {cli}` != file `verdict: {file}`")]
    ConflictingVerdict { cli: String, file: String },
    #[error("too many deliverables ({count} > max {max})")]
    TooManyDeliverables { count: usize, max: usize },
    #[error("deliverable #{index} is invalid: {reason}")]
    InvalidDeliverable { index: usize, reason: String },
}

/// Parses strictly `"ok"` → `true` or `"reject"` → `false`.
pub fn parse_verdict_str(s: &str) -> Result<bool, VerdictError> {
    match s {
        "ok" => Ok(true),
        "reject" => Ok(false),
        other => Err(VerdictError::BadValue(other.to_string())),
    }
}

/// Strictly validates a [`Verdict`]'s invariants and size limits.
pub fn validate(v: &Verdict) -> Result<(), VerdictError> {
    if v.ok && !v.findings.is_empty() {
        return Err(VerdictError::OkWithFindings);
    }
    if !v.ok && v.findings.is_empty() {
        return Err(VerdictError::EmptyReject);
    }
    if v.findings.len() > MAX_FINDINGS {
        return Err(VerdictError::TooManyFindings {
            count: v.findings.len(),
            max: MAX_FINDINGS,
        });
    }
    for (i, f) in v.findings.iter().enumerate() {
        if f.trim().is_empty() {
            return Err(VerdictError::EmptyFinding { index: i + 1 });
        }
        if f.len() > MAX_FINDING_BYTES {
            return Err(VerdictError::FindingTooLarge {
                index: i + 1,
                bytes: f.len(),
                max: MAX_FINDING_BYTES,
            });
        }
    }
    if v.deliverables.len() > MAX_DELIVERABLES {
        return Err(VerdictError::TooManyDeliverables {
            count: v.deliverables.len(),
            max: MAX_DELIVERABLES,
        });
    }
    for (i, d) in v.deliverables.iter().enumerate() {
        validate_deliverable(i + 1, d)?;
    }
    Ok(())
}

fn validate_deliverable(index: usize, d: &Deliverable) -> Result<(), VerdictError> {
    let invalid = |reason: String| VerdictError::InvalidDeliverable { index, reason };
    let kind_ok = (1..=64).contains(&d.kind.len())
        && d.kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !kind_ok {
        return Err(invalid(format!(
            "kind `{}` must be 1..=64 bytes matching [a-z0-9_-]+",
            d.kind
        )));
    }
    let label = d.label.trim();
    if label.is_empty() || d.label.len() > MAX_DELIVERABLE_LABEL_BYTES {
        return Err(invalid(format!(
            "label must be non-empty and at most {MAX_DELIVERABLE_LABEL_BYTES} bytes"
        )));
    }
    if d.label.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid("label must not contain control characters".into()));
    }
    let mut has_payload = false;
    if let Some(ref path) = d.path {
        if path.is_empty() || path.len() > MAX_DELIVERABLE_FIELD_BYTES {
            return Err(invalid(format!(
                "path must be non-empty and at most {MAX_DELIVERABLE_FIELD_BYTES} bytes"
            )));
        }
        if path.contains('\0') {
            return Err(invalid("path must not contain NUL bytes".into()));
        }
        let p = Path::new(path);
        if p.is_absolute()
            || p.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(invalid(format!(
                "path `{path}` must be relative and must not contain `..`"
            )));
        }
        has_payload = true;
    }
    if let Some(ref summary) = d.summary {
        if summary.len() > MAX_DELIVERABLE_FIELD_BYTES {
            return Err(invalid(format!(
                "summary exceeds size limit ({} > max {MAX_DELIVERABLE_FIELD_BYTES} bytes)",
                summary.len()
            )));
        }
        if !summary.trim().is_empty() {
            has_payload = true;
        }
    }
    if let Some(ref sha) = d.sha256 {
        let hex_ok = sha.len() == 64
            && sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !hex_ok {
            return Err(invalid(
                "sha256 must be 64 lowercase hexadecimal characters".into(),
            ));
        }
        has_payload = true;
    }
    if !has_payload {
        return Err(invalid(
            "deliverable must include at least one of path, non-empty summary, or sha256".into(),
        ));
    }
    Ok(())
}

/// Reads and strictly validates a JSON findings file, ensuring it lives under `run_dir` when set
/// and does not exceed [`MAX_FINDINGS_FILE_BYTES`].
pub fn load_findings_file(
    path: &Path,
    run_dir: Option<&Path>,
) -> Result<FindingsFile, VerdictError> {
    let canon_path = std::fs::canonicalize(path)
        .map_err(|e| VerdictError::BadFilePath(format!("{}: {e}", path.display())))?;
    if let Some(rd) = run_dir {
        let canon_rd = std::fs::canonicalize(rd)
            .map_err(|e| VerdictError::BadFilePath(format!("{}: {e}", rd.display())))?;
        if !canon_path.starts_with(&canon_rd) {
            return Err(VerdictError::BadFilePath(format!(
                "{} is outside run_dir {}",
                canon_path.display(),
                canon_rd.display()
            )));
        }
    }
    let f = std::fs::File::open(&canon_path)
        .map_err(|e| VerdictError::BadFilePath(format!("{}: {e}", canon_path.display())))?;
    let meta = f
        .metadata()
        .map_err(|e| VerdictError::BadFilePath(format!("{}: {e}", canon_path.display())))?;
    if !meta.is_file() {
        return Err(VerdictError::BadFilePath(format!(
            "{} is not a regular file",
            canon_path.display()
        )));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(f, MAX_FINDINGS_FILE_BYTES + 1),
        &mut bytes,
    )
    .map_err(|e| VerdictError::BadFilePath(format!("{}: {e}", canon_path.display())))?;
    if bytes.len() as u64 > MAX_FINDINGS_FILE_BYTES {
        return Err(VerdictError::FileTooLarge {
            bytes: bytes.len() as u64,
            max: MAX_FINDINGS_FILE_BYTES,
        });
    }
    let file: FindingsFile =
        serde_json::from_slice(&bytes).map_err(|e| VerdictError::InvalidSchema(e.to_string()))?;
    if let Some(ref v) = file.verdict {
        parse_verdict_str(v)?;
    }
    Ok(file)
}

/// Combines and strictly validates verdict inputs from CLI flags and an optional findings file.
pub fn from_inputs(
    verdict_flag: Option<&str>,
    cli_findings: &[String],
    findings_file: Option<(&Path, Option<&Path>)>,
) -> Result<Verdict, VerdictError> {
    let file = match findings_file {
        Some((path, rd)) => Some(load_findings_file(path, rd)?),
        None => None,
    };
    let cli_ok = verdict_flag.map(parse_verdict_str).transpose()?;
    let file_ok = file
        .as_ref()
        .and_then(|f| f.verdict.as_deref())
        .map(parse_verdict_str)
        .transpose()?;
    let ok = match (cli_ok, file_ok) {
        (Some(a), Some(b)) if a != b => {
            return Err(VerdictError::ConflictingVerdict {
                cli: verdict_flag.unwrap_or_default().into(),
                file: file
                    .as_ref()
                    .and_then(|f| f.verdict.clone())
                    .unwrap_or_default(),
            });
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => return Err(VerdictError::MissingVerdict),
    };
    let (mut findings, deliverables): (Vec<String>, Vec<Deliverable>) = file
        .map(|f| {
            (
                f.findings.into_iter().map(|r| r.to_line()).collect(),
                f.deliverables,
            )
        })
        .unwrap_or_default();
    findings.extend(cli_findings.iter().cloned());
    let verdict = Verdict {
        ok,
        findings,
        deliverables,
    };
    validate(&verdict)?;
    Ok(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("pa-verdict-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("mkdir");
        Dir(d)
    }

    #[test]
    fn validates_values_and_size_limits() {
        let ok = from_inputs(Some("ok"), &[], None).expect("ok");
        assert!(ok.ok && ok.findings.is_empty());

        let rej = from_inputs(Some("reject"), &["x.rs:1 bug".into()], None).expect("reject");
        assert!(!rej.ok);
        assert_eq!(rej.format_reason(), "verdict: rejected\n- x.rs:1 bug");

        assert_eq!(
            from_inputs(Some("maybe"), &[], None),
            Err(VerdictError::BadValue("maybe".into()))
        );
        assert_eq!(
            from_inputs(Some("reject"), &[], None),
            Err(VerdictError::EmptyReject)
        );
        assert_eq!(
            from_inputs(Some("ok"), &["nope".into()], None),
            Err(VerdictError::OkWithFindings)
        );
        assert_eq!(
            from_inputs(Some("reject"), &["   ".into()], None),
            Err(VerdictError::EmptyFinding { index: 1 })
        );
        let too_many: Vec<String> = (0..=MAX_FINDINGS).map(|i| format!("f{i}")).collect();
        assert_eq!(
            from_inputs(Some("reject"), &too_many, None),
            Err(VerdictError::TooManyFindings {
                count: MAX_FINDINGS + 1,
                max: MAX_FINDINGS
            })
        );
        let big = "a".repeat(MAX_FINDING_BYTES + 1);
        assert_eq!(
            from_inputs(Some("reject"), &[big], None),
            Err(VerdictError::FindingTooLarge {
                index: 1,
                bytes: MAX_FINDING_BYTES + 1,
                max: MAX_FINDING_BYTES
            })
        );
    }

    #[test]
    fn validates_findings_file_schema_size_and_run_dir() {
        let d = temp_dir("file");
        let rd = d.0.join("run1");
        std::fs::create_dir_all(&rd).expect("mkdir rd");

        let valid = rd.join("findings.json");
        std::fs::write(
            &valid,
            r#"{"verdict":"reject","findings":["a.rs:10 missing check"]}"#,
        )
        .expect("write");
        let v = from_inputs(None, &["b.rs:20 typo".into()], Some((&valid, Some(&rd)))).expect("ok");
        assert!(!v.ok);
        assert_eq!(v.findings, ["a.rs:10 missing check", "b.rs:20 typo"]);

        // Conflicting CLI vs file verdict
        assert!(matches!(
            from_inputs(Some("ok"), &[], Some((&valid, Some(&rd)))),
            Err(VerdictError::ConflictingVerdict { .. })
        ));

        // Unknown schema field rejected
        let bad_schema = rd.join("bad.json");
        std::fs::write(&bad_schema, r#"{"verdict":"ok","extra":true}"#).expect("write");
        assert!(matches!(
            from_inputs(None, &[], Some((&bad_schema, Some(&rd)))),
            Err(VerdictError::InvalidSchema(_))
        ));

        // Oversized file rejected
        let huge = rd.join("huge.json");
        let pad = "x".repeat(MAX_FINDINGS_FILE_BYTES as usize + 1);
        std::fs::write(
            &huge,
            format!(r#"{{"verdict":"reject","findings":["{pad}"]}}"#),
        )
        .expect("write");
        assert!(matches!(
            from_inputs(None, &[], Some((&huge, Some(&rd)))),
            Err(VerdictError::FileTooLarge { .. })
        ));

        // File outside run_dir rejected
        let outside = d.0.join("outside.json");
        std::fs::write(&outside, r#"{"verdict":"ok","findings":[]}"#).expect("write");
        assert!(matches!(
            from_inputs(None, &[], Some((&outside, Some(&rd)))),
            Err(VerdictError::BadFilePath(_))
        ));

        // Structured finding objects accepted alongside plain strings
        let mixed = rd.join("mixed.json");
        std::fs::write(
            &mixed,
            r#"{"verdict":"reject","findings":[{"file":"x.rs","line":10,"severity":"critical","message":"oom"},"y.rs:5 typo"]}"#,
        )
        .expect("write mixed");
        let mv = from_inputs(None, &[], Some((&mixed, Some(&rd)))).expect("mixed ok");
        assert_eq!(mv.findings, ["x.rs:10 oom", "y.rs:5 typo"]);
    }

    #[test]
    fn clusters_consensus_findings_within_three_lines() {
        let s1 = FindingSource {
            step: "audit-claude".into(),
            client: "claude".into(),
            model: "opus".into(),
        };
        let s2 = FindingSource {
            step: "audit-codex".into(),
            client: "codex".into(),
            model: "gpt-5.4".into(),
        };
        let f1 = [
            Finding::parse_plain("src/lib.rs:42 missing bounds check"),
            Finding::parse_plain("src/only_claude.rs:10 style nit"),
        ];
        let f2 = [
            Finding {
                file: Some("src/lib.rs".into()),
                line: Some(44),
                severity: Severity::Critical,
                message: "possible out-of-bounds panic".into(),
            },
            Finding::parse_plain("src/only_codex.rs:20 unused var"),
        ];
        let merged = cluster_findings(&[(s1.clone(), &f1), (s2.clone(), &f2)]);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].consensus);
        assert_eq!(merged[0].canonical.severity, Severity::Critical);
        assert_eq!(merged[0].found_by.len(), 2);
        assert!(!merged[1].consensus);
        assert!(!merged[2].consensus);
    }

    #[test]
    fn verdict_deliverables_legacy_roundtrip_and_strict_validation() {
        let legacy: Verdict = serde_json::from_str(r#"{"ok":true}"#).unwrap();
        assert!(legacy.ok && legacy.findings.is_empty() && legacy.deliverables.is_empty());

        let dir = std::env::temp_dir().join(format!("pa-verdict-deliv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fp = dir.join("findings.json");
        std::fs::write(
            &fp,
            serde_json::to_vec(&serde_json::json!({
                "verdict": "ok",
                "deliverables": [{
                    "kind": "report",
                    "label": "Audit summary",
                    "path": "docs/audit.md",
                    "summary": "No blockers",
                    "sha256": "a".repeat(64)
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let v = from_inputs(Some("ok"), &[], Some((&fp, Some(&dir)))).unwrap();
        assert_eq!(v.deliverables.len(), 1);
        assert_eq!(v.deliverables[0].kind, "report");

        // Unknown field inside deliverable is rejected by deny_unknown_fields.
        let bad_fp = dir.join("bad.json");
        std::fs::write(
            &bad_fp,
            r#"{"verdict":"ok","deliverables":[{"kind":"report","label":"x","summary":"ok","extra":1}]}"#,
        )
        .unwrap();
        assert!(load_findings_file(&bad_fp, Some(&dir)).is_err());

        let good = || Deliverable {
            kind: "patch".into(),
            label: "Diff".into(),
            path: Some("src/lib.rs".into()),
            summary: None,
            sha256: None,
        };
        assert!(validate(&Verdict {
            ok: true,
            findings: vec![],
            deliverables: vec![good(); MAX_DELIVERABLES + 1],
        })
        .is_err());
        let bad_cases = [
            Deliverable {
                kind: "Bad Kind".into(),
                ..good()
            },
            Deliverable {
                label: "bad\nlabel".into(),
                ..good()
            },
            Deliverable {
                label: "   ".into(),
                ..good()
            },
            Deliverable {
                path: Some("/etc/passwd".into()),
                ..good()
            },
            Deliverable {
                path: Some("../escape".into()),
                ..good()
            },
            Deliverable {
                path: Some("a\0b".into()),
                ..good()
            },
            Deliverable {
                sha256: Some("ZZZZ".into()),
                path: None,
                ..good()
            },
            Deliverable {
                path: None,
                summary: Some("  ".into()),
                sha256: None,
                ..good()
            },
        ];
        for d in bad_cases {
            assert!(
                validate(&Verdict {
                    ok: true,
                    findings: vec![],
                    deliverables: vec![d.clone()],
                })
                .is_err(),
                "expected invalid deliverable: {d:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
