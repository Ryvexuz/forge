//! `adaptive-render`: AG-2 `wgpu` Compute Visibility Buffer renderer for `adaptive-geom`.
//!
//! Renders continuous-LOD `ClusterDag` cuts (`hw_clusters`, `sw_clusters`, `voxel_bricks`)
//! and samples 3D `VoxelGiGrid` irradiance using portable WGSL core 32-bit `atomicMax`
//! visibility buffers.

pub mod bounding_sphere;
pub mod hilbert_curve;
pub mod lod_select;
pub mod meshlet_cone;
pub mod oct_normal;

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

use adaptive_geom::{CameraView, ClusterDag, CutConfig, CutSelection, DagScene, VoxelGiGrid};
use bytemuck::{Pod, Zeroable};
use gpu::{GpuContext, GpuError, VISBUFFER_SHARED_WGSL, shared_context};

/// The part of the visibility buffer shader that is not in [`VISBUFFER_SHARED_WGSL`].
const VISBUFFER_WGSL: &str = include_str!("../shaders/visbuffer.wgsl");
const CULL_HIZ_WGSL: &str = include_str!("../shaders/cull_hiz.wgsl");
const DAG_CUT_WGSL: &str = include_str!("../shaders/dag_cut.wgsl");
const DAG_COMPACT_WGSL: &str = include_str!("../shaders/dag_compact.wgsl");

const MAX_ACTIVE_TRIS: usize = 262_143;
const MAX_ACTIVE_VOXELS: usize = 262_144;
const MAX_LARGE_TRIS: u32 = 16_384;
const MAX_LARGE_VOXELS: u32 = 8_192;
const INDIRECT_BYTES: u64 = 128;
const LARGE_QUEUE_U32S: usize = (MAX_LARGE_TRIS as usize) * 16 + (MAX_LARGE_VOXELS as usize) * 5;
const CULL_UNIFORM_STRIDE: u64 = 512;
const MAX_HIZ_MIPS: usize = 16;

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
            Self::DeviceRequest(e) => write!(f, "GPU device request failed: {e}"),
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

/// Summary counters produced by GPU Compute Frustum + Hi-Z Occlusion culling (`AG-5`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuCullStats {
    pub total_clusters: u32,
    pub visible_clusters: u32,
    pub frustum_culled: u32,
    pub hiz_culled: u32,
}

/// Summary counters produced by parallel lock-free GPU DAG Cut selection (`AG-6`/`AG-7`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuDagCutStats {
    pub hw_clusters: u32,
    pub sw_clusters: u32,
    pub voxel_bricks: u32,
    pub frustum_culled: u32,
    pub backface_culled: u32,
    pub subpixel_culled: u32,
    pub hiz_culled: u32,
    pub total_on_cut: u32,
    pub disoccluded_clusters: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DagCutUniforms {
    view_proj: [[f32; 4]; 4],
    frustum_planes: [[f32; 4]; 6],
    cam_eye_proj_scale: [f32; 4],
    cut_params: [f32; 4],
    depth_params: [f32; 4],
    screen_and_flags: [u32; 4],
    mip_info_hdr: [u32; 4],
    mip_table: [[u32; 4]; MAX_HIZ_MIPS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuInstance {
    model: [[f32; 4]; 4],          // 64B
    inv_model: [[f32; 4]; 4],      // 64B
    sphere_center_scale: [f32; 4], // 16B: xyz = world sphere center, w = uniform_scale
    mesh_range: [u32; 4],          // 16B: [cluster_offset, cluster_count, voxel_offset, instance_flags]
    tint_and_radius: [f32; 4],     // 16B: xyz = color_tint, w = world_bounds_radius
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuDagClusterMeta {
    child_sphere_center: [f32; 3],
    child_sphere_radius: f32,
    parent_sphere_center: [f32; 3],
    parent_sphere_radius: f32,
    cone_axis: [f32; 3],
    cone_cos_half_angle: f32,
    child_error: f32,
    parent_error: f32,
    voxel_brick_idx: u32,
    dag_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CullUniforms {
    view_proj: [[f32; 4]; 4],
    frustum_planes: [[f32; 4]; 6],
    depth_params: [f32; 4],
    screen_and_counts: [u32; 4],
    mip_dims: [u32; 4],
    mip_offsets: [u32; 4],
    mip_table: [[u32; 4]; MAX_HIZ_MIPS],
}

#[derive(Clone, Copy, Debug)]
struct HizMipInfo {
    width: u32,
    height: u32,
    offset: u32,
}

#[derive(Clone, Copy, Debug)]
struct LastVisState {
    width: u32,
    height: u32,
    near_z: f32,
    far_z: f32,
    two_pass: bool,
}

#[derive(Clone, Copy)]
struct ClusterMeta {
    sphere_center: [f32; 3],
    sphere_radius: f32,
    tri_count: u32,
    voxel_brick_idx: Option<usize>,
}

#[derive(Clone, Copy)]
struct VoxelMeta {
    center: [f32; 3],
    half_extent: f32,
}

struct UploadedScene {
    clusters_buf: wgpu::Buffer,
    dag_meta_buf: wgpu::Buffer,
    geom_data_buf: wgpu::Buffer,
    voxel_bricks_buf: wgpu::Buffer,
    gi_irradiance_buf: wgpu::Buffer,
    instances_buf: wgpu::Buffer,
    instances_cap: usize,
    instance_count: usize,
    max_clusters_per_mesh: usize,
    first_inst_cluster_count: usize,
    mesh_sig: u64,
    inst_sig: u64,
    gi_origin: [f32; 3],
    gi_inv_cell: f32,
    gi_dims: [u32; 4],
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    gpu_tri_cap: usize,
    gpu_voxel_cap: usize,
    cluster_meta: Vec<ClusterMeta>,
    voxel_meta: Vec<VoxelMeta>,
}

/// GPU Compute Visibility Buffer renderer for `adaptive-geom` Cluster DAGs & Voxel Bricks.
pub struct AdaptiveVisRenderer {
    context: Arc<GpuContext>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    adapter_backend: wgpu::Backend,

    bgl_frame: wgpu::BindGroupLayout,
    bgl_scene: wgpu::BindGroupLayout,
    bgl_output: wgpu::BindGroupLayout,
    bgl_cull: wgpu::BindGroupLayout,
    bgl_dag_cut: wgpu::BindGroupLayout,
    bgl_dag_compact: wgpu::BindGroupLayout,

    clear_pipeline: wgpu::ComputePipeline,
    finalize_indirect_pipeline: wgpu::ComputePipeline,
    raster_tris_small_pipeline: wgpu::ComputePipeline,
    raster_tris_small_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_small_id_pipeline: wgpu::ComputePipeline,
    raster_tris_small_gpu_pass1_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_small_gpu_pass1_id_pipeline: wgpu::ComputePipeline,
    raster_tris_small_gpu_pass2_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_small_gpu_pass2_id_pipeline: wgpu::ComputePipeline,
    raster_tris_large_pipeline: wgpu::ComputePipeline,
    raster_tris_large_depth_pipeline: wgpu::ComputePipeline,
    raster_tris_large_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_pipeline: wgpu::ComputePipeline,
    raster_voxels_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_gpu_pass1_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_gpu_pass1_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_gpu_pass2_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_gpu_pass2_id_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_depth_pipeline: wgpu::ComputePipeline,
    raster_voxels_large_id_pipeline: wgpu::ComputePipeline,
    shade_pipeline: wgpu::ComputePipeline,

    hiz_mip0_pipeline: wgpu::ComputePipeline,
    hiz_downsample_pipeline: wgpu::ComputePipeline,
    cull_clusters_pipeline: wgpu::ComputePipeline,
    dag_cut_pipeline: wgpu::ComputePipeline,
    dag_compact_pass1_pipeline: wgpu::ComputePipeline,
    build_indirect_pass1_pipeline: wgpu::ComputePipeline,
    dag_compact_pass2_pipeline: wgpu::ComputePipeline,
    build_indirect_pass2_pipeline: wgpu::ComputePipeline,

    uniforms_buf: wgpu::Buffer,
    /// Counters and dispatch sizes the shaders write.
    indirect_buf: wgpu::Buffer,
    /// Copy of `indirect_buf` that dispatches read, because a dispatch may not take its size from
    /// a buffer its own shader can write.
    indirect_args_buf: wgpu::Buffer,

    vis_buf: wgpu::Buffer,
    out_pixels_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    pixel_capacity: usize,

    active_items_buf: wgpu::Buffer,
    active_items_capacity: usize,

    cull_uniforms_buf: wgpu::Buffer,
    cull_uniform_upload_buf: wgpu::Buffer,
    hiz_buf: wgpu::Buffer,
    hiz_capacity: usize,
    hiz_mips: Vec<HizMipInfo>,
    hiz_valid: bool,
    last_vis_state: Option<LastVisState>,

    cull_ids_buf: wgpu::Buffer,
    cull_vis_buf: wgpu::Buffer,
    cull_readback_buf: wgpu::Buffer,
    cull_cluster_capacity: usize,
    cull_stats_buf: wgpu::Buffer,
    cull_stats_readback_buf: wgpu::Buffer,

    dag_cut_uniforms_buf: wgpu::Buffer,
    dag_route_buf: wgpu::Buffer,
    dag_route_readback_buf: wgpu::Buffer,
    dag_route_capacity: usize,
    occluded_clusters_buf: wgpu::Buffer,
    occluded_cluster_capacity: usize,
    dag_stats_buf: wgpu::Buffer,
    dag_stats_readback_buf: wgpu::Buffer,

    bg_frame: wgpu::BindGroup,
    bg_empty: wgpu::BindGroup,
    bg_large: wgpu::BindGroup,
    bg_output: wgpu::BindGroup,
    bg_scene: Option<wgpu::BindGroup>,
    bg_cull: Option<wgpu::BindGroup>,
    bg_dag_cut: Option<wgpu::BindGroup>,
    bg_dag_compact: Option<wgpu::BindGroup>,

    scene: Option<UploadedScene>,
    scratch_active_items: Vec<[u32; 2]>,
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
    /// Initializes a `wgpu` device via the shared [`GpuContext`] and compiles all Visibility Buffer compute pipelines.
    pub fn new() -> Result<Self, VisError> {
        let context = shared_context().map_err(|e| match e {
            GpuError::NoAdapter(_) => VisError::NoAdapter,
            other => VisError::DeviceRequest(other.to_string()),
        })?;
        Self::with_context(context)
    }

    /// Initializes an [`AdaptiveVisRenderer`] on top of an existing shared [`GpuContext`].
    pub fn with_context(context: Arc<GpuContext>) -> Result<Self, VisError> {
        let info = context.adapter.get_info();
        let device = context.device.clone();
        let queue = context.queue.clone();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("visbuffer-wgsl"),
            source: wgpu::ShaderSource::Wgsl(
                [VISBUFFER_WGSL, VISBUFFER_SHARED_WGSL].concat().into(),
            ),
        });
        let cull_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cull-hiz-wgsl"),
            source: wgpu::ShaderSource::Wgsl(CULL_HIZ_WGSL.into()),
        });
        let dag_cut_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dag-cut-wgsl"),
            source: wgpu::ShaderSource::Wgsl(DAG_CUT_WGSL.into()),
        });
        let dag_compact_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dag-compact-wgsl"),
            source: wgpu::ShaderSource::Wgsl(DAG_COMPACT_WGSL.into()),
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
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: true }, 8),
                bgl_entry(
                    3,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuVoxelBrick>() as u64,
                ),
                bgl_entry(
                    4,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuInstance>() as u64,
                ),
            ],
        });

        let bgl_large = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-large"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: false }, 128),
            ],
        });

        let bgl_output = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-output"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }, 16),
            ],
        });

        let bgl_empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-empty"),
            entries: &[],
        });

        let pl_clear = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-clear"),
            bind_group_layouts: &[Some(&bgl_frame), Some(&bgl_empty), Some(&bgl_large)],
            immediate_size: 0,
        });
        let pl_raster = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-raster"),
            bind_group_layouts: &[Some(&bgl_frame), Some(&bgl_scene), Some(&bgl_large)],
            immediate_size: 0,
        });
        let pl_shade = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-shade"),
            bind_group_layouts: &[
                Some(&bgl_frame),
                Some(&bgl_scene),
                Some(&bgl_empty),
                Some(&bgl_output),
            ],
            immediate_size: 0,
        });

        let clear_pipeline = create_compute_pipeline(
            &device,
            "vis-clear",
            &pl_clear,
            &shader,
            "clear_visbuffer",
        );
        let finalize_indirect_pipeline = create_compute_pipeline(
            &device,
            "vis-finalize-indirect",
            &pl_clear,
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
        let raster_tris_small_gpu_pass1_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-gpu-p1-depth",
            &pl_raster,
            &shader,
            "raster_tris_small_gpu_pass1_depth",
        );
        let raster_tris_small_gpu_pass1_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-gpu-p1-id",
            &pl_raster,
            &shader,
            "raster_tris_small_gpu_pass1_id",
        );
        let raster_tris_small_gpu_pass2_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-gpu-p2-depth",
            &pl_raster,
            &shader,
            "raster_tris_small_gpu_pass2_depth",
        );
        let raster_tris_small_gpu_pass2_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-tris-small-gpu-p2-id",
            &pl_raster,
            &shader,
            "raster_tris_small_gpu_pass2_id",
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
        let raster_voxels_gpu_pass1_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-gpu-p1-depth",
            &pl_raster,
            &shader,
            "raster_voxels_gpu_pass1_depth",
        );
        let raster_voxels_gpu_pass1_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-gpu-p1-id",
            &pl_raster,
            &shader,
            "raster_voxels_gpu_pass1_id",
        );
        let raster_voxels_gpu_pass2_depth_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-gpu-p2-depth",
            &pl_raster,
            &shader,
            "raster_voxels_gpu_pass2_depth",
        );
        let raster_voxels_gpu_pass2_id_pipeline = create_compute_pipeline(
            &device,
            "vis-raster-voxels-gpu-p2-id",
            &pl_raster,
            &shader,
            "raster_voxels_gpu_pass2_id",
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
        let bgl_cull = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-cull"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<CullUniforms>() as u64,
                ),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(
                    3,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuCluster>() as u64,
                ),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(6, wgpu::BufferBindingType::Storage { read_only: false }, 16),
            ],
        });

        let pl_cull = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-cull"),
            bind_group_layouts: &[Some(&bgl_cull)],
            immediate_size: 0,
        });

        let hiz_mip0_pipeline = create_compute_pipeline(
            &device,
            "vis-hiz-mip0",
            &pl_cull,
            &cull_shader,
            "hiz_build_mip0",
        );
        let hiz_downsample_pipeline = create_compute_pipeline(
            &device,
            "vis-hiz-downsample",
            &pl_cull,
            &cull_shader,
            "hiz_downsample",
        );
        let cull_clusters_pipeline = create_compute_pipeline(
            &device,
            "vis-cull-clusters",
            &pl_cull,
            &cull_shader,
            "cull_clusters",
        );

        let bgl_dag_cut = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-dag-cut"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<DagCutUniforms>() as u64,
                ),
                bgl_entry(
                    1,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuCluster>() as u64,
                ),
                bgl_entry(
                    2,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuDagClusterMeta>() as u64,
                ),
                bgl_entry(3, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: false }, 32),
            ],
        });
        let pl_dag_cut = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-dag-cut"),
            bind_group_layouts: &[Some(&bgl_dag_cut)],
            immediate_size: 0,
        });
        let dag_cut_pipeline = create_compute_pipeline(
            &device,
            "vis-select-dag-cut",
            &pl_dag_cut,
            &dag_cut_shader,
            "select_dag_cut",
        );

        let bgl_dag_compact = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-dag-compact"),
            entries: &[
                bgl_entry(
                    0,
                    wgpu::BufferBindingType::Uniform,
                    std::mem::size_of::<DagCutUniforms>() as u64,
                ),
                bgl_entry(
                    1,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuCluster>() as u64,
                ),
                bgl_entry(
                    2,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuDagClusterMeta>() as u64,
                ),
                bgl_entry(3, wgpu::BufferBindingType::Storage { read_only: true }, 4),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: false }, 8),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: false }, 8),
                bgl_entry(6, wgpu::BufferBindingType::Storage { read_only: false }, 128),
                bgl_entry(7, wgpu::BufferBindingType::Storage { read_only: false }, 36),
                bgl_entry(
                    8,
                    wgpu::BufferBindingType::Storage { read_only: true },
                    std::mem::size_of::<GpuInstance>() as u64,
                ),
            ],
        });
        let pl_dag_compact = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-dag-compact"),
            bind_group_layouts: &[Some(&bgl_dag_compact)],
            immediate_size: 0,
        });
        let dag_compact_pass1_pipeline = create_compute_pipeline(
            &device,
            "vis-dag-compact-pass1",
            &pl_dag_compact,
            &dag_compact_shader,
            "dag_cut_compact_pass1",
        );
        let build_indirect_pass1_pipeline = create_compute_pipeline(
            &device,
            "vis-build-indirect-pass1",
            &pl_dag_compact,
            &dag_compact_shader,
            "build_indirect_pass1",
        );
        let dag_compact_pass2_pipeline = create_compute_pipeline(
            &device,
            "vis-dag-compact-pass2",
            &pl_dag_compact,
            &dag_compact_shader,
            "dag_cut_compact_pass2",
        );
        let build_indirect_pass2_pipeline = create_compute_pipeline(
            &device,
            "vis-build-indirect-pass2",
            &pl_dag_compact,
            &dag_compact_shader,
            "build_indirect_pass2",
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
            size: INDIRECT_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let indirect_args_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-indirect-args"),
            size: INDIRECT_BYTES,
            usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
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
            size: (initial_active_items * 8) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let cull_uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-cull-uniforms"),
            size: std::mem::size_of::<CullUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cull_uniform_upload_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-cull-uniform-upload"),
            size: CULL_UNIFORM_STRIDE * ((1 + MAX_HIZ_MIPS) as u64),
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let initial_hiz_cap = (initial_pixels * 3) / 2;
        let hiz_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-hiz-pyramid"),
            size: (initial_hiz_cap * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let initial_cull_clusters = 8_192;
        let cull_ids_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-cull-cluster-ids"),
            size: (initial_cull_clusters * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cull_vis_buf = create_pixel_storage_buf(&device, "vis-cull-out-vis", initial_cull_clusters);
        let cull_readback_buf = create_readback_buf(&device, initial_cull_clusters);
        let cull_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-cull-stats"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let cull_stats_readback_buf = create_readback_buf(&device, 4);

        let dag_cut_uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-dag-cut-uniforms"),
            size: std::mem::size_of::<DagCutUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dag_route_capacity = 16_384;
        let dag_route_buf =
            create_pixel_storage_buf(&device, "vis-dag-route", dag_route_capacity);
        let dag_route_readback_buf = create_readback_buf(&device, dag_route_capacity);
        let occluded_cluster_capacity = 16_384;
        let occluded_clusters_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-occluded-clusters"),
            size: (occluded_cluster_capacity * 8) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let dag_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-dag-stats"),
            size: 36,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dag_stats_readback_buf = create_readback_buf(&device, 9);
        let dummy_gi_buf = create_storage_init(&device, "vis-dummy-gi", &[[0.0_f32; 4]]);

        let bg_frame = make_frame_bg(&device, &bgl_frame, &uniforms_buf, &vis_buf);
        let bg_empty = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vis-bg-empty"),
            layout: &bgl_empty,
            entries: &[],
        });
        let bg_large = make_large_bg(&device, &bgl_large, &large_queue_buf, &indirect_buf);
        let bg_output = make_output_bg(&device, &bgl_output, &out_pixels_buf, &dummy_gi_buf);

        Ok(Self {
            context,
            device,
            queue,
            adapter_name: info.name,
            adapter_backend: info.backend,
            bgl_frame,
            bgl_scene,
            bgl_output,
            bgl_cull,
            bgl_dag_cut,
            bgl_dag_compact,
            clear_pipeline,
            finalize_indirect_pipeline,
            raster_tris_small_pipeline,
            raster_tris_small_depth_pipeline,
            raster_tris_small_id_pipeline,
            raster_tris_small_gpu_pass1_depth_pipeline,
            raster_tris_small_gpu_pass1_id_pipeline,
            raster_tris_small_gpu_pass2_depth_pipeline,
            raster_tris_small_gpu_pass2_id_pipeline,
            raster_tris_large_pipeline,
            raster_tris_large_depth_pipeline,
            raster_tris_large_id_pipeline,
            raster_voxels_pipeline,
            raster_voxels_depth_pipeline,
            raster_voxels_id_pipeline,
            raster_voxels_gpu_pass1_depth_pipeline,
            raster_voxels_gpu_pass1_id_pipeline,
            raster_voxels_gpu_pass2_depth_pipeline,
            raster_voxels_gpu_pass2_id_pipeline,
            raster_voxels_large_pipeline,
            raster_voxels_large_depth_pipeline,
            raster_voxels_large_id_pipeline,
            shade_pipeline,
            hiz_mip0_pipeline,
            hiz_downsample_pipeline,
            cull_clusters_pipeline,
            dag_cut_pipeline,
            dag_compact_pass1_pipeline,
            build_indirect_pass1_pipeline,
            dag_compact_pass2_pipeline,
            build_indirect_pass2_pipeline,
            uniforms_buf,
            indirect_buf,
            indirect_args_buf,
            vis_buf,
            out_pixels_buf,
            readback_buf,
            pixel_capacity: initial_pixels,
            active_items_buf,
            active_items_capacity: initial_active_items,
            cull_uniforms_buf,
            cull_uniform_upload_buf,
            hiz_buf,
            hiz_capacity: initial_hiz_cap,
            hiz_mips: Vec::new(),
            hiz_valid: false,
            last_vis_state: None,
            cull_ids_buf,
            cull_vis_buf,
            cull_readback_buf,
            cull_cluster_capacity: initial_cull_clusters,
            cull_stats_buf,
            cull_stats_readback_buf,
            dag_cut_uniforms_buf,
            dag_route_buf,
            dag_route_readback_buf,
            dag_route_capacity,
            occluded_clusters_buf,
            occluded_cluster_capacity,
            dag_stats_buf,
            dag_stats_readback_buf,
            bg_frame,
            bg_empty,
            bg_large,
            bg_output,
            bg_scene: None,
            bg_cull: None,
            bg_dag_cut: None,
            bg_dag_compact: None,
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

    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.context
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.context.is_software_fallback()
    }

    #[must_use]
    pub fn backend_label(&self) -> String {
        self.context.backend_label()
    }

    /// Uploads a `ClusterDag` (clusters, quantized vertices, triangles, 4x4x4 voxel bricks)
    /// and an optional 3D `VoxelGiGrid` irradiance field to GPU storage buffers.
    pub fn upload_scene(
        &mut self,
        dag: &ClusterDag,
        gi: Option<&VoxelGiGrid>,
    ) -> Result<(), VisError> {
        let mut gpu_clusters = Vec::with_capacity(dag.clusters.len().max(1));
        let mut gpu_dag_meta = Vec::with_capacity(dag.clusters.len().max(1));
        let mut geom_data: Vec<u32> = Vec::with_capacity(dag.clusters.len() * 192);
        let mut cluster_meta = Vec::with_capacity(dag.clusters.len());
        let mut bounds_min = [f32::INFINITY; 3];
        let mut bounds_max = [f32::NEG_INFINITY; 3];
        let mut leaf_tri_count = 0usize;

        for c in &dag.clusters {
            if c.level == 0 {
                leaf_tri_count += c.tris.len();
            }
            for k in 0..3 {
                bounds_min[k] = bounds_min[k].min(c.sphere_center[k] - c.sphere_radius);
                bounds_max[k] = bounds_max[k].max(c.sphere_center[k] + c.sphere_radius);
            }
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

            let (has_child, child_sphere_center, child_sphere_radius, child_error) =
                match c.child_group.and_then(|gid| dag.groups.get(gid)) {
                    Some(g) => (true, g.sphere_center, g.sphere_radius, g.parent_error),
                    None => (false, [0.0; 3], 0.0, 0.0),
                };
            let (has_parent, parent_sphere_center, parent_sphere_radius, parent_error) =
                match c.parent_group.and_then(|gid| dag.groups.get(gid)) {
                    Some(g) => (true, g.sphere_center, g.sphere_radius, g.parent_error),
                    None => (false, [0.0; 3], 0.0, 0.0),
                };
            let (has_voxel, voxel_brick_idx) = match c.voxel_brick_idx {
                Some(vi) => (true, vi as u32),
                None => (false, 0),
            };
            let dag_flags = u32::from(has_child)
                | (u32::from(has_parent) << 1)
                | (u32::from(c.is_foliage) << 2)
                | (u32::from(has_voxel) << 3);

            gpu_dag_meta.push(GpuDagClusterMeta {
                child_sphere_center,
                child_sphere_radius,
                parent_sphere_center,
                parent_sphere_radius,
                cone_axis: c.cone_axis,
                cone_cos_half_angle: c.cone_cos_half_angle,
                child_error,
                parent_error,
                voxel_brick_idx,
                dag_flags,
            });
            cluster_meta.push(ClusterMeta {
                sphere_center: c.sphere_center,
                sphere_radius: c.sphere_radius,
                tri_count: c.tris.len() as u32,
                voxel_brick_idx: c.voxel_brick_idx,
            });
        }

        if gpu_clusters.is_empty() {
            gpu_clusters.push(GpuCluster::zeroed());
            gpu_dag_meta.push(GpuDagClusterMeta::zeroed());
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

        if !bounds_min[0].is_finite() {
            bounds_min = [0.0; 3];
            bounds_max = [0.0; 3];
        }
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let center = [
            0.5 * (bounds_min[0] + bounds_max[0]),
            0.5 * (bounds_min[1] + bounds_max[1]),
            0.5 * (bounds_min[2] + bounds_max[2]),
        ];
        let radius = 0.5 * dist3(bounds_min, bounds_max);
        let gpu_instances = [GpuInstance {
            model: identity,
            inv_model: identity,
            sphere_center_scale: [center[0], center[1], center[2], 1.0],
            mesh_range: [0, cluster_meta.len() as u32, 0, 0],
            tint_and_radius: [1.0, 1.0, 1.0, radius],
        }];

        let clusters_buf = create_storage_init(&self.device, "vis-clusters", &gpu_clusters);
        let dag_meta_buf = create_storage_init(&self.device, "vis-dag-meta", &gpu_dag_meta);
        let geom_data_buf = create_storage_init(&self.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&self.device, "vis-voxel-bricks", &gpu_bricks);
        let gi_irradiance_buf = create_storage_init(&self.device, "vis-gi-irradiance", &gi_data);
        let instances_buf =
            create_storage_init_copy(&self.device, "vis-instances", &gpu_instances);

        let gpu_tri_cap = leaf_tri_count.saturating_mul(2).max(65_536);
        let gpu_voxel_cap = voxel_meta.len().max(4_096);
        let needed_items = gpu_tri_cap + gpu_voxel_cap;
        if needed_items > self.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            self.active_items_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 8) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.active_items_capacity = new_cap;
        }

        if cluster_meta.len() > self.dag_route_capacity {
            let new_cap = cluster_meta.len().next_power_of_two();
            self.dag_route_buf =
                create_pixel_storage_buf(&self.device, "vis-dag-route", new_cap);
            self.dag_route_readback_buf = create_readback_buf(&self.device, new_cap);
            self.dag_route_capacity = new_cap;
        }
        if cluster_meta.len() > self.occluded_cluster_capacity {
            let new_cap = cluster_meta.len().next_power_of_two();
            self.occluded_clusters_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-occluded-clusters"),
                size: (new_cap * 8) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.occluded_cluster_capacity = new_cap;
        }

        let cluster_count = cluster_meta.len();
        let scene = UploadedScene {
            clusters_buf,
            dag_meta_buf,
            geom_data_buf,
            voxel_bricks_buf,
            gi_irradiance_buf,
            instances_buf,
            instances_cap: 1,
            instance_count: 1,
            max_clusters_per_mesh: cluster_count,
            first_inst_cluster_count: cluster_count,
            mesh_sig: 0,
            inst_sig: 0,
            gi_origin,
            gi_inv_cell,
            gi_dims,
            bounds_min,
            bounds_max,
            gpu_tri_cap,
            gpu_voxel_cap,
            cluster_meta,
            voxel_meta,
        };
        self.scene = Some(scene);
        self.rebuild_scene_bind_groups();
        self.hiz_valid = false;
        self.last_vis_state = None;
        Ok(())
    }

    /// Uploads an instanced multi-mesh `DagScene` (packing each unique `DagMeshSlot` once
    /// with zero vertex/cluster duplication) and an optional 3D `VoxelGiGrid`.
    pub fn upload_instanced_scene(
        &mut self,
        scene: &DagScene,
        gi: Option<&VoxelGiGrid>,
    ) -> Result<(), VisError> {
        if scene.instances.len() > 65_535 {
            return Err(VisError::CapacityExceeded(format!(
                "instance count {} exceeds max 65535",
                scene.instances.len()
            )));
        }

        let total_unique_clusters: usize =
            scene.meshes.iter().map(|m| m.dag.clusters.len()).sum();
        let total_unique_voxels: usize =
            scene.meshes.iter().map(|m| m.dag.voxels.len()).sum();

        let mut gpu_clusters = Vec::with_capacity(total_unique_clusters.max(1));
        let mut gpu_dag_meta = Vec::with_capacity(total_unique_clusters.max(1));
        let mut geom_data: Vec<u32> = Vec::with_capacity(total_unique_clusters * 192 + 1);
        let mut cluster_meta = Vec::with_capacity(total_unique_clusters);
        let mut gpu_bricks = Vec::with_capacity(total_unique_voxels.max(1));
        let mut voxel_meta = Vec::with_capacity(total_unique_voxels);
        let mut mesh_ranges: Vec<(u32, u32, u32)> = Vec::with_capacity(scene.meshes.len());
        let mut max_clusters_per_mesh = 0usize;

        for slot in &scene.meshes {
            let dag = &slot.dag;
            let cluster_offset = gpu_clusters.len() as u32;
            let cluster_count = dag.clusters.len() as u32;
            let voxel_offset = gpu_bricks.len() as u32;
            max_clusters_per_mesh = max_clusters_per_mesh.max(dag.clusters.len());
            mesh_ranges.push((cluster_offset, cluster_count, voxel_offset));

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

                let (has_child, child_sphere_center, child_sphere_radius, child_error) =
                    match c.child_group.and_then(|gid| dag.groups.get(gid)) {
                        Some(g) => (true, g.sphere_center, g.sphere_radius, g.parent_error),
                        None => (false, [0.0; 3], 0.0, 0.0),
                    };
                let (has_parent, parent_sphere_center, parent_sphere_radius, parent_error) =
                    match c.parent_group.and_then(|gid| dag.groups.get(gid)) {
                        Some(g) => (true, g.sphere_center, g.sphere_radius, g.parent_error),
                        None => (false, [0.0; 3], 0.0, 0.0),
                    };
                let (has_voxel, voxel_brick_idx) = match c.voxel_brick_idx {
                    Some(vi) => (true, voxel_offset + vi as u32),
                    None => (false, 0),
                };
                let dag_flags = u32::from(has_child)
                    | (u32::from(has_parent) << 1)
                    | (u32::from(c.is_foliage) << 2)
                    | (u32::from(has_voxel) << 3);

                gpu_dag_meta.push(GpuDagClusterMeta {
                    child_sphere_center,
                    child_sphere_radius,
                    parent_sphere_center,
                    parent_sphere_radius,
                    cone_axis: c.cone_axis,
                    cone_cos_half_angle: c.cone_cos_half_angle,
                    child_error,
                    parent_error,
                    voxel_brick_idx,
                    dag_flags,
                });
                cluster_meta.push(ClusterMeta {
                    sphere_center: c.sphere_center,
                    sphere_radius: c.sphere_radius,
                    tri_count: c.tris.len() as u32,
                    voxel_brick_idx: c.voxel_brick_idx.map(|vi| voxel_offset as usize + vi),
                });
            }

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
        }

        if gpu_clusters.is_empty() {
            gpu_clusters.push(GpuCluster::zeroed());
            gpu_dag_meta.push(GpuDagClusterMeta::zeroed());
        }
        if geom_data.is_empty() {
            geom_data.push(0);
        }
        if gpu_bricks.is_empty() {
            gpu_bricks.push(GpuVoxelBrick::zeroed());
        }

        let mut bounds_min = [f32::INFINITY; 3];
        let mut bounds_max = [f32::NEG_INFINITY; 3];
        let mut gpu_instances = Vec::with_capacity(scene.instances.len().max(1));
        let mut total_instanced_clusters = 0usize;

        for inst in &scene.instances {
            let &(cluster_offset, cluster_count, voxel_offset) =
                mesh_ranges.get(inst.mesh_id).ok_or_else(|| {
                    VisError::DeviceRequest(format!(
                        "DagInstance {} references invalid mesh_id {}",
                        inst.id, inst.mesh_id
                    ))
                })?;
            total_instanced_clusters += cluster_count as usize;
            for k in 0..3 {
                bounds_min[k] =
                    bounds_min[k].min(inst.world_bounds_center[k] - inst.world_bounds_radius);
                bounds_max[k] =
                    bounds_max[k].max(inst.world_bounds_center[k] + inst.world_bounds_radius);
            }
            gpu_instances.push(GpuInstance {
                model: inst.model_matrix,
                inv_model: inst.inv_model_matrix,
                sphere_center_scale: [
                    inst.world_bounds_center[0],
                    inst.world_bounds_center[1],
                    inst.world_bounds_center[2],
                    inst.uniform_scale,
                ],
                mesh_range: [cluster_offset, cluster_count, voxel_offset, inst.flags],
                tint_and_radius: [
                    inst.color_tint[0],
                    inst.color_tint[1],
                    inst.color_tint[2],
                    inst.world_bounds_radius,
                ],
            });
        }
        let instance_count = scene.instances.len();
        let first_inst_cluster_count = gpu_instances
            .first()
            .map_or(0, |gi| gi.mesh_range[1] as usize);
        if gpu_instances.is_empty() {
            gpu_instances.push(GpuInstance::zeroed());
        }
        if !bounds_min[0].is_finite() {
            bounds_min = [0.0; 3];
            bounds_max = [0.0; 3];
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
        let dag_meta_buf = create_storage_init(&self.device, "vis-dag-meta", &gpu_dag_meta);
        let geom_data_buf = create_storage_init(&self.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&self.device, "vis-voxel-bricks", &gpu_bricks);
        let gi_irradiance_buf = create_storage_init(&self.device, "vis-gi-irradiance", &gi_data);
        let instances_cap = gpu_instances.len();
        let instances_buf =
            create_storage_init_copy(&self.device, "vis-instances", &gpu_instances);

        let total_instanced_tris = scene.total_instanced_tri_count();
        let gpu_tri_cap = total_instanced_tris.clamp(65_536, 4_194_304);
        let gpu_voxel_cap = total_instanced_clusters.clamp(4_096, 524_288);
        let needed_items = gpu_tri_cap + gpu_voxel_cap;
        if needed_items > self.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            self.active_items_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 8) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.active_items_capacity = new_cap;
        }

        if cluster_meta.len() > self.dag_route_capacity {
            let new_cap = cluster_meta.len().next_power_of_two();
            self.dag_route_buf =
                create_pixel_storage_buf(&self.device, "vis-dag-route", new_cap);
            self.dag_route_readback_buf = create_readback_buf(&self.device, new_cap);
            self.dag_route_capacity = new_cap;
        }

        let needed_occ = total_instanced_clusters.clamp(16_384, 524_288);
        if needed_occ > self.occluded_cluster_capacity {
            let new_cap = needed_occ.next_power_of_two();
            self.occluded_clusters_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-occluded-clusters"),
                size: (new_cap * 8) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.occluded_cluster_capacity = new_cap;
        }

        let uploaded = UploadedScene {
            clusters_buf,
            dag_meta_buf,
            geom_data_buf,
            voxel_bricks_buf,
            gi_irradiance_buf,
            instances_buf,
            instances_cap,
            instance_count,
            max_clusters_per_mesh,
            first_inst_cluster_count,
            mesh_sig: hash_dag_scene_meshes(scene),
            inst_sig: hash_dag_scene_instances(scene),
            gi_origin,
            gi_inv_cell,
            gi_dims,
            bounds_min,
            bounds_max,
            gpu_tri_cap,
            gpu_voxel_cap,
            cluster_meta,
            voxel_meta,
        };
        self.scene = Some(uploaded);
        self.rebuild_scene_bind_groups();
        self.hiz_valid = false;
        self.last_vis_state = None;
        Ok(())
    }

    fn rebuild_scene_bind_groups(&mut self) {
        let Some(ref scene) = self.scene else {
            return;
        };
        self.bg_output = make_output_bg(
            &self.device,
            &self.bgl_output,
            &self.out_pixels_buf,
            &scene.gi_irradiance_buf,
        );
        self.bg_scene = Some(make_scene_bg(
            &self.device,
            &self.bgl_scene,
            scene,
            &self.active_items_buf,
        ));
        self.bg_cull = Some(make_cull_bg(
            &self.device,
            &self.bgl_cull,
            &self.cull_uniforms_buf,
            &self.vis_buf,
            &self.hiz_buf,
            &scene.clusters_buf,
            &self.cull_ids_buf,
            &self.cull_vis_buf,
            &self.cull_stats_buf,
        ));
        self.bg_dag_cut = Some(make_dag_cut_bg(
            &self.device,
            &self.bgl_dag_cut,
            &self.dag_cut_uniforms_buf,
            &scene.clusters_buf,
            &scene.dag_meta_buf,
            &self.hiz_buf,
            &self.dag_route_buf,
            &self.dag_stats_buf,
        ));
        self.bg_dag_compact = Some(make_dag_compact_bg(
            &self.device,
            &self.bgl_dag_compact,
            &self.dag_cut_uniforms_buf,
            &scene.clusters_buf,
            &scene.dag_meta_buf,
            &self.hiz_buf,
            &self.active_items_buf,
            &self.occluded_clusters_buf,
            &self.indirect_buf,
            &self.dag_stats_buf,
            &scene.instances_buf,
        ));
    }

    /// Returns true when a valid Hi-Z depth pyramid is cached for the last rendered frame.
    pub fn has_valid_hiz(&self) -> bool {
        self.hiz_valid && self.last_vis_state.is_some()
    }

    /// Builds a conservative min-depth Hierarchical-Z (Hi-Z) pyramid directly on the GPU
    /// from the visibility buffer produced by the most recent `render(...)` call.
    pub fn build_hiz_pyramid(&mut self) -> Result<(), VisError> {
        let vis_state = self.last_vis_state.ok_or(VisError::NoSceneUploaded)?;
        let (mips, total_u32s) = compute_hiz_layout(vis_state.width, vis_state.height);
        if total_u32s > self.hiz_capacity {
            let new_cap = total_u32s.next_power_of_two();
            self.hiz_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-hiz-pyramid"),
                size: (new_cap * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.hiz_capacity = new_cap;
            self.rebuild_scene_bind_groups();
        }
        let bg_cull = self.bg_cull.as_ref().ok_or(VisError::NoSceneUploaded)?;
        let mip_table = pack_mip_table(&mips);
        let flags = if vis_state.two_pass { 2u32 } else { 0u32 };
        let mip_count = mips.len() as u32;

        let stride = CULL_UNIFORM_STRIDE as usize;
        let u_size = std::mem::size_of::<CullUniforms>();
        let mut staging = vec![0_u8; mips.len() * stride];

        // Step 0: unpack mip0 from vis_buf -> hiz_pyramid[0..]
        let u0 = CullUniforms {
            view_proj: [[0.0; 4]; 4],
            frustum_planes: [[0.0; 4]; 6],
            depth_params: [vis_state.near_z, vis_state.far_z, 0.0, 0.0],
            screen_and_counts: [vis_state.width, vis_state.height, 0, flags],
            mip_dims: [vis_state.width, vis_state.height, vis_state.width, vis_state.height],
            mip_offsets: [0, mips[0].offset, mip_count, 0],
            mip_table,
        };
        staging[0..u_size].copy_from_slice(bytemuck::bytes_of(&u0));

        // Steps 1..N: downsample mip (m-1) -> mip m
        for m in 1..mips.len() {
            let src = mips[m - 1];
            let dst = mips[m];
            let um = CullUniforms {
                view_proj: [[0.0; 4]; 4],
                frustum_planes: [[0.0; 4]; 6],
                depth_params: [vis_state.near_z, vis_state.far_z, 0.0, 0.0],
                screen_and_counts: [vis_state.width, vis_state.height, 0, flags],
                mip_dims: [src.width, src.height, dst.width, dst.height],
                mip_offsets: [src.offset, dst.offset, mip_count, 0],
                mip_table,
            };
            let off = m * stride;
            staging[off..off + u_size].copy_from_slice(bytemuck::bytes_of(&um));
        }

        self.queue
            .write_buffer(&self.cull_uniform_upload_buf, 0, &staging);

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-hiz-encoder"),
            });

        encode_hiz_build(
            &mut encoder,
            &self.cull_uniform_upload_buf,
            &self.cull_uniforms_buf,
            &self.hiz_mip0_pipeline,
            &self.hiz_downsample_pipeline,
            bg_cull,
            vis_state.width,
            vis_state.height,
            &mips,
        );

        gpu::submit(&self.queue, Some(encoder.finish()));
        gpu::wait_idle(&self.device);
        self.hiz_mips = mips;
        self.hiz_valid = true;
        Ok(())
    }

    /// Runs GPU compute Frustum + optional Hi-Z Occlusion culling over `cluster_ids`.
    /// Returns a `0`/`1` visibility mask (1 = visible) aligned with `cluster_ids` and `GpuCullStats`.
    pub fn gpu_cull_clusters(
        &mut self,
        view: &CameraView,
        cluster_ids: &[u32],
        use_hiz: bool,
    ) -> Result<(Vec<u32>, GpuCullStats), VisError> {
        if self.scene.is_none() {
            return Err(VisError::NoSceneUploaded);
        }
        if cluster_ids.is_empty() {
            return Ok((Vec::new(), GpuCullStats::default()));
        }

        if cluster_ids.len() > self.cull_cluster_capacity {
            let new_cap = cluster_ids.len().next_power_of_two();
            self.cull_ids_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-cull-cluster-ids"),
                size: (new_cap * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.cull_vis_buf =
                create_pixel_storage_buf(&self.device, "vis-cull-out-vis", new_cap);
            self.cull_readback_buf = create_readback_buf(&self.device, new_cap);
            self.cull_cluster_capacity = new_cap;
            let scene = self.scene.as_ref().expect("scene checked");
            self.bg_cull = Some(make_cull_bg(
                &self.device,
                &self.bgl_cull,
                &self.cull_uniforms_buf,
                &self.vis_buf,
                &self.hiz_buf,
                &scene.clusters_buf,
                &self.cull_ids_buf,
                &self.cull_vis_buf,
                &self.cull_stats_buf,
            ));
        }

        let scene = self.scene.as_ref().expect("scene checked");
        let bg_cull = self.bg_cull.as_ref().expect("bg_cull initialized");

        let w = view.viewport_w.max(1);
        let h = view.viewport_h.max(1);
        let hiz_ready = use_hiz
            && self.hiz_valid
            && self
                .last_vis_state
                .is_some_and(|st| st.width == w && st.height == h);

        let (near_z, far_z, two_pass) = if hiz_ready {
            let st = self.last_vis_state.unwrap();
            (st.near_z, st.far_z, st.two_pass)
        } else {
            let mut max_d = 0.0_f32;
            for &cid in cluster_ids {
                if let Some(m) = scene.cluster_meta.get(cid as usize) {
                    max_d = max_d.max(dist3(view.eye, m.sphere_center) + m.sphere_radius);
                }
            }
            (0.05_f32, (max_d * 1.15).max(5000.0), false)
        };

        let (forward, right, up, tan_half_v, tan_half_h, view_proj) =
            build_camera_matrices(view, w, h);
        let frustum_planes =
            build_frustum_planes(view.eye, forward, right, up, tan_half_v, tan_half_h, near_z, far_z);

        let flags = u32::from(hiz_ready) | (u32::from(two_pass) << 1);
        let mip_count = if hiz_ready {
            self.hiz_mips.len() as u32
        } else {
            0
        };
        let cu = CullUniforms {
            view_proj,
            frustum_planes,
            depth_params: [near_z, far_z, 0.0, 0.0],
            screen_and_counts: [w, h, cluster_ids.len() as u32, flags],
            mip_dims: [0; 4],
            mip_offsets: [0, 0, mip_count, 0],
            mip_table: pack_mip_table(&self.hiz_mips),
        };

        self.queue
            .write_buffer(&self.cull_uniforms_buf, 0, bytemuck::bytes_of(&cu));
        self.queue
            .write_buffer(&self.cull_ids_buf, 0, bytemuck::cast_slice(cluster_ids));
        let zero_stats = [0_u32; 4];
        self.queue
            .write_buffer(&self.cull_stats_buf, 0, bytemuck::cast_slice(&zero_stats));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-cull-encoder"),
            });
        {
            let (wx, wy) = dispatch_1d_grid((cluster_ids.len() as u32).div_ceil(64));
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-cull-clusters-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.cull_clusters_pipeline);
            pass.set_bind_group(0, bg_cull, &[]);
            pass.dispatch_workgroups(wx, wy, 1);
        }

        let vis_bytes = (cluster_ids.len() * 4) as u64;
        encoder.copy_buffer_to_buffer(&self.cull_vis_buf, 0, &self.cull_readback_buf, 0, vis_bytes);
        encoder.copy_buffer_to_buffer(&self.cull_stats_buf, 0, &self.cull_stats_readback_buf, 0, 16);
        gpu::submit(&self.queue, Some(encoder.finish()));

        let vis_mask = readback_u32_vec(&self.device, &self.cull_readback_buf, cluster_ids.len())?;
        let stats_raw = readback_u32_vec(&self.device, &self.cull_stats_readback_buf, 4)?;

        let stats = GpuCullStats {
            total_clusters: cluster_ids.len() as u32,
            visible_clusters: stats_raw[0],
            frustum_culled: stats_raw[1],
            hiz_culled: stats_raw[2],
        };
        Ok((vis_mask, stats))
    }

    /// Two-step AG-5 render: culls `cut`'s clusters against frustum + previous frame's Hi-Z
    /// pyramid (when available at matching dimensions), renders surviving clusters, and updates Hi-Z.
    pub fn render_hiz_occluded(
        &mut self,
        view: &CameraView,
        cut: &CutSelection,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(RenderedFrame, GpuCullStats), VisError> {
        let mut all_clusters: Vec<u32> = Vec::with_capacity(cut.hw_clusters.len() + cut.sw_clusters.len());
        all_clusters.extend(cut.hw_clusters.iter().map(|&id| id as u32));
        let hw_len = all_clusters.len();
        all_clusters.extend(cut.sw_clusters.iter().map(|&id| id as u32));

        let use_hiz = self.hiz_valid
            && self
                .last_vis_state
                .is_some_and(|st| st.width == width && st.height == height);

        let mut cull_view = view.clone();
        cull_view.viewport_w = width;
        cull_view.viewport_h = height;

        let (mask, stats) = self.gpu_cull_clusters(&cull_view, &all_clusters, use_hiz)?;
        let scene = self.scene.as_ref().ok_or(VisError::NoSceneUploaded)?;

        let mut filtered = CutSelection {
            hw_clusters: Vec::with_capacity(cut.hw_clusters.len()),
            sw_clusters: Vec::with_capacity(cut.sw_clusters.len()),
            voxel_bricks: cut.voxel_bricks.clone(),
            culled_frustum: cut.culled_frustum + (stats.frustum_culled + stats.hiz_culled) as usize,
            culled_backface: cut.culled_backface,
            culled_subpixel: cut.culled_subpixel,
            active_tris: 0,
        };
        for (i, &cid_u32) in all_clusters.iter().enumerate() {
            if mask[i] != 0 {
                let cid = cid_u32 as usize;
                let tris = scene
                    .cluster_meta
                    .get(cid)
                    .map_or(0, |m| m.tri_count as usize);
                filtered.active_tris += tris;
                if i < hw_len {
                    filtered.hw_clusters.push(cid);
                } else {
                    filtered.sw_clusters.push(cid);
                }
            }
        }

        let frame = self.render(view, &filtered, mode, width, height)?;
        self.build_hiz_pyramid()?;
        Ok((frame, stats))
    }

    /// Lock-free parallel GPU Cluster DAG Cut selection (`AG-6`).
    /// Evaluates every cluster in parallel via `select_dag_cut`, producing a `CutSelection`
    /// partitioned across HW clusters, SW clusters, and `VoxelBrickLod` far-field bricks.
    pub fn gpu_select_cut(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        use_hiz: bool,
    ) -> Result<(CutSelection, GpuDagCutStats), VisError> {
        let scene = self.scene.as_ref().ok_or(VisError::NoSceneUploaded)?;
        let cluster_count = scene.cluster_meta.len();
        if cluster_count == 0 {
            return Ok((CutSelection::default(), GpuDagCutStats::default()));
        }

        let w = view.viewport_w.max(1);
        let h = view.viewport_h.max(1);
        let hiz_ready = use_hiz
            && self.hiz_valid
            && self
                .last_vis_state
                .is_some_and(|st| st.width == w && st.height == h);
        let (near_z, far_z, two_pass) = if hiz_ready {
            let st = self.last_vis_state.unwrap();
            (st.near_z, st.far_z, st.two_pass)
        } else {
            (0.05_f32, 5000.0_f32, false)
        };

        let (forward, right, up, _tan_half_v, _tan_half_h, view_proj) =
            build_camera_matrices(view, w, h);
        let frustum_planes =
            build_cpu_compatible_frustum_planes(view.eye, view.fov_y_rad, w, h, forward, right, up);
        let half_fov = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let proj_scale = (h as f32) / (2.0 * half_fov);

        let flags = u32::from(view.enable_frustum)
            | (u32::from(view.enable_backface) << 1)
            | (u32::from(hiz_ready) << 2)
            | (u32::from(two_pass) << 3);
        let mip_count = if hiz_ready {
            self.hiz_mips.len() as u32
        } else {
            0
        };

        let dcu = DagCutUniforms {
            view_proj,
            frustum_planes,
            cam_eye_proj_scale: [view.eye[0], view.eye[1], view.eye[2], proj_scale],
            cut_params: [
                cfg.target_err_px,
                cfg.sw_threshold_px,
                cfg.voxel_crossover_px,
                cfg.subpixel_cull_px,
            ],
            depth_params: [near_z, far_z, 0.0, 0.0],
            screen_and_flags: [w, h, cluster_count as u32, flags],
            mip_info_hdr: [mip_count, 0, 0, 0],
            mip_table: pack_mip_table(&self.hiz_mips),
        };

        let bg_dag_cut = self.bg_dag_cut.as_ref().ok_or(VisError::NoSceneUploaded)?;
        self.queue
            .write_buffer(&self.dag_cut_uniforms_buf, 0, bytemuck::bytes_of(&dcu));
        let zero_stats = [0_u32; 9];
        self.queue
            .write_buffer(&self.dag_stats_buf, 0, bytemuck::cast_slice(&zero_stats));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-dag-cut-encoder"),
            });
        {
            let (wx, wy) = dispatch_1d_grid((cluster_count as u32).div_ceil(64));
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-dag-cut-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.dag_cut_pipeline);
            pass.set_bind_group(0, bg_dag_cut, &[]);
            pass.dispatch_workgroups(wx, wy, 1);
        }

        let route_bytes = (cluster_count * 4) as u64;
        encoder.copy_buffer_to_buffer(
            &self.dag_route_buf,
            0,
            &self.dag_route_readback_buf,
            0,
            route_bytes,
        );
        encoder.copy_buffer_to_buffer(
            &self.dag_stats_buf,
            0,
            &self.dag_stats_readback_buf,
            0,
            32,
        );
        gpu::submit(&self.queue, Some(encoder.finish()));

        let routes = readback_u32_vec(&self.device, &self.dag_route_readback_buf, cluster_count)?;
        let raw_stats = readback_u32_vec(&self.device, &self.dag_stats_readback_buf, 8)?;

        let stats = GpuDagCutStats {
            hw_clusters: raw_stats[0],
            sw_clusters: raw_stats[1],
            voxel_bricks: raw_stats[2],
            frustum_culled: raw_stats[3],
            backface_culled: raw_stats[4],
            subpixel_culled: raw_stats[5],
            hiz_culled: raw_stats[6],
            total_on_cut: raw_stats[7],
            disoccluded_clusters: 0,
        };

        let mut cut = CutSelection {
            hw_clusters: Vec::with_capacity(stats.hw_clusters as usize),
            sw_clusters: Vec::with_capacity(stats.sw_clusters as usize),
            voxel_bricks: Vec::with_capacity(stats.voxel_bricks as usize),
            culled_frustum: stats.frustum_culled as usize,
            culled_backface: stats.backface_culled as usize,
            culled_subpixel: stats.subpixel_culled as usize,
            active_tris: 0,
        };

        for (cid, &route) in routes.iter().enumerate() {
            let meta = &scene.cluster_meta[cid];
            match route {
                1 => {
                    cut.hw_clusters.push(cid);
                    cut.active_tris += meta.tri_count as usize;
                }
                2 => {
                    cut.sw_clusters.push(cid);
                    cut.active_tris += meta.tri_count as usize;
                }
                3 => {
                    if let Some(vi) = meta.voxel_brick_idx {
                        cut.voxel_bricks.push(vi);
                    }
                }
                _ => {}
            }
        }

        Ok((cut, stats))
    }

    /// End-to-end GPU-driven `AG-6` frame: runs parallel GPU DAG cut selection (with Hi-Z
    /// occlusion when cached from prior frame), renders the surviving cut, and rebuilds Hi-Z.
    pub fn render_gpu_driven(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(RenderedFrame, CutSelection, GpuDagCutStats), VisError> {
        let mut cut_view = view.clone();
        cut_view.viewport_w = width;
        cut_view.viewport_h = height;

        let (cut, stats) = self.gpu_select_cut(&cut_view, cfg, true)?;
        let frame = self.render(view, &cut, mode, width, height)?;
        self.build_hiz_pyramid()?;
        Ok((frame, cut, stats))
    }

    /// Zero-readback GPU-driven `AG-7` two-pass frame:
    /// 1. `dag_cut_compact_pass1` selects the Cluster DAG cut & atomically compacts visible vs
    ///    prev-frame-Hi-Z-occluded items cleanly on GPU without CPU readback.
    /// 2. Pass 1 indirect Visibility Buffer Depth+ID rasterizes Pass-1 surviving items and builds
    ///    the mid-frame Hi-Z depth pyramid.
    /// 3. `dag_cut_compact_pass2` tests Pass-1 occluded clusters against the fresh mid-frame Hi-Z,
    ///    compacts any newly disoccluded items, and rasterizes Pass 2 in the same frame before shading.
    pub fn render_gpu_driven_two_pass(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(RenderedFrame, GpuDagCutStats), VisError> {
        self.render_two_pass_internal(view, cfg, mode, width, height)
    }

    /// Zero-readback GPU-driven `AG-8` instanced two-pass frame over a `DagScene`.
    /// Synchronizes `scene` if not yet uploaded (or if instances changed) without duplicating
    /// vertex or cluster buffers, then executes the two-pass Hi-Z + Visibility Buffer pipeline.
    pub fn render_instanced_two_pass(
        &mut self,
        scene: &DagScene,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(RenderedFrame, GpuDagCutStats), VisError> {
        self.sync_instanced_scene(scene)?;
        self.render_two_pass_internal(view, cfg, mode, width, height)
    }

    fn sync_instanced_scene(&mut self, scene: &DagScene) -> Result<(), VisError> {
        let mesh_sig = hash_dag_scene_meshes(scene);
        let inst_sig = hash_dag_scene_instances(scene);

        let needs_full_upload = match self.scene.as_ref() {
            None => true,
            Some(uploaded) => uploaded.mesh_sig != mesh_sig,
        };
        if needs_full_upload {
            return self.upload_instanced_scene(scene, None);
        }

        let uploaded = self.scene.as_ref().expect("scene checked");
        if uploaded.inst_sig == inst_sig {
            return Ok(());
        }

        let instance_count = scene.instances.len();
        if instance_count > 65_535 {
            return Err(VisError::CapacityExceeded(format!(
                "instance count {instance_count} exceeds max 65535"
            )));
        }

        let mut total_instanced_clusters = 0usize;
        for inst in &scene.instances {
            let slot = scene.meshes.get(inst.mesh_id).ok_or_else(|| {
                VisError::DeviceRequest(format!(
                    "DagInstance {} references invalid mesh_id {}",
                    inst.id, inst.mesh_id
                ))
            })?;
            total_instanced_clusters += slot.dag.clusters.len();
        }
        let total_instanced_tris = scene.total_instanced_tri_count();
        let gpu_tri_cap = total_instanced_tris.clamp(65_536, 4_194_304);
        let gpu_voxel_cap = total_instanced_clusters.clamp(4_096, 524_288);
        let needed_occ = total_instanced_clusters.clamp(16_384, 524_288);

        if instance_count > uploaded.instances_cap
            || (gpu_tri_cap + gpu_voxel_cap) > self.active_items_capacity
            || needed_occ > self.occluded_cluster_capacity
        {
            return self.upload_instanced_scene(scene, None);
        }

        let mut mesh_ranges: Vec<(u32, u32, u32)> = Vec::with_capacity(scene.meshes.len());
        let mut cluster_off = 0u32;
        let mut voxel_off = 0u32;
        for slot in &scene.meshes {
            let cc = slot.dag.clusters.len() as u32;
            mesh_ranges.push((cluster_off, cc, voxel_off));
            cluster_off += cc;
            voxel_off += slot.dag.voxels.len() as u32;
        }

        let mut bounds_min = [f32::INFINITY; 3];
        let mut bounds_max = [f32::NEG_INFINITY; 3];
        let mut gpu_instances = Vec::with_capacity(instance_count.max(1));
        for inst in &scene.instances {
            let &(cluster_offset, cluster_count, voxel_offset) = &mesh_ranges[inst.mesh_id];
            for k in 0..3 {
                bounds_min[k] =
                    bounds_min[k].min(inst.world_bounds_center[k] - inst.world_bounds_radius);
                bounds_max[k] =
                    bounds_max[k].max(inst.world_bounds_center[k] + inst.world_bounds_radius);
            }
            gpu_instances.push(GpuInstance {
                model: inst.model_matrix,
                inv_model: inst.inv_model_matrix,
                sphere_center_scale: [
                    inst.world_bounds_center[0],
                    inst.world_bounds_center[1],
                    inst.world_bounds_center[2],
                    inst.uniform_scale,
                ],
                mesh_range: [cluster_offset, cluster_count, voxel_offset, inst.flags],
                tint_and_radius: [
                    inst.color_tint[0],
                    inst.color_tint[1],
                    inst.color_tint[2],
                    inst.world_bounds_radius,
                ],
            });
        }
        let first_inst_cluster_count = gpu_instances
            .first()
            .map_or(0, |gi| gi.mesh_range[1] as usize);
        if gpu_instances.is_empty() {
            gpu_instances.push(GpuInstance::zeroed());
        }
        if !bounds_min[0].is_finite() {
            bounds_min = [0.0; 3];
            bounds_max = [0.0; 3];
        }

        let uploaded_mut = self.scene.as_mut().expect("scene checked");
        self.queue.write_buffer(
            &uploaded_mut.instances_buf,
            0,
            bytemuck::cast_slice(&gpu_instances),
        );
        uploaded_mut.instance_count = instance_count;
        uploaded_mut.first_inst_cluster_count = first_inst_cluster_count;
        uploaded_mut.bounds_min = bounds_min;
        uploaded_mut.bounds_max = bounds_max;
        uploaded_mut.gpu_tri_cap = gpu_tri_cap;
        uploaded_mut.gpu_voxel_cap = gpu_voxel_cap;
        uploaded_mut.inst_sig = inst_sig;
        self.hiz_valid = false;
        Ok(())
    }

    fn render_two_pass_internal(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(RenderedFrame, GpuDagCutStats), VisError> {
        if width == 0 || height == 0 {
            return Err(VisError::InvalidDimensions { width, height });
        }
        let Some((
            cluster_count,
            instance_count,
            max_clusters_per_mesh,
            first_inst_cluster_count,
            gpu_tri_cap,
            gpu_voxel_cap,
            bounds_min,
            bounds_max,
            gi_origin,
            gi_inv_cell,
            gi_dims,
        )) = self.scene.as_ref().map(|s| {
            (
                s.cluster_meta.len(),
                s.instance_count,
                s.max_clusters_per_mesh,
                s.first_inst_cluster_count,
                s.gpu_tri_cap,
                s.gpu_voxel_cap,
                s.bounds_min,
                s.bounds_max,
                s.gi_origin,
                s.gi_inv_cell,
                s.gi_dims,
            )
        })
        else {
            return Err(VisError::NoSceneUploaded);
        };
        if instance_count > 65_535 {
            return Err(VisError::CapacityExceeded(format!(
                "instance count {instance_count} exceeds max 65535"
            )));
        }

        let mut prev_hiz_usable = self.hiz_valid
            && self
                .last_vis_state
                .is_some_and(|st| st.width == width && st.height == height && st.two_pass);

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
            );
            self.rebuild_scene_bind_groups();
            prev_hiz_usable = false;
        }

        let (mips, total_hiz_u32s) = compute_hiz_layout(width, height);
        if total_hiz_u32s > self.hiz_capacity {
            let new_cap = total_hiz_u32s.next_power_of_two();
            self.hiz_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-hiz-pyramid"),
                size: (new_cap * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            self.hiz_capacity = new_cap;
            self.rebuild_scene_bind_groups();
            prev_hiz_usable = false;
        }

        let mut d2_min = 0.0_f32;
        let mut d2_max = 0.0_f32;
        for k in 0..3 {
            let e = view.eye[k];
            let lo = bounds_min[k];
            let hi = bounds_max[k];
            if e < lo {
                d2_min += (lo - e) * (lo - e);
            } else if e > hi {
                d2_min += (e - hi) * (e - hi);
            }
            let f = (e - lo).abs().max((e - hi).abs());
            d2_max += f * f;
        }
        let near_z = (d2_min.sqrt() * 0.5).clamp(0.1, 4.0);
        let far_z = (d2_max.sqrt() * 1.15).max(near_z + 100.0);
        let prev_near_z = if prev_hiz_usable {
            self.last_vis_state.unwrap().near_z
        } else {
            near_z
        };

        let (forward, right, up, tan_half_v, tan_half_h, view_proj) =
            build_camera_matrices(view, width, height);
        let frustum_planes =
            build_cpu_compatible_frustum_planes(view.eye, view.fov_y_rad, width, height, forward, right, up);
        let proj_scale = (height as f32) / (2.0 * tan_half_v.max(1e-4));

        let flags = u32::from(view.enable_frustum)
            | (u32::from(view.enable_backface) << 1)
            | (u32::from(prev_hiz_usable) << 2)
            | 8u32; // always two-pass float depth
        let prev_mip_count = if prev_hiz_usable {
            self.hiz_mips.len() as u32
        } else {
            0
        };
        let mip_count = mips.len() as u32;
        let mip_table = pack_mip_table(&mips);

        let dcu = DagCutUniforms {
            view_proj,
            frustum_planes,
            cam_eye_proj_scale: [view.eye[0], view.eye[1], view.eye[2], proj_scale],
            cut_params: [
                cfg.target_err_px,
                cfg.sw_threshold_px,
                cfg.voxel_crossover_px,
                cfg.subpixel_cull_px,
            ],
            depth_params: [near_z, far_z, prev_near_z, 0.0],
            screen_and_flags: [width, height, cluster_count as u32, flags],
            mip_info_hdr: [
                prev_mip_count,
                mip_count,
                self.occluded_cluster_capacity as u32,
                instance_count as u32,
            ],
            mip_table,
        };
        self.queue
            .write_buffer(&self.dag_cut_uniforms_buf, 0, bytemuck::bytes_of(&dcu));

        let sun_dir = normalize3_or([0.55, 0.78, 0.30], [0.0, 1.0, 0.0]);
        let uniforms = Uniforms {
            view_proj,
            cam_eye: [view.eye[0], view.eye[1], view.eye[2], near_z],
            cam_right: [right[0], right[1], right[2], far_z],
            cam_up: [up[0], up[1], up[2], tan_half_v],
            cam_forward: [forward[0], forward[1], forward[2], tan_half_h],
            gi_origin_cell: [gi_origin[0], gi_origin[1], gi_origin[2], gi_inv_cell],
            gi_dims,
            screen_params: [
                width,
                height,
                mode.as_u32(),
                u32::from(view.enable_backface),
            ],
            counts: [
                gpu_tri_cap as u32,
                gpu_voxel_cap as u32,
                MAX_LARGE_TRIS,
                MAX_LARGE_VOXELS,
            ],
            sun_dir: [sun_dir[0], sun_dir[1], sun_dir[2], 1.0],
        };
        self.queue
            .write_buffer(&self.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));

        let mut init_indirect = [0_u32; 32];
        init_indirect[1] = 1;
        init_indirect[2] = 1;
        init_indirect[5] = 1;
        init_indirect[6] = 1;
        init_indirect[30] = gpu_tri_cap as u32;
        init_indirect[31] = gpu_voxel_cap as u32;
        self.queue
            .write_buffer(&self.indirect_buf, 0, bytemuck::cast_slice(&init_indirect));

        let zero_stats = [0_u32; 9];
        self.queue
            .write_buffer(&self.dag_stats_buf, 0, bytemuck::cast_slice(&zero_stats));

        // Upload Hi-Z uniform slabs once (used by both Mid-Frame Hi-Z and Final Hi-Z passes).
        let stride = CULL_UNIFORM_STRIDE as usize;
        let u_size = std::mem::size_of::<CullUniforms>();
        let mut hiz_staging = vec![0_u8; mips.len() * stride];
        let u0 = CullUniforms {
            view_proj: [[0.0; 4]; 4],
            frustum_planes: [[0.0; 4]; 6],
            depth_params: [near_z, far_z, 0.0, 0.0],
            screen_and_counts: [width, height, 0, 2],
            mip_dims: [width, height, width, height],
            mip_offsets: [0, mips[0].offset, mip_count, 0],
            mip_table,
        };
        hiz_staging[0..u_size].copy_from_slice(bytemuck::bytes_of(&u0));
        for m in 1..mips.len() {
            let src = mips[m - 1];
            let dst = mips[m];
            let um = CullUniforms {
                view_proj: [[0.0; 4]; 4],
                frustum_planes: [[0.0; 4]; 6],
                depth_params: [near_z, far_z, 0.0, 0.0],
                screen_and_counts: [width, height, 0, 2],
                mip_dims: [src.width, src.height, dst.width, dst.height],
                mip_offsets: [src.offset, dst.offset, mip_count, 0],
                mip_table,
            };
            let off = m * stride;
            hiz_staging[off..off + u_size].copy_from_slice(bytemuck::bytes_of(&um));
        }
        self.queue
            .write_buffer(&self.cull_uniform_upload_buf, 0, &hiz_staging);

        let bg_scene = self.bg_scene.as_ref().ok_or(VisError::NoSceneUploaded)?;
        let bg_cull = self.bg_cull.as_ref().ok_or(VisError::NoSceneUploaded)?;
        let bg_dag_compact = self
            .bg_dag_compact
            .as_ref()
            .ok_or(VisError::NoSceneUploaded)?;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-two-pass-gpu-encoder"),
            });

        let wg_screen_x = width.div_ceil(16);
        let wg_screen_y = height.div_ceil(16);

        // 1. Clear vis_buffer (both depth + id slices).
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-two-pass-clear"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.clear_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, &self.bg_empty, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        // 2. Pass-1 Parallel DAG cut + atomic compaction.
        if instance_count == 1 && first_inst_cluster_count > 0 {
            let (wx, wy) = dispatch_1d_grid((first_inst_cluster_count as u32).div_ceil(64));
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-dag-compact-pass1"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.dag_compact_pass1_pipeline);
            pass.set_bind_group(0, bg_dag_compact, &[]);
            pass.dispatch_workgroups(wx, wy, 1);
        } else if instance_count > 1 && max_clusters_per_mesh > 0 {
            let wx = (max_clusters_per_mesh as u32).div_ceil(64);
            let wy = instance_count as u32;
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-dag-compact-pass1"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.dag_compact_pass1_pipeline);
            pass.set_bind_group(0, bg_dag_compact, &[]);
            pass.dispatch_workgroups(wx, wy, 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-build-indirect-pass1"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.build_indirect_pass1_pipeline);
            pass.set_bind_group(0, bg_dag_compact, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.indirect_buf,
            0,
            &self.indirect_args_buf,
            0,
            INDIRECT_BYTES,
        );

        // 3. Pass-1 Depth + Large Queue -> Finalize -> Large Depth -> Pass-1 ID.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p1-depth-small"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_small_gpu_pass1_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 32);

            pass.set_pipeline(&self.raster_voxels_gpu_pass1_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 48);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p1-finalize-large"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.finalize_indirect_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, &self.bg_empty, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.indirect_buf,
            0,
            &self.indirect_args_buf,
            0,
            INDIRECT_BYTES,
        );
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p1-depth-large"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_large_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);

            pass.set_pipeline(&self.raster_voxels_large_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p1-id"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_small_gpu_pass1_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 32);

            pass.set_pipeline(&self.raster_tris_large_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);

            pass.set_pipeline(&self.raster_voxels_gpu_pass1_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 48);

            pass.set_pipeline(&self.raster_voxels_large_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
        }

        // 4. Mid-frame Hi-Z rebuild (covers Pass-1 rendered geometry).
        encode_hiz_build(
            &mut encoder,
            &self.cull_uniform_upload_buf,
            &self.cull_uniforms_buf,
            &self.hiz_mip0_pipeline,
            &self.hiz_downsample_pipeline,
            bg_cull,
            width,
            height,
            &mips,
        );

        // 5. Pass-2 Disocclusion test & compaction (indirect over occluded_clusters).
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-dag-compact-pass2"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.dag_compact_pass2_pipeline);
            pass.set_bind_group(0, bg_dag_compact, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 64);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-build-indirect-pass2"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.build_indirect_pass2_pipeline);
            pass.set_bind_group(0, bg_dag_compact, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.indirect_buf,
            0,
            &self.indirect_args_buf,
            0,
            INDIRECT_BYTES,
        );

        // 6. Pass-2 Depth + Large -> Finalize -> Large Depth -> Pass-2 ID.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p2-depth-small"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_small_gpu_pass2_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 80);

            pass.set_pipeline(&self.raster_voxels_gpu_pass2_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 96);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p2-finalize-large"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.finalize_indirect_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, &self.bg_empty, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.indirect_buf,
            0,
            &self.indirect_args_buf,
            0,
            INDIRECT_BYTES,
        );
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p2-depth-large"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_large_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);

            pass.set_pipeline(&self.raster_voxels_large_depth_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-p2-id"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.raster_tris_small_gpu_pass2_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 80);

            pass.set_pipeline(&self.raster_tris_large_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);

            pass.set_pipeline(&self.raster_voxels_gpu_pass2_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 96);

            pass.set_pipeline(&self.raster_voxels_large_id_pipeline);
            pass.set_bind_group(0, &self.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
            pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
        }

        // 7. Final Hi-Z rebuild (includes newly disoccluded Pass-2 geometry for next frame).
        encode_hiz_build(
            &mut encoder,
            &self.cull_uniform_upload_buf,
            &self.cull_uniforms_buf,
            &self.hiz_mip0_pipeline,
            &self.hiz_downsample_pipeline,
            bg_cull,
            width,
            height,
            &mips,
        );

        // 8. Shade Visibility Buffer -> out_pixels_buf.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-two-pass-shade"),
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
        encoder.copy_buffer_to_buffer(&self.dag_stats_buf, 0, &self.dag_stats_readback_buf, 0, 36);

        gpu::submit(&self.queue, Some(encoder.finish()));

        let pixels = readback_bytes(&self.device, &self.readback_buf, pixel_count * 4)?;
        let raw_stats = readback_u32_vec(&self.device, &self.dag_stats_readback_buf, 9)?;

        self.hiz_mips = mips;
        self.hiz_valid = true;
        self.last_vis_state = Some(LastVisState {
            width,
            height,
            near_z,
            far_z,
            two_pass: true,
        });

        let stats = GpuDagCutStats {
            hw_clusters: raw_stats[0],
            sw_clusters: raw_stats[1],
            voxel_bricks: raw_stats[2],
            frustum_culled: raw_stats[3],
            backface_culled: raw_stats[4],
            subpixel_culled: raw_stats[5],
            hiz_culled: raw_stats[6],
            total_on_cut: raw_stats[7],
            disoccluded_clusters: raw_stats[8],
        };

        Ok((
            RenderedFrame {
                width,
                height,
                pixels,
            },
            stats,
        ))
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
                self.scratch_active_items.push([0, base | ti]);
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
            self.scratch_active_items.push([0, vi as u32]);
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
            );
            self.bg_output = make_output_bg(
                &self.device,
                &self.bgl_output,
                &self.out_pixels_buf,
                &scene.gi_irradiance_buf,
            );
            self.bg_cull = Some(make_cull_bg(
                &self.device,
                &self.bgl_cull,
                &self.cull_uniforms_buf,
                &self.vis_buf,
                &self.hiz_buf,
                &scene.clusters_buf,
                &self.cull_ids_buf,
                &self.cull_vis_buf,
                &self.cull_stats_buf,
            ));
        }
        self.hiz_valid = false;

        let needed_items = self.scratch_active_items.len().max(1);
        if needed_items > self.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            self.active_items_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 8) as u64,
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
            pass.set_bind_group(1, &self.bg_empty, &[]);
            pass.set_bind_group(2, &self.bg_large, &[]);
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
                pass.set_bind_group(1, &self.bg_empty, &[]);
                pass.set_bind_group(2, &self.bg_large, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &self.indirect_buf,
                0,
                &self.indirect_args_buf,
                0,
                INDIRECT_BYTES,
            );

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
                    pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);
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
                    pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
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
                    pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 0);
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
                    pass.dispatch_workgroups_indirect(&self.indirect_args_buf, 16);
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

        gpu::submit(&self.queue, Some(encoder.finish()));

        let slice = self.readback_buf.slice(0..byte_len);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        gpu::wait_idle(&self.device);
        rx.recv()
            .map_err(|e| VisError::BufferReadback(format!("channel recv failed: {e}")))?
            .map_err(|e| VisError::BufferReadback(format!("map_async failed: {e:?}")))?;

        let view_bytes = slice.get_mapped_range().expect("the buffer is mapped");
        let pixels = view_bytes.to_vec();
        drop(view_bytes);
        self.readback_buf.unmap();

        self.last_vis_state = Some(LastVisState {
            width,
            height,
            near_z,
            far_z,
            two_pass,
        });
        self.hiz_valid = false;

        Ok(RenderedFrame {
            width,
            height,
            pixels,
        })
    }
}

fn readback_u32_vec(
    device: &wgpu::Device,
    readback_buf: &wgpu::Buffer,
    count: usize,
) -> Result<Vec<u32>, VisError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let byte_len = (count * 4) as u64;
    let slice = readback_buf.slice(0..byte_len);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    gpu::wait_idle(device);
    rx.recv()
        .map_err(|e| VisError::BufferReadback(format!("channel recv failed: {e}")))?
        .map_err(|e| VisError::BufferReadback(format!("map_async failed: {e:?}")))?;
    let bytes = slice.get_mapped_range().expect("the buffer is mapped");
    let out: Vec<u32> = bytemuck::cast_slice(&bytes).to_vec();
    drop(bytes);
    readback_buf.unmap();
    Ok(out)
}

fn compute_hiz_layout(width: u32, height: u32) -> (Vec<HizMipInfo>, usize) {
    let mut mips = Vec::with_capacity(MAX_HIZ_MIPS);
    let mut w = width.max(1);
    let mut h = height.max(1);
    let mut offset = 0_u32;
    for _ in 0..MAX_HIZ_MIPS {
        mips.push(HizMipInfo { width: w, height: h, offset });
        offset = offset.saturating_add(w.saturating_mul(h));
        if w == 1 && h == 1 {
            break;
        }
        w = w.div_ceil(2);
        h = h.div_ceil(2);
    }
    (mips, offset as usize)
}

fn pack_mip_table(mips: &[HizMipInfo]) -> [[u32; 4]; MAX_HIZ_MIPS] {
    let mut table = [[0_u32; 4]; MAX_HIZ_MIPS];
    for (i, m) in mips.iter().take(MAX_HIZ_MIPS).enumerate() {
        table[i] = [m.width, m.height, m.offset, 0];
    }
    table
}

#[allow(clippy::too_many_arguments)]
fn build_frustum_planes(
    eye: [f32; 3],
    forward: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    tan_half_v: f32,
    tan_half_h: f32,
    near_z: f32,
    far_z: f32,
) -> [[f32; 4]; 6] {
    let make_plane = |n_unnorm: [f32; 3], pt: [f32; 3]| -> [f32; 4] {
        let n = normalize3_or(n_unnorm, forward);
        [n[0], n[1], n[2], -dot3(n, pt)]
    };

    let left_n = [
        right[0] + forward[0] * tan_half_h,
        right[1] + forward[1] * tan_half_h,
        right[2] + forward[2] * tan_half_h,
    ];
    let right_n = [
        -right[0] + forward[0] * tan_half_h,
        -right[1] + forward[1] * tan_half_h,
        -right[2] + forward[2] * tan_half_h,
    ];
    let bottom_n = [
        up[0] + forward[0] * tan_half_v,
        up[1] + forward[1] * tan_half_v,
        up[2] + forward[2] * tan_half_v,
    ];
    let top_n = [
        -up[0] + forward[0] * tan_half_v,
        -up[1] + forward[1] * tan_half_v,
        -up[2] + forward[2] * tan_half_v,
    ];
    let near_pt = [
        eye[0] + forward[0] * near_z,
        eye[1] + forward[1] * near_z,
        eye[2] + forward[2] * near_z,
    ];
    let far_pt = [
        eye[0] + forward[0] * far_z,
        eye[1] + forward[1] * far_z,
        eye[2] + forward[2] * far_z,
    ];

    [
        make_plane(left_n, eye),
        make_plane(right_n, eye),
        make_plane(bottom_n, eye),
        make_plane(top_n, eye),
        make_plane(forward, near_pt),
        make_plane([-forward[0], -forward[1], -forward[2]], far_pt),
    ]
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

fn create_storage_init_copy<T: Pod>(
    device: &wgpu::Device,
    label: &str,
    data: &[T],
) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
    })
}

fn make_frame_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    vis_buf: &wgpu::Buffer,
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
        ],
    })
}

fn make_large_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    large_queue_buf: &wgpu::Buffer,
    indirect_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-large"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: large_queue_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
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
                resource: scene.instances_buf.as_entire_binding(),
            },
        ],
    })
}

#[allow(clippy::too_many_arguments)]
fn make_dag_cut_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    dag_cut_uniforms: &wgpu::Buffer,
    clusters_buf: &wgpu::Buffer,
    dag_meta_buf: &wgpu::Buffer,
    hiz_buf: &wgpu::Buffer,
    dag_route_buf: &wgpu::Buffer,
    dag_stats_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-dag-cut"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: dag_cut_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: dag_meta_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: hiz_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: dag_route_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: dag_stats_buf.as_entire_binding(),
            },
        ],
    })
}

fn build_cpu_compatible_frustum_planes(
    eye: [f32; 3],
    fov_y_rad: f32,
    width: u32,
    height: u32,
    f: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
) -> [[f32; 4]; 6] {
    let half_v = fov_y_rad.clamp(0.05, 3.0) * 0.5;
    let aspect = (width.max(1) as f32) / (height.max(1) as f32);
    let half_h = (half_v.tan() * aspect).atan();

    let (sv, cv) = half_v.sin_cos();
    let (sh, ch) = half_h.sin_cos();

    let top_n = normalize3_or(
        [-up[0] * cv + f[0] * sv, -up[1] * cv + f[1] * sv, -up[2] * cv + f[2] * sv],
        f,
    );
    let bot_n = normalize3_or(
        [up[0] * cv + f[0] * sv, up[1] * cv + f[1] * sv, up[2] * cv + f[2] * sv],
        f,
    );
    let right_n = normalize3_or(
        [
            -right[0] * ch + f[0] * sh,
            -right[1] * ch + f[1] * sh,
            -right[2] * ch + f[2] * sh,
        ],
        f,
    );
    let left_n = normalize3_or(
        [
            right[0] * ch + f[0] * sh,
            right[1] * ch + f[1] * sh,
            right[2] * ch + f[2] * sh,
        ],
        f,
    );

    [
        [f[0], f[1], f[2], -dot3(f, eye) - 0.02],
        [left_n[0], left_n[1], left_n[2], -dot3(left_n, eye)],
        [right_n[0], right_n[1], right_n[2], -dot3(right_n, eye)],
        [bot_n[0], bot_n[1], bot_n[2], -dot3(bot_n, eye)],
        [top_n[0], top_n[1], top_n[2], -dot3(top_n, eye)],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

#[allow(clippy::too_many_arguments)]
fn make_cull_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    cull_uniforms: &wgpu::Buffer,
    vis_buf: &wgpu::Buffer,
    hiz_buf: &wgpu::Buffer,
    clusters_buf: &wgpu::Buffer,
    cull_ids_buf: &wgpu::Buffer,
    cull_vis_buf: &wgpu::Buffer,
    cull_stats_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-cull"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: cull_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: vis_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: hiz_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: cull_ids_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: cull_vis_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: cull_stats_buf.as_entire_binding(),
            },
        ],
    })
}

fn make_output_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    out_pixels_buf: &wgpu::Buffer,
    gi_irradiance_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-output"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: out_pixels_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: gi_irradiance_buf.as_entire_binding(),
            },
        ],
    })
}

#[allow(clippy::too_many_arguments)]
fn encode_hiz_build(
    encoder: &mut wgpu::CommandEncoder,
    cull_uniform_upload_buf: &wgpu::Buffer,
    cull_uniforms_buf: &wgpu::Buffer,
    hiz_mip0_pipeline: &wgpu::ComputePipeline,
    hiz_downsample_pipeline: &wgpu::ComputePipeline,
    bg_cull: &wgpu::BindGroup,
    width: u32,
    height: u32,
    mips: &[HizMipInfo],
) {
    let u_size = std::mem::size_of::<CullUniforms>() as u64;
    encoder.copy_buffer_to_buffer(cull_uniform_upload_buf, 0, cull_uniforms_buf, 0, u_size);
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("vis-hiz-mip0-pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(hiz_mip0_pipeline);
        pass.set_bind_group(0, bg_cull, &[]);
        pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
    }

    for (m, dst) in mips.iter().enumerate().skip(1) {
        encoder.copy_buffer_to_buffer(
            cull_uniform_upload_buf,
            (m as u64) * CULL_UNIFORM_STRIDE,
            cull_uniforms_buf,
            0,
            u_size,
        );
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("vis-hiz-downsample-pass"),
            timestamp_writes: None,
        });
        pass.set_pipeline(hiz_downsample_pipeline);
        pass.set_bind_group(0, bg_cull, &[]);
        pass.dispatch_workgroups(dst.width.div_ceil(16), dst.height.div_ceil(16), 1);
    }
}

fn readback_bytes(
    device: &wgpu::Device,
    readback_buf: &wgpu::Buffer,
    byte_len: usize,
) -> Result<Vec<u8>, VisError> {
    if byte_len == 0 {
        return Ok(Vec::new());
    }
    let slice = readback_buf.slice(0..byte_len as u64);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    gpu::wait_idle(device);
    rx.recv()
        .map_err(|e| VisError::BufferReadback(format!("channel recv failed: {e}")))?
        .map_err(|e| VisError::BufferReadback(format!("map_async failed: {e:?}")))?;
    let view = slice.get_mapped_range().expect("the buffer is mapped");
    let out = view.to_vec();
    drop(view);
    readback_buf.unmap();
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn make_dag_compact_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    dag_cut_uniforms: &wgpu::Buffer,
    clusters_buf: &wgpu::Buffer,
    dag_meta_buf: &wgpu::Buffer,
    hiz_buf: &wgpu::Buffer,
    active_items_buf: &wgpu::Buffer,
    occluded_clusters_buf: &wgpu::Buffer,
    indirect_buf: &wgpu::Buffer,
    dag_stats_buf: &wgpu::Buffer,
    instances_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vis-bg-dag-compact"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: dag_cut_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: dag_meta_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: hiz_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: active_items_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: occluded_clusters_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: indirect_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: dag_stats_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: instances_buf.as_entire_binding(),
            },
        ],
    })
}

#[inline]
fn fnv1a_mix(mut h: u64, val: u64) -> u64 {
    h ^= val;
    h.wrapping_mul(0x100000001b3)
}

fn hash_dag_scene_meshes(scene: &DagScene) -> u64 {
    let mut h = 0xcbf29ce484222325_u64;
    h = fnv1a_mix(h, scene.meshes.len() as u64);
    for m in &scene.meshes {
        h = fnv1a_mix(h, m.mesh_id as u64);
        h = fnv1a_mix(h, m.dag.source_tri_count as u64);
        h = fnv1a_mix(h, m.dag.clusters.len() as u64);
        h = fnv1a_mix(h, m.dag.groups.len() as u64);
        h = fnv1a_mix(h, m.dag.voxels.len() as u64);
        for b in m.name.as_bytes() {
            h = fnv1a_mix(h, *b as u64);
        }
    }
    h | 1
}

fn hash_dag_scene_instances(scene: &DagScene) -> u64 {
    let mut h = 0xcbf29ce484222325_u64;
    h = fnv1a_mix(h, scene.instances.len() as u64);
    for inst in &scene.instances {
        h = fnv1a_mix(h, inst.id);
        h = fnv1a_mix(h, inst.mesh_id as u64);
        h = fnv1a_mix(h, inst.flags as u64);
        h = fnv1a_mix(h, inst.uniform_scale.to_bits() as u64);
        for col in &inst.model_matrix {
            for v in col {
                h = fnv1a_mix(h, v.to_bits() as u64);
            }
        }
        for c in &inst.color_tint {
            h = fnv1a_mix(h, c.to_bits() as u64);
        }
    }
    h | 1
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
