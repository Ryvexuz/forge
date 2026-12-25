//! Hardware `wgpu` 50-layer tile and stack compositor for `raster` with persistent-pool CPU fallback.
//!
//! Explicitly inspects `adapter.get_info()` and rejects `wgpu::DeviceType::Cpu` (such as DX12 WARP /
//! Microsoft Basic Render Driver) unless `allow_software_adapter` is forced, routing cleanly to a
//! persistent multi-threaded CPU pool implementing identical W3C compositing math.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use bytemuck::{Pod, Zeroable, cast_slice};
use gpu::{GpuContext, GpuContextOptions, shared_context_with};
use wgpu::util::DeviceExt;

use crate::layer::BlendMode;
use crate::tile::{TILE_PIXEL_COUNT, Tile};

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
#[derive(Clone, Copy)]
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

/// Returns `true` when `info` identifies a CPU/software rasterizer (e.g. DX12 WARP).
#[must_use]
pub fn is_software_adapter_info(device_type: wgpu::DeviceType, name: &str) -> bool {
    gpu::is_software_adapter_info(device_type, name)
}

/// Static layer metadata for [`GpuViewportStack`].
#[derive(Clone, Copy, Debug)]
pub struct GpuLayerMeta {
    pub mode: BlendMode,
    pub coverage: f32,
}

enum ViewportTile<'a> {
    Dense(&'a [[f32; 4]]),
    Shared(&'a Tile),
}

impl ViewportTile<'_> {
    fn pixels(&self) -> &[[f32; 4]] {
        match self {
            Self::Dense(pixels) => pixels,
            Self::Shared(tile) => tile.pixels(),
        }
    }

    fn snapshot(&self) -> Arc<Vec<[f32; 4]>> {
        match self {
            Self::Dense(pixels) => Arc::new(pixels.to_vec()),
            Self::Shared(tile) => tile.shared_pixels(),
        }
    }
}

#[derive(Clone, Copy)]
struct CpuLayerOp {
    mode: u32,
    coverage: f32,
    brightness_contrast: Option<(f32, f32)>,
}

#[derive(Clone, Copy)]
struct CpuDispatchJob {
    fb_ptr: usize,
    pixel_count: usize,
    clear_fb: bool,
    ops_ptr: usize,
    ops_len: usize,
    srcs_ptr: usize,
}

struct PoolShared {
    next_chunk: AtomicUsize,
    active_workers: AtomicUsize,
    generation: Mutex<(u64, bool, Option<CpuDispatchJob>)>,
    cv_work: Condvar,
    cv_done: Condvar,
}

/// Persistent worker-thread pool used when hardware GPU is unavailable or software/WARP is rejected.
struct CpuPersistentPool {
    shared: Arc<PoolShared>,
    dispatch: Mutex<()>,
    threads: usize,
    handles: Vec<JoinHandle<()>>,
}

impl CpuPersistentPool {
    fn new(threads: usize) -> Self {
        let threads = threads.max(1);
        let shared = Arc::new(PoolShared {
            next_chunk: AtomicUsize::new(0),
            active_workers: AtomicUsize::new(0),
            generation: Mutex::new((0, false, None)),
            cv_work: Condvar::new(),
            cv_done: Condvar::new(),
        });
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let s = Arc::clone(&shared);
            handles.push(thread::spawn(move || {
                let mut seen_gen = 0_u64;
                loop {
                    let job = {
                        let mut guard = s.generation.lock().expect("pool mutex poisoned");
                        while guard.0 == seen_gen && !guard.1 {
                            guard = s.cv_work.wait(guard).expect("pool condvar wait");
                        }
                        if guard.1 {
                            return;
                        }
                        seen_gen = guard.0;
                        guard.2.expect("job missing on generation bump")
                    };

                    // SAFETY: `job.ops_ptr` points to a valid slice of `job.ops_len` `CpuLayerOp` items kept alive until `active_workers == 0`.
                    let ops = unsafe {
                        std::slice::from_raw_parts(job.ops_ptr as *const CpuLayerOp, job.ops_len)
                    };
                    // SAFETY: `job.srcs_ptr` points to `job.ops_len` valid layer base pointers kept alive until `active_workers == 0`.
                    let srcs = unsafe {
                        std::slice::from_raw_parts(
                            job.srcs_ptr as *const *const [f32; 4],
                            job.ops_len,
                        )
                    };
                    let chunk_sz = 1024_usize;
                    let total_chunks = job.pixel_count.div_ceil(chunk_sz);
                    loop {
                        let c = s.next_chunk.fetch_add(1, Ordering::Relaxed);
                        if c >= total_chunks {
                            break;
                        }
                        let start = c * chunk_sz;
                        let end = (start + chunk_sz).min(job.pixel_count);
                        // SAFETY: Only the worker claiming this chunk creates a
                        // mutable slice of it. Other workers use disjoint chunks.
                        let fb = unsafe {
                            std::slice::from_raw_parts_mut(
                                (job.fb_ptr as *mut [f32; 4]).add(start),
                                end - start,
                            )
                        };
                        for (local_i, pixel) in fb.iter_mut().enumerate() {
                            let src_i = start + local_i;
                            let mut acc = if job.clear_fb {
                                [0.0_f32; 4]
                            } else {
                                *pixel
                            };
                            for (layer_idx, &op) in ops.iter().enumerate() {
                                // SAFETY: `src_i < total_pixels` within each source layer slice kept alive for the dispatch.
                                let raw = unsafe { *srcs[layer_idx].add(src_i) };
                                acc = cpu_composite_one(acc, raw, op);
                            }
                            *pixel = acc;
                        }
                    }

                    if s.active_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let _g = s.generation.lock().expect("pool mutex poisoned");
                        s.cv_done.notify_one();
                    }
                }
            }));
        }
        Self {
            shared,
            dispatch: Mutex::new(()),
            threads,
            handles,
        }
    }

    fn run_batch(
        &self,
        fb: &mut [[f32; 4]],
        clear_fb: bool,
        ops: &[CpuLayerOp],
        sources: &[&[[f32; 4]]],
    ) {
        let pixel_count = fb.len();
        assert_eq!(ops.len(), sources.len());
        assert!(sources.iter().all(|src| src.len() == pixel_count));
        if pixel_count == 0 || ops.is_empty() {
            if clear_fb {
                fb.fill([0.0; 4]);
            }
            return;
        }
        if pixel_count <= 4096 || self.threads == 1 {
            for idx in 0..pixel_count {
                let mut acc = if clear_fb { [0.0_f32; 4] } else { fb[idx] };
                for (layer_idx, &op) in ops.iter().enumerate() {
                    let raw = sources[layer_idx][idx];
                    acc = cpu_composite_one(acc, raw, op);
                }
                fb[idx] = acc;
            }
            return;
        }

        // Multiple callers may share a compositor. Keep this dispatch and
        // its borrowed pointers live until all workers finish this job.
        let _dispatch = self.dispatch.lock().expect("pool dispatch poisoned");
        let srcs: Vec<_> = sources.iter().map(|src| src.as_ptr()).collect();
        self.shared.next_chunk.store(0, Ordering::Release);
        self.shared
            .active_workers
            .store(self.threads, Ordering::Release);
        let job = CpuDispatchJob {
            fb_ptr: fb.as_mut_ptr() as usize,
            pixel_count,
            clear_fb,
            ops_ptr: ops.as_ptr() as usize,
            ops_len: ops.len(),
            srcs_ptr: srcs.as_ptr() as usize,
        };
        {
            let mut guard = self.shared.generation.lock().expect("pool mutex poisoned");
            guard.0 += 1;
            guard.2 = Some(job);
            self.shared.cv_work.notify_all();
        }
        let mut guard = self.shared.generation.lock().expect("pool mutex poisoned");
        while self.shared.active_workers.load(Ordering::Acquire) > 0 {
            guard = self.shared.cv_done.wait(guard).expect("pool done wait");
        }
        guard.2 = None;
    }
}

impl Drop for CpuPersistentPool {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.generation.lock() {
            guard.1 = true;
            guard.0 += 1;
            self.shared.cv_work.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

enum CompositorBackend {
    Gpu {
        context: Arc<GpuContext>,
        device: wgpu::Device,
        queue: wgpu::Queue,
        bgl: wgpu::BindGroupLayout,
        pipeline: wgpu::ComputePipeline,
    },
    CpuFallback {
        pool: CpuPersistentPool,
    },
}

/// Persistent compositor executing `raster` multi-layer W3C compositing & adjustments.
///
/// Selects a hardware `wgpu` GPU adapter when available, actively avoiding `wgpu::DeviceType::Cpu`
/// (Microsoft Basic Render Driver / DX12 WARP) unless forced, and routing cleanly to
/// [`CpuPersistentPool`] otherwise.
pub struct GpuTileCompositor {
    backend: CompositorBackend,
    adapter_name: String,
    hardware_gpu: bool,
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

fn build_gpu_compositor(context: Arc<GpuContext>) -> GpuTileCompositor {
    let device = context.device.clone();
    let queue = context.queue.clone();
    let hardware_gpu = !context.is_software_fallback();
    let adapter_name = context.backend_label();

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
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("raster-batch6-pipe"),
        layout: Some(&pl),
        module: &shader,
        entry_point: Some("composite_batch6"),
        compilation_options: Default::default(),
        cache: None,
    });

    GpuTileCompositor {
        backend: CompositorBackend::Gpu {
            context,
            device,
            queue,
            bgl,
            pipeline,
        },
        adapter_name,
        hardware_gpu,
    }
}

impl GpuTileCompositor {
    /// Connects to a hardware Vulkan/DX12 adapter via the shared [`GpuContext`] and builds the compute pipeline,
    /// rejecting `wgpu::DeviceType::Cpu` (DX12 WARP) and falling back cleanly to
    /// `raster`'s persistent-pool CPU backend.
    pub fn new() -> Result<Self, String> {
        Self::new_with_allow_software_adapter(false)
    }

    /// Connects with explicit policy for software adapters (`DeviceType::Cpu` / WARP).
    /// When `allow_software_adapter` is `false` and only a CPU/WARP adapter is present,
    /// falls back cleanly to [`CpuPersistentPool`] without creating a WARP `wgpu::Device`.
    pub fn new_with_allow_software_adapter(allow_software_adapter: bool) -> Result<Self, String> {
        match shared_context_with(GpuContextOptions {
            preferred_backend: None,
            required_features: wgpu::Features::empty(),
            require_hardware: !allow_software_adapter,
        }) {
            Ok(context) => Ok(build_gpu_compositor(context)),
            Err(err) if !allow_software_adapter => {
                let threads = thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4);
                Ok(Self {
                    backend: CompositorBackend::CpuFallback {
                        pool: CpuPersistentPool::new(threads),
                    },
                    adapter_name: format!("CpuPersistentPool ({threads} threads; {err})"),
                    hardware_gpu: false,
                })
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Builds a [`GpuTileCompositor`] on top of an existing shared [`GpuContext`].
    #[must_use]
    pub fn with_context(context: Arc<GpuContext>) -> Self {
        build_gpu_compositor(context)
    }

    /// Requires a non-software hardware GPU adapter; returns `Err` when only WARP / `DeviceType::Cpu` exists.
    pub fn new_hardware_only() -> Result<Self, String> {
        let context = shared_context_with(GpuContextOptions {
            preferred_backend: None,
            required_features: wgpu::Features::empty(),
            require_hardware: true,
        })
        .map_err(|e| e.to_string())?;
        Ok(build_gpu_compositor(context))
    }

    /// Explicitly constructs `raster`'s persistent-pool CPU backend (useful for deterministic parity tests).
    #[must_use]
    pub fn new_cpu_fallback(threads: usize) -> Self {
        let threads = threads.max(1);
        Self {
            backend: CompositorBackend::CpuFallback {
                pool: CpuPersistentPool::new(threads),
            },
            adapter_name: format!("CpuPersistentPool ({threads} threads)"),
            hardware_gpu: false,
        }
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    #[must_use]
    pub fn is_hardware_gpu(&self) -> bool {
        self.hardware_gpu
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        matches!(self.backend, CompositorBackend::Gpu { .. }) && !self.hardware_gpu
    }

    #[must_use]
    pub fn context(&self) -> Option<&Arc<GpuContext>> {
        match &self.backend {
            CompositorBackend::Gpu { context, .. } => Some(context),
            CompositorBackend::CpuFallback { .. } => None,
        }
    }

    #[must_use]
    pub fn is_cpu_fallback(&self) -> bool {
        matches!(self.backend, CompositorBackend::CpuFallback { .. })
    }

    /// Composites a full slice of `layers` (`width x height`) into RGBA32F pixels.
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
        if layers.is_empty() {
            return Ok(vec![[0.0; 4]; pixel_count]);
        }

        match &self.backend {
            CompositorBackend::CpuFallback { pool } => {
                let mut fb = vec![[0.0_f32; 4]; pixel_count];
                for (chunk_idx, chunk) in layers.chunks(6).enumerate() {
                    let ops: Vec<CpuLayerOp> = chunk
                        .iter()
                        .map(|l| CpuLayerOp {
                            mode: blend_mode_id(l.mode),
                            coverage: l.coverage,
                            brightness_contrast: l.brightness_contrast,
                        })
                        .collect();
                    let srcs: Vec<_> = chunk.iter().map(|l| l.pixels).collect();
                    pool.run_batch(&mut fb, chunk_idx == 0, &ops, &srcs);
                }
                Ok(fb)
            }
            CompositorBackend::Gpu {
                device,
                queue,
                bgl,
                pipeline,
                ..
            } => {
                let buf_bytes = (pixel_count as u64) * 16;
                let fb_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("raster-stack-fb"),
                    size: buf_bytes,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let layer_bufs: Vec<wgpu::Buffer> = layers
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some(&format!("raster-layer-{i}")),
                            contents: cast_slice(l.pixels),
                            usage: wgpu::BufferUsages::STORAGE,
                        })
                    })
                    .collect();

                let wg_x = (pixel_count as u32).div_ceil(256);
                let mut encoder = device.create_command_encoder(&Default::default());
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
                    let ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("raster-batch-u"),
                        contents: bytemuck::bytes_of(&uniform),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("raster-batch-bg"),
                        layout: bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: ubuf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: fb_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: srcs[0].as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: srcs[1].as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: srcs[2].as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: srcs[3].as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 6,
                                resource: srcs[4].as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 7,
                                resource: srcs[5].as_entire_binding(),
                            },
                        ],
                    });
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(wg_x, 1, 1);
                }

                let staging = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("raster-staging"),
                    size: buf_bytes,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                encoder.copy_buffer_to_buffer(&fb_buf, 0, &staging, 0, buf_bytes);
                gpu::submit(queue, Some(encoder.finish()));

                readback_vec4(device, &staging, pixel_count)
            }
        }
    }

    /// Creates a resident viewport stack for interactive multi-frame painting & adjustments.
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
        let total_pixels = tile_count.checked_mul(TILE_PIXEL_COUNT).ok_or("viewport overflow")?;
        for (i, pixels) in initial_tiles.iter().enumerate() {
            if pixels.len() != total_pixels {
                return Err(format!("initial viewport buffer mismatch on layer {i}"));
            }
        }
        self.viewport_from_tiles(tile_count, layers, adjust_layer, |i, slot| {
            let start = slot * TILE_PIXEL_COUNT;
            ViewportTile::Dense(&initial_tiles[i][start..start + TILE_PIXEL_COUNT])
        })
    }

    /// Initializes from cheap tile snapshots, without packing a dense host
    /// copy of the layer stack. Each layer must supply the same slot order.
    pub fn create_tiled_viewport_stack(
        &self,
        layers: &[GpuLayerMeta],
        initial_tiles: &[Vec<Tile>],
        adjust_layer: usize,
    ) -> Result<GpuViewportStack, String> {
        let tile_count = initial_tiles.first().map_or(0, Vec::len);
        if tile_count == 0 || layers.len() != initial_tiles.len()
            || initial_tiles.iter().any(|row| row.len() != tile_count)
        {
            return Err("invalid tiled viewport geometry".into());
        }
        self.viewport_from_tiles(tile_count, layers, adjust_layer, |i, slot| {
            ViewportTile::Shared(&initial_tiles[i][slot])
        })
    }

    fn viewport_from_tiles<'a>(
        &self,
        tile_count: usize,
        layers: &[GpuLayerMeta],
        adjust_layer: usize,
        initial: impl Fn(usize, usize) -> ViewportTile<'a>,
    ) -> Result<GpuViewportStack, String> {
        let total_pixels = tile_count.checked_mul(TILE_PIXEL_COUNT).ok_or("viewport overflow")?;
        let buf_bytes = total_pixels.checked_mul(16).ok_or("viewport byte overflow")? as u64;

        match &self.backend {
            CompositorBackend::CpuFallback { pool } => {
                let mut stack = CpuViewportStack {
                    adjust_layer,
                    layers: layers.to_vec(),
                    layer_buffers: (0..layers.len()).map(|i| {
                        (0..tile_count).map(|slot| initial(i, slot).snapshot()).collect()
                    }).collect(),
                    below_cache: vec![[0.0; 4]; total_pixels],
                    out_fb: vec![[0.0; 4]; total_pixels],
                    below_dirty: vec![true; tile_count],
                };
                stack.sync_below_dirty(pool);
                Ok(GpuViewportStack {
                    inner: ViewportInner::Cpu(stack),
                })
            }
            CompositorBackend::Gpu {
                device,
                queue,
                bgl,
                pipeline,
                ..
            } => {
                let limits = device.limits();
                if buf_bytes > limits.max_storage_buffer_binding_size
                    || buf_bytes > limits.max_buffer_size
                    || total_pixels.div_ceil(256) > limits.max_compute_workgroups_per_dimension as usize
                {
                    return Err("viewport exceeds adapter limits".into());
                }
                let mut layer_bufs = Vec::with_capacity(layers.len());
                for i in 0..layers.len() {
                    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&format!("vp-layer-{i}")),
                        size: buf_bytes,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: true,
                    });
                    {
                        let mut mapped = buffer.slice(..).get_mapped_range_mut().expect("the buffer is mapped");
                        for (slot, start) in
                            (0..mapped.len()).step_by(TILE_PIXEL_COUNT * 16).enumerate()
                        {
                            mapped
                                .slice(start..start + TILE_PIXEL_COUNT * 16)
                                .copy_from_slice(cast_slice(initial(i, slot).pixels()));
                        }
                    }
                    buffer.unmap();
                    // Drain deferred staging copies before mapping another layer.
                    gpu::submit(queue, []);
                    gpu::wait_idle(device);
                    layer_bufs.push(buffer);
                }

                let below_cache = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("vp-below-cache"),
                    size: buf_bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                let out_fb = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("vp-out-fb"),
                    size: buf_bytes,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });

                let below_end = adjust_layer.min(layers.len());
                let above_batches = build_static_batches(
                    device,
                    bgl,
                    &out_fb,
                    &layer_bufs,
                    layers,
                    below_end,
                    layers.len(),
                    below_end == 0,
                    total_pixels,
                );
                let below_batches = build_static_batches(
                    device,
                    bgl,
                    &below_cache,
                    &layer_bufs,
                    layers,
                    0,
                    below_end,
                    true,
                    TILE_PIXEL_COUNT,
                );

                let mut stack = GpuInnerViewportStack {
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
                stack.sync_below_dirty(device, queue, pipeline);
                Ok(GpuViewportStack {
                    inner: ViewportInner::Gpu(stack),
                })
            }
        }
    }

    pub fn upload_viewport_tile(
        &self,
        stack: &mut GpuViewportStack,
        layer_idx: usize,
        tile_slot: usize,
        pixels: &[[f32; 4]],
    ) {
        assert_eq!(pixels.len(), TILE_PIXEL_COUNT);
        self.update_slot(stack, layer_idx, tile_slot, ViewportTile::Dense(pixels));
    }

    /// CPU fallback retains an immutable snapshot of the uploaded tile.
    pub fn upload_shared_viewport_tile(
        &self,
        stack: &mut GpuViewportStack,
        layer_idx: usize,
        tile_slot: usize,
        tile: &Tile,
    ) {
        self.update_slot(stack, layer_idx, tile_slot, ViewportTile::Shared(tile));
    }

    fn update_slot(
        &self,
        stack: &mut GpuViewportStack,
        layer_idx: usize,
        tile_slot: usize,
        tile: ViewportTile<'_>,
    ) {
        match (&self.backend, &mut stack.inner) {
            (CompositorBackend::CpuFallback { .. }, ViewportInner::Cpu(s)) => {
                s.layer_buffers[layer_idx][tile_slot] = tile.snapshot();
                if layer_idx < s.adjust_layer {
                    s.below_dirty[tile_slot] = true;
                }
            }
            (CompositorBackend::Gpu { queue, .. }, ViewportInner::Gpu(s)) => {
                assert!(tile_slot < s.tile_count);
                let offset_bytes = (tile_slot * TILE_PIXEL_COUNT * 16) as u64;
                queue.write_buffer(&s.layer_bufs[layer_idx], offset_bytes, cast_slice(tile.pixels()));
                if layer_idx < s.adjust_layer {
                    s.below_dirty[tile_slot] = true;
                }
            }
            _ => unreachable!("mismatched compositor and viewport stack backend"),
        }
    }

    pub fn render_viewport_frame(
        &self,
        stack: &mut GpuViewportStack,
        brightness: f32,
        contrast: f32,
    ) {
        match (&self.backend, &mut stack.inner) {
            (CompositorBackend::CpuFallback { pool }, ViewportInner::Cpu(s)) => {
                s.sync_below_dirty(pool);
                let below_end = s.adjust_layer.min(s.layers.len());
                if s.adjust_layer > 0 {
                    s.out_fb.copy_from_slice(&s.below_cache);
                }
                for (chunk_idx, chunk) in s.layers[below_end..].chunks(6).enumerate() {
                    let base = below_end + chunk_idx * 6;
                    let ops: Vec<CpuLayerOp> = chunk
                        .iter()
                        .enumerate()
                        .map(|(slot, m)| CpuLayerOp {
                            mode: blend_mode_id(m.mode),
                            coverage: m.coverage,
                            brightness_contrast: if chunk_idx == 0 && slot == 0 {
                                Some((brightness, contrast))
                            } else {
                                None
                            },
                        })
                        .collect();
                    for (slot, dst) in s
                        .out_fb
                        .as_chunks_mut::<TILE_PIXEL_COUNT>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        let srcs: Vec<_> = (0..chunk.len())
                            .map(|i| s.layer_buffers[base + i][slot].as_slice())
                            .collect();
                        pool.run_batch(dst, below_end == 0 && chunk_idx == 0, &ops, &srcs);
                    }
                }
            }
            (
                CompositorBackend::Gpu {
                    device,
                    queue,
                    pipeline,
                    ..
                },
                ViewportInner::Gpu(s),
            ) => {
                s.sync_below_dirty(device, queue, pipeline);

                if let Some(first) = s.above_batches.first_mut() {
                    first.uniform.ops[0].mode_and_flags[1] = 1;
                    first.uniform.ops[0].params[1] = brightness;
                    first.uniform.ops[0].params[2] = contrast;
                    first.uniform.counts[0] = s.total_pixels as u32;
                    first.uniform.counts[3] = 0;
                    queue.write_buffer(&first.ubuf, 0, bytemuck::bytes_of(&first.uniform));
                }

                let mut encoder = device.create_command_encoder(&Default::default());
                if s.adjust_layer > 0 {
                    encoder.copy_buffer_to_buffer(&s.below_cache, 0, &s.out_fb, 0, s.buf_bytes);
                }
                let wg_x = (s.total_pixels as u32).div_ceil(256);
                for batch in &s.above_batches {
                    let mut pass = encoder.begin_compute_pass(&Default::default());
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, &batch.bg, &[]);
                    pass.dispatch_workgroups(wg_x, 1, 1);
                }
                gpu::submit(queue, Some(encoder.finish()));
                gpu::wait_idle(device);
            }
            _ => unreachable!("mismatched compositor and viewport stack backend"),
        }
    }

    pub fn readback_viewport(&self, stack: &GpuViewportStack) -> Result<Vec<[f32; 4]>, String> {
        match (&self.backend, &stack.inner) {
            (CompositorBackend::CpuFallback { .. }, ViewportInner::Cpu(s)) => Ok(s.out_fb.clone()),
            (CompositorBackend::Gpu { device, queue, .. }, ViewportInner::Gpu(s)) => {
                let staging = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("vp-readback"),
                    size: s.buf_bytes,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let mut encoder = device.create_command_encoder(&Default::default());
                encoder.copy_buffer_to_buffer(&s.out_fb, 0, &staging, 0, s.buf_bytes);
                gpu::submit(queue, Some(encoder.finish()));
                readback_vec4(device, &staging, s.total_pixels)
            }
            _ => unreachable!("mismatched compositor and viewport stack backend"),
        }
    }
}

struct PreparedBatch {
    uniform: BatchUniform,
    ubuf: wgpu::Buffer,
    bg: wgpu::BindGroup,
}

enum ViewportInner {
    Gpu(GpuInnerViewportStack),
    Cpu(CpuViewportStack),
}

/// Persistent buffers and cached `0..adjust_layer` compositing state for viewport rendering.
pub struct GpuViewportStack {
    inner: ViewportInner,
}

struct CpuViewportStack {
    adjust_layer: usize,
    layers: Vec<GpuLayerMeta>,
    layer_buffers: Vec<Vec<Arc<Vec<[f32; 4]>>>>,
    below_cache: Vec<[f32; 4]>,
    out_fb: Vec<[f32; 4]>,
    below_dirty: Vec<bool>,
}

impl CpuViewportStack {
    fn sync_below_dirty(&mut self, pool: &CpuPersistentPool) {
        let below_end = self.adjust_layer.min(self.layers.len());
        if below_end == 0 || !self.below_dirty.iter().any(|&d| d) {
            return;
        }
        for (slot, dirty) in self.below_dirty.iter_mut().enumerate() {
            if !*dirty {
                continue;
            }
            *dirty = false;
            let offset_px = slot * TILE_PIXEL_COUNT;
            for (chunk_idx, chunk) in self.layers[..below_end].chunks(6).enumerate() {
                let base = chunk_idx * 6;
                let ops: Vec<CpuLayerOp> = chunk
                    .iter()
                    .map(|m| CpuLayerOp {
                        mode: blend_mode_id(m.mode),
                        coverage: m.coverage,
                        brightness_contrast: None,
                    })
                    .collect();
                let srcs: Vec<_> = (0..chunk.len())
                    .map(|s| self.layer_buffers[base + s][slot].as_slice())
                    .collect();
                pool.run_batch(
                    &mut self.below_cache[offset_px..offset_px + TILE_PIXEL_COUNT],
                    chunk_idx == 0,
                    &ops,
                    &srcs,
                );
            }
        }
    }
}

struct GpuInnerViewportStack {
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

impl GpuInnerViewportStack {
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
                gpu::submit(queue, Some(encoder.finish()));
            }
        }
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
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: target_fb.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: srcs[0].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: srcs[1].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: srcs[2].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: srcs[3].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: srcs[4].as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: srcs[5].as_entire_binding(),
                },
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
    gpu::wait_idle(device);
    rx.recv()
        .map_err(|_| "GPU readback channel closed".to_owned())?
        .map_err(|e| format!("GPU buffer map failed: {e}"))?;

    let raw = slice.get_mapped_range().expect("the buffer is mapped");
    let floats: &[[f32; 4]] = cast_slice(&raw);
    let out = floats[..pixel_count].to_vec();
    drop(raw);
    staging.unmap();
    Ok(out)
}

#[inline]
fn cpu_apply_bc(px: [f32; 4], brightness: f32, contrast: f32) -> [f32; 4] {
    let a = px[3];
    if a == 0.0 {
        return px;
    }
    let inv_a = 1.0 / a;
    let adj = |c: f32| -> f32 {
        let straight = c * inv_a;
        let v = ((straight - 0.5) * contrast + 0.5 + brightness).clamp(0.0, 1.0);
        (v * a).clamp(0.0, a)
    };
    [adj(px[0]), adj(px[1]), adj(px[2]), a]
}

#[inline]
fn cpu_soft_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        b - (1.0 - 2.0 * s) * b * (1.0 - b)
    } else {
        let d = if b <= 0.25 {
            ((16.0 * b - 12.0) * b + 4.0) * b
        } else {
            b.sqrt()
        };
        b + (2.0 * s - 1.0) * (d - b)
    }
}

#[inline]
fn cpu_hard_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        2.0 * b * s
    } else {
        1.0 - 2.0 * (1.0 - b) * (1.0 - s)
    }
}

#[inline]
fn cpu_blend_ch(cb: f32, cs: f32, mode: u32) -> f32 {
    match mode {
        1 => cb * cs,
        2 => cb + cs - cb * cs,
        3 => cpu_hard_light_ch(cs, cb),
        4 => cb.min(cs),
        5 => cb.max(cs),
        6 => {
            if cb == 0.0 {
                0.0
            } else if cs == 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        7 => {
            if cb == 1.0 {
                1.0
            } else if cs == 0.0 {
                0.0
            } else {
                let comp = 1.0 - cb;
                if comp >= cs { 0.0 } else { 1.0 - comp / cs }
            }
        }
        8 => cpu_hard_light_ch(cb, cs),
        9 => cpu_soft_light_ch(cb, cs),
        10 => (cb - cs).abs(),
        11 => cb + cs - 2.0 * cb * cs,
        _ => cs,
    }
}

#[inline]
fn cpu_composite_one(backdrop: [f32; 4], raw_src: [f32; 4], op: CpuLayerOp) -> [f32; 4] {
    let source = match op.brightness_contrast {
        Some((b, c)) => cpu_apply_bc(raw_src, b, c),
        None => raw_src,
    };
    let coverage = op.coverage;
    let alpha = source[3] * coverage;
    if alpha == 0.0 {
        return backdrop;
    }
    let scaled = [
        source[0] * coverage,
        source[1] * coverage,
        source[2] * coverage,
        alpha,
    ];
    if op.mode == 0 {
        let inv_sa = 1.0 - scaled[3];
        let a = (scaled[3] + backdrop[3] * inv_sa).clamp(0.0, 1.0);
        return [
            (scaled[0] + backdrop[0] * inv_sa).clamp(0.0, a),
            (scaled[1] + backdrop[1] * inv_sa).clamp(0.0, a),
            (scaled[2] + backdrop[2] * inv_sa).clamp(0.0, a),
            a,
        ];
    }
    let ab = backdrop[3];
    if ab == 0.0 {
        let a = scaled[3].clamp(0.0, 1.0);
        return [
            scaled[0].clamp(0.0, a),
            scaled[1].clamp(0.0, a),
            scaled[2].clamp(0.0, a),
            a,
        ];
    }
    let inv_ab = 1.0 / ab;
    let inv_as = 1.0 / source[3];
    let cb0 = (backdrop[0] * inv_ab).min(1.0);
    let cb1 = (backdrop[1] * inv_ab).min(1.0);
    let cb2 = (backdrop[2] * inv_ab).min(1.0);
    let cs0 = (source[0] * inv_as).min(1.0);
    let cs1 = (source[1] * inv_as).min(1.0);
    let cs2 = (source[2] * inv_as).min(1.0);

    let a = (alpha + ab * (1.0 - alpha)).clamp(0.0, 1.0);
    let r0 = scaled[0] * (1.0 - ab)
        + backdrop[0] * (1.0 - alpha)
        + alpha * ab * cpu_blend_ch(cb0, cs0, op.mode);
    let r1 = scaled[1] * (1.0 - ab)
        + backdrop[1] * (1.0 - alpha)
        + alpha * ab * cpu_blend_ch(cb1, cs1, op.mode);
    let r2 = scaled[2] * (1.0 - ab)
        + backdrop[2] * (1.0 - alpha)
        + alpha * ab * cpu_blend_ch(cb2, cs2, op.mode);
    [r0.clamp(0.0, a), r1.clamp(0.0, a), r2.clamp(0.0, a), a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_adapter_guard_detects_cpu_and_warp() {
        assert!(is_software_adapter_info(
            wgpu::DeviceType::Cpu,
            "Any Adapter Name"
        ));
        assert!(is_software_adapter_info(
            wgpu::DeviceType::Other,
            "Microsoft Basic Render Driver"
        ));
        assert!(is_software_adapter_info(
            wgpu::DeviceType::VirtualGpu,
            "llvmpipe (LLVM 17.0, 256 bits)"
        ));
        assert!(!is_software_adapter_info(
            wgpu::DeviceType::DiscreteGpu,
            "NVIDIA GeForce RTX 4050 Laptop GPU"
        ));
        assert!(!is_software_adapter_info(
            wgpu::DeviceType::IntegratedGpu,
            "AMD Radeon Graphics"
        ));
    }

    #[test]
    fn warp_env_routes_cleanly_to_persistent_cpu_pool() {
        let comp = GpuTileCompositor::new().expect("compositor should fall back cleanly");
        if std::env::var("WGPU_ADAPTER_NAME")
            .map(|v| v.to_ascii_lowercase().contains("microsoft basic render driver"))
            .unwrap_or(false)
        {
            assert!(!comp.is_hardware_gpu(), "WARP must be rejected by GPU guard");
            assert!(
                comp.is_cpu_fallback(),
                "WARP must route cleanly to CpuPersistentPool: {}",
                comp.adapter_name()
            );
            assert!(
                GpuTileCompositor::new_hardware_only().is_err(),
                "hardware-only constructor must reject WARP adapter"
            );
        }
    }

    #[test]
    fn cpu_shared_viewport_holds_snapshots_until_explicit_upload() {
        let cpu = GpuTileCompositor::new_cpu_fallback(2);
        let meta = GpuLayerMeta {
            mode: BlendMode::Normal,
            coverage: 1.0,
        };
        let mut tile = Tile::from_pixels(vec![[0.2, 0.1, 0.0, 0.5]; TILE_PIXEL_COUNT]).unwrap();
        let slots = vec![tile.clone(), tile.clone()];
        assert!(cpu.create_tiled_viewport_stack(&[meta], &[], 0).is_err());
        assert!(cpu.create_tiled_viewport_stack(&[meta], &[vec![]], 0).is_err());
        assert!(cpu.create_tiled_viewport_stack(
            &[meta; 2], &[slots.clone(), vec![tile.clone()]], 0
        ).is_err());
        assert!(cpu.create_viewport_stack(usize::MAX, &[meta], &[vec![]], 0).is_err());
        let mut view = cpu.create_tiled_viewport_stack(&[meta], &[slots], 0).unwrap();
        let check = |view: &GpuViewportStack, slot, expected: &Tile| {
            let ViewportInner::Cpu(stack) = &view.inner else {
                panic!("expected CPU viewport")
            };
            assert!(Arc::ptr_eq(&stack.layer_buffers[0][slot], &expected.shared_pixels()));
        };
        let old = tile.clone();
        tile.set_pixel(23, 17, [0.8, 0.0, 0.3, 1.0]).unwrap();
        check(&view, 0, &old);
        check(&view, 1, &old);
        cpu.upload_shared_viewport_tile(&mut view, 0, 1, &tile);
        check(&view, 0, &old);
        check(&view, 1, &tile);
    }

    #[test]
    fn cpu_concurrent_dispatches_preserve_distinct_framebuffers() {
        let cpu = GpuTileCompositor::new_cpu_fallback(3);
        let start = std::sync::Barrier::new(2);
        let run = |ink| {
            let pixels = vec![ink; 8199];
            let input = GpuLayerInput {
                pixels: &pixels,
                mode: BlendMode::Normal,
                coverage: 1.0,
                brightness_contrast: None,
            };
            start.wait();
            for _ in 0..10 {
                let result = cpu.composite_stack_rgba32f(pixels.len(), &[input]).unwrap();
                assert!(result.iter().all(|&pixel| pixel == ink));
            }
        };
        thread::scope(|threads| {
            threads.spawn(|| run([0.25, 0.125, 0.0, 0.5]));
            threads.spawn(|| run([0.0, 0.5, 0.75, 1.0]));
        });
    }

    #[test]
    fn cpu_persistent_pool_matches_viewport_and_all_blend_modes() {
        let cpu = GpuTileCompositor::new_cpu_fallback(4);
        assert!(cpu.is_cpu_fallback());
        assert!(!cpu.is_hardware_gpu());

        let modes = [
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::ColorDodge,
            BlendMode::ColorBurn,
            BlendMode::HardLight,
            BlendMode::SoftLight,
            BlendMode::Difference,
            BlendMode::Exclusion,
        ];
        let tile_px = TILE_PIXEL_COUNT * 2;
        let layer_bufs: Vec<Vec<[f32; 4]>> = modes
            .iter()
            .enumerate()
            .map(|(k, _)| {
                (0..tile_px)
                    .map(|p| {
                        let t = ((p + k * 97) % 257) as f32 / 256.0;
                        let a = 0.25 + 0.65 * ((k % 3) as f32 / 2.0);
                        [t * a, (1.0 - t) * a, (0.5 * t) * a, a]
                    })
                    .collect()
            })
            .collect();
        let inputs: Vec<GpuLayerInput<'_>> = modes
            .iter()
            .enumerate()
            .map(|(k, &m)| GpuLayerInput {
                pixels: &layer_bufs[k],
                mode: m,
                coverage: 0.75,
                brightness_contrast: (k == 5).then_some((0.08, 1.15)),
            })
            .collect();
        let out_stack = cpu.composite_stack_rgba32f(tile_px, &inputs).expect("cpu stack");

        let metas: Vec<GpuLayerMeta> = modes
            .iter()
            .map(|&m| GpuLayerMeta {
                mode: m,
                coverage: 0.75,
            })
            .collect();
        let mut vp = cpu
            .create_viewport_stack(2, &metas, &layer_bufs, 5)
            .expect("cpu viewport stack");
        cpu.render_viewport_frame(&mut vp, 0.08, 1.15);
        let out_vp = cpu.readback_viewport(&vp).expect("cpu viewport readback");

        for (i, (a, b)) in out_stack.iter().zip(out_vp.iter()).enumerate() {
            for ch in 0..4 {
                assert!(
                    (a[ch] - b[ch]).abs() < 1e-6,
                    "stack vs viewport mismatch at pixel {i} ch {ch}: {} vs {}",
                    a[ch],
                    b[ch]
                );
            }
        }
    }
}
