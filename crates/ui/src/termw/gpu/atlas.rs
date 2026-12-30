//! The glyph atlas: glyphs rasterized once into a texture that grows on overflow.

use super::*;

/// Starting side: 1024² RGBA = 4 MB; four busy panes used ~400 glyphs. A frame that
/// overflows it right after a clear doubles the texture (up to `ATLAS_MAX`) instead of
/// clearing it every frame (#306); it never shrinks.
pub(super) const ATLAS: u32 = 1024;
/// 4096² RGBA = 64 MB, or the device's limit if lower.
pub(super) const ATLAS_MAX: u32 = 4096;
/// Maximum number of per-(scale, font) glyph atlases kept resident simultaneously (bounds VRAM).
pub(super) const MAX_SCALE_ATLASES: usize = 8;

/// Key into `Pipeline::atlases`: quantized DPI scale (hundredths) and font size (tenths px).
pub(super) type AtlasKey = (u16, u16);

/// Quantizes a DPI scale factor to hundredths so mixed-DPI monitors share stable buckets.
pub(super) fn scale_key(scale: f32) -> u16 {
    if !scale.is_finite() {
        return 100;
    }
    (scale * 100.0).round().clamp(1.0, u16::MAX as f32) as u16
}

/// Quantizes a terminal font size to tenths of a logical pixel.
pub(super) fn font_key(font: f32) -> u16 {
    if !font.is_finite() {
        return 150;
    }
    (font * 10.0).round().clamp(1.0, u16::MAX as f32) as u16
}

pub(super) fn atlas_key(scale: f32, font: f32) -> AtlasKey {
    (scale_key(scale), font_key(font))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Entry {
    pub(super) u: u32,
    pub(super) v: u32,
    pub(super) w: u32,
    pub(super) h: u32,
    /// placement relative to the pen position on the baseline (swash convention)
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) color: bool,
}

/// Shelf-packed RGBA atlas; full of old glyphs → cleared at the end of the frame and refilled
/// with what is visible (rare: a terminal uses a few hundred glyphs).
pub(super) struct Atlas {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) texture: wgpu::Texture,
    pub(super) bind_group: wgpu::BindGroup,
    /// what `grow` rebuilds the bind group with
    pub(super) layout: wgpu::BindGroupLayout,
    pub(super) sampler: wgpu::Sampler,
    /// side of the square texture, px
    pub(super) size: u32,
    /// `ATLAS_MAX` within the device's limit
    pub(super) max: u32,
    pub(super) entries: HashMap<(char, Style), Option<Entry>>,
    /// `entries` for ASCII by style: most cells skip the SipHash lookup. None = not rasterized
    pub(super) ascii: Box<[[Option<Option<Entry>>; 128]; 3]>,
    /// procedural box drawing per exact cell size
    pub(super) boxes: HashMap<(char, u32, u32), Option<Entry>>,
    pub(super) shelf_x: u32,
    pub(super) shelf_y: u32,
    pub(super) shelf_h: u32,
    pub(super) scale: f32,
    pub(super) font: f32,
    /// physical px from the cell top to the baseline
    pub(super) baseline: f32,
    pub(super) scaler: swash::scale::ScaleContext,
    /// bumps on every clear; panes rebuild uvs
    pub(super) epoch: u64,
    /// cleared and not yet through a whole frame: an overflow now is real, not old glyphs (#366)
    pub(super) fresh: bool,
    /// an overflow of old glyphs: `Pipeline::trim` clears after the frame. Never mid-frame:
    /// panes prepared earlier in the frame still draw with their uvs (#363)
    pub(super) clear_due: bool,
    /// the last `alloc` was refused for space: that glyph is not cached as missing
    pub(super) refused: bool,
    /// monotonic sequence number when this scale bucket was last used (LRU eviction)
    pub(super) last_used: u64,
}

impl Atlas {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        layout: wgpu::BindGroupLayout,
        sampler: wgpu::Sampler,
        max: u32,
        scale: f32,
        font: f32,
        last_used: u64,
    ) -> Self {
        let (texture, bind_group) = atlas_texture(&device, &layout, &sampler, ATLAS);
        Self {
            device,
            queue,
            texture,
            bind_group,
            layout,
            sampler,
            size: ATLAS,
            max,
            entries: HashMap::new(),
            ascii: Box::new([[None; 128]; 3]),
            boxes: HashMap::new(),
            shelf_x: 0,
            shelf_y: 0,
            shelf_h: 0,
            scale,
            font,
            baseline: baseline(scale, font),
            scaler: swash::scale::ScaleContext::new(),
            epoch: 1,
            fresh: true,
            clear_due: false,
            refused: false,
            last_used,
        }
    }

    pub(super) fn set_scale(&mut self, scale: f32, font: f32) {
        // glyphs are rasterized at font × scale: a quantized scale or font size change invalidates them
        if scale_key(scale) != scale_key(self.scale) || font_key(font) != font_key(self.font) {
            self.scale = scale;
            self.font = font;
            self.baseline = baseline(scale, font);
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

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        *self.ascii = [[None; 128]; 3];
        self.boxes.clear();
        (self.shelf_x, self.shelf_y, self.shelf_h) = (0, 0, 0);
        self.epoch += 1;
        self.fresh = true;
        self.clear_due = false;
    }

    pub(super) fn get(&mut self, queue: &wgpu::Queue, c: char, style: Style) -> Option<Entry> {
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
        super::super::prof::add(&super::super::prof::RASTER_NS, t);
        super::super::prof::RASTERS.fetch_add(1, super::super::prof::R);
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
    pub(super) fn get_box(
        &mut self,
        queue: &wgpu::Queue,
        c: char,
        w: u32,
        h: u32,
        t: u32,
    ) -> Option<Entry> {
        if let Some(e) = self.boxes.get(&(c, w, h)) {
            return *e;
        }
        self.refused = false;
        let e = super::super::boxdraw::render(c, w, h, t).and_then(|mask| {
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
        let size = self.font * self.scale;
        // shaping picks the fallback font for glyphs JetBrains Mono lacks (⏺ ✻ ⎿ …)
        let mut buf = ct::Buffer::new(
            fs,
            ct::Metrics::new(
                size,
                super::super::metrics::cell_h_at(self.font) * self.scale,
            ),
        );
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
pub(super) fn baseline(scale: f32, font: f32) -> f32 {
    let ch = super::super::metrics::cell_h_at(font);
    let mut fs = font_system().write().unwrap();
    let fs = fs.raw();
    let mut buf = ct::Buffer::new(fs, ct::Metrics::new(font * scale, ch * scale));
    let attrs = ct::Attrs::new().family(ct::Family::Name("JetBrains Mono"));
    buf.set_text(fs, "M", &attrs, ct::Shaping::Basic, None);
    buf.shape_until_scroll(fs, false);
    buf.layout_runs()
        .next()
        .map_or(ch * scale * 0.75, |r| r.line_y)
        .round()
}
