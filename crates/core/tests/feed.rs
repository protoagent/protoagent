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
        Item::Plan { .. } => "plan".into(),
        Item::Elicitation { .. } => "elicitation".into(),
        Item::AuthRequired { .. } => "auth_required".into(),
        Item::TurnEnd { error, .. } => format!("end:{}", error.as_deref().unwrap_or("ok")),
        Item::Notice { text } => format!("notice:{text}"),
        Item::Ext {
            namespace, kind, ..
        } => format!("ext:{namespace}:{kind}"),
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
        r#"{"type":"tool_progress","tool_use_id":"toolu_1-heartbeat-0","tool_name":"Bash"}"#,
        r#"{"type":"brand_new","x":1}"#,
    ]);
    assert_eq!(
        feed.items,
        [Item::Unknown(r#"{"type":"brand_new","x":1}"#.into())]
    );
}

/// The header's facts: model and mode from `init`, context from the turn's last model call.
#[test]
fn init_and_result_give_model_mode_and_context() {
    let feed = Feed::from_lines([
        r#"{"type":"system","subtype":"init","model":"claude-haiku-5-5","permissionMode":"default"}"#,
        r#"{"type":"result","subtype":"success","total_cost_usd":0.01,"usage":{"input_tokens":9,"iterations":[{"input_tokens":1,"cache_read_input_tokens":100,"cache_creation_input_tokens":20},{"input_tokens":2,"cache_read_input_tokens":300,"cache_creation_input_tokens":5}]},"modelUsage":{"claude-haiku-5-5":{"contextWindow":200000}}}"#,
    ]);
    assert_eq!(feed.model, "claude-haiku-5-5");
    assert_eq!(feed.permission_mode, "default");
    assert_eq!((feed.context, feed.context_window), (307, 200000));
}

/// Text deltas build the reply being written; its whole message replaces them, and a
/// subagent's deltas are not the session's reply.
#[test]
fn deltas_show_the_reply_until_it_arrives() {
    let delta = |text: &str, parent: &str| {
        format!(
            r#"{{"type":"stream_event","parent_tool_use_id":{parent},"event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}}}"#
        )
    };
    let mut feed = Feed::default();
    feed.apply(
        r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}}"#,
    );
    feed.apply(&delta(r"1\n", "null"));
    feed.apply(&delta("2", "null"));
    feed.apply(&delta("sub", r#""t1""#));
    assert_eq!(feed.partial, "1\n2");
    feed.apply(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"1\n2\n3"}]}}"#);
    assert!(feed.partial.is_empty());
    assert!(matches!(&feed.items[..], [Item::Text { .. }]));
}

/// A snapshot line makes a fresh stream equal to the one it came from, the unended line
/// included, so live output after it continues where the snapshot stopped.
#[test]
fn a_snapshot_carries_the_feed_and_the_unended_line() {
    let log = include_str!("fixtures/feed.jsonl");
    let (head, tail) = log.split_at(log.len() - 40);
    let mut daemon = protoagent_core::feed::Stream::default();
    daemon.push(head.as_bytes());
    let mut client = protoagent_core::feed::Stream::default();
    assert!(client.push(&daemon.snapshot()));
    client.push(tail.as_bytes());
    daemon.push(tail.as_bytes());
    assert_eq!(client.feed, daemon.feed);
    assert_eq!(client.feed, Feed::from_lines(log.lines()));
}
