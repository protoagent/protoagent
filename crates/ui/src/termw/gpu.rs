//! GPU terminal (docs/components/terminal-render.md): cell backgrounds, decorations, glyphs and
//! the cursor as instanced draws, glyphs rasterized once into an atlas. The canvas stacked on
//! top keeps input, the hover link and the scrollbar.

use super::{build_lines, Run, TermShared, BG, CELL_H, CELL_W, FONT_SIZE, PAD_X, PAD_Y};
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
pub struct GridState(RefCell<Option<(u64, Size, Arc<Frame>)>>);

impl<M> shader::Program<M> for Grid {
    type State = GridState;
    type Primitive = GridPrimitive;

    fn draw(&self, st: &GridState, _: mouse::Cursor, bounds: Rectangle) -> GridPrimitive {
        let s = self.shared.lock().unwrap();
        let size = bounds.size();
        let mut cached = st.0.borrow_mut();
        let frame = match &*cached {
            Some((gen, sz, f)) if *gen == s.gen && *sz == size => Arc::clone(f),
            _ => {
                let t = std::time::Instant::now();
                let f = Arc::new(build_frame(&s, size));
                super::prof::add(&super::prof::FRAME_NS, t);
                super::prof::FRAMES.fetch_add(1, super::prof::R);
                *cached = Some((s.gen, size, Arc::clone(&f)));
                f
            }
        };
        GridPrimitive {
            pane: Arc::as_ptr(&self.shared) as usize,
            gen: s.gen,
            frame,
            cursor: cursor(&s),
        }
    }
}

/// What a pane looks like, in logical pixels; no GPU types — testable without a device.
#[derive(Debug, Default)]
pub struct Frame {
    rects: Vec<Rect>,
    glyphs: Vec<Glyph>,
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Color,
}

#[derive(Debug, Clone, Copy)]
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

fn build_frame(s: &TermShared, size: Size) -> Frame {
    let rows = s.rows().min((size.height / CELL_H) as usize + 1);
    let mut f = Frame::default();
    f.rects.push(Rect {
        x: 0.0,
        y: 0.0,
        w: size.width,
        h: size.height,
        color: BG,
    });
    for (row, runs) in build_lines(s, rows).iter().enumerate() {
        let y = PAD_Y + row as f32 * CELL_H;
        for run in runs {
            if run.bg != BG {
                f.rects.push(Rect {
                    x: PAD_X + run.col as f32 * CELL_W,
                    y,
                    w: run.len as f32 * CELL_W,
                    h: CELL_H,
                    color: run.bg,
                });
            }
            let w = run.len as f32 * CELL_W;
            let x = PAD_X + run.col as f32 * CELL_W;
            for (on, dy) in [(run.underline, CELL_H - 3.0), (run.strike, CELL_H / 2.0)] {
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
            let style = style_of(run);
            for (c, &col) in run.text.chars().zip(&run.cols) {
                if c != ' ' {
                    f.glyphs.push(Glyph {
                        c,
                        style,
                        x: PAD_X + col as f32 * CELL_W,
                        y,
                        color: run.fg,
                    });
                }
            }
        }
    }
    f
}

/// Port of the canvas `draw_cursor`: DECSCUSR shapes, hollow when the pane is unfocused,
/// the glyph under a block cursor in the background color.
fn cursor(s: &TermShared) -> Cursor {
    let mut out = Cursor::default();
    let rc = s.term.renderable_content();
    let shape = rc.cursor.shape;
    let row = rc.cursor.point.line.0 + rc.display_offset as i32;
    let blinking = s.term.cursor_style().blinking;
    if shape == CursorShape::Hidden
        || row < 0
        || row as usize >= s.rows()
        || (s.focused && blinking && !s.blink_on)
    {
        return out;
    }
    let (x, y) = (
        PAD_X + rc.cursor.point.column.0 as f32 * CELL_W,
        PAD_Y + row as f32 * CELL_H,
    );
    let c = crate::theme::FG;
    let rect = |x, y, w, h, color| Rect { x, y, w, h, color };
    match (shape, s.focused) {
        (CursorShape::Beam, _) => out.rects.push(rect(x, y, 2.0, CELL_H, c)),
        (CursorShape::Underline, _) => out.rects.push(rect(x, y + CELL_H - 2.0, CELL_W, 2.0, c)),
        (CursorShape::HollowBlock, _) | (_, false) => out.rects.extend([
            rect(x, y, CELL_W, 1.0, c),
            rect(x, y + CELL_H - 1.0, CELL_W, 1.0, c),
            rect(x, y, 1.0, CELL_H, c),
            rect(x + CELL_W - 1.0, y, 1.0, CELL_H, c),
        ]),
        _ => {
            out.rects
                .push(rect(x, y, CELL_W, CELL_H, Color { a: 0.85, ..c }));
            let ch = s.term.grid()[rc.cursor.point].c;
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
#[derive(Debug, Default)]
struct Cursor {
    rects: Vec<Rect>,
    glyph: Option<Glyph>,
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
        let (mut out, mut count) = (Vec::new(), 0);
        let n = ATLAS as f32;
        for g in glyphs {
            let cell = [
                self.sx(g.x),
                self.sy(g.y),
                self.sx(g.x + CELL_W),
                self.sy(g.y + CELL_H),
            ];
            // box drawing fills its exact cell; cells are 8 or 9 px wide and 20 or 21 px high,
            // and squeezing one mask into both dropped the very row the line was on
            let (e, quad) = if super::boxdraw::covers(g.c) {
                let (w, h) = ((cell[2] - cell[0]) as u32, (cell[3] - cell[1]) as u32);
                let Some(e) = atlas.get_box(queue, g.c, w, h) else {
                    continue;
                };
                (e, cell)
            } else {
                let Some(e) = atlas.get(queue, g.c, g.style) else {
                    continue;
                };
                // the spacing is split evenly around the glyph
                let x0 = self.sx(g.x + super::LETTER_SPACING / 2.0) + e.left as f32;
                let y0 = self.sy(g.y) + atlas.baseline - e.top as f32;
                (e, [x0, y0, x0 + e.w as f32, y0 + e.h as f32])
            };
            push_f32(&mut out, &self.ndc(quad[0], quad[1], quad[2], quad[3]));
            push_f32(
                &mut out,
                &[
                    e.u as f32 / n,
                    e.v as f32 / n,
                    (e.u + e.w) as f32 / n,
                    (e.v + e.h) as f32 / n,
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
        );
        p.atlas.set_scale(scale);
        let geo = Geo {
            scale,
            origin: (bounds.x * scale, bounds.y * scale),
            size: (bounds.width * scale, bounds.height * scale),
            linear: p.linear,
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
            // the atlas overflowed and was cleared mid-frame: uvs above may point at reused space
            if p.atlas.epoch != epoch && p.atlas.cleared_this_frame {
                let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
                pane.key = None;
                return self.prepare(p, device, queue, bounds, viewport);
            }
            let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
            pane.rects.write(device, queue, &rects, RECT);
            pane.glyphs.write(device, queue, &glyphs, GLYPH);
            pane.rect_count = self.frame.rects.len() as u32;
            pane.glyph_count = count;
            pane.key = Some(key);
            pane.atlas_epoch = p.atlas.epoch;
        }
        let rects = geo.rects(&self.cursor.rects);
        let (glyph, count) = geo.glyphs(&mut p.atlas, queue, self.cursor.glyph.iter());
        let pane = p.panes.get_mut(&self.pane).expect("pane inserted above");
        pane.cursor_rects.write(device, queue, &rects, RECT);
        pane.cursor_glyph.write(device, queue, &glyph, GLYPH);
        pane.cursor_rect_count = self.cursor.rects.len() as u32;
        pane.cursor_glyph_count = count;
        super::prof::add(&super::prof::PREP_NS, t_prep);
        if super::prof::on() {
            use super::prof::{ATLAS_FILL, ATLAS_GLYPHS, BUF_BYTES, R};
            let a = &p.atlas;
            ATLAS_GLYPHS.store((a.entries.len() + a.boxes.len()) as u64, R);
            ATLAS_FILL.store(((a.shelf_y + a.shelf_h) as u64 * 1000) / ATLAS as u64, R);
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
    key: Option<(u64, [u32; 4], u32)>,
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
            atlas_epoch: 0,
            used: false,
        }
    }
}

// ——— glyph atlas ———

/// 1024² RGBA = 4 MB: four busy panes used ~400 glyphs, 2% of a 2048² atlas (16 MB);
/// overflow clears and refills, so a rare glyph-heavy screen still fits.
const ATLAS: u32 = 1024;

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

/// Shelf-packed RGBA atlas; full → cleared and refilled with what is visible (rare: a
/// terminal uses a few hundred glyphs).
struct Atlas {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    entries: HashMap<(char, Style), Option<Entry>>,
    /// procedural box drawing per exact cell size
    boxes: HashMap<(char, u32, u32), Option<Entry>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    scale: f32,
    /// physical px from the cell top to the baseline
    baseline: f32,
    scaler: swash::scale::ScaleContext,
    /// bumps on every clear; panes rebuild uvs
    epoch: u64,
    cleared_this_frame: bool,
}

impl Atlas {
    fn set_scale(&mut self, scale: f32) {
        if scale != self.scale {
            self.scale = scale;
            self.baseline = baseline(scale);
            self.clear();
        }
        self.cleared_this_frame = false;
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.boxes.clear();
        (self.shelf_x, self.shelf_y, self.shelf_h) = (0, 0, 0);
        self.epoch += 1;
        self.cleared_this_frame = true;
    }

    fn get(&mut self, queue: &wgpu::Queue, c: char, style: Style) -> Option<Entry> {
        if let Some(e) = self.entries.get(&(c, style)) {
            return *e;
        }
        let t = std::time::Instant::now();
        let e = self.rasterize(queue, c, style);
        super::prof::add(&super::prof::RASTER_NS, t);
        super::prof::RASTERS.fetch_add(1, super::prof::R);
        self.entries.insert((c, style), e);
        e
    }

    fn get_box(&mut self, queue: &wgpu::Queue, c: char, w: u32, h: u32) -> Option<Entry> {
        if let Some(e) = self.boxes.get(&(c, w, h)) {
            return *e;
        }
        let e = super::boxdraw::render(c, w, h).and_then(|mask| {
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
        self.boxes.insert((c, w, h), e);
        e
    }

    fn rasterize(&mut self, queue: &wgpu::Queue, c: char, style: Style) -> Option<Entry> {
        let mut fs = font_system().write().unwrap();
        let fs = fs.raw();
        let size = FONT_SIZE * self.scale;
        // shaping picks the fallback font for glyphs JetBrains Mono lacks (⏺ ✻ ⎿ …)
        let mut buf = ct::Buffer::new(fs, ct::Metrics::new(size, CELL_H * self.scale));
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

    /// Next free spot on the current shelf; a new shelf when the row is full; clear when the
    /// texture is full.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (w1, h1) = (w + 1, h + 1); // 1px gutter between glyphs
        if w1 > ATLAS || h1 > ATLAS {
            return None;
        }
        if self.shelf_x + w1 > ATLAS {
            self.shelf_y += self.shelf_h;
            (self.shelf_x, self.shelf_h) = (0, 0);
        }
        if self.shelf_y + h1 > ATLAS {
            self.clear();
        }
        let at = (self.shelf_x, self.shelf_y);
        self.shelf_x += w1;
        self.shelf_h = self.shelf_h.max(h1);
        Some(at)
    }
}

/// Baseline offset in the cell, in physical px: cosmic-text layout of a line CELL_H high,
/// the same box the canvas path draws text in.
fn baseline(scale: f32) -> f32 {
    let mut fs = font_system().write().unwrap();
    let fs = fs.raw();
    let mut buf = ct::Buffer::new(fs, ct::Metrics::new(FONT_SIZE * scale, CELL_H * scale));
    let attrs = ct::Attrs::new().family(ct::Family::Name("JetBrains Mono"));
    buf.set_text(fs, "M", &attrs, ct::Shaping::Basic, None);
    buf.shape_until_scroll(fs, false);
    buf.layout_runs()
        .next()
        .map_or(CELL_H * scale * 0.75, |r| r.line_y)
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
    let s = textureSample(atlas, atlas_sampler, o.uv);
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

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("term"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("term atlas"),
            size: wgpu::Extent3d {
                width: ATLAS,
                height: ATLAS,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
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
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("term atlas"),
            layout: &bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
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
                texture,
                bind_group,
                entries: HashMap::new(),
                boxes: HashMap::new(),
                shelf_x: 0,
                shelf_y: 0,
                shelf_h: 0,
                scale: 0.0,
                baseline: 0.0,
                scaler: swash::scale::ScaleContext::new(),
                epoch: 0,
                cleared_this_frame: false,
            },
            panes: HashMap::new(),
            linear: format.is_srgb(),
        }
    }

    fn trim(&mut self) {
        self.panes.retain(|_, p| std::mem::take(&mut p.used));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_has_backgrounds_and_glyphs() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"ab \x1b[41mX\x1b[0m");
        let f = build_frame(&s, Size::new(400.0, 100.0));
        // full background + red cell behind X
        assert_eq!(f.rects.len(), 2);
        // spaces are not glyphs
        let cs: String = f.glyphs.iter().map(|g| g.c).collect();
        assert_eq!(cs, "abX");
        assert_eq!(f.glyphs[2].x, PAD_X + 3.0 * CELL_W);
    }

    #[test]
    fn underline_is_a_rect() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"\x1b[4mU\x1b[0m");
        let f = build_frame(&s, Size::new(400.0, 100.0));
        // background + underline under U
        assert_eq!(f.rects.len(), 2);
        assert_eq!(f.rects[1].h, 1.0);
    }

    #[test]
    fn block_cursor_shows_the_glyph_under_it() {
        let mut s = TermShared::new(20, 3);
        s.feed(b"ab\x1b[D"); // cursor back onto `b`
        let c = cursor(&s);
        assert_eq!(c.rects.len(), 1);
        assert_eq!(c.glyph.map(|g| g.c), Some('b'));
        // unfocused pane: hollow outline, no glyph
        s.focused = false;
        let c = cursor(&s);
        assert_eq!(c.rects.len(), 4);
        assert!(c.glyph.is_none());
    }
}
