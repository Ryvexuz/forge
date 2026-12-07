//! `adaptive-render`: AG-2 `wgpu` Compute Visibility Buffer renderer for `adaptive-geom`.
//!
//! Renders continuous-LOD `ClusterDag` cuts (`hw_clusters`, `sw_clusters`, `voxel_bricks`)
//! and samples 3D `VoxelGiGrid` irradiance using portable WGSL core 32-bit `atomicMax`
//! visibility buffers.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Mutex;

use adaptive_geom::{CameraView, ClusterDag, CutSelection, VoxelGiGrid};
use bytemuck::{Pod, Zeroable};

/// Serializes `wgpu` instance/adapter/device initialization across parallel test threads.
pub static WGPU_INIT_LOCK: Mutex<()> = Mutex::new(());

const VISBUFFER_WGSL: &str = include_str!("../shaders/visbuffer.wgsl");

const MAX_ACTIVE_TRIS: usize = 262_143;
const MAX_ACTIVE_VOXELS: usize = 262_144;
const MAX_LARGE_TRIS: u32 = 16_384;
const MAX_LARGE_VOXELS: u32 = 8_192;
const LARGE_QUEUE_U32S: usize = (MAX_LARGE_TRIS as usize) * 16 + (MAX_LARGE_VOXELS as usize) * 5;

/// Visualization / shading mode for the Visibility Buffer shade pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum VisDebugMode {
    /// Full physically-inspired sun + 3D `VoxelGiGrid` irradiance shading.
    #[default]
    Shaded,
    /// Deterministic color per winning cluster / voxel brick ID.
    ClusterIds,
    /// Highlights far-field `VoxelBrickLod` pixels against muted grayscale mesh triangles.
    VoxelBricks,
    /// Displays sampled 3D `VoxelGiGrid` indirect+direct irradiance directly.
    GiRadiance,
}

impl VisDebugMode {
    #[inline]
    fn as_u32(self) -> u32 {
        match self {
            Self::Shaded => 0,
            Self::ClusterIds => 1,
            Self::VoxelBricks => 2,
            Self::GiRadiance => 3,
        }
    }
}

/// Rendered RGBA8 frame produced by `AdaptiveVisRenderer::render`.
#[derive(Clone, Debug)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Errors returned by `AdaptiveVisRenderer`.
#[derive(Debug)]
pub enum VisError {
    NoAdapter,
    DeviceRequest(String),
    NoSceneUploaded,
    InvalidDimensions { width: u32, height: u32 },
    CapacityExceeded(String),
    BufferReadback(String),
}

impl fmt::Display for VisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => write!(f, "no compatible wgpu adapter found"),
            Self::DeviceRequest(e) => write!(f, "wgpu request_device failed: {e}"),
            Self::NoSceneUploaded => write!(f, "render called before upload_scene"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid render dimensions {width}x{height}")
            }
            Self::CapacityExceeded(msg) => write!(f, "visibility buffer capacity exceeded: {msg}"),
            Self::BufferReadback(msg) => write!(f, "GPU readback failed: {msg}"),
        }
    }
}

impl std::error::Error for VisError {}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    cam_eye: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    cam_forward: [f32; 4],
    gi_origin_cell: [f32; 4],
    gi_dims: [u32; 4],
    screen_params: [u32; 4],
    counts: [u32; 4],
    sun_dir: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuCluster {
    origin: [f32; 3],
    vert_offset: u32,
    extent: [f32; 3],
    tri_offset: u32,
    sphere_center: [f32; 3],
    sphere_radius: f32,
    tri_count: u32,
    vert_count: u32,
    level: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVoxelBrick {
    center: [f32; 3],
    half_extent: f32,
    mean_albedo: [f32; 3],
    roughness: f32,
    mean_normal: [f32; 3],
    flags: u32,
    occ_lo: u32,
    occ_hi: u32,
    aniso_0_3: u32,
    aniso_4_5: u32,
}

#[derive(Clone, Copy)]
struct ClusterMeta {
    sphere_center: [f32; 3],
    sphere_radius: f32,
    tri_count: u32,
}

#[derive(Clone, Copy)]
struct VoxelMeta {
    center: [f32; 3],
    half_extent: f32,
}

struct UploadedScene {
    clusters_buf: wgpu::Buffer,
    geom_data_buf: wgpu::Buffer,
    voxel_bricks_buf: wgpu::Buffer,
    gi_irradiance_buf: wgpu::Buffer,
    gi_origin: [f32; 3],
    gi_inv_cell: f32,
    gi_dims: [u32; 4],
    cluster_meta: Vec<ClusterMeta>,
    voxel_meta: Vec<VoxelMeta>,
}

/// GPU Compute Visibility Buffer renderer for `adaptive-geom` Cluster DAGs & Voxel Bricks.
pub struct AdaptiveVisRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    adapter_backend: wgpu::Backend,

    bgl_frame: wgpu::BindGroupLayout,
    bgl_scene: wgpu::BindGroupLayout,
    bgl_output: wgpu::BindGroupLayout,

    clear_pipeline: wgpu::ComputePipeline,
    finalize_indirect_pipeline: wgpu::ComputePipeline,
    raster_tris_small_pipeline: wgpu::ComputePipeline,
    raster_tris_small_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_small_id_pipeline: wgpu::ComputePipeline,
    raster_tris_large_pipeline: wgpu::ComputePipeline,
    raster_tris_large_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_large_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_pipeline: wgpu::ComputePipeline,
    raster_voxels_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_id_pipeline: wgpu::ComputePipeline,
    shade_pipeline: wgpu::ComputePipeline,

    uniforms_buf: wgpu::Buffer,
    indirect_buf: wgpu::Buffer,

    vis_buf: wgpu::Buffer,
    out_pixels_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    pixel_capacity: usize,

    active_items_buf: wgpu::Buffer,
    active_items_capacity: usize,

    bg_frame: wgpu::BindGroup,
    bg_empty: wgpu::BindGroup,
    bg_large: wgpu::BindGroup,
    bg_output: wgpu::BindGroup,
    bg_scene: Option<wgpu::BindGroup>,

    scene: Option<UploadedScene>,
    scratch_active_items: Vec<u32>,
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

fn create_compute_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    entry_point: &str,
) -> wgpu::ComputePipeline {
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        module: shader,
        entry_point: Some(entry_point),
        compilation_options: Default::default(),
        cache: None,
    })
}

impl AdaptiveVisRenderer {
    /// Initializes a `wgpu` device (hardware Vulkan/DX12 preferred, WARP/fallback if unavailable)
    /// and compiles all Visibility Buffer compute pipelines.
    pub fn new() -> Result<Self, VisError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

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
        .ok_or(VisError::NoAdapter)?;

        let info = adapter.get_info();
        let limits = adapter.limits();

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("adaptive-visbuffer-device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| VisError::DeviceRequest(e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("visbuffer-wgsl"),
            source: wgpu::ShaderSource::Wgsl(VISBUFFER_WGSL.into()),
        });

        let bgl_frame = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-frame"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<Uniforms>() as u64,
                ),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: false }, 32),
            ],
        });

        let bgl_scene = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-scene"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuCluster>() as u64,
                ),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(
                    3,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuVoxelBrick>() as u64,
                ),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: true }, 16),
            ],
        });

        let bgl_large = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-large"),
            entries: &[bgl_entry(
                0,
                wgpu::BufferBindingType::Storage { read_only: false },
                4,
            )],
        });

        let bgl_output = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-output"),
            entries: &[bgl_entry(
                0,
                wgpu::BufferBindingType::Storage { read_only: false },
                4,
            )],
        });

        let bgl_empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-empty"),
            entries: &[],
        });

        let pl_frame_only = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-frame"),
            bind_group_layouts: &[&bgl_frame],
            push_constant_ranges: &[],
        });
        let pl_raster = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-raster"),
            bind_group_layouts: &[&bgl_frame, &bgl_scene, &bgl_large],
            push_constant_ranges: &[],
        });
        let pl_shade = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-shade"),
            bind_group_layouts: &[&bgl_frame, &bgl_scene, &bgl_empty, &bgl_output],
            push_constant_ranges: &[],
        });

        let clear_pipeline = create_compute_pipeline(
            &device,
            "vis-clear",
            &pl_frame_only,
            &shader,
            "clear_visbuffer",
        );
        let finalize_indirect_pipeline = create_compute_pipeline(
            &device,
            "vis-finalize-indirect",
            &pl_frame_only,
            &shader,
            "finalize_indirect",
        );
        let raster_tris_small_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small",
            &pl_raster,
            &shader,
            "raster_tris_small",
        );
        let raster_tris_small_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-depth",
            &pl_raster,
            &shader,
            "raster_tris_small_depth",
        );
        let raster_tris_small_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-id",
            &pl_raster,
            &shader,
            "raster_tris_small_id",
        );
        let raster_tris_large_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-large",
            &pl_raster,
            &shader,
            "raster_tris_large",
        );
        let raster_tris_large_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-large-depth",
            &pl_raster,
            &shader,
            "raster_tris_large_depth",
        );
        let raster_tris_large_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-large-id",
            &pl_raster,
            &shader,
            "raster_tris_large_id",
        );
        let raster_voxels_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels",
            &pl_raster,
            &shader,
            "raster_voxels",
        );
        let raster_voxels_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-depth",
            &pl_raster,
            &shader,
            "raster_voxels_depth",
        );
        let raster_voxels_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-id",
            &pl_raster,
            &shader,
            "raster_voxels_id",
        );
        let raster_voxels_large_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-large",
            &pl_raster,
            &shader,
            "raster_voxels_large",
        );
        let raster_voxels_large_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-large-depth",
            &pl_raster,
            &shader,
            "raster_voxels_large_depth",
        );
        let raster_voxels_large_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-large-id",
            &pl_raster,
            &shader,
            "raster_voxels_large_id",
        );
        let shade_pipeline =
            create_compute_pipeline(&device, "vis-shade", &pl_shade, &shader, "shade_visbuffer");

        let uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let indirect_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-indirect"),
            size: 32,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
            mapped_at_creation: false,
        });

        let large_queue_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-large-queue"),
            size: (LARGE_QUEUE_U32S * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let initial_pixels = 1280 * 720;
        let vis_buf = create_pixel_storage_buf(&device, "vis-depth-id", initial_pixels * 2);
        let out_pixels_buf = create_pixel_storage_buf(&device, "vis-out-pixels", initial_pixels);
        let readback_buf = create_readback_buf(&device, initial_pixels);

        let initial_active_items = 65_536;
        let active_items_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-active-items"),
            size: (initial_active_items * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bg_frame = make_frame_bg(&device, &bgl_frame, &uniforms_buf, &vis_buf, &indirect_buf);
        let bg_empty = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vis-bg-empty"),
            layout: &bgl_empty,
            entries: &[],
        });
        let bg_large = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vis-bg-large"),
            layout: &bgl_large,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: large_queue_buf.as_entire_binding(),
            }],
        });
        let bg_output = make_output_bg(&device, &bgl_output, &out_pixels_buf);

        Ok(Self {
            device,
            queue,
            adapter_name: info.name,
            adapter_backend: info.backend,
            bgl_frame,
            bgl_scene,
            bgl_output,
            clear_pipeline,
            finalize_indirect_pipeline,
            raster_tris_small_pipeline,
            raster_tris_small_depth_pipeline,
            raster_tris_small_id_pipeline,
            raster_tris_large_pipeline,
            raster_tris_large_depth_pipeline,
            raster_tris_large_id_pipeline,
            raster_voxels_pipeline,
            raster_voxels_depth_pipeline,
            raster_voxels_id_pipeline,
            raster_voxels_large_pipeline,
            raster_voxels_large_depth_pipeline,
            raster_voxels_large_id_pipeline,
            shade_pipeline,
            uniforms_buf,
            indirect_buf,
            vis_buf,
            out_pixels_buf,
            readback_buf,
            pixel_capacity: initial_pixels,
            active_items_buf,
            active_items_capacity: initial_active_items,
            bg_frame,
            bg_empty,
            bg_large,
            bg_output,
            bg_scene: None,
            scene: None,
            scratch_active_items: Vec::with_capacity(65_536),
        })
    }

    /// Returns the active GPU adapter name.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Returns the active `wgpu` backend (e.g., `Vulkan`, `Dx12`).
    pub fn adapter_backend(&self) -> wgpu::Backend {
        self.adapter_backend
    }

    /// Uploads a `ClusterDag` (clusters, quantized vertices, triangles, 4x4x4 voxel bricks)
    /// and an optional 3D `VoxelGiGrid` irradiance field to GPU storage buffers.
    pub fn upload_scene(
        &mut self,
        dag: &ClusterDag,
        gi: Option<&VoxelGiGrid>,
    ) -> Result<(), VisError> {
        let mut gpu_clusters = Vec::with_capacity(dag.clusters.len().max(1));
        let mut geom_data: Vec<u32> = Vec::with_capacity(dag.clusters.len() * 192);
        let mut cluster_meta = Vec::with_capacity(dag.clusters.len());

        for c in &dag.clusters {
            let vert_offset = geom_data.len() as u32;
            for vi in 0..c.verts_q.len() {
                let q = c.verts_q[vi];
                let oct = c.normals_oct[vi];
                let col = c.colors[vi];
                let r = (col[0].clamp(0.0, 1.0) * 255.0).round() as u32;
                let g = (col[1].clamp(0.0, 1.0) * 255.0).round() as u32;
                let b = (col[2].clamp(0.0, 1.0) * 255.0).round() as u32;
                geom_data.push((q[0] as u32) | ((q[1] as u32) << 16));
                geom_data.push(q[2] as u32);
                geom_data.push((oct[0] as u32) | ((oct[1] as u32) << 16));
                geom_data.push(r | (g << 8) | (b << 16) | (255u32 << 24));
            }
            let tri_offset = geom_data.len() as u32;
            for &[a, b, d] in &c.tris {
                geom_data.push((a as u32) | ((b as u32) << 8) | ((d as u32) << 16));
            }

            gpu_clusters.push(GpuCluster {
                origin: c.origin,
                vert_offset,
                extent: c.extent,
                tri_offset,
                sphere_center: c.sphere_center,
                sphere_radius: c.sphere_radius,
                tri_count: c.tris.len() as u32,
                vert_count: c.verts_q.len() as u32,
                level: c.level as u32,
                flags: u32::from(c.is_foliage),
            });
            cluster_meta.push(ClusterMeta {
                sphere_center: c.sphere_center,
                sphere_radius: c.sphere_radius,
                tri_count: c.tris.len() as u32,
            });
        }

        if gpu_clusters.is_empty() {
            gpu_clusters.push(GpuCluster::zeroed());
        }
        if geom_data.is_empty() {
            geom_data.push(0);
        }

        let mut gpu_bricks = Vec::with_capacity(dag.voxels.len().max(1));
        let mut voxel_meta = Vec::with_capacity(dag.voxels.len());
        for b in &dag.voxels {
            let occ_lo = (b.occupancy & 0xFFFF_FFFF) as u32;
            let occ_hi = (b.occupancy >> 32) as u32;
            let occ_cnt = b.occupied_count().min(64);
            let flags = u32::from(b.is_foliage) | (occ_cnt << 8);
            let aniso_0_3 = (b.aniso_opacity[0] as u32)
                | ((b.aniso_opacity[1] as u32) << 8)
                | ((b.aniso_opacity[2] as u32) << 16)
                | ((b.aniso_opacity[3] as u32) << 24);
            let aniso_4_5 = (b.aniso_opacity[4] as u32) | ((b.aniso_opacity[5] as u32) << 8);
            gpu_bricks.push(GpuVoxelBrick {
                center: b.center,
                half_extent: b.half_extent,
                mean_albedo: b.mean_albedo,
                roughness: b.roughness,
                mean_normal: b.mean_normal,
                flags,
                occ_lo,
                occ_hi,
                aniso_0_3,
                aniso_4_5,
            });
            voxel_meta.push(VoxelMeta {
                center: b.center,
                half_extent: b.half_extent,
            });
        }
        if gpu_bricks.is_empty() {
            gpu_bricks.push(GpuVoxelBrick::zeroed());
        }

        let (gi_data, gi_origin, gi_inv_cell, gi_dims) = match gi {
            Some(grid) if grid.nx > 0 && grid.ny > 0 && grid.nz > 0 => {
                let len = grid.nx * grid.ny * grid.nz;
                let mut data = Vec::with_capacity(len);
                for i in 0..len {
                    let irr = grid.irradiance[i];
                    let op = grid.opacity[i];
                    data.push([irr[0], irr[1], irr[2], op]);
                }
                (
                    data,
                    grid.origin,
                    1.0 / grid.cell_size.max(1e-3),
                    [grid.nx as u32, grid.ny as u32, grid.nz as u32, 1u32],
                )
            }
            _ => (vec![[0.0_f32; 4]], [0.0; 3], 1.0, [1u32, 1u32, 1u32, 0u32]),
        };

        let clusters_buf = create_storage_init(&self.device, "vis-clusters", &gpu_clusters);
        let geom_data_buf = create_storage_init(&self.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&self.device, "vis-voxel-bricks", &gpu_bricks);
        let gi_irradiance_buf = create_storage_init(&self.device, "vis-gi-irradiance", &gi_data);

        let scene = UploadedScene {
            clusters_buf,
            geom_data_buf,
            voxel_bricks_buf,
            gi_irradiance_buf,
            gi_origin,
            gi_inv_cell,
            gi_dims,
            cluster_meta,
            voxel_meta,
        };
        let bg_scene = make_scene_bg(
            &self.device,
            &self.bgl_scene,
            &scene,
            &self.active_items_buf,
        );
        self.bg_scene = Some(bg_scene);
        self.scene = Some(scene);
        Ok(())
    }

    /// Renders a `CutSelection` at `width x height` using the GPU compute Visibility Buffer pipeline.
    pub fn render(
        &mut self,
        view: &CameraView,
        cut: &CutSelection,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<RenderedFrame, VisError> {
        if width == 0 || height == 0 {
            return Err(VisError::InvalidDimensions { width, height });
        }
        let scene = self.scene.as_ref().ok_or(VisError::NoSceneUploaded)?;

        self.scratch_active_items.clear();
        let mut min_dist = f32::INFINITY;
        let mut max_dist = 0.0_f32;

        for &cid in cut.hw_clusters.iter().chain(cut.sw_clusters.iter()) {
            let Some(meta) = scene.cluster_meta.get(cid) else {
                continue;
            };
            let d = dist3(view.eye, meta.sphere_center);
            min_dist = min_dist.min((d - meta.sphere_radius).max(0.05));
            max_dist = max_dist.max(d + meta.sphere_radius);

            let base = (cid as u32) << 8;
            for ti in 0..meta.tri_count {
                self.scratch_active_items.push(base | ti);
            }
        }
        let active_tri_count = self.scratch_active_items.len();

        for &vi in &cut.voxel_bricks {
            let Some(vm) = scene.voxel_meta.get(vi) else {
                continue;
            };
            let d = dist3(view.eye, vm.center);
            let r = vm.half_extent * 1.732_050_8;
            min_dist = min_dist.min((d - r).max(0.05));
            max_dist = max_dist.max(d + r);
            self.scratch_active_items.push(vi as u32);
        }
        let active_voxel_count = self.scratch_active_items.len() - active_tri_count;
        let two_pass = active_tri_count > MAX_ACTIVE_TRIS || active_voxel_count > MAX_ACTIVE_VOXELS;
        if active_tri_count > 0x7FFF_FFFE || active_voxel_count > 0x7FFF_FFFF {
            return Err(VisError::CapacityExceeded(format!(
                "active items exceed 31-bit index ({active_tri_count} tris, {active_voxel_count} bricks)"
            )));
        }

        let near_z = if min_dist.is_finite() {
            (min_dist * 0.5).clamp(0.1, 4.0)
        } else {
            0.2
        };
        let far_z = if max_dist > near_z {
            (max_dist * 1.15).max(near_z + 100.0)
        } else {
            5000.0
        };

        let pixel_count = (width as usize) * (height as usize);
        if pixel_count > self.pixel_capacity {
            let new_cap = pixel_count.next_power_of_two();
            self.vis_buf = create_pixel_storage_buf(&self.device, "vis-depth-id", new_cap * 2);
            self.out_pixels_buf = create_pixel_storage_buf(&self.device, "vis-out-pixels", new_cap);
            self.readback_buf = create_readback_buf(&self.device, new_cap);
            self.pixel_capacity = new_cap;
            self.bg_frame = make_frame_bg(
                &self.device,
                &self.bgl_frame,
                &self.uniforms_buf,
                &self.vis_buf,
                &self.indirect_buf,
            );
            self.bg_output = make_output_bg(&self.device, &self.bgl_output, &self.out_pixels_buf);
        }

        let needed_items = self.scratch_active_items.len().max(1);
        if needed_items > self.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            self.active_items_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.active_items_capacity = new_cap;
            self.bg_scene = Some(make_scene_bg(
                &self.device,
                &self.bgl_scene,
                scene,
                &self.active_items_buf,
            ));
        }

        if !self.scratch_active_items.is_empty() {
            self.queue.write_buffer(
                &self.active_items_buf,
                0,
                bytemuck::cast_slice(&self.scratch_active_items),
            );
        }

        let (forward, right, up, tan_half_v, tan_half_h, view_proj) =
            build_camera_matrices(view, width, height);

        let sun_dir = normalize3_or([0.55, 0.78, 0.30], [0.0, 1.0, 0.0]);
        let uniforms = Uniforms {
            view_proj,
            cam_eye: [view.eye[0], view.eye[1], view.eye[2], near_z],
            cam_right: [right[0], right[1], right[2], far_z],
            cam_up: [up[0], up[1], up[2], tan_half_v],
            cam_forward: [forward[0], forward[1], forward[2], tan_half_h],
            gi_origin_cell: [
                scene.gi_origin[0],
                scene.gi_origin[1],
                scene.gi_origin[2],
                scene.gi_inv_cell,
            ],
            gi_dims: scene.gi_dims,
            screen_params: [
                width,
                height,
                mode.as_u32(),
                u32::from(view.enable_backface),
            ],
            counts: [
                active_tri_count as u32,
                active_voxel_count as u32,
                MAX_LARGE_TRIS,
                MAX_LARGE_VOXELS,
            ],
            sun_dir: [sun_dir[0], sun_dir[1], sun_dir[2], if two_pass { 1.0 } else { 0.0 }],
        };
        self.queue
            .write_buffer(&self.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));

        let bg_scene = self.bg_scene.as_ref().expect("bg_scene initialized");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-frame-encoder"),
            });

        let wg_screen_x = width.div_ceil(16);
        let wg_screen_y = height.div_ceil(16);

        // Pass 1: Clear Visibility Buffer & Indirect counters.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-clear-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.clear_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        // Pass 2: Rasterize small triangles & voxel bricks (queue large ones).
        if active_tri_count > 0 || active_voxel_count > 0 {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-raster-small-pass"),
                timestamp_writes: None,
            });
            if active_tri_count > 0 {
                let (wx, wy) = dispatch_1d_grid((active_tri_count as u32).div_ceil(64));
                pass.set_pipeline(if two_pass {
                    &self.raster_tris_small_depth_pipeline
                } else {
                    &self.raster_tris_small_pipeline
                });
                pass.set_bind_group(0, &self.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &self.bg_large, &[]);
                pass.dispatch_workgroups(wx, wy, 1);
            }
            if active_voxel_count > 0 {
                let (wx, wy) = dispatch_1d_grid((active_voxel_count as u32).div_ceil(64));
                pass.set_pipeline(if two_pass {
                    &self.raster_voxels_depth_pipeline
                } else {
                    &self.raster_voxels_pipeline
                });
                pass.set_bind_group(0, &self.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &self.bg_large, &[]);
                pass.dispatch_workgroups(wx, wy, 1);
            }
        }

        // Pass 3: Clamp indirect workgroup counts & dispatch cooperative large-primitive passes.
        if active_tri_count > 0 || active_voxel_count > 0 {
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-finalize-indirect-pass"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.finalize_indirect_pipeline);
                pass.set_bind_group(0, &self.bg_frame, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }

            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-raster-large-pass"),
                    timestamp_writes: None,
                });
                if active_tri_count > 0 {
                    pass.set_pipeline(if two_pass {
                        &self.raster_tris_large_depth_pipeline
                    } else {
                        &self.raster_tris_large_pipeline
                    });
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&self.indirect_buf, 0);
                }
                if active_voxel_count > 0 {
                    pass.set_pipeline(if two_pass {
                        &self.raster_voxels_large_depth_pipeline
                    } else {
                        &self.raster_voxels_large_pipeline
                    });
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&self.indirect_buf, 16);
                }
            }

            // Two-pass ID resolve when active primitives exceed 19-bit single-atomic capacity.
            if two_pass {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-resolve-id-pass"),
                    timestamp_writes: None,
                });
                if active_tri_count > 0 {
                    let (wx, wy) = dispatch_1d_grid((active_tri_count as u32).div_ceil(64));
                    pass.set_pipeline(&self.raster_tris_small_id_pipeline);
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups(wx, wy, 1);

                    pass.set_pipeline(&self.raster_tris_large_id_pipeline);
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&self.indirect_buf, 0);
                }
                if active_voxel_count > 0 {
                    let (wx, wy) = dispatch_1d_grid((active_voxel_count as u32).div_ceil(64));
                    pass.set_pipeline(&self.raster_voxels_id_pipeline);
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups(wx, wy, 1);

                    pass.set_pipeline(&self.raster_voxels_large_id_pipeline);
                    pass.set_bind_group(0, &self.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &self.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&self.indirect_buf, 16);
                }
            }
        }

        // Pass 4: Single-pass visibility buffer shading.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-shade-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.shade_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_empty, &[]);
            pass.set_bind_group(3, &self.bg_output, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        let byte_len = (pixel_count * 4) as u64;
        encoder.copy_buffer_to_buffer(&self.out_pixels_buf, 0, &self.readback_buf, 0, byte_len);

        self.queue.submit(Some(encoder.finish()));

        let slice = self.readback_buf.slice(0..byte_len);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| VisError::BufferReadback(format!("channel recv failed: {e}")))?
            .map_err(|e| VisError::BufferReadback(format!("map_async failed: {e:?}")))?;

        let view_bytes = slice.get_mapped_range();
        let pixels = view_bytes.to_vec();
        drop(view_bytes);
        self.readback_buf.unmap();

        Ok(RenderedFrame {
            width,
            height,
            pixels,
        })
    }
}

fn dispatch_1d_grid(workgroups: u32) -> (u32, u32) {
    if workgroups == 0 {
        (0, 1)
    } else if workgroups <= 32_768 {
        (workgroups, 1)
    } else {
        (32_768, workgroups.div_ceil(32_768))
    }
}

fn create_pixel_storage_buf(device: &wgpu::Device, label: &str, pixels: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: (pixels.max(1) * 4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

fn create_readback_buf(device: &wgpu::Device, pixels: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("vis-readback"),
        size: (pixels.max(1) * 4) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_storage_init<T: Pod>(device: &wgpu::Device, label: &str, data: &[T]) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::STORAGE,
    })
}

fn make_frame_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    vis_buf: &wgpu::Buffer,
    indirect_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-frame"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: vis_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: indirect_buf.as_entire_binding(),
            },
        ],
    })
}

fn make_scene_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    scene: &UploadedScene,
    active_items_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-scene"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: scene.clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: scene.geom_data_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: active_items_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: scene.voxel_bricks_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: scene.gi_irradiance_buf.as_entire_binding(),
            },
        ],
    })
}

fn make_output_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    out_pixels_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-output"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: out_pixels_buf.as_entire_binding(),
        }],
    })
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

#[inline]
fn normalize3_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l2 = dot3(v, v);
    if l2 > 1e-24 && l2.is_finite() {
        let inv = 1.0 / l2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

#[allow(clippy::type_complexity)]
fn build_camera_matrices(
    view: &CameraView,
    width: u32,
    height: u32,
) -> ([f32; 3], [f32; 3], [f32; 3], f32, f32, [[f32; 4]; 4]) {
    let f = normalize3_or(view.forward, [0.0, 0.0, -1.0]);
    let world_up = if f[1].abs() > 0.99 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = normalize3_or(cross3(f, world_up), [1.0, 0.0, 0.0]);
    let up = cross3(right, f);

    let tan_half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
    let aspect = (width.max(1) as f32) / (height.max(1) as f32);
    let tan_half_h = tan_half_v * aspect;

    let rx = [
        right[0] / tan_half_h,
        right[1] / tan_half_h,
        right[2] / tan_half_h,
    ];
    let uy = [up[0] / tan_half_v, up[1] / tan_half_v, up[2] / tan_half_v];

    // Column-major view_proj:
    // clip.x = dot(p - eye, right) / tan_half_h
    // clip.y = dot(p - eye, up) / tan_half_v
    // clip.z = dot(p - eye, forward)
    // clip.w = dot(p - eye, forward)
    let view_proj = [
        [rx[0], uy[0], f[0], f[0]],
        [rx[1], uy[1], f[1], f[1]],
        [rx[2], uy[2], f[2], f[2]],
        [
            -dot3(view.eye, rx),
            -dot3(view.eye, uy),
            -dot3(view.eye, f),
            -dot3(view.eye, f),
        ],
    ];
    (f, right, up, tan_half_v, tan_half_h, view_proj)
}
