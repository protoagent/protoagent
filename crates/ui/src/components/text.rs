//! Text: one-line labels in the B4 type scale and the measured ellipsis `fit`.

use crate::theme::{FG_3, MONO, SANS, SANS_SEMI, T_META};
use iced::widget::{container, responsive, text, Text};
use iced::{Color, Element, Font, Length};
use std::cell::RefCell;
use std::collections::HashMap;

/// Single line by default: B4 has no wrapped text outside prompts and terminal output, and
/// iced wraps by default, which squeezes rows into two lines at narrow widths. Long text goes
/// through `fit` (ellipsis).
/// Disclosure chevron of the rail's node and project headers.
pub fn chevron<'a>(open: bool) -> Text<'a> {
    let s = if open { "▼" } else { "▶" };
    t(s, crate::theme::ICON_CHEV, crate::theme::FG_3)
}

pub fn t<'a>(s: impl Into<String>, size: f32, color: Color) -> Text<'a> {
    let s = s.into();
    let shaping = if s.is_ascii() {
        text::Shaping::Basic
    } else {
        text::Shaping::Advanced
    };
    text(s)
        .size(size)
        .color(color)
        .shaping(shaping)
        .font(SANS)
        .wrapping(text::Wrapping::None)
}

pub fn semi<'a>(s: impl Into<String>, size: f32, color: Color) -> Text<'a> {
    t(s, size, color).font(SANS_SEMI)
}

/// identifiers only: paths, branches, commands, #numbers
pub fn id<'a>(s: impl Into<String>, color: Color) -> Text<'a> {
    t(s, T_META, color).font(MONO)
}

pub fn label<'a>(s: impl Into<String>) -> Text<'a> {
    semi(s, T_META, FG_3)
}

/// One line that fills its width and ends with "…" when it does not fit (measured, not guessed).
pub fn fit<'a, M: 'a>(s: impl Into<String>, size: f32, color: Color, font: Font) -> Element<'a, M> {
    let s = s.into();
    container(responsive(move |sz| {
        t(cut(&s, sz.width, size, font), size, color)
            .font(font)
            .into()
    }))
    .width(Length::Fill)
    .height((size * 1.38).ceil())
    .clip(true)
    .into()
}

/// Cache size bound: one B4 screen cuts ~40 lines, a resize drag adds a set per width.
const CUT_CACHE_MAX: usize = 4096;

/// Bounded cache that evicts the oldest 25% of entries on overflow instead of clearing all.
struct BoundedCache<K, V> {
    map: HashMap<K, (V, u64)>,
    max: usize,
    clock: u64,
}

impl<K: Eq + std::hash::Hash, V> BoundedCache<K, V> {
    fn new(max: usize) -> Self {
        Self {
            map: HashMap::new(),
            max,
            clock: 0,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        let now = self.tick();
        if let Some((val, stamp)) = self.map.get_mut(key) {
            *stamp = now;
            return Some(val);
        }
        None
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.len() >= self.max && !self.map.contains_key(&key) {
            let evict = (self.max / 4).max(1).min(self.map.len());
            let mut stamps: Vec<u64> = self.map.values().map(|(_, t)| *t).collect();
            let (_, &mut cutoff, _) = stamps.select_nth_unstable(evict - 1);
            self.map.retain(|_, (_, t)| *t > cutoff);
        }
        let now = self.tick();
        self.map.insert(key, (value, now));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

type CutKey = (String, u32, u32, Font);

thread_local! {
    static CUT_CACHE: RefCell<BoundedCache<CutKey, String>> = RefCell::new(BoundedCache::new(CUT_CACHE_MAX));
    static WIDTH_CACHE: RefCell<BoundedCache<(String, u32, Font), f32>> = RefCell::new(BoundedCache::new(CUT_CACHE_MAX));
}

/// The width `s` takes on one line, in px. Cached like `cut`: layout asks on every frame.
pub fn text_width(s: &str, size: f32, font: Font) -> f32 {
    let key = (s.to_string(), size.to_bits(), font);
    WIDTH_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(w) = c.get(&key) {
            return *w;
        }
        let w = measure(s, size, font);
        c.insert(key, w);
        w
    })
}

fn measure(s: &str, size: f32, font: Font) -> f32 {
    use iced::advanced::text::{self as at, Paragraph as _};
    <iced::Renderer as at::Renderer>::Paragraph::with_text(at::Text {
        content: s,
        bounds: iced::Size::INFINITE,
        size: size.into(),
        line_height: Default::default(),
        font,
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: at::Shaping::Advanced,
        wrapping: at::Wrapping::None,
    })
    .min_width()
}

/// `s` as is when it fits `max` px, else its longest prefix + "…" that does. Cached: layout
/// runs on every frame and the binary search costs ~0.9 ms per B4 screen, cached ~0.02 ms.
pub fn cut(s: &str, max: f32, size: f32, font: Font) -> String {
    let key = (s.to_string(), max.to_bits(), size.to_bits(), font);
    CUT_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(v) = c.get(&key) {
            return v.clone();
        }
        let v = cut_measured(s, max, size, font);
        c.insert(key, v.clone());
        v
    })
}

fn cut_measured(s: &str, max: f32, size: f32, font: Font) -> String {
    let width = |t: &str| measure(t, size, font);
    if width(s) <= max {
        return s.to_string();
    }
    // binary search over the char count: widths grow with the prefix
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let p: String = chars[..mid].iter().collect::<String>() + "…";
        if width(&p) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// A count with its noun: `1 file`, `2 files`.
pub fn count(k: usize, one: &str, many: &str) -> String {
    format!("{k} {}", if k == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_picks_the_noun() {
        assert_eq!(count(0, "file", "files"), "0 files");
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(2, "file", "files"), "2 files");
    }

    #[test]
    fn cut_cached_matches_measured() {
        let s = "a long session name that will not fit in a narrow rail";
        for max in [20.0, 80.0, 160.0, 10_000.0] {
            let want = cut_measured(s, max, 13.0, SANS);
            assert_eq!(cut(s, max, 13.0, SANS), want, "first call, max {max}");
            assert_eq!(cut(s, max, 13.0, SANS), want, "cached call, max {max}");
        }
        assert_eq!(cut(s, 10_000.0, 13.0, SANS), s);
        assert!(cut(s, 80.0, 13.0, SANS).ends_with('…'));
    }

    #[test]
    fn cut_cache_is_bounded() {
        for i in 0..CUT_CACHE_MAX + 10 {
            cut("x", i as f32, 13.0, SANS);
        }
        assert!(CUT_CACHE.with(|c| c.borrow().len()) <= CUT_CACHE_MAX);
    }

    #[test]
    fn bounded_cache_retains_hot_entries_on_overflow() {
        let mut cache = BoundedCache::new(8);
        for i in 0..8 {
            cache.insert(i, i * 10);
        }
        // Touch 0 and 1 so they become the most recently used.
        assert_eq!(cache.get(&0), Some(&0));
        assert_eq!(cache.get(&1), Some(&10));
        // Inserting 8 triggers evicting the oldest 25% (keys 2 and 3), keeping 0 and 1.
        cache.insert(8, 80);
        assert!(cache.len() <= 8);
        assert_eq!(cache.get(&0), Some(&0));
        assert_eq!(cache.get(&1), Some(&10));
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.get(&3), None);
        assert_eq!(cache.get(&8), Some(&80));
    }
}
