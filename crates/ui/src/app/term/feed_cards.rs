//! The feed's cards: permission questions (answer, pick, deny with a message, edit the
//! proposed text), folded tool calls, split diffs and selectable text.

use super::*;

impl App {
    pub(in crate::app) fn handle_feed_cards(&mut self, msg: TermMsg) -> Task<Msg> {
        match msg {
            TermMsg::FeedEdit(session, request_id, text) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    match text {
                        Some(s) => {
                            let c = iced::widget::text_editor::Content::with_text(&s);
                            t.editing.insert(request_id, c);
                        }
                        None => {
                            t.editing.remove(&request_id);
                        }
                    }
                }
                Task::none()
            }
            TermMsg::FeedEditAction(session, request_id, action) => {
                let c =
                    (self.ws.terms.get_mut(&session)).and_then(|t| t.editing.get_mut(&request_id));
                if let Some(c) = c {
                    c.perform(action);
                }
                Task::none()
            }
            TermMsg::FeedFold(session, id) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if !t.toggled.remove(&id) {
                        t.toggled.insert(id);
                    }
                }
                Task::none()
            }
            TermMsg::FeedSplitDiff(session, id) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    if !t.split_diffs.remove(&id) {
                        t.split_diffs.insert(id);
                    }
                }
                Task::none()
            }
            TermMsg::FeedSelectToggle(session, id, text) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    match text {
                        Some(s) => {
                            t.selecting
                                .insert(id, iced::widget::text_editor::Content::with_text(&s));
                        }
                        None => {
                            t.selecting.remove(&id);
                        }
                    }
                }
                Task::none()
            }
            TermMsg::FeedSelectAction(session, id, action) => {
                if !matches!(action, iced::widget::text_editor::Action::Edit(_)) {
                    if let Some(c) = self
                        .ws
                        .terms
                        .get_mut(&session)
                        .and_then(|t| t.selecting.get_mut(&id))
                    {
                        c.perform(action);
                    }
                }
                Task::none()
            }
            TermMsg::FeedAnswered(session, request_id, r) => {
                if let Err(e) = r {
                    if let Some(t) = self.ws.terms.get_mut(&session) {
                        t.answered.remove(&request_id);
                    }
                    self.push_event(&format!("error: answer: {e}"), Some(session));
                }
                Task::none()
            }
            TermMsg::FeedPick(session, request_id, question, label, multi) => {
                if let Some(t) = self.ws.terms.get_mut(&session) {
                    let chosen = t
                        .picks
                        .entry(request_id)
                        .or_default()
                        .entry(question)
                        .or_default();
                    match chosen.iter().position(|l| *l == label) {
                        Some(i) if multi => {
                            chosen.remove(i);
                        }
                        Some(_) => {}
                        None if multi => chosen.push(label),
                        None => *chosen = vec![label],
                    }
                }
                Task::none()
            }
            TermMsg::FeedDenyWith(session, request_id) => {
                let Some(t) = self.ws.terms.get_mut(&session) else {
                    return Task::none();
                };
                let message = t.take_draft();
                let answer = protoagent_core::feed::Answer::deny(&message);
                self.handle_term(TermMsg::FeedAnswer(session, request_id, answer))
            }
            TermMsg::FeedAnswer(session, request_id, response) => {
                let fresh = (self.ws.terms.get_mut(&session)).is_some_and(|t| {
                    t.editing.remove(&request_id);
                    t.answered.insert(request_id.clone())
                });
                if !fresh {
                    return Task::none();
                }
                let d = Daemon::for_node(&session.node);
                let id = session.id.clone();
                perform(
                    {
                        let request_id = request_id.clone();
                        move || {
                            d.with_conn(|c| {
                                c.answer_permission(&id, &request_id, response.to_value())
                            })
                        }
                    },
                    move |r| {
                        let r = r.map_err(|e| format!("{e:#}"));
                        Msg::Term(TermMsg::FeedAnswered(session, request_id, r))
                    },
                )
            }
            _ => unreachable!("routed by handle_term"),
        }
    }
}
