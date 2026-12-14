//! Hand PR context to the linked agent session: a job log, a thread, the unresolved
//! threads, a file to check.

use super::*;

impl App {
    pub(in crate::app) fn handle_pr_agent(&mut self, msg: PrViewerMsg) -> Task<Msg> {
        match msg {
            PrViewerMsg::SendJobLog(key, job_id) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let url = st.url.clone();
                let headless_kind = self.headless_kind(&session);
                let d = Daemon::for_node(&session.node);
                let sid = session.id.clone();
                perform(
                    move || send_specific_job_log(&d, &url, job_id, &sid, headless_kind),
                    move |r| Msg::Done(r, Some(session)),
                )
            }
            PrViewerMsg::SendThreadToAgent(key, thread_id) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let Some(th) = st
                    .overview
                    .as_ref()
                    .and_then(|o| o.threads.iter().find(|t| t.id == thread_id))
                else {
                    return Task::none();
                };
                let prompt = format_threads_for_agent(&st.url, &[th]);
                self.send_prompt_to_session(session, prompt, "sent review thread to agent")
            }
            PrViewerMsg::SendUnresolvedToAgent(key) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let threads: Vec<&PrThread> = st
                    .overview
                    .as_ref()
                    .map(|o| o.threads.iter().filter(|t| !t.is_resolved).collect())
                    .unwrap_or_default();
                if threads.is_empty() {
                    self.push_event("no unresolved review threads to send", None);
                    return Task::none();
                }
                let prompt = format_threads_for_agent(&st.url, &threads);
                let label = format!("sent {} unresolved thread(s) to agent", threads.len());
                self.send_prompt_to_session(session, prompt, &label)
            }
            PrViewerMsg::SendFileToAgent(key, path) => {
                let Some(st) = self.pr_viewer.open.get(&key) else {
                    return Task::none();
                };
                let Some(session) = st.session.clone() else {
                    self.push_event("no agent session linked to this PR", None);
                    return Task::none();
                };
                let prompt = format!(
                    "Please review and check `{path}` in {} for any bugs, edge cases, or missing tests.\n",
                    st.url
                );
                self.send_prompt_to_session(session, prompt, &format!("sent {path} to agent"))
            }
            _ => unreachable!("routed by handle_pr_viewer"),
        }
    }
}
