//! Terminal worker: one thread per open pane — attach to the daemon session, output into
//! `TermShared`, input and resizes to the PTY, reconnect by cursor, synchronized-output
//! deadlines. Kept apart from the app's state machine in `main.rs`.

use crate::app::ensure_unless_failed;
use crate::Msg;
use protoagent_protocol::client::Connection;
use protoagent_ui_lib::termw::{self, TermShared};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub enum TermCmd {
    Input(Vec<u8>),
    /// разбудить воркер: появился pending_pty (resize)
    Wake,
}

/// Каналы команд в воркеры открытых терминалов: id сессии → отправитель.
static CMD_TX: Mutex<Option<HashMap<String, crossbeam_channel::Sender<TermCmd>>>> =
    Mutex::new(None);

pub fn term_cmd(id: &str, cmd: TermCmd) {
    let map = CMD_TX.lock().unwrap();
    let tx = map.as_ref().and_then(|m| m.get(id));
    debug(&format!("term_cmd {id}: worker={} {cmd:?}", tx.is_some()));
    if let Some(tx) = tx {
        if matches!(cmd, TermCmd::Input(_)) {
            termw::prof::key();
        }
        let _ = tx.send(cmd);
    }
}

/// PROTOAGENT_UI_DEBUG=1 — трассировка ввода в stderr.
pub fn debug(msg: &str) {
    if std::env::var_os("PROTOAGENT_UI_DEBUG").is_some() {
        eprintln!("[ui] {msg}");
    }
}

/// Состояние подключения терминала (шапка экрана).
#[derive(Debug, Clone, PartialEq)]
pub enum Conn {
    Connecting,
    Connected,
    Exited { status: String, code: i32 },
    Lost,
}

/// Terminal subscription data: iced tells subscriptions apart by the data hash, so only the
/// session id is hashed (pane closed → subscription dropped → worker exits).
pub struct TermSub {
    id: String,
    path: String,
    shared: Arc<Mutex<TermShared>>,
}

impl std::hash::Hash for TermSub {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        ("term", &self.id).hash(h);
    }
}

/// `OpenTerminal` starts its ensure beside this worker, so a new session may not be in the
/// daemon yet. Not found means deleted only for a session seen before, or after this long.
const ENSURE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A key resumes a stopped session; a failed one restarts only by the explicit Restart.
pub(crate) fn key_resumes(status: &str) -> bool {
    status != protoagent_protocol::Status::Failed.as_str()
}

fn session_gone(attached: bool, waited: std::time::Duration) -> bool {
    attached || waited >= ENSURE_WAIT
}

/// Поток: attach к сессии демона, вывод → UI, ввод/resize → PTY, реконнект с cursor.
fn worker_loop(
    id: String,
    workdir: String,
    shared: Arc<Mutex<TermShared>>,
    cmd_rx: crossbeam_channel::Receiver<TermCmd>,
    tx: tokio::sync::mpsc::UnboundedSender<Msg>,
) {
    use protoagent_protocol::client::AttachEvent;
    let mut cursor: u64 = 0;
    let mut restart_ok = false;
    let mut attached = false;
    let opened = std::time::Instant::now();
    // подписка снята (ушли с экрана/открыли другую сессию) → tx закрыт → выходим
    while !tx.is_closed() {
        let Ok(mut conn) = Connection::connect() else {
            let _ = tx.send(Msg::TermConn(id.clone(), Conn::Lost));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        };
        if restart_ok {
            let _ = ensure_unless_failed(&workdir, &id);
        }
        let t_attach = std::time::Instant::now();
        let mut fed = 0usize;
        let mut stream = match conn.attach_at(&id, cursor) {
            Ok(s) => s,
            // сессию удалили (из CLI, другим окном) — панель закрывается сама
            Err(e) if protoagent_protocol::is_not_found(&e) => {
                if session_gone(attached, opened.elapsed()) {
                    let _ = tx.send(Msg::ClosePane(Some(id.clone())));
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                continue;
            }
        };
        attached = true;
        // новый коннект — PTY должен узнать актуальный размер
        if let Some((c, r)) = {
            let s = shared.lock().unwrap();
            Some((s.cols() as u16, s.rows() as u16))
        } {
            let _ = stream.send_resize(c, r);
        }
        // UI будим не чаще FRAME: на поток вывода — ~120 пересборок окна в секунду, а не на каждую порцию;
        // первая порция после тишины (эхо клавиши) уходит сразу
        const FRAME: std::time::Duration = std::time::Duration::from_millis(8);
        let mut dirty = false;
        let mut last_sent = std::time::Instant::now() - FRAME;
        let mut exit_status = String::new();
        let exited = loop {
            loop {
                match cmd_rx.try_recv() {
                    Ok(TermCmd::Input(d)) => {
                        restart_ok = true;
                        let _ = stream.send_input(&d);
                    }
                    Ok(TermCmd::Wake) => {}
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    // иначе wait_ready возвращался бы сразу — холостой цикл
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                }
            }
            if let Some((c, r)) = shared.lock().unwrap().pending_pty.take() {
                let _ = stream.send_resize(c, r);
            }
            // весь накопленный вывод — одним сообщением: один redraw вместо N
            let mut out = Vec::new();
            let r = stream.pump_with(|data| out.extend_from_slice(data));
            // разбор здесь, а не в UI-потоке: реплей лога (мегабайты) не морозит окно;
            // кусками — отрисовка не ждёт lock весь реплей
            if !out.is_empty() {
                fed += out.len();
                for chunk in out.chunks(64 * 1024) {
                    shared.lock().unwrap().feed(chunk);
                }
                dirty = true;
            }
            if dirty && last_sent.elapsed() >= FRAME {
                // скрытая панель: содержимое уже в TermShared, нарисуется при показе
                if shared.lock().unwrap().visible {
                    let _ = tx.send(Msg::TermOutput(id.clone()));
                }
                dirty = false;
                last_sent = std::time::Instant::now();
            }
            match r {
                Ok(Some(AttachEvent::TailEnd { .. })) => {
                    if termw::prof::on() {
                        eprintln!(
                            "[restore] {id}: tail_end {:.0}ms after start, attach→tail {:.0}ms, {}KB",
                            termw::prof::since_start().as_secs_f64() * 1e3,
                            t_attach.elapsed().as_secs_f64() * 1e3,
                            fed / 1024
                        );
                    }
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Connected));
                    let _ = tx.send(Msg::TermTailEnd(id.clone()));
                }
                Ok(Some(AttachEvent::Gap { .. })) => {
                    // дальше полный хвост; сброс тут же — до следующего feed
                    let mut s = shared.lock().unwrap();
                    let (c, r, focused) = (s.cols(), s.rows(), s.focused);
                    *s = TermShared::new(c, r);
                    s.focused = focused;
                }
                Ok(Some(AttachEvent::Status { status, exit_code })) => {
                    exit_status.clone_from(&status);
                    let _ = tx.send(Msg::TermConn(
                        id.clone(),
                        Conn::Exited {
                            status,
                            code: exit_code,
                        },
                    ));
                    break true;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Lost));
                    break false;
                }
            }
            if tx.is_closed() {
                return;
            }
            // спим до ввода или вывода — без опроса; таймаут — чтобы заметить закрытие подписки
            let mut wait = if dirty {
                FRAME.saturating_sub(last_sent.elapsed())
            } else {
                std::time::Duration::from_millis(500)
            };
            // a synchronized update without its ESU is shown at the deadline
            let deadline = {
                let mut s = shared.lock().unwrap();
                if s.expire_sync() {
                    dirty = true;
                }
                s.sync_deadline()
            };
            if let Some(t) = deadline {
                wait = wait.min(t.saturating_duration_since(std::time::Instant::now()));
            }
            stream.wait_ready(&cmd_rx, wait);
        };
        if dirty {
            let _ = tx.send(Msg::TermOutput(id.clone()));
        }
        cursor = stream.cursor;
        drop(stream);
        if !exited {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            continue;
        }
        // the agent exited: a key resumes it unless it failed; an outside Restart makes it
        // running again
        loop {
            match cmd_rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(TermCmd::Wake) => {}
                Ok(TermCmd::Input(_)) if !key_resumes(&exit_status) => {}
                Ok(TermCmd::Input(_)) => {
                    restart_ok = true;
                    let _ = tx.send(Msg::TermConn(id.clone(), Conn::Connecting));
                    break;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if tx.is_closed() {
                        return;
                    }
                    let running = Connection::connect()
                        .and_then(|mut c| c.list())
                        .map(|l| {
                            l.iter().any(|i| {
                                i.name == id && i.status == protoagent_protocol::Status::Running
                            })
                        })
                        .unwrap_or(false);
                    if running {
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Subscription that runs the worker of one pane; dropped by iced when the pane closes,
/// which closes the channel and ends the worker.
pub fn subscription(t: &crate::TermScreen) -> iced::Subscription<Msg> {
    let (id, path, shared) = (t.id.clone(), t.path.clone(), Arc::clone(&t.shared));
    iced::Subscription::run_with(TermSub { id, path, shared }, |d: &TermSub| {
        let (id, path, shared) = (d.id.clone(), d.path.clone(), Arc::clone(&d.shared));
        iced::stream::channel(
            64,
            move |mut out: iced::futures::channel::mpsc::Sender<Msg>| async move {
                use iced::futures::SinkExt;
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
                let (ctx, crx) = crossbeam_channel::unbounded();
                CMD_TX
                    .lock()
                    .unwrap()
                    .get_or_insert_with(HashMap::new)
                    .insert(id.clone(), ctx);
                std::thread::spawn(move || worker_loop(id, path, shared, crx, tx));
                while let Some(msg) = rx.recv().await {
                    if out.send(msg).await.is_err() {
                        return;
                    }
                }
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
