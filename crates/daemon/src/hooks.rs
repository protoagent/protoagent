//! Agent hooks as [`Event`]s. The CLI forwards a hook's JSON untouched (`Request::Hook`);
//! parsing, allowlisting, and secret redaction live in
//! [`protoagent_core::backend::hooks`], and this module maps those signals into [`Event`]s.

use crate::turn::{Asker, Event};
use protoagent_core::backend::hooks::{
    self, HookAsker, HookSignal, ParsedHook, CLAUDE_HOOKS, CODEX_HOOKS,
};
use protoagent_core::backend::HookAdapter;
use serde_json::Value;

/// Maximum UTF-8 characters returned by [`redact_for_log`].
const MAX_LOG_CHARS: usize = 512;

/// Parses a hook payload once into `(session_id, event)` across all registered adapters.
pub fn parse_hook(raw: &str) -> (Option<String>, Option<Event>) {
    parse_hook_for(None, raw)
}

/// Parses a hook payload using an optional live session profile hint into `(session_id, event)`.
pub fn parse_hook_for(profile_name: Option<&str>, raw: &str) -> (Option<String>, Option<Event>) {
    match parse_hook_details(profile_name, raw) {
        Some((sid, ev, _, _)) => (sid, ev),
        None => (None, None),
    }
}

/// Parses a hook payload into `(session_id, event, source, event_name)`.
pub fn parse_hook_details(
    profile_name: Option<&str>,
    raw: &str,
) -> Option<(Option<String>, Option<Event>, &'static str, String)> {
    let parsed = hooks::parse_hook_payload(profile_name, raw)?;
    let ev = parsed.signal.map(signal_to_event);
    Some((parsed.session_id, ev, parsed.source, parsed.event_name))
}

/// The event an agent hook reports across all registered adapters, or `None` when ignored.
pub fn parse(raw: &str) -> Option<Event> {
    parse_hook(raw).1
}

/// The main agent's conversation id from a hook payload across all registered adapters.
pub fn session_id(raw: &str) -> Option<String> {
    parse_hook(raw).0
}

/// The event a Codex CLI hook payload reports (14-event TOML engine or legacy `notify`).
pub fn codex(raw: &str) -> Option<Event> {
    parse_with(&CODEX_HOOKS, raw)?.signal.map(signal_to_event)
}

/// The Codex conversation id from a 14-event TOML hook or legacy `notify` payload.
pub fn codex_session_id(raw: &str) -> Option<String> {
    parse_with(&CODEX_HOOKS, raw)?.session_id
}

/// The event a Claude Code hook reports, or `None` for one that says nothing about the turn.
pub fn claude(raw: &str) -> Option<Event> {
    parse_with(&CLAUDE_HOOKS, raw)?.signal.map(signal_to_event)
}

/// The main agent's conversation id, from the hooks only its own turn fires (`UserPromptSubmit`,
/// `Stop`). Claude moves to a new transcript on `/clear` and keeps sending its id here.
pub fn claude_session_id(raw: &str) -> Option<String> {
    let parsed = parse_with(&CLAUDE_HOOKS, raw)?;
    if !matches!(parsed.event_name.as_str(), "UserPromptSubmit" | "Stop") {
        return None;
    }
    parsed.session_id
}

/// Redacts secrets from `raw` and truncates cleanly on a UTF-8 boundary for daemon debug logs.
pub fn redact_for_log(raw: &str) -> String {
    let redacted = hooks::redact_hook_json(raw);
    let mut chars = redacted.chars();
    let head: String = chars.by_ref().take(MAX_LOG_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn parse_with(adapter: &dyn HookAdapter, raw: &str) -> Option<ParsedHook> {
    let v: Value = serde_json::from_str(raw).ok()?;
    if !v.is_object() {
        return None;
    }
    adapter.parse_payload(&v)
}

fn signal_to_event(sig: HookSignal) -> Event {
    match sig {
        HookSignal::Prompt { asker, message } => Event::Prompt(asker_to_turn(asker), message),
        HookSignal::Denied { asker } => Event::Denied(asker_to_turn(asker)),
        HookSignal::AgentDone { agent_id } => Event::AgentDone(agent_id),
        HookSignal::TurnEnd { message } => Event::TurnEnd(message),
        HookSignal::Submit => Event::Submit,
    }
}

fn asker_to_turn(asker: HookAsker) -> Asker {
    match asker {
        HookAsker::Main => Asker::Main,
        HookAsker::Agent(id) => Asker::Agent(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn::Turn;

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
        assert_eq!(parse(raw), Some(Event::TurnEnd(String::new())));
        assert_eq!(session_id(raw).as_deref(), Some("th-123"));
        let raw_q = r#"{"type":"agent-turn-complete","thread-id":"th-123","turn-id":"t2","cwd":"/p","last-assistant-message":"Merge it?"}"#;
        assert_eq!(parse(raw_q), Some(Event::TurnEnd("Merge it?".into())));
        assert_eq!(parse(r#"{"type":"other"}"#), None);
        assert_eq!(session_id(r#"{"type":"other","thread-id":"th-123"}"#), None);
    }

    #[test]
    fn parse_hook_extracts_session_id_and_event_in_one_pass() {
        let stop =
            r#"{"hook_event_name":"Stop","session_id":"s-1","last_assistant_message":"done"}"#;
        assert_eq!(
            parse_hook(stop),
            (Some("s-1".into()), Some(Event::TurnEnd(String::new())))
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
            (Some("th-9".into()), Some(Event::TurnEnd(String::new())))
        );
        assert_eq!(parse_hook("not json"), (None, None));
    }

    #[test]
    fn claude_session_id_stays_scoped_to_submit_and_stop() {
        assert_eq!(
            claude_session_id(r#"{"hook_event_name":"Stop","session_id":"s-1"}"#).as_deref(),
            Some("s-1")
        );
        assert_eq!(
            claude_session_id(r#"{"hook_event_name":"UserPromptSubmit","session_id":"s-2"}"#)
                .as_deref(),
            Some("s-2")
        );
        assert_eq!(
            claude_session_id(r#"{"hook_event_name":"StopFailure","session_id":"s-3"}"#),
            None
        );
        assert_eq!(
            claude_session_id(r#"{"hook_event_name":"Notification","session_id":"s-4"}"#),
            None
        );
    }

    #[test]
    fn parse_hook_for_routes_all_six_new_agents_and_skips_cline() {
        let gemini = parse_hook_details(
            Some("gemini"),
            r#"{"hook_event_name":"AfterAgent","session_id":"g-1","prompt_response":"Done."}"#,
        )
        .expect("gemini AfterAgent");
        assert_eq!(gemini.2, "gemini");
        assert_eq!(gemini.3, "AfterAgent");
        assert_eq!(gemini.0.as_deref(), Some("g-1"));
        assert_eq!(gemini.1, Some(Event::TurnEnd(String::new())));

        let qwen = parse_hook_details(
            Some("qwen"),
            r#"{"hook_event_name":"PermissionRequest","agent_id":"qa-1","tool_name":"Shell","session_id":"child"}"#,
        )
        .expect("qwen perm");
        assert_eq!(qwen.2, "qwen");
        assert_eq!(qwen.0, None);
        assert_eq!(
            qwen.1,
            Some(Event::Prompt(
                Asker::Agent("qa-1".into()),
                "Qwen needs your permission to use Shell".into()
            ))
        );

        let kimi = parse_hook_details(
            None,
            r#"{"hook_event_name":"PermissionResult","agent_name":"reviewer","decision":"deny"}"#,
        )
        .expect("kimi deny");
        assert_eq!(kimi.2, "kimi");
        assert_eq!(kimi.1, Some(Event::Denied(Asker::Agent("reviewer".into()))));

        let cursor = parse_hook_details(
            Some("cursor"),
            r#"{"hook_event_name":"subagentStop","subagent_id":"cs-1","conversation_id":"child"}"#,
        )
        .expect("cursor subagentStop");
        assert_eq!(cursor.2, "cursor");
        assert_eq!(cursor.0, None);
        assert_eq!(cursor.1, Some(Event::AgentDone("cs-1".into())));

        let vibe = parse_hook_details(
            Some("vibe"),
            r#"{"hook_event_name":"notification","notification_type":"approval_requested","parent_session_id":"root","agent_name":"child-v"}"#,
        )
        .expect("vibe approval");
        assert_eq!(vibe.2, "vibe");
        assert_eq!(
            vibe.1,
            Some(Event::Prompt(
                Asker::Agent("child-v".into()),
                "Vibe needs approval".into()
            ))
        );

        let codex_ev =
            codex(r#"{"hook_event_name":"interrupt","thread_id":"cx-1","reason":"cancelled"}"#);
        assert_eq!(codex_ev, Some(Event::TurnEnd(String::new())));
        assert_eq!(
            codex_session_id(r#"{"hook_event_name":"interrupt","thread_id":"cx-1"}"#).as_deref(),
            Some("cx-1")
        );

        // Cline is intentionally skipped.
        assert!(parse_hook_details(
            Some("cline"),
            r#"{"clineVersion":"3.0.77","hookName":"PreToolUse","taskId":"t1"}"#,
        )
        .is_none());
    }

    #[test]
    fn turn_apply_burst_ordering_across_new_agent_hooks() {
        // Gemini: BeforeAgent -> Notification (Main) -> AfterAgent clears wait and idles.
        let mut t = Turn::default();
        t.apply(&Event::Start { idle: true }, "t0");
        let (_, e1) = parse_hook_for(
            Some("gemini"),
            r#"{"hook_event_name":"BeforeAgent","session_id":"g-1"}"#,
        );
        t.apply(&e1.unwrap(), "t1");
        assert!(!t.idle() && !t.waiting());
        let (_, e2) = parse_hook_for(
            Some("gemini"),
            r#"{"hook_event_name":"Notification","message":"Approve?"}"#,
        );
        t.apply(&e2.unwrap(), "t2");
        assert!(t.waiting());
        let (_, e3) = parse_hook_for(
            Some("gemini"),
            r#"{"hook_event_name":"AfterAgent","prompt_response":"Done."}"#,
        );
        t.apply(&e3.unwrap(), "t3");
        assert!(t.idle() && !t.waiting());

        // Qwen: subagent PermissionRequest survives main Stop until SubagentStop.
        let mut q = Turn::default();
        q.apply(&Event::Start { idle: false }, "t0");
        q.apply(
            &parse_hook_for(
                Some("qwen"),
                r#"{"hook_event_name":"PermissionRequest","agent_id":"a1","tool_name":"Bash"}"#,
            )
            .1
            .unwrap(),
            "t1",
        );
        q.apply(
            &parse_hook_for(
                Some("qwen"),
                r#"{"hook_event_name":"Stop","last_assistant_message":"Waiting."}"#,
            )
            .1
            .unwrap(),
            "t2",
        );
        assert!(q.idle() && q.waiting());
        q.apply(
            &parse_hook_for(
                Some("qwen"),
                r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#,
            )
            .1
            .unwrap(),
            "t3",
        );
        assert!(q.idle() && !q.waiting());

        // Kimi: agent_name prompt cleared by PermissionResult deny.
        let mut k = Turn::default();
        k.apply(&Event::Start { idle: false }, "t0");
        k.apply(
            &parse_hook_for(
                Some("kimi"),
                r#"{"hook_event_name":"PermissionRequest","agent_name":"rev","tool_name":"Edit"}"#,
            )
            .1
            .unwrap(),
            "t1",
        );
        assert!(k.waiting());
        k.apply(
            &parse_hook_for(
                Some("kimi"),
                r#"{"hook_event_name":"PermissionResult","agent_name":"rev","decision":"deny"}"#,
            )
            .1
            .unwrap(),
            "t2",
        );
        assert!(!k.waiting());

        // Cursor: beforeSubmitPrompt -> stop.
        let mut c = Turn::default();
        c.apply(&Event::Start { idle: true }, "t0");
        c.apply(
            &parse_hook_for(
                Some("cursor"),
                r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c-1"}"#,
            )
            .1
            .unwrap(),
            "t1",
        );
        assert!(!c.idle());
        c.apply(
            &parse_hook_for(
                Some("cursor"),
                r#"{"hook_event_name":"stop","last_assistant_message":"Ok."}"#,
            )
            .1
            .unwrap(),
            "t2",
        );
        assert!(c.idle());

        // Vibe: child approval outlives root post_agent until child post_agent.
        let mut v = Turn::default();
        v.apply(&Event::Start { idle: false }, "t0");
        v.apply(
            &parse_hook_for(
                Some("vibe"),
                r#"{"hook_event_name":"notification","notification_type":"approval_requested","parent_session_id":"r1","agent_name":"sub-v"}"#,
            )
            .1
            .unwrap(),
            "t1",
        );
        v.apply(
            &parse_hook_for(
                Some("vibe"),
                r#"{"hook_event_name":"post_agent","session_id":"r1","response":"Root done."}"#,
            )
            .1
            .unwrap(),
            "t2",
        );
        assert!(v.idle() && v.waiting());
        v.apply(
            &parse_hook_for(
                Some("vibe"),
                r#"{"hook_event_name":"post_agent","parent_session_id":"r1","agent_name":"sub-v"}"#,
            )
            .1
            .unwrap(),
            "t3",
        );
        assert!(v.idle() && !v.waiting());

        // Codex 14-event: permissionRequest -> interrupt.
        let mut x = Turn::default();
        x.apply(&Event::Start { idle: false }, "t0");
        x.apply(
            &parse_hook_for(
                Some("codex"),
                r#"{"hook_event_name":"permissionRequest","tool_name":"shell"}"#,
            )
            .1
            .unwrap(),
            "t1",
        );
        assert!(x.waiting());
        x.apply(
            &parse_hook_for(
                Some("codex"),
                r#"{"hook_event_name":"interrupt","thread_id":"cx-9","reason":"stopped"}"#,
            )
            .1
            .unwrap(),
            "t2",
        );
        assert!(x.idle() && !x.waiting());
    }

    #[test]
    fn redact_for_log_and_parsed_events_never_leak_secrets() {
        let raw = r#"{"hook_event_name":"Notification","message":"Authorization: Bearer topsecret123","api_key":"sk-live-secret999"}"#;
        let logged = redact_for_log(raw);
        assert!(logged.contains("[REDACTED]"), "{logged}");
        assert!(!logged.contains("topsecret123"), "{logged}");
        assert!(!logged.contains("sk-live-secret999"), "{logged}");

        let (_, ev) = parse_hook_for(Some("gemini"), raw);
        let dbg = format!("{ev:?}");
        assert!(dbg.contains("[REDACTED]"), "{dbg}");
        assert!(!dbg.contains("topsecret123"), "{dbg}");
        assert!(!dbg.contains("sk-live-secret999"), "{dbg}");

        // Truncates long redacted output without panicking.
        let long = serde_json::json!({
            "hook_event_name": "Notification",
            "message": "é".repeat(600),
        })
        .to_string();
        let out = redact_for_log(&long);
        assert!(out.ends_with("..."));
        assert!(out.chars().count() <= MAX_LOG_CHARS + 3);
    }

    #[test]
    fn child_events_never_idle_main_or_wipe_main_waits() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "qwen",
                r#"{"hook_event_name":"StopFailure","agent_id":"sub-q","session_id":"child-q"}"#,
                "sub-q",
            ),
            (
                "cursor",
                r#"{"hook_event_name":"stop","subagent_id":"sub-c","parent_conversation_id":"root-c"}"#,
                "sub-c",
            ),
            (
                "codex",
                r#"{"hookEventName":"stop","threadId":"root-x","childThreadId":"sub-x"}"#,
                "sub-x",
            ),
            (
                "codex",
                r#"{"hookEventName":"interrupt","threadId":"root-x","subagent_id":"sub-x2"}"#,
                "sub-x2",
            ),
            (
                "kimi",
                r#"{"hook_event_name":"StopFailure","agent_name":"sub-k"}"#,
                "sub-k",
            ),
            (
                "claude",
                r#"{"hook_event_name":"StopFailure","agent_id":"sub-cl"}"#,
                "sub-cl",
            ),
        ];

        for (profile, child_end, sub_id) in cases {
            let mut t = Turn::default();
            t.apply(&Event::Start { idle: false }, "t0");
            t.apply(&Event::Prompt(Asker::Main, "Main asks?".into()), "t1");
            t.apply(
                &Event::Prompt(Asker::Agent((*sub_id).into()), "Sub asks?".into()),
                "t2",
            );
            let (sid, ev) = parse_hook_for(Some(profile), child_end);
            assert_eq!(sid, None, "{profile} child end leaked sid");
            t.apply(&ev.expect("child end event"), "t3");
            assert!(
                !t.idle() && t.turn_seq() == 0,
                "{profile} child end idled main"
            );
            assert!(t.waiting(), "{profile} child end wiped main wait");
            assert_eq!(t.message(), "Main asks?");
        }

        // Child submit events emit no signal and never clear main waits.
        for (profile, child_submit) in [
            (
                "qwen",
                r#"{"hook_event_name":"UserPromptSubmit","agent_id":"sub-q","session_id":"child"}"#,
            ),
            (
                "cursor",
                r#"{"hook_event_name":"beforeSubmitPrompt","parent_conversation_id":"root","conversation_id":"child"}"#,
            ),
            (
                "codex",
                r#"{"hookEventName":"userPromptSubmit","threadId":"root","subagent_id":"sub-x"}"#,
            ),
            (
                "kimi",
                r#"{"hook_event_name":"TurnStarted","agent_name":"sub-k"}"#,
            ),
            (
                "kimi",
                r#"{"hook_event_name":"UserPromptSubmit","agent_name":"sub-k"}"#,
            ),
            (
                "claude",
                r#"{"hook_event_name":"UserPromptSubmit","agent_id":"sub-cl"}"#,
            ),
        ] {
            let (sid, ev) = parse_hook_for(Some(profile), child_submit);
            assert_eq!(sid, None, "{profile} child submit leaked sid");
            assert_eq!(ev, None, "{profile} child submit emitted {ev:?}");
        }
    }

    #[test]
    fn vibe_turn_end_counts_once_and_qwen_notifications_filter_noise() {
        let mut v = Turn::default();
        v.apply(&Event::Start { idle: false }, "t0");
        let (_, e1) = parse_hook_for(
            Some("vibe"),
            r#"{"hook_event_name":"post_agent","session_id":"v1","last_assistant_message":"Merge it now?"}"#,
        );
        v.apply(&e1.unwrap(), "t1");
        assert!(v.idle() && v.waiting() && v.turn_seq() == 1);
        assert_eq!(v.message(), "Merge it now?");

        // Follow-up notification turn_completed must not increment turn_seq or drop the question.
        let (_, e2) = parse_hook_for(
            Some("vibe"),
            r#"{"hook_event_name":"notification","notification_type":"turn_completed"}"#,
        );
        assert_eq!(e2, None);
        assert!(v.idle() && v.waiting() && v.turn_seq() == 1);
        assert_eq!(v.message(), "Merge it now?");

        // Qwen idle_prompt / auth_success never mark waiting (busy or idle).
        let mut q = Turn::default();
        q.apply(&Event::Start { idle: false }, "t0");
        for noise in ["idle_prompt", "auth_success"] {
            let raw = format!(
                r#"{{"hook_event_name":"Notification","notification_type":"{noise}","message":"n"}}"#
            );
            assert_eq!(parse_hook_for(Some("qwen"), &raw).1, None);
            assert!(!q.waiting());
        }
        q.apply(&Event::TurnEnd("Done.".into()), "t1");
        for noise in ["idle_prompt", "auth_success"] {
            let raw = format!(
                r#"{{"hook_event_name":"Notification","notification_type":"{noise}","message":"n"}}"#
            );
            assert_eq!(parse_hook_for(Some("qwen"), &raw).1, None);
            assert!(q.idle() && !q.waiting());
        }
    }

    #[test]
    fn profile_hint_isolation_cline_skip_and_my_codex_workspace_roots() {
        assert_eq!(
            parse_hook_details(
                Some("claude"),
                r#"{"hook_event_name":"AfterAgent","session_id":"nested-gem","prompt_response":"Done."}"#,
            ),
            None
        );
        assert_eq!(
            parse_hook_details(
                Some("cline"),
                r#"{"hook_event_name":"Stop","session_id":"leak","last_assistant_message":"x"}"#,
            ),
            None
        );
        let custom_codex = parse_hook_details(
            Some("my-codex"),
            r#"{"hook_event_name":"stop","thread_id":"cx-roots","workspace_roots":["/repo"],"last_assistant_message":"Done."}"#,
        )
        .expect("my-codex stop with workspace_roots");
        assert_eq!(custom_codex.2, "codex");
        assert_eq!(custom_codex.0.as_deref(), Some("cx-roots"));
        assert_eq!(custom_codex.1, Some(Event::TurnEnd(String::new())));
    }

    #[test]
    fn claude_stop_closing_questions_stay_waiting_and_keep_basic_prose() {
        for reply in [
            "Should I add the --password flag?",
            "Should I rename --token option?",
            "Keep `max_tokens=4096`?",
            "Which token: staging?",
            "Do you want Authorization: Bearer on all routes?",
            "Should I go with the basic approach?",
        ] {
            let mut t = Turn::default();
            t.apply(&Event::Start { idle: false }, "t0");
            let raw = serde_json::json!({
                "hook_event_name": "Stop",
                "session_id": "s-q",
                "last_assistant_message": reply,
            })
            .to_string();
            let (_, ev) = parse_hook_for(Some("claude"), &raw);
            t.apply(&ev.expect("Stop event"), "t1");
            assert!(
                t.idle() && t.waiting(),
                "expected waiting=true for {reply:?}, msg={:?}",
                t.message()
            );
            if reply == "Should I go with the basic approach?" {
                assert_eq!(t.message(), reply);
            }
        }
    }

    #[test]
    fn turn_messages_and_logs_redact_embedded_json_urls_curl_flags_and_arrays() {
        let probes = [
            (r#"{"Cookie":"s=cooksec1"}"#, "cooksec1"),
            (r#"{"Authorization":"Digest digsec2"}"#, "digsec2"),
            ("postgres://u:pgsec3@host", "pgsec3"),
            ("curl -u user:curlsec4", "curlsec4"),
            ("--authorization authsec5", "authsec5"),
            ("--oauth oauthsec6", "oauthsec6"),
            ("--auth-header hdrsec7", "hdrsec7"),
            ("COOKIE=cooksec8", "cooksec8"),
            ("BEARER=bearsec9", "bearsec9"),
        ];
        for (msg, leak) in probes {
            let raw = serde_json::json!({
                "hook_event_name": "Notification",
                "message": msg,
            })
            .to_string();
            let mut t = Turn::default();
            t.apply(&Event::Start { idle: false }, "t0");
            let (_, ev) = parse_hook_for(Some("claude"), &raw);
            t.apply(&ev.expect("Notification event"), "t1");
            assert!(
                !t.message().contains(leak),
                "turn msg leaked {leak} in {:?}",
                t.message()
            );
            let logged = redact_for_log(&raw);
            assert!(!logged.contains(leak), "log leaked {leak} in {logged}");
        }

        let arr_raw = r#"{"hook_event_name":"PreToolUse","args":["--token","arrtok123","--auth-type","openai"]}"#;
        let arr_log = redact_for_log(arr_raw);
        assert!(!arr_log.contains("arrtok123"), "{arr_log}");
        assert!(arr_log.contains("openai"), "{arr_log}");
    }

    #[test]
    fn claude_stop_redacts_mid_value_punct_long_markdown_json_brackets_arrows_and_urls() {
        // Multi-line non-question TurnEnd replies drop completely so secrets never reach Turn or [turn] logs.
        for (reply, leak) in [
            ("tokens:\n  - MLSEC1", "MLSEC1"),
            ("password: |\n  MLSEC2", "MLSEC2"),
            ("token:\n  value: MLSEC3", "MLSEC3"),
            ("secrets: [\n  \"MLSEC4\"\n]", "MLSEC4"),
            ("secret = \"\"\"\nMLSEC5\n\"\"\"", "MLSEC5"),
            ("--token \\\n  MLSEC6", "MLSEC6"),
        ] {
            let raw = serde_json::json!({
                "hook_event_name": "Stop",
                "session_id": "s-ml",
                "last_assistant_message": reply,
            })
            .to_string();
            let mut t = Turn::default();
            t.apply(&Event::Start { idle: false }, "t0");
            let (_, ev) = parse_hook_for(Some("claude"), &raw);
            assert_eq!(ev, Some(Event::TurnEnd(String::new())), "reply={reply:?}");
            assert!(
                !format!("{ev:?}").contains(leak),
                "ev leaked {leak}: {ev:?}"
            );
            t.apply(&ev.expect("Stop event"), "t1");
            assert!(t.idle() && !t.waiting());
            let logged = redact_for_log(&raw);
            assert!(!logged.contains(leak), "log leaked {leak} in {logged}");
        }

        // Multi-line Stop ending on a closing question keeps only the closing question line.
        let ml_q_raw = serde_json::json!({
            "hook_event_name": "Stop",
            "session_id": "s-ml-q",
            "last_assistant_message": "tokens:\n  - MLSEC7\n\nShould I rotate?",
        })
        .to_string();
        let mut ml_t = Turn::default();
        ml_t.apply(&Event::Start { idle: false }, "t0");
        let (_, ml_ev) = parse_hook_for(Some("claude"), &ml_q_raw);
        assert_eq!(ml_ev, Some(Event::TurnEnd("Should I rotate?".into())));
        assert!(!format!("{ml_ev:?}").contains("MLSEC7"), "{ml_ev:?}");
        ml_t.apply(&ml_ev.expect("Stop question event"), "t1");
        assert!(ml_t.idle() && ml_t.waiting());
        assert_eq!(ml_t.message(), "Should I rotate?");

        // Single-line closing-question Stop and Prompt probes redact every secret before Turn/logs.
        let mut long_md = "- [x] item `{a}`\n".repeat(40);
        long_md.push_str(r#"{"name":"API_KEY","value":"LONGMDSECRET"}?"#);

        let probes = [
            ("DB_PASSWORD=ab?cdSECRET?", "cdSECRET"),
            ("password: ab)cdSECRET?", "cdSECRET"),
            ("--password ab`cdSECRET?", "cdSECRET"),
            ("PASSWORD=ab,cdSEC1?", "cdSEC1"),
            ("PASSWORD=$'SEC2'?", "SEC2"),
            ("password: !vault SEC3?", "SEC3"),
            ("https://SEC11:@api.stripe.com/v1?", "SEC11"),
            (r#"{"args":["curl","-u","SEC10:"]}?"#, "SEC10"),
            ("curl -u user:ab?cdSECRET?", "cdSECRET"),
            ("curl --user=SEC12:?", "SEC12"),
            ("curl -u user:ab,cdSEC13?", "cdSEC13"),
            ("curl -u user:$'SEC14'?", "SEC14"),
            (r#"secrets: ["ARRSECRET"]?"#, "ARRSECRET"),
            ("token => ARROWSECRET?", "ARROWSECRET"),
            ("https://URLSECRET@host?", "URLSECRET"),
            ("GITHUB_PAT=PATSECRET?", "PATSECRET"),
        ];
        for (reply, leak) in probes {
            let stop_raw = serde_json::json!({
                "hook_event_name": "Stop",
                "session_id": "s-r5",
                "last_assistant_message": reply,
            })
            .to_string();
            let mut t = Turn::default();
            t.apply(&Event::Start { idle: false }, "t0");
            let (_, ev) = parse_hook_for(Some("claude"), &stop_raw);
            assert!(
                !format!("{ev:?}").contains(leak),
                "Stop ev leaked {leak}: {ev:?}"
            );
            t.apply(&ev.expect("Stop event"), "t1");
            assert!(
                t.idle() && t.waiting(),
                "expected idle & waiting for {reply:?}"
            );
            assert!(
                !t.message().contains(leak),
                "Stop turn msg leaked {leak} in {:?}",
                t.message()
            );
            let logged = redact_for_log(&stop_raw);
            assert!(!logged.contains(leak), "Stop log leaked {leak} in {logged}");

            let note_raw = serde_json::json!({
                "hook_event_name": "Notification",
                "message": reply,
            })
            .to_string();
            let mut nt = Turn::default();
            nt.apply(&Event::Start { idle: false }, "t0");
            let (_, nev) = parse_hook_for(Some("claude"), &note_raw);
            assert!(
                !format!("{nev:?}").contains(leak),
                "Prompt ev leaked {leak}: {nev:?}"
            );
            nt.apply(&nev.expect("Notification event"), "t1");
            assert!(nt.waiting(), "expected waiting for Notification {reply:?}");
            assert!(
                !nt.message().contains(leak),
                "Prompt msg leaked {leak} in {:?}",
                nt.message()
            );
            let nlogged = redact_for_log(&note_raw);
            assert!(
                !nlogged.contains(leak),
                "Prompt log leaked {leak} in {nlogged}"
            );
        }

        // Long Markdown + embedded JSON closing question redacts without exhausting bracket budget.
        let md_raw = serde_json::json!({
            "hook_event_name": "Stop",
            "session_id": "s-md-r5",
            "last_assistant_message": long_md,
        })
        .to_string();
        let mut md_t = Turn::default();
        md_t.apply(&Event::Start { idle: false }, "t0");
        let (_, md_ev) = parse_hook_for(Some("claude"), &md_raw);
        assert!(!format!("{md_ev:?}").contains("LONGMDSECRET"), "{md_ev:?}");
        md_t.apply(&md_ev.expect("md Stop"), "t1");
        assert!(md_t.idle() && md_t.waiting());
        assert!(
            !md_t.message().contains("LONGMDSECRET"),
            "{:?}",
            md_t.message()
        );

        // Multi-line Prompt drops lines after line 1.
        let ml_note_raw = serde_json::json!({
            "hook_event_name": "Notification",
            "message": "Confirm?\npassword: |\n  PMSEC2",
        })
        .to_string();
        let (_, ml_nev) = parse_hook_for(Some("claude"), &ml_note_raw);
        assert_eq!(ml_nev, Some(Event::Prompt(Asker::Main, "Confirm?".into())));
        assert!(!format!("{ml_nev:?}").contains("PMSEC2"), "{ml_nev:?}");
    }
}
