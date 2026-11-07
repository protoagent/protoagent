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
            // the thread ends on the first send after the window closed (heartbeat ≤ 5 s)
            std::thread::spawn(move || loop {
                if let Ok(mut w) = daemon.connect().and_then(|c| c.watch()) {
                    // per connection: a restarted daemon counts from 0 again
                    let mut gen = None;
                    while let Ok(u) = w.next_full() {
                        let msg = Msg::Daemon(DaemonMsg::Sessions(node.clone(), Some(u.sessions)));
                        if tx.send(msg).is_err() {
                            return;
                        }
                        if let Some(g) = u.projects_gen.filter(|g| Some(*g) != gen) {
                            gen = Some(g);
                            let msg = Msg::Daemon(DaemonMsg::ProjectsChanged(node.clone(), g));
                            if tx.send(msg).is_err() {
                                return;
                            }
                        }
                    }
                }
                if tx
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
impl App {
    pub(crate) fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            // GitHub, inspector tail and peek poll; projects reload on the daemon's push
            // (`DaemonMsg::ProjectsChanged`), with a slow safety reload (`App::reload_due`)
            // a window in the background polls 5x less: nobody looks at what the Tick refreshes
            iced::time::every(std::time::Duration::from_secs(if self.window_focused {
                2
            } else {
                10
            }))
            .map(|_| Msg::Daemon(DaemonMsg::Tick)),
            iced::window::resize_events()
                .map(|(_, size)| Msg::Layout(LayoutMsg::WindowResized(size.width))),
            iced::window::close_requests().map(|_| Msg::Window(WindowMsg::Close)),
            // on_key_press отдаёт клавишу без Shift — для ввода нужен modified_key
            iced::event::listen_with(|e, status, _| key_msg(e, status)),
            // терминал не захватывает ModifiersChanged (Status::Ignored) — событие дойдёт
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
                _ => None,
            }),
        ];
        if std::env::var_os("PROTOAGENT_UI_DEBUG").is_some() {
            subs.push(iced::event::listen_raw(|e, status, _| {
                if let iced::Event::Keyboard(k) = &e {
                    debug(|| format!("raw {k:?} status={status:?}"));
                }
                None
            }));
        }
        for id in self.nodes.keys() {
            subs.push(Subscription::run_with(id.clone(), |n| {
                daemon_watch(n.clone())
            }));
        }
        for t in self.ws.terms.values() {
            subs.push(termworker::subscription(t));
        }
        Subscription::batch(subs)
    }
}
