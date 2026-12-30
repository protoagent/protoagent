//! Input queue of a session: bytes for the agent's PTY or stdin pipe, multiplexed across all
//! sessions by one lazily-started shared `"input-mux"` thread backed by `nix::poll::poll` and a
//! non-blocking wake pipe. An agent that stops reading its input blocks nothing else: callers
//! (the event loop, RPC workers, the PTY reader) only queue and never wait, and one session's
//! full fd never stalls writes to another session.

use std::collections::{HashMap, VecDeque};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Input bytes a session holds for an agent that is not reading. One message is accepted into
/// an empty queue whatever its size (a frame is at most `MAX_FRAME`), so nothing a client can
/// send is refused for good.
pub const MAX_QUEUED_INPUT: usize = 4 << 20;

/// The most the mux thread drains or writes for one session per `poll` turn, so a large paste
/// cannot starve other sessions and room comes back in steady steps.
const WRITE_CHUNK: usize = 64 << 10;

/// Retry interval when `poll` reports `POLLNVAL` on a still-open fd (e.g. macOS PTYs).
const NVAL_RETRY_MS: u16 = 5;

static NEXT_QUEUE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct State {
    /// One run of bytes, not a list of messages: many tiny ones cost no more than their bytes.
    queue: VecDeque<u8>,
    /// Bytes reserved, queued or being written.
    bytes: usize,
    /// No more input is accepted; what is queued is still written.
    closed: bool,
    /// The session is over: what is queued has no reader left.
    abandoned: bool,
    /// The session has been registered with the mux thread.
    started: bool,
    /// A wake notification for this session is already in flight or pending in the mux inbox.
    /// Prevents duplicate wake entries and bounds inbox memory by active session count.
    notified: bool,
    /// When the mux last observed `WouldBlock` with remaining queued bytes; `None` once progress
    /// resumes or the queue drains empty.
    stalled_since: Option<Instant>,
    /// `None` once the mux thread took ownership of the fd, or `close` dropped it before start.
    file: Option<std::fs::File>,
}

struct Shared {
    id: u64,
    state: Mutex<State>,
}

impl Shared {
    fn new(file: std::fs::File) -> Self {
        Self {
            id: NEXT_QUEUE_ID.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(State {
                file: Some(file),
                ..State::default()
            }),
        }
    }
}

struct MuxEntry {
    id: u64,
    file: std::fs::File,
    shared: Arc<Shared>,
    /// Bytes drained from `State::queue` that have not yet been written to `file`.
    buf: Vec<u8>,
    /// Read offset into `buf`.
    pos: usize,
    /// Cached copy of `State::closed`.
    closed: bool,
    /// True once `poll` returned `POLLNVAL` for this still-open fd; falls back to paced retries.
    nval: bool,
    /// When `write_entry` first observed `WouldBlock` with unsent bytes still buffered.
    stalled_since: Option<Instant>,
}

fn fill_buf(buf: &mut Vec<u8>, pos: &mut usize, queue: &mut VecDeque<u8>, max: usize) {
    debug_assert!(*pos >= buf.len());
    let n = queue.len().min(max);
    if n == 0 {
        return;
    }
    buf.clear();
    *pos = 0;
    buf.extend(queue.drain(..n));
    if queue.is_empty() && queue.capacity() > WRITE_CHUNK {
        *queue = VecDeque::new(); // a large paste does not stay allocated
    }
}

impl MuxEntry {
    fn has_data(&self) -> bool {
        self.pos < self.buf.len()
    }

    fn clear_buf(&mut self) {
        self.buf.clear();
        self.pos = 0;
    }
}

#[derive(Default)]
struct Inbox {
    register: Vec<MuxEntry>,
    dirty: Vec<u64>,
    #[cfg(test)]
    shutdown: bool,
}

/// Multiplexes writes for all active [`InputQueue`]s onto a single `"input-mux"` thread backed by
/// `nix::poll::poll` and a non-blocking wake pipe.
///
/// Lock order (all leaf mutexes, never nested):
/// - `Shared::state` is never held while locking `Inbox` or `wake_tx`.
/// - `Inbox` is never held while locking `Shared::state` or `wake_tx`.
/// - `wake_tx` is never held while locking anything else.
struct InputMux {
    inbox: Arc<Mutex<Inbox>>,
    wake_tx: Mutex<std::io::PipeWriter>,
    #[cfg(test)]
    active: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    thread_id: std::thread::ThreadId,
    #[cfg(test)]
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

static INPUT_MUX: OnceLock<Arc<InputMux>> = OnceLock::new();

fn global_input_mux() -> Result<Arc<InputMux>> {
    if let Some(mux) = INPUT_MUX.get() {
        return Ok(Arc::clone(mux));
    }
    static INIT: Mutex<()> = Mutex::new(());
    let _guard = INIT.lock().unwrap();
    if let Some(mux) = INPUT_MUX.get() {
        return Ok(Arc::clone(mux));
    }
    let mux = Arc::new(InputMux::start()?);
    let _ = INPUT_MUX.set(Arc::clone(&mux));
    Ok(mux)
}

impl InputMux {
    fn start() -> Result<Self> {
        Self::start_named("input-mux")
    }

    fn start_named(thread_name: &str) -> Result<Self> {
        let (mut wake_rx, wake_tx) = std::io::pipe()?;
        crate::pty::set_nonblocking(&wake_rx)?;
        crate::pty::set_nonblocking(&wake_tx)?;
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let loop_inbox = Arc::clone(&inbox);
        #[cfg(test)]
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let active_loop = Arc::clone(&active);
        let (tid_tx, tid_rx) = crossbeam_channel::bounded(1);

        let handle = std::thread::Builder::new()
            .name(thread_name.into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let _ = tid_tx.send(std::thread::current().id());
                Self::run(
                    &mut wake_rx,
                    loop_inbox,
                    #[cfg(test)]
                    active_loop,
                );
            })?;

        let thread_id = tid_rx
            .recv()
            .map_err(|_| Error::new(ErrorKind::BrokenPipe, "input-mux failed to start"))?;
        #[cfg(not(test))]
        {
            let _ = thread_id;
            drop(handle);
        }

        Ok(Self {
            inbox,
            wake_tx: Mutex::new(wake_tx),
            #[cfg(test)]
            active,
            #[cfg(test)]
            thread_id,
            #[cfg(test)]
            join: Mutex::new(Some(handle)),
        })
    }

    fn register(&self, entry: MuxEntry) {
        self.inbox.lock().unwrap().register.push(entry);
        self.wake();
    }

    fn notify(&self, id: u64) {
        self.inbox.lock().unwrap().dirty.push(id);
        self.wake();
    }

    fn wake(&self) {
        let mut tx = self.wake_tx.lock().unwrap();
        loop {
            match tx.write(&[1]) {
                Ok(_) => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // WouldBlock means unread wake bytes are already queued; other errors mean the
                // mux thread has exited.
                Err(_) => return,
            }
        }
    }

    fn drain_wake(wake_rx: &mut std::io::PipeReader) {
        let mut discard = [0u8; 64];
        loop {
            match wake_rx.read(&mut discard) {
                Ok(0) => return,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return,
            }
        }
    }

    /// Refreshes `entry` from `Shared::state` after a wake notification. Returns `false` if the
    /// entry should be dropped from the mux (abandoned, or closed with nothing left to write).
    fn sync_entry(entry: &mut MuxEntry) -> bool {
        let mut st = entry.shared.state.lock().unwrap();
        // Clear `notified` before inspecting state so any concurrent caller that locks after us
        // will enqueue another wake, while any caller that locked before us already mutated `st`.
        st.notified = false;
        if st.abandoned {
            st.bytes -= entry.buf.len().saturating_sub(entry.pos) + st.queue.len();
            st.queue = VecDeque::new();
            st.stalled_since = None;
            entry.buf.clear();
            entry.pos = 0;
            entry.stalled_since = None;
            return false;
        }
        entry.closed = st.closed;
        if entry.pos >= entry.buf.len() && !st.queue.is_empty() {
            fill_buf(&mut entry.buf, &mut entry.pos, &mut st.queue, WRITE_CHUNK);
        }
        entry.pos < entry.buf.len() || !entry.closed
    }

    /// Marks `entry` closed on a write error, `Ok(0)`, or peer hangup and releases queued bytes.
    fn fail_entry(entry: &mut MuxEntry, total_written: usize) {
        let mut st = entry.shared.state.lock().unwrap();
        st.closed = true;
        st.bytes -= total_written + entry.buf.len().saturating_sub(entry.pos) + st.queue.len();
        st.queue = VecDeque::new();
        st.stalled_since = None;
        entry.buf.clear();
        entry.pos = 0;
        entry.stalled_since = None;
    }

    /// Writes up to `WRITE_CHUNK` bytes for `entry` without blocking. Returns `false` once the
    /// entry is abandoned, hit a fatal write error, or finished draining after `close()`.
    fn write_entry(entry: &mut MuxEntry) -> bool {
        let mut budget = WRITE_CHUNK;
        let mut total_written = 0usize;
        while budget > 0 {
            if !entry.has_data() {
                let mut st = entry.shared.state.lock().unwrap();
                st.bytes -= total_written;
                total_written = 0;
                if st.abandoned {
                    st.bytes -= st.queue.len();
                    st.queue = VecDeque::new();
                    st.stalled_since = None;
                    entry.buf.clear();
                    entry.pos = 0;
                    entry.stalled_since = None;
                    return false;
                }
                entry.closed = st.closed;
                fill_buf(
                    &mut entry.buf,
                    &mut entry.pos,
                    &mut st.queue,
                    WRITE_CHUNK.min(budget),
                );
                if entry.pos >= entry.buf.len() {
                    entry.stalled_since = None;
                    st.stalled_since = None;
                    return !entry.closed;
                }
            }
            let end = entry.buf.len().min(entry.pos + budget);
            match entry.file.write(&entry.buf[entry.pos..end]) {
                Ok(0) => {
                    Self::fail_entry(entry, total_written);
                    return false;
                }
                Ok(n) => {
                    entry.pos += n;
                    total_written += n;
                    budget -= n;
                    entry.stalled_since = None;
                    if entry.pos == entry.buf.len() {
                        entry.clear_buf();
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let since = entry
                        .has_data()
                        .then(|| *entry.stalled_since.get_or_insert_with(Instant::now));
                    let mut st = entry.shared.state.lock().unwrap();
                    if total_written > 0 {
                        st.bytes -= total_written;
                    }
                    st.stalled_since = since;
                    return true;
                }
                Err(_) => {
                    Self::fail_entry(entry, total_written);
                    return false;
                }
            }
        }
        let mut st = entry.shared.state.lock().unwrap();
        st.bytes -= total_written;
        if total_written > 0 {
            entry.stalled_since = None;
            st.stalled_since = None;
        }
        if st.abandoned {
            st.bytes -= entry.buf.len().saturating_sub(entry.pos) + st.queue.len();
            st.queue = VecDeque::new();
            st.stalled_since = None;
            entry.buf.clear();
            entry.pos = 0;
            entry.stalled_since = None;
            return false;
        }
        entry.closed = st.closed;
        if entry.pos >= entry.buf.len() && !st.queue.is_empty() {
            // Refill so `has_data()` stays true and the next `poll()` requests `POLLOUT`.
            fill_buf(&mut entry.buf, &mut entry.pos, &mut st.queue, WRITE_CHUNK);
        }
        if entry.has_data() {
            // Record stall timestamp before returning to `poll(POLLOUT)`: if the kernel buffer
            // filled on the exact last byte of `WRITE_CHUNK`, `poll` blocks without returning
            // `WouldBlock`. Progress on the next writable turn resets it.
            let since = *entry.stalled_since.get_or_insert_with(Instant::now);
            st.stalled_since = Some(since);
        } else {
            entry.stalled_since = None;
            st.stalled_since = None;
        }
        entry.pos < entry.buf.len() || !entry.closed
    }

    fn remove_entry(
        entries: &mut Vec<MuxEntry>,
        index: &mut HashMap<u64, usize>,
        idx: usize,
        #[cfg(test)] active: &std::sync::atomic::AtomicUsize,
    ) {
        let removed = entries.swap_remove(idx);
        index.remove(&removed.id);
        if idx < entries.len() {
            index.insert(entries[idx].id, idx);
        }
        #[cfg(test)]
        active.store(entries.len(), Ordering::Release);
    }

    fn process_entry(
        entries: &mut Vec<MuxEntry>,
        index: &mut HashMap<u64, usize>,
        idx: usize,
        #[cfg(test)] active: &std::sync::atomic::AtomicUsize,
    ) {
        let keep = if !Self::sync_entry(&mut entries[idx]) {
            false
        } else if entries[idx].has_data() {
            Self::write_entry(&mut entries[idx])
        } else {
            true
        };
        if !keep {
            Self::remove_entry(
                entries,
                index,
                idx,
                #[cfg(test)]
                active,
            );
        }
    }

    fn run(
        wake_rx: &mut std::io::PipeReader,
        inbox: Arc<Mutex<Inbox>>,
        #[cfg(test)] active: Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
        let mut entries: Vec<MuxEntry> = Vec::new();
        let mut index: HashMap<u64, usize> = HashMap::new();
        let mut ready: Vec<(usize, bool, bool)> = Vec::new();
        let mut nval_retry: Vec<u64> = Vec::new();
        let mut new_entries: Vec<MuxEntry> = Vec::new();
        let mut dirty_ids: Vec<u64> = Vec::new();
        let mut last_nval_try = Instant::now();
        #[cfg(test)]
        let mut shutdown = false;

        loop {
            let wake_ready;
            let timed_out;
            ready.clear();
            nval_retry.clear();
            {
                let mut fds = Vec::with_capacity(1 + entries.len());
                let mut polled_indices = Vec::with_capacity(entries.len());
                fds.push(PollFd::new(wake_rx.as_fd(), PollFlags::POLLIN));
                for (idx, entry) in entries.iter().enumerate() {
                    if entry.nval {
                        if entry.has_data() {
                            nval_retry.push(entry.id);
                        }
                        continue;
                    }
                    let events = if entry.has_data() {
                        PollFlags::POLLOUT
                    } else {
                        PollFlags::empty()
                    };
                    fds.push(PollFd::new(entry.file.as_fd(), events));
                    polled_indices.push(idx);
                }
                let timeout = if nval_retry.is_empty() {
                    PollTimeout::NONE
                } else {
                    PollTimeout::from(NVAL_RETRY_MS)
                };
                match poll(&mut fds, timeout) {
                    Ok(n) => timed_out = n == 0,
                    Err(nix::errno::Errno::EINTR) => continue,
                    Err(nix::errno::Errno::ENOMEM) => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                }
                wake_ready = fds[0].revents().is_some_and(|r| {
                    r.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                });
                for (fd, &idx) in fds[1..].iter().zip(&polled_indices) {
                    if let Some(rev) = fd.revents() {
                        let is_nval = rev.contains(PollFlags::POLLNVAL);
                        let is_hangup = rev.intersects(PollFlags::POLLHUP | PollFlags::POLLERR);
                        if is_nval || is_hangup || rev.contains(PollFlags::POLLOUT) {
                            ready.push((idx, is_nval, is_hangup));
                        }
                    }
                }
            }

            // Iterate in reverse so `swap_remove` never invalidates earlier indices.
            for (idx, is_nval, is_hangup) in ready.iter().copied().rev() {
                if is_nval {
                    entries[idx].nval = true;
                }
                let keep = if is_hangup {
                    Self::fail_entry(&mut entries[idx], 0);
                    false
                } else if entries[idx].has_data() {
                    Self::write_entry(&mut entries[idx])
                } else {
                    true
                };
                if !keep {
                    Self::remove_entry(
                        &mut entries,
                        &mut index,
                        idx,
                        #[cfg(test)]
                        &active,
                    );
                }
            }

            if !nval_retry.is_empty()
                && (timed_out
                    || last_nval_try.elapsed() >= Duration::from_millis(NVAL_RETRY_MS.into()))
            {
                last_nval_try = Instant::now();
                for id in nval_retry.drain(..) {
                    if let Some(&idx) = index.get(&id) {
                        if entries[idx].has_data() && !Self::write_entry(&mut entries[idx]) {
                            Self::remove_entry(
                                &mut entries,
                                &mut index,
                                idx,
                                #[cfg(test)]
                                &active,
                            );
                        }
                    }
                }
            }

            if wake_ready {
                Self::drain_wake(wake_rx);
                {
                    let mut guard = inbox.lock().unwrap();
                    std::mem::swap(&mut new_entries, &mut guard.register);
                    std::mem::swap(&mut dirty_ids, &mut guard.dirty);
                    #[cfg(test)]
                    {
                        shutdown = guard.shutdown;
                    }
                }
                for entry in new_entries.drain(..) {
                    let idx = entries.len();
                    index.insert(entry.id, idx);
                    entries.push(entry);
                    #[cfg(test)]
                    active.store(entries.len(), Ordering::Release);
                    Self::process_entry(
                        &mut entries,
                        &mut index,
                        idx,
                        #[cfg(test)]
                        &active,
                    );
                }
                for id in dirty_ids.drain(..) {
                    if let Some(&idx) = index.get(&id) {
                        Self::process_entry(
                            &mut entries,
                            &mut index,
                            idx,
                            #[cfg(test)]
                            &active,
                        );
                    }
                }
            }

            #[cfg(test)]
            if shutdown && entries.is_empty() {
                break;
            }
        }
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn shutdown_and_join(&self) {
        self.inbox.lock().unwrap().shutdown = true;
        self.wake();
        if let Some(handle) = self.join.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

/// The sending side; the session registers with the shared `"input-mux"` thread on the first
/// input and leaves it on `close` (after queued bytes are written), on drop, or on a write error
/// or hangup (the agent is gone).
pub struct InputQueue {
    shared: Arc<Shared>,
    mux: OnceLock<Arc<InputMux>>,
}

/// Room for one message. Taken before the caller records the input as given, so a refusal
/// leaves no trace; dropped unsent, it gives the room back.
#[must_use = "a permit writes nothing until `send`"]
pub struct InputPermit<'a> {
    queue: &'a InputQueue,
    len: usize,
}

impl InputQueue {
    pub fn new(file: std::fs::File) -> Self {
        Self {
            shared: Arc::new(Shared::new(file)),
            mux: OnceLock::new(),
        }
    }

    #[cfg(test)]
    fn new_with_mux(file: std::fs::File, mux: Arc<InputMux>) -> Self {
        let once = OnceLock::new();
        let _ = once.set(mux);
        Self {
            shared: Arc::new(Shared::new(file)),
            mux: once,
        }
    }

    /// Room for `len` bytes, without waiting: `BrokenPipe` once the input is closed,
    /// `WouldBlock` for what can pass (the agent is too far behind, or the system has no thread
    /// to give right now), so the caller may try again.
    pub fn reserve(&self, len: usize) -> Result<InputPermit<'_>> {
        self.reserve_up_to(len, MAX_QUEUED_INPUT)
    }

    /// Room for `len` bytes subject to `cap` (clamped at [`MAX_QUEUED_INPUT`]). Preserves the
    /// empty-queue bypass so a single large frame (e.g. a `HostReply`) into an empty queue is
    /// never refused permanently.
    pub fn reserve_up_to(&self, len: usize, cap: usize) -> Result<InputPermit<'_>> {
        let cap = cap.min(MAX_QUEUED_INPUT);
        self.reserve_with(len, cap, || match self.mux.get() {
            Some(mux) => Ok(Arc::clone(mux)),
            None => global_input_mux(),
        })
    }

    /// Timestamp when the mux first observed `WouldBlock` with unsent bytes buffered, or `None`
    /// if the queue is empty or making progress.
    pub fn stalled_since(&self) -> Option<Instant> {
        self.shared.state.lock().unwrap().stalled_since
    }

    /// Bytes currently reserved, queued, or being written for this session.
    pub fn queued_bytes(&self) -> usize {
        self.shared.state.lock().unwrap().bytes
    }

    fn reserve_with(
        &self,
        len: usize,
        cap: usize,
        start: impl FnOnce() -> Result<Arc<InputMux>>,
    ) -> Result<InputPermit<'_>> {
        let mut to_register = None;
        let id = self.shared.id;
        {
            let mut st = self.shared.state.lock().unwrap();
            if st.closed {
                return Err(ErrorKind::BrokenPipe.into());
            }
            if st.bytes > 0 && st.bytes.saturating_add(len) > cap {
                return Err(Error::new(
                    ErrorKind::WouldBlock,
                    "the agent is not reading its input",
                ));
            }
            if !st.started {
                let Some(file) = st.file.as_ref() else {
                    st.closed = true;
                    return Err(ErrorKind::BrokenPipe.into());
                };
                crate::pty::set_nonblocking(file)?;
                let mux = start().map_err(|e| {
                    Error::new(
                        ErrorKind::WouldBlock,
                        format!("cannot start the thread that writes the agent's input: {e}"),
                    )
                })?;
                let Some(file) = st.file.take() else {
                    st.closed = true;
                    return Err(ErrorKind::BrokenPipe.into());
                };
                let _ = self.mux.set(Arc::clone(&mux));
                st.started = true;
                // Registration itself inspects `State` immediately, so suppress redundant wakes
                // until the mux processes the new entry and clears `notified`.
                st.notified = true;
                to_register = Some((mux, file));
            }
            st.bytes += len;
        }
        if let Some((mux, file)) = to_register {
            mux.register(MuxEntry {
                id,
                file,
                shared: Arc::clone(&self.shared),
                buf: Vec::new(),
                pos: 0,
                closed: false,
                nval: false,
                stalled_since: None,
            });
        }
        Ok(InputPermit { queue: self, len })
    }

    /// Counts who holds the queue: its owner and the mux thread.
    #[cfg(test)]
    pub(crate) fn alive(&self) -> impl Fn() -> usize {
        let shared = Arc::downgrade(&self.shared);
        move || shared.strong_count()
    }

    /// Ends the input: the fd is dropped after everything queued is written.
    pub fn close(&self) {
        let need_wake = {
            let mut st = self.shared.state.lock().unwrap();
            st.closed = true;
            if !st.started {
                st.file = None;
                false
            } else if !st.notified {
                st.notified = true;
                true
            } else {
                false
            }
        };
        if need_wake {
            self.notify_mux();
        }
    }

    fn notify_mux(&self) {
        if let Some(mux) = self.mux.get() {
            mux.notify(self.shared.id);
        }
    }
}

impl Drop for InputQueue {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().abandoned = true;
        self.close();
    }
}

impl InputPermit<'_> {
    /// Queues `data` whole and in order; `BrokenPipe` if the input closed meanwhile.
    pub fn send(mut self, data: &[u8]) -> Result<()> {
        debug_assert_eq!(data.len(), self.len, "a permit is for one message");
        let need_wake = {
            let mut st = self.queue.shared.state.lock().unwrap();
            if st.closed {
                drop(st); // `Drop` takes the lock to give the room back
                return Err(ErrorKind::BrokenPipe.into());
            }
            st.queue.extend(data);
            self.len = 0; // the room is the mux's to give back
            if st.started && !st.notified {
                st.notified = true;
                true
            } else {
                false
            }
        };
        if need_wake {
            self.queue.notify_mux();
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    /// A queue into a socket whose far end reads only when the test does.
    fn queue() -> (InputQueue, UnixStream) {
        let (near, far) = UnixStream::pair().unwrap();
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let file = std::fs::File::from(OwnedFd::from(near));
        (InputQueue::new(file), far)
    }

    fn queue_on(mux: &Arc<InputMux>) -> (InputQueue, UnixStream) {
        let (near, far) = UnixStream::pair().unwrap();
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let file = std::fs::File::from(OwnedFd::from(near));
        (InputQueue::new_with_mux(file, Arc::clone(mux)), far)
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
        put(&q, &vec![0; MAX_QUEUED_INPUT + (1 << 20)]).unwrap();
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

    #[test]
    fn tiny_messages_take_no_more_than_their_bytes() {
        let (q, _far) = queue();
        put(&q, &vec![0; 1 << 20]).unwrap(); // the mux is stuck behind this
        for _ in 0..100_000 {
            put(&q, b"").unwrap();
        }
        let mut taken = 0;
        while put(&q, b"x").is_ok() {
            taken += 1;
        }
        assert!(taken <= MAX_QUEUED_INPUT, "{taken} bytes taken");
        let held = q.shared.state.lock().unwrap().queue.capacity();
        assert!(held <= 2 * MAX_QUEUED_INPUT, "{held} bytes held");
    }

    #[test]
    fn a_thread_that_did_not_start_is_tried_again() {
        let (q, mut far) = queue();
        let refused = q.reserve_with(1, MAX_QUEUED_INPUT, || {
            Err(Error::from_raw_os_error(libc::EAGAIN))
        });
        assert_eq!(refused.err().unwrap().kind(), ErrorKind::WouldBlock);
        put(&q, b"x").unwrap();
        far.read_exact(&mut [0]).unwrap();
        assert_eq!(q.shared.state.lock().unwrap().queue.len(), 0);
    }

    #[test]
    fn the_end_of_the_session_ends_a_waiting_writer() {
        let (q, _far) = queue();
        // Fill the socket buffer and queue so the mux is waiting on POLLOUT.
        let chunk = vec![b'x'; 1 << 20];
        while put(&q, &chunk).is_ok() {}
        let alive = q.alive();
        drop(q);
        let t0 = Instant::now();
        while alive() > 0 {
            assert!(t0.elapsed() < Duration::from_secs(5), "the writer leaked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn multiple_sessions_share_one_input_mux_thread() {
        let mut sessions = Vec::new();
        for i in 0..8u8 {
            let (q, mut far) = queue();
            put(&q, &[i; 64]).unwrap();
            let mut got = [0u8; 64];
            far.read_exact(&mut got).unwrap();
            assert_eq!(got, [i; 64]);
            sessions.push((q, far));
        }

        let first_tid = sessions[0]
            .0
            .mux
            .get()
            .expect("global mux initialized")
            .thread_id;
        for (q, _) in &sessions[1..] {
            let mux = q.mux.get().expect("session registered on global mux");
            assert_eq!(mux.thread_id, first_tid);
            assert!(Arc::ptr_eq(
                mux,
                sessions[0].0.mux.get().expect("global mux")
            ));
        }

        if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
            let count = tasks
                .filter_map(|e| e.ok())
                .filter(|e| {
                    std::fs::read_to_string(e.path().join("comm"))
                        .map(|c| c.trim() == "input-mux")
                        .unwrap_or(false)
                })
                .count();
            assert_eq!(count, 1, "expected exactly one input-mux thread");
        }
    }

    #[test]
    fn a_blocked_session_does_not_block_writes_to_other_sessions() {
        let mux = Arc::new(InputMux::start_named("input-mux-test").expect("start input-mux"));
        let (blocked_q, mut blocked_far) = queue_on(&mux);
        let (fast_q, mut fast_far) = queue_on(&mux);

        // Fill blocked_q completely so its fd stays stalled on POLLOUT.
        let chunk = vec![b'b'; 256 << 10];
        let mut blocked_total = 0usize;
        while put(&blocked_q, &chunk).is_ok() {
            blocked_total += chunk.len();
        }
        assert!(blocked_total >= MAX_QUEUED_INPUT);

        // Fast session must still deliver ordered writes promptly while blocked_q is stalled.
        let t0 = Instant::now();
        for seq in 0..64u32 {
            let msg = format!("msg-{seq:04}\n");
            put(&fast_q, msg.as_bytes()).unwrap();
            let mut got = vec![0u8; msg.len()];
            fast_far.read_exact(&mut got).unwrap();
            assert_eq!(got, msg.as_bytes());
        }
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "blocked session stalled fast session"
        );

        // Once the blocked session's peer reads, every queued byte arrives intact.
        blocked_q.close();
        let mut drained = Vec::new();
        blocked_far.read_to_end(&mut drained).unwrap();
        assert_eq!(drained.len(), blocked_total);
        assert!(drained.iter().all(|&b| b == b'b'));

        fast_q.close();
        mux.shutdown_and_join();
        assert_eq!(mux.active_count(), 0);
    }

    #[test]
    fn closed_and_dropped_sessions_clean_up_without_leaks() {
        let mux = Arc::new(InputMux::start_named("input-mux-test").expect("start input-mux"));

        // 1. Graceful close after queued bytes drain.
        let (q1, mut far1) = queue_on(&mux);
        let alive1 = q1.alive();
        put(&q1, b"drain-me").unwrap();
        q1.close();
        let mut got1 = Vec::new();
        far1.read_to_end(&mut got1).unwrap();
        assert_eq!(got1, b"drain-me");
        let t0 = Instant::now();
        while alive1() > 1 {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(q1);
        assert_eq!(alive1(), 0);

        // 2. Dropped while stalled on a full fd.
        let (q2, _far2) = queue_on(&mux);
        let alive2 = q2.alive();
        let chunk = vec![b'x'; 256 << 10];
        while put(&q2, &chunk).is_ok() {}
        drop(q2);
        let t0 = Instant::now();
        while alive2() > 0 {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }

        // 3. Peer disappears before writes complete.
        let (q3, far3) = queue_on(&mux);
        let alive3 = q3.alive();
        drop(far3);
        let t0 = Instant::now();
        while put(&q3, b"z").is_ok() {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        while alive3() > 1 {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(q3);
        assert_eq!(alive3(), 0);

        // 4. Closed before first write (never registered).
        let (q4, _far4) = queue_on(&mux);
        q4.close();
        drop(q4);

        let t0 = Instant::now();
        while mux.active_count() != 0 {
            assert!(t0.elapsed() < Duration::from_secs(5), "mux leaked entries");
            std::thread::sleep(Duration::from_millis(5));
        }
        mux.shutdown_and_join();
    }

    #[test]
    fn reserve_up_to_enforces_soft_limit_while_reserving_headroom_for_control() {
        let (q, mut far) = queue();
        let soft_cap = MAX_QUEUED_INPUT / 2; // 2 MiB user soft limit
        let first = vec![b'u'; soft_cap];
        // Hold permits across cap assertions so `input-mux` cannot drain into the pipe buffer mid-test.
        let r1 = q.reserve_up_to(first.len(), soft_cap).unwrap();
        // User writes past 2 MiB fail immediately with WouldBlock.
        assert_eq!(
            q.reserve_up_to(1, soft_cap)
                .err()
                .expect("expected WouldBlock above soft cap")
                .kind(),
            ErrorKind::WouldBlock
        );
        // Control replies can still use the reserved upper 2 MiB up to 4 MiB.
        let ctrl = vec![b'c'; soft_cap];
        let r2 = q.reserve_up_to(ctrl.len(), MAX_QUEUED_INPUT).unwrap();
        // Full 4 MiB refuses even control replies.
        assert_eq!(
            q.reserve_up_to(1, MAX_QUEUED_INPUT)
                .err()
                .expect("expected WouldBlock at hard cap")
                .kind(),
            ErrorKind::WouldBlock
        );
        r1.send(&first).unwrap();
        r2.send(&ctrl).unwrap();
        q.close();
        let mut got = Vec::new();
        far.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), MAX_QUEUED_INPUT);
        assert!(got[..soft_cap].iter().all(|&b| b == b'u'));
        assert!(got[soft_cap..].iter().all(|&b| b == b'c'));
    }

    #[test]
    fn stalled_since_sets_on_backpressure_and_clears_when_drained() {
        let mux = Arc::new(InputMux::start_named("input-mux-stall").expect("start input-mux"));
        let (q, mut far) = queue_on(&mux);
        assert!(q.stalled_since().is_none());

        let chunk = vec![b's'; 256 << 10];
        let mut sent = 0usize;
        while let Ok(p) = q.reserve(chunk.len()) {
            p.send(&chunk).unwrap();
            sent += chunk.len();
        }
        let t0 = Instant::now();
        while q.stalled_since().is_none() {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "expected stalled_since to be recorded when peer stops reading"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Drain the peer; stalled_since must clear.
        let mut got = vec![0u8; sent];
        far.read_exact(&mut got).unwrap();
        let t0 = Instant::now();
        while q.stalled_since().is_some() {
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "expected stalled_since to clear once peer drained"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        q.close();
        mux.shutdown_and_join();
    }
}
