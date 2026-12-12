//! A group's tab strip as geometry: how wide the names are and which tabs show when they do not
//! all fit. Pure: the view (`views/terminal.rs`) draws the result, `App::tab_slides` keeps the
//! wheel's slides.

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
    /// how many tabs fit when the strip overflows
    fit: usize,
}

impl Window {
    /// Lay out `len` tabs, `active` among them, in `width`.
    pub fn new(m: Metrics, width: f32, len: usize, active: usize, slide: Option<Slide>) -> Self {
        let per = width / len.max(1) as f32 - m.chrome;
        let name = per.clamp(m.name_min, m.name_max);
        if per >= m.name_min {
            return Window {
                first: 0,
                last: len,
                name,
                len,
                active,
                fit: len,
            };
        }
        let fit = (((width - 2.0 * m.more) / (m.chrome + m.name_min)).floor() as usize).max(1);
        let first = match slide {
            Some(s) if s.holds(active, len) => s.first,
            _ => (active + 1).saturating_sub(fit),
        }
        .min(len.saturating_sub(fit));
        Window {
            first,
            last: (first + fit).min(len),
            name,
            len,
            active,
            fit,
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

    /// The window moved `by` tabs (positive: right), kept inside the strip.
    pub fn slide(&self, by: isize) -> Slide {
        let max = self.len.saturating_sub(self.fit);
        Slide {
            first: self.first.saturating_add_signed(by).min(max),
            active: self.active,
            len: self.len,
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
        let w = Window::new(M, 1000.0, 2, 0, None);
        assert_eq!((w.first, w.last, w.name), (0, 2, 180.0));
        let w = Window::new(M, 600.0, 5, 0, None);
        assert_eq!((w.first, w.last, w.name), (0, 5, 40.0));
        assert!(!w.overflows());
    }

    /// 400 px: (400 - 40) / 120 = 3 tabs fit out of 6.
    #[test]
    fn the_window_follows_the_active_tab() {
        let w = Window::new(M, 400.0, 6, 0, None);
        assert_eq!((w.first, w.last), (0, 3));
        let w = Window::new(M, 400.0, 6, 4, None);
        assert_eq!((w.first, w.last), (2, 5));
        assert_eq!((w.hidden(true), w.hidden(false)), (0..2, 5..6));
        assert!(w.overflows());
    }

    #[test]
    fn a_slide_holds_until_the_active_tab_or_the_count_changes() {
        let w = Window::new(M, 400.0, 6, 0, None);
        let s = w.slide(2);
        assert_eq!(Window::new(M, 400.0, 6, 0, Some(s)).first, 2);
        assert_eq!(w.slide(9).first, 3, "kept inside the strip");
        assert_eq!(w.slide(-1).first, 0);
        assert_eq!(
            Window::new(M, 400.0, 6, 1, Some(s)).first,
            0,
            "another tab active"
        );
        assert_eq!(Window::new(M, 400.0, 7, 0, Some(s)).first, 0, "a tab added");
    }
}
