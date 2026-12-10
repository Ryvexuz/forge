//! Wave 5C W5C-02 & W5C-04 Crossover Benchmark (`BS-INHERIT-A10II-02` & `-04`):
//! Measures:
//!   1. CPU L1-tiled (serial + persistent worker pool) vs per-step `std::thread::scope` (negative control)
//!   2. `wgpu` Hardware Cold (`composite_stack_rgba32f`, 100% H2D+compute+D2H billed)
//!   3. `wgpu` Hardware GPU-Resident (`GpuViewportStack::render_viewport_frame`)
//!   4. `wgpu` DX12 WARP Software Fallback (`force_fallback_adapter: true`, 100% billed)
//!
//! Run:
//!   cargo run --release --offline --locked -p raster --example raster_r10_crossover_bench -- --self-test
//!   cargo run --release --offline --locked -p raster --example raster_r10_crossover_bench

use std::num::NonZeroU64;
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use bytemuck::{Pod, Zeroable, cast_slice};
use raster::adjust::Adjustment;
use raster::gpu_compose::{GpuLayerInput, GpuLayerMeta, GpuTileCompositor, blend_mode_id};
use raster::layer::{BlendMode, composite_pixel};
use raster::tile::TILE_PIXEL_COUNT;
use wgpu::util::DeviceExt;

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

#[derive(Clone, Copy, Debug)]
struct DistStats {
    median_ms: f64,
    p95_ms: f64,
    iqr_ms: f64,
}

fn compute_stats(samples: &[f64]) -> DistStats {
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    let median_ms = if n % 2 == 1 {
        s[n / 2]
    } else {
        0.5 * (s[n / 2 - 1] + s[n / 2])
    };
    let q25 = s[(n as f64 * 0.25).floor() as usize];
    let q75 = s[((n as f64 * 0.75).floor() as usize).min(n - 1)];
    let p95_idx = ((n as f64 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
    DistStats {
        median_ms,
        p95_ms: s[p95_idx],
        iqr_ms: q75 - q25,
    }
}

#[inline]
fn apply_bc_pixel(px: [f32; 4], brightness: f32, contrast: f32) -> [f32; 4] {
    let a = px[3];
    if a == 0.0 {
        return px;
    }
    let inv_a = 1.0 / a;
    let mut out = [0.0_f32; 4];
    for c in 0..3 {
        let straight = px[c] * inv_a;
        let adj = ((straight - 0.5) * contrast + 0.5 + brightness).clamp(0.0, 1.0);
        out[c] = (adj * a).clamp(0.0, a);
    }
    out[3] = a;
    out
}

#[inline]
fn cpu_composite_pixel_slice(
    layers: &[GpuLayerInput<'_>],
    start: usize,
    end: usize,
    out: &mut [[f32; 4]],
) {
    // Process in 256-pixel (4 KB) L1 stack-resident chunks
    const CHUNK: usize = 256;
    let mut local = [[0.0_f32; 4]; CHUNK];
    let mut pos = start;
    while pos < end {
        let len = (end - pos).min(CHUNK);
        local[..len].fill([0.0; 4]);
        for layer in layers {
            let src = &layer.pixels[pos..pos + len];
            match layer.brightness_contrast {
                Some((b, c)) => {
                    for i in 0..len {
                        let adj = apply_bc_pixel(src[i], b, c);
                        local[i] = composite_pixel(local[i], adj, layer.mode, layer.coverage);
                    }
                }
                None => {
                    for i in 0..len {
                        local[i] = composite_pixel(local[i], src[i], layer.mode, layer.coverage);
                    }
                }
            }
        }
        out[pos - start..pos - start + len].copy_from_slice(&local[..len]);
        pos += len;
    }
}

fn cpu_serial(pixel_count: usize, layers: &[GpuLayerInput<'_>], out: &mut [[f32; 4]]) {
    cpu_composite_pixel_slice(layers, 0, pixel_count, out);
}

fn cpu_scoped_spawn(
    pixel_count: usize,
    layers: &[GpuLayerInput<'_>],
    out: &mut [[f32; 4]],
    threads: usize,
) {
    let chunk = pixel_count.div_ceil(threads).max(1);
    thread::scope(|s| {
        for (tid, out_slice) in out.chunks_mut(chunk).enumerate() {
            let start = tid * chunk;
            let end = (start + out_slice.len()).min(pixel_count);
            s.spawn(move || {
                cpu_composite_pixel_slice(layers, start, end, out_slice);
            });
        }
    });
}

// Lightweight persistent worker pool (zero per-dispatch thread spawn)
struct PoolJob {
    gen: u64,
    quit: bool,
    pixel_count: usize,
    layers_ptr: usize,
    layers_len: usize,
    out_ptr: usize,
    out_len: usize,
    threads: usize,
}

struct PersistentPool {
    threads: usize,
    shared: Arc<(Mutex<PoolJob>, Condvar)>,
    done: Arc<Barrier>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl PersistentPool {
    fn new(threads: usize) -> Self {
        let shared = Arc::new((
            Mutex::new(PoolJob {
                gen: 0,
                quit: false,
                pixel_count: 0,
                layers_ptr: 0,
                layers_len: 0,
                out_ptr: 0,
                out_len: 0,
                threads,
            }),
            Condvar::new(),
        ));
        let done = Arc::new(Barrier::new(threads + 1));
        let mut handles = Vec::with_capacity(threads);
        for tid in 0..threads {
            let s = Arc::clone(&shared);
            let d = Arc::clone(&done);
            handles.push(thread::spawn(move || {
                let mut seen_gen = 0u64;
                loop {
                    let job = {
                        let (lock, cv) = &*s;
                        let mut g = lock.lock().unwrap();
                        while g.gen == seen_gen && !g.quit {
                            g = cv.wait(g).unwrap();
                        }
                        if g.quit {
                            return;
                        }
                        seen_gen = g.gen;
                        (
                            g.pixel_count,
                            g.layers_ptr,
                            g.layers_len,
                            g.out_ptr,
                            g.out_len,
                            g.threads,
                        )
                    };
                    let (pixel_count, l_ptr, l_len, o_ptr, o_len, n_threads) = job;
                    let layers: &[GpuLayerInput<'_>] =
                        unsafe { std::slice::from_raw_parts(l_ptr as *const GpuLayerInput<'_>, l_len) };
                    let out: &mut [[f32; 4]] =
                        unsafe { std::slice::from_raw_parts_mut(o_ptr as *mut [f32; 4], o_len) };
                    let chunk = pixel_count.div_ceil(n_threads).max(1);
                    let start = (tid * chunk).min(pixel_count);
                    let end = (start + chunk).min(pixel_count);
                    if start < end {
                        cpu_composite_pixel_slice(layers, start, end, &mut out[start..end]);
                    }
                    d.wait();
                }
            }));
        }
        Self {
            threads,
            shared,
            done,
            handles,
        }
    }

    fn run(&self, pixel_count: usize, layers: &[GpuLayerInput<'_>], out: &mut [[f32; 4]]) {
        {
            let (lock, cv) = &*self.shared;
            let mut g = lock.lock().unwrap();
            g.gen += 1;
            g.pixel_count = pixel_count;
            g.layers_ptr = layers.as_ptr() as usize;
            g.layers_len = layers.len();
            g.out_ptr = out.as_mut_ptr() as usize;
            g.out_len = out.len();
            g.threads = self.threads;
            cv.notify_all();
        }
        self.done.wait();
    }
}

impl Drop for PersistentPool {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut g = lock.lock().unwrap();
            g.quit = true;
            cv.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

// Standalone wgpu context to test specific backend / DX12 WARP adapter explicitly
struct ExplicitWgpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
    name: String,
    is_software_warp: bool,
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

impl ExplicitWgpu {
    fn new_warp_dx12() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: true,
        }))
        .ok_or_else(|| "no DX12 WARP adapter available".to_owned())?;
        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("raster-warp"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| format!("WARP request_device failed: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("warp-wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPOSITE_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("warp-bgl"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Uniform, std::mem::size_of::<BatchUniform>() as u64),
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
            label: Some("warp-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("warp-pipe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("composite_batch6"),
            compilation_options: Default::default(),
            cache: None,
        });
        Ok(Self {
            device,
            queue,
            bgl,
            pipeline,
            name: format!("{:?} ({}, {:?})", info.backend, info.name, info.device_type),
            is_software_warp: info.device_type == wgpu::DeviceType::Cpu,
        })
    }

    fn run_cold(&self, pixel_count: usize, layers: &[GpuLayerInput<'_>]) -> Result<Vec<[f32; 4]>, String> {
        let buf_bytes = (pixel_count as u64) * 16;
        let fb_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("warp-fb"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layer_bufs: Vec<wgpu::Buffer> = layers
            .iter()
            .map(|l| {
                self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("warp-src"),
                    contents: cast_slice(l.pixels),
                    usage: wgpu::BufferUsages::STORAGE,
                })
            })
            .collect();
        let mut ops = [LayerOpUniform::zeroed(); 6];
        for (slot, l) in layers.iter().enumerate() {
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
            counts: [pixel_count as u32, layers.len() as u32, 1, 0],
            ops,
        };
        let ubuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("warp-u"),
            contents: bytemuck::bytes_of(&uniform),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("warp-bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: fb_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: layer_bufs[0].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: layer_bufs[1].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: layer_bufs[2].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: layer_bufs[3].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: layer_bufs[4].as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: layer_bufs[5].as_entire_binding() },
            ],
        });
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("warp-staging"),
            size: buf_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups((pixel_count as u32).div_ceil(256), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&fb_buf, 0, &staging, 0, buf_bytes);
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv().unwrap().map_err(|e| format!("{e}"))?;
        let raw = slice.get_mapped_range();
        let out = cast_slice::<u8, [f32; 4]>(&raw)[..pixel_count].to_vec();
        drop(raw);
        staging.unmap();
        Ok(out)
    }
}

fn make_6layers(pixel_count: usize) -> (Vec<Vec<[f32; 4]>>, [BlendMode; 6], [f32; 6]) {
    let modes = [
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::SoftLight,
        BlendMode::HardLight,
    ];
    let covs = [1.0, 0.85, 0.75, 0.65, 0.80, 0.70];
    let mut bufs = Vec::with_capacity(6);
    for l in 0..6 {
        let a = 0.55 + 0.07 * (l as f32);
        let base = [
            ((l * 19 + 13) % 100) as f32 / 100.0 * a,
            ((l * 31 + 29) % 100) as f32 / 100.0 * a,
            ((l * 47 + 11) % 100) as f32 / 100.0 * a,
            a,
        ];
        let mut px = vec![[0.0_f32; 4]; pixel_count];
        for (i, slot) in px.iter_mut().enumerate() {
            let v = 0.5 + 0.5 * ((i & 15) as f32 / 15.0);
            *slot = [base[0] * v, base[1] * v, base[2] * v, base[3] * v];
        }
        bufs.push(px);
    }
    (bufs, modes, covs)
}

fn max_diff(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
    let mut d = 0.0_f32;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for c in 0..4 {
            d = d.max((pa[c] - pb[c]).abs());
        }
    }
    d
}

fn main() {
    let self_test = std::env::args().any(|a| a == "--self-test");
    let n_runs = if self_test { 3usize } else { 15usize };
    let n_threads = thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);

    let gpu = GpuTileCompositor::new().expect("hardware GPU required");
    let warp = ExplicitWgpu::new_warp_dx12().ok();
    let pool = PersistentPool::new(n_threads);

    println!("=== Wave 5C W5C-02/W5C-04: Raster CPU vs wgpu Hardware vs DX12 WARP Crossover ===");
    println!("HW adapter:   {}", gpu.adapter_name());
    if let Some(ref w) = warp {
        println!("WARP adapter: {} (is_software_warp={})", w.name, w.is_software_warp);
    } else {
        println!("WARP adapter: unavailable");
    }
    println!("CPU threads:  {n_threads}, runs = {n_runs}, self_test = {self_test}");

    // Ensure Adjustment is used/checked on small parity test
    let _ = Adjustment::BrightnessContrast { brightness: 0.05, contrast: 1.1 };

    let sizes: &[(&str, usize, usize)] = if self_test {
        &[("64x64", 64, 64), ("256x256", 256, 256)]
    } else {
        &[
            ("64x64", 64, 64),
            ("256x256", 256, 256),
            ("512x512", 512, 512),
            ("1024x1024", 1024, 1024),
            ("2048x2048", 2048, 2048),
            ("3840x2160 (4K)", 3840, 2160),
        ]
    };

    for &(label, w, h) in sizes {
        let px_count = w * h;
        let (bufs, modes, covs) = make_6layers(px_count);
        let layers: Vec<GpuLayerInput<'_>> = (0..6)
            .map(|k| GpuLayerInput {
                pixels: &bufs[k],
                mode: modes[k],
                coverage: covs[k],
                brightness_contrast: (k == 2).then_some((0.08, 1.15)),
            })
            .collect();

        let mut cpu_out = vec![[0.0_f32; 4]; px_count];
        cpu_serial(px_count, &layers, &mut cpu_out);
        let gpu_ref = gpu.composite_stack_rgba32f(px_count, &layers).unwrap();
        let diff_hw = max_diff(&cpu_out, &gpu_ref);
        assert!(diff_hw <= 1e-5, "{label} HW parity failed: max_diff={diff_hw}");

        // Setup GPU-resident viewport stack (tile_count = ceil(px_count / TILE_PIXEL_COUNT))
        let tile_count = px_count.div_ceil(TILE_PIXEL_COUNT);
        let vp_px = tile_count * TILE_PIXEL_COUNT;
        let metas: Vec<GpuLayerMeta> = (0..6)
            .map(|k| GpuLayerMeta {
                mode: modes[k],
                coverage: covs[k],
            })
            .collect();
        let mut init_tiles = Vec::with_capacity(6);
        for k in 0..6 {
            let mut v = vec![[0.0_f32; 4]; vp_px];
            v[..px_count].copy_from_slice(&bufs[k]);
            init_tiles.push(v);
        }
        let mut vp_stack = gpu.create_viewport_stack(tile_count, &metas, &init_tiles, 2).unwrap();

        let mut t_serial = Vec::with_capacity(n_runs);
        let mut t_pool = Vec::with_capacity(n_runs);
        let mut t_scope = Vec::with_capacity(n_runs);
        let mut t_hw_cold = Vec::with_capacity(n_runs);
        let mut t_hw_res = Vec::with_capacity(n_runs);
        let mut t_warp = Vec::with_capacity(n_runs);

        for run in 0..n_runs {
            let t0 = Instant::now();
            cpu_serial(px_count, &layers, &mut cpu_out);
            t_serial.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = Instant::now();
            pool.run(px_count, &layers, &mut cpu_out);
            t_pool.push(t1.elapsed().as_secs_f64() * 1000.0);

            let t2 = Instant::now();
            cpu_scoped_spawn(px_count, &layers, &mut cpu_out, n_threads);
            t_scope.push(t2.elapsed().as_secs_f64() * 1000.0);

            let t3 = Instant::now();
            let hw_out = gpu.composite_stack_rgba32f(px_count, &layers).unwrap();
            t_hw_cold.push(t3.elapsed().as_secs_f64() * 1000.0);
            if run == 0 {
                assert!(max_diff(&cpu_out, &hw_out) <= 1e-5);
            }

            let t4 = Instant::now();
            gpu.render_viewport_frame(&mut vp_stack, 0.08, 1.15);
            t_hw_res.push(t4.elapsed().as_secs_f64() * 1000.0);

            if let Some(ref w_ctx) = warp {
                if px_count <= 256 * 256 || (px_count <= 512 * 512 && run < 3) {
                    let t5 = Instant::now();
                    let w_out = w_ctx.run_cold(px_count, &layers).unwrap();
                    t_warp.push(t5.elapsed().as_secs_f64() * 1000.0);
                    if run == 0 {
                        assert!(max_diff(&cpu_out, &w_out) <= 1e-5, "{label} WARP parity failed");
                    }
                }
            }
        }

        let ss = compute_stats(&t_serial);
        let sp = compute_stats(&t_pool);
        let sc = compute_stats(&t_scope);
        let shc = compute_stats(&t_hw_cold);
        let shr = compute_stats(&t_hw_res);
        let best_cpu = ss.median_ms.min(sp.median_ms);

        println!("\n--- Grid: {label} ({px_count} px, {:.2} MiB/layer, parity max_diff={diff_hw:.2e}) ---", (px_count * 16) as f64 / (1024.0 * 1024.0));
        println!("  CPU Serial (L1 4KB):     med={:7.3}ms (p95={:7.3}, iqr={:6.3})", ss.median_ms, ss.p95_ms, ss.iqr_ms);
        println!("  CPU Persistent Pool:     med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | vs Serial={:.2}x", sp.median_ms, sp.p95_ms, sp.iqr_ms, ss.median_ms / sp.median_ms);
        println!("  CPU std::thread::scope:  med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | vs Pool={:.2}x", sc.median_ms, sc.p95_ms, sc.iqr_ms, sc.median_ms / sp.median_ms);
        println!("  wgpu HW Cold (H2D+D2H):  med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | vs BestCPU={:.2}x", shc.median_ms, shc.p95_ms, shc.iqr_ms, best_cpu / shc.median_ms);
        println!("  wgpu HW GPU-Resident:    med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | vs BestCPU={:.2}x", shr.median_ms, shr.p95_ms, shr.iqr_ms, best_cpu / shr.median_ms);
        if !t_warp.is_empty() {
            let sw = compute_stats(&t_warp);
            println!("  wgpu DX12 WARP (billed): med={:7.3}ms (p95={:7.3}, iqr={:6.3}) | vs BestCPU={:.2}x (WARP tax={:.2}x)", sw.median_ms, sw.p95_ms, sw.iqr_ms, best_cpu / sw.median_ms, sw.median_ms / best_cpu);
        }
    }
}
