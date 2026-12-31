use super::*;

/// Dropping the subscription's guard disconnects the worker's channel at once.
#[test]
fn unregister_guard_disconnects_the_worker() {
    let key = SessionKey::local("guard-test");
    let (ctx, crx) = crossbeam_channel::unbounded::<TermCmd>();
    (CMD_TX.lock().unwrap().get_or_insert_with(HashMap::new)).insert(key.clone(), (u64::MAX, ctx));
    drop(Unregister(key, u64::MAX));
    assert!(matches!(
        crx.recv_timeout(std::time::Duration::from_secs(5)),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected)
    ));
}

/// Two panes printing before the UI updates send one Output.
#[test]
fn output_is_coalesced_until_the_next_update() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let worker_tx = WorkerTx::new(tx);
    redraw_queued_done();
    send_output(&worker_tx, &SessionKey::local("a"));
    send_output(&worker_tx, &SessionKey::local("b"));
    assert!(rx.try_recv().is_ok());
    worker_tx.mark_output_received();
    assert!(
        rx.try_recv().is_err(),
        "second pane rides on the queued redraw"
    );
    redraw_queued_done();
    send_output(&worker_tx, &SessionKey::local("b"));
    assert!(rx.try_recv().is_ok());
    worker_tx.mark_output_received();
    // that Output is lost: no update clears the flag, a later pane sends anyway
    std::thread::sleep(std::time::Duration::from_millis(REDRAW_LOST_MS + 20));
    send_output(&worker_tx, &SessionKey::local("a"));
    assert!(
        rx.try_recv().is_ok(),
        "a lost redraw does not block the panes"
    );
}

#[test]
fn output_burst_coalesces_to_one_and_preserves_lifecycle_messages() {
    let key = SessionKey::local("burst");
    let (tx, mut rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let worker_tx = WorkerTx::new(tx);
    redraw_queued_done();

    // Even if REDRAW is cleared repeatedly before the forwarder drains rx, output_pending
    // caps queued Output notifications to at most 1 so bursts cannot fill the bounded channel.
    assert!(send_output(&worker_tx, &key));
    for _ in 0..1000 {
        redraw_queued_done();
        assert!(!send_output(&worker_tx, &key));
    }

    // Lifecycle/control messages must never be dropped or starved behind the output burst.
    assert!(worker_tx.send_control(Msg::Term(TermMsg::Conn(key.clone(), Conn::Connected))));
    assert!(worker_tx.send_control(Msg::Term(TermMsg::TailEnd(key.clone()))));
    assert!(worker_tx.send_control(Msg::Term(TermMsg::ResumeErr(key.clone(), None))));
    assert!(worker_tx.send_control(Msg::Term(TermMsg::Clipboard("copied".into()))));

    let mut outputs = 0;
    let mut got_conn = false;
    let mut got_tail_end = false;
    let mut got_resume_err = false;
    let mut got_clipboard = false;
    while let Ok(msg) = rx.try_recv() {
        match msg {
            Msg::Term(TermMsg::Output(k)) if k == key => {
                outputs += 1;
                worker_tx.mark_output_received();
            }
            Msg::Term(TermMsg::Conn(k, Conn::Connected)) if k == key => got_conn = true,
            Msg::Term(TermMsg::TailEnd(k)) if k == key => got_tail_end = true,
            Msg::Term(TermMsg::ResumeErr(k, None)) if k == key => got_resume_err = true,
            Msg::Term(TermMsg::Clipboard(s)) if s == "copied" => got_clipboard = true,
            other => panic!("unexpected message: {other:?}"),
        }
    }
    assert_eq!(outputs, 1, "burst must coalesce to exactly one Output");
    assert!(got_conn, "Conn must not be dropped");
    assert!(got_tail_end, "TailEnd must not be dropped");
    assert!(got_resume_err, "ResumeErr must not be dropped");
    assert!(got_clipboard, "Clipboard must not be dropped");

    // Once the forwarder dequeues Output, future output notifications resume.
    redraw_queued_done();
    assert!(send_output(&worker_tx, &key));
    assert!(matches!(rx.try_recv(), Ok(Msg::Term(TermMsg::Output(k))) if k == key));
    worker_tx.mark_output_received();

    // Closing the receiver makes sends fail cleanly without panicking or leaving REDRAW stuck.
    drop(rx);
    redraw_queued_done();
    assert!(!send_output(&worker_tx, &key));
    assert!(!redraw_is_queued(), "closed send must release REDRAW");
    assert!(!worker_tx.output_pending.load(Ordering::Acquire));
    assert!(!worker_tx.send_control(Msg::Term(TermMsg::Conn(key, Conn::Lost))));
}

#[test]
fn forward_worker_msgs_clears_output_pending_and_applies_backpressure() {
    use iced::futures::StreamExt;

    let key = SessionKey::local("fwd");
    let (tx, rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let worker_tx = WorkerTx::new(tx);
    let output_pending = Arc::clone(&worker_tx.output_pending);
    let (out_tx, mut out_rx) = iced::futures::channel::mpsc::channel(WORKER_CHAN_CAP);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fwd_task = rt.spawn(forward_worker_msgs(rx, output_pending, out_tx));

    let total_controls = WORKER_CHAN_CAP + 12;
    let sender_tx = worker_tx.clone();
    let sender_key = key.clone();
    let producer = std::thread::spawn(move || {
        redraw_queued_done();
        assert!(send_output(&sender_tx, &sender_key));
        for i in 0..total_controls {
            assert!(sender_tx.send_control(Msg::Term(TermMsg::Clipboard(format!("m{i}")))));
        }
    });

    rt.block_on(async {
        let mut saw_output = false;
        let mut clips = Vec::new();
        let target = total_controls + 1;
        while clips.len() + usize::from(saw_output) < target {
            match out_rx.next().await {
                Some(Msg::Term(TermMsg::Output(k))) if k == key => saw_output = true,
                Some(Msg::Term(TermMsg::Clipboard(s))) => clips.push(s),
                other => panic!("unexpected forwarded message: {other:?}"),
            }
        }
        assert!(saw_output);
        assert_eq!(clips.len(), total_controls);
        assert!(!worker_tx.output_pending.load(Ordering::Acquire));
        drop(worker_tx);
        fwd_task.await.unwrap();
    });
    producer.join().unwrap();
}

#[test]
fn cmd_label_shows_an_input_size_not_its_bytes() {
    assert_eq!(
        cmd_label(&TermCmd::Input(vec![b'x'; 1 << 20])),
        "Input(1048576 B)"
    );
    assert_eq!(cmd_label(&TermCmd::Wake), "Wake");
}

#[test]
fn newly_running_takes_only_transitions_to_running() {
    use protoagent_protocol::Status::{Running, Stopped};
    let s = |name: &str, status| SessionInfo {
        name: name.into(),
        status,
        ..Default::default()
    };
    let old = [s("a", Stopped), s("b", Running)];
    let new = [
        s("a", Running),
        s("b", Running),
        s("c", Running),
        s("d", Stopped),
    ];
    assert_eq!(newly_running(&old, &new), ["a", "c"]);
}

#[test]
fn a_worker_removes_only_its_own_channel() {
    let key = SessionKey::local("s");
    let (tx, _rx) = crossbeam_channel::unbounded();
    let mut map = Some(CmdMap::from([(key.clone(), (2, tx))]));
    unregister(&mut map, &key, 1);
    assert!(
        map.as_ref().is_some_and(|m| m.contains_key(&key)),
        "a reopened pane's"
    );
    unregister(&mut map, &key, 2);
    assert!(map.as_ref().is_some_and(|m| m.is_empty()));
}
use std::time::Duration;

#[test]
fn a_key_never_restarts_a_failed_session() {
    assert!(!key_resumes("failed"));
    assert!(key_resumes("stopped"));
}

/// Ctrl T and split: the pane must survive the attach that beats the session's ensure.
#[test]
fn a_new_session_not_found_keeps_its_pane() {
    assert!(!session_gone(false, Duration::ZERO));
    assert!(session_gone(false, ENSURE_WAIT));
    assert!(session_gone(true, Duration::ZERO));
}

#[test]
fn a_failed_attach_closes_waits_or_reconnects() {
    assert!(matches!(
        attach_failed(true, true, Duration::ZERO),
        Phase::Gone
    ));
    assert!(matches!(
        attach_failed(true, false, ENSURE_WAIT),
        Phase::Gone
    ));
    assert!(matches!(
        attach_failed(true, false, Duration::ZERO),
        Phase::Backoff(d) if d < RECONNECT
    ));
    assert!(matches!(
        attach_failed(false, true, ENSURE_WAIT),
        Phase::Backoff(RECONNECT)
    ));
}

#[test]
fn only_a_key_resumes_after_exit() {
    let key = TermCmd::Input(b"x".to_vec());
    assert!(resumes_after_exit(&key, "stopped"));
    assert!(!resumes_after_exit(&key, "failed"));
    let msg = TermCmd::Send(b"x".to_vec());
    assert!(resumes_after_exit(&msg, "stopped"));
    assert!(!resumes_after_exit(&msg, "failed"));
    assert!(!resumes_after_exit(&TermCmd::Wake, "stopped"));
    assert!(!resumes_after_exit(&TermCmd::Recheck, "stopped"));
}

/// A resize of an exited pane neither reattaches nor asks the daemon; it clears the
/// pending size so the view stops sending Wake on every layout (#304).
#[test]
fn a_resize_wake_leaves_an_exited_pane_alone() {
    // a node with no tunnel: `running()` fails fast without touching the local daemon
    let node = crate::NodeId::new("box");
    let shared = Arc::new(Mutex::new(TermShared::new(10, 4)));
    shared.lock().unwrap().pending_pty = Some((12, 5));
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (tx, _rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let tx = WorkerTx::new(tx);
    cmd_tx.send(TermCmd::Wake).unwrap();
    drop(cmd_tx);
    let mut w = Worker {
        daemon: Daemon::for_node(&node),
        key: SessionKey {
            node,
            id: "s".into(),
        },
        workdir: String::new(),
        shared: Arc::clone(&shared),
        cmd_rx,
        tx,
        cursor: 0,
        restart_ok: false,
        attached: true,
        lost: false,
        restoring: None,
        opened: std::time::Instant::now(),
        outbox: Vec::new(),
        conn_lost_sent: false,
    };
    assert!(matches!(w.exited("stopped"), Phase::Done));
    assert_eq!(shared.lock().unwrap().pending_pty, None);
}

/// A message sent to an exited session resumes it and waits in the outbox; one sent to a
/// failed session waits too, without a resume.
#[test]
fn a_message_to_an_exited_session_is_kept() {
    let node = crate::NodeId::new("box");
    let shared = Arc::new(Mutex::new(TermShared::new(10, 4)));
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (tx, _rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let tx = WorkerTx::new(tx);
    cmd_tx.send(TermCmd::Send(b"a\n".to_vec())).unwrap();
    cmd_tx.send(TermCmd::Send(b"b\n".to_vec())).unwrap();
    drop(cmd_tx);
    let mut w = Worker {
        daemon: Daemon::for_node(&node),
        key: SessionKey {
            node,
            id: "s".into(),
        },
        workdir: String::new(),
        shared,
        cmd_rx,
        tx,
        cursor: 0,
        restart_ok: false,
        attached: true,
        lost: false,
        restoring: None,
        opened: std::time::Instant::now(),
        outbox: Vec::new(),
        conn_lost_sent: false,
    };
    assert!(matches!(w.exited("failed"), Phase::Done));
    assert_eq!(w.outbox, b"a\nb\n");
}

#[test]
fn a_gap_resets_the_screen_but_keeps_the_pane() {
    let shared = Mutex::new(TermShared::new(10, 3));
    {
        let mut s = shared.lock().unwrap();
        s.feed(b"X");
        (s.focused, s.visible, s.pending_pty) = (false, false, Some((12, 4)));
    }
    let mut restoring = Some((5, false));
    on_gap(&mut restoring, &shared);
    assert_eq!(restoring, Some((5, true)));
    let s = shared.lock().unwrap();
    let origin = alacritty_terminal::index::Point::new(
        alacritty_terminal::index::Line(0),
        alacritty_terminal::index::Column(0),
    );
    assert_eq!(s.term().unwrap().grid()[origin].c, ' ', "screen reset");
    assert_eq!(
        (s.focused, s.visible, s.pending_pty),
        (false, false, Some((12, 4)))
    );
    assert_eq!((s.cols(), s.rows()), (10, 3));
}

#[test]
fn the_stream_sleeps_until_the_frame_or_the_sync_deadline() {
    let ms = Duration::from_millis;
    assert_eq!(stream_wait(None, None, false), IDLE);
    assert_eq!(stream_wait(None, None, true), FRAME);
    assert_eq!(stream_wait(Some(ms(3)), None, false), ms(3));
    assert_eq!(stream_wait(None, Some(ms(40)), false), ms(40));
    assert_eq!(stream_wait(Some(ms(3)), Some(ms(1)), false), ms(1));
}

fn test_worker() -> (
    Worker,
    crossbeam_channel::Sender<TermCmd>,
    tokio::sync::mpsc::Receiver<Msg>,
) {
    let node = crate::NodeId::new("box");
    let shared = Arc::new(Mutex::new(TermShared::new(10, 4)));
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (tx, rx) = tokio::sync::mpsc::channel(WORKER_CHAN_CAP);
    let tx = WorkerTx::new(tx);
    let w = Worker {
        daemon: Daemon::for_node(&node),
        key: SessionKey {
            node,
            id: "s".into(),
        },
        workdir: String::new(),
        shared,
        cmd_rx,
        tx,
        cursor: 0,
        restart_ok: false,
        attached: true,
        lost: false,
        restoring: None,
        opened: std::time::Instant::now(),
        outbox: Vec::new(),
        conn_lost_sent: false,
    };
    (w, cmd_tx, rx)
}

#[test]
fn exited_clears_resume_err_when_already_running() {
    let (mut w, _cmd_tx, mut rx) = test_worker();
    let key = w.key.clone();
    assert!(matches!(
        w.exited_with("stopped", Duration::from_secs(1), || true),
        Phase::Attach
    ));
    assert!(!w.restart_ok);
    assert!(matches!(
        rx.try_recv(),
        Ok(Msg::Term(TermMsg::ResumeErr(k, None))) if k == key
    ));
}

#[test]
fn exited_clears_resume_err_on_recheck_after_external_restart() {
    let (mut w, cmd_tx, mut rx) = test_worker();
    let key = w.key.clone();
    let mut checks = 0;
    cmd_tx.send(TermCmd::Recheck).unwrap();
    assert!(matches!(
        w.exited_with("stopped", Duration::from_secs(1), || {
            checks += 1;
            checks >= 2
        }),
        Phase::Attach
    ));
    assert_eq!(checks, 2);
    assert!(!w.restart_ok);
    assert!(matches!(
        rx.try_recv(),
        Ok(Msg::Term(TermMsg::ResumeErr(k, None))) if k == key
    ));
}

#[test]
fn exited_clears_resume_err_on_timeout_poll_after_external_restart() {
    let (mut w, _cmd_tx, mut rx) = test_worker();
    let key = w.key.clone();
    let mut checks = 0;
    assert!(matches!(
        w.exited_with("stopped", Duration::from_millis(1), || {
            checks += 1;
            checks >= 2
        }),
        Phase::Attach
    ));
    assert_eq!(checks, 2);
    assert!(!w.restart_ok);
    assert!(matches!(
        rx.try_recv(),
        Ok(Msg::Term(TermMsg::ResumeErr(k, None))) if k == key
    ));
}

#[test]
fn backoff_preserves_send_drops_input_and_wakes_on_recheck() {
    let (mut w, cmd_tx, _rx) = test_worker();
    cmd_tx.send(TermCmd::Input(b"drop-me".to_vec())).unwrap();
    cmd_tx.send(TermCmd::Wake).unwrap();
    cmd_tx.send(TermCmd::Send(b"msg\n".to_vec())).unwrap();
    cmd_tx.send(TermCmd::Recheck).unwrap();

    let t0 = std::time::Instant::now();
    assert!(matches!(w.backoff(Duration::from_secs(5)), Phase::Attach));
    assert!(t0.elapsed() < Duration::from_millis(500));
    assert_eq!(w.outbox, b"msg\n");
}

#[test]
fn backoff_exits_promptly_on_disconnect() {
    let (mut w, cmd_tx, _rx) = test_worker();
    drop(cmd_tx);

    let t0 = std::time::Instant::now();
    assert!(matches!(w.backoff(Duration::from_secs(5)), Phase::Done));
    assert!(t0.elapsed() < Duration::from_millis(500));
}

#[test]
fn attach_emits_conn_lost_once_across_repeated_failures() {
    let (mut w, _cmd_tx, mut rx) = test_worker();
    let key = w.key.clone();
    assert!(matches!(w.attach(), Phase::Backoff(_)));
    assert!(matches!(w.attach(), Phase::Backoff(_)));
    assert!(matches!(
        rx.try_recv(),
        Ok(Msg::Term(TermMsg::Conn(k, Conn::Lost))) if k == key
    ));
    assert!(rx.try_recv().is_err(), "expected exactly one Conn::Lost");
}
