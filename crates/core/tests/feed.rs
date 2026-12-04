//! The feed folds recorded stream-json (`fixtures/feed.jsonl`: three real headless Claude
//! sessions, trimmed: an allowed Write and Bash, a refused Write, a question cancelled by an
//! interrupt) into the items a UI shows.

use protoagent_core::feed::{Feed, Item, PermissionState};

fn shape(item: &Item) -> String {
    match item {
        Item::User { .. } => "user".into(),
        Item::Text { .. } => "text".into(),
        Item::Thinking { .. } => "thinking".into(),
        Item::Tool {
            name,
            result,
            is_error,
            ..
        } => {
            format!(
                "{name}:{}",
                match (result, is_error) {
                    (None, _) => "running",
                    (Some(_), true) => "error",
                    (Some(_), false) => "ok",
                }
            )
        }
        Item::Permission {
            tool_name, state, ..
        } => format!("ask {tool_name}:{state:?}"),
        Item::TurnEnd { error, .. } => format!("end:{}", error.as_deref().unwrap_or("ok")),
        Item::Unknown(_) => "unknown".into(),
    }
}

#[test]
fn recorded_sessions_fold_into_items() {
    let feed = Feed::from_lines(include_str!("fixtures/feed.jsonl").lines());
    let got: Vec<String> = feed.items.iter().map(shape).collect();
    let want = [
        "user",
        "Write:ok",
        "ask Write:Resolved",
        "text",
        "end:ok",
        "user",
        "Bash:ok",
        "ask Bash:Resolved",
        "text",
        "end:ok",
        // the second and third session ran without --replay-user-messages
        "Write:error",
        "ask Write:Resolved",
        "text",
        "end:ok",
        "user",
        "end:error_during_execution",
        "Write:error",
        "ask Write:Cancelled",
        "user",
        "end:error_during_execution",
    ];
    assert_eq!(got, want);
    let Item::Tool { input, result, .. } = &feed.items[6] else {
        panic!()
    };
    assert!(input["command"].as_str().unwrap().starts_with("rm "));
    assert!(result.as_deref().unwrap().contains("raw.jsonl"));
}

/// Live, the same lines arrive one by one: a call runs and its question waits until the
/// result comes.
#[test]
fn a_call_runs_and_waits_until_its_result() {
    let lines: Vec<&str> = include_str!("fixtures/feed.jsonl").lines().collect();
    let feed = Feed::from_lines(lines[..4].iter().copied());
    let got: Vec<String> = feed.items.iter().map(shape).collect();
    assert_eq!(got, ["user", "Write:running", "ask Write:Pending"]);
    let Item::Permission {
        suggestions, state, ..
    } = &feed.items[2]
    else {
        panic!()
    };
    assert_eq!(*state, PermissionState::Pending);
    assert_eq!(suggestions[0]["mode"], "acceptEdits");
}

#[test]
fn noise_is_skipped_and_unknown_events_kept() {
    let feed = Feed::from_lines([
        "not json",
        r#"{"type":"system","subtype":"init"}"#,
        r#"{"type":"stream_event","event":{}}"#,
        r#"{"type":"brand_new","x":1}"#,
    ]);
    assert_eq!(
        feed.items,
        [Item::Unknown(r#"{"type":"brand_new","x":1}"#.into())]
    );
}
