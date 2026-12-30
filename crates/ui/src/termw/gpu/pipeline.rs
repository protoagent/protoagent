//! Pipeline setup: the WGSL shader, render pipelines and the atlas texture.

use super::*;

/// Upper bounds for retaining per-pipeline staging scratch buffers across frames.
const RECT_SCRATCH_MAX: usize = 256 * 1024;
const RECT_SCRATCH_SHRINK: usize = 64 * 1024;
const GLYPH_SCRATCH_MAX: usize = 1024 * 1024;
const GLYPH_SCRATCH_SHRINK: usize = 256 * 1024;

pub struct Pipeline {
    pub(super) rect_pipeline: wgpu::RenderPipeline,
    pub(super) glyph_pipeline: wgpu::RenderPipeline,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) atlas_layout: wgpu::BindGroupLayout,
    pub(super) atlas_sampler: wgpu::Sampler,
    pub(super) atlas_max: u32,
    pub(super) atlases: HashMap<AtlasKey, Atlas>,
    pub(super) atlas_use_seq: u64,
    pub(super) rect_scratch: Vec<u8>,
    pub(super) glyph_scratch: Vec<u8>,
    pub(super) panes: HashMap<usize, PaneBufs>,
    /// sRGB surface: colors go in linear
    pub(super) linear: bool,
}

impl Pipeline {
    pub(super) fn atlas_for(&mut self, scale: f32, font: f32) -> (AtlasKey, &mut Atlas) {
        let sk = atlas_key(scale, font);
        self.atlas_use_seq = self.atlas_use_seq.wrapping_add(1);
        let seq = self.atlas_use_seq;
        if !self.atlases.contains_key(&sk) {
            if self.atlases.len() >= MAX_SCALE_ATLASES {
                if let Some(&lru_key) = self
                    .atlases
                    .iter()
                    .min_by_key(|(_, a)| a.last_used)
                    .map(|(k, _)| k)
                {
                    self.atlases.remove(&lru_key);
                }
            }
            let atlas = Atlas::new(
                self.device.clone(),
                self.queue.clone(),
                self.atlas_layout.clone(),
                self.atlas_sampler.clone(),
                self.atlas_max,
                scale,
                font,
                seq,
            );
            self.atlases.insert(sk, atlas);
        }
        let atlas = self.atlases.get_mut(&sk).expect("atlas inserted above");
        atlas.last_used = seq;
        atlas.set_scale(scale, font);
        (sk, atlas)
    }

    #[cfg(test)]
    pub(super) fn atlas_mut(&mut self, scale: f32) -> &mut Atlas {
        self.atlas_for(scale, super::super::font_size()).1
    }

    #[cfg(test)]
    pub(super) fn atlas(&self, scale: f32) -> Option<&Atlas> {
        self.atlases
            .get(&atlas_key(scale, super::super::font_size()))
    }
}

pub(super) const SHADER: &str = r#"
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

pub(super) fn pipeline(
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
pub(super) fn atlas_texture(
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
            device: device.clone(),
            queue: queue.clone(),
            atlas_layout: bind_layout,
            atlas_sampler: sampler,
            atlas_max: ATLAS_MAX.min(device.limits().max_texture_dimension_2d),
            atlases: HashMap::new(),
            atlas_use_seq: 0,
            rect_scratch: Vec::new(),
            glyph_scratch: Vec::new(),
            panes: HashMap::new(),
            linear: format.is_srgb(),
        }
    }

    fn trim(&mut self) {
        self.panes.retain(|_, p| std::mem::take(&mut p.used));
        for a in self.atlases.values_mut() {
            a.fresh = false;
            // every pane rebuilds on the next frame (`epoch`); an idle window gets one from the
            // app's 2 s Tick, since any message redraws
            if a.clear_due {
                a.clear();
            }
        }
        if self.rect_scratch.capacity() > RECT_SCRATCH_MAX {
            self.rect_scratch.clear();
            self.rect_scratch.shrink_to(RECT_SCRATCH_SHRINK);
        }
        if self.glyph_scratch.capacity() > GLYPH_SCRATCH_MAX {
            self.glyph_scratch.clear();
            self.glyph_scratch.shrink_to(GLYPH_SCRATCH_SHRINK);
        }
    }
}
