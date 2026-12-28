//! T2: `pipeline::parse`, `list` and `resolve_roles`.

use protoagent_core::pipeline::{list, parse, resolve_roles, SpecError, StepKind};
use protoagent_core::roles::Role;
use std::path::PathBuf;
use std::time::Duration;

fn roles() -> Vec<Role> {
    ["planner", "pr-writer"]
        .iter()
        .enumerate()
        .map(|(i, n)| Role {
            id: format!("r{i}"),
            name: (*n).into(),
            agent: "claude".into(),
            ..Role::default()
        })
        .collect()
}

fn feature() -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pipeline/feature.toml");
    std::fs::read_to_string(p).expect("fixture")
}

#[test]
fn feature_fixture_parses_with_defaults() {
    let p = parse(&feature(), &roles()).expect("feature.toml is valid");
    assert_eq!(p.name, "feature");
    assert_eq!(p.steps.len(), 7);
    let m = |n: u64| Some(Duration::from_secs(n * 60));
    let timeouts: Vec<_> = p.steps.iter().map(|s| s.timeout).collect();
    assert_eq!(
        timeouts,
        [m(120), None, m(120), m(30), m(20), m(120), m(30)]
    );
    let attempts: Vec<_> = p.steps.iter().map(|s| s.max_attempts).collect();
    assert_eq!(
        attempts,
        [None, None, None, Some(3), Some(3), None, Some(3)]
    );
    assert_eq!(
        p.steps[0].kind,
        StepKind::Role {
            role: "planner".into()
        }
    );
    let snap: Vec<_> = resolve_roles(&p, &roles())
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(snap, ["r0", "r1"]);
}

#[test]
fn role_by_id_or_name() {
    for key in ["planner", "r0"] {
        let t = format!("name = \"x\"\n[[step]]\nid = \"a\"\nrole = \"{key}\"\n[[step]]\nid = \"b\"\nrole = \"r0\"\n");
        let p = parse(&t, &roles()).expect(key);
        assert_eq!(resolve_roles(&p, &roles()).len(), 1, "{key}");
    }
}

#[test]
fn explicit_max_attempts_kept() {
    let t = "name = \"x\"\n[[step]]\nid = \"a\"\nrun = \"true\"\n[[step]]\nid = \"b\"\nrun = \"true\"\non_fail = \"a\"\nmax_attempts = 7\n";
    assert_eq!(parse(t, &[]).unwrap().steps[1].max_attempts, Some(7));
}

#[test]
fn every_error() {
    let head = "name = \"x\"\n";
    let ok = "[[step]]\nid = \"a\"\nrun = \"true\"\n";
    let s = |id: &str| id.to_string();
    let cases: Vec<(String, SpecError)> = vec![
        ("name = ".into(), SpecError::Toml(String::new())),
        (head.into(), SpecError::NoSteps),
        (format!("{head}step = []"), SpecError::NoSteps),
        (
            format!("{head}[[step]]\nid = \"Bad_Id\"\nrun = \"x\"\n"),
            SpecError::BadId(s("Bad_Id")),
        ),
        (
            format!("{head}[[step]]\nid = \"\"\nrun = \"x\"\n"),
            SpecError::BadId(s("")),
        ),
        (format!("{head}{ok}{ok}"), SpecError::DuplicateId(s("a"))),
        (
            format!("{head}[[step]]\nid = \"a\"\n"),
            SpecError::NoKind(s("a")),
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\ngate = \"?\"\n"),
            SpecError::ManyKinds(s("a")),
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\non_fail = \"a\"\n"),
            SpecError::OnFailForward {
                step: s("a"),
                target: s("a"),
            },
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\non_fail = \"b\"\n[[step]]\nid = \"b\"\nrun = \"x\"\n"),
            SpecError::OnFailForward {
                step: s("a"),
                target: s("b"),
            },
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrole = \"ghost\"\n"),
            SpecError::UnknownRole {
                step: s("a"),
                role: s("ghost"),
            },
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\ntimeout = \"0m\"\n"),
            SpecError::BadTimeout {
                step: s("a"),
                value: s("0m"),
            },
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\ntimeout = \"5d\"\n"),
            SpecError::BadTimeout {
                step: s("a"),
                value: s("5d"),
            },
        ),
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\ntimeout = 5\n"),
            SpecError::BadTimeout {
                step: s("a"),
                value: s("5"),
            },
        ),
        // passes the raw checks, fails serde: missing `name`
        (ok.into(), SpecError::Toml(String::new())),
    ];
    for (toml, want) in cases {
        let got = parse(&toml, &roles()).expect_err(&toml);
        match (&got, &want) {
            (SpecError::Toml(_), SpecError::Toml(_)) => {}
            _ => assert_eq!(got, want, "{toml}"),
        }
    }
}

#[test]
fn list_sorted_with_errors() {
    let dir = std::env::temp_dir().join(format!("pa-pipeline-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(list(&dir, &[]).is_empty());
    let pd = dir.join(".protoagent/pipelines");
    std::fs::create_dir_all(&pd).unwrap();
    std::fs::write(pd.join("b.toml"), "name = \"b\"\n").unwrap();
    std::fs::write(pd.join("a.toml"), feature()).unwrap();
    std::fs::write(pd.join("notes.txt"), "").unwrap();
    let got = list(&dir, &roles());
    std::fs::remove_dir_all(&dir).unwrap();
    let names: Vec<_> = got.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert!(got[0].1.is_ok());
    assert_eq!(got[1].1, Err(SpecError::NoSteps));
}

#[test]
fn requires_and_verdict_parse_and_validate() {
    let valid = r#"
name = "v"
[[step]]
id = "plan"
role = "planner"
verdict = true
[[step]]
id = "check"
agent = "claude"
verdict = true
requires = ["plan"]
[[step]]
id = "merge"
run = "echo ok"
requires = ["plan", "check"]
"#;
    let p = parse(valid, &roles()).expect("valid requires and verdict");
    assert!(p.steps[0].verdict);
    assert!(p.steps[0].requires.is_empty());
    assert!(p.steps[1].verdict);
    assert_eq!(p.steps[1].requires, ["plan"]);
    assert!(!p.steps[2].verdict);
    assert_eq!(p.steps[2].requires, ["plan", "check"]);

    let s = String::from;
    let head = "name = \"v\"\n";
    let cases = vec![
        // self reference
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\nrequires = [\"a\"]\n"),
            SpecError::BadRequires {
                step: s("a"),
                target: s("a"),
            },
        ),
        // forward reference
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\nrequires = [\"b\"]\n[[step]]\nid = \"b\"\nrun = \"x\"\n"),
            SpecError::BadRequires {
                step: s("a"),
                target: s("b"),
            },
        ),
        // unknown reference
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\nrequires = [\"ghost\"]\n"),
            SpecError::BadRequires {
                step: s("a"),
                target: s("ghost"),
            },
        ),
        // non-array requires
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\nrequires = \"x\"\n"),
            SpecError::Toml(String::new()),
        ),
        // verdict on run step
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"x\"\nverdict = true\n"),
            SpecError::VerdictNotAgent(s("a")),
        ),
        // verdict on gate step
        (
            format!("{head}[[step]]\nid = \"a\"\ngate = \"ok?\"\nverdict = true\n"),
            SpecError::VerdictNotAgent(s("a")),
        ),
        // model on run step
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"exit 0\"\nmodel = \"opus\"\n"),
            SpecError::ModelNotAgent(s("a")),
        ),
        // cacheable on a gate
        (
            format!("{head}[[step]]\nid = \"a\"\ngate = \"ok?\"\ncacheable = true\n"),
            SpecError::CacheableGate(s("a")),
        ),
        // invalid parallel group name
        (
            format!("{head}[[step]]\nid = \"a\"\nrun = \"exit 0\"\nparallel = \"Bad_Name\"\n"),
            SpecError::BadParallel {
                step: s("a"),
                group: s("Bad_Name"),
                reason: s("expected [a-z0-9-]+"),
            },
        ),
        // non-contiguous reuse of parallel group name
        (
            format!(
                "{head}[[step]]\nid = \"a\"\nrun = \"exit 0\"\nparallel = \"audit\"\n\n\
                 [[step]]\nid = \"mid\"\nrun = \"exit 0\"\n\n\
                 [[step]]\nid = \"b\"\nrun = \"exit 0\"\nparallel = \"audit\"\n"
            ),
            SpecError::BadParallel {
                step: s("b"),
                group: s("audit"),
                reason: s("group steps must be contiguous"),
            },
        ),
    ];
    for (toml, want) in cases {
        let got = parse(&toml, &roles()).expect_err(&toml);
        match (&got, &want) {
            (SpecError::Toml(_), SpecError::Toml(_)) => {}
            _ => assert_eq!(got, want, "{toml}"),
        }
    }
}

#[test]
fn parses_contiguous_parallel_group_join_and_model() {
    let toml = r#"
name = "par"
[[step]]
id = "a"
agent = "claude"
model = "opus"
parallel = "audit"
join = "all_ok"
verdict = true

[[step]]
id = "b"
agent = "codex"
model = "gpt-5.4"
parallel = "audit"
join = "all_ok"
verdict = true

[[step]]
id = "fix"
agent = "claude"
"#;
    let p = parse(toml, &roles()).expect("valid parallel pipeline");
    assert_eq!(p.steps[0].parallel.as_deref(), Some("audit"));
    assert_eq!(
        p.steps[0].join,
        protoagent_core::pipeline::JoinPolicy::AllOk
    );
    assert_eq!(p.steps[0].model.as_deref(), Some("opus"));
    assert_eq!(p.steps[1].parallel.as_deref(), Some("audit"));
    assert_eq!(p.steps[1].model.as_deref(), Some("gpt-5.4"));
    assert_eq!(p.steps[2].parallel, None);
    assert_eq!(
        p.steps[2].join,
        protoagent_core::pipeline::JoinPolicy::Collect
    );
}

#[test]
fn max_usd_is_optional_and_positive() {
    let t = |v: &str| {
        parse(
            &format!("name = \"x\"\n{v}\n[[step]]\nid = \"a\"\nrun = \"true\"\n"),
            &[],
        )
    };
    let none = t("").expect("no limit");
    assert_eq!(none.max_usd, None);
    let json = serde_json::to_string(&none).expect("json");
    assert!(!json.contains("max_usd"), "{json}");
    assert_eq!(t("max_usd = 2.5").expect("float").max_usd, Some(2.5));
    assert_eq!(t("max_usd = 5").expect("integer").max_usd, Some(5.0));
    for bad in ["0", "-1.0", "nan", "inf", "\"5\""] {
        assert!(
            matches!(t(&format!("max_usd = {bad}")), Err(SpecError::BadMaxUsd(_))),
            "{bad}"
        );
    }
}

#[test]
fn cacheable_is_opt_in_and_absent_from_json_by_default() {
    let toml = "name = \"p\"\n[[step]]\nid = \"a\"\nrun = \"x\"\ncacheable = true\n\
                [[step]]\nid = \"b\"\nrun = \"y\"\n";
    let p = parse(toml, &[]).expect("parse");
    assert!(p.steps[0].cacheable && !p.steps[1].cacheable);
    let v = serde_json::to_value(&p).expect("json");
    assert_eq!(v["step"][0]["cacheable"], true);
    assert!(v["step"][1].get("cacheable").is_none());
}
