//! Hardware `wgpu` 50-layer tile and stack compositor for `raster`.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::layer::BlendMode;
use crate::tile::TILE_PIXEL_COUNT;

const COMPOSITE_WGSL: &str = include_str!("../shaders/composite.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LayerOpUniform {
    mode_and_flags: [u32; 4],
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BatchUniform {
    counts: [u32; 4],
    ops: [LayerOpUniform; 6],
}

/// CPU layer descriptor passed into [`GpuTileCompositor::composite_stack_rgba32f`].
pub struct GpuLayerInput<'a> {
    pub pixels: &'a [[f32; 4]],
    pub mode: BlendMode,
    pub coverage: f32,
    pub brightness_contrast: Option<(f32, f32)>,
}

/// Maps [`BlendMode`] to shader integer discriminator `0..=11`.
#[must_use]
pub fn blend_mode_id(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColorDodge => 6,
        BlendMode::ColorBurn => 7,
        BlendMode::HardLight => 8,
        BlendMode::SoftLight => 9,
        BlendMode::Difference => 10,
        BlendMode::Exclusion => 11,
    }
}

/// Persistent GPU compute context executing `raster` multi-layer W3C compositing & adjustments.
pub struct GpuTileCompositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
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

impl GpuTileCompositor {
    /// Connects to a real Vulkan or DX12 hardware adapter and builds the compute pipeline.
    pub fn new() -> Result<Self, String> {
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
        .ok_or_else(|| "no wgpu adapter available".to_owned())?;

        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("raster-gpu-compositor"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("raster-composite-wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPOSITE_WGSL.into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("raster-batch6-bgl"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<BatchUniform>() as u64,
                ),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: false }, 16),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(3, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(6, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                bgl_entry(7, wgpu::BufferBindingType::Storage { read_only: true }, 16),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("raster-batch6-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("raster-batch6-pipe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("composite_batch6"),
            compilation_options: Default::default(),
            cache: None,
        });

        Ok(Self {
            device,
            queue,
            adapter_name: format!("{:?} ({})", info.backend, info.name),
            bgl,
            pipeline,
        })
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Composites a full slice of `layers` (`width x height`) on the GPU into RGBA32F pixels.
    pub fn composite_stack_rgba32f(
        &self,
        pixel_count: usize,
        layers: &[GpuLayerInput<'_>],
    ) -> Result<Vec<[f32; 4]>, String> {
        if pixel_count == 0 {
            return Err("pixel_count must be > 0".into());
        }
        for (i, l) in layers.iter().enumerate() {
            if l.pixels.len() != pixel_count {
                return Err(format!(
                    "layer {i} pixel count {} != expected {pixel_count}",
                    l.pixels.len()
                ));
            }
        }
        let buf_bytes = (pixel_count as u64) * 16;
        let fb_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("raster-stack-fb"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if layers.is_empty() {
            return Ok(vec![[0.0; 4]; pixel_count]);
        }
        let layer_bufs: Vec<wgpu::Buffer> = layers
            .iter()
            .enumerate()
            .map(|(i, l)| {
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some(&format!("raster-layer-{i}")),
                        contents: cast_slice(l.pixels),
                        usage: wgpu::BufferUsages::STORAGE,
                    })
            })
            .collect();

        let wg_x = (pixel_count as u32).div_ceil(256);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (chunk_idx, chunk) in layers.chunks(6).enumerate() {
            let start = chunk_idx * 6;
            let mut ops = [LayerOpUniform::zeroed(); 6];
            let mut srcs: [&wgpu::Buffer; 6] = [&layer_bufs[start]; 6];
            for (slot, l) in chunk.iter().enumerate() {
                srcs[slot] = &layer_bufs[start + slot];
                let (adj_flag, b, c) = match l.brightness_contrast {
                    Some((bv, cv)) => (1u32, bv, cv),
                    None => (0u32, 0.0, 1.0),
                };
                ops[slot] = LayerOpUniform {
                    mode_and_flags: [blend_mode_id(l.mode), adj_flag, 0, 1],
                    params: [l.coverage, b, c, 0.0],
                };
            }
            let uniform = BatchUniform {
                counts: [
                    pixel_count as u32,
                    chunk.len() as u32,
                    u32::from(chunk_idx == 0),
                    0,
                ],
                ops,
            };
            let ubuf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("raster-batch-u"),
                    contents: bytemuck::bytes_of(&uniform),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("raster-batch-bg"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: fb_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: srcs[0].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: srcs[1].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: srcs[2].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: srcs[3].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: srcs[4].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: srcs[5].as_entire_binding() },
                ],
            });
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, 1, 1);
        }

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("raster-staging"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&fb_buf, 0, &staging, 0, buf_bytes);
        self.queue.submit(Some(encoder.finish()));

        readback_vec4(&self.device, &staging, pixel_count)
    }

    /// Creates a GPU-resident viewport stack for interactive multi-frame painting & adjustments.
    pub fn create_viewport_stack(
        &self,
        tile_count: usize,
        layers: &[GpuLayerMeta],
        initial_tiles: &[Vec<[f32; 4]>],
        adjust_layer: usize,
    ) -> Result<GpuViewportStack, String> {
        if tile_count == 0 || layers.len() != initial_tiles.len() {
            return Err("invalid viewport stack geometry".into());
        }
        let total_pixels = tile_count * TILE_PIXEL_COUNT;
        let buf_bytes = (total_pixels as u64) * 16;

        let mut layer_bufs = Vec::with_capacity(layers.len());
        for (i, pixels) in initial_tiles.iter().enumerate() {
            if pixels.len() != total_pixels {
                return Err(format!("initial viewport buffer mismatch on layer {i}"));
            }
            layer_bufs.push(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(&format!("vp-layer-{i}")),
                contents: cast_slice(pixels),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            }));
        }

        let below_cache = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vp-below-cache"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let out_fb = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vp-out-fb"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let below_end = adjust_layer.min(layers.len());
        let above_batches = build_static_batches(
            &self.device,
            &self.bgl,
            &out_fb,
            &layer_bufs,
            layers,
            below_end,
            layers.len(),
            below_end == 0,
            total_pixels,
        );
        let below_batches = build_static_batches(
            &self.device,
            &self.bgl,
            &below_cache,
            &layer_bufs,
            layers,
            0,
            below_end,
            true,
            TILE_PIXEL_COUNT,
        );

        let mut stack = GpuViewportStack {
            tile_count,
            total_pixels,
            buf_bytes,
            adjust_layer,
            layers: layers.to_vec(),
            layer_bufs,
            below_cache,
            out_fb,
            below_batches,
            above_batches,
            below_dirty: vec![true; tile_count],
        };
        stack.sync_below_dirty(&self.device, &self.queue, &self.pipeline);
        Ok(stack)
    }

    pub fn upload_viewport_tile(
        &self,
        stack: &mut GpuViewportStack,
        layer_idx: usize,
        tile_slot: usize,
        pixels: &[[f32; 4]],
    ) {
        debug_assert_eq!(pixels.len(), TILE_PIXEL_COUNT);
        let offset_bytes = (tile_slot * TILE_PIXEL_COUNT * 16) as u64;
        self.queue
            .write_buffer(&stack.layer_bufs[layer_idx], offset_bytes, cast_slice(pixels));
        if layer_idx < stack.adjust_layer {
            stack.below_dirty[tile_slot] = true;
        }
    }

    pub fn render_viewport_frame(
        &self,
        stack: &mut GpuViewportStack,
        brightness: f32,
        contrast: f32,
    ) {
        stack.sync_below_dirty(&self.device, &self.queue, &self.pipeline);

        // Update the uniform buffer for the adjustment batch (adjust_layer sits at above_batches[0].ops[0]).
        if let Some(first) = stack.above_batches.first_mut() {
            first.uniform.ops[0].mode_and_flags[1] = 1;
            first.uniform.ops[0].params[1] = brightness;
            first.uniform.ops[0].params[2] = contrast;
            first.uniform.counts[0] = stack.total_pixels as u32;
            first.uniform.counts[3] = 0;
            self.queue
                .write_buffer(&first.ubuf, 0, bytemuck::bytes_of(&first.uniform));
        }

        let mut encoder = self.device.create_command_encoder(&Default::default());
        if stack.adjust_layer > 0 {
            encoder.copy_buffer_to_buffer(&stack.below_cache, 0, &stack.out_fb, 0, stack.buf_bytes);
        }
        let wg_x = (stack.total_pixels as u32).div_ceil(256);
        for batch in &stack.above_batches {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &batch.bg, &[]);
            pass.dispatch_workgroups(wg_x, 1, 1);
        }
        self.queue.submit(Some(encoder.finish()));
        self.device.poll(wgpu::Maintain::Wait);
    }

    pub fn readback_viewport(&self, stack: &GpuViewportStack) -> Result<Vec<[f32; 4]>, String> {
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vp-readback"),
            size: stack.buf_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&stack.out_fb, 0, &staging, 0, stack.buf_bytes);
        self.queue.submit(Some(encoder.finish()));
        readback_vec4(&self.device, &staging, stack.total_pixels)
    }
}

/// Static layer metadata for [`GpuViewportStack`].
#[derive(Clone, Copy, Debug)]
pub struct GpuLayerMeta {
    pub mode: BlendMode,
    pub coverage: f32,
}

struct PreparedBatch {
    uniform: BatchUniform,
    ubuf: wgpu::Buffer,
    bg: wgpu::BindGroup,
}

/// Persistent GPU buffers and cached `0..adjust_layer` compositing state for viewport rendering.
pub struct GpuViewportStack {
    tile_count: usize,
    total_pixels: usize,
    buf_bytes: u64,
    adjust_layer: usize,
    #[allow(dead_code)]
    layers: Vec<GpuLayerMeta>,
    layer_bufs: Vec<wgpu::Buffer>,
    below_cache: wgpu::Buffer,
    out_fb: wgpu::Buffer,
    below_batches: Vec<PreparedBatch>,
    above_batches: Vec<PreparedBatch>,
    below_dirty: Vec<bool>,
}

impl GpuViewportStack {
    fn sync_below_dirty(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &wgpu::ComputePipeline,
    ) {
        if self.below_batches.is_empty() || !self.below_dirty.iter().any(|&d| d) {
            return;
        }
        let tile_wg = (TILE_PIXEL_COUNT as u32).div_ceil(256);
        for (slot, dirty) in self.below_dirty.iter_mut().enumerate() {
            if !*dirty {
                continue;
            }
            *dirty = false;
            let offset_px = (slot * TILE_PIXEL_COUNT) as u32;
            for batch in &mut self.below_batches {
                batch.uniform.counts[0] = TILE_PIXEL_COUNT as u32;
                batch.uniform.counts[3] = offset_px;
                queue.write_buffer(&batch.ubuf, 0, bytemuck::bytes_of(&batch.uniform));

                let mut encoder = device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &batch.bg, &[]);
                    pass.dispatch_workgroups(tile_wg, 1, 1);
                }
                queue.submit(Some(encoder.finish()));
            }
        }
        let _ = self.tile_count;
    }
}

#[allow(clippy::too_many_arguments)]
fn build_static_batches(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    target_fb: &wgpu::Buffer,
    layer_bufs: &[wgpu::Buffer],
    layers: &[GpuLayerMeta],
    range_start: usize,
    range_end: usize,
    clear_first: bool,
    dispatch_pixels: usize,
) -> Vec<PreparedBatch> {
    if range_start >= range_end {
        return Vec::new();
    }
    let slice = &layers[range_start..range_end];
    let total_pixels = dispatch_pixels;
    let mut batches = Vec::new();
    for (chunk_idx, chunk) in slice.chunks(6).enumerate() {
        let base = range_start + chunk_idx * 6;
        let mut ops = [LayerOpUniform::zeroed(); 6];
        let mut srcs: [&wgpu::Buffer; 6] = [&layer_bufs[base]; 6];
        for (slot, meta) in chunk.iter().enumerate() {
            srcs[slot] = &layer_bufs[base + slot];
            ops[slot] = LayerOpUniform {
                mode_and_flags: [blend_mode_id(meta.mode), 0, 0, 1],
                params: [meta.coverage, 0.0, 1.0, 0.0],
            };
        }
        let uniform = BatchUniform {
            counts: [
                total_pixels as u32,
                chunk.len() as u32,
                u32::from(clear_first && chunk_idx == 0),
                0,
            ],
            ops,
        };
        let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vp-batch-u"),
            contents: bytemuck::bytes_of(&uniform),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vp-batch-bg"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: target_fb.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: srcs[0].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: srcs[1].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: srcs[2].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: srcs[3].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: srcs[4].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: srcs[5].as_entire_binding() },
            ],
        });
        batches.push(PreparedBatch { uniform, ubuf, bg });
    }
    batches
}

fn readback_vec4(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    pixel_count: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);
    rx.recv()
        .map_err(|_| "GPU readback channel closed".to_owned())?
        .map_err(|e| format!("GPU buffer map failed: {e}"))?;

    let raw = slice.get_mapped_range();
    let floats: &[[f32; 4]] = cast_slice(&raw);
    let out = floats[..pixel_count].to_vec();
    drop(raw);
    staging.unmap();
    Ok(out)
}
