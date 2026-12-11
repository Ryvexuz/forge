//! Reusable GPU NeDO compute kernel (`wgpu 24.0.5`) with automatic tier selection:
//! `F16Subgroup` (`B=32`, `Features::SUBGROUP` + software `pack2x16float`) and
//! `PortableF32` (`B=1` vertex per 128-thread workgroup, WebGPU baseline).

use std::sync::Arc;

use bytemuck::{Pod, Zeroable, cast_slice};
use numerics::nedo::{
    GradSanitizePolicy, MIN_LOG_SCALE, MeshGraphCsr, NEDO_WIDTH, NedoConfig, NedoWeights,
};
use wgpu::util::DeviceExt;

use crate::{
    AdapterSummary, BackendKind, GpuError, WARP_EXEC_LOCK, WGPU_INIT_LOCK, backend_from_wgpu,
    ray_query::select_rt_adapter, shared_wgpu_instance,
};

pub const NEDO_NET_F16_WGSL: &str = include_str!("../shaders/nedo_net_f16.wgsl");
pub const NEDO_NET_F32_WGSL: &str = include_str!("../shaders/nedo_net_f32.wgsl");
pub const NEDO_REDUCE_F32_WGSL: &str = include_str!("../shaders/nedo_reduce_f32.wgsl");

const NEDO_APPLY_RAW_WGSL: &str = r#"
struct ApplyParams {
    n_verts: u32,
    max_log_scale: f32,
    _p0: u32,
    _p1: u32,
}
@group(0) @binding(0) var<uniform> ap: ApplyParams;
@group(0) @binding(1) var<storage, read_write> vecs: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> nedo_meta: array<f32>;

@compute @workgroup_size(64)
fn apply_raw_step(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let i = gid.x + gid.y * nwg.x * 64u;
    let n = ap.n_verts;
    if (i >= n) { return; }
    let raw = vecs[n + i];
    let is_free = raw.w > 0.5;
    if (!is_free) {
        vecs[2u * n + i] = vec4<f32>(0.0);
        vecs[3u * n + i] = vec4<f32>(0.0);
        return;
    }
    let ls = clamp(
        vec3<f32>(nedo_meta[192u], nedo_meta[193u], nedo_meta[194u]),
        vec3<f32>(-20.0),
        vec3<f32>(ap.max_log_scale),
    );
    let upd = exp(ls) * vecs[4u * n + i].xyz;
    vecs[2u * n + i] = raw;
    vecs[3u * n + i] = vec4<f32>(upd, 0.0);
}
"#;

const NEDO_POOL_BUCKETS: u32 = 16;
const META_F32_LEN: usize = 196;
const META_LOG_SCALE_OFF: usize = 192;

/// Compute tier selection for `GpuNedoKernel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NedoComputeTier {
    /// Automatically choose `F16Subgroup` when hardware `Features::SUBGROUP` (non-CPU) is supported,
    /// falling back to `PortableF32` everywhere else (including DX12 WARP).
    Auto,
    /// Packed `f16` (via `pack2x16float` + `Features::SUBGROUP`) with `B = 32` vertices per workgroup.
    F16Subgroup,
    /// Portable `f32` fallback with `B = 1` vertex per 128-thread workgroup (zero optional features).
    PortableF32,
}

impl NedoComputeTier {
    #[must_use]
    pub const fn tile_verts(self) -> u32 {
        match self {
            Self::Auto | Self::PortableF32 => 1,
            Self::F16Subgroup => 32,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::F16Subgroup => "f16+subgroup",
            Self::PortableF32 => "portable-f32",
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct NedoParamsGpu {
    n_verts: u32,
    n_parts: u32,
    v_off_f16: u32,
    graph_nbr_off: u32,
    pool_scale: f32,
    initial_log_scale: f32,
    max_log_scale: f32,
    _pad: u32,
    width: u32,
    dispatch_x: u32,
    _r1: u32,
    _r2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct ApplyParamsGpu {
    n_verts: u32,
    max_log_scale: f32,
    _p0: u32,
    _p1: u32,
}

/// Output of a single GPU NeDO forward step.
#[derive(Debug, Clone)]
pub struct NedoGpuStepOutput {
    pub log_scale: [f32; 3],
    pub directions: Vec<[f32; 3]>,
    pub updates: Vec<[f32; 3]>,
}

/// Shared `wgpu` device + queue + resolved NeDO compute tier.
pub struct NedoGpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub adapter_info: AdapterSummary,
    pub tier: NedoComputeTier,
    pub limits: wgpu::Limits,
    pub features: wgpu::Features,
}

impl Drop for NedoGpuContext {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    }
}

impl NedoGpuContext {
    /// Creates a headless `wgpu 24.0.5` device honoring `WGPU_BACKEND` and `WGPU_ADAPTER_NAME`
    /// and resolving `tier_pref` cleanly (`Auto` -> `F16Subgroup` if supported, else `PortableF32`).
    pub fn new(tier_pref: NedoComputeTier) -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env_backends = wgpu::Backends::from_env();
        let backends =
            env_backends.unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL);
        let instance = shared_wgpu_instance(backends);
        let fallback_err = if env_backends == Some(wgpu::Backends::DX12) {
            BackendKind::Dx12
        } else {
            BackendKind::Vulkan
        };
        let adapter = select_rt_adapter(&instance, env_backends, backends)
            .ok_or(GpuError::NoAdapter(fallback_err))?;

        let raw_info = adapter.get_info();
        let backend = backend_from_wgpu(raw_info.backend).unwrap_or(fallback_err);
        let adapter_info = AdapterSummary {
            backend,
            name: raw_info.name.clone(),
            device_type: format!("{:?}", raw_info.device_type),
            vendor: raw_info.vendor,
            device: raw_info.device,
            driver: raw_info.driver.clone(),
        };

        let avail = adapter.features();
        let adapter_limits = adapter.limits();
        let supports_f16_sg = avail.contains(wgpu::Features::SUBGROUP)
            && raw_info.device_type != wgpu::DeviceType::Cpu;

        let resolved_tier = match tier_pref {
            NedoComputeTier::Auto => {
                if supports_f16_sg {
                    NedoComputeTier::F16Subgroup
                } else {
                    NedoComputeTier::PortableF32
                }
            }
            NedoComputeTier::F16Subgroup => {
                if !avail.contains(wgpu::Features::SUBGROUP)
                    || raw_info.device_type == wgpu::DeviceType::Cpu
                {
                    return Err(GpuError::RequestDevice(format!(
                        "adapter '{}' ({backend}) lacks hardware SUBGROUP for F16Subgroup tier",
                        raw_info.name
                    )));
                }
                NedoComputeTier::F16Subgroup
            }
            NedoComputeTier::PortableF32 => NedoComputeTier::PortableF32,
        };

        let mut req_features = wgpu::Features::empty();
        if resolved_tier == NedoComputeTier::F16Subgroup {
            req_features |= wgpu::Features::SUBGROUP;
        }
        if avail.contains(wgpu::Features::TIMESTAMP_QUERY) {
            req_features |= wgpu::Features::TIMESTAMP_QUERY;
        }

        let mut req_limits = wgpu::Limits::default();
        req_limits.max_compute_workgroup_storage_size = adapter_limits
            .max_compute_workgroup_storage_size
            .min(65_536)
            .max(16_384);
        req_limits.max_storage_buffer_binding_size = adapter_limits
            .max_storage_buffer_binding_size
            .min(512 * 1024 * 1024);
        req_limits.max_buffer_size = adapter_limits.max_buffer_size.min(1024 * 1024 * 1024);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("broadsword-nedo-gpu"),
                required_features: req_features,
                required_limits: req_limits.clone(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuError::RequestDevice(format!("{} ({backend}): {e}", raw_info.name)))?;

        Ok(Self {
            device,
            queue,
            adapter_info,
            tier: resolved_tier,
            limits: req_limits,
            features: req_features,
        })
    }

    #[must_use]
    pub fn is_warp(&self) -> bool {
        self.adapter_info.device_type == "Cpu"
            || self.adapter_info.name.to_ascii_lowercase().contains("basic render")
    }

    /// Reads back a `Pod` slice synchronously from a GPU storage buffer.
    pub fn read_pod<T: Pod>(&self, buf: &wgpu::Buffer) -> Result<Vec<T>, GpuError> {
        let size = buf.size();
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nedo-readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nedo-readback-enc"),
        });
        enc.copy_buffer_to_buffer(buf, 0, &staging, 0, size);
        let _warp = if self.is_warp() {
            Some(WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        self.queue.submit(Some(enc.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| GpuError::BufferMap(e.to_string()))?
            .map_err(|e| GpuError::BufferMap(e.to_string()))?;

        let data = slice.get_mapped_range();
        let out: Vec<T> = cast_slice(&data).to_vec();
        drop(data);
        staging.unmap();
        Ok(out)
    }

    /// Blocks until all submitted GPU work completes.
    pub fn sync(&self) {
        let _warp = if self.is_warp() {
            Some(WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        self.device.poll(wgpu::Maintain::Wait);
    }
}

#[must_use]
pub fn dispatch_2d(n_groups: u32) -> (u32, u32) {
    const MAX: u32 = 65_535;
    if n_groups <= MAX {
        (n_groups.max(1), 1)
    } else {
        (MAX, n_groups.div_ceil(MAX))
    }
}

/// Domain-agnostic GPU NeDO network evaluator (`wgpu 24.0.5`).
///
/// Allocates and owns the GNN weight, graph CSR, hidden activation, metadata, pool, and
/// `vecs` (`6 * N vec4<f32>`) buffers. Can either execute standalone `step(&grads, &pinned)`
/// calls or be embedded inside a Layer 2 solver's compute pass via `encode_network_pass`.
pub struct GpuNedoKernel {
    pub ctx: Arc<NedoGpuContext>,
    pub config: NedoConfig,
    pub n_verts: u32,
    pub n_parts: u32,
    pub tile_verts: u32,
    pub vecs_buf: wgpu::Buffer,
    pub meta_buf: wgpu::Buffer,
    pub graph_buf: wgpu::Buffer,
    _pool_buf: wgpu::Buffer,
    _w_mat_buf: wgpu::Buffer,
    _w_vec_buf: wgpu::Buffer,
    _hv_buf: wgpu::Buffer,
    _params_buf: wgpu::Buffer,
    _oct_param_bufs: Vec<wgpu::Buffer>,
    bg_net: wgpu::BindGroup,
    bg_net_octs: Vec<wgpu::BindGroup>,
    pl_reduce: wgpu::ComputePipeline,
    pl_encode: wgpu::ComputePipeline,
    pl_update_stages: Vec<wgpu::ComputePipeline>,
    pl_scale: wgpu::ComputePipeline,
    _apply_params_buf: wgpu::Buffer,
    bg_apply: wgpu::BindGroup,
    pl_apply_raw: wgpu::ComputePipeline,
}

impl GpuNedoKernel {
    /// Builds a `GpuNedoKernel` for `graph`, uploading validated `weights` and compiling ONLY the
    /// shader matching `ctx.tier` (`nedo_net_f16.wgsl` for `F16Subgroup`, `nedo_net_f32.wgsl` for `PortableF32`).
    pub fn new(
        ctx: Arc<NedoGpuContext>,
        graph: &MeshGraphCsr,
        weights: &NedoWeights,
        config: NedoConfig,
    ) -> Result<Self, GpuError> {
        let n = graph.n_verts as u32;
        let n_safe = n.max(1);
        let n_even = (n_safe + 1) & !1;
        let use_f16 = ctx.tier == NedoComputeTier::F16Subgroup;
        let tile_verts = if use_f16 { 32 } else { 1 };
        let n_parts = n_safe.div_ceil(64).clamp(1, 64);

        let n_wg = n_safe.div_ceil(tile_verts);
        let max_wg_per_bucket = n_wg.div_ceil(NEDO_POOL_BUCKETS).max(1) as f32;
        let max_sum_per_wg = if use_f16 { 512.0 } else { 256.0 };
        let pool_scale = (1.0e9 / (max_wg_per_bucket * max_sum_per_wg)).clamp(16.0, 65_536.0);

        let (graph_words, graph_nbr_off) = graph.pack_u32_words();
        let init_ls = config.initial_scale.max(1.0e-9).ln().max(MIN_LOG_SCALE);
        let (dispatch_x, _) = dispatch_2d(n_safe.div_ceil(tile_verts));
        let params = NedoParamsGpu {
            n_verts: n,
            n_parts,
            v_off_f16: if use_f16 {
                (n_even / 2).saturating_mul(NEDO_WIDTH as u32)
            } else {
                n_safe.saturating_mul(NEDO_WIDTH as u32)
            },
            graph_nbr_off,
            pool_scale,
            initial_log_scale: init_ls,
            max_log_scale: config.max_log_scale,
            _pad: 0,
            width: NEDO_WIDTH as u32,
            dispatch_x,
            _r1: 0,
            _r2: 0,
        };

        let dev = &ctx.device;
        let mk_storage = |label: &str, bytes: &[u8]| {
            dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
            })
        };
        let mk_uniform = |label: &str, bytes: &[u8]| {
            dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            })
        };
        let mk_zero = |label: &str, size: u64| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(16),
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };

        let params_buf = mk_uniform("nedo-params", bytemuck::bytes_of(&params));
        let w_mat_buf = if use_f16 {
            mk_storage("nedo-w-f16", &weights.matrices_f16_bytes)
        } else {
            mk_storage("nedo-w-f32", cast_slice(&weights.matrices_f32))
        };
        let w_vec_buf = mk_storage("nedo-w-vec", cast_slice(&weights.vecs_f32));
        let graph_buf = mk_storage("nedo-graph", cast_slice(&graph_words));
        let vecs_buf = mk_zero("nedo-vecs", n_safe as u64 * 6 * 16);
        let hv_buf = if use_f16 {
            mk_zero("nedo-hv", n_even as u64 * NEDO_WIDTH as u64 * 2 * 2)
        } else {
            mk_zero("nedo-hv", n_safe as u64 * NEDO_WIDTH as u64 * 3 * 4)
        };

        let mut meta_init = vec![0.0_f32; META_F32_LEN];
        meta_init[META_LOG_SCALE_OFF..META_LOG_SCALE_OFF + 3].fill(init_ls);
        let meta_buf = mk_storage("nedo-meta", cast_slice(&meta_init));
        let pool_buf = mk_zero("nedo-pool", (NEDO_POOL_BUCKETS * NEDO_WIDTH as u32) as u64 * 4);

        dev.push_error_scope(wgpu::ErrorFilter::Validation);
        let net_mod = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(if use_f16 { "nedo_net_f16.wgsl" } else { "nedo_net_f32.wgsl" }),
            source: wgpu::ShaderSource::Wgsl(
                if use_f16 {
                    NEDO_NET_F16_WGSL
                } else {
                    NEDO_NET_F32_WGSL
                }
                .into(),
            ),
        });
        let reduce_mod = if use_f16 {
            None
        } else {
            Some(dev.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("nedo_reduce_f32.wgsl"),
                source: wgpu::ShaderSource::Wgsl(NEDO_REDUCE_F32_WGSL.into()),
            }))
        };
        let apply_mod = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nedo_apply_raw.wgsl"),
            source: wgpu::ShaderSource::Wgsl(NEDO_APPLY_RAW_WGSL.into()),
        });

        let u_ent = |b: u32| wgpu::BindGroupLayoutEntry {
            binding: b,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let ro_ent = |b: u32| wgpu::BindGroupLayoutEntry {
            binding: b,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let rw_ent = |b: u32| wgpu::BindGroupLayoutEntry {
            binding: b,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };

        let bgl_net = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl-nedo-net"),
            entries: &[
                u_ent(0),
                ro_ent(1),
                ro_ent(2),
                ro_ent(3),
                rw_ent(4),
                rw_ent(5),
                rw_ent(6),
                rw_ent(7),
            ],
        });
        let pl_lay_net = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pl-nedo-net"),
            bind_group_layouts: &[&bgl_net],
            push_constant_ranges: &[],
        });

        let mk_bg = |label: &str, pbuf: &wgpu::Buffer| {
            dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &bgl_net,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: pbuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: w_mat_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: w_vec_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: graph_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: vecs_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: hv_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: meta_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 7, resource: pool_buf.as_entire_binding() },
                ],
            })
        };

        let bg_net = mk_bg("bg-nedo-net", &params_buf);
        let mut oct_param_bufs = Vec::with_capacity(8);
        let mut bg_net_octs = Vec::with_capacity(8);
        for oct in 1..=8u32 {
            let mut np = params;
            np._pad = oct;
            let buf = mk_uniform("nedo-params-oct", bytemuck::bytes_of(&np));
            let bg = mk_bg("bg-nedo-net-oct", &buf);
            oct_param_bufs.push(buf);
            bg_net_octs.push(bg);
        }

        let mk_pl = |label: &str, pl: &wgpu::PipelineLayout, m: &wgpu::ShaderModule, entry: &str| {
            dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(pl),
                module: m,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let pl_reduce = mk_pl(
            "nedo_reduce",
            &pl_lay_net,
            reduce_mod.as_ref().unwrap_or(&net_mod),
            "nedo_reduce",
        );
        let pl_encode = mk_pl("nedo_encode", &pl_lay_net, &net_mod, "nedo_encode");
        let pl_update_stages = if use_f16 {
            vec![mk_pl("nedo_update", &pl_lay_net, &net_mod, "nedo_update")]
        } else {
            vec![
                mk_pl("nedo_update_graph", &pl_lay_net, &net_mod, "nedo_update_graph"),
                mk_pl("nedo_update_mlp", &pl_lay_net, &net_mod, "nedo_update_mlp"),
                mk_pl("nedo_update_head", &pl_lay_net, &net_mod, "nedo_update_head"),
            ]
        };
        let pl_scale = mk_pl("nedo_scale_step", &pl_lay_net, &net_mod, "nedo_scale_step");

        let apply_params = ApplyParamsGpu {
            n_verts: n,
            max_log_scale: config.max_log_scale,
            _p0: 0,
            _p1: 0,
        };
        let apply_params_buf = mk_uniform("nedo-apply-params", bytemuck::bytes_of(&apply_params));
        let bgl_apply = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bgl-nedo-apply"),
            entries: &[u_ent(0), rw_ent(1), ro_ent(2)],
        });
        let pl_lay_apply = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pl-nedo-apply"),
            bind_group_layouts: &[&bgl_apply],
            push_constant_ranges: &[],
        });
        let bg_apply = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg-nedo-apply"),
            layout: &bgl_apply,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: apply_params_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: vecs_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: meta_buf.as_entire_binding() },
            ],
        });
        let pl_apply_raw = mk_pl("apply_raw_step", &pl_lay_apply, &apply_mod, "apply_raw_step");

        if let Some(err) = pollster::block_on(dev.pop_error_scope()) {
            return Err(GpuError::InvalidInput(format!(
                "NeDO WGSL validation/pipeline failed ({}): {err}",
                ctx.tier.as_str()
            )));
        }

        Ok(Self {
            ctx,
            config,
            n_verts: n,
            n_parts,
            tile_verts,
            vecs_buf,
            meta_buf,
            graph_buf,
            _w_mat_buf: w_mat_buf,
            _w_vec_buf: w_vec_buf,
            _hv_buf: hv_buf,
            _pool_buf: pool_buf,
            _params_buf: params_buf,
            _oct_param_bufs: oct_param_bufs,
            bg_net,
            bg_net_octs,
            pl_reduce,
            pl_encode,
            pl_update_stages,
            pl_scale,
            _apply_params_buf: apply_params_buf,
            bg_apply,
            pl_apply_raw,
        })
    }

    /// Resets GPU NeDO optimization history (`last_grad = 0`, `last_update = 0`, `log_scale = ln(initial_scale)`).
    pub fn reset_history(&self, initial_scale: f32) {
        let n = self.n_verts as usize;
        let zeros = vec![[0.0_f32; 4]; 2 * n];
        self.ctx.queue.write_buffer(
            &self.vecs_buf,
            (2 * n * 16) as u64,
            cast_slice(&zeros),
        );
        let ls = initial_scale.max(1.0e-9).ln().max(MIN_LOG_SCALE);
        let ls_arr = [ls, ls, ls, 0.0_f32];
        self.ctx.queue.write_buffer(
            &self.meta_buf,
            (META_LOG_SCALE_OFF * 4) as u64,
            cast_slice(&ls_arr),
        );
    }

    /// Records `nedo_reduce -> nedo_encode -> nedo_update -> nedo_scale_step` into an active compute pass.
    ///
    /// Expects `vecs[0..N]` populated with `(gx, gy, gz, is_free)` (`1.0` for free, `0.0` for pinned).
    /// Outputs `direction` in `vecs[4*N..5*N]` and updates `meta[192..195]` (`log_scale`).
    pub fn encode_network_pass(&self, pass: &mut wgpu::ComputePass<'_>) {
        let (tx, ty) = dispatch_2d(self.n_verts.div_ceil(self.tile_verts));
        pass.set_bind_group(0, &self.bg_net, &[]);
        pass.set_pipeline(&self.pl_reduce);
        pass.dispatch_workgroups(self.n_parts, 1, 1);

        if self.config.reflection_equivariance {
            for bg_oct in &self.bg_net_octs {
                pass.set_bind_group(0, bg_oct, &[]);
                pass.set_pipeline(&self.pl_encode);
                pass.dispatch_workgroups(tx, ty, 1);
                for pl_upd in &self.pl_update_stages {
                    pass.set_pipeline(pl_upd);
                    pass.dispatch_workgroups(tx, ty, 1);
                }
                pass.set_pipeline(&self.pl_scale);
                pass.dispatch_workgroups(1, 1, 1);
            }
        } else {
            pass.set_bind_group(0, &self.bg_net, &[]);
            pass.set_pipeline(&self.pl_encode);
            pass.dispatch_workgroups(tx, ty, 1);
            for pl_upd in &self.pl_update_stages {
                pass.set_pipeline(pl_upd);
                pass.dispatch_workgroups(tx, ty, 1);
            }
            pass.set_pipeline(&self.pl_scale);
            pass.dispatch_workgroups(1, 1, 1);
        }
    }

    /// Runs one standalone GPU NeDO step (`reduce -> encode -> update -> scale -> apply_raw_step`),
    /// returning `(log_scale, directions, updates)` and advancing GPU history buffers.
    pub fn step(
        &self,
        grads: &[[f32; 3]],
        pinned: &[bool],
    ) -> Result<NedoGpuStepOutput, GpuError> {
        let n = self.n_verts as usize;
        if grads.len() != n || pinned.len() != n {
            return Err(GpuError::InvalidInput(format!(
                "grads/pinned length mismatch: expected {n}, got grads={}, pinned={}",
                grads.len(),
                pinned.len()
            )));
        }
        let mut g4 = Vec::with_capacity(n);
        for i in 0..n {
            let mut g = grads[i];
            if pinned[i] {
                g = [0.0; 3];
            } else {
                for c in 0..3 {
                    if !g[c].is_finite() {
                        match self.config.grad_policy {
                            GradSanitizePolicy::RejectNonFinite => {
                                return Err(GpuError::InvalidInput(format!(
                                    "non-finite gradient at vertex {i}"
                                )));
                            }
                            GradSanitizePolicy::ZeroNonFinite => {
                                g[c] = 0.0;
                            }
                        }
                    } else {
                        g[c] = g[c].clamp(-1.0e18, 1.0e18);
                    }
                }
            }
            let free = if pinned[i] { 0.0_f32 } else { 1.0_f32 };
            g4.push([g[0], g[1], g[2], free]);
        }
        self.ctx
            .queue
            .write_buffer(&self.vecs_buf, 0, cast_slice(&g4));

        let mut enc = self.ctx.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            self.encode_network_pass(&mut pass);
            let (vx, vy) = dispatch_2d(self.n_verts.div_ceil(64));
            pass.set_bind_group(0, &self.bg_apply, &[]);
            pass.set_pipeline(&self.pl_apply_raw);
            pass.dispatch_workgroups(vx, vy, 1);
        }
        {
            let _warp = if self.ctx.is_warp() {
                Some(WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
            } else {
                None
            };
            self.ctx.queue.submit(Some(enc.finish()));
        }

        let meta: Vec<f32> = self.ctx.read_pod(&self.meta_buf)?;
        let vecs: Vec<[f32; 4]> = self.ctx.read_pod(&self.vecs_buf)?;
        let log_scale = [
            meta[META_LOG_SCALE_OFF],
            meta[META_LOG_SCALE_OFF + 1],
            meta[META_LOG_SCALE_OFF + 2],
        ];
        let directions: Vec<[f32; 3]> = (0..n)
            .map(|i| {
                let d = vecs[4 * n + i];
                [d[0], d[1], d[2]]
            })
            .collect();
        let updates: Vec<[f32; 3]> = (0..n)
            .map(|i| {
                let u = vecs[3 * n + i];
                [u[0], u[1], u[2]]
            })
            .collect();

        Ok(NedoGpuStepOutput {
            log_scale,
            directions,
            updates,
        })
    }
}
