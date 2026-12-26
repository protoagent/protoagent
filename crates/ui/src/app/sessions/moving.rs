//! Moving a session to another node: plan, confirm, step through, finish.

use super::*;

impl App {
    /// The `SessionMsg::Move*` arms of `handle_sessions`.
    pub(super) fn handle_move(&mut self, msg: SessionMsg) -> Task<Msg> {
        match msg {
            SessionMsg::MovePlanned(session, r) => {
                if let Some(modal::Kind::Move {
                    session: s,
                    to,
                    plan,
                    error,
                    ..
                }) = &mut self.modal
                {
                    if *s == session {
                        match r {
                            Ok((p, dest)) => {
                                *plan = Some(p);
                                // `dest` is the local clone of its origin
                                if to.is_local() && self.fields.name.is_empty() {
                                    self.fields.name = dest.unwrap_or_default();
                                }
                            }
                            Err(e) => *error = Some(e),
                        }
                    }
                }
                Task::none()
            }
            SessionMsg::Move {
                project,
                session,
                to,
                dest,
            } => {
                if let Some(modal::Kind::Move { step, error, .. }) = &mut self.modal {
                    *step = Some((0, String::new()));
                    *error = None;
                }
                move_task(project, session, to, dest)
            }
            SessionMsg::MoveStep(session, phase) => {
                use protoagent_core::client::moves::MovePhase;
                if let MovePhase::Copied(st) = phase {
                    let name = self.name_of(&session);
                    self.push_event(
                        &format!(
                            "move {name}: copied {} KB in {:.1}s ({} KB read, {} KB written)",
                            st.bytes / 1024,
                            st.ms as f64 / 1000.0,
                            st.read_wire / 1024,
                            st.write_wire / 1024
                        ),
                        None,
                    );
                    return Task::none();
                }
                if let Some(modal::Kind::Move {
                    session: s, step, ..
                }) = &mut self.modal
                {
                    if *s == session {
                        *step = Some(match phase {
                            MovePhase::Packing => (0, String::new()),
                            MovePhase::Copying { done, total } => (
                                1,
                                format!("{} / {} MB", done >> 20, total.div_ceil(1 << 20)),
                            ),
                            MovePhase::Starting => (2, String::new()),
                            MovePhase::Copied(_) => (1, String::new()),
                        });
                    }
                }
                Task::none()
            }
            SessionMsg::Moved(session, r) => {
                let open = matches!(&self.modal, Some(modal::Kind::Move { session: s, .. }) if *s == session);
                match r {
                    Ok((dest, id)) => {
                        if open {
                            self.modal = None;
                        }
                        let name = self.name_of(&session);
                        let host = self.node_host(&dest.node);
                        self.push_event(&format!("moved {name} to {host}"), None);
                        Task::batch([
                            self.refresh_unpushed(&dest),
                            self.handle(Msg::Session(SessionMsg::Created {
                                session: dest.session(id),
                                project: dest,
                                after: None,
                            })),
                        ])
                    }
                    Err(e) => {
                        match &mut self.modal {
                            Some(modal::Kind::Move { step, error, .. }) if open => {
                                *step = None;
                                *error = Some(e);
                            }
                            _ => self.push_event(&format!("error: move: {e}"), Some(session)),
                        }
                        Task::none()
                    }
                }
            }
            _ => unreachable!("handle_move gets only Move* messages"),
        }
    }
}

/// Moves a session to node `to` off the UI thread: each phase is a message, then the result.
pub(super) fn move_task(
    project: ProjectKey,
    session: SessionKey,
    to: NodeId,
    dest: String,
) -> Task<Msg> {
    Task::run(
        iced::stream::channel(
            8,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                use protoagent_core::client::moves;
                let (tx, mut rx) = tokio::sync::mpsc::channel::<Msg>(64);
                std::thread::spawn(move || {
                    let s = session.clone();
                    let tx2 = tx.clone();
                    let r = (|| -> anyhow::Result<(ProjectKey, String)> {
                        let mut src = Daemon::for_node(&s.node).connect()?;
                        let mut dst = Daemon::for_node(&to).connect_or_start()?;
                        // the names the source's mark and the WIP commit show
                        let name = |n: &NodeId| match n.is_local() {
                            true => moves::this_node_name(),
                            false => n.to_string(),
                        };
                        let (from, to_name) = (name(&s.node), name(&to));
                        let m = moves::MoveReq {
                            workdir: &project.path,
                            key: &s.id,
                            dest: &dest,
                            from: &from,
                            to: &to_name,
                        };
                        let a = moves::move_session(&mut src, &mut dst, &m, |ph| {
                            let _ = tx2
                                .blocking_send(Msg::Session(SessionMsg::MoveStep(s.clone(), ph)));
                        })?;
                        let key = ProjectKey {
                            node: to.clone(),
                            path: a.workdir,
                        };
                        Ok((key, a.id))
                    })();
                    let _ = tx.blocking_send(Msg::Session(SessionMsg::Moved(
                        session,
                        r.map_err(|e| format!("{e:#}")),
                    )));
                });
                while let Some(m) = rx.recv().await {
                    if out.send(m).await.is_err() {
                        return;
                    }
                }
            },
        ),
        |m| m,
    )
}
