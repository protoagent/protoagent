//! The app's subscriptions: timers, window and key events, daemon watches, terminals.

use crate::*;

#[derive(Default)]
struct WatchState {
    closed: bool,
    /// Pending outage (`Sessions(_, None)`); delivered before any newer `sessions` or `revisions`.
    down: bool,
    /// Latest session snapshot pushed since the last drain (or since the last outage).
    sessions: Option<Vec<std::sync::Arc<protoagent_protocol::SessionInfo>>>,
    /// Latest revision counters pushed since the last drain (or since the last outage).
    revisions: Option<protoagent_protocol::WatchRevisions>,
}

/// Bounded, coalescing handoff from a `daemon_watch` thread to its async stream consumer.
///
/// Keeps at most one session snapshot and one revision counter in memory regardless of how
/// long the UI stalls, while preserving outage notifications (`None`) ahead of any snapshot
/// or revision pushed after reconnect.
#[derive(Default)]
struct WatchSlot {
    state: std::sync::Mutex<WatchState>,
    wake: tokio::sync::Notify,
}

impl WatchSlot {
    fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    fn close(&self) {
        self.state.lock().unwrap().closed = true;
    }

    fn push_sessions(&self, list: Vec<std::sync::Arc<protoagent_protocol::SessionInfo>>) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.closed {
            return false;
        }
        s.sessions = Some(list);
        drop(s);
        self.wake.notify_one();
        true
    }

    fn push_revisions(&self, revs: protoagent_protocol::WatchRevisions) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.closed {
            return false;
        }
        s.revisions = Some(revs);
        drop(s);
        self.wake.notify_one();
        true
    }

    fn push_down(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.closed {
            return false;
        }
        // Discard stale snapshot/revisions from the dead connection; keep `down` set so a
        // subsequent reconnect still delivers the outage reset before its fresh data.
        s.down = true;
        s.sessions = None;
        s.revisions = None;
        drop(s);
        self.wake.notify_one();
        true
    }

    fn take_batch(&self, node: &NodeId) -> [Option<Msg>; 3] {
        let mut s = self.state.lock().unwrap();
        let down = std::mem::take(&mut s.down)
            .then(|| Msg::Daemon(DaemonMsg::Sessions(node.clone(), None)));
        let sessions = s.sessions.take().map(|list| {
            let owned = list
                .into_iter()
                .map(std::sync::Arc::unwrap_or_clone)
                .collect();
            Msg::Daemon(DaemonMsg::Sessions(node.clone(), Some(owned)))
        });
        let revisions = s
            .revisions
            .take()
            .map(|rev| Msg::Daemon(DaemonMsg::Revisions(node.clone(), rev)));
        [down, sessions, revisions]
    }
}

struct CloseOnDrop(std::sync::Arc<WatchSlot>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// A node's session list as a stream: reconnects after a pause while its daemon is down.
fn daemon_watch(node: NodeId) -> impl iced::futures::Stream<Item = Msg> {
    let daemon = Daemon::for_node(&node);
    iced::stream::channel(
        4,
        |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
            use iced::futures::SinkExt;
            let slot = std::sync::Arc::new(WatchSlot::default());
            let _close = CloseOnDrop(std::sync::Arc::clone(&slot));
            let tx = std::sync::Arc::clone(&slot);
            let watch_node = node.clone();
            // the thread ends on the first check after the stream drops (heartbeat ≤ 5 s), or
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
                        if !watch_node.is_local() {
                            if let Some(t) = daemon::tunnel(&watch_node) {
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
                                    if !tx.push_sessions(list) {
                                        return;
                                    }
                                }
                                if last_revs != Some(revisions) {
                                    last_revs = Some(revisions);
                                    if !tx.push_revisions(revisions) {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
                // once per outage: each one ran the whole update tail every 1.5 s
                if !std::mem::replace(&mut down_sent, true) && !tx.push_down() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
            });
            loop {
                let notified = slot.wake.notified();
                // Register waiter before draining so no wakeup can be lost.
                tokio::pin!(notified);
                notified.as_mut().enable();
                let batch = slot.take_batch(&node);
                let mut sent = false;
                for msg in batch.into_iter().flatten() {
                    sent = true;
                    if out.send(msg).await.is_err() {
                        return;
                    }
                }
                if !sent {
                    notified.await;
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

/// Focused `DaemonMsg::Tick` timer interval.
const TICK_FOCUSED: std::time::Duration = std::time::Duration::from_secs(2);
/// Unfocused `DaemonMsg::Tick` timer interval: avoids waking the UI thread 30 times/minute.
const TICK_UNFOCUSED: std::time::Duration = std::time::Duration::from_secs(30);

/// Returns the `DaemonMsg::Tick` subscription interval for the window's focus state.
pub(crate) fn tick_interval(window_focused: bool) -> std::time::Duration {
    if window_focused {
        TICK_FOCUSED
    } else {
        TICK_UNFOCUSED
    }
}

impl App {
    pub(crate) fn subscription(&self) -> Subscription<Msg> {
        let mut subs = vec![
            // GitHub, inspector tail and peek poll; projects reload on the daemon's push
            // (`DaemonMsg::ProjectsChanged`), with a slow safety reload (`App::reload_due_nodes`).
            // Unfocused windows back off the timer from 2 s to 30 s so the UI thread does not
            // wake 30 times/minute while in the background.
            iced::time::every(tick_interval(self.window_focused))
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
        if self.keys.zoom_mod_held {
            // Ctrl/Cmd + wheel outside a captured terminal widget zooms the active feed/editor tab or window
            subs.push(iced::event::listen_with(|e, status, id| {
                if status != iced::event::Status::Ignored {
                    return None;
                }
                let iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) = e else {
                    return None;
                };
                let y = match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => y,
                    iced::mouse::ScrollDelta::Pixels { y, .. } => y,
                };
                if y.abs() < 0.01 {
                    return None;
                }
                Some(Msg::Window(WindowMsg::ZoomWheel(
                    id,
                    if y > 0.0 { 1 } else { -1 },
                )))
            }));
        }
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
        if let Some(t) = &self.runs.feed {
            if !self.ws.terms.contains_key(&t.session) {
                subs.push(termworker::subscription(t));
            }
        }
        Subscription::batch(subs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, peak_kb: u64) -> protoagent_protocol::SessionInfo {
        protoagent_protocol::SessionInfo {
            name: name.into(),
            peak_kb,
            ..Default::default()
        }
    }

    #[test]
    fn tick_interval_backs_off_when_unfocused() {
        assert_eq!(tick_interval(true), std::time::Duration::from_secs(2));
        assert_eq!(tick_interval(false), std::time::Duration::from_secs(30));
    }

    #[test]
    fn watch_slot_coalesces_snapshots_and_revisions() {
        let slot = WatchSlot::default();
        let node = NodeId::local();
        let rev1 = protoagent_protocol::WatchRevisions {
            projects_gen: Some(1),
            ..Default::default()
        };
        let rev2 = protoagent_protocol::WatchRevisions {
            projects_gen: Some(5),
            health_rev: Some(2),
            ..Default::default()
        };
        assert!(slot.push_sessions(vec![std::sync::Arc::new(info("a", 10))]));
        assert!(slot.push_sessions(vec![
            std::sync::Arc::new(info("a", 20)),
            std::sync::Arc::new(info("b", 30)),
        ]));
        assert!(slot.push_revisions(rev1));
        assert!(slot.push_revisions(rev2));

        let [down, sessions, revisions] = slot.take_batch(&node);
        assert!(down.is_none());
        match sessions {
            Some(Msg::Daemon(DaemonMsg::Sessions(n, Some(list)))) => {
                assert_eq!(n, node);
                assert_eq!(list, vec![info("a", 20), info("b", 30)]);
            }
            other => panic!("expected coalesced sessions, got {other:?}"),
        }
        match revisions {
            Some(Msg::Daemon(DaemonMsg::Revisions(n, r))) => {
                assert_eq!(n, node);
                assert_eq!(r, rev2);
            }
            other => panic!("expected coalesced revisions, got {other:?}"),
        }
        assert!(slot.take_batch(&node).iter().all(Option::is_none));
    }

    #[test]
    fn watch_slot_preserves_down_before_reconnect_and_discards_stale_data() {
        let slot = WatchSlot::default();
        let node = NodeId::local();
        let stale_rev = protoagent_protocol::WatchRevisions {
            projects_gen: Some(9),
            ..Default::default()
        };
        let fresh_rev = protoagent_protocol::WatchRevisions {
            projects_gen: Some(1),
            ..Default::default()
        };

        // Pre-outage snapshot/revisions are discarded when the connection drops.
        assert!(slot.push_sessions(vec![std::sync::Arc::new(info("stale", 1))]));
        assert!(slot.push_revisions(stale_rev));
        assert!(slot.push_down());
        let [down, sessions, revisions] = slot.take_batch(&node);
        assert!(matches!(
            down,
            Some(Msg::Daemon(DaemonMsg::Sessions(_, None)))
        ));
        assert!(sessions.is_none());
        assert!(revisions.is_none());

        // If reconnect pushes data before the consumer drains `down`, `down` is emitted first.
        assert!(slot.push_down());
        assert!(slot.push_sessions(vec![std::sync::Arc::new(info("fresh", 2))]));
        assert!(slot.push_revisions(fresh_rev));
        let [down, sessions, revisions] = slot.take_batch(&node);
        assert!(matches!(
            down,
            Some(Msg::Daemon(DaemonMsg::Sessions(_, None)))
        ));
        assert!(matches!(
            sessions,
            Some(Msg::Daemon(DaemonMsg::Sessions(_, Some(list)))) if list == vec![info("fresh", 2)]
        ));
        assert!(matches!(
            revisions,
            Some(Msg::Daemon(DaemonMsg::Revisions(_, r))) if r == fresh_rev
        ));
    }

    #[test]
    fn watch_slot_rejects_pushes_after_close() {
        let slot = std::sync::Arc::new(WatchSlot::default());
        let guard = CloseOnDrop(std::sync::Arc::clone(&slot));
        assert!(!slot.is_closed());
        drop(guard);
        assert!(slot.is_closed());
        assert!(!slot.push_sessions(vec![std::sync::Arc::new(info("a", 1))]));
        assert!(!slot.push_revisions(protoagent_protocol::WatchRevisions::default()));
        assert!(!slot.push_down());
    }
}
