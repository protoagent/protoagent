//! Writes to GitHub from a PR tab: comments, reviews, thread replies and resolution, viewed
//! files, inline comments and the pending review batch, draft state, branch update, check
//! reruns; and their outcome.

use super::*;

impl App {
    pub(in crate::app) fn handle_pr_review(&mut self, msg: PrViewerMsg) -> Task<Msg> {
        match msg {
            PrViewerMsg::CommentDraft(key, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.comment_draft = text;
                }
            }
            PrViewerMsg::SubmitComment(key) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st.comment_draft.trim().to_string();
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if body.is_empty() || st.busy_action {
                    return Task::none();
                }
                st.comment_draft.clear();
                return self.run_pr_action(
                    key,
                    "comment posted",
                    PrAction::AddComment { pr_id, body },
                );
            }
            PrViewerMsg::ToggleReview(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.review_open = !st.review_open;
                }
            }
            PrViewerMsg::ReviewDraft(key, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.review_draft = text;
                }
            }
            PrViewerMsg::SubmitReview(key, event) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st.review_draft.trim().to_string();
                if event != "APPROVE" && body.is_empty() && st.pending_comments.is_empty() {
                    self.push_event("review summary or queued inline comment is required", None);
                    return Task::none();
                }
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if st.busy_action {
                    return Task::none();
                }
                let threads = std::mem::take(&mut st.pending_comments);
                st.review_draft.clear();
                st.review_open = false;
                let label = format!(
                    "review submitted ({})",
                    event.to_lowercase().replace('_', " ")
                );
                return self.run_pr_action(
                    key,
                    &label,
                    PrAction::SubmitReview {
                        pr_id,
                        event,
                        body,
                        threads,
                    },
                );
            }
            PrViewerMsg::ThreadDraft(key, thread_id, text) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.thread_drafts.insert(thread_id, text);
                }
            }
            PrViewerMsg::ReplyThread(key, thread_id) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let body = st
                    .thread_drafts
                    .get(&thread_id)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                if body.is_empty() || st.busy_action {
                    return Task::none();
                }
                st.thread_drafts.remove(&thread_id);
                return self.run_pr_action(
                    key,
                    "reply posted",
                    PrAction::ReplyThread { thread_id, body },
                );
            }
            PrViewerMsg::ToggleResolveThread(key, thread_id, resolved) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    if let Some(ov) = &mut st.overview {
                        if let Some(th) = ov.threads.iter_mut().find(|t| t.id == thread_id) {
                            th.is_resolved = resolved;
                        }
                    }
                }
                let label = if resolved {
                    "thread resolved"
                } else {
                    "thread unresolved"
                };
                return self.run_pr_action(
                    key,
                    label,
                    PrAction::ResolveThread {
                        thread_id,
                        resolved,
                    },
                );
            }
            PrViewerMsg::ToggleFileViewed(key, path, viewed) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let Some(ov) = &mut st.overview else {
                    return Task::none();
                };
                let pr_id = ov.id.clone();
                if let Some(f) = ov.files.iter_mut().find(|f| f.path == path) {
                    f.viewed = viewed;
                }
                let label = if viewed {
                    "file marked viewed"
                } else {
                    "file unmarked"
                };
                return self.run_pr_action(
                    key,
                    label,
                    PrAction::MarkFileViewed {
                        pr_id,
                        path,
                        viewed,
                    },
                );
            }
            PrViewerMsg::OpenInlineAt(key, line, side) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    let target = (line, side);
                    if st.inline_target.as_ref() == Some(&target) {
                        st.inline_target = None;
                    } else {
                        st.inline_target = Some(target);
                        st.inline_draft.clear();
                    }
                }
            }
            PrViewerMsg::CloseInline(key) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.inline_target = None;
                    st.inline_draft.clear();
                }
            }
            PrViewerMsg::InlineDraft(key, s) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.inline_draft = s;
                }
            }
            PrViewerMsg::QueueInlineComment(key) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let Some((line, side)) = st.inline_target.take() else {
                    return Task::none();
                };
                let Some(path) = st.selected_file.clone() else {
                    return Task::none();
                };
                let body = st.inline_draft.trim().to_string();
                st.inline_draft.clear();
                if body.is_empty() || line == 0 {
                    return Task::none();
                }
                st.pending_comments.push(PendingThread {
                    path,
                    line,
                    side,
                    body,
                });
                let n = st.pending_comments.len();
                self.push_event(&format!("added to pending review ({n} queued)"), None);
            }
            PrViewerMsg::RemovePendingComment(key, idx) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    if idx < st.pending_comments.len() {
                        st.pending_comments.remove(idx);
                    }
                }
            }
            PrViewerMsg::SubmitInlineComment(key) => {
                let Some(st) = self.pr_viewer.open.get_mut(&key) else {
                    return Task::none();
                };
                let Some((line, side)) = st.inline_target.clone() else {
                    return Task::none();
                };
                let body = st.inline_draft.trim().to_string();
                let Some(path) = st.selected_file.clone() else {
                    return Task::none();
                };
                let Some(pr_id) = st.overview.as_ref().map(|o| o.id.clone()) else {
                    return Task::none();
                };
                if body.is_empty() || line == 0 || st.busy_action {
                    return Task::none();
                }
                st.inline_draft.clear();
                st.inline_target = None;
                return self.run_pr_action(
                    key,
                    "inline comment posted",
                    PrAction::AddInlineComment {
                        pr_id,
                        path,
                        line,
                        side,
                        body,
                    },
                );
            }
            PrViewerMsg::SetDraft(key, draft) => {
                let Some(pr_id) = self
                    .pr_viewer
                    .open
                    .get(&key)
                    .and_then(|s| s.overview.as_ref())
                    .map(|o| o.id.clone())
                else {
                    return Task::none();
                };
                let label = if draft {
                    "converted to draft"
                } else {
                    "marked ready for review"
                };
                return self.run_pr_action(key, label, PrAction::SetDraft { pr_id, draft });
            }
            PrViewerMsg::UpdateBranch(key) => {
                let Some((pr_id, head_oid)) = self
                    .pr_viewer
                    .open
                    .get(&key)
                    .and_then(|s| s.overview.as_ref())
                    .map(|o| (o.id.clone(), o.head_oid.clone()))
                else {
                    return Task::none();
                };
                return self.run_pr_action(
                    key,
                    "branch updated",
                    PrAction::UpdateBranch {
                        pr_id,
                        expected_head_oid: head_oid,
                    },
                );
            }
            PrViewerMsg::RerunFailedChecks(key, run_id) => {
                return self.run_pr_action(
                    key,
                    "re-running failed CI jobs",
                    PrAction::RerunFailedChecks { run_id },
                );
            }
            PrViewerMsg::ActionDone(key, label, res) => {
                if let Some(st) = self.pr_viewer.open.get_mut(&key) {
                    st.busy_action = false;
                }
                match res {
                    Ok(()) => {
                        self.push_event(&format!("{}: {label}", key.short_label()), None);
                        return self.fetch_pr_overview(key);
                    }
                    Err(e) => {
                        self.push_event(&format!("PR action failed: {e}"), None);
                    }
                }
            }
            _ => unreachable!("routed by handle_pr_viewer"),
        }
        Task::none()
    }
}
