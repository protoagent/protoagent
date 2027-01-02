//! Backend facade for native ACP / unified headless RPC agent profiles.

use super::{format_default_cmd_suffix, AgentBackend, CliAdapter, HeadlessEvent, HeadlessProtocol};
use crate::agent::{AgentCaps, AgentKind};
use crate::feed::Feed;
use crate::pipeline::StepResult;
use crate::store::Assignment;
use serde_json::Value;

pub(super) static BACKEND: AcpBackend = AcpBackend;

pub(super) struct AcpBackend;

impl AgentBackend for AcpBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Acp
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Acp.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &AcpCli
    }

    fn headless(&self) -> Option<&'static dyn HeadlessProtocol> {
        Some(&AcpHeadless)
    }
}

struct AcpCli;

impl CliAdapter for AcpCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Acp, assignment, fresh, |flag, _| flag)
    }

    fn model_args(&self, model: &str) -> Vec<String> {
        vec!["--model".into(), model.to_string()]
    }

    fn validate_session_id(&self, session_id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !session_id.starts_with('-')
                && !session_id
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace()),
            "invalid ACP session id: {session_id:?}"
        );
        Ok(())
    }
}

struct AcpHeadless;

impl HeadlessProtocol for AcpHeadless {
    fn parse_event_value(&self, _v: &Value, _capture_init: bool) -> Option<HeadlessEvent> {
        None
    }

    fn apply_feed_line(&self, feed: &mut Feed, line: &str) {
        crate::feed::acp::apply(feed, line);
    }

    fn apply_feed_value(&self, _feed: &mut Feed, _ev: &Value, line: &str) {
        crate::feed::acp::apply(_feed, line);
    }

    fn parse_step_result(&self, line: &str) -> Option<StepResult> {
        super::parse_canonical_step_result(line)
    }

    fn user_message_with_images(&self, text: &str, images: &[(String, String)]) -> String {
        AgentKind::Acp.headless_user_message_with_images(text, images)
    }
}
