//! A group's tab strip as geometry: how wide the names are, and where an overflowing strip is
//! scrolled to. Pure: the view (`views/terminal.rs`) draws the result, `Strips` (`App::strips`)
//! keeps each strip's scroll in pixels.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

/// The sizes the strip is laid out with.
#[derive(Debug, Clone, Copy)]
pub struct Metrics {
    /// a tab's width besides its name
    pub chrome: f32,
    /// the narrowest name: below it the strip scrolls
    pub name_min: f32,
    /// the widest name
    pub name_max: f32,
    /// one `‹N` / `N›` counter of hidden tabs
    pub more: f32,
}

/// A strip's tabs laid out in `width`: each name at most `name` wide, the tabs' edges from the
/// strip's start, and whether they overflow it (then the strip scrolls).
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub name: f32,
    /// tab `i` spans `edges[i]..edges[i + 1]`
    pub edges: Vec<f32>,
    pub width: f32,
}

impl Layout {
    /// Lay out tabs whose names take `names` px (`(uncut, cut to name_min, extra per-tab chrome)`)
    /// in `width`: the widest name cap (`name_min..=name_max`) that fits them all, else `name_min`
    /// and a scroll.
    pub fn new(m: Metrics, width: f32, names: &[(f32, f32, f32)]) -> Self {
        // a cut name ends in "…" and may be narrower than its cap
        let tab = |i: usize, cap: f32| {
            let (full, at_min, extra) = names[i];
            m.chrome
                + extra
                + if cap <= m.name_min {
                    at_min
                } else {
                    full.min(cap)
                }
        };
        let total = |cap: f32| (0..names.len()).map(|i| tab(i, cap)).sum::<f32>();
        let name = if total(m.name_max) <= width {
            m.name_max
        } else if total(m.name_min) <= width {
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
            lo
        } else {
            m.name_min
        };
        let mut edges = vec![0.0];
        for i in 0..names.len() {
            edges.push(edges[i] + tab(i, name));
        }
        Layout { name, edges, width }
    }

    /// The tabs' total width.
    pub fn content(&self) -> f32 {
        self.edges.last().copied().unwrap_or(0.0)
    }

    /// Whether the tabs do not fit: the strip scrolls.
    pub fn overflows(&self) -> bool {
        self.content() > self.width + 0.5
    }

    /// The farthest scroll.
    pub fn max_offset(&self) -> f32 {
        (self.content() - self.width).max(0.0)
    }

    /// The tabs hidden, even in part, left / right of a strip scrolled by `offset`.
    pub fn hidden(&self, offset: f32, left: bool) -> Range<usize> {
        let n = self.edges.len() - 1;
        if left {
            0..(0..n).take_while(|&i| self.edges[i] < offset - 0.5).count()
        } else {
            let end = offset + self.width;
            let shown = (0..n)
                .take_while(|&i| self.edges[i + 1] <= end + 0.5)
                .count();
            shown..n
        }
    }

    /// The contiguous range of tabs intersecting the viewport `[offset - 1, offset + width + 1]`.
    pub fn visible(&self, offset: f32) -> Range<usize> {
        let n = self.tab_count();
        if n == 0 || !offset.is_finite() || !self.width.is_finite() {
            return 0..0;
        }
        let lo = offset - 1.0;
        let hi = offset + self.width + 1.0;
        let start = self.edges[1..].partition_point(|&right| right <= lo);
        let end = self.edges[..n].partition_point(|&left| left < hi);
        start..end.max(start)
    }

    /// The number of tabs in this layout.
    pub fn tab_count(&self) -> usize {
        self.edges.len().saturating_sub(1)
    }

    /// The index tab `current` moves to when dragged to `content_x`.
    ///
    /// A swap happens only once `content_x` crosses a neighbor's midpoint; because swapping a
    /// dragged tab of width `w_d` with its neighbor shifts that midpoint by `w_d`, repeating
    /// this call on the updated layout at the same `content_x` is a fixed point (zero oscillation).
    pub fn reorder_target(&self, current: usize, content_x: f32) -> usize {
        let n = self.tab_count();
        if n <= 1 || current >= n {
            return current.min(n.saturating_sub(1));
        }
        let mut target = current;
        for j in (current + 1)..n {
            let mid = (self.edges[j] + self.edges[j + 1]) * 0.5;
            if content_x > mid {
                target = j;
            } else {
                break;
            }
        }
        if target != current {
            return target;
        }
        for j in (0..current).rev() {
            let mid = (self.edges[j] + self.edges[j + 1]) * 0.5;
            if content_x < mid {
                target = j;
            } else {
                break;
            }
        }
        target
    }

    /// The insertion slot (`0..=tab_count()`) for a tab not yet in this strip, at `content_x`.
    pub fn insert_slot(&self, content_x: f32) -> usize {
        let n = self.tab_count();
        for j in 0..n {
            let mid = (self.edges[j] + self.edges[j + 1]) * 0.5;
            if content_x < mid {
                return j;
            }
        }
        n
    }

    /// Reorder the cached tab widths in-place from `from` to `to`, recomputing `edges`
    /// without allocating.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let n = self.tab_count();
        if from >= n || to >= n || from == to {
            return;
        }
        // Convert prefix sums into widths in `edges[0..n]`.
        for i in 0..n {
            self.edges[i] = self.edges[i + 1] - self.edges[i];
        }
        if from < to {
            self.edges[from..=to].rotate_left(1);
        } else {
            self.edges[to..=from].rotate_right(1);
        }
        // Rebuild prefix sums in-place.
        let mut acc = 0.0;
        for slot in self.edges.iter_mut().take(n) {
            let w = *slot;
            *slot = acc;
            acc += w;
        }
        self.edges[n] = acc;
    }

    /// Horizontal auto-scroll step (in px, negative = left, positive = right) when `local_x`
    /// sits inside either `edge_zone` of an overflowing strip and further scroll room remains.
    pub fn edge_scroll_delta(
        &self,
        offset: f32,
        local_x: f32,
        edge_zone: f32,
        step_px: f32,
    ) -> Option<f32> {
        if !self.overflows() || edge_zone <= 0.0 || step_px <= 0.0 {
            return None;
        }
        if local_x < edge_zone && offset > 0.5 {
            Some(-step_px)
        } else if local_x > self.width - edge_zone && offset < self.max_offset() - 0.5 {
            Some(step_px)
        } else {
            None
        }
    }

    /// The scroll that brings tab `i` into view from `offset`, the least move.
    pub fn reveal(&self, offset: f32, i: usize) -> f32 {
        let (a, b) = (self.edges[i], self.edges[i + 1]);
        let to = if a < offset {
            a
        } else if b > offset + self.width {
            b - self.width
        } else {
            offset
        };
        to.clamp(0.0, self.max_offset())
    }
}

/// Pixels of travel per wheel notch.
pub const WHEEL_STEP: f32 = 40.0;

/// Each strip's scroll in pixels (a wheel or touchpad moves it by the pixel), and the active
/// tab it was last revealed for.
#[derive(Debug)]
pub struct Strips<K> {
    offsets: HashMap<K, (f32, usize)>,
}

impl<K> Default for Strips<K> {
    fn default() -> Self {
        Strips {
            offsets: HashMap::new(),
        }
    }
}

impl<K: Hash + Eq + Copy> Strips<K> {
    /// The scroll of `strip` laid out as `lay` with tab `active` shown: the wheel's, kept in
    /// range; a newly active tab comes into view (VS Code keeps it in view).
    pub fn offset(&self, strip: &K, lay: &Layout, active: usize) -> f32 {
        self.offset_with_slot(strip, lay, active, active)
    }

    /// Like [`Self::offset`], but reveals `reveal_slot` in `lay` when a transient preview tab
    /// shifts display indices while the stored scroll key remains `active`.
    pub fn offset_with_slot(
        &self,
        strip: &K,
        lay: &Layout,
        active: usize,
        reveal_slot: usize,
    ) -> f32 {
        match self.offsets.get(strip) {
            Some(&(o, a)) if a == active => o.clamp(0.0, lay.max_offset()),
            Some(&(o, _)) => lay.reveal(o, reveal_slot),
            None => lay.reveal(0.0, reveal_slot),
        }
    }

    /// Record `active` at its current clamped/revealed scroll and return that offset.
    /// Keeps the viewport stable when a dragged tab's index changes inside the same strip.
    pub fn sync_active(&mut self, strip: K, lay: &Layout, active: usize) -> f32 {
        let o = self.offset(&strip, lay, active);
        self.offsets.insert(strip, (o, active));
        o
    }

    /// Scroll `strip` by `px` (positive: right) from where it shows; `alive` drops the
    /// scrolls of closed strips.
    pub fn scroll(
        &mut self,
        strip: K,
        lay: &Layout,
        active: usize,
        px: f32,
        alive: impl Fn(&K) -> bool,
    ) {
        self.offsets.retain(|k, _| alive(k));
        let o = (self.offset(&strip, lay, active) + px).clamp(0.0, lay.max_offset());
        self.offsets.insert(strip, (o, active));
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
        let l = Layout::new(M, 1000.0, &[(200.0, 40.0, 0.0); 2]);
        assert_eq!(l.name, 180.0);
        let l = Layout::new(M, 600.0, &[(200.0, 40.0, 0.0); 5]);
        assert_eq!(l.name, 40.0);
        assert!(!l.overflows());
        // short names leave room for the long one: 400 - 2 * (80 + 20) - 80 = 120
        let l = Layout::new(
            M,
            400.0,
            &[(20.0, 20.0, 0.0), (20.0, 20.0, 0.0), (300.0, 40.0, 0.0)],
        );
        assert!((l.name - 120.0).abs() <= 0.5, "{}", l.name);
        // extra per-tab chrome (e.g. remote node glyph) triggers overflow instead of clipping
        let l = Layout::new(M, 600.0, &[(200.0, 40.0, 22.0); 5]);
        assert!(l.overflows());
        assert_eq!(l.max_offset(), 110.0);
    }

    /// 400 px, names at 40: tabs of 120, 720 in all.
    #[test]
    fn an_overflowing_strip_scrolls_by_the_pixel() {
        let l = Layout::new(M, 400.0, &[(200.0, 40.0, 0.0); 6]);
        assert!(l.overflows());
        assert_eq!(l.max_offset(), 320.0);
        assert_eq!((l.hidden(0.0, true), l.hidden(0.0, false)), (0..0, 3..6));
        assert_eq!((l.hidden(50.0, true), l.hidden(50.0, false)), (0..1, 3..6));
        assert_eq!(l.reveal(0.0, 4), 200.0, "tab 4 ends the view");
        assert_eq!(l.reveal(300.0, 1), 120.0, "tab 1 starts it");
        assert_eq!(l.reveal(130.0, 2), 130.0, "in view: no move");
    }

    #[test]
    fn a_scroll_holds_until_another_tab_is_active() {
        let l = Layout::new(M, 400.0, &[(200.0, 40.0, 0.0); 6]);
        let mut s = Strips::<u8>::default();
        assert_eq!(s.offset(&1, &l, 4), 200.0, "the active tab in view");
        for _ in 0..3 {
            s.scroll(1, &l, 4, 15.0, |_| true);
        }
        assert_eq!(s.offset(&1, &l, 4), 245.0, "a touchpad's pixels");
        s.scroll(1, &l, 4, 1000.0, |_| true);
        assert_eq!(s.offset(&1, &l, 4), 320.0, "kept in range");
        assert_eq!(
            s.offset(&1, &l, 0),
            0.0,
            "another tab active: it comes into view"
        );
        s.scroll(2, &l, 0, 0.0, |k| *k != 1);
        assert_eq!(s.offset(&1, &l, 4), 200.0, "a closed strip's scroll goes");
    }

    #[test]
    fn reorder_target_is_a_fixed_point_for_variable_widths() {
        let cases: [&[f32]; 3] = [
            &[50.0, 220.0, 60.0],
            &[220.0, 50.0, 50.0, 180.0],
            &[100.0, 100.0, 100.0, 100.0],
        ];
        for widths in cases {
            let mut edges = vec![0.0];
            for &w in widths {
                edges.push(edges[edges.len() - 1] + w);
            }
            let content = *edges.last().expect("non-empty edges");
            let lay = Layout {
                name: 100.0,
                edges,
                width: content,
            };
            for cur in 0..lay.tab_count() {
                let mut x = -40.0;
                while x <= content + 40.0 {
                    let next = lay.reorder_target(cur, x);
                    let mut after = lay.clone();
                    after.move_tab(cur, next);
                    assert_eq!(
                        after.reorder_target(next, x),
                        next,
                        "oscillation for widths={widths:?} cur={cur} x={x} next={next}"
                    );
                    x += 1.0;
                }
            }
        }
    }

    #[test]
    fn reorder_sweeps_across_multiple_tabs_and_insert_slot_bounds() {
        let lay = Layout {
            name: 100.0,
            edges: vec![0.0, 60.0, 160.0, 220.0, 320.0],
            width: 320.0,
        };
        assert_eq!(lay.tab_count(), 4);
        // Fast sweep right from tab 0 past midpoint of tab 2 (190.0)
        assert_eq!(lay.reorder_target(0, 191.0), 2);
        assert_eq!(lay.reorder_target(0, 999.0), 3);
        // Fast sweep left from tab 3 past midpoint of tab 1 (110.0)
        assert_eq!(lay.reorder_target(3, 109.0), 1);
        assert_eq!(lay.reorder_target(3, -50.0), 0);
        // Insert slot boundaries (midpoints: 30, 110, 190, 270)
        assert_eq!(lay.insert_slot(-10.0), 0);
        assert_eq!(lay.insert_slot(29.0), 0);
        assert_eq!(lay.insert_slot(31.0), 1);
        assert_eq!(lay.insert_slot(189.0), 2);
        assert_eq!(lay.insert_slot(191.0), 3);
        assert_eq!(lay.insert_slot(271.0), 4);
        // Degenerate / out-of-range guards
        let mut copy = lay.clone();
        copy.move_tab(1, 1);
        copy.move_tab(1, 99);
        assert_eq!(copy, lay);
        assert_eq!(lay.reorder_target(99, 50.0), 3);
    }

    #[test]
    fn edge_scroll_delta_and_sync_active() {
        let l = Layout::new(M, 400.0, &[(200.0, 40.0, 0.0); 6]);
        assert!(l.overflows());
        // At start: cannot scroll left, can scroll right
        assert_eq!(l.edge_scroll_delta(0.0, 10.0, 36.0, 18.0), None);
        assert_eq!(l.edge_scroll_delta(0.0, 390.0, 36.0, 18.0), Some(18.0));
        // Middle: both edges active, interior idle
        assert_eq!(l.edge_scroll_delta(100.0, 10.0, 36.0, 18.0), Some(-18.0));
        assert_eq!(l.edge_scroll_delta(100.0, 200.0, 36.0, 18.0), None);
        assert_eq!(l.edge_scroll_delta(100.0, 390.0, 36.0, 18.0), Some(18.0));
        // At max offset (320): cannot scroll right, can scroll left
        assert_eq!(l.edge_scroll_delta(320.0, 390.0, 36.0, 18.0), None);
        assert_eq!(l.edge_scroll_delta(320.0, 10.0, 36.0, 18.0), Some(-18.0));
        // Non-overflowing strip never edge-scrolls
        let fits = Layout::new(M, 1000.0, &[(200.0, 40.0, 0.0); 2]);
        assert_eq!(fits.edge_scroll_delta(0.0, 10.0, 36.0, 18.0), None);
        // sync_active stores revealed offset for the new active index
        let mut s = Strips::<u8>::default();
        assert_eq!(s.sync_active(1, &l, 4), 200.0);
        s.scroll(1, &l, 4, 20.0, |_| true);
        assert_eq!(s.offset(&1, &l, 4), 220.0);
        assert_eq!(s.sync_active(1, &l, 3), 220.0);
        assert_eq!(s.offset(&1, &l, 3), 220.0);
    }

    #[test]
    fn offset_with_slot_preserves_scroll_and_reveals_shifted_active() {
        let l = Layout::new(M, 400.0, &[(200.0, 40.0, 0.0); 6]);
        let mut s = Strips::<u8>::default();
        // No stored scroll: reveals the shifted slot (5 instead of 4).
        assert_eq!(s.offset_with_slot(&1, &l, 4, 5), 320.0);
        // Stored scroll keyed on `active = 4`: stays put even when display slot shifts to 5.
        s.scroll(1, &l, 4, -50.0, |_| true); // 200 - 50 = 150
        assert_eq!(s.offset_with_slot(&1, &l, 4, 5), 150.0);
        // Stored scroll keyed on a different active tab: reveals `reveal_slot`.
        assert_eq!(s.offset_with_slot(&1, &l, 3, 5), 320.0);
    }

    #[test]
    fn visible_returns_contiguous_slice_in_log_time() {
        let empty = Layout {
            name: 40.0,
            edges: vec![0.0],
            width: 300.0,
        };
        assert_eq!(empty.visible(0.0), 0..0);

        let l = Layout::new(M, 400.0, &[(200.0, 40.0, 0.0); 100]);
        assert_eq!(l.visible(f32::NAN), 0..0);
        assert_eq!(l.visible(0.0), 0..4);
        assert_eq!(l.visible(200.0), 1..6);
        assert_eq!(l.visible(l.max_offset()), 96..100);
        // Tab 1 spans 120..240; the 1px margin (`lo = 239`) keeps it in the slice at offset 240.
        let r = l.visible(240.0);
        assert!(r.contains(&1) && r.contains(&2) && r.contains(&4));
        assert!(r.len() <= 6);
    }
}
