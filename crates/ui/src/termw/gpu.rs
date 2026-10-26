//! GPU terminal, phase 1 spike (docs/components/terminal-render.md): cell backgrounds
//! as a single instanced draw. Text and input stay on the canvas stacked on top of it.

use super::{build_lines, TermShared, BG, CELL_H, CELL_W, PAD_X, PAD_Y};
use iced::wgpu;
use iced::widget::shader::{self, Viewport};
use iced::{mouse, Color, Rectangle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// `PROTOAGENT_TERM_RENDER=gpu` turns the shader path on; canvas stays the default.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PROTOAGENT_TERM_RENDER").as_deref() == Ok("gpu"))
}

/// Cell backgrounds of one pane.
pub struct Backgrounds {
    pub shared: Arc<Mutex<TermShared>>,
}

impl<M> shader::Program<M> for Backgrounds {
    type State = ();
    type Primitive = BgPrimitive;

    fn draw(&self, _: &(), _: mouse::Cursor, bounds: Rectangle) -> BgPrimitive {
        let s = self.shared.lock().unwrap();
        let rows = s.rows().min((bounds.height / CELL_H) as usize + 1);
        let mut rects = vec![Rect {
            x: 0.0,
            y: 0.0,
            w: bounds.width,
            h: bounds.height,
            color: BG,
        }];
        for (row, runs) in build_lines(&s, rows).iter().enumerate() {
            for run in runs.iter().filter(|r| r.bg != BG) {
                rects.push(Rect {
                    x: PAD_X + run.col as f32 * CELL_W,
                    y: PAD_Y + row as f32 * CELL_H,
                    w: run.len as f32 * CELL_W,
                    h: CELL_H,
                    color: run.bg,
                });
            }
        }
        BgPrimitive {
            pane: Arc::as_ptr(&self.shared) as usize,
            rects,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Color,
}

#[derive(Debug)]
pub struct BgPrimitive {
    /// panes share the pipeline; each one has its own instance buffer
    pane: usize,
    rects: Vec<Rect>,
}

/// Bytes per instance: rect in NDC (x0, y0, x1, y1) + premultiplied linear rgba.
const INSTANCE: u64 = 32;

impl shader::Primitive for BgPrimitive {
    type Pipeline = BgPipeline;

    fn prepare(
        &self,
        p: &mut BgPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let scale = viewport.scale_factor() as f32;
        let (pw, ph) = (bounds.width * scale, bounds.height * scale);
        // iced sets the render pass viewport to the widget bounds, so NDC is widget-relative;
        // edges snap to physical pixels — no seams between neighbouring cells
        let nx = |x: f32| (x * scale).round() / pw * 2.0 - 1.0;
        let ny = |y: f32| 1.0 - (y * scale).round() / ph * 2.0;
        let mut data = Vec::with_capacity(self.rects.len() * INSTANCE as usize);
        for r in &self.rects {
            let [cr, cg, cb, ca] = r.color.into_linear();
            let v = [nx(r.x), ny(r.y), nx(r.x + r.w), ny(r.y + r.h), cr * ca, cg * ca, cb * ca, ca];
            for f in v {
                data.extend_from_slice(&f.to_le_bytes());
            }
        }
        let pane = p.panes.entry(self.pane).or_insert_with(|| PaneBuf::new(device, 256));
        if pane.capacity < self.rects.len() as u64 {
            *pane = PaneBuf::new(device, (self.rects.len() as u64).next_power_of_two());
        }
        queue.write_buffer(&pane.buffer, 0, &data);
        pane.count = self.rects.len() as u32;
        pane.used = true;
    }

    fn draw(&self, p: &BgPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(pane) = p.panes.get(&self.pane) {
            pass.set_pipeline(&p.pipeline);
            pass.set_vertex_buffer(0, pane.buffer.slice(..pane.count as u64 * INSTANCE));
            pass.draw(0..6, 0..pane.count);
        }
        true
    }
}

struct PaneBuf {
    buffer: wgpu::Buffer,
    capacity: u64,
    count: u32,
    /// drawn since the last trim; closed panes free their buffers
    used: bool,
}

impl PaneBuf {
    fn new(device: &wgpu::Device, capacity: u64) -> Self {
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("term bg instances"),
                size: capacity * INSTANCE,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            capacity,
            count: 0,
            used: false,
        }
    }
}

pub struct BgPipeline {
    pipeline: wgpu::RenderPipeline,
    panes: HashMap<usize, PaneBuf>,
}

const SHADER: &str = r#"
struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32, @location(0) rect: vec4<f32>, @location(1) color: vec4<f32>) -> Out {
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
    );
    var o: Out;
    o.pos = vec4(mix(rect.xy, rect.zw, corners[i]), 0.0, 1.0);
    o.color = color;
    return o;
}

@fragment
fn fs(o: Out) -> @location(0) vec4<f32> {
    return o.color;
}
"#;

impl shader::Pipeline for BgPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("term bg"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("term bg"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("term bg"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: INSTANCE,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
                }],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        Self {
            pipeline,
            panes: HashMap::new(),
        }
    }

    fn trim(&mut self) {
        self.panes.retain(|_, p| std::mem::take(&mut p.used));
    }
}
