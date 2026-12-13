//! Agent hooks as [`Event`]s. The CLI forwards a hook's JSON untouched (`Request::Hook`); its
//! meaning is decided here, in one place.

use crate::turn::{Asker, Event};
use serde_json::Value;

/// The event a Claude Code hook reports, or `None` for one that says nothing about the turn.
pub fn claude(raw: &str) -> Option<Event> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Some(match v["hook_event_name"].as_str()? {
        "Notification" => Event::Prompt(asker(&v), text("message")),
        "PermissionRequest" => Event::Prompt(
            asker(&v),
            format!("Claude needs your permission to use {}", text("tool_name")),
        ),
        "PermissionDenied" => Event::Denied(asker(&v)),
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
}
