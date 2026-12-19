//! Generic/shell backend implementation (no conversation store, transcript, or headless protocol).

use super::{format_default_cmd_suffix, AgentBackend, CliAdapter};
use crate::agent::{AgentCaps, AgentKind};
use crate::store::Assignment;

pub(super) static BACKEND: GenericBackend = GenericBackend;

pub(super) struct GenericBackend;

impl AgentBackend for GenericBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Generic
    }

    fn caps(&self) -> &'static AgentCaps {
        AgentKind::Generic.caps()
    }

    fn cli(&self) -> &'static dyn CliAdapter {
        &GenericCli
    }
}

struct GenericCli;

impl CliAdapter for GenericCli {
    fn format_cmd_suffix(&self, assignment: &Assignment, fresh: bool) -> String {
        format_default_cmd_suffix(AgentKind::Generic, assignment, fresh, |flag, _| flag)
    }
}
