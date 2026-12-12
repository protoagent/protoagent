//! A group's tab strip as geometry: how wide the names are and which tabs show when they do not
//! all fit. Pure: the view (`views/terminal.rs`) draws the result, `Strips` (`App::strips`)
//! keeps the wheel's slides.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

/// The sizes the strip is laid out with.
#[derive(Debug, Clone, Copy)]
pub struct Metrics {
    /// a tab's width besides its name
    pub chrome: f32,
    /// the narrowest name: below it the strip shows a window of tabs
    pub name_min: f32,
    /// the widest name
    pub name_max: f32,
    /// one `‹N` / `N›` counter of hidden tabs
    pub more: f32,
}

/// The wheel's slide of an overflowing strip: the first shown tab. It holds while the active
/// tab and the tab count are the ones it was made with; otherwise the window follows the
/// active tab again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slide {
    pub first: usize,
    active: usize,
    len: usize,
}

impl Slide {
    fn holds(&self, active: usize, len: usize) -> bool {
        self.active == active && self.len == len
    }
}

/// The shown part of a strip: tabs `first..last`, each name at most `name` wide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub first: usize,
    pub last: usize,
    pub name: f32,
    /// the tab count it was laid out for
    len: usize,
    active: usize,
}

impl Window {
    /// Lay out tabs whose names take `names` px (uncut, cut to `name_min`), `active` among
    /// them, in `width`: the widest name cap (`name_min..=name_max`) that fits them all; past
    /// the minimum, as many tabs as fit around the active one, or from the wheel's `slide`.
    pub fn new(
        m: Metrics,
        width: f32,
        names: &[(f32, f32)],
        active: usize,
        slide: Option<Slide>,
    ) -> Self {
        let len = names.len();
        // a cut name ends in "…" and may be narrower than its cap
        let tab = |i: usize, cap: f32| {
            let (full, at_min) = names[i];
            m.chrome
                + if cap <= m.name_min {
                    at_min
                } else {
                    full.min(cap)
                }
        };
        let total = |cap: f32| (0..len).map(|i| tab(i, cap)).sum::<f32>();
        let all = |name| Window {
            first: 0,
            last: len,
            name,
            len,
            active,
        };
        if total(m.name_max) <= width {
            return all(m.name_max);
        }
        if total(m.name_min) <= width {
            // the widest cap that fits, to half a px
            let (mut lo, mut hi) = (m.name_min, m.name_max);
            while hi - lo > 0.5 {
                let mid = (lo + hi) / 2.0;
                if total(mid) <= width {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            return all(lo);
        }
        let cap = m.name_min;
        // grow from a start tab to the right, then to the left, while `budget` holds
        let grow = |start: usize, budget: f32| {
            let (mut first, mut last, mut used) = (start, start + 1, tab(start, cap));
            while last < len && used + tab(last, cap) <= budget {
                used += tab(last, cap);
                last += 1;
            }
            while first > 0 && used + tab(first - 1, cap) <= budget {
                first -= 1;
                used += tab(first, cap);
            }
            (first, last)
        };
        let start = match slide {
            Some(s) if s.holds(active, len) => s.first.min(len.saturating_sub(1)),
            _ => active.min(len.saturating_sub(1)),
        };
        // the active tab ends the window unless the wheel moved it: VS Code keeps it in view
        let fill = |budget: f32| match slide {
            Some(s) if s.holds(active, len) => grow(start, budget),
            _ => {
                let (first, _) = grow_left(start, budget, &tab, cap);
                grow(first, budget)
            }
        };
        // a counter only on a side that hides tabs: room for one, two when both sides hide
        let (first, last) = fill(width - m.more);
        let (first, last) = if first > 0 && last < len {
            fill(width - 2.0 * m.more)
        } else {
            (first, last)
        };
        Window {
            first,
            last,
            name: cap,
            len,
            active,
        }
    }

    /// Whether some tabs are hidden.
    pub fn overflows(&self) -> bool {
        self.first > 0 || self.last < self.len
    }

    /// The hidden tabs left / right of the window.
    pub fn hidden(&self, left: bool) -> Range<usize> {
        if left {
            0..self.first
        } else {
            self.last..self.len
        }
    }

    /// The window moved `by` tabs (positive: right), its first tab kept in the strip.
    pub fn slide(&self, by: isize) -> Slide {
        Slide {
            first: (self.first.saturating_add_signed(by)).min(self.len.saturating_sub(1)),
            active: self.active,
            len: self.len,
        }
    }
}

/// From `start` leftwards while `budget` holds: the first tab of a window ending at `start`.
fn grow_left(
    start: usize,
    budget: f32,
    tab: &impl Fn(usize, f32) -> f32,
    cap: f32,
) -> (usize, f32) {
    let (mut first, mut used) = (start, tab(start, cap));
    while first > 0 && used + tab(first - 1, cap) <= budget {
        first -= 1;
        used += tab(first, cap);
    }
    (first, used)
}

/// Pixels of wheel or touchpad travel per tab slid.
pub const WHEEL_STEP: f32 = 40.0;

/// The strips' wheel state: each group's slide and the travel not yet a whole tab (a touchpad
/// sends many small deltas).
#[derive(Debug)]
pub struct Strips<K> {
    slides: HashMap<K, Slide>,
    travel: f32,
}

impl<K> Default for Strips<K> {
    fn default() -> Self {
        Strips {
            slides: HashMap::new(),
            travel: 0.0,
        }
    }
}

impl<K: Hash + Eq + Copy> Strips<K> {
    /// The slide of `strip`, if the wheel moved it.
    pub fn slide(&self, strip: &K) -> Option<Slide> {
        self.slides.get(strip).copied()
    }

    /// The wheel over `strip` laid out as `win`: `px` of travel, positive to the right. Whole
    /// tabs of travel slide the window; `alive` drops the slides of closed strips.
    pub fn scroll(&mut self, strip: K, win: &Window, px: f32, alive: impl Fn(&K) -> bool) {
        self.slides.retain(|k, _| alive(k));
        self.travel += px;
        let tabs = (self.travel / WHEEL_STEP).trunc();
        if tabs != 0.0 {
            self.travel -= tabs * WHEEL_STEP;
            self.slides.insert(strip, win.slide(tabs as isize));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Metrics = Metrics {
        chrome: 80.0,
        name_min: 40.0,
        name_max: 180.0,
        more: 20.0,
    };

    #[test]
    fn names_shrink_until_the_minimum() {
        let w = Window::new(M, 1000.0, &[(200.0, 40.0); 2], 0, None);
        assert_eq!((w.first, w.last, w.name), (0, 2, 180.0));
        let w = Window::new(M, 600.0, &[(200.0, 40.0); 5], 0, None);
        assert_eq!((w.first, w.last, w.name), (0, 5, 40.0));
        assert!(!w.overflows());
        // short names leave room for the long one: 400 - 2 * (80 + 20) - 80 = 120
        let w = Window::new(
            M,
            400.0,
            &[(20.0, 20.0), (20.0, 20.0), (300.0, 40.0)],
            0,
            None,
        );
        assert!((w.name - 120.0).abs() <= 0.5, "{}", w.name);
    }

    /// 400 px, names at 40: tabs of 120; one counter leaves 380 (3 tabs), two leave 360 (3).
    #[test]
    fn the_window_ends_at_the_active_tab() {
        let w = Window::new(M, 400.0, &[(200.0, 40.0); 6], 0, None);
        assert_eq!((w.first, w.last), (0, 3));
        let w = Window::new(M, 400.0, &[(200.0, 40.0); 6], 4, None);
        assert_eq!((w.first, w.last), (2, 5));
        assert_eq!((w.hidden(true), w.hidden(false)), (0..2, 5..6));
        assert!(w.overflows());
    }

    /// Names shorter than the minimum, or cut narrower than it, take less: more tabs fit.
    #[test]
    fn short_names_fit_more_tabs() {
        let w = Window::new(M, 400.0, &[(10.0, 10.0); 6], 0, None);
        assert_eq!((w.first, w.last), (0, 4), "tabs of 90: (400 - 20) / 90 = 4");
        let w = Window::new(M, 400.0, &[(200.0, 10.0); 6], 0, None);
        assert_eq!((w.first, w.last), (0, 4), "cut to 10: tabs of 90 again");
    }

    /// 500 px: at an end one counter, 480 / 120 = 4 tabs; in the middle two, 460 / 120 = 3.
    #[test]
    fn counters_take_room_only_where_tabs_hide() {
        let w = Window::new(M, 500.0, &[(200.0, 40.0); 8], 0, None);
        assert_eq!((w.first, w.last), (0, 4));
        let w = Window::new(M, 500.0, &[(200.0, 40.0); 8], 4, None);
        assert_eq!((w.first, w.last), (2, 5));
    }

    #[test]
    fn a_slide_holds_until_the_active_tab_or_the_count_changes() {
        let names = [(200.0, 40.0); 6];
        let w = Window::new(M, 400.0, &names, 0, None);
        let s = w.slide(2);
        assert_eq!(Window::new(M, 400.0, &names, 0, Some(s)).first, 2);
        let end = Window::new(M, 400.0, &names, 0, Some(w.slide(9)));
        assert_eq!((end.first, end.last), (3, 6), "past the end: the last tabs");
        assert_eq!(w.slide(-1).first, 0);
        assert_eq!(
            Window::new(M, 400.0, &names, 1, Some(s)).first,
            0,
            "another tab active"
        );
        let seven = [(200.0, 40.0); 7];
        assert_eq!(
            Window::new(M, 400.0, &seven, 0, Some(s)).first,
            0,
            "a tab added"
        );
    }

    #[test]
    fn a_touchpad_slides_by_whole_tabs() {
        let mut s = Strips::<u8>::default();
        let w = Window::new(M, 400.0, &[(200.0, 40.0); 6], 0, None);
        for _ in 0..3 {
            s.scroll(1, &w, 15.0, |_| true);
        }
        assert_eq!(
            s.slide(&1).map(|x| x.first),
            Some(1),
            "45 px: one tab, 5 px kept"
        );
        s.scroll(2, &w, 0.0, |k| *k != 1);
        assert_eq!(s.slide(&1), None, "a closed strip's slide goes");
    }
}
