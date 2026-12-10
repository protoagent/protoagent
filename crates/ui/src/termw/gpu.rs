//! GPU terminal (docs/components/terminal-render.md): cell backgrounds, decorations, glyphs and
//! the cursor as instanced draws, glyphs rasterized once into an atlas. The canvas stacked on
//! top keeps input, the hover link and the scrollbar.

use super::frame::{Run, Snapshot};
use super::{cell_h, cell_w, font_size, TermShared, BG, PAD_X, PAD_Y};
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

/// Frame of the last content generation: redraws without new output reuse it.
#[derive(Default)]
pub struct GridState {
    cached: RefCell<Option<(u64, Size, Arc<Frame>)>>,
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
        let mut cached = st.cached.borrow_mut();
        let mut snapshot = st.snapshot.borrow_mut();
        let hit = cached
            .as_ref()
            .filter(|(gen, sz, _)| *gen == s.gen && *sz == size)
            .map(|(_, _, f)| Arc::clone(f));
        let t_frame = std::time::Instant::now();
        if hit.is_none() {
            snapshot.capture(&s, s.rows().min((size.height / cell_h()) as usize + 1));
        }
        let gen = s.gen;
        let cursor = cursor(&s);
        let pane = Arc::as_ptr(&self.shared) as usize;
        super::prof::add(&super::prof::LOCK_HOLD_NS, t_hold);
        drop(s);
        let frame = hit.unwrap_or_else(|| {
            let f = Arc::new(build_frame(&snapshot, size));
            super::prof::add(&super::prof::FRAME_NS, t_frame);
            super::prof::FRAMES.fetch_add(1, super::prof::R);
            *cached = Some((gen, size, Arc::clone(&f)));
            f
        });
        GridPrimitive {
            pane,
            gen,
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
fn push_run_rects(f: &mut Frame, row: usize, run: &Run) {
    let y = PAD_Y + row as f32 * cell_h();
    let w = run.len as f32 * cell_w();
    let x = PAD_X + run.col as f32 * cell_w();
    if run.bg != BG {
        f.rects.push(Rect {
            x,
            y,
            w,
            h: cell_h(),
            color: run.bg,
        });
    }
    for (on, dy) in [
        (run.underline, cell_h() - 3.0),
        (run.strike, cell_h() / 2.0),
    ] {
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

fn build_frame(snap: &Snapshot, size: Size) -> Frame {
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
            push_run_rects(&mut f, r, &run);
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
                    push_run_rects(&mut f, r, &run);
                }
                open = Some((row, next));
            }
        }
        if c != ' ' {
            f.glyphs.push(Glyph {
                c,
                style: style_of(&next),
                x: PAD_X + next.col as f32 * cell_w(),
                y: PAD_Y + row as f32 * cell_h(),
                color: next.fg,
            });
        }
    }
    if let Some((r, run)) = open {
        push_run_rects(&mut f, r, &run);
    }
    f
}

/// Port of the canvas `draw_cursor`: DECSCUSR shapes, hollow when the pane is unfocused,
/// the glyph under a block cursor in the background color.
/// Blinking shapes draw steady: a blink timer would repaint the whole window twice a second.
fn cursor(s: &TermShared) -> Cursor {
    let mut out = Cursor::default();
    // what `renderable_content().cursor` computes, without its selection range (no vi mode here)
    let mut point = s.term.grid().cursor.point;
    if s.term.grid()[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
        point.column -= 1;
    }
    let shape = if s.term.mode().contains(TermMode::SHOW_CURSOR) {
        s.term.cursor_style().shape
    } else {
        CursorShape::Hidden
    };
    let row = point.line.0 + s.term.grid().display_offset() as i32 - s.crop() as i32;
    if shape == CursorShape::Hidden || row < 0 || row as usize >= s.rows() {
        return out;
    }
    let (x, y) = (
        PAD_X + point.column.0 as f32 * cell_w(),
        PAD_Y + row as f32 * cell_h(),
    );
    let c = crate::theme::FG;
    let rect = |x, y, w, h, color| Rect { x, y, w, h, color };
    match (shape, s.focused) {
        (CursorShape::Beam, _) => out.push(&[rect(x, y, 2.0, cell_h(), c)]),
        (CursorShape::Underline, _) => out.push(&[rect(x, y + cell_h() - 2.0, cell_w(), 2.0, c)]),
        (CursorShape::HollowBlock, _) | (_, false) => out.push(&[
            rect(x, y, cell_w(), 1.0, c),
            rect(x, y + cell_h() - 1.0, cell_w(), 1.0, c),
            rect(x, y, 1.0, cell_h(), c),
            rect(x + cell_w() - 1.0, y, 1.0, cell_h(), c),
        ]),
        _ => {
            out.push(&[rect(x, y, cell_w(), cell_h(), Color { a: 0.85, ..c })]);
            let ch = s.term.grid()[point].c;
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

/// Background instance: rect in NDC (x0, y0, x1, y1) + premultiplied linear rgba.
const RECT: u64 = 32;
/// Glyph instance: rect in NDC + uv rect + premultiplied linear rgba + flags (1 = color glyph).
const GLYPH: u64 = 52;

fn push_f32(out: &mut Vec<u8>, v: &[f32]) {
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
}

/// Premultiplied color for the target: linear for an sRGB surface (the GPU encodes it),
/// as is for a non-sRGB one — iced's own shaders convert back in that case too.
fn premul(c: Color, linear: bool) -> [f32; 4] {
    let [r, g, b, a] = if linear {
        c.into_linear()
    } else {
        [c.r, c.g, c.b, c.a]
    };
    [r * a, g * a, b * a, a]
}

/// Logical px → instance data for one pane. The render pass viewport is the widget, so NDC
/// is widget-relative; positions snap to *screen* pixels — the widget origin is often
/// fractional (287.6 × 1.15), and a half-pixel shift blurs every 1px stem.
struct Geo {
    scale: f32,
    origin: (f32, f32),
    size: (f32, f32),
    linear: bool,
    /// cell metrics of this frame: read once, not per glyph (each is an atomic load + math)
    cw: f32,
    ch: f32,
    half_spacing: f32,
}

impl Geo {
    fn sx(&self, v: f32) -> f32 {
        (v * self.scale + self.origin.0).round() - self.origin.0
    }

    fn sy(&self, v: f32) -> f32 {
        (v * self.scale + self.origin.1).round() - self.origin.1
    }

    fn ndc(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> [f32; 4] {
        let (w, h) = self.size;
        [
            x0 / w * 2.0 - 1.0,
            1.0 - y0 / h * 2.0,
            x1 / w * 2.0 - 1.0,
            1.0 - y1 / h * 2.0,
        ]
    }

    fn rects(&self, rects: &[Rect]) -> Vec<u8> {
        let mut out = Vec::with_capacity(rects.len() * RECT as usize);
        for r in rects {
            let (x0, y0) = (self.sx(r.x), self.sy(r.y));
            // at least one device pixel: thin lines (hollow cursor, underline) never vanish
            let x1 = self.sx(r.x + r.w).max(x0 + 1.0);
            let y1 = self.sy(r.y + r.h).max(y0 + 1.0);
            push_f32(&mut out, &self.ndc(x0, y0, x1, y1));
            push_f32(&mut out, &premul(r.color, self.linear));
        }
        out
    }

    /// Glyph instances and their count (glyphs without a bitmap are skipped).
    fn glyphs<'a>(
        &self,
        atlas: &mut Atlas,
        queue: &wgpu::Queue,
        glyphs: impl Iterator<Item = &'a Glyph>,
    ) -> (Vec<u8>, u32) {
        let mut out = Vec::with_capacity(glyphs.size_hint().0 * GLYPH as usize);
        let mut count = 0;
        for g in glyphs {
            let cell = [
                self.sx(g.x),
                self.sy(g.y),
                self.sx(g.x + self.cw),
                self.sy(g.y + self.ch),
            ];
            // box drawing fills its exact cell; cells are 8 or 9 px wide and 20 or 21 px high,
            // and squeezing one mask into both dropped the very row the line was on
            let (e, quad) = if super::boxdraw::covers(g.c) {
                let (w, h) = ((cell[2] - cell[0]) as u32, (cell[3] - cell[1]) as u32);
                let t = super::boxdraw::stroke(self.cw * self.scale);
                let Some(e) = atlas.get_box(queue, g.c, w, h, t) else {
                    continue;
                };
                (e, cell)
            } else {
                let Some(e) = atlas.get(queue, g.c, g.style) else {
                    continue;
                };
                // the spacing is split evenly around the glyph
                let x0 = self.sx(g.x + self.half_spacing) + e.left as f32;
                let y0 = self.sy(g.y) + atlas.baseline - e.top as f32;
                (e, [x0, y0, x0 + e.w as f32, y0 + e.h as f32])
            };
            push_f32(&mut out, &self.ndc(quad[0], quad[1], quad[2], quad[3]));
            // atlas pixels, not 0..1: they stay valid when the atlas grows (#363)
            push_f32(
                &mut out,
                &[
                    e.u as f32,
                    e.v as f32,
                    (e.u + e.w) as f32,
                    (e.v + e.h) as f32,
                ],
            );
            push_f32(&mut out, &premul(g.color, self.linear));
            push_f32(&mut out, &[if e.color { 1.0 } else { 0.0 }]);
            count += 1;
        }
        (out, count)
    }
}

impl shader::Primitive for GridPrimitive {
    type Pipeline = Pipeline;

    fn prepare(
        &self,
        p: &mut Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let t_prep = std::time::Instant::now();
        let scale = viewport.scale_factor();
        let key = (
            self.gen,
            [bounds.x, bounds.y, bounds.width, bounds.height].map(f32::to_bits),
            scale.to_bits(),
            font_size().to_bits(),
        );
        p.atlas.set_scale(scale);
        let geo = Geo {
            scale,
            origin: (bounds.x * scale, bounds.y * scale),
            size: (bounds.width * scale, bounds.height * scale),
            linear: p.linear,
            cw: cell_w(),
            ch: cell_h(),
            half_spacing: super::letter_spacing() / 2.0,
        };
        let epoch = p.atlas.epoch;
        let pane = p
            .panes
            .entry(self.pane)
            .or_insert_with(|| PaneBufs::new(device));
        pane.used = true;
        // same content, size and scale: frame buffers are already right
        if pane.key != Some(key) || pane.atlas_epoch != epoch {
            let rects = geo.rects(&self.frame.rects);
            let (glyphs, count) = geo.glyphs(&mut p.atlas, queue, self.frame.glyphs.iter());
            let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
            pane.rects.write(device, queue, &rects, RECT);
            pane.glyphs.write(device, queue, &glyphs, GLYPH);
            pane.rect_count = self.frame.rects.len() as u32;
            pane.glyph_count = count;
            pane.key = Some(key);
            pane.atlas_epoch = p.atlas.epoch;
        }
        let drawn = (self.cursor, key.1, key.2, key.3, p.atlas.epoch);
        let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
        if pane.cursor_drawn.as_ref() != Some(&drawn) {
            let rects = geo.rects(self.cursor.rects());
            let (glyph, count) = geo.glyphs(&mut p.atlas, queue, self.cursor.glyph.iter());
            let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
            pane.cursor_rects.write(device, queue, &rects, RECT);
            pane.cursor_glyph.write(device, queue, &glyph, GLYPH);
            pane.cursor_rect_count = self.cursor.len as u32;
            pane.cursor_glyph_count = count;
            pane.cursor_drawn = Some(drawn);
        }
        super::prof::add(&super::prof::PREP_NS, t_prep);
        if super::prof::on() {
            use super::prof::{ATLAS_FILL, ATLAS_GLYPHS, BUF_BYTES, R};
            let a = &p.atlas;
            ATLAS_GLYPHS.store((a.entries.len() + a.boxes.len()) as u64, R);
            ATLAS_FILL.store(((a.shelf_y + a.shelf_h) as u64 * 1000) / a.size as u64, R);
            let bytes = p.panes.values().map(PaneBufs::bytes).sum::<u64>();
            BUF_BYTES.store(bytes, R);
        }
    }

    fn draw(&self, p: &Pipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(pane) = p.panes.get(&self.pane) else {
            return true;
        };
        let layers = [
            (&pane.rects, pane.rect_count, false),
            (&pane.glyphs, pane.glyph_count, true),
            (&pane.cursor_rects, pane.cursor_rect_count, false),
            (&pane.cursor_glyph, pane.cursor_glyph_count, true),
        ];
        for (buf, count, glyph) in layers {
            if count == 0 {
                continue;
            }
            if glyph {
                pass.set_pipeline(&p.glyph_pipeline);
                pass.set_bind_group(0, &p.atlas.bind_group, &[]);
                pass.set_vertex_buffer(0, buf.slice(count as u64 * GLYPH));
            } else {
                pass.set_pipeline(&p.rect_pipeline);
                pass.set_vertex_buffer(0, buf.slice(count as u64 * RECT));
            }
            pass.draw(0..6, 0..count);
        }
        true
    }
}

/// Growable vertex buffer.
struct Buf {
    buffer: wgpu::Buffer,
    size: u64,
}

impl Buf {
    fn new(device: &wgpu::Device, size: u64) -> Self {
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("term instances"),
                size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            size,
        }
    }

    fn write(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8], stride: u64) {
        if (data.len() as u64) > self.size {
            *self = Buf::new(
                device,
                (data.len() as u64).next_power_of_two().max(stride * 256),
            );
        }
        if !data.is_empty() {
            queue.write_buffer(&self.buffer, 0, data);
        }
    }

    fn slice(&self, len: u64) -> wgpu::BufferSlice<'_> {
        self.buffer.slice(..len.max(4))
    }
}

struct PaneBufs {
    rects: Buf,
    glyphs: Buf,
    rect_count: u32,
    glyph_count: u32,
    cursor_rects: Buf,
    cursor_glyph: Buf,
    cursor_rect_count: u32,
    cursor_glyph_count: u32,
    /// (gen, bounds, scale) the buffers were filled for
    key: Option<(u64, [u32; 4], u32, u32)>,
    /// the cursor in its buffers, with the (bounds, scale, font) and atlas epoch they were
    /// built for: an unchanged cursor is not uploaded again on every draw
    cursor_drawn: Option<(Cursor, [u32; 4], u32, u32, u64)>,
    atlas_epoch: u64,
    /// drawn since the last trim; closed panes free their buffers
    used: bool,
}

impl PaneBufs {
    fn bytes(&self) -> u64 {
        [
            &self.rects,
            &self.glyphs,
            &self.cursor_rects,
            &self.cursor_glyph,
        ]
        .iter()
        .map(|b| b.size)
        .sum()
    }

    fn new(device: &wgpu::Device) -> Self {
        Self {
            rects: Buf::new(device, RECT * 256),
            glyphs: Buf::new(device, GLYPH * 4096),
            rect_count: 0,
            glyph_count: 0,
            cursor_rects: Buf::new(device, RECT * 8),
            cursor_glyph: Buf::new(device, GLYPH * 2),
            cursor_rect_count: 0,
            cursor_glyph_count: 0,
            key: None,
            cursor_drawn: None,
            atlas_epoch: 0,
            used: false,
        }
    }
}

// ——— glyph atlas ———

/// Starting side: 1024² RGBA = 4 MB; four busy panes used ~400 glyphs. A frame that
/// overflows it right after a clear doubles the texture (up to `ATLAS_MAX`) instead of
/// clearing it every frame (#306); it never shrinks.
const ATLAS: u32 = 1024;
/// 4096² RGBA = 64 MB, or the device's limit if lower.
const ATLAS_MAX: u32 = 4096;

#[derive(Debug, Clone, Copy)]
struct Entry {
    u: u32,
    v: u32,
    w: u32,
    h: u32,
    /// placement relative to the pen position on the baseline (swash convention)
    left: i32,
    top: i32,
    color: bool,
}

/// Shelf-packed RGBA atlas; full of old glyphs → cleared at the end of the frame and refilled
/// with what is visible (rare: a terminal uses a few hundred glyphs).
struct Atlas {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    /// what `grow` rebuilds the bind group with
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// side of the square texture, px
    size: u32,
    /// `ATLAS_MAX` within the device's limit
    max: u32,
    entries: HashMap<(char, Style), Option<Entry>>,
    /// `entries` for ASCII by style: most cells skip the SipHash lookup. None = not rasterized
    ascii: Box<[[Option<Option<Entry>>; 128]; 3]>,
    /// procedural box drawing per exact cell size
    boxes: HashMap<(char, u32, u32), Option<Entry>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    scale: f32,
    font: f32,
    /// physical px from the cell top to the baseline
    baseline: f32,
    scaler: swash::scale::ScaleContext,
    /// bumps on every clear; panes rebuild uvs
    epoch: u64,
    /// cleared and not yet through a whole frame: an overflow now is real, not old glyphs (#366)
    fresh: bool,
    /// an overflow of old glyphs: `Pipeline::trim` clears after the frame. Never mid-frame:
    /// panes prepared earlier in the frame still draw with their uvs (#363)
    clear_due: bool,
    /// the last `alloc` was refused for space: that glyph is not cached as missing
    refused: bool,
}

impl Atlas {
    fn set_scale(&mut self, scale: f32) {
        // glyphs are rasterized at font × scale: a font size change invalidates them too
        if scale != self.scale || font_size() != self.font {
            self.scale = scale;
            self.font = font_size();
            self.baseline = baseline(scale);
            self.clear();
        }
    }

    /// A texture twice the side with the old one copied in: uvs are in pixels, so every
    /// entry and every pane's buffer stays valid.
    fn grow(&mut self) {
        let old = self.size;
        self.size = (self.size * 2).min(self.max);
        let (texture, bind_group) =
            atlas_texture(&self.device, &self.layout, &self.sampler, self.size);
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_texture(
            self.texture.as_image_copy(),
            texture.as_image_copy(),
            wgpu::Extent3d {
                width: old,
                height: old,
                depth_or_array_layers: 1,
            },
        );
        // pending `write_texture`s into the old texture run before this submission
        self.queue.submit([enc.finish()]);
        (self.texture, self.bind_group) = (texture, bind_group);
    }

    fn clear(&mut self) {
        self.entries.clear();
        *self.ascii = [[None; 128]; 3];
        self.boxes.clear();
        (self.shelf_x, self.shelf_y, self.shelf_h) = (0, 0, 0);
        self.epoch += 1;
        self.fresh = true;
        self.clear_due = false;
    }

    fn get(&mut self, queue: &wgpu::Queue, c: char, style: Style) -> Option<Entry> {
        let ascii = c.is_ascii().then_some((style as usize, c as usize));
        if let Some((s, i)) = ascii {
            if let Some(e) = self.ascii[s][i] {
                return e;
            }
        } else if let Some(e) = self.entries.get(&(c, style)) {
            return *e;
        }
        let t = std::time::Instant::now();
        self.refused = false;
        let e = self.rasterize(queue, c, style);
        super::prof::add(&super::prof::RASTER_NS, t);
        super::prof::RASTERS.fetch_add(1, super::prof::R);
        if self.refused {
            return e; // no room now, not "no glyph": tried again once the atlas has space
        }
        self.entries.insert((c, style), e);
        if let Some((s, i)) = ascii {
            self.ascii[s][i] = Some(e);
        }
        e
    }

    /// `t` follows the scale and the font size, and the atlas is cleared when either changes,
    /// so it is not part of the key.
    fn get_box(&mut self, queue: &wgpu::Queue, c: char, w: u32, h: u32, t: u32) -> Option<Entry> {
        if let Some(e) = self.boxes.get(&(c, w, h)) {
            return *e;
        }
        self.refused = false;
        let e = super::boxdraw::render(c, w, h, t).and_then(|mask| {
            let rgba: Vec<u8> = mask.iter().flat_map(|&a| [255, 255, 255, a]).collect();
            let (u, v) = self.alloc(w, h)?;
            self.upload(queue, u, v, w, h, &rgba);
            Some(Entry {
                u,
                v,
                w,
                h,
                left: 0,
                top: 0,
                color: false,
            })
        });
        if !self.refused {
            self.boxes.insert((c, w, h), e);
        }
        e
    }

    fn rasterize(&mut self, queue: &wgpu::Queue, c: char, style: Style) -> Option<Entry> {
        let mut fs = font_system().write().unwrap();
        let fs = fs.raw();
        let size = font_size() * self.scale;
        // shaping picks the fallback font for glyphs JetBrains Mono lacks (⏺ ✻ ⎿ …)
        let mut buf = ct::Buffer::new(fs, ct::Metrics::new(size, cell_h() * self.scale));
        let attrs = ct::Attrs::new()
            .family(ct::Family::Name("JetBrains Mono"))
            .weight(if style == Style::Bold {
                ct::Weight::BOLD
            } else {
                ct::Weight::NORMAL
            });
        let attrs = if style == Style::Italic {
            attrs.style(ct::Style::Italic)
        } else {
            attrs
        };
        buf.set_text(fs, &c.to_string(), &attrs, ct::Shaping::Advanced, None);
        buf.shape_until_scroll(fs, false);
        let g = buf.layout_runs().next()?.glyphs.first()?.clone();
        let img = self.raster(fs, &g, size)?;
        let (w, h) = (img.placement.width, img.placement.height);
        if w == 0 || h == 0 {
            return None;
        }
        let color = matches!(img.content, ct::SwashContent::Color);
        let gm = gamma();
        let rgba: Vec<u8> = match img.content {
            ct::SwashContent::Color => img.data,
            // coverage → alpha with a gamma lift; rgb unused for masks
            _ => img
                .data
                .iter()
                .flat_map(|&a| {
                    let a = ((a as f32 / 255.0).powf(1.0 / gm) * 255.0).round() as u8;
                    [255, 255, 255, a]
                })
                .collect(),
        };
        let (u, v) = self.alloc(w, h)?;
        self.upload(queue, u, v, w, h, &rgba);
        Some(Entry {
            u,
            v,
            w,
            h,
            left: img.placement.left,
            top: img.placement.top,
            color,
        })
    }

    /// Rasterizes with swash directly: cosmic-text's SwashCache has no emboldening knob.
    fn raster(
        &mut self,
        fs: &mut ct::FontSystem,
        g: &ct::LayoutGlyph,
        size: f32,
    ) -> Option<ct::SwashImage> {
        use swash::scale::{Render, Source, StrikeWith};
        let font = fs.get_font(g.font_id, g.font_weight)?;
        let mut scaler = self
            .scaler
            .builder(font.as_swash())
            .size(size)
            .hint(true)
            .build();
        let render = |scaler: &mut swash::scale::Scaler, emb: f32| {
            Render::new(&[
                Source::ColorOutline(0),
                Source::ColorBitmap(StrikeWith::BestFit),
                Source::Outline,
            ])
            .format(swash::zeno::Format::Alpha)
            .embolden(emb)
            .render(scaler, g.glyph_id)
        };
        // swash emboldens along the contour direction: on reversed contours (JetBrains
        // Mono's `i`) a positive strength thins the stem, so the sign giving more ink wins
        let e = embolden();
        let ink = |img: &Option<ct::SwashImage>| {
            img.as_ref()
                .map_or(0, |i| i.data.iter().map(|&a| a as u32).sum::<u32>())
        };
        let (plus, minus) = (render(&mut scaler, e), render(&mut scaler, -e));
        if ink(&minus) > ink(&plus) {
            minus
        } else {
            plus
        }
    }

    fn upload(&self, queue: &wgpu::Queue, u: u32, v: u32, w: u32, h: u32, rgba: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: u, y: v, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Next free spot on the current shelf; a new shelf when the row is full. A full texture
    /// grows if it was just cleared (the visible glyphs need it); otherwise the glyph is
    /// refused and the atlas is cleared after the frame.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (w1, h1) = (w + 1, h + 1); // 1px gutter between glyphs
        if w1 > self.size || h1 > self.size {
            return None;
        }
        if self.shelf_x + w1 > self.size {
            self.shelf_y += self.shelf_h;
            (self.shelf_x, self.shelf_h) = (0, 0);
        }
        if self.shelf_y + h1 > self.size {
            if !self.fresh || self.size == self.max {
                self.refused = true;
                // at the largest size a fresh atlas holds what fits; clearing would only repeat
                self.clear_due |= !self.fresh;
                return None;
            }
            // the new shelf starts below the old texture: it fits, h1 <= old size
            self.grow();
        }
        let at = (self.shelf_x, self.shelf_y);
        self.shelf_x += w1;
        self.shelf_h = self.shelf_h.max(h1);
        Some(at)
    }
}

/// Baseline offset in the cell, in physical px: cosmic-text layout of a line cell_h() high,
/// the same box the canvas path draws text in.
fn baseline(scale: f32) -> f32 {
    let mut fs = font_system().write().unwrap();
    let fs = fs.raw();
    let mut buf = ct::Buffer::new(fs, ct::Metrics::new(font_size() * scale, cell_h() * scale));
    let attrs = ct::Attrs::new().family(ct::Family::Name("JetBrains Mono"));
    buf.set_text(fs, "M", &attrs, ct::Shaping::Basic, None);
    buf.shape_until_scroll(fs, false);
    buf.layout_runs()
        .next()
        .map_or(cell_h() * scale * 0.75, |r| r.line_y)
        .round()
}

// ——— pipelines ———

pub struct Pipeline {
    rect_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    atlas: Atlas,
    panes: HashMap<usize, PaneBufs>,
    /// sRGB surface: colors go in linear
    linear: bool,
}

const SHADER: &str = r#"
var<private> corners: array<vec2<f32>, 6> = array<vec2<f32>, 6>(
    vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
    vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
);

struct RectOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn rect_vs(@builtin(vertex_index) i: u32, @location(0) rect: vec4<f32>, @location(1) color: vec4<f32>) -> RectOut {
    var o: RectOut;
    o.pos = vec4(mix(rect.xy, rect.zw, corners[i]), 0.0, 1.0);
    o.color = color;
    return o;
}

@fragment
fn rect_fs(o: RectOut) -> @location(0) vec4<f32> {
    return o.color;
}

struct GlyphOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) flags: f32,
};

@group(0) @binding(0) var atlas: texture_2d<f32>;
@group(0) @binding(1) var atlas_sampler: sampler;

@vertex
fn glyph_vs(
    @builtin(vertex_index) i: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) flags: f32,
) -> GlyphOut {
    var o: GlyphOut;
    let t = corners[i];
    o.pos = vec4(mix(rect.xy, rect.zw, t), 0.0, 1.0);
    o.uv = mix(uv.xy, uv.zw, t);
    o.color = color;
    o.flags = flags;
    return o;
}

@fragment
fn glyph_fs(o: GlyphOut) -> @location(0) vec4<f32> {
    let s = textureSample(atlas, atlas_sampler, o.uv / vec2<f32>(textureDimensions(atlas)));
    if (o.flags > 0.5) {
        // color glyph (emoji): straight alpha in the atlas
        return vec4(s.rgb * s.a, s.a);
    }
    return o.color * s.a;
}
"#;

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    (vs, fs): (&str, &str),
    stride: u64,
    attributes: &[wgpu::VertexAttribute],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("term"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vs),
            compilation_options: Default::default(),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: stride,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes,
            }],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview: None,
        cache: None,
    })
}

/// The atlas texture of side `size` and the bind group the glyph pipeline samples it with.
fn atlas_texture(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    size: u32,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("term atlas"),
        size: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("term atlas"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("term"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("term atlas"),
            // glyphs land pixel for pixel; filtering would only blur them
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("term atlas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let (texture, bind_group) = atlas_texture(device, &bind_layout, &sampler, ATLAS);
        let rect_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("term rects"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let glyph_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("term glyphs"),
            bind_group_layouts: &[&bind_layout],
            push_constant_ranges: &[],
        });
        Self {
            rect_pipeline: pipeline(
                device,
                &module,
                &rect_layout,
                format,
                ("rect_vs", "rect_fs"),
                RECT,
                &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
            ),
            glyph_pipeline: pipeline(
                device,
                &module,
                &glyph_layout,
                format,
                ("glyph_vs", "glyph_fs"),
                GLYPH,
                &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32],
            ),
            atlas: Atlas {
                device: device.clone(),
                queue: queue.clone(),
                texture,
                bind_group,
                layout: bind_layout,
                sampler,
                size: ATLAS,
                max: ATLAS_MAX.min(device.limits().max_texture_dimension_2d),
                entries: HashMap::new(),
                ascii: Box::new([[None; 128]; 3]),
                boxes: HashMap::new(),
                shelf_x: 0,
                shelf_y: 0,
                shelf_h: 0,
                scale: 0.0,
                font: 0.0,
                baseline: 0.0,
                scaler: swash::scale::ScaleContext::new(),
                epoch: 0,
                fresh: false,
                clear_due: false,
                refused: false,
            },
            panes: HashMap::new(),
            linear: format.is_srgb(),
        }
    }

    fn trim(&mut self) {
        self.panes.retain(|_, p| std::mem::take(&mut p.used));
        let a = &mut self.atlas;
        a.fresh = false;
        // every pane rebuilds on the next frame (`epoch`); an idle window gets one from the
        // app's 2 s Tick, since any message redraws
        if a.clear_due {
            a.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::{blend, color_of, SELECTION};
    use super::*;

    fn snapshot_frame(s: &TermShared, size: Size) -> Frame {
        let mut snap = Snapshot::default();
        snap.capture(s, s.rows().min((size.height / cell_h()) as usize + 1));
        build_frame(&snap, size)
    }

    /// The frame builder as it was under the lock: cells straight from the grid, runs with
    /// their own text. Kept as the reference for `snapshot_frame_matches_direct_build`.
    fn direct_frame(s: &TermShared, size: Size) -> Frame {
        struct OldRun {
            col: usize,
            len: usize,
            text: String,
            fg: Color,
            bg: Color,
            bold: bool,
            italic: bool,
            underline: bool,
            strike: bool,
            cols: Vec<usize>,
        }
        let rows = s.rows().min((size.height / cell_h()) as usize + 1);
        let rc = s.term.renderable_content();
        let display_offset = rc.display_offset as i32;
        let sel = rc.selection;
        let mut lines: Vec<Vec<OldRun>> = (0..rows).map(|_| Vec::new()).collect();
        for indexed in rc.display_iter {
            let point = indexed.point;
            let vrow = point.line.0 + display_offset;
            if vrow < 0 || vrow as usize >= rows {
                continue;
            }
            let runs = &mut lines[vrow as usize];
            let col = point.column.0;
            let cell = indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                if let Some(run) = runs.last_mut() {
                    if run.col + run.len == col {
                        run.len += 1;
                    }
                }
                continue;
            }
            let (mut fg, mut bg) = (
                color_of(&cell.fg, true, cell.flags.contains(Flags::DIM)),
                color_of(&cell.bg, false, false),
            );
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if sel.is_some_and(|r| r.contains(point)) {
                bg = blend(bg, SELECTION);
            }
            let c = if cell.flags.contains(Flags::HIDDEN) {
                ' '
            } else {
                cell.c
            };
            let (bold, italic) = (
                cell.flags.contains(Flags::BOLD),
                cell.flags.contains(Flags::ITALIC),
            );
            let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);
            let strike = cell.flags.contains(Flags::STRIKEOUT);
            match runs.last_mut() {
                Some(r)
                    if r.fg == fg
                        && r.bg == bg
                        && r.bold == bold
                        && r.italic == italic
                        && r.underline == underline
                        && r.strike == strike
                        && r.col + r.len == col =>
                {
                    r.text.push(c);
                    r.cols.push(col);
                    r.len += 1;
                }
                _ => runs.push(OldRun {
                    col,
                    len: 1,
                    text: c.to_string(),
                    fg,
                    bg,
                    bold,
                    italic,
                    underline,
                    strike,
                    cols: vec![col],
                }),
            }
        }
        let mut f = Frame::default();
        f.rects.push(Rect {
            x: 0.0,
            y: 0.0,
            w: size.width,
            h: size.height,
            color: BG,
        });
        for (row, runs) in lines.iter().enumerate() {
            let y = PAD_Y + row as f32 * cell_h();
            for run in runs {
                let x = PAD_X + run.col as f32 * cell_w();
                let w = run.len as f32 * cell_w();
                if run.bg != BG {
                    f.rects.push(Rect {
                        x,
                        y,
                        w,
                        h: cell_h(),
                        color: run.bg,
                    });
                }
                for (on, dy) in [
                    (run.underline, cell_h() - 3.0),
                    (run.strike, cell_h() / 2.0),
                ] {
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
                for (c, &col) in run.text.chars().zip(&run.cols) {
                    if c != ' ' {
                        f.glyphs.push(Glyph {
                            c,
                            style: match (run.bold, run.italic) {
                                (true, _) => Style::Bold,
                                (false, true) => Style::Italic,
                                _ => Style::Regular,
                            },
                            x: PAD_X + col as f32 * cell_w(),
                            y,
                            color: run.fg,
                        });
                    }
                }
            }
        }
        f
    }

    #[test]
    fn snapshot_frame_matches_direct_build() {
        let mut s = TermShared::new(40, 8);
        for i in 0..30 {
            s.feed(format!("history {i}\r\n").as_bytes());
        }
        s.feed(
            "plain \x1b[31mred\x1b[0m \x1b[48;5;22mbg\x1b[0m \x1b[38;2;1;2;3mrgb\x1b[0m\r\n"
                .as_bytes(),
        );
        s.feed(
            "\x1b[1mb\x1b[3mbi\x1b[0m\x1b[3mi\x1b[0m \x1b[4mu\x1b[0m \x1b[9ms\x1b[0m\r\n"
                .as_bytes(),
        );
        s.feed("\x1b[7minv\x1b[0m \x1b[2mdim\x1b[0m \x1b[8mhid\x1b[0m\r\n".as_bytes());
        s.feed("\x1b[41m日本語\x1b[0m a🙂b \x1b[32m日\x1b[33mx\x1b[0m\r\n".as_bytes());
        s.feed(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ \xe2\x94\x80\r\n");
        // a wide char that does not fit wraps and leaves a leading spacer
        s.feed(format!("{}日\r\n", "w".repeat(39)).as_bytes());
        let size = Size::new(400.0, 200.0);
        let same = |s: &TermShared, size: Size, what: &str| {
            assert_eq!(
                format!("{:?}", snapshot_frame(s, size)),
                format!("{:?}", direct_frame(s, size)),
                "{what}"
            );
        };
        same(&s, size, "colours, styles, wide chars, hyperlink");
        same(&s, Size::new(400.0, 40.0), "fewer rows than the grid");
        s.select_span(1, 2, 12);
        same(&s, size, "selection");
        s.scroll_display(12);
        same(&s, size, "scrollback");
        let f = snapshot_frame(&s, size);
        assert!(f.glyphs.iter().any(|g| g.c == 'h'), "history is visible");
        s.select_span(0, 0, 3);
        same(&s, size, "selection in scrollback");
        s.scroll_to_bottom();
        s.feed(b"\x1b[?1049h\x1b[2J\x1b[42malt\x1b[0m");
        same(&s, size, "alternate screen");
    }

    /// A PTY taller than the pane (another client's size): the bottom rows are drawn from the
    /// top of the pane, so the prompt and cursor stay in view.
    #[test]
    fn a_taller_pty_shows_its_bottom() {
        let mut s = TermShared::new(20, 4);
        let height = 130.0;
        assert!(s.fit(300.0, height));
        let (cols, rows) = s.want();
        s.set_pty(cols, rows + 5);
        s.feed(format!("\x1b[1;1HTOP\x1b[{};1Hbot", rows + 5).as_bytes());
        let f = snapshot_frame(&s, Size::new(300.0, height));
        let last = PAD_Y + (f32::from(rows) - 1.0) * cell_h();
        assert!(
            f.glyphs.iter().any(|g| g.c == 'b' && g.y == last),
            "bottom row on the last line"
        );
        assert!(
            !f.glyphs.iter().any(|g| g.c == 'T'),
            "the top row is cropped"
        );
        assert!(cursor(&s).len > 0, "the cursor is in view");
    }

    #[test]
    fn frame_has_backgrounds_and_glyphs() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"ab \x1b[41mX\x1b[0m");
        let f = snapshot_frame(&s, Size::new(400.0, 100.0));
        // full background + red cell behind X
        assert_eq!(f.rects.len(), 2);
        // spaces are not glyphs
        let cs: String = f.glyphs.iter().map(|g| g.c).collect();
        assert_eq!(cs, "abX");
        assert_eq!(f.glyphs[2].x, PAD_X + 3.0 * cell_w());
    }

    #[test]
    fn underline_is_a_rect() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"\x1b[4mU\x1b[0m");
        let f = snapshot_frame(&s, Size::new(400.0, 100.0));
        // background + underline under U
        assert_eq!(f.rects.len(), 2);
        assert_eq!(f.rects[1].h, 1.0);
    }

    #[test]
    fn block_cursor_shows_the_glyph_under_it() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"ab\x1b[D"); // cursor back onto `b`
        let c = cursor(&s);
        assert_eq!(c.len, 1);
        assert_eq!(c.glyph.map(|g| g.c), Some('b'));
        // unfocused pane: hollow outline, no glyph
        s.focused = false;
        let c = cursor(&s);
        assert_eq!(c.len, 4);
        assert!(c.glyph.is_none());
    }

    /// A device, its queue and a pipeline for the GPU tests; `None` and a "skipped" line
    /// without a wgpu adapter, a panic instead when `PROTOAGENT_REQUIRE_GPU` is set.
    fn gpu() -> Option<(wgpu::Device, wgpu::Queue, Pipeline)> {
        use shader::Pipeline as _;
        let instance = wgpu::Instance::default();
        let Ok(adapter) = iced::futures::executor::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
        ) else {
            assert!(
                std::env::var_os("PROTOAGENT_REQUIRE_GPU").is_none(),
                "no wgpu adapter, but PROTOAGENT_REQUIRE_GPU is set"
            );
            eprintln!("no wgpu adapter, skipped");
            return None;
        };
        let (device, queue) = iced::futures::executor::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor::default()),
        )
        .expect("device");
        let pipeline = Pipeline::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);
        Some((device, queue, pipeline))
    }

    /// ASCII entries come from the fast table and match the map; an unchanged cursor is not
    /// uploaded again, a moved one is.
    #[test]
    fn ascii_fast_path_and_cursor_reuse() {
        use shader::Primitive as _;
        let Some((device, queue, mut pipeline)) = gpu() else {
            return;
        };
        let atlas = &mut pipeline.atlas;
        atlas.set_scale(1.0);
        let e = atlas.get(&queue, 'a', Style::Bold).expect("a has a bitmap");
        let cached = atlas.ascii[Style::Bold as usize]['a' as usize].flatten();
        let mapped = atlas.entries[&('a', Style::Bold)].expect("in the map too");
        assert_eq!(
            (cached.map(|c| (c.u, c.v)), mapped.u),
            (Some((e.u, e.v)), e.u)
        );
        atlas.clear();
        assert!(atlas.ascii[Style::Bold as usize]['a' as usize].is_none());

        let shared = Arc::new(Mutex::new(TermShared::new(20, 3)));
        shared.lock().unwrap().feed(b"ab");
        let grid = Grid {
            shared: Arc::clone(&shared),
        };
        let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(400.0, 100.0));
        let viewport = Viewport::with_physical_size(Size::new(400, 100), 1.0);
        let state = GridState::default();
        let draw = || {
            <Grid as shader::Program<()>>::draw(&grid, &state, mouse::Cursor::Unavailable, bounds)
        };
        let prim = draw();
        prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        fn pane(p: &mut Pipeline) -> &mut PaneBufs {
            p.panes.values_mut().next().expect("pane")
        }
        // a marker the upload would overwrite
        pane(&mut pipeline).cursor_rect_count = 99;
        draw().prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        assert_eq!(
            pane(&mut pipeline).cursor_rect_count,
            99,
            "same cursor: no upload"
        );
        shared.lock().unwrap().feed(b"c");
        draw().prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        assert_ne!(
            pane(&mut pipeline).cursor_rect_count,
            99,
            "the cursor moved"
        );
    }

    /// A glyph refused for space is not cached as missing: it shows once the atlas has room
    /// again (#305). Skipped without a wgpu adapter.
    #[test]
    fn a_glyph_refused_for_space_is_not_cached_as_missing() {
        let Some((_, queue, mut pipeline)) = gpu() else {
            return;
        };
        let atlas = &mut pipeline.atlas;
        atlas.set_scale(1.0);
        // full of old glyphs: refused now, cleared after the frame (#366)
        atlas.fresh = false;
        atlas.shelf_y = atlas.size;
        let epoch = atlas.epoch;
        assert!(atlas.get(&queue, 'a', Style::Regular).is_none());
        assert!(atlas.get_box(&queue, '─', 8, 16, 1).is_none());
        assert!(atlas.ascii[Style::Regular as usize]['a' as usize].is_none());
        assert!(!atlas.entries.contains_key(&('a', Style::Regular)));
        assert!(!atlas.boxes.contains_key(&('─', 8, 16)));
        assert_eq!(atlas.size, ATLAS, "old glyphs do not grow the atlas (#366)");
        assert_eq!(atlas.epoch, epoch, "no clear mid-frame (#363)");
        assert!(atlas.clear_due);
        // the end of the frame clears the atlas and the next frame gets the glyph
        shader::Pipeline::trim(&mut pipeline);
        let atlas = &mut pipeline.atlas;
        assert_eq!(atlas.epoch, epoch + 1);
        assert!(atlas.get(&queue, 'a', Style::Regular).is_some());
    }

    /// An overflow right after a clear grows the atlas by copying: entries keep their pixel
    /// uvs and no pane has to rebuild (#363). Skipped without a wgpu adapter.
    #[test]
    fn growth_keeps_the_glyphs_in_place() {
        let Some((_, queue, mut pipeline)) = gpu() else {
            return;
        };
        let atlas = &mut pipeline.atlas;
        atlas.set_scale(1.0);
        let a = atlas.get(&queue, 'a', Style::Regular).expect("a");
        let epoch = atlas.epoch;
        atlas.shelf_y = atlas.size;
        assert!(atlas.get(&queue, 'b', Style::Regular).is_some());
        assert_eq!(atlas.size, 2 * ATLAS, "grew");
        assert_eq!(atlas.epoch, epoch, "no rebuild");
        let kept = atlas.get(&queue, 'a', Style::Regular).expect("a");
        assert_eq!((kept.u, kept.v), (a.u, a.v));
    }

    /// One pane whose unique glyphs exceed the atlas: `prepare` cleared it and recursed
    /// with the guard reset, until the stack overflowed (#212). Skipped without a wgpu adapter.
    #[test]
    fn atlas_overflow_in_one_pane_terminates() {
        use shader::Primitive as _;
        let Some((device, queue, mut pipeline)) = gpu() else {
            return;
        };
        // the #212 path: no room to grow
        pipeline.atlas.max = ATLAS;
        // CJK at 2x is ~30 px square: ~1500 fit the atlas, the screen has 2500 distinct ones
        let (cols, rows) = (100, 50);
        let text: String = (0..rows)
            .map(|r| {
                let line: String = (0..cols / 2)
                    .filter_map(|c| char::from_u32(0x4E00 + (r * cols / 2 + c) as u32))
                    .collect();
                line + "\r\n"
            })
            .collect();
        let shared = Arc::new(Mutex::new(TermShared::new(cols, rows)));
        shared.lock().unwrap().feed(text.as_bytes());
        let grid = Grid {
            shared: Arc::clone(&shared),
        };
        let size = Size::new(
            cols as f32 * cell_w() + 2.0 * PAD_X,
            rows as f32 * cell_h() + 2.0 * PAD_Y,
        );
        let bounds = Rectangle::new(iced::Point::ORIGIN, size);
        let viewport = Viewport::with_physical_size(
            Size::new((size.width * 2.0) as u32, (size.height * 2.0) as u32),
            2.0,
        );
        let prim = <Grid as shader::Program<()>>::draw(
            &grid,
            &GridState::default(),
            mouse::Cursor::Unavailable,
            bounds,
        );
        for _ in 0..2 {
            prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        }
        // the glyphs past the end are dropped, not cleared for again (#212)
        assert_eq!(pipeline.atlas.epoch, 1, "one clear, for the first scale");
        let pane = pipeline.panes.values().next().expect("pane");
        assert!(pane.glyph_count > 0);
        assert!(
            pane.glyph_count < (cols / 2 * rows) as u32,
            "the screen must overflow the atlas"
        );

        // with room to grow the same screen fits a bigger atlas, and new output no longer
        // clears it on every rebuild (#306, #331)
        let mut pipeline = <Pipeline as shader::Pipeline>::new(
            &device,
            &queue,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        );
        prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        assert!(pipeline.atlas.size > ATLAS, "grew");
        let epoch = pipeline.atlas.epoch;
        shared.lock().unwrap().feed(b"x");
        let prim = <Grid as shader::Program<()>>::draw(
            &grid,
            &GridState::default(),
            mouse::Cursor::Unavailable,
            bounds,
        );
        prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
        assert_eq!(pipeline.atlas.epoch, epoch, "a rebuild keeps the atlas");
    }

    /// Parser-under-load benchmark; numbers live in terminal-render.md §9.
    /// `PROTOAGENT_UI_PROF=1 cargo test --release -p protoagent-ui --lib \
    ///   frame_lock_bench -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "benchmark: needs a wgpu adapter and PROTOAGENT_UI_PROF=1"]
    fn frame_lock_bench() {
        use crate::termw::prof;
        use shader::{Pipeline as _, Primitive as _};
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        use std::time::{Duration, Instant};

        assert!(prof::on(), "run with PROTOAGENT_UI_PROF=1");
        let instance = wgpu::Instance::default();
        let adapter = iced::futures::executor::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
        )
        .expect("adapter");
        let (device, queue) = iced::futures::executor::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor::default()),
        )
        .expect("device");
        println!("adapter: {}", adapter.get_info().name);
        let mut pipeline = Pipeline::new(&device, &queue, wgpu::TextureFormat::Bgra8UnormSrgb);

        fn screen(cols: usize, rows: usize, kind: &str) -> Vec<u8> {
            let mut out = Vec::new();
            for r in 0..rows * 8 {
                match kind {
                    "plain" => out.extend((0..cols - 1).map(|c| b'a' + ((c + r) % 26) as u8)),
                    "cyrillic" => {
                        let line: String = (0..cols - 1)
                            .map(|c| char::from_u32(0x430 + ((c + r) % 32) as u32).unwrap_or('я'))
                            .collect();
                        out.extend(line.bytes());
                    }
                    _ => {
                        for c in 0..cols - 1 {
                            let ch = (b'a' + ((c + r) % 26) as u8) as char;
                            let n = (c * 7 + r) % 255;
                            out.extend(format!("\x1b[38;5;{n}m{ch}").bytes());
                        }
                        out.extend(b"\x1b[0m");
                    }
                }
                out.extend(b"\r\n");
            }
            out
        }

        fn line(name: &str, v: &mut [f64]) {
            v.sort_by(f64::total_cmp);
            let n = v.len().max(1);
            let at = |q: usize| v.get(n * q / 100).copied().unwrap_or(0.0);
            println!(
                "  {name:<12} p50 {:>7.3} p99 {:>7.3} ms (n={})",
                at(50),
                at(99),
                v.len()
            );
        }

        for (cols, rows, kind) in [
            (286, 63, "plain"),
            (286, 63, "cyrillic"),
            (286, 63, "colour"),
            (120, 80, "colour"),
        ] {
            let stream = screen(cols, rows, kind);
            let (w, h) = (
                cols as f32 * cell_w() + 2.0 * PAD_X,
                rows as f32 * cell_h() + 2.0 * PAD_Y,
            );
            let bounds = Rectangle::new(iced::Point::ORIGIN, Size::new(w, h));
            let viewport = Viewport::with_physical_size(Size::new(w as u32, h as u32), 1.0);
            let shared = Arc::new(Mutex::new(TermShared::new(cols, rows)));
            shared.lock().unwrap().feed(&stream);
            let grid = Grid {
                shared: Arc::clone(&shared),
            };
            let state = GridState::default();
            let delta = |c: &AtomicU64| c.swap(0, Relaxed) as f64 / 1e6;

            // one draw + prepare, paced like the worker's 8 ms wake-up
            let mut frame_loop = |secs: u64, pace: bool, bump: bool| {
                let (mut wait, mut hold, mut build, mut draw, mut prep) =
                    (vec![], vec![], vec![], vec![], vec![]);
                let end = Instant::now() + Duration::from_secs(secs);
                while Instant::now() < end {
                    if bump {
                        shared.lock().unwrap().gen += 1;
                    }
                    delta(&prof::LOCK_WAIT_NS);
                    delta(&prof::LOCK_HOLD_NS);
                    delta(&prof::FRAME_NS);
                    let t = Instant::now();
                    let prim = <Grid as shader::Program<()>>::draw(
                        &grid,
                        &state,
                        mouse::Cursor::Unavailable,
                        bounds,
                    );
                    draw.push(t.elapsed().as_secs_f64() * 1e3);
                    wait.push(delta(&prof::LOCK_WAIT_NS));
                    hold.push(delta(&prof::LOCK_HOLD_NS));
                    build.push(delta(&prof::FRAME_NS));
                    let t = Instant::now();
                    prim.prepare(&mut pipeline, &device, &queue, &bounds, &viewport);
                    prep.push(t.elapsed().as_secs_f64() * 1e3);
                    queue.submit([]);
                    let _ = device.poll(wgpu::PollType::Poll);
                    if pace {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
                line("draw total", &mut draw);
                line("frame build", &mut build);
                line("lock wait", &mut wait);
                line("lock hold", &mut hold);
                line("prepare", &mut prep);
            };

            println!("{kind} {cols}x{rows}, no parser, unpaced");
            frame_loop(2, false, true);

            // relock: the unyielding loop that starved the UI; feed_chunks: the worker's real
            // pacing on a log replay; gap: 200 us stands for the socket read between batches
            for mode in ["relock", "feed_chunks", "gap"] {
                println!("{kind} {cols}x{rows}, parser {mode}, 8 ms pace");
                let stop = Arc::new(AtomicBool::new(false));
                let worker = {
                    let (shared, stop, stream) =
                        (Arc::clone(&shared), Arc::clone(&stop), stream.clone());
                    std::thread::spawn(move || {
                        let (mut bytes, mut waits, t0) = (0usize, Vec::new(), Instant::now());
                        'run: loop {
                            for chunk in stream.chunks(crate::termw::FEED_CHUNK) {
                                if stop.load(Relaxed) {
                                    break 'run;
                                }
                                let t = Instant::now();
                                let mut s = shared.lock().unwrap();
                                waits.push(t.elapsed().as_secs_f64() * 1e3);
                                s.feed(chunk);
                                bytes += chunk.len();
                                drop(s);
                                match mode {
                                    "feed_chunks" => std::thread::sleep(crate::termw::FEED_YIELD),
                                    "gap" => std::thread::sleep(Duration::from_micros(200)),
                                    _ => {}
                                }
                            }
                        }
                        (bytes as f64 / 1e6 / t0.elapsed().as_secs_f64(), waits)
                    })
                };
                frame_loop(4, true, false);
                stop.store(true, Relaxed);
                let (mbs, mut waits) = worker.join().expect("worker");
                line("worker wait", &mut waits);
                println!("  feed {mbs:.1} MB/s");
            }
        }
    }
}
