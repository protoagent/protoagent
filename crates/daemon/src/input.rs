//! Input queue of a session: bytes for the agent's PTY or stdin pipe, written by one thread of
//! the session's own. An agent that stops reading its input blocks that thread and nothing else:
//! callers (the event loop, RPC workers, the PTY reader) only queue and never wait.

use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Result, Write};
use std::sync::{Arc, Condvar, Mutex};

/// Input bytes a session holds for an agent that is not reading. One message is accepted into
/// an empty queue whatever its size (a frame is at most `MAX_FRAME`), so nothing a client can
/// send is refused for good.
pub const MAX_QUEUED_INPUT: usize = 4 << 20;

type Writer = Box<dyn Write + Send>;

#[derive(Default)]
struct State {
    queue: VecDeque<Vec<u8>>,
    /// bytes reserved, queued or being written
    bytes: usize,
    /// no more input is accepted; what is queued is still written
    closed: bool,
    /// None once the writer thread took it, or `close` dropped it
    writer: Option<Writer>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

/// The sending side; the writer thread starts with the first input and ends on `close`, on
/// drop or on a write error (the agent is gone).
pub struct InputQueue {
    shared: Arc<Shared>,
    thread_name: String,
}

/// Room for one message. Taken before the caller records the input as given, so a refusal
/// leaves no trace; dropped unsent, it gives the room back.
#[must_use = "a permit writes nothing until `send`"]
pub struct InputPermit<'a> {
    queue: &'a InputQueue,
    len: usize,
}

impl InputQueue {
    pub fn new(writer: Writer, thread_name: String) -> Self {
        let shared = Arc::new(Shared::default());
        shared.state.lock().unwrap().writer = Some(writer);
        Self {
            shared,
            thread_name,
        }
    }

    /// Room for `len` bytes, without waiting: `WouldBlock` while the agent is too far behind,
    /// `BrokenPipe` once the input is closed.
    pub fn reserve(&self, len: usize) -> Result<InputPermit<'_>> {
        let mut st = self.shared.state.lock().unwrap();
        if st.closed {
            return Err(ErrorKind::BrokenPipe.into());
        }
        if st.bytes > 0 && st.bytes.saturating_add(len) > MAX_QUEUED_INPUT {
            return Err(Error::new(
                ErrorKind::WouldBlock,
                "the agent is not reading its input",
            ));
        }
        if let Some(writer) = st.writer.take() {
            let shared = Arc::clone(&self.shared);
            std::thread::Builder::new()
                .name(self.thread_name.clone())
                .spawn(move || shared.write_queued(writer))
                .inspect_err(|_| st.closed = true)?; // the writer went with the closure
        }
        st.bytes += len;
        Ok(InputPermit { queue: self, len })
    }

    #[cfg(test)]
    pub(crate) fn writer_running(&self) -> bool {
        Arc::strong_count(&self.shared) > 1
    }

    /// Ends the input: the writer is dropped after everything queued is written.
    pub fn close(&self) {
        let mut st = self.shared.state.lock().unwrap();
        st.closed = true;
        st.writer = None;
        self.shared.ready.notify_one();
    }
}

impl Drop for InputQueue {
    fn drop(&mut self) {
        // the session is over, nobody is left to read the rest
        self.shared.state.lock().unwrap().queue.clear();
        self.close();
    }
}

impl InputPermit<'_> {
    /// Queues `data` as one uninterrupted write; `BrokenPipe` if the input closed meanwhile.
    pub fn send(mut self, data: &[u8]) -> Result<()> {
        debug_assert_eq!(data.len(), self.len, "a permit is for one message");
        let shared = &self.queue.shared;
        let mut st = shared.state.lock().unwrap();
        if st.closed {
            drop(st); // `Drop` takes the lock to give the room back
            return Err(ErrorKind::BrokenPipe.into());
        }
        st.queue.push_back(data.to_vec());
        self.len = 0; // the room is the writer's to give back
        shared.ready.notify_one();
        Ok(())
    }
}

impl Drop for InputPermit<'_> {
    fn drop(&mut self) {
        if self.len > 0 {
            self.queue.shared.state.lock().unwrap().bytes -= self.len;
        }
    }
}

impl Shared {
    /// The writer thread: messages in order, one at a time, with no lock held while writing.
    fn write_queued(&self, mut writer: Writer) {
        loop {
            let data = {
                let st = self.state.lock().unwrap();
                let mut st = self
                    .ready
                    .wait_while(st, |st| st.queue.is_empty() && !st.closed)
                    .unwrap();
                match st.queue.pop_front() {
                    Some(data) => data,
                    None => return,
                }
            };
            let res = writer.write_all(&data);
            let mut st = self.state.lock().unwrap();
            st.bytes -= data.len();
            if res.is_err() {
                st.closed = true;
                let lost: usize = st.queue.drain(..).map(|d| d.len()).sum();
                st.bytes -= lost;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    /// A queue into a socket whose far end reads only when the test does.
    fn queue() -> (InputQueue, UnixStream) {
        let (near, far) = UnixStream::pair().unwrap();
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        (InputQueue::new(Box::new(near), "in-test".into()), far)
    }

    fn put(q: &InputQueue, data: &[u8]) -> Result<()> {
        q.reserve(data.len())?.send(data)
    }

    #[test]
    fn a_full_queue_refuses_at_once_and_accepts_again_when_read() {
        let (q, mut far) = queue();
        let chunk = vec![b'x'; 1 << 20];
        let t0 = Instant::now();
        for _ in 0..4 {
            put(&q, &chunk).unwrap();
        }
        assert_eq!(put(&q, &chunk).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(t0.elapsed() < Duration::from_secs(2), "callers never wait");

        let mut got = vec![0; 4 << 20];
        far.read_exact(&mut got).unwrap();
        let t0 = Instant::now();
        while let Err(e) = put(&q, b"more") {
            assert_eq!(e.kind(), ErrorKind::WouldBlock);
            assert!(t0.elapsed() < Duration::from_secs(5), "room comes back");
            std::thread::sleep(Duration::from_millis(5));
        }
        far.read_exact(&mut got[..4]).unwrap();
        assert_eq!(&got[..4], b"more");
    }

    #[test]
    fn an_empty_queue_takes_a_message_over_the_limit() {
        let (q, _far) = queue();
        put(&q, &vec![0; MAX_QUEUED_INPUT + 1]).unwrap();
        assert_eq!(put(&q, b"x").unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    #[test]
    fn close_writes_what_is_queued_then_ends_the_input() {
        let (q, mut far) = queue();
        let sent = vec![b'x'; 1 << 20];
        put(&q, &sent).unwrap();
        put(&q, b"end").unwrap();
        q.close();
        assert_eq!(put(&q, b"late").unwrap_err().kind(), ErrorKind::BrokenPipe);
        let mut got = Vec::new();
        far.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), sent.len() + 3);
        assert!(got.ends_with(b"end"));
    }

    #[test]
    fn an_unsent_permit_gives_its_room_back() {
        let (q, _far) = queue();
        let permit = q.reserve(MAX_QUEUED_INPUT).unwrap();
        assert!(q.reserve(1).is_err());
        drop(permit);
        assert!(q.reserve(MAX_QUEUED_INPUT).is_ok());
    }

    #[test]
    fn a_dead_reader_closes_the_input() {
        let (q, far) = queue();
        drop(far);
        let t0 = Instant::now();
        while put(&q, b"x").is_ok() {
            assert!(t0.elapsed() < Duration::from_secs(5), "the error surfaces");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(put(&q, b"x").unwrap_err().kind(), ErrorKind::BrokenPipe);
    }
}
