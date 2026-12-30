//! Frame encoding: instance buffers per pane and the primitive that fills them.

use super::*;

/// Background instance: rect in NDC (x0, y0, x1, y1) + premultiplied linear rgba.
pub(super) const RECT: u64 = 32;
/// Glyph instance: rect in NDC + uv rect + premultiplied linear rgba + flags (1 = color glyph).
pub(super) const GLYPH: u64 = 52;

pub(super) fn push_f32(out: &mut Vec<u8>, v: &[f32]) {
    for f in v {
        out.extend_from_slice(&f.to_le_bytes());
    }
}

/// Premultiplied color for the target: linear for an sRGB surface (the GPU encodes it),
/// as is for a non-sRGB one — iced's own shaders convert back in that case too.
pub(super) fn premul(c: Color, linear: bool) -> [f32; 4] {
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
pub(super) struct Geo {
    pub(super) scale: f32,
    pub(super) origin: (f32, f32),
    pub(super) size: (f32, f32),
    pub(super) linear: bool,
    /// cell metrics of this frame: read once, not per glyph (each is an atomic load + math)
    pub(super) cw: f32,
    pub(super) ch: f32,
    pub(super) half_spacing: f32,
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

    fn rects(&self, rects: &[Rect], out: &mut Vec<u8>) {
        out.clear();
        out.reserve(rects.len() * RECT as usize);
        for r in rects {
            let (x0, y0) = (self.sx(r.x), self.sy(r.y));
            // at least one device pixel: thin lines (hollow cursor, underline) never vanish
            let x1 = self.sx(r.x + r.w).max(x0 + 1.0);
            let y1 = self.sy(r.y + r.h).max(y0 + 1.0);
            push_f32(out, &self.ndc(x0, y0, x1, y1));
            push_f32(out, &premul(r.color, self.linear));
        }
    }

    /// Encodes glyph instances into `out` and returns their count (glyphs without a bitmap are skipped).
    fn glyphs<'a>(
        &self,
        atlas: &mut Atlas,
        queue: &wgpu::Queue,
        glyphs: impl Iterator<Item = &'a Glyph>,
        out: &mut Vec<u8>,
    ) -> u32 {
        out.clear();
        out.reserve(glyphs.size_hint().0 * GLYPH as usize);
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
            let (e, quad) = if super::super::boxdraw::covers(g.c) {
                let (w, h) = ((cell[2] - cell[0]) as u32, (cell[3] - cell[1]) as u32);
                let t = super::super::boxdraw::stroke(self.cw * self.scale);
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
            push_f32(out, &self.ndc(quad[0], quad[1], quad[2], quad[3]));
            // atlas pixels, not 0..1: they stay valid when the atlas grows (#363)
            push_f32(
                out,
                &[
                    e.u as f32,
                    e.v as f32,
                    (e.u + e.w) as f32,
                    (e.v + e.h) as f32,
                ],
            );
            push_f32(out, &premul(g.color, self.linear));
            push_f32(out, &[if e.color { 1.0 } else { 0.0 }]);
            count += 1;
        }
        count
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
            self.font.to_bits(),
        );
        let (sk, _) = p.atlas_for(scale, self.font);
        let geo = Geo {
            scale,
            origin: (bounds.x * scale, bounds.y * scale),
            size: (bounds.width * scale, bounds.height * scale),
            linear: p.linear,
            cw: self.cw,
            ch: self.ch,
            half_spacing: self.half_spacing,
        };
        let atlas = p.atlases.get_mut(&sk).expect("atlas inserted above");
        let epoch = atlas.epoch;
        let pane = p
            .panes
            .entry(self.pane)
            .or_insert_with(|| PaneBufs::new(device));
        pane.used = true;
        // same content, size, scale bucket, and atlas epoch: frame buffers are already right
        if pane.key != Some(key) || pane.scale_key != sk || pane.atlas_epoch != epoch {
            geo.rects(&self.frame.rects, &mut p.rect_scratch);
            let count = geo.glyphs(atlas, queue, self.frame.glyphs.iter(), &mut p.glyph_scratch);
            pane.rects.write(device, queue, &p.rect_scratch, RECT);
            pane.glyphs.write(device, queue, &p.glyph_scratch, GLYPH);
            pane.rect_count = self.frame.rects.len() as u32;
            pane.glyph_count = count;
            pane.key = Some(key);
            pane.scale_key = sk;
            pane.atlas_epoch = atlas.epoch;
        }
        let drawn = (self.cursor, key.1, key.2, key.3, atlas.epoch);
        if pane.cursor_drawn.as_ref() != Some(&drawn) || pane.scale_key != sk {
            geo.rects(self.cursor.rects(), &mut p.rect_scratch);
            let count = geo.glyphs(atlas, queue, self.cursor.glyph.iter(), &mut p.glyph_scratch);
            pane.cursor_rects
                .write(device, queue, &p.rect_scratch, RECT);
            pane.cursor_glyph
                .write(device, queue, &p.glyph_scratch, GLYPH);
            pane.cursor_rect_count = self.cursor.len as u32;
            pane.cursor_glyph_count = count;
            pane.cursor_drawn = Some(drawn);
            pane.scale_key = sk;
        }
        super::super::prof::add(&super::super::prof::PREP_NS, t_prep);
        if super::super::prof::on() {
            use super::super::prof::{ATLAS_FILL, ATLAS_GLYPHS, BUF_BYTES, R};
            let fill = ((atlas.shelf_y + atlas.shelf_h) as u64 * 1000) / atlas.size as u64;
            let glyphs: usize = p
                .atlases
                .values()
                .map(|a| a.entries.len() + a.boxes.len())
                .sum();
            ATLAS_GLYPHS.store(glyphs as u64, R);
            ATLAS_FILL.store(fill, R);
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
        let atlas = p.atlases.get(&pane.scale_key);
        for (buf, count, glyph) in layers {
            if count == 0 {
                continue;
            }
            if glyph {
                let Some(atlas) = atlas else {
                    continue;
                };
                pass.set_pipeline(&p.glyph_pipeline);
                pass.set_bind_group(0, &atlas.bind_group, &[]);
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
pub(super) struct Buf {
    pub(super) buffer: wgpu::Buffer,
    pub(super) size: u64,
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

pub(super) struct PaneBufs {
    pub(super) rects: Buf,
    pub(super) glyphs: Buf,
    pub(super) rect_count: u32,
    pub(super) glyph_count: u32,
    pub(super) cursor_rects: Buf,
    pub(super) cursor_glyph: Buf,
    pub(super) cursor_rect_count: u32,
    pub(super) cursor_glyph_count: u32,
    /// (gen, bounds, scale) the buffers were filled for
    pub(super) key: Option<(u64, [u32; 4], u32, u32)>,
    /// the cursor in its buffers, with the (bounds, scale, font) and atlas epoch they were
    /// built for: an unchanged cursor is not uploaded again on every draw
    pub(super) cursor_drawn: Option<(Cursor, [u32; 4], u32, u32, u64)>,
    /// quantized DPI scale + font bucket whose atlas matches the current glyph UVs
    pub(super) scale_key: AtlasKey,
    pub(super) atlas_epoch: u64,
    /// drawn since the last trim; closed panes free their buffers
    pub(super) used: bool,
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
            scale_key: (0, 0),
            atlas_epoch: 0,
            used: false,
        }
    }
}
