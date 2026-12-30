//! Font size and cell geometry shared by all terminal panes.

use super::*;

/// Terminal font size, logical px (a UI setting, independent of the UI scale). Stored as f32
/// bits: one value for all panes, read from layout and the GPU renderer alike.
pub(super) static FONT_BITS: AtomicU32 = AtomicU32::new(FONT_DEFAULT.to_bits());
/// 15 px was tuned next to a 1.15× UI on Linux; next to a Mac's 1.0× UI it read as
/// oversized, and Mac terminals default smaller (Ghostty 13, iTerm2 12, Terminal 11 pt).
pub const FONT_DEFAULT: f32 = if cfg!(target_os = "macos") {
    13.0
} else {
    15.0
};
pub const FONT_RANGE: std::ops::RangeInclusive<f32> = 10.0..=24.0;

pub fn font_clamp(px: f32) -> f32 {
    px.clamp(*FONT_RANGE.start(), *FONT_RANGE.end())
}

pub fn font_size() -> f32 {
    f32::from_bits(FONT_BITS.load(Ordering::Relaxed))
}

pub fn set_font_size(px: f32) {
    let px = font_clamp(px);
    FONT_BITS.store(px.to_bits(), Ordering::Relaxed);
}

/// Extra space between letters, logical px. At 13 px the bare advance (8.97 px at 1.15×) read
/// as cramped next to Warp; Warp's own pitch (~10 px, i.e. 1.0 here) looked too loose with our
/// thinner strokes, and thickening them to match looked monotonous — 0.5 was chosen by eye.
/// Scales with the font so the look stays the same at other sizes.
pub fn letter_spacing() -> f32 {
    letter_spacing_at(font_size())
}

/// JetBrains Mono: advance = 600/1000 em, plus the letter spacing
pub fn cell_w() -> f32 {
    cell_w_at(font_size())
}

pub fn cell_h() -> f32 {
    cell_h_at(font_size())
}

pub(super) fn letter_spacing_at(font: f32) -> f32 {
    0.5 * font / 13.0
}

pub(super) fn cell_w_at(font: f32) -> f32 {
    font * 0.6 + letter_spacing_at(font)
}

/// 17.5 px line at 13 px, tuned by eye; kept proportional
pub(super) fn cell_h_at(font: f32) -> f32 {
    17.5 * font / 13.0
}

/// grid inset inside the widget: none, the text runs to the pane edge
pub const PAD_X: f32 = 0.0;
pub const PAD_Y: f32 = 0.0;
/// scrollback lines kept in widget memory (full history is in the daemon log)
pub const SCROLLBACK: usize = 10_000;
