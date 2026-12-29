//! Draws all blocks of a layout in one call.

use eframe::egui;
use egui_wgpu::{CallbackResources, CallbackTrait, RenderState, ScreenDescriptor, wgpu};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use wgpu::util::DeviceExt as _;

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Instance {
    pub rect: [f32; 4],
    pub color: [u8; 4],
    /// Corner radius in pixels, then one of the looks below.
    pub style: [f32; 2],
}

pub const PLAIN: f32 = 0.0;
/// Diagonal stripes.
pub const STRIPES: f32 = 1.0;
/// Only an outline, crossed out.
pub const EMPTY: f32 = 2.0;

/// Blocks ready to draw. The id tells whether they are already on the GPU.
pub struct Mesh {
    id: u64,
    pub instances: Vec<Instance>,
}

impl Mesh {
    pub fn new(instances: Vec<Instance>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { id: NEXT.fetch_add(1, Ordering::Relaxed), instances }
    }
}

/// How a mesh is placed: `position * scale + offset`, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
    pub opacity: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct View {
    scale: [f32; 2],
    offset: [f32; 2],
    screen: [f32; 2],
    opacity: f32,
    pixel: f32,
}

struct Gpu {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// The current picture and the one it replaces while zooming.
    meshes: Vec<(u64, wgpu::Buffer, u32)>,
    views: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
}

/// Gets everything ready in the background, as nothing needs it on the first page.
pub fn init(state: &RenderState) {
    let (device, format) = (state.device.clone(), state.target_format);
    let work = std::thread::spawn(move || Gpu::new(&device, format));
    state.renderer.write().callback_resources.insert(Later { work: Some(work), gpu: None });
}

struct Later {
    work: Option<JoinHandle<Gpu>>,
    gpu: Option<Gpu>,
}

impl Later {
    /// Waits until it is ready.
    fn get(&mut self) -> Option<&mut Gpu> {
        if let Some(work) = self.work.take() {
            self.gpu = work.join().ok();
        }
        self.gpu.as_mut()
    }
}

impl Gpu {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("blocks.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blocks"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blocks"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let linear = f64::from(u8::from(format.is_srgb()));
        let constants = [("linear_target", linear)];
        let options = wgpu::PipelineCompilationOptions { constants: &constants, ..Default::default() };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blocks"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: options.clone(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Unorm8x4, 2 => Float32x2],
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: options,
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, layout, meshes: Vec::new(), views: Vec::new() }
    }
}

struct Draw {
    layers: Vec<(Arc<Mesh>, Placement)>,
}

/// Paints the layers in order, clipped to `area`.
pub fn paint(area: egui::Rect, layers: Vec<(Arc<Mesh>, Placement)>) -> egui::PaintCallback {
    egui_wgpu::Callback::new_paint_callback(area, Draw { layers })
}

impl CallbackTrait for Draw {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(gpu) = resources.get_mut::<Later>().and_then(Later::get) else { return Vec::new() };
        gpu.meshes.retain(|(id, ..)| self.layers.iter().any(|(m, _)| m.id == *id));
        for (i, (mesh, place)) in self.layers.iter().enumerate() {
            if !gpu.meshes.iter().any(|(id, ..)| *id == mesh.id) {
                let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("blocks"),
                    contents: bytemuck::cast_slice(&mesh.instances),
                    usage: wgpu::BufferUsages::VERTEX,
                });
                gpu.meshes.push((mesh.id, buffer, mesh.instances.len() as u32));
            }
            if gpu.views.len() == i {
                let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("view"),
                    size: size_of::<View>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("view"),
                    layout: &gpu.layout,
                    entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
                });
                gpu.views.push((buffer, group));
            }
            let view = View {
                scale: place.scale,
                offset: place.offset,
                screen: screen.size_in_pixels.map(|v| v as f32),
                opacity: place.opacity,
                pixel: screen.pixels_per_point,
            };
            queue.write_buffer(&gpu.views[i].0, 0, bytemuck::bytes_of(&view));
        }
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        let Some(gpu) = resources.get::<Later>().and_then(|l| l.gpu.as_ref()) else { return };
        // Positions in the shader are relative to the whole window.
        let [w, h] = info.screen_size_px;
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        pass.set_pipeline(&gpu.pipeline);
        for (i, (mesh, _)) in self.layers.iter().enumerate() {
            let Some((_, buffer, count)) = gpu.meshes.iter().find(|(id, ..)| *id == mesh.id) else {
                continue;
            };
            if *count == 0 {
                continue;
            }
            pass.set_bind_group(0, &gpu.views[i].1, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..*count);
        }
    }
}
