//! GPU terminal (docs/components/terminal-render.md): cell backgrounds, decorations, glyphs and
//! the cursor as instanced draws, glyphs rasterized once into an atlas. The canvas stacked on
//! top keeps input, the hover link and the scrollbar.

use super::frame::{Run, Snapshot};
use super::{TermShared, BG, PAD_X, PAD_Y};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use iced::advanced::graphics::text::cosmic_text as ct;
use iced::advanced::graphics::text::font_system;
use iced::wgpu;
use iced::widget::shader::{self, Viewport};
use iced::{mouse, Color, Rectangle, Size};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

mod encode;
use encode::*;
mod atlas;
use atlas::*;
mod pipeline;
pub use pipeline::*;

fn env_f32(name: &str, default: f32) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Outline emboldening in physical px: swash 0.2 rasterizes thinner than iced 0.13 did.
/// `PROTOAGENT_TERM_EMBOLDEN` overrides for tuning.
fn embolden() -> f32 {
    static E: OnceLock<f32> = OnceLock::new();
    *E.get_or_init(|| env_f32("PROTOAGENT_TERM_EMBOLDEN", 0.1))
}

/// Alpha gamma for glyph masks: > 1 lifts partial coverage. `PROTOAGENT_TERM_GAMMA` overrides.
fn gamma() -> f32 {
    static G: OnceLock<f32> = OnceLock::new();
    *G.get_or_init(|| env_f32("PROTOAGENT_TERM_GAMMA", 1.0))
}

/// One pane of the terminal: backgrounds + glyphs.
pub struct Grid {
    pub shared: Arc<Mutex<TermShared>>,
}

type CachedFrame = (u64, Size, u32, Arc<Frame>);

/// Frame of the last content generation: redraws without new output reuse it.
#[derive(Default)]
pub struct GridState {
    cached: RefCell<Option<CachedFrame>>,
    snapshot: RefCell<Snapshot>,
}

impl<M> shader::Program<M> for Grid {
    type State = GridState;
    type Primitive = GridPrimitive;

    fn draw(&self, st: &GridState, _: mouse::Cursor, bounds: Rectangle) -> GridPrimitive {
        let t_wait = std::time::Instant::now();
        let s = self.shared.lock().unwrap();
        super::prof::add(&super::prof::LOCK_WAIT_NS, t_wait);
        let t_hold = std::time::Instant::now();
        let size = bounds.size();
        let font = s.font_size();
        let font_bits = font.to_bits();
        let cw = s.cell_w();
        let ch = s.cell_h();
        let half_spacing = s.letter_spacing() / 2.0;
        let mut cached = st.cached.borrow_mut();
        let mut snapshot = st.snapshot.borrow_mut();
        let hit = cached
            .as_ref()
            .filter(|(gen, sz, fb, _)| *gen == s.gen && *sz == size && *fb == font_bits)
            .map(|(_, _, _, f)| Arc::clone(f));
        let t_frame = std::time::Instant::now();
        if hit.is_none() {
            snapshot.capture(&s, s.rows().min((size.height / ch) as usize + 1));
        }
        let gen = s.gen;
        let cursor = cursor(&s, cw, ch);
        let pane = Arc::as_ptr(&self.shared) as usize;
        super::prof::add(&super::prof::LOCK_HOLD_NS, t_hold);
        drop(s);
        let frame = hit.unwrap_or_else(|| {
            let f = Arc::new(build_frame(&snapshot, size, cw, ch));
            super::prof::add(&super::prof::FRAME_NS, t_frame);
            super::prof::FRAMES.fetch_add(1, super::prof::R);
            *cached = Some((gen, size, font_bits, Arc::clone(&f)));
            f
        });
        GridPrimitive {
            pane,
            gen,
            font,
            cw,
            ch,
            half_spacing,
            frame,
            cursor,
        }
    }
}

/// What a pane looks like, in logical pixels; no GPU types — testable without a device.
#[derive(Debug, Default)]
pub struct Frame {
    rects: Vec<Rect>,
    glyphs: Vec<Glyph>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Glyph {
    c: char,
    style: Style,
    /// top-left of the cell
    x: f32,
    y: f32,
    color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Style {
    Regular,
    Bold,
    Italic,
}

fn style_of(run: &Run) -> Style {
    match (run.bold, run.italic) {
        (true, _) => Style::Bold,
        (false, true) => Style::Italic,
        _ => Style::Regular,
    }
}

/// Rects of a finished run: background, then underline and strikeout.
fn push_run_rects(f: &mut Frame, row: usize, run: &Run, cw: f32, ch: f32) {
    let y = PAD_Y + row as f32 * ch;
    let w = run.len as f32 * cw;
    let x = PAD_X + run.col as f32 * cw;
    if run.bg != BG {
        f.rects.push(Rect {
            x,
            y,
            w,
            h: ch,
            color: run.bg,
        });
    }
    for (on, dy) in [(run.underline, ch - 3.0), (run.strike, ch / 2.0)] {
        if on {
            f.rects.push(Rect {
                x,
                y: y + dy,
                w,
                h: 1.0,
                color: run.fg,
            });
        }
    }
}

fn build_frame(snap: &Snapshot, size: Size, cw: f32, ch: f32) -> Frame {
    let mut f = Frame::default();
    f.glyphs.reserve(snap.cells.len());
    f.rects.push(Rect {
        x: 0.0,
        y: 0.0,
        w: size.width,
        h: size.height,
        color: BG,
    });
    let mut open: Option<(usize, Run)> = None;
    for cell in &snap.cells {
        let row = (cell.point.line.0 + snap.display_offset) as usize;
        if let Some((r, run)) = open.filter(|(r, _)| *r != row) {
            push_run_rects(&mut f, r, &run, cw, ch);
            open = None;
        }
        // a wide char (CJK, emoji) takes two cells; the spacer only widens its run
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            if let Some((_, run)) = &mut open {
                if run.col + run.len == cell.point.column.0 {
                    run.len += 1;
                }
            }
            continue;
        }
        let (next, c) = Run::of(cell, snap.selection);
        match &mut open {
            Some((_, run)) if run.joins(&next) => run.len += 1,
            _ => {
                if let Some((r, run)) = open {
                    push_run_rects(&mut f, r, &run, cw, ch);
                }
                open = Some((row, next));
            }
        }
        if c != ' ' {
            f.glyphs.push(Glyph {
                c,
                style: style_of(&next),
                x: PAD_X + next.col as f32 * cw,
                y: PAD_Y + row as f32 * ch,
                color: next.fg,
            });
        }
    }
    if let Some((r, run)) = open {
        push_run_rects(&mut f, r, &run, cw, ch);
    }
    f
}

/// Port of the canvas `draw_cursor`: DECSCUSR shapes, hollow when the pane is unfocused,
/// the glyph under a block cursor in the background color.
/// Blinking shapes draw steady: a blink timer would repaint the whole window twice a second.
fn cursor(s: &TermShared, cw: f32, ch: f32) -> Cursor {
    let mut out = Cursor::default();
    let Some(term) = s.term() else {
        return out;
    };
    // what `renderable_content().cursor` computes, without its selection range (no vi mode here)
    let mut point = term.grid().cursor.point;
    if term.grid()[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
        point.column -= 1;
    }
    let shape = if term.mode().contains(TermMode::SHOW_CURSOR) {
        term.cursor_style().shape
    } else {
        CursorShape::Hidden
    };
    let row = point.line.0 + term.grid().display_offset() as i32 - s.crop() as i32;
    if shape == CursorShape::Hidden || row < 0 || row as usize >= s.rows() {
        return out;
    }
    let (x, y) = (PAD_X + point.column.0 as f32 * cw, PAD_Y + row as f32 * ch);
    let c = crate::theme::FG;
    let rect = |x, y, w, h, color| Rect { x, y, w, h, color };
    match (shape, s.focused) {
        (CursorShape::Beam, _) => out.push(&[rect(x, y, 2.0, ch, c)]),
        (CursorShape::Underline, _) => out.push(&[rect(x, y + ch - 2.0, cw, 2.0, c)]),
        (CursorShape::HollowBlock, _) | (_, false) => out.push(&[
            rect(x, y, cw, 1.0, c),
            rect(x, y + ch - 1.0, cw, 1.0, c),
            rect(x, y, 1.0, ch, c),
            rect(x + cw - 1.0, y, 1.0, ch, c),
        ]),
        _ => {
            out.push(&[rect(x, y, cw, ch, Color { a: 0.85, ..c })]);
            let ch = term.grid()[point].c;
            if ch != ' ' && ch != '\0' {
                out.glyph = Some(Glyph {
                    c: ch,
                    style: Style::Regular,
                    x,
                    y,
                    color: BG,
                });
            }
        }
    }
    out
}

#[derive(Debug)]
pub struct GridPrimitive {
    /// panes share the pipeline and atlas; each one has its own instance buffers
    pane: usize,
    gen: u64,
    font: f32,
    cw: f32,
    ch: f32,
    half_spacing: f32,
    frame: Arc<Frame>,
    /// rebuilt every draw: blinking must not invalidate the cached frame
    cursor: Cursor,
}

/// Cursor drawn over the frame: its rects, then the glyph under a block cursor.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Cursor {
    /// the first `len` are used: at most four (a hollow block)
    rect_buf: [Rect; 4],
    len: usize,
    glyph: Option<Glyph>,
}

impl Cursor {
    fn rects(&self) -> &[Rect] {
        &self.rect_buf[..self.len]
    }

    fn push(&mut self, rects: &[Rect]) {
        self.rect_buf[..rects.len()].copy_from_slice(rects);
        self.len = rects.len();
    }
}

#[cfg(test)]
mod tests;
