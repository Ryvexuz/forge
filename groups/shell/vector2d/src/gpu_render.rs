//! Hardware `wgpu` compute backend for `vector2d`.

use std::collections::HashMap;
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::flatten::flatten;
use crate::geom::{Matrix, Polyline};
use crate::image::Rgba8Image;
use crate::paint::{Color, Paint, SpreadMode};
use crate::path::FillRule;
use crate::render::{DEFAULT_FLATTEN_TOLERANCE, RenderError};
use crate::scene::{DrawCmd, PaintRef, Scene};
use crate::stroke::stroke;

const VECTOR2D_WGSL: &str = include_str!("../shaders/vector2d.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RasterParams {
    dims: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuStop {
    meta: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlendParams {
    dims: [u32; 4],
    flags: [u32; 4],
    solid_color: [f32; 4],
    grad_a: [f32; 4],
    grad_b: [f32; 4],
    grad_c: [f32; 4],
    inv_row0: [f32; 4],
    inv_row1: [f32; 4],
    bg_ba: [f32; 4],
}

/// Persistent GPU compute context executing `vector2d` paths, fills, strokes, gradients, and clips.
pub struct GpuVectorRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    raster_bgl: wgpu::BindGroupLayout,
    raster_pipe: wgpu::ComputePipeline,
    blend_bgl: wgpu::BindGroupLayout,
    clear_pipe: wgpu::ComputePipeline,
    blend_pipe: wgpu::ComputePipeline,
    quantize_bgl: wgpu::BindGroupLayout,
    quantize_pipe: wgpu::ComputePipeline,
    clip_mul_bgl: wgpu::BindGroupLayout,
    clip_mul_pipe: wgpu::ComputePipeline,
}

fn bgl_entry(binding: u32, ty: wgpu::BufferBindingType, min_size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(min_size),
        },
        count: None,
    }
}

impl GpuVectorRenderer {
    /// Connects to a real Vulkan or DX12 hardware adapter and compiles compute pipelines.
    pub fn new() -> Result<Self, RenderError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .or_else(|| {
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: true,
            }))
        })
        .ok_or_else(|| RenderError::Gpu("no wgpu adapter available".into()))?;

        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("vector2d-gpu"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| RenderError::Gpu(format!("request_device failed: {e}")))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vector2d-wgsl"),
            source: wgpu::ShaderSource::Wgsl(VECTOR2D_WGSL.into()),
        });

        let raster_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster-bgl"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Uniform, 16),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: false }, 4),
            ],
        });
        let raster_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("raster-pl"),
            bind_group_layouts: &[&raster_bgl],
            push_constant_ranges: &[],
        });
        let raster_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("raster-pipe"),
            layout: Some(&raster_pl),
            module: &shader,
            entry_point: Some("raster_mask"),
            compilation_options: Default::default(),
            cache: None,
        });

        let blend_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blend-bgl"),
            entries: &[
                bgl_entry(
                    3,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<BlendParams>() as u64,
                ),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: true }, 32),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(6, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(7, wgpu::BufferBindingType::Storage { read_only: false }, 16),
            ],
        });
        let blend_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blend-pl"),
            bind_group_layouts: &[&blend_bgl],
            push_constant_ranges: &[],
        });
        let clear_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("clear-pipe"),
            layout: Some(&blend_pl),
            module: &shader,
            entry_point: Some("clear_fb"),
            compilation_options: Default::default(),
            cache: None,
        });
        let blend_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("blend-pipe"),
            layout: Some(&blend_pl),
            module: &shader,
            entry_point: Some("blend_layer"),
            compilation_options: Default::default(),
            cache: None,
        });

        let quantize_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quantize-bgl"),
            entries: &[
                bgl_entry(8, wgpu::BufferBindingType::Uniform, 16),
                bgl_entry(9, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(10, wgpu::BufferBindingType::Storage { read_only: false }, 4),
            ],
        });
        let quantize_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quantize-pl"),
            bind_group_layouts: &[&quantize_bgl],
            push_constant_ranges: &[],
        });
        let quantize_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("quantize-pipe"),
            layout: Some(&quantize_pl),
            module: &shader,
            entry_point: Some("quantize_rgba8"),
            compilation_options: Default::default(),
            cache: None,
        });

        let clip_mul_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("clip-mul-bgl"),
            entries: &[
                bgl_entry(8, wgpu::BufferBindingType::Uniform, 16),
                bgl_entry(11, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(12, wgpu::BufferBindingType::Storage { read_only: false }, 4),
            ],
        });
        let clip_mul_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("clip-mul-pl"),
            bind_group_layouts: &[&clip_mul_bgl],
            push_constant_ranges: &[],
        });
        let clip_mul_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("clip-mul-pipe"),
            layout: Some(&clip_mul_pl),
            module: &shader,
            entry_point: Some("mul_clip_masks"),
            compilation_options: Default::default(),
            cache: None,
        });

        Ok(Self {
            device,
            queue,
            adapter_name: format!("{} ({:?})", info.name, info.backend),
            raster_bgl,
            raster_pipe,
            blend_bgl,
            clear_pipe,
            blend_pipe,
            quantize_bgl,
            quantize_pipe,
            clip_mul_bgl,
            clip_mul_pipe,
        })
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Renders `scene` completely on the GPU and returns premultiplied [`Rgba8Image`].
    pub fn render(&self, scene: &Scene, width: u32, height: u32) -> Result<Rgba8Image, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidDimensions);
        }

        let scene_scale = if scene.width > 0
            && scene.height > 0
            && (scene.width != width || scene.height != height)
        {
            Matrix::scale(
                (width as f32) / (scene.width as f32),
                (height as f32) / (scene.height as f32),
            )
        } else {
            Matrix::IDENTITY
        };

        let mut gradients: HashMap<&str, &Paint> = HashMap::with_capacity(scene.gradients.len());
        let mut scaled_gradients: Vec<(String, Paint)> = Vec::new();
        if scene_scale == Matrix::IDENTITY {
            for g in &scene.gradients {
                gradients.insert(g.id.as_str(), &g.paint);
            }
        } else {
            scaled_gradients.reserve(scene.gradients.len());
            for g in &scene.gradients {
                scaled_gradients.push((g.id.clone(), scale_paint(&g.paint, scene_scale)));
            }
            for (id, p) in &scaled_gradients {
                gradients.insert(id.as_str(), p);
            }
        }

        let pixel_count = (width as u64) * (height as u64);
        let mask_bytes = pixel_count * 4;
        let fb_bytes = pixel_count * 16;

        let fb_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vector2d-fb"),
            size: fb_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let mask_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vector2d-mask"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let out_u32_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vector2d-out-u32"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dummy_clip_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dummy-clip"),
            contents: cast_slice(&[1.0_f32]),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let dummy_stops_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("dummy-stops"),
            contents: cast_slice(&[GpuStop::zeroed()]),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let wg_x = width.div_ceil(16);
        let wg_y = height.div_ceil(16);

        let mut clip_buffers: HashMap<&str, wgpu::Buffer> =
            HashMap::with_capacity(scene.clips.len());
        for clip_def in &scene.clips {
            let polys = flatten(
                &clip_def.path,
                scene_scale.multiply(clip_def.transform),
                DEFAULT_FLATTEN_TOLERANCE,
            )?;
            let clip_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vector2d-clip-mask"),
                size: mask_bytes,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.dispatch_raster_mask(&polys, clip_def.fill_rule, width, height, &clip_buf);
            if let Some(parent_id) = &clip_def.parent_clip {
                let parent_buf = clip_buffers
                    .get(parent_id.as_str())
                    .ok_or_else(|| RenderError::UnknownClip(parent_id.clone()))?;
                self.dispatch_mul_clips(width, height, parent_buf, &clip_buf);
            }
            clip_buffers.insert(clip_def.id.as_str(), clip_buf);
        }

        // Clear framebuffer with background color.
        {
            let clear_params = blend_params_bg(width, height, scene.background);
            let clear_ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("clear-params"),
                contents: bytemuck::bytes_of(&clear_params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("clear-bg"),
                layout: &self.blend_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 3, resource: clear_ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: dummy_stops_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: mask_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: dummy_clip_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: fb_buf.as_entire_binding() },
                ],
            });
            let mut encoder = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.clear_pipe);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(wg_x, wg_y, 1);
            }
            self.queue.submit(Some(encoder.finish()));
        }

        for cmd in &scene.commands {
            match cmd {
                DrawCmd::Fill {
                    paint,
                    fill_rule,
                    opacity,
                    clip,
                    transform,
                    path,
                    ..
                } => {
                    let polys = flatten(
                        path,
                        scene_scale.multiply(*transform),
                        DEFAULT_FLATTEN_TOLERANCE,
                    )?;
                    self.dispatch_raster_mask(&polys, *fill_rule, width, height, &mask_buf);
                    let resolved = resolve_paint_ref(paint, &gradients)?;
                    let cbuf = match clip {
                        Some(cid) => Some(
                            clip_buffers
                                .get(cid.as_str())
                                .ok_or_else(|| RenderError::UnknownClip(cid.clone()))?,
                        ),
                        None => None,
                    };
                    self.dispatch_blend(
                        width,
                        height,
                        &resolved,
                        *opacity,
                        cbuf.unwrap_or(&dummy_clip_buf),
                        cbuf.is_some(),
                        &mask_buf,
                        &dummy_stops_buf,
                        &fb_buf,
                    );
                }
                DrawCmd::Stroke {
                    paint,
                    style,
                    opacity,
                    clip,
                    transform,
                    path,
                    ..
                } => {
                    let total_xform = scene_scale.multiply(*transform);
                    let sx = (total_xform.a * total_xform.a + total_xform.b * total_xform.b).sqrt();
                    let sy = (total_xform.c * total_xform.c + total_xform.d * total_xform.d).sqrt();
                    let max_scale = sx.max(sy).max(1e-3);
                    let user_tol = (DEFAULT_FLATTEN_TOLERANCE / max_scale).clamp(1e-4, 0.25);
                    let user_polys = flatten(path, Matrix::IDENTITY, user_tol)?;
                    let mut stroke_polys = stroke(&user_polys, *style)?;
                    for poly in &mut stroke_polys {
                        for pt in &mut poly.points {
                            *pt = total_xform.apply(*pt);
                        }
                    }
                    self.dispatch_raster_mask(
                        &stroke_polys,
                        FillRule::NonZero,
                        width,
                        height,
                        &mask_buf,
                    );
                    let resolved = resolve_paint_ref(paint, &gradients)?;
                    let cbuf = match clip {
                        Some(cid) => Some(
                            clip_buffers
                                .get(cid.as_str())
                                .ok_or_else(|| RenderError::UnknownClip(cid.clone()))?,
                        ),
                        None => None,
                    };
                    self.dispatch_blend(
                        width,
                        height,
                        &resolved,
                        *opacity,
                        cbuf.unwrap_or(&dummy_clip_buf),
                        cbuf.is_some(),
                        &mask_buf,
                        &dummy_stops_buf,
                        &fb_buf,
                    );
                }
            }
        }

        // Quantize RGBA32F framebuffer to premultiplied RGBA8 and read back.
        let qparams = [width, height, 0, 0];
        let qubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quantize-params"),
            contents: cast_slice(&qparams),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let q_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quantize-bg"),
            layout: &self.quantize_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 8, resource: qubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 9, resource: fb_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 10, resource: out_u32_buf.as_entire_binding() },
            ],
        });
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vector2d-staging"),
            size: mask_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.quantize_pipe);
            pass.set_bind_group(0, &q_bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        encoder.copy_buffer_to_buffer(&out_u32_buf, 0, &staging, 0, mask_bytes);
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|_| RenderError::Gpu("GPU readback channel closed".into()))?
            .map_err(|e| RenderError::Gpu(format!("buffer map failed: {e}")))?;

        let raw = slice.get_mapped_range();
        let mut img = Rgba8Image::new(width, height);
        img.data.copy_from_slice(&raw);
        drop(raw);
        staging.unmap();
        Ok(img)
    }

    fn dispatch_raster_mask(
        &self,
        polys: &[Polyline],
        fill_rule: FillRule,
        width: u32,
        height: u32,
        out_mask: &wgpu::Buffer,
    ) {
        let mut edges: Vec<[f32; 4]> = Vec::new();
        let h_limit = height as f32;
        for poly in polys {
            if poly.points.len() < 2 {
                continue;
            }
            for pair in poly.points.windows(2) {
                push_gpu_edge(&mut edges, pair[0].x, pair[0].y, pair[1].x, pair[1].y, h_limit);
            }
            let first = poly.points[0];
            let last = *poly.points.last().expect("len >= 2");
            if (first.x - last.x).abs() > 1e-12 || (first.y - last.y).abs() > 1e-12 {
                push_gpu_edge(&mut edges, last.x, last.y, first.x, first.y, h_limit);
            }
        }
        let edge_count = edges.len() as u32;
        if edges.is_empty() {
            edges.push([0.0; 4]);
        }

        let rparams = RasterParams {
            dims: [
                width,
                height,
                edge_count,
                match fill_rule {
                    FillRule::NonZero => 0,
                    FillRule::EvenOdd => 1,
                },
            ],
        };
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("raster-params"),
            contents: bytemuck::bytes_of(&rparams),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let ebuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("raster-edges"),
            contents: cast_slice(&edges),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("raster-bg"),
            layout: &self.raster_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: ebuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: out_mask.as_entire_binding() },
            ],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.raster_pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
        }
        self.queue.submit(Some(encoder.finish()));
    }

    fn dispatch_mul_clips(
        &self,
        width: u32,
        height: u32,
        parent: &wgpu::Buffer,
        child: &wgpu::Buffer,
    ) {
        let qparams = [width, height, 0, 0];
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("clip-mul-params"),
            contents: cast_slice(&qparams),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("clip-mul-bg"),
            layout: &self.clip_mul_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 8, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 11, resource: parent.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: child.as_entire_binding() },
            ],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.clip_mul_pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
        }
        self.queue.submit(Some(encoder.finish()));
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_blend(
        &self,
        width: u32,
        height: u32,
        paint: &Paint,
        opacity: f32,
        clip_buf: &wgpu::Buffer,
        has_clip: bool,
        mask_buf: &wgpu::Buffer,
        dummy_stops: &wgpu::Buffer,
        fb_buf: &wgpu::Buffer,
    ) {
        let (params, stops_vec) = encode_blend_params(width, height, paint, opacity, has_clip);
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("blend-params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let custom_stops_buf;
        let stops_ref = if stops_vec.is_empty() {
            dummy_stops
        } else {
            custom_stops_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("blend-stops"),
                contents: cast_slice(&stops_vec),
                usage: wgpu::BufferUsages::STORAGE,
            });
            &custom_stops_buf
        };
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blend-bg"),
            layout: &self.blend_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 3, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: stops_ref.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: mask_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: clip_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: fb_buf.as_entire_binding() },
            ],
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.blend_pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
        }
        self.queue.submit(Some(encoder.finish()));
    }
}

/// Convenience helper creating a GPU renderer and rendering `scene` at `(width, height)`.
pub fn render_gpu(scene: &Scene, width: u32, height: u32) -> Result<Rgba8Image, RenderError> {
    let gpu = GpuVectorRenderer::new()?;
    gpu.render(scene, width, height)
}

fn push_gpu_edge(edges: &mut Vec<[f32; 4]>, x0: f32, y0: f32, x1: f32, y1: f32, h_limit: f32) {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return;
    }
    if (y1 - y0).abs() <= 1e-12 {
        return;
    }
    let y_min = y0.min(y1);
    let y_max = y0.max(y1);
    if y_max <= 0.0 || y_min >= h_limit {
        return;
    }
    edges.push([x0, y0, x1, y1]);
}

fn resolve_paint_ref<'a>(
    paint_ref: &PaintRef,
    gradients: &'a HashMap<&'a str, &'a Paint>,
) -> Result<Paint, RenderError> {
    match paint_ref {
        PaintRef::Solid(c) => Ok(Paint::Solid(*c)),
        PaintRef::Gradient(id) => gradients
            .get(id.as_str())
            .map(|p| (*p).clone())
            .ok_or_else(|| RenderError::UnknownGradient(id.clone())),
    }
}

fn scale_paint(paint: &Paint, scene_scale: Matrix) -> Paint {
    match paint {
        Paint::Solid(c) => Paint::Solid(*c),
        Paint::LinearGradient {
            x1,
            y1,
            x2,
            y2,
            spread,
            stops,
            transform,
        } => Paint::LinearGradient {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
            spread: *spread,
            stops: stops.clone(),
            transform: scene_scale.multiply(*transform),
        },
        Paint::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            spread,
            stops,
            transform,
        } => Paint::RadialGradient {
            cx: *cx,
            cy: *cy,
            r: *r,
            fx: *fx,
            fy: *fy,
            spread: *spread,
            stops: stops.clone(),
            transform: scene_scale.multiply(*transform),
        },
    }
}

fn blend_params_bg(width: u32, height: u32, bg: Color) -> BlendParams {
    BlendParams {
        dims: [width, height, 0, 0],
        flags: [0; 4],
        solid_color: [0.0; 4],
        grad_a: [0.0; 4],
        grad_b: [0.0; 4],
        grad_c: [0.0; 4],
        inv_row0: [0.0, 0.0, 0.0, bg.r],
        inv_row1: [0.0, 0.0, 0.0, bg.g],
        bg_ba: [bg.b, bg.a, 0.0, 0.0],
    }
}

fn spread_code(spread: SpreadMode) -> u32 {
    match spread {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

fn encode_blend_params(
    width: u32,
    height: u32,
    paint: &Paint,
    opacity: f32,
    has_clip: bool,
) -> (BlendParams, Vec<GpuStop>) {
    let clip_flag = u32::from(has_clip);
    match paint {
        Paint::Solid(c) => (
            BlendParams {
                dims: [width, height, 0, 0],
                flags: [0, clip_flag, 0, 0],
                solid_color: [c.r, c.g, c.b, c.a],
                grad_a: [opacity, 0.0, 0.0, 0.0],
                grad_b: [0.0; 4],
                grad_c: [0.0; 4],
                inv_row0: [0.0; 4],
                inv_row1: [0.0; 4],
                bg_ba: [0.0; 4],
            },
            Vec::new(),
        ),
        Paint::LinearGradient {
            x1,
            y1,
            x2,
            y2,
            spread,
            stops,
            transform,
        } => {
            let mut bad = 0u32;
            let inv = match transform.invert() {
                Ok(m) => m,
                Err(_) => {
                    bad = 1;
                    Matrix::IDENTITY
                }
            };
            let dx = (*x2 as f64) - (*x1 as f64);
            let dy = (*y2 as f64) - (*y1 as f64);
            if dx * dx + dy * dy <= 1e-18 {
                bad = 1;
            }
            let gpu_stops = pack_stops(stops);
            (
                BlendParams {
                    dims: [width, height, 1, spread_code(*spread)],
                    flags: [gpu_stops.len() as u32, clip_flag, bad, 0],
                    solid_color: [0.0; 4],
                    grad_a: [opacity, *x1, *y1, *x2],
                    grad_b: [*y2, 0.0, 0.0, 0.0],
                    grad_c: [0.0; 4],
                    inv_row0: [inv.a, inv.c, inv.e, 0.0],
                    inv_row1: [inv.b, inv.d, inv.f, 0.0],
                    bg_ba: [0.0; 4],
                },
                gpu_stops,
            )
        }
        Paint::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            spread,
            stops,
            transform,
        } => {
            let mut bad = u32::from(*r <= 1e-12);
            let inv = match transform.invert() {
                Ok(m) => m,
                Err(_) => {
                    bad = 1;
                    Matrix::IDENTITY
                }
            };
            let cx64 = *cx as f64;
            let cy64 = *cy as f64;
            let r64 = *r as f64;
            let mut fdx = (*fx as f64) - cx64;
            let mut fdy = (*fy as f64) - cy64;
            let f_dist = (fdx * fdx + fdy * fdy).sqrt();
            if f_dist >= r64 && f_dist > 0.0 {
                let scale = (r64 * 0.999) / f_dist;
                fdx *= scale;
                fdy *= scale;
            }
            let fx_clamped = (cx64 + fdx) as f32;
            let fy_clamped = (cy64 + fdy) as f32;
            let gpu_stops = pack_stops(stops);
            (
                BlendParams {
                    dims: [width, height, 2, spread_code(*spread)],
                    flags: [gpu_stops.len() as u32, clip_flag, bad, 0],
                    solid_color: [0.0; 4],
                    grad_a: [opacity, 0.0, 0.0, 0.0],
                    grad_b: [0.0, *cx, *cy, *r],
                    grad_c: [fx_clamped, fy_clamped, fdx as f32, fdy as f32],
                    inv_row0: [inv.a, inv.c, inv.e, 0.0],
                    inv_row1: [inv.b, inv.d, inv.f, 0.0],
                    bg_ba: [0.0; 4],
                },
                gpu_stops,
            )
        }
    }
}

fn pack_stops(stops: &[crate::paint::GradientStop]) -> Vec<GpuStop> {
    stops
        .iter()
        .map(|s| GpuStop {
            meta: [s.offset, 0.0, 0.0, 0.0],
            color: [s.color.r, s.color.g, s.color.b, s.color.a],
        })
        .collect()
}
