//! The app's subscriptions: timers, window and key events, daemon watches, terminals.

use crate::*;

/// A node's session list as a stream: reconnects after a pause while its daemon is down.
fn daemon_watch(node: NodeId) -> impl iced::futures::Stream<Item = Msg> {
    let daemon = Daemon::for_node(&node);
    iced::stream::channel(
        4,
        |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
            use iced::futures::SinkExt;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
            // the thread ends on the first send after the window closed (heartbeat ≤ 5 s), or
            // at the next retry while the daemon is down
            let mut down_sent = false;
            std::thread::spawn(move || loop {
                if tx.is_closed() {
                    return;
                }
                if let Ok(mut w) = daemon.connect().and_then(|c| c.watch_best()) {
                    down_sent = false;
                    // per connection: a restarted daemon counts from 0 again
                    let mut last_revs: Option<protoagent_protocol::WatchRevisions> = None;
                    while let Ok(ev) = w.next_event() {
                        if !node.is_local() {
                            if let Some(t) = daemon::tunnel(&node) {
                                t.note_activity();
                            }
                        }
                        match ev {
                            protoagent_protocol::client::WatchEvent::Keepalive => {
                                if tx.is_closed() {
                                    return; // the keepalive no longer sends: the window may be gone
                                }
                            }
                            protoagent_protocol::client::WatchEvent::Update {
                                sessions,
                                revisions,
                            } => {
                                if let Some(list) = sessions {
                                    let msg =
                                        Msg::Daemon(DaemonMsg::Sessions(node.clone(), Some(list)));
                                    if tx.send(msg).is_err() {
                                        return;
                                    }
                                }
                                if last_revs != Some(revisions) {
                                    last_revs = Some(revisions);
                                    let msg =
                                        Msg::Daemon(DaemonMsg::Revisions(node.clone(), revisions));
                                    if tx.send(msg).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
                // once per outage: each one ran the whole update tail every 1.5 s
                if !std::mem::replace(&mut down_sent, true)
                    && tx
                        .send(Msg::Daemon(DaemonMsg::Sessions(node.clone(), None)))
                        .is_err()
                {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
            });
            while let Some(msg) = rx.recv().await {
                if out.send(msg).await.is_err() {
                    return;
                }
            }
        },
    )
}

/// Push-based stream emitting `EditorMsg::LspWake` immediately whenever a local LSP server
/// queues events, avoiding the 2 s `DaemonMsg::Tick` polling delay and coalescing bursts.
fn lsp_watch(handle: &crate::app::files::LspSubHandle) -> impl iced::futures::Stream<Item = Msg> {
    let events = std::sync::Arc::clone(&handle.events);
    let wake = std::sync::Arc::clone(&handle.wake);
    let wake_pending = std::sync::Arc::clone(&handle.wake_pending);
    iced::stream::channel(
        4,
        |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
            use iced::futures::SinkExt;
            loop {
                let notified = wake.notified();
                // Register waiter before inspecting queue to guarantee zero lost wakeups.
                tokio::pin!(notified);
                notified.as_mut().enable();
                let has_pending = {
                    let q = events.lock().unwrap();
                    if !q.is_empty() {
                        wake_pending.store(true, std::sync::atomic::Ordering::Release);
                        true
                    } else {
                        false
                    }
                };
                if !has_pending {
                    notified.await;
                }
                if out
                    .send(Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::LspWake)))
                    .await
                    .is_err()
                {
                    return;
                }
                // If the UI thread has not drained the queue yet, wait for the next transition
                // instead of spinning on the already non-empty queue.
                if wake_pending.load(std::sync::atomic::Ordering::Acquire) {
                    wake.notified().await;
                }
            }
        },
    )
}

impl App {
    pub(crate) fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            // GitHub, inspector tail and peek poll; projects reload on the daemon's push
            // (`DaemonMsg::ProjectsChanged`), with a slow safety reload (`App::reload_due`)
            // (an unfocused window skips most Ticks, `App::update`)
            iced::time::every(std::time::Duration::from_secs(2))
                .map(|_| Msg::Daemon(DaemonMsg::Tick)),
            // the layout's width is the main window's
            iced::window::resize_events()
                .with(self.os.main)
                .filter_map(|(main, (id, size))| {
                    (Some(id) == main).then_some(Msg::Layout(LayoutMsg::WindowResized(size.width)))
                }),
            iced::window::close_requests().map(|id| Msg::Window(WindowMsg::CloseRequested(id))),
            // on_key_press emits the key without Shift — text input needs modified_key
            iced::event::listen_with(|e, status, _| key_msg(e, status)),
            // the terminal does not capture ModifiersChanged (Status::Ignored), so the event still arrives
            iced::event::listen_with(|e, _, id| match e {
                iced::Event::Window(iced::window::Event::Focused) => {
                    Some(Msg::Window(WindowMsg::Focused(id)))
                }
                _ => None,
            }),
            iced::event::listen_with(|e, _, _| match e {
                iced::Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                    Some(Msg::View(ViewMsg::ModifiersChanged(m)))
                }
                iced::Event::Window(iced::window::Event::Focused) => {
                    Some(Msg::View(ViewMsg::WindowFocused(true)))
                }
                iced::Event::Window(iced::window::Event::Unfocused) => {
                    Some(Msg::View(ViewMsg::WindowFocused(false)))
                }
                iced::Event::Window(iced::window::Event::FileDropped(p)) => {
                    Some(Msg::Term(TermMsg::FileDropped(p)))
                }
                _ => None,
            }),
        ];
        if self.dragging() {
            // a release a widget captured (the feed editor) misses the shell's `on_release`;
            // widgets' messages of the same event are handled first, so a drop still lands
            subs.push(iced::event::listen_with(|e, _, _| match e {
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                    iced::mouse::Button::Left,
                )) => Some(Msg::Layout(LayoutMsg::PanelDrag(None))),
                _ => None,
            }));
        }
        if self.dragged().is_some() {
            // the ghost's position: the window under the cursor and its coordinates
            subs.push(iced::event::listen_with(|e, _, id| match e {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Msg::Pane(PaneMsg::Pointer(id, position)))
                }
                _ => None,
            }));
        }
        if self.tab_drag.has_edge_scroll() {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(32))
                    .map(|_| Msg::Pane(PaneMsg::StripAutoScroll)),
            );
        }
        if !self.files.drag.is_idle() {
            subs.push(iced::event::listen_with(|e, _, _| match e {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Msg::Files(FilesMsg::Pointer(position)))
                }
                _ => None,
            }));
        }
        if self.files.editor.dragging_divider.is_some() {
            subs.push(iced::event::listen_with(|e, _, _| match e {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Msg::Files(FilesMsg::Editor(
                        crate::app::EditorMsg::DividerMove(position),
                    )))
                }
                _ => None,
            }));
        }
        if crate::termworker::debug_on() {
            subs.push(iced::event::listen_raw(|e, status, _| {
                if let iced::Event::Keyboard(k) = &e {
                    debug(|| format!("raw {k:?} status={status:?}"));
                }
                None
            }));
        }
        if !cfg!(test) && std::env::var("PROTOAGENT_UI_SHOT").is_err() {
            subs.push(
                iced::time::every(std::time::Duration::from_secs(3600))
                    .map(|_| Msg::Window(WindowMsg::CheckUpdate(false))),
            );
        }
        for id in self.nodes.keys() {
            subs.push(Subscription::run_with(id.clone(), |n| {
                daemon_watch(n.clone())
            }));
        }
        if self.files.editor.lsp.has_active_servers() {
            subs.push(Subscription::run_with(
                self.files.editor.lsp.subscription_handle(),
                lsp_watch,
            ));
        }
        for t in self.ws.terms.values() {
            subs.push(termworker::subscription(t));
        }
        Subscription::batch(subs)
    }
}
