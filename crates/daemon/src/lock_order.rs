//! Ranked mutexes for `Session`: debug builds check the lock order documented on `Registry`.
//!
//! Each `Ranked<T, R>` carries its rank as a const parameter. In debug builds every thread
//! keeps the ranks of the ranked locks it holds; taking a lock whose rank is not above every
//! held rank panics with both lock names, before blocking. Release builds compile the check
//! out: the wrapper is a plain `Mutex` and the guard a plain `MutexGuard`.

use std::ops::{Deref, DerefMut};
use std::sync::{LockResult, Mutex, MutexGuard, PoisonError};

/// `Session::turn`
pub const TURN: u8 = 1;
/// `Session::info`
pub const INFO: u8 = 2;
/// `Session::child`
pub const CHILD: u8 = 3;
/// `Session::log`
pub const LOG: u8 = 4;
/// `Session::screen`
pub const SCREEN: u8 = 5;
/// `Session::feed`
pub const FEED: u8 = 6;
/// `Session::echo`
pub const ECHO: u8 = 7;
/// Leaves: `Session::asks`, `replies`, `scope`, `loop_scan`. Two leaves are never nested.
pub const LEAF: u8 = 8;

/// The name of a rank, for the panic message.
pub fn rank_name(rank: u8) -> &'static str {
    match rank {
        TURN => "Session::turn",
        INFO => "Session::info",
        CHILD => "Session::child",
        LOG => "Session::log",
        SCREEN => "Session::screen",
        FEED => "Session::feed",
        ECHO => "Session::echo",
        LEAF => "a Session leaf lock (asks/replies/scope/loop_scan)",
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

/// A mutex with a place in the `Session` lock order.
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
        HELD.with(|h| h.borrow_mut().push(R));
        match r {
            Ok(g) => Ok(RankedGuard(g)),
            Err(e) => Err(PoisonError::new(RankedGuard(e.into_inner()))),
        }
    }
}

/// The guard of a `Ranked` lock; drops its rank from the thread's held set.
pub struct RankedGuard<'a, T, const R: u8>(MutexGuard<'a, T>);

impl<T, const R: u8> Deref for RankedGuard<'_, T, R> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T, const R: u8> DerefMut for RankedGuard<'_, T, R> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[cfg(debug_assertions)]
impl<T, const R: u8> Drop for RankedGuard<'_, T, R> {
    fn drop(&mut self) {
        // guards may drop out of order: remove the latest entry of this rank
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().rposition(|&r| r == R) {
                h.remove(i);
            }
        });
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
}
