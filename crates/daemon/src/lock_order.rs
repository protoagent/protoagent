//! Ranked mutexes for the daemon: debug builds check the lock order documented on `Registry`.
//!
//! Each `Ranked<T, R>` carries its rank as a const parameter. In debug builds every thread
//! keeps the ranks of the ranked locks it holds; taking a lock whose rank is not above every
//! held rank panics with both lock names, before blocking. Release builds compile the check
//! out: the wrapper is a plain `Mutex` and the guard a plain `MutexGuard`.
//!
//! A `Condvar` wait releases the lock while it blocks: `RankedGuard::wait` and
//! `RankedGuard::wait_timeout_while` drop the rank from the held set for the wait and put it
//! back once the lock is reacquired.

use std::ops::{Deref, DerefMut};
use std::sync::{
    Condvar, LockResult, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    WaitTimeoutResult,
};
use std::time::Duration;

/// `Manager::spawn_lock`
pub const SPAWN: u8 = 1;
/// `Registry::persist_lock`
pub const PERSIST: u8 = 2;
/// `Registry::sessions`
pub const SESSIONS: u8 = 3;
/// `Session::turn`
pub const TURN: u8 = 4;
/// `Session::info`
pub const INFO: u8 = 5;
/// `Session::child`
pub const CHILD: u8 = 6;
/// `Session::log`
pub const LOG: u8 = 7;
/// `Session::screen`
pub const SCREEN: u8 = 8;
/// `Session::feed`
pub const FEED: u8 = 9;
/// `Session::echo`
pub const ECHO: u8 = 10;
/// Leaves: `Session::asks`, `replies`, `scope`, `loop_scan`. Two leaves are never nested.
pub const LEAF: u8 = 11;
/// Condvar leaves: `Registry::exits`, `Registry::changes`, `PtyChild::done`. Never nested,
/// and no other ranked lock is taken under them.
pub const SIGNAL: u8 = 12;

/// The name of a rank, for the panic message.
pub fn rank_name(rank: u8) -> &'static str {
    match rank {
        SPAWN => "Manager::spawn_lock",
        PERSIST => "Registry::persist_lock",
        SESSIONS => "Registry::sessions",
        TURN => "Session::turn",
        INFO => "Session::info",
        CHILD => "Session::child",
        LOG => "Session::log",
        SCREEN => "Session::screen",
        FEED => "Session::feed",
        ECHO => "Session::echo",
        LEAF => "a Session leaf lock (asks/replies/scope/loop_scan)",
        SIGNAL => "a condvar leaf lock (Registry::exits/changes, PtyChild::done)",
        _ => "unknown rank",
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static HELD: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Panics if this thread holds a ranked lock whose rank is not below `rank`.
#[cfg(debug_assertions)]
fn check(rank: u8) {
    HELD.with(|h| {
        if let Some(&top) = h.borrow().iter().max() {
            assert!(
                top < rank,
                "lock order violated: taking {} while holding {} (see the `Registry` doc comment)",
                rank_name(rank),
                rank_name(top),
            );
        }
    });
}

/// Adds `rank` to this thread's held set.
#[cfg(debug_assertions)]
fn push(rank: u8) {
    HELD.with(|h| h.borrow_mut().push(rank));
}

/// Removes the latest entry of `rank` from this thread's held set.
#[cfg(debug_assertions)]
fn pop(rank: u8) {
    // guards may drop out of order: remove the latest entry of this rank
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        if let Some(i) = h.iter().rposition(|&r| r == rank) {
            h.remove(i);
        }
    });
}

/// A mutex with a place in the daemon lock order.
#[derive(Default)]
pub struct Ranked<T, const R: u8>(Mutex<T>);

impl<T, const R: u8> Ranked<T, R> {
    pub const fn new(v: T) -> Self {
        Ranked(Mutex::new(v))
    }

    /// `Mutex::lock`, checking the order first in debug builds.
    pub fn lock(&self) -> LockResult<RankedGuard<'_, T, R>> {
        #[cfg(debug_assertions)]
        check(R);
        let r = self.0.lock();
        #[cfg(debug_assertions)]
        push(R);
        match r {
            Ok(g) => Ok(RankedGuard::new(g)),
            Err(e) => Err(PoisonError::new(RankedGuard::new(e.into_inner()))),
        }
    }
}

/// The guard of a `Ranked` lock; drops its rank from the thread's held set.
pub struct RankedGuard<'a, T, const R: u8> {
    g: MutexGuard<'a, T>,
    rank: Held<R>,
}

/// The rank a guard holds: zero-sized, it leaves the held set when dropped (debug builds).
struct Held<const R: u8>;

#[cfg(debug_assertions)]
impl<const R: u8> Drop for Held<R> {
    fn drop(&mut self) {
        pop(R);
    }
}

impl<T, const R: u8> Deref for RankedGuard<'_, T, R> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.g
    }
}

impl<T, const R: u8> DerefMut for RankedGuard<'_, T, R> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.g
    }
}

impl<'a, T, const R: u8> RankedGuard<'a, T, R> {
    fn new(g: MutexGuard<'a, T>) -> Self {
        RankedGuard { g, rank: Held }
    }

    /// Runs a `Condvar` wait on the std guard. The lock is released during the wait, so the
    /// rank leaves the held set for it and returns once the lock is held again.
    fn waiting<X>(
        self,
        wait: impl FnOnce(MutexGuard<'a, T>) -> LockResult<(MutexGuard<'a, T>, X)>,
    ) -> LockResult<(Self, X)> {
        let RankedGuard { g, rank } = self;
        drop(rank);
        let r = wait(g);
        // the reacquire happened inside the wait: check the order as `lock` would
        #[cfg(debug_assertions)]
        {
            check(R);
            push(R);
        }
        match r {
            Ok((g, x)) => Ok((RankedGuard::new(g), x)),
            Err(e) => {
                let (g, x) = e.into_inner();
                Err(PoisonError::new((RankedGuard::new(g), x)))
            }
        }
    }

    /// `Condvar::wait` on this guard.
    pub fn wait(self, cv: &Condvar) -> LockResult<Self> {
        match self.waiting(|g| match cv.wait(g) {
            Ok(g) => Ok((g, ())),
            Err(e) => Err(PoisonError::new((e.into_inner(), ()))),
        }) {
            Ok((g, ())) => Ok(g),
            Err(e) => Err(PoisonError::new(e.into_inner().0)),
        }
    }

    /// `Condvar::wait_timeout_while` on this guard. The condition runs with the lock held, so
    /// the rank is in the held set while it runs: a lock it takes is checked against it.
    pub fn wait_timeout_while(
        self,
        cv: &Condvar,
        timeout: Duration,
        mut condition: impl FnMut(&mut T) -> bool,
    ) -> LockResult<(Self, WaitTimeoutResult)> {
        self.waiting(|g| {
            cv.wait_timeout_while(g, timeout, |v| {
                #[cfg(debug_assertions)]
                push(R);
                // pops the rank when the condition returns or unwinds
                let _held = Held::<R>;
                condition(v)
            })
        })
    }
}

/// A `RwLock` with a place in the daemon lock order (`read` and `write` both enforce rank `R`).
#[derive(Default)]
pub struct RankedRwLock<T, const R: u8>(RwLock<T>);

impl<T, const R: u8> RankedRwLock<T, R> {
    pub const fn new(v: T) -> Self {
        RankedRwLock(RwLock::new(v))
    }

    pub fn read(&self) -> LockResult<RankedReadGuard<'_, T, R>> {
        #[cfg(debug_assertions)]
        check(R);
        let r = self.0.read();
        #[cfg(debug_assertions)]
        push(R);
        match r {
            Ok(g) => Ok(RankedReadGuard { g, _rank: Held }),
            Err(e) => Err(PoisonError::new(RankedReadGuard {
                g: e.into_inner(),
                _rank: Held,
            })),
        }
    }

    pub fn write(&self) -> LockResult<RankedWriteGuard<'_, T, R>> {
        #[cfg(debug_assertions)]
        check(R);
        let r = self.0.write();
        #[cfg(debug_assertions)]
        push(R);
        match r {
            Ok(g) => Ok(RankedWriteGuard { g, _rank: Held }),
            Err(e) => Err(PoisonError::new(RankedWriteGuard {
                g: e.into_inner(),
                _rank: Held,
            })),
        }
    }
}

pub struct RankedReadGuard<'a, T, const R: u8> {
    g: RwLockReadGuard<'a, T>,
    _rank: Held<R>,
}

impl<T, const R: u8> Deref for RankedReadGuard<'_, T, R> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.g
    }
}

pub struct RankedWriteGuard<'a, T, const R: u8> {
    g: RwLockWriteGuard<'a, T>,
    _rank: Held<R>,
}

impl<T, const R: u8> Deref for RankedWriteGuard<'_, T, R> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.g
    }
}

impl<T, const R: u8> DerefMut for RankedWriteGuard<'_, T, R> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.g
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    #[test]
    fn in_order_passes_and_release_restores_the_stack() {
        let turn = Ranked::<u8, TURN>::new(0);
        let info = Ranked::<u8, INFO>::new(0);
        let log = Ranked::<u8, LOG>::new(0);
        {
            let _t = turn.lock().unwrap();
            let _i = info.lock().unwrap();
            let _l = log.lock().unwrap();
        }
        // all released: any order works again
        let _l = log.lock().unwrap();
        drop(_l);
        let _i = info.lock().unwrap();
    }

    #[test]
    fn out_of_order_drop_keeps_the_rest_held() {
        let turn = Ranked::<u8, TURN>::new(0);
        let info = Ranked::<u8, INFO>::new(0);
        let log = Ranked::<u8, LOG>::new(0);
        let t = turn.lock().unwrap();
        let l = log.lock().unwrap();
        drop(t);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _i = info.lock().unwrap();
        }));
        assert!(r.is_err(), "log is still held: info must panic");
        drop(l);
    }

    #[test]
    fn wait_releases_the_rank_and_takes_it_back() {
        use std::sync::Arc;
        let pair = Arc::new((Ranked::<bool, SIGNAL>::new(false), Condvar::new()));
        let p = Arc::clone(&pair);
        let t = std::thread::spawn(move || {
            *p.0.lock().unwrap() = true;
            p.1.notify_all();
        });
        let mut g = pair.0.lock().unwrap();
        while !*g {
            g = g.wait(&pair.1).unwrap();
        }
        t.join().unwrap();
        HELD.with(|h| assert_eq!(*h.borrow(), vec![SIGNAL], "held again after the wait"));
        drop(g);
        HELD.with(|h| assert!(h.borrow().is_empty()));
    }

    #[test]
    fn wait_timeout_while_keeps_outer_ranks_and_restores_its_own() {
        let sessions = Ranked::<(), SESSIONS>::new(());
        let pair = (Ranked::<u8, SIGNAL>::new(0), Condvar::new());
        let _s = sessions.lock().unwrap();
        let g = pair.0.lock().unwrap();
        let (g, r) = g
            .wait_timeout_while(&pair.1, Duration::from_millis(10), |v| *v == 0)
            .unwrap();
        assert!(r.timed_out());
        HELD.with(|h| assert_eq!(*h.borrow(), vec![SESSIONS, SIGNAL]));
        drop(g);
        HELD.with(|h| assert_eq!(*h.borrow(), vec![SESSIONS]));
    }

    #[test]
    fn the_condition_runs_with_the_rank_held() {
        let pair = (Ranked::<u8, SIGNAL>::new(0), Condvar::new());
        let g = pair.0.lock().unwrap();
        let mut seen = None;
        let _ = g
            .wait_timeout_while(&pair.1, Duration::ZERO, |_| {
                // the condition runs under the lock: its rank counts as held
                seen.get_or_insert_with(|| HELD.with(|h| h.borrow().clone()));
                false
            })
            .unwrap();
        assert_eq!(seen, Some(vec![SIGNAL]));
    }

    #[test]
    #[should_panic(
        expected = "taking Session::info while holding a condvar leaf lock (Registry::exits/changes, PtyChild::done)"
    )]
    fn a_lock_taken_in_the_condition_is_checked() {
        let pair = (Ranked::<u8, SIGNAL>::new(0), Condvar::new());
        let info = Ranked::<u8, INFO>::new(0);
        let g = pair.0.lock().unwrap();
        let _ = g.wait_timeout_while(&pair.1, Duration::ZERO, |_| {
            drop(info.lock().unwrap());
            false
        });
    }

    #[test]
    #[should_panic(expected = "taking Registry::sessions while holding Session::info")]
    fn registry_ranks_sit_above_session_ranks() {
        let info = Ranked::<u8, INFO>::new(0);
        let sessions = Ranked::<u8, SESSIONS>::new(0);
        let _i = info.lock().unwrap();
        let _s = sessions.lock().unwrap();
    }

    #[test]
    #[should_panic(expected = "taking Session::turn while holding Session::info")]
    fn out_of_order_panics_with_both_names() {
        let turn = Ranked::<u8, TURN>::new(0);
        let info = Ranked::<u8, INFO>::new(0);
        let _i = info.lock().unwrap();
        let _t = turn.lock().unwrap();
    }

    #[test]
    #[should_panic(expected = "taking Session::info while holding Session::info")]
    fn same_rank_twice_panics() {
        let a = Ranked::<u8, INFO>::new(0);
        let b = Ranked::<u8, INFO>::new(0);
        let _a = a.lock().unwrap();
        let _b = b.lock().unwrap();
    }

    #[test]
    fn rwlock_in_order_read_and_write_release_rank() {
        let sessions = RankedRwLock::<u8, SESSIONS>::new(1);
        let info = Ranked::<u8, INFO>::new(2);
        {
            let r = sessions.read().unwrap();
            assert_eq!(*r, 1);
            let _i = info.lock().unwrap();
        }
        {
            let mut w = sessions.write().unwrap();
            *w = 3;
            let _i = info.lock().unwrap();
        }
        assert_eq!(*sessions.read().unwrap(), 3);
        HELD.with(|h| assert!(h.borrow().is_empty()));
    }

    #[test]
    #[should_panic(expected = "taking Registry::sessions while holding Registry::sessions")]
    fn rwlock_read_then_write_same_rank_panics() {
        let sessions = RankedRwLock::<u8, SESSIONS>::new(1);
        let _r = sessions.read().unwrap();
        let _w = sessions.write().unwrap();
    }
}
