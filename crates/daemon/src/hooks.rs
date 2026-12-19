//! Agent hooks as [`Event`]s. The CLI forwards a hook's JSON untouched (`Request::Hook`); its
//! meaning is decided here, in one place.

use crate::turn::{Asker, Event};
use serde_json::Value;

/// Parses a hook payload once into `(session_id, event)` (Claude Code or OpenAI Codex CLI).
pub fn parse_hook(raw: &str) -> (Option<String>, Option<Event>) {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return (None, None);
    };
    (
        claude_session_id_value(&v).or_else(|| codex_session_id_value(&v)),
        claude_value(&v).or_else(|| codex_value(&v)),
    )
}

/// The event an agent hook reports (Claude Code or OpenAI Codex CLI), or `None` for one that
/// says nothing about the turn.
pub fn parse(raw: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(raw).ok()?;
    claude_value(&v).or_else(|| codex_value(&v))
}

/// The main agent's conversation id from a hook payload (Claude Code or OpenAI Codex CLI).
pub fn session_id(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    claude_session_id_value(&v).or_else(|| codex_session_id_value(&v))
}

/// The event a Codex CLI `notify` payload reports (`type == "agent-turn-complete"`).
pub fn codex(raw: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(raw).ok()?;
    codex_value(&v)
}

/// The Codex conversation id (`thread-id`) from a `notify` payload.
pub fn codex_session_id(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    codex_session_id_value(&v)
}

fn codex_value(v: &Value) -> Option<Event> {
    match v["type"].as_str()? {
        "agent-turn-complete" => {
            let msg = v["last-assistant-message"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Some(Event::TurnEnd(msg))
        }
        _ => None,
    }
}

fn codex_session_id_value(v: &Value) -> Option<String> {
    if v["type"].as_str()? != "agent-turn-complete" {
        return None;
    }
    let sid = v["thread-id"].as_str()?;
    (!sid.is_empty()).then(|| sid.to_string())
}

/// The event a Claude Code hook reports, or `None` for one that says nothing about the turn.
pub fn claude(raw: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(raw).ok()?;
    claude_value(&v)
}

fn claude_value(v: &Value) -> Option<Event> {
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Some(match v["hook_event_name"].as_str()? {
        "Notification" => Event::Prompt(asker(v), text("message")),
        "PermissionRequest" => Event::Prompt(
            asker(v),
            format!("Claude needs your permission to use {}", text("tool_name")),
        ),
        "PermissionDenied" => Event::Denied(asker(v)),
        "SubagentStop" => Event::AgentDone(text("agent_id")),
        "Stop" => Event::TurnEnd(text("last_assistant_message")),
        "UserPromptSubmit" => Event::Submit,
        _ => return None,
    })
}

/// The main agent's conversation id, from the hooks only its own turn fires (`UserPromptSubmit`,
/// `Stop`). Claude moves to a new transcript on `/clear` and keeps sending its id here.
pub fn claude_session_id(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    claude_session_id_value(&v)
}

fn claude_session_id_value(v: &Value) -> Option<String> {
    if !matches!(v["hook_event_name"].as_str()?, "UserPromptSubmit" | "Stop") {
        return None;
    }
    let sid = v["session_id"].as_str()?;
    (!sid.is_empty()).then(|| sid.to_string())
}

/// Who a hook speaks for. `Notification` has no agent field: a subagent's prompt is told
/// apart by `PermissionRequest`'s `agent_id`; teammates and background agents by type.
fn asker(v: &Value) -> Asker {
    match v["agent_id"].as_str() {
        Some(id) if !id.is_empty() => Asker::Agent(id.to_string()),
        _ if matches!(
            v["notification_type"].as_str(),
            Some("worker_permission_prompt" | "agent_needs_input")
        ) =>
        {
            Asker::Agent(String::new())
        }
        _ => Asker::Main,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_hooks_become_events() {
        let ev = |s: &str| claude(s);
        assert_eq!(
            ev(
                r#"{"hook_event_name":"Notification","message":"m","notification_type":"permission_prompt"}"#
            ),
            Some(Event::Prompt(Asker::Main, "m".into()))
        );
        assert_eq!(
            ev(
                r#"{"hook_event_name":"Notification","message":"m","notification_type":"agent_needs_input"}"#
            ),
            Some(Event::Prompt(Asker::Agent(String::new()), "m".into()))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","agent_id":"a1"}"#),
            Some(Event::Prompt(
                Asker::Agent("a1".into()),
                "Claude needs your permission to use Bash".into()
            ))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"PermissionDenied","tool_name":"Bash"}"#),
            Some(Event::Denied(Asker::Main))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#),
            Some(Event::AgentDone("a1".into()))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"Stop","last_assistant_message":"Ok?"}"#),
            Some(Event::TurnEnd("Ok?".into()))
        );
        assert_eq!(
            ev(r#"{"hook_event_name":"UserPromptSubmit"}"#),
            Some(Event::Submit)
        );
        assert_eq!(ev(r#"{"hook_event_name":"PreToolUse"}"#), None);
        assert_eq!(ev("not json"), None);
    }

    #[test]
    fn codex_notify_hook_becomes_turn_end_and_session_id() {
        let raw = r#"{"type":"agent-turn-complete","thread-id":"th-123","turn-id":"t1","cwd":"/p","last-assistant-message":"Done."}"#;
        assert_eq!(parse(raw), Some(Event::TurnEnd("Done.".into())));
        assert_eq!(session_id(raw).as_deref(), Some("th-123"));
        assert_eq!(parse(r#"{"type":"other"}"#), None);
        assert_eq!(session_id(r#"{"type":"other","thread-id":"th-123"}"#), None);
    }

    #[test]
    fn parse_hook_extracts_session_id_and_event_in_one_pass() {
        let stop =
            r#"{"hook_event_name":"Stop","session_id":"s-1","last_assistant_message":"done"}"#;
        assert_eq!(
            parse_hook(stop),
            (Some("s-1".into()), Some(Event::TurnEnd("done".into())))
        );
        let submit = r#"{"hook_event_name":"UserPromptSubmit","session_id":"s-2"}"#;
        assert_eq!(
            parse_hook(submit),
            (Some("s-2".into()), Some(Event::Submit))
        );
        let note = r#"{"hook_event_name":"Notification","session_id":"s-3","message":"hi"}"#;
        assert_eq!(
            parse_hook(note),
            (None, Some(Event::Prompt(Asker::Main, "hi".into())))
        );
        let codex =
            r#"{"type":"agent-turn-complete","thread-id":"th-9","last-assistant-message":"ok"}"#;
        assert_eq!(
            parse_hook(codex),
            (Some("th-9".into()), Some(Event::TurnEnd("ok".into())))
        );
        assert_eq!(parse_hook("not json"), (None, None));
    }
}
