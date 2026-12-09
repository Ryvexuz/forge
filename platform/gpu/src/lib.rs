//! GPU compute and render abstraction backed by `wgpu` (Vulkan & DX12),
//! paired with deterministic CPU references for cross-backend parity checks.

pub mod compute_rt;
pub mod presenter;
pub mod ray_query;
pub mod reference;
pub mod rt_types;
pub mod visbuffer;

pub use compute_rt::{COMPUTE_RT_WGSL, GpuPathTracer, HW_RAY_QUERY_WGSL};
pub use presenter::SurfacePresenter;
pub use ray_query::{RAY_QUERY_BVH_WGSL, RAY_QUERY_HW_WGSL, RayQueryService};
pub use rt_types::{
    AccelBuildStats, GpuAddressMode, GpuTextureAtlas, GpuTextureDesc, GpuTextureFilter,
    GpuTextureFormat, RayTracingBackend,
};

use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

pub(crate) static WGPU_INIT_LOCK: Mutex<()> = Mutex::new(());

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::reference::{TriVertex, fnv1a64};

/// Supported `wgpu` hardware backends requested explicitly by parity tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendKind {
    Vulkan,
    Dx12,
    Gl,
}

impl BackendKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vulkan => "vulkan",
            Self::Dx12 => "dx12",
            Self::Gl => "gl",
        }
    }

    #[must_use]
    pub const fn to_wgpu(self) -> wgpu::Backends {
        match self {
            Self::Vulkan => wgpu::Backends::VULKAN,
            Self::Dx12 => wgpu::Backends::DX12,
            Self::Gl => wgpu::Backends::GL,
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackendKind {
    type Err = GpuError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "vulkan" | "vk" => Ok(Self::Vulkan),
            "dx12" | "d3d12" => Ok(Self::Dx12),
            "gl" | "opengl" | "gles" => Ok(Self::Gl),
            other => Err(GpuError::UnknownBackend(other.to_owned())),
        }
    }
}

/// Summary of an enumerated hardware or software adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterSummary {
    pub backend: BackendKind,
    pub name: String,
    pub device_type: String,
    pub vendor: u32,
    pub device: u32,
    pub driver: String,
}

/// Errors returned by backend discovery, device setup, or GPU execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuError {
    UnknownBackend(String),
    NoAdapter(BackendKind),
    RequestDevice(String),
    BufferMap(String),
    InvalidInput(String),
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBackend(s) => write!(f, "unknown backend: '{s}' (expected vulkan|dx12|gl)"),
            Self::NoAdapter(b) => write!(f, "no wgpu adapter available for backend {b}"),
            Self::RequestDevice(msg) => write!(f, "request_device failed: {msg}"),
            Self::BufferMap(msg) => write!(f, "buffer map failed: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid GPU input: {msg}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// Embedded WGSL shader sources compiled via `wgpu`/`naga`.
pub const PREFIX_SUM_WGSL: &str = include_str!("../shaders/prefix_sum.wgsl");
pub const MATMUL_WGSL: &str = include_str!("../shaders/matmul.wgsl");
pub const TRIANGLES_WGSL: &str = include_str!("../shaders/triangles.wgsl");
pub const VISBUFFER_WGSL: &str = include_str!("../shaders/visbuffer.wgsl");
pub const CULL_HIZ_WGSL: &str = include_str!("../shaders/cull_hiz.wgsl");
pub const DAG_CUT_WGSL: &str = include_str!("../shaders/dag_cut.wgsl");
pub const DAG_COMPACT_WGSL: &str = include_str!("../shaders/dag_compact.wgsl");
pub const SURFACE_BLIT_WGSL: &str = include_str!("../shaders/surface_blit.wgsl");

/// Returns deterministic 64-bit FNV-1a hashes of the core 4 embedded WGSL shader sources.
#[must_use]
pub fn shader_hashes() -> [(&'static str, u64); 4] {
    [
        ("prefix_sum.wgsl", fnv1a64(PREFIX_SUM_WGSL.as_bytes())),
        ("matmul.wgsl", fnv1a64(MATMUL_WGSL.as_bytes())),
        ("triangles.wgsl", fnv1a64(TRIANGLES_WGSL.as_bytes())),
        ("visbuffer.wgsl", fnv1a64(VISBUFFER_WGSL.as_bytes())),
    ]
}

/// Returns the deterministic 64-bit FNV-1a hash of `compute_rt.wgsl`.
#[must_use]
pub fn compute_rt_shader_hash() -> u64 {
    fnv1a64(COMPUTE_RT_WGSL.as_bytes())
}

/// Returns deterministic 64-bit FNV-1a hashes of all 7 embedded WGSL shader sources.
#[must_use]
pub fn all_shader_hashes() -> [(&'static str, u64); 7] {
    [
        ("prefix_sum.wgsl", fnv1a64(PREFIX_SUM_WGSL.as_bytes())),
        ("matmul.wgsl", fnv1a64(MATMUL_WGSL.as_bytes())),
        ("triangles.wgsl", fnv1a64(TRIANGLES_WGSL.as_bytes())),
        ("visbuffer.wgsl", fnv1a64(VISBUFFER_WGSL.as_bytes())),
        ("cull_hiz.wgsl", fnv1a64(CULL_HIZ_WGSL.as_bytes())),
        ("dag_cut.wgsl", fnv1a64(DAG_CUT_WGSL.as_bytes())),
        ("dag_compact.wgsl", fnv1a64(DAG_COMPACT_WGSL.as_bytes())),
    ]
}

pub(crate) fn backend_from_wgpu(b: wgpu::Backend) -> Option<BackendKind> {
    match b {
        wgpu::Backend::Vulkan => Some(BackendKind::Vulkan),
        wgpu::Backend::Dx12 => Some(BackendKind::Dx12),
        wgpu::Backend::Gl => Some(BackendKind::Gl),
        _ => None,
    }
}

/// Enumerates all available `wgpu` adapters across Vulkan, DX12, and GL.
#[must_use]
pub fn list_backends() -> Vec<AdapterSummary> {
    let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL,
        ..Default::default()
    });
    let mut out = Vec::new();
    for adapter in instance.enumerate_adapters(wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL) {
        let info = adapter.get_info();
        if let Some(backend) = backend_from_wgpu(info.backend) {
            out.push(AdapterSummary {
                backend,
                name: info.name,
                device_type: format!("{:?}", info.device_type),
                vendor: info.vendor,
                device: info.device,
                driver: info.driver,
            });
        }
    }
    out
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct MatmulParams {
    dim: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

/// Active `wgpu` device and queue bound to one explicit backend (`Vulkan`, `Dx12`, or `Gl`).
pub struct GpuDevice {
    backend: BackendKind,
    adapter_info: AdapterSummary,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

impl GpuDevice {
    /// Opens the preferred hardware (or best available) adapter for `backend`.
    pub fn new(backend: BackendKind) -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: backend.to_wgpu(),
            ..Default::default()
        });
        let adapters = instance.enumerate_adapters(backend.to_wgpu());
        let env_adapter_name = std::env::var("WGPU_ADAPTER_NAME")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        // Honor WGPU_ADAPTER_NAME substring if it matches an adapter on this backend;
        // otherwise prefer discrete/integrated GPU before software/CPU fallback.
        let adapter = env_adapter_name
            .as_ref()
            .and_then(|needle| {
                adapters
                    .iter()
                    .find(|a| a.get_info().name.to_ascii_lowercase().contains(needle))
                    .cloned()
            })
            .or_else(|| {
                adapters
                    .into_iter()
                    .max_by_key(|a| match a.get_info().device_type {
                        wgpu::DeviceType::DiscreteGpu => 4_u8,
                        wgpu::DeviceType::IntegratedGpu => 3_u8,
                        wgpu::DeviceType::VirtualGpu => 2_u8,
                        wgpu::DeviceType::Other => 1_u8,
                        wgpu::DeviceType::Cpu => 0_u8,
                    })
            })
            .or_else(|| {
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: true,
                }))
            })
            .ok_or(GpuError::NoAdapter(backend))?;

        let raw_info = adapter.get_info();
        let adapter_info = AdapterSummary {
            backend,
            name: raw_info.name,
            device_type: format!("{:?}", raw_info.device_type),
            vendor: raw_info.vendor,
            device: raw_info.device,
            driver: raw_info.driver,
        };

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("broadsword-forge-gpu"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuError::RequestDevice(e.to_string()))?;

        Ok(Self {
            backend,
            adapter_info,
            device,
            queue,
        })
    }

    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    #[must_use]
    pub fn adapter_info(&self) -> &AdapterSummary {
        &self.adapter_info
    }

    /// Compiles all 7 embedded WGSL shaders on this device to verify grammar, types, and bindings.
    pub fn validate_wgsl_sources(&self) -> Result<(), GpuError> {
        for (name, src) in [
            ("prefix_sum.wgsl", PREFIX_SUM_WGSL),
            ("matmul.wgsl", MATMUL_WGSL),
            ("triangles.wgsl", TRIANGLES_WGSL),
            ("visbuffer.wgsl", VISBUFFER_WGSL),
            ("cull_hiz.wgsl", CULL_HIZ_WGSL),
            ("dag_cut.wgsl", DAG_CUT_WGSL),
            ("dag_compact.wgsl", DAG_COMPACT_WGSL),
            ("compute_rt.wgsl", COMPUTE_RT_WGSL),
            ("ray_query_bvh.wgsl", RAY_QUERY_BVH_WGSL),
        ] {
            self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let _module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            });
            if let Some(err) = pollster::block_on(self.device.pop_error_scope()) {
                return Err(GpuError::InvalidInput(format!(
                    "WGSL validation failed for {name}: {err}"
                )));
            }
        }
        Ok(())
    }

    /// Uploads `bytes` to a GPU storage buffer, copies to a staging buffer, maps, and returns bytes.
    pub fn buffer_roundtrip(&self, bytes: &[u8]) -> Result<Vec<u8>, GpuError> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let aligned_len = (bytes.len() as u64).div_ceil(4) * 4;
        let mut padded = bytes.to_vec();
        padded.resize(aligned_len as usize, 0);

        let src_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("roundtrip-src"),
            contents: &padded,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let readback = self.readback_buffer(aligned_len);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("roundtrip-enc"),
        });
        encoder.copy_buffer_to_buffer(&src_buf, 0, &readback, 0, aligned_len);
        self.queue.submit(Some(encoder.finish()));

        let mut out = self.map_readback(&readback, aligned_len as usize)?;
        out.truncate(bytes.len());
        Ok(out)
    }

    /// Executes the 256-wide local inclusive prefix scan + 16-bucket atomic histogram shader.
    pub fn run_compute_int(&self, input: &[u32]) -> Result<(Vec<u32>, [u32; 16]), GpuError> {
        if input.is_empty() || !input.len().is_multiple_of(256) {
            return Err(GpuError::InvalidInput(format!(
                "compute-int input length ({}) must be a positive multiple of 256",
                input.len()
            )));
        }
        let workgroups = (input.len() / 256) as u32;
        let out_bytes = std::mem::size_of_val(input) as u64;
        let hist_bytes = (16 * std::mem::size_of::<u32>()) as u64;

        let in_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("prefix-in"),
            contents: cast_slice(input),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let out_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("prefix-out"),
            size: out_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let hist_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("prefix-hist"),
            contents: &[0_u8; 64],
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let out_readback = self.readback_buffer(out_bytes);
        let hist_readback = self.readback_buffer(hist_bytes);

        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("prefix_sum.wgsl"),
            source: wgpu::ShaderSource::Wgsl(PREFIX_SUM_WGSL.into()),
        });
        let pipeline = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("prefix-sum-pipeline"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("prefix-sum-bg"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: in_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: hist_buf.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("prefix-sum-enc"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("prefix-sum-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(workgroups, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&out_buf, 0, &out_readback, 0, out_bytes);
        encoder.copy_buffer_to_buffer(&hist_buf, 0, &hist_readback, 0, hist_bytes);
        self.queue.submit(Some(encoder.finish()));

        let out_raw = self.map_readback(&out_readback, out_bytes as usize)?;
        let hist_raw = self.map_readback(&hist_readback, hist_bytes as usize)?;
        let scanned: Vec<u32> = cast_slice(&out_raw).to_vec();
        let hist_slice: &[u32] = cast_slice(&hist_raw);
        let mut hist = [0_u32; 16];
        hist.copy_from_slice(hist_slice);
        Ok((scanned, hist))
    }

    /// Executes `dim x dim` dense f32 matrix multiplication on the GPU.
    pub fn run_compute_float(&self, a: &[f32], b: &[f32], dim: u32) -> Result<Vec<f32>, GpuError> {
        let expected = (dim as usize) * (dim as usize);
        if dim == 0 || a.len() != expected || b.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "matmul dimension mismatch: dim={dim}, a.len()={}, b.len()={}",
                a.len(),
                b.len()
            )));
        }
        let params = MatmulParams {
            dim,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        let bytes = (expected * std::mem::size_of::<f32>()) as u64;

        let params_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("matmul-params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let a_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("matmul-a"),
            contents: cast_slice(a),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let b_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("matmul-b"),
            contents: cast_slice(b),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let c_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("matmul-c"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let c_readback = self.readback_buffer(bytes);

        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("matmul.wgsl"),
            source: wgpu::ShaderSource::Wgsl(MATMUL_WGSL.into()),
        });
        let pipeline = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("matmul-pipeline"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("matmul-bg"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: a_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: b_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: c_buf.as_entire_binding(),
                },
            ],
        });

        let wg = dim.div_ceil(16);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("matmul-enc"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("matmul-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(wg, wg, 1);
        }
        encoder.copy_buffer_to_buffer(&c_buf, 0, &c_readback, 0, bytes);
        self.queue.submit(Some(encoder.finish()));

        let raw = self.map_readback(&c_readback, bytes as usize)?;
        Ok(cast_slice(&raw).to_vec())
    }

    /// Renders `verts` (triangle list) into an offscreen `size x size` `Rgba8Unorm` texture with
    /// `Depth32Float` depth testing, returning tight row-major RGBA8 bytes.
    pub fn run_render_triangles(&self, verts: &[TriVertex], size: u32) -> Result<Vec<u8>, GpuError> {
        if size == 0 || !verts.len().is_multiple_of(3) {
            return Err(GpuError::InvalidInput(format!(
                "render requires size > 0 and triangle-list vertex count multiple of 3 (size={size}, verts={})",
                verts.len()
            )));
        }
        let extent = wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        };

        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let vbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("render-vbuf"),
            contents: cast_slice(verts),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("triangles.wgsl"),
            source: wgpu::ShaderSource::Wgsl(TRIANGLES_WGSL.into()),
        });
        let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("triangles-pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<TriVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x3,
                        },
                        wgpu::VertexAttribute {
                            offset: 12,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                    ],
                }],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let unpadded_bpr = size * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback_bytes = (padded_bpr as u64) * (size as u64);
        let readback = self.readback_buffer(readback_bytes);

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("render-enc"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("render-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 16.0 / 255.0,
                            g: 20.0 / 255.0,
                            b: 28.0 / 255.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_vertex_buffer(0, vbuf.slice(..));
            pass.draw(0..(verts.len() as u32), 0..1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(size),
                },
            },
            extent,
        );
        self.queue.submit(Some(encoder.finish()));

        let padded = self.map_readback(&readback, readback_bytes as usize)?;
        if padded_bpr == unpadded_bpr {
            return Ok(padded);
        }
        let mut tight = Vec::with_capacity((unpadded_bpr * size) as usize);
        for row in 0..(size as usize) {
            let start = row * (padded_bpr as usize);
            tight.extend_from_slice(&padded[start..start + (unpadded_bpr as usize)]);
        }
        Ok(tight)
    }

    fn readback_buffer(&self, size: u64) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu-readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn map_readback(&self, buf: &wgpu::Buffer, len: usize) -> Result<Vec<u8>, GpuError> {
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        let map_res = rx
            .recv()
            .map_err(|e| GpuError::BufferMap(format!("channel recv failed: {e}")))?;
        map_res.map_err(|e| GpuError::BufferMap(e.to_string()))?;
        let data = slice.get_mapped_range();
        let out = data[..len].to_vec();
        drop(data);
        buf.unmap();
        Ok(out)
    }
}
