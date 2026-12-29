//! Compute Visibility Buffer renderer (`wgpu` WGSL) for `adaptive-geom` Cluster DAGs,
//! Voxel Bricks, AG-7 zero-readback two-pass HZB + GPU DAG cut, and AG-8 instanced scenes.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use adaptive_geom::{
    CameraView, Cluster, ClusterDag, CutConfig, CutSelection, DagScene, VoxelBrickLod, VoxelGiGrid,
};
use bytemuck::{Pod, Zeroable};

use crate::{
    BackendKind, CULL_HIZ_WGSL, DAG_COMPACT_WGSL, GpuContext, GpuError, VISBUFFER_WGSL,
    WGPU_INIT_LOCK, shared_context,
};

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
    /// Physically-inspired sun + 3D `VoxelGiGrid` irradiance shading.
    #[default]
    Shaded,
    /// Deterministic color per winning cluster / voxel brick ID.
    ClusterIds,
    /// Highlights far-field `VoxelBrickLod` pixels against muted grayscale mesh triangles.
    VoxelBricks,
    /// Displays sampled 3D `VoxelGiGrid` irradiance directly.
    GiRadiance,
}

impl VisDebugMode {
    #[inline]
    const fn as_u32(self) -> u32 {
        match self {
            Self::Shaded => 0,
            Self::ClusterIds => 1,
            Self::VoxelBricks => 2,
            Self::GiRadiance => 3,
        }
    }
}

/// Summary counters produced by parallel lock-free GPU DAG Cut selection (`AG-7`/`AG-8`).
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
    albedo_params: [f32; 4],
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

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuInstance {
    model: [[f32; 4]; 4],
    inv_model: [[f32; 4]; 4],
    sphere_center_scale: [f32; 4],
    mesh_range: [u32; 4],
    tint_and_radius: [f32; 4],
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
    two_pass: bool,
}

#[derive(Clone, Copy)]
struct ClusterMeta {
    vert_offset: u32,
    tri_offset: u32,
    vert_count: u32,
    tri_count: u32,
    sphere_center: [f32; 3],
    sphere_radius: f32,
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
    gi_origin: [f32; 3],
    gi_inv_cell: f32,
    gi_dims: [u32; 4],
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    gpu_tri_cap: usize,
    gpu_voxel_cap: usize,
    /// `(first cluster, cluster count, first voxel brick)` per mesh.
    mesh_ranges: Vec<(u32, u32, u32)>,
    instances: Vec<GpuInstance>,
    instance_count: usize,
    first_inst_cluster_count: usize,
    max_clusters_per_mesh: usize,
    cluster_meta: Vec<ClusterMeta>,
    voxel_meta: Vec<VoxelMeta>,
}

impl UploadedScene {
    fn has_meshes_of(&self, scene: &DagScene) -> bool {
        let mut clusters = self.cluster_meta.iter();
        let mut voxels = self.voxel_meta.iter();
        for slot in &scene.meshes {
            for c in &slot.dag.clusters {
                let same = clusters.next().is_some_and(|m| {
                    m.vert_count as usize == c.verts_q.len()
                        && m.tri_count as usize == c.tris.len()
                        && m.sphere_center == c.sphere_center
                        && m.sphere_radius == c.sphere_radius
                });
                if !same {
                    return false;
                }
            }
            for b in &slot.dag.voxels {
                let same = voxels
                    .next()
                    .is_some_and(|m| m.center == b.center && m.half_extent == b.half_extent);
                if !same {
                    return false;
                }
            }
        }
        clusters.next().is_none() && voxels.next().is_none()
    }
}

struct UploadedGi {
    irradiance_buf: wgpu::Buffer,
    origin: [f32; 3],
    inv_cell: f32,
    dims: [u32; 4],
}

struct PackedInstances {
    mesh_ranges: Vec<(u32, u32, u32)>,
    /// One entry per instance, or a single zeroed entry for an empty scene.
    instances: Vec<GpuInstance>,
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    gpu_tri_cap: usize,
    gpu_voxel_cap: usize,
    occluded_cap: usize,
}

struct DynamicFrameState {
    vis_buf: wgpu::Buffer,
    out_pixels_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    pixel_capacity: usize,

    active_items_buf: wgpu::Buffer,
    active_items_capacity: usize,

    hiz_buf: wgpu::Buffer,
    hiz_capacity: usize,
    hiz_mips: Vec<HizMipInfo>,
    hiz_valid: bool,
    last_vis_state: Option<LastVisState>,

    occluded_clusters_buf: wgpu::Buffer,
    occluded_cluster_capacity: usize,

    bg_frame: wgpu::BindGroup,
    bg_output: wgpu::BindGroup,
    bg_scene: Option<wgpu::BindGroup>,
    bg_cull: Option<wgpu::BindGroup>,
    bg_dag_compact: Option<wgpu::BindGroup>,

    scratch_active_items: Vec<[u32; 2]>,
}

struct VisState {
    device: wgpu::Device,
    queue: wgpu::Queue,

    bgl_frame: wgpu::BindGroupLayout,
    bgl_scene: wgpu::BindGroupLayout,
    bgl_output: wgpu::BindGroupLayout,
    bgl_cull: wgpu::BindGroupLayout,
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
    cull_uniforms_buf: wgpu::Buffer,
    cull_uniform_upload_buf: wgpu::Buffer,
    cull_ids_buf: wgpu::Buffer,
    cull_vis_buf: wgpu::Buffer,
    cull_stats_buf: wgpu::Buffer,
    dag_cut_uniforms_buf: wgpu::Buffer,
    dag_stats_buf: wgpu::Buffer,
    dag_stats_readback_buf: wgpu::Buffer,

    bg_empty: wgpu::BindGroup,
    bg_large: wgpu::BindGroup,

    albedo_tex: wgpu::Texture,
    albedo_tex_view: wgpu::TextureView,
    albedo_tex_size: (u32, u32),
    albedo_blend: f32,
    albedo_uv_scale: f32,
    sun_dir: [f32; 3],

    frame_state: Mutex<DynamicFrameState>,
    scene: Option<UploadedScene>,
}

/// GPU Compute Visibility Buffer renderer for `adaptive-geom` Cluster DAGs & Voxel Bricks.
pub struct GpuVisBufferRenderer {
    ctx: Arc<GpuContext>,
    state: Option<VisState>,
    partial_upload_count: u64,
    last_partial_upload_bytes: usize,
    last_dag_cut_stats: Option<GpuDagCutStats>,
}

impl Drop for GpuVisBufferRenderer {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.state.take());
    }
}

fn bgl_entry(
    binding: u32,
    ty: wgpu::BufferBindingType,
    min_size: u64,
) -> wgpu::BindGroupLayoutEntry {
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
    crate::compute_pipeline(
        device,
        &wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            module: shader,
            entry_point: Some(entry_point),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        },
    )
}

impl GpuVisBufferRenderer {
    /// Initializes a `GpuVisBufferRenderer` using the process-wide shared [`GpuContext`].
    pub fn new() -> Result<Self, GpuError> {
        Self::with_context(shared_context()?)
    }

    /// Initializes a `GpuVisBufferRenderer` on an existing shared [`GpuContext`].
    pub fn with_context(ctx: Arc<GpuContext>) -> Result<Self, GpuError> {
        let device = ctx.device.clone();
        let queue = ctx.queue.clone();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("visbuffer.wgsl"),
            source: wgpu::ShaderSource::Wgsl(VISBUFFER_WGSL.into()),
        });
        let cull_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cull_hiz.wgsl"),
            source: wgpu::ShaderSource::Wgsl(CULL_HIZ_WGSL.into()),
        });
        let dag_compact_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dag_compact.wgsl"),
            source: wgpu::ShaderSource::Wgsl(DAG_COMPACT_WGSL.into()),
        });

        // Strict <= 8 storage buffer budget across every PipelineLayout:
        // bgl_frame (1) + bgl_scene (5) + bgl_large (2) = 8
        // bgl_frame (1) + bgl_scene (5) + bgl_empty (0) + bgl_output (2) = 8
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
                bgl_entry(
                    1,
                    wgpu::BufferBindingType::Storage { read_only: false },
                    128,
                ),
            ],
        });

        let bgl_output = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-output"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Storage { read_only: false }, 4),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }, 16),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let bgl_empty = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vis-bgl-empty"),
            entries: &[],
        });

        let pl_frame_large = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vis-pl-frame-large"),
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
            &pl_frame_large,
            &shader,
            "clear_visbuffer",
        );
        let finalize_indirect_pipeline = create_compute_pipeline(
            &device,
            "vis-finalize-indirect",
            &pl_frame_large,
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
        let shade_pipeline =
            create_compute_pipeline(&device, "vis-shade", &pl_shade, &shader, "shade_visbuffer");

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
                bgl_entry(
                    6,
                    wgpu::BufferBindingType::Storage { read_only: false },
                    128,
                ),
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

        let dummy_gi_buf = create_storage_init(&device, "vis-dummy-gi", &[[0.0_f32; 4]]);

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
        let cull_ids_buf = create_storage_init(&device, "vis-cull-ids-dummy", &[0_u32]);
        let cull_vis_buf = create_pixel_storage_buf(&device, "vis-cull-vis-dummy", 1);
        let cull_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-cull-stats-dummy"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dag_cut_uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-dag-cut-uniforms"),
            size: std::mem::size_of::<DagCutUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dag_stats_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-dag-stats"),
            size: 36,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let dag_stats_readback_buf = create_readback_buf(&device, 9);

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

        let initial_hiz_cap = (initial_pixels * 3) / 2;
        let hiz_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-hiz-pyramid"),
            size: (initial_hiz_cap * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let initial_occ_cap = 16_384;
        let occluded_clusters_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-occluded-clusters"),
            size: (initial_occ_cap * 8) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let bg_frame = make_frame_bg(&device, &bgl_frame, &uniforms_buf, &vis_buf);
        let bg_empty = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vis-bg-empty"),
            layout: &bgl_empty,
            entries: &[],
        });
        let bg_large = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vis-bg-large"),
            layout: &bgl_large,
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
        });
        let (albedo_tex, albedo_tex_view) =
            create_rgba8_albedo_texture(&device, &queue, 1, 1, &[255, 255, 255, 255]);
        let bg_output = make_output_bg(
            &device,
            &bgl_output,
            &out_pixels_buf,
            &dummy_gi_buf,
            &albedo_tex_view,
        );

        let frame_state = DynamicFrameState {
            vis_buf,
            out_pixels_buf,
            readback_buf,
            pixel_capacity: initial_pixels,
            active_items_buf,
            active_items_capacity: initial_active_items,
            hiz_buf,
            hiz_capacity: initial_hiz_cap,
            hiz_mips: Vec::new(),
            hiz_valid: false,
            last_vis_state: None,
            occluded_clusters_buf,
            occluded_cluster_capacity: initial_occ_cap,
            bg_frame,
            bg_output,
            bg_scene: None,
            bg_cull: None,
            bg_dag_compact: None,
            scratch_active_items: Vec::with_capacity(65_536),
        };

        Ok(Self {
            ctx,
            state: Some(VisState {
                device,
                queue,
                bgl_frame,
                bgl_scene,
                bgl_output,
                bgl_cull,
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
                dag_compact_pass1_pipeline,
                build_indirect_pass1_pipeline,
                dag_compact_pass2_pipeline,
                build_indirect_pass2_pipeline,
                uniforms_buf,
                indirect_buf,
                indirect_args_buf,
                cull_uniforms_buf,
                cull_uniform_upload_buf,
                cull_ids_buf,
                cull_vis_buf,
                cull_stats_buf,
                dag_cut_uniforms_buf,
                dag_stats_buf,
                dag_stats_readback_buf,
                bg_empty,
                bg_large,
                albedo_tex,
                albedo_tex_view,
                albedo_tex_size: (1, 1),
                albedo_blend: 0.0,
                albedo_uv_scale: 0.85,
                sun_dir: normalize3_or([0.45, 0.85, 0.30], [0.0, 1.0, 0.0]),
                frame_state: Mutex::new(frame_state),
                scene: None,
            }),
            partial_upload_count: 0,
            last_partial_upload_bytes: 0,
            last_dag_cut_stats: None,
        })
    }

    /// Returns the shared [`GpuContext`].
    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    /// Returns the active GPU adapter name.
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.ctx.adapter_info.name
    }

    /// Returns the active `wgpu` backend (`Vulkan`, `Dx12`, or `Gl`).
    #[must_use]
    pub fn adapter_backend(&self) -> BackendKind {
        self.ctx.backend
    }

    /// Returns `true` when running on a software-emulated adapter (e.g. DX12 WARP).
    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.ctx.is_software_fallback()
    }

    /// Returns an explicit backend label naming software emulation when applicable.
    #[must_use]
    pub fn backend_label(&self) -> String {
        self.ctx.backend_label()
    }

    /// Returns the number of partial cluster buffer update calls performed.
    #[must_use]
    pub const fn partial_upload_count(&self) -> u64 {
        self.partial_upload_count
    }

    /// Returns the byte count written during the most recent `update_dirty_clusters` call.
    #[must_use]
    pub const fn last_partial_upload_bytes(&self) -> usize {
        self.last_partial_upload_bytes
    }

    /// Uploads a live RGBA8 texture into the GPU VisBuffer shade pass (`albedo_tex`).
    pub fn set_albedo_texture_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        blend: f32,
        uv_scale: f32,
    ) -> Result<(), GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(
                "albedo texture dimensions must be non-zero".to_string(),
            ));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| GpuError::InvalidInput("albedo texture dimensions overflow".into()))?;
        if rgba.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "albedo RGBA slice len {} != expected {}",
                rgba.len(),
                expected
            )));
        }
        let st = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("visbuffer renderer dropped".into()))?;
        if (width, height) != st.albedo_tex_size {
            let (tex, view) =
                create_rgba8_albedo_texture(&st.device, &st.queue, width, height, rgba);
            st.albedo_tex = tex;
            st.albedo_tex_view = view;
            st.albedo_tex_size = (width, height);
            let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
            let gi_buf = st.scene.as_ref().map(|s| &s.gi_irradiance_buf);
            if let Some(gi) = gi_buf {
                fs.bg_output = make_output_bg(
                    &st.device,
                    &st.bgl_output,
                    &fs.out_pixels_buf,
                    gi,
                    &st.albedo_tex_view,
                );
            }
        } else {
            write_rgba8_texture(&st.queue, &st.albedo_tex, width, height, rgba);
        }
        st.albedo_blend = if blend.is_finite() {
            blend.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if uv_scale.is_finite() && uv_scale > 1e-4 {
            st.albedo_uv_scale = uv_scale;
        }
        Ok(())
    }

    /// Disables live albedo texture overlay without deallocating GPU resources.
    pub fn clear_albedo_texture(&mut self) {
        if let Some(ref mut st) = self.state {
            st.albedo_blend = 0.0;
        }
    }

    /// Sets the directional sun vector used in VisBuffer shade evaluation.
    pub fn set_sun_direction(&mut self, dir: [f32; 3]) {
        if let Some(ref mut st) = self.state {
            st.sun_dir = normalize3_or(dir, [0.45, 0.85, 0.30]);
        }
    }

    /// Updates the GPU `VoxelGiGrid` buffer in place (or reallocates if dimensions changed).
    pub fn update_gi_grid(&mut self, gi: &VoxelGiGrid) {
        let Some(ref mut st) = self.state else {
            return;
        };
        let Some(ref mut scene) = st.scene else {
            return;
        };
        let (gi_data, gi_origin, gi_inv_cell, gi_dims) = pack_gi_data(Some(gi));
        scene.gi_origin = gi_origin;
        scene.gi_inv_cell = gi_inv_cell;
        scene.gi_dims = gi_dims;
        let needed_bytes = (gi_data.len() * std::mem::size_of::<[f32; 4]>()) as u64;
        if scene.gi_irradiance_buf.size() != needed_bytes {
            scene.gi_irradiance_buf =
                create_storage_init(&st.device, "vis-gi-irradiance", &gi_data);
            let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
            fs.bg_output = make_output_bg(
                &st.device,
                &st.bgl_output,
                &fs.out_pixels_buf,
                &scene.gi_irradiance_buf,
                &st.albedo_tex_view,
            );
        } else {
            st.queue
                .write_buffer(&scene.gi_irradiance_buf, 0, bytemuck::cast_slice(&gi_data));
        }
    }

    /// Returns the `GpuDagCutStats` produced by the most recent two-pass GPU render.
    #[must_use]
    pub const fn last_dag_cut_stats(&self) -> Option<GpuDagCutStats> {
        self.last_dag_cut_stats
    }

    /// Uploads a `ClusterDag` (clusters, quantized vertices, triangles, 4x4x4 voxel bricks)
    /// and an optional 3D `VoxelGiGrid` irradiance field to GPU storage buffers.
    pub fn upload_scene(&mut self, dag: &ClusterDag, gi: Option<&VoxelGiGrid>) {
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
            encode_cluster_verts(c, &mut geom_data);
            let tri_offset = geom_data.len() as u32;
            for &[a, b, d] in &c.tris {
                geom_data.push((a as u32) | ((b as u32) << 8) | ((d as u32) << 16));
            }

            gpu_clusters.push(pack_gpu_cluster(c, vert_offset, tri_offset));
            gpu_dag_meta.push(pack_gpu_dag_meta(dag, c, 0));
            cluster_meta.push(ClusterMeta {
                vert_offset,
                tri_offset,
                vert_count: c.verts_q.len() as u32,
                tri_count: c.tris.len() as u32,
                sphere_center: c.sphere_center,
                sphere_radius: c.sphere_radius,
            });
        }

        if gpu_clusters.is_empty() {
            gpu_clusters.push(GpuCluster::zeroed());
            gpu_dag_meta.push(GpuDagClusterMeta::zeroed());
        }
        if geom_data.is_empty() {
            geom_data.push(0);
        }
        if !bounds_min[0].is_finite() {
            bounds_min = [0.0; 3];
            bounds_max = [0.0; 3];
        }

        let mut gpu_bricks = Vec::with_capacity(dag.voxels.len().max(1));
        let mut voxel_meta = Vec::with_capacity(dag.voxels.len());
        for b in &dag.voxels {
            gpu_bricks.push(pack_gpu_voxel_brick(b));
            voxel_meta.push(VoxelMeta {
                center: b.center,
                half_extent: b.half_extent,
            });
        }
        if gpu_bricks.is_empty() {
            gpu_bricks.push(GpuVoxelBrick::zeroed());
        }

        let (gi_data, gi_origin, gi_inv_cell, gi_dims) = pack_gi_data(gi);

        let identity = [
            [1.0_f32, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let world_center = [
            0.5 * (bounds_min[0] + bounds_max[0]),
            0.5 * (bounds_min[1] + bounds_max[1]),
            0.5 * (bounds_min[2] + bounds_max[2]),
        ];
        let world_radius = 0.5 * dist3(bounds_min, bounds_max);
        let gpu_instances = [GpuInstance {
            model: identity,
            inv_model: identity,
            sphere_center_scale: [world_center[0], world_center[1], world_center[2], 1.0],
            mesh_range: [0, dag.clusters.len() as u32, 0, 0],
            tint_and_radius: [1.0, 1.0, 1.0, world_radius],
        }];

        let gpu_tri_cap = leaf_tri_count.saturating_mul(2).clamp(65_536, 4_194_304);
        let gpu_voxel_cap = voxel_meta.len().clamp(4_096, 524_288);
        let occluded_cap = cluster_meta.len().clamp(16_384, 524_288);

        let st = self.state.as_mut().expect("visbuffer state alive");
        let clusters_buf = create_storage_init(&st.device, "vis-clusters", &gpu_clusters);
        let dag_meta_buf = create_storage_init(&st.device, "vis-dag-meta", &gpu_dag_meta);
        let geom_data_buf = create_storage_init(&st.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&st.device, "vis-voxel-bricks", &gpu_bricks);
        let gi_irradiance_buf = create_storage_init(&st.device, "vis-gi-irradiance", &gi_data);
        let instances_buf = create_storage_init(&st.device, "vis-instances", &gpu_instances);

        let scene = UploadedScene {
            clusters_buf,
            dag_meta_buf,
            geom_data_buf,
            voxel_bricks_buf,
            gi_irradiance_buf,
            instances_buf,
            gi_origin,
            gi_inv_cell,
            gi_dims,
            bounds_min,
            bounds_max,
            gpu_tri_cap,
            gpu_voxel_cap,
            mesh_ranges: vec![(0, dag.clusters.len() as u32, 0)],
            instances: gpu_instances.to_vec(),
            instance_count: 1,
            first_inst_cluster_count: dag.clusters.len(),
            max_clusters_per_mesh: dag.clusters.len(),
            cluster_meta,
            voxel_meta,
        };

        install_uploaded_scene(st, scene, occluded_cap);
        self.last_dag_cut_stats = None;
    }

    /// Uploads a multi-mesh instanced `DagScene` without duplicating vertex, cluster, or voxel
    /// buffers across instances (`AG-8`).
    pub fn upload_instanced_scene(&mut self, scene: &DagScene, gi: Option<&VoxelGiGrid>) {
        let st = self.state.as_ref().expect("visbuffer state alive");
        let (data, origin, inv_cell, dims) = pack_gi_data(gi);
        let gi = UploadedGi {
            irradiance_buf: create_storage_init(&st.device, "vis-gi-irradiance", &data),
            origin,
            inv_cell,
            dims,
        };
        self.upload_instanced_scene_with_gi(scene, gi);
    }

    fn upload_instanced_scene_with_gi(&mut self, scene: &DagScene, gi: UploadedGi) {
        let total_unique_clusters: usize = scene.meshes.iter().map(|m| m.dag.clusters.len()).sum();
        let total_unique_voxels: usize = scene.meshes.iter().map(|m| m.dag.voxels.len()).sum();

        let mut gpu_clusters = Vec::with_capacity(total_unique_clusters.max(1));
        let mut gpu_dag_meta = Vec::with_capacity(total_unique_clusters.max(1));
        let mut geom_data: Vec<u32> = Vec::with_capacity(total_unique_clusters * 192);
        let mut cluster_meta = Vec::with_capacity(total_unique_clusters);
        let mut gpu_bricks = Vec::with_capacity(total_unique_voxels.max(1));
        let mut voxel_meta = Vec::with_capacity(total_unique_voxels);

        let mut max_clusters_per_mesh = 0usize;

        for slot in &scene.meshes {
            let dag = &slot.dag;
            let voxel_offset = gpu_bricks.len() as u32;
            max_clusters_per_mesh = max_clusters_per_mesh.max(dag.clusters.len());

            for c in &dag.clusters {
                let vert_offset = geom_data.len() as u32;
                encode_cluster_verts(c, &mut geom_data);
                let tri_offset = geom_data.len() as u32;
                for &[a, b, d] in &c.tris {
                    geom_data.push((a as u32) | ((b as u32) << 8) | ((d as u32) << 16));
                }

                gpu_clusters.push(pack_gpu_cluster(c, vert_offset, tri_offset));
                gpu_dag_meta.push(pack_gpu_dag_meta(dag, c, voxel_offset));
                cluster_meta.push(ClusterMeta {
                    vert_offset,
                    tri_offset,
                    vert_count: c.verts_q.len() as u32,
                    tri_count: c.tris.len() as u32,
                    sphere_center: c.sphere_center,
                    sphere_radius: c.sphere_radius,
                });
            }

            for b in &dag.voxels {
                gpu_bricks.push(pack_gpu_voxel_brick(b));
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

        let packed = pack_instances(scene);

        let st = self.state.as_mut().expect("visbuffer state alive");
        let clusters_buf = create_storage_init(&st.device, "vis-clusters", &gpu_clusters);
        let dag_meta_buf = create_storage_init(&st.device, "vis-dag-meta", &gpu_dag_meta);
        let geom_data_buf = create_storage_init(&st.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&st.device, "vis-voxel-bricks", &gpu_bricks);
        let instances_buf = create_storage_init(&st.device, "vis-instances", &packed.instances);

        let uploaded = UploadedScene {
            clusters_buf,
            dag_meta_buf,
            geom_data_buf,
            voxel_bricks_buf,
            gi_irradiance_buf: gi.irradiance_buf,
            instances_buf,
            gi_origin: gi.origin,
            gi_inv_cell: gi.inv_cell,
            gi_dims: gi.dims,
            bounds_min: packed.bounds_min,
            bounds_max: packed.bounds_max,
            gpu_tri_cap: packed.gpu_tri_cap,
            gpu_voxel_cap: packed.gpu_voxel_cap,
            first_inst_cluster_count: packed.instances[0].mesh_range[1] as usize,
            mesh_ranges: packed.mesh_ranges,
            instances: packed.instances,
            instance_count: scene.instances.len(),
            max_clusters_per_mesh,
            cluster_meta,
            voxel_meta,
        };

        install_uploaded_scene(st, uploaded, packed.occluded_cap);
        self.last_dag_cut_stats = None;
    }

    /// Brings the uploaded scene in line with `scene`, writing only the instance buffer when
    /// the meshes are unchanged. The uploaded GI grid is kept either way.
    fn sync_instanced_scene(&mut self, scene: &DagScene) -> Result<(), GpuError> {
        let st = self.state.as_mut().expect("visbuffer state alive");
        let uploaded = st.scene.as_mut().ok_or_else(|| {
            GpuError::InvalidInput(
                "GpuVisBufferRenderer::render_instanced_two_pass called before upload_instanced_scene"
                    .to_owned(),
            )
        })?;
        let packed = pack_instances(scene);
        if uploaded.mesh_ranges == packed.mesh_ranges && uploaded.has_meshes_of(scene) {
            let bytes: &[u8] = bytemuck::cast_slice(&packed.instances);
            if uploaded.instance_count == scene.instances.len()
                && bytes == bytemuck::cast_slice::<_, u8>(&uploaded.instances)
            {
                return Ok(());
            }
            let fs = st.frame_state.get_mut().unwrap_or_else(|e| e.into_inner());
            if bytes.len() as u64 <= uploaded.instances_buf.size()
                && packed.gpu_tri_cap + packed.gpu_voxel_cap <= fs.active_items_capacity
                && packed.occluded_cap <= fs.occluded_cluster_capacity
            {
                st.queue.write_buffer(&uploaded.instances_buf, 0, bytes);
                uploaded.bounds_min = packed.bounds_min;
                uploaded.bounds_max = packed.bounds_max;
                uploaded.gpu_tri_cap = packed.gpu_tri_cap;
                uploaded.gpu_voxel_cap = packed.gpu_voxel_cap;
                uploaded.instance_count = scene.instances.len();
                uploaded.first_inst_cluster_count = packed.instances[0].mesh_range[1] as usize;
                uploaded.instances = packed.instances;
                fs.hiz_valid = false;
                return Ok(());
            }
        }
        let gi = UploadedGi {
            irradiance_buf: uploaded.gi_irradiance_buf.clone(),
            origin: uploaded.gi_origin,
            inv_cell: uploaded.gi_inv_cell,
            dims: uploaded.gi_dims,
        };
        self.upload_instanced_scene_with_gi(scene, gi);
        Ok(())
    }

    /// Partially updates vertex buffers, cluster metadata, DAG cut metadata (`dag_meta_buf`),
    /// and paired voxel bricks for `dirty_cluster_ids` using targeted `queue.write_buffer` calls,
    /// invalidating any cached Hi-Z pyramid so two-pass rendering reflects edits immediately.
    pub fn update_dirty_clusters(&mut self, dag: &ClusterDag, dirty_cluster_ids: &[usize]) {
        if dirty_cluster_ids.is_empty() {
            return;
        }
        let Some(st) = self.state.as_mut() else {
            return;
        };
        let Some(scene) = st.scene.as_mut() else {
            return;
        };

        let mut unique_ids = dirty_cluster_ids.to_vec();
        unique_ids.sort_unstable();
        unique_ids.dedup();

        let mut vert_words: Vec<u32> = Vec::with_capacity(512);
        let mut cur_groups: Vec<usize> = Vec::new();
        let mut bytes_written = 0usize;

        for &cid in &unique_ids {
            let Some(c) = dag.clusters.get(cid) else {
                continue;
            };
            let Some(meta) = scene.cluster_meta.get_mut(cid) else {
                continue;
            };
            if c.verts_q.len() as u32 != meta.vert_count {
                continue;
            }

            vert_words.clear();
            encode_cluster_verts(c, &mut vert_words);
            if !vert_words.is_empty() {
                let geom_bytes = bytemuck::cast_slice(&vert_words);
                st.queue.write_buffer(
                    &scene.geom_data_buf,
                    u64::from(meta.vert_offset) * 4,
                    geom_bytes,
                );
                bytes_written += geom_bytes.len();
            }

            let gpu_cluster = pack_gpu_cluster(c, meta.vert_offset, meta.tri_offset);
            let cluster_bytes = bytemuck::bytes_of(&gpu_cluster);
            st.queue.write_buffer(
                &scene.clusters_buf,
                (cid as u64) * (std::mem::size_of::<GpuCluster>() as u64),
                cluster_bytes,
            );
            bytes_written += cluster_bytes.len();

            let gpu_dm = pack_gpu_dag_meta(dag, c, 0);
            let dm_bytes = bytemuck::bytes_of(&gpu_dm);
            st.queue.write_buffer(
                &scene.dag_meta_buf,
                (cid as u64) * (std::mem::size_of::<GpuDagClusterMeta>() as u64),
                dm_bytes,
            );
            bytes_written += dm_bytes.len();

            meta.sphere_center = c.sphere_center;
            meta.sphere_radius = c.sphere_radius;
            for k in 0..3 {
                scene.bounds_min[k] = scene.bounds_min[k].min(c.sphere_center[k] - c.sphere_radius);
                scene.bounds_max[k] = scene.bounds_max[k].max(c.sphere_center[k] + c.sphere_radius);
            }

            if let Some(bi) = c.voxel_brick_idx
                && let (Some(brick), Some(vmeta)) =
                    (dag.voxels.get(bi), scene.voxel_meta.get_mut(bi))
            {
                let gpu_brick = pack_gpu_voxel_brick(brick);
                let brick_bytes = bytemuck::bytes_of(&gpu_brick);
                st.queue.write_buffer(
                    &scene.voxel_bricks_buf,
                    (bi as u64) * (std::mem::size_of::<GpuVoxelBrick>() as u64),
                    brick_bytes,
                );
                bytes_written += brick_bytes.len();
                vmeta.center = brick.center;
                vmeta.half_extent = brick.half_extent;
            }

            if let Some(gid) = c.parent_group {
                cur_groups.push(gid);
            }
        }

        // Propagate refitted bounding spheres & errors on ancestor cluster & DAG metadata.
        cur_groups.sort_unstable();
        cur_groups.dedup();
        let mut next_groups = Vec::new();
        while !cur_groups.is_empty() {
            next_groups.clear();
            for &gid in &cur_groups {
                let Some(group) = dag.groups.get(gid) else {
                    continue;
                };
                // Sibling child clusters in this group reference `group` as `parent_group`.
                for &child_id in &group.child_clusters {
                    if let Some(cc) = dag.clusters.get(child_id) {
                        let gpu_dm = pack_gpu_dag_meta(dag, cc, 0);
                        let dm_bytes = bytemuck::bytes_of(&gpu_dm);
                        st.queue.write_buffer(
                            &scene.dag_meta_buf,
                            (child_id as u64) * (std::mem::size_of::<GpuDagClusterMeta>() as u64),
                            dm_bytes,
                        );
                        bytes_written += dm_bytes.len();
                    }
                }
                for &pid in &group.parent_clusters {
                    if let (Some(pc), Some(pmeta)) =
                        (dag.clusters.get(pid), scene.cluster_meta.get_mut(pid))
                    {
                        pmeta.sphere_center = pc.sphere_center;
                        pmeta.sphere_radius = pc.sphere_radius;
                        for k in 0..3 {
                            scene.bounds_min[k] =
                                scene.bounds_min[k].min(pc.sphere_center[k] - pc.sphere_radius);
                            scene.bounds_max[k] =
                                scene.bounds_max[k].max(pc.sphere_center[k] + pc.sphere_radius);
                        }
                        let gpu_parent = pack_gpu_cluster(pc, pmeta.vert_offset, pmeta.tri_offset);
                        let pbytes = bytemuck::bytes_of(&gpu_parent);
                        st.queue.write_buffer(
                            &scene.clusters_buf,
                            (pid as u64) * (std::mem::size_of::<GpuCluster>() as u64),
                            pbytes,
                        );
                        bytes_written += pbytes.len();

                        let gpu_dm = pack_gpu_dag_meta(dag, pc, 0);
                        let dm_bytes = bytemuck::bytes_of(&gpu_dm);
                        st.queue.write_buffer(
                            &scene.dag_meta_buf,
                            (pid as u64) * (std::mem::size_of::<GpuDagClusterMeta>() as u64),
                            dm_bytes,
                        );
                        bytes_written += dm_bytes.len();

                        if let Some(pgid) = pc.parent_group {
                            next_groups.push(pgid);
                        }
                    }
                }
            }
            next_groups.sort_unstable();
            next_groups.dedup();
            std::mem::swap(&mut cur_groups, &mut next_groups);
        }

        let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
        fs.hiz_valid = false;
        drop(fs);

        self.partial_upload_count += 1;
        self.last_partial_upload_bytes = bytes_written;
    }

    /// Zero-readback GPU-driven `AG-7` two-pass render for the currently uploaded single-mesh scene.
    pub fn render_gpu_driven_two_pass(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(Vec<u8>, GpuDagCutStats), GpuError> {
        let (pixels, stats) = self.render_two_pass_internal(view, cfg, mode, width, height)?;
        self.last_dag_cut_stats = Some(stats);
        Ok((pixels, stats))
    }

    /// Zero-readback GPU-driven `AG-7` + `AG-8` two-pass render of an instanced `DagScene`.
    ///
    /// Needs an earlier upload, which supplies the GI grid. Instances and meshes that were
    /// changed, added or removed since then are uploaded first. A mesh counts as changed when
    /// a cluster's vertex count, triangle count or bounding sphere, or a voxel brick's bounds,
    /// differ; after any other mesh edit call [`Self::upload_instanced_scene`].
    pub fn render_instanced_two_pass(
        &mut self,
        scene: &DagScene,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(Vec<u8>, GpuDagCutStats), GpuError> {
        self.sync_instanced_scene(scene)?;
        let (pixels, stats) = self.render_two_pass_internal(view, cfg, mode, width, height)?;
        self.last_dag_cut_stats = Some(stats);
        Ok((pixels, stats))
    }

    fn render_two_pass_internal(
        &mut self,
        view: &CameraView,
        cfg: &CutConfig,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<(Vec<u8>, GpuDagCutStats), GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(format!(
                "invalid visbuffer dimensions {width}x{height}"
            )));
        }

        let st = self.state.as_ref().expect("visbuffer state alive");
        let scene = st.scene.as_ref().ok_or_else(|| {
            GpuError::InvalidInput(
                "GpuVisBufferRenderer::render_gpu_driven_two_pass called before upload_scene"
                    .to_owned(),
            )
        })?;
        if scene.instance_count > 65_535 {
            return Err(GpuError::InvalidInput(format!(
                "instance count ({}) exceeds 2D dispatch limit 65535",
                scene.instance_count
            )));
        }

        let cluster_count = scene.cluster_meta.len();
        let instance_count = scene.instance_count;
        let first_inst_cluster_count = scene.first_inst_cluster_count;
        let max_clusters_per_mesh = scene.max_clusters_per_mesh;
        let gpu_tri_cap = scene.gpu_tri_cap;
        let gpu_voxel_cap = scene.gpu_voxel_cap;

        let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
        let mut prev_hiz_usable = fs.hiz_valid
            && fs
                .last_vis_state
                .is_some_and(|lvs| lvs.width == width && lvs.height == height && lvs.two_pass);

        let pixel_count = (width as usize) * (height as usize);
        let mut need_rebind_frame_deps = false;
        if pixel_count > fs.pixel_capacity {
            let new_cap = pixel_count.next_power_of_two();
            fs.vis_buf = create_pixel_storage_buf(&st.device, "vis-depth-id", new_cap * 2);
            fs.out_pixels_buf = create_pixel_storage_buf(&st.device, "vis-out-pixels", new_cap);
            fs.readback_buf = create_readback_buf(&st.device, new_cap);
            fs.pixel_capacity = new_cap;
            fs.bg_frame = make_frame_bg(&st.device, &st.bgl_frame, &st.uniforms_buf, &fs.vis_buf);
            fs.bg_output = make_output_bg(
                &st.device,
                &st.bgl_output,
                &fs.out_pixels_buf,
                &scene.gi_irradiance_buf,
                &st.albedo_tex_view,
            );
            need_rebind_frame_deps = true;
            prev_hiz_usable = false;
        }

        let (mips, total_hiz_u32s) = compute_hiz_layout(width, height);
        if total_hiz_u32s > fs.hiz_capacity {
            let new_cap = total_hiz_u32s.next_power_of_two();
            fs.hiz_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-hiz-pyramid"),
                size: (new_cap * 4) as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            });
            fs.hiz_capacity = new_cap;
            need_rebind_frame_deps = true;
            prev_hiz_usable = false;
        }

        if need_rebind_frame_deps {
            rebuild_cull_and_compact_bgs(st, scene, &mut fs);
        }

        let mut d2_min = 0.0_f32;
        let mut d2_max = 0.0_f32;
        for k in 0..3 {
            let e = view.eye[k];
            let lo = scene.bounds_min[k];
            let hi = scene.bounds_max[k];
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
            fs.last_vis_state.unwrap().near_z
        } else {
            near_z
        };

        let (forward, right, up, tan_half_v, tan_half_h, view_proj) =
            build_camera_matrices(view, width, height);
        let frustum_planes = build_cpu_compatible_frustum_planes(
            view.eye,
            view.fov_y_rad,
            width,
            height,
            forward,
            right,
            up,
        );
        let proj_scale = (height as f32) / (2.0 * tan_half_v.max(1e-4));

        let flags = u32::from(view.enable_frustum)
            | (u32::from(view.enable_backface) << 1)
            | (u32::from(prev_hiz_usable) << 2)
            | 8u32;
        let prev_mip_count = if prev_hiz_usable {
            fs.hiz_mips.len() as u32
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
                fs.occluded_cluster_capacity as u32,
                instance_count as u32,
            ],
            mip_table,
        };
        st.queue
            .write_buffer(&st.dag_cut_uniforms_buf, 0, bytemuck::bytes_of(&dcu));

        let sun_dir = st.sun_dir;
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
                gpu_tri_cap as u32,
                gpu_voxel_cap as u32,
                MAX_LARGE_TRIS,
                MAX_LARGE_VOXELS,
            ],
            sun_dir: [sun_dir[0], sun_dir[1], sun_dir[2], 1.0],
            albedo_params: [
                st.albedo_blend,
                st.albedo_tex_size.0 as f32,
                st.albedo_tex_size.1 as f32,
                st.albedo_uv_scale,
            ],
        };
        st.queue
            .write_buffer(&st.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));

        let mut init_indirect = [0_u32; 32];
        init_indirect[1] = 1;
        init_indirect[2] = 1;
        init_indirect[5] = 1;
        init_indirect[6] = 1;
        init_indirect[30] = gpu_tri_cap as u32;
        init_indirect[31] = gpu_voxel_cap as u32;
        st.queue
            .write_buffer(&st.indirect_buf, 0, bytemuck::cast_slice(&init_indirect));

        let zero_stats = [0_u32; 9];
        st.queue
            .write_buffer(&st.dag_stats_buf, 0, bytemuck::cast_slice(&zero_stats));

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
        st.queue
            .write_buffer(&st.cull_uniform_upload_buf, 0, &hiz_staging);

        let bg_scene = fs.bg_scene.as_ref().expect("bg_scene initialized");
        let bg_cull = fs.bg_cull.as_ref().expect("bg_cull initialized");
        let bg_dag_compact = fs
            .bg_dag_compact
            .as_ref()
            .expect("bg_dag_compact initialized");

        let mut encoder = st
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
            pass.set_pipeline(&st.clear_pipeline);
            pass.set_bind_group(0, &fs.bg_frame, &[]);
            pass.set_bind_group(1, &st.bg_empty, &[]);
            pass.set_bind_group(2, &st.bg_large, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        if cluster_count > 0 && instance_count > 0 {
            // 2. Pass-1 Parallel DAG cut + atomic compaction.
            {
                let (wx, wy) = if instance_count <= 1 {
                    dispatch_1d_grid((first_inst_cluster_count as u32).div_ceil(64))
                } else {
                    (
                        (max_clusters_per_mesh as u32).div_ceil(64).max(1),
                        instance_count as u32,
                    )
                };
                if wx > 0 && wy > 0 {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("vis-dag-compact-pass1"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&st.dag_compact_pass1_pipeline);
                    pass.set_bind_group(0, bg_dag_compact, &[]);
                    pass.dispatch_workgroups(wx, wy, 1);
                }
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-build-indirect-pass1"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.build_indirect_pass1_pipeline);
                pass.set_bind_group(0, bg_dag_compact, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &st.indirect_buf,
                0,
                &st.indirect_args_buf,
                0,
                INDIRECT_BYTES,
            );

            // 3. Pass-1 Depth + Large Queue -> Finalize -> Large Depth -> Pass-1 ID.
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p1-depth-small"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_small_gpu_pass1_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 32);

                pass.set_pipeline(&st.raster_voxels_gpu_pass1_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 48);
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p1-finalize-large"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.finalize_indirect_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, &st.bg_empty, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &st.indirect_buf,
                0,
                &st.indirect_args_buf,
                0,
                INDIRECT_BYTES,
            );
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p1-depth-large"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_large_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);

                pass.set_pipeline(&st.raster_voxels_large_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p1-id"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_small_gpu_pass1_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 32);

                pass.set_pipeline(&st.raster_tris_large_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);

                pass.set_pipeline(&st.raster_voxels_gpu_pass1_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 48);

                pass.set_pipeline(&st.raster_voxels_large_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
            }

            // 4. Mid-frame Hi-Z rebuild (covers Pass-1 rendered geometry).
            encode_hiz_build(
                &mut encoder,
                &st.cull_uniform_upload_buf,
                &st.cull_uniforms_buf,
                &st.hiz_mip0_pipeline,
                &st.hiz_downsample_pipeline,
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
                pass.set_pipeline(&st.dag_compact_pass2_pipeline);
                pass.set_bind_group(0, bg_dag_compact, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 64);
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-build-indirect-pass2"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.build_indirect_pass2_pipeline);
                pass.set_bind_group(0, bg_dag_compact, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &st.indirect_buf,
                0,
                &st.indirect_args_buf,
                0,
                INDIRECT_BYTES,
            );

            // 6. Pass-2 Depth + Large -> Finalize -> Large Depth -> Pass-2 ID.
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p2-depth-small"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_small_gpu_pass2_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 80);

                pass.set_pipeline(&st.raster_voxels_gpu_pass2_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 96);
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p2-finalize-large"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.finalize_indirect_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, &st.bg_empty, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &st.indirect_buf,
                0,
                &st.indirect_args_buf,
                0,
                INDIRECT_BYTES,
            );
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p2-depth-large"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_large_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);

                pass.set_pipeline(&st.raster_voxels_large_depth_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
            }
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-p2-id"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.raster_tris_small_gpu_pass2_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 80);

                pass.set_pipeline(&st.raster_tris_large_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);

                pass.set_pipeline(&st.raster_voxels_gpu_pass2_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 96);

                pass.set_pipeline(&st.raster_voxels_large_id_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
            }

            // 7. Final Hi-Z rebuild (includes newly disoccluded Pass-2 geometry for next frame).
            encode_hiz_build(
                &mut encoder,
                &st.cull_uniform_upload_buf,
                &st.cull_uniforms_buf,
                &st.hiz_mip0_pipeline,
                &st.hiz_downsample_pipeline,
                bg_cull,
                width,
                height,
                &mips,
            );
        }

        // 8. Shade Visibility Buffer -> out_pixels_buf.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-two-pass-shade"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&st.shade_pipeline);
            pass.set_bind_group(0, &fs.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &st.bg_empty, &[]);
            pass.set_bind_group(3, &fs.bg_output, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        let byte_len = (pixel_count * 4) as u64;
        encoder.copy_buffer_to_buffer(&fs.out_pixels_buf, 0, &fs.readback_buf, 0, byte_len);
        encoder.copy_buffer_to_buffer(&st.dag_stats_buf, 0, &st.dag_stats_readback_buf, 0, 36);
        crate::submit(&st.queue, Some(encoder.finish()));

        let pixels = map_readback_bytes(&st.device, &fs.readback_buf, pixel_count * 4)?;
        let stats_raw = map_readback_u32_vec(&st.device, &st.dag_stats_readback_buf, 9)?;

        fs.hiz_mips = mips;
        fs.hiz_valid = cluster_count > 0 && instance_count > 0;
        fs.last_vis_state = Some(LastVisState {
            width,
            height,
            near_z,
            two_pass: true,
        });

        let stats = GpuDagCutStats {
            hw_clusters: stats_raw[0],
            sw_clusters: stats_raw[1],
            voxel_bricks: stats_raw[2],
            frustum_culled: stats_raw[3],
            backface_culled: stats_raw[4],
            subpixel_culled: stats_raw[5],
            hiz_culled: stats_raw[6],
            total_on_cut: stats_raw[7],
            disoccluded_clusters: stats_raw[8],
        };

        Ok((pixels, stats))
    }

    /// Renders a `CutSelection` at `width x height` using the GPU compute Visibility Buffer pipeline,
    /// returning tight row-major RGBA8 pixel bytes (`width * height * 4`).
    pub fn render(
        &self,
        view: &CameraView,
        cut: &CutSelection,
        mode: VisDebugMode,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(format!(
                "invalid visbuffer dimensions {width}x{height}"
            )));
        }
        let st = self.state.as_ref().expect("visbuffer state alive");
        let scene = st.scene.as_ref().ok_or_else(|| {
            GpuError::InvalidInput(
                "GpuVisBufferRenderer::render called before upload_scene".to_owned(),
            )
        })?;

        let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
        fs.scratch_active_items.clear();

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
                fs.scratch_active_items.push([0, base | ti]);
            }
        }
        let active_tri_count = fs.scratch_active_items.len();

        for &vi in &cut.voxel_bricks {
            let Some(vm) = scene.voxel_meta.get(vi) else {
                continue;
            };
            let d = dist3(view.eye, vm.center);
            let r = vm.half_extent * 1.732_050_8;
            min_dist = min_dist.min((d - r).max(0.05));
            max_dist = max_dist.max(d + r);
            fs.scratch_active_items.push([0, vi as u32]);
        }
        let active_voxel_count = fs.scratch_active_items.len() - active_tri_count;
        let two_pass = active_tri_count > MAX_ACTIVE_TRIS || active_voxel_count > MAX_ACTIVE_VOXELS;
        if active_tri_count > 0x7FFF_FFFE || active_voxel_count > 0x7FFF_FFFF {
            return Err(GpuError::InvalidInput(format!(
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

        let mut need_rebind_deps = false;
        let pixel_count = (width as usize) * (height as usize);
        if pixel_count > fs.pixel_capacity {
            let new_cap = pixel_count.next_power_of_two();
            fs.vis_buf = create_pixel_storage_buf(&st.device, "vis-depth-id", new_cap * 2);
            fs.out_pixels_buf = create_pixel_storage_buf(&st.device, "vis-out-pixels", new_cap);
            fs.readback_buf = create_readback_buf(&st.device, new_cap);
            fs.pixel_capacity = new_cap;
            fs.bg_frame = make_frame_bg(&st.device, &st.bgl_frame, &st.uniforms_buf, &fs.vis_buf);
            fs.bg_output = make_output_bg(
                &st.device,
                &st.bgl_output,
                &fs.out_pixels_buf,
                &scene.gi_irradiance_buf,
                &st.albedo_tex_view,
            );
            need_rebind_deps = true;
        }
        fs.hiz_valid = false;

        let needed_items = fs.scratch_active_items.len().max(1);
        if needed_items > fs.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            fs.active_items_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 8) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            fs.active_items_capacity = new_cap;
            fs.bg_scene = Some(make_scene_bg(
                &st.device,
                &st.bgl_scene,
                scene,
                &fs.active_items_buf,
            ));
            need_rebind_deps = true;
        }

        if need_rebind_deps {
            rebuild_cull_and_compact_bgs(st, scene, &mut fs);
        }

        if !fs.scratch_active_items.is_empty() {
            st.queue.write_buffer(
                &fs.active_items_buf,
                0,
                bytemuck::cast_slice(&fs.scratch_active_items),
            );
        }

        let (forward, right, up, tan_half_v, tan_half_h, view_proj) =
            build_camera_matrices(view, width, height);

        let sun_dir = st.sun_dir;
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
            sun_dir: [
                sun_dir[0],
                sun_dir[1],
                sun_dir[2],
                if two_pass { 1.0 } else { 0.0 },
            ],
            albedo_params: [
                st.albedo_blend,
                st.albedo_tex_size.0 as f32,
                st.albedo_tex_size.1 as f32,
                st.albedo_uv_scale,
            ],
        };
        st.queue
            .write_buffer(&st.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));

        let bg_scene = fs.bg_scene.as_ref().expect("bg_scene initialized");
        let mut encoder = st
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vis-frame-encoder"),
            });

        let wg_screen_x = width.div_ceil(16);
        let wg_screen_y = height.div_ceil(16);

        // Pass 1: Clear Visibility Buffer & indirect counters.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-clear-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&st.clear_pipeline);
            pass.set_bind_group(0, &fs.bg_frame, &[]);
            pass.set_bind_group(1, &st.bg_empty, &[]);
            pass.set_bind_group(2, &st.bg_large, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        // Pass 2: Rasterize small triangles & voxel bricks (queue large primitives).
        if active_tri_count > 0 || active_voxel_count > 0 {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-raster-small-pass"),
                timestamp_writes: None,
            });
            if active_tri_count > 0 {
                let (wx, wy) = dispatch_1d_grid((active_tri_count as u32).div_ceil(64));
                pass.set_pipeline(if two_pass {
                    &st.raster_tris_small_depth_pipeline
                } else {
                    &st.raster_tris_small_pipeline
                });
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups(wx, wy, 1);
            }
            if active_voxel_count > 0 {
                let (wx, wy) = dispatch_1d_grid((active_voxel_count as u32).div_ceil(64));
                pass.set_pipeline(if two_pass {
                    &st.raster_voxels_depth_pipeline
                } else {
                    &st.raster_voxels_pipeline
                });
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, bg_scene, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups(wx, wy, 1);
            }
        }

        // Pass 3: Clamp indirect counts & dispatch large-primitive passes.
        if active_tri_count > 0 || active_voxel_count > 0 {
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-finalize-indirect-pass"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&st.finalize_indirect_pipeline);
                pass.set_bind_group(0, &fs.bg_frame, &[]);
                pass.set_bind_group(1, &st.bg_empty, &[]);
                pass.set_bind_group(2, &st.bg_large, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            encoder.copy_buffer_to_buffer(
                &st.indirect_buf,
                0,
                &st.indirect_args_buf,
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
                        &st.raster_tris_large_depth_pipeline
                    } else {
                        &st.raster_tris_large_pipeline
                    });
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);
                }
                if active_voxel_count > 0 {
                    pass.set_pipeline(if two_pass {
                        &st.raster_voxels_large_depth_pipeline
                    } else {
                        &st.raster_voxels_large_pipeline
                    });
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
                }
            }

            if two_pass {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("vis-resolve-id-pass"),
                    timestamp_writes: None,
                });
                if active_tri_count > 0 {
                    let (wx, wy) = dispatch_1d_grid((active_tri_count as u32).div_ceil(64));
                    pass.set_pipeline(&st.raster_tris_small_id_pipeline);
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups(wx, wy, 1);

                    pass.set_pipeline(&st.raster_tris_large_id_pipeline);
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 0);
                }
                if active_voxel_count > 0 {
                    let (wx, wy) = dispatch_1d_grid((active_voxel_count as u32).div_ceil(64));
                    pass.set_pipeline(&st.raster_voxels_id_pipeline);
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups(wx, wy, 1);

                    pass.set_pipeline(&st.raster_voxels_large_id_pipeline);
                    pass.set_bind_group(0, &fs.bg_frame, &[]);
                    pass.set_bind_group(1, bg_scene, &[]);
                    pass.set_bind_group(2, &st.bg_large, &[]);
                    pass.dispatch_workgroups_indirect(&st.indirect_args_buf, 16);
                }
            }
        }

        // Pass 4: Shade winning visibility buffer hits.
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("vis-shade-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&st.shade_pipeline);
            pass.set_bind_group(0, &fs.bg_frame, &[]);
            pass.set_bind_group(1, bg_scene, &[]);
            pass.set_bind_group(2, &st.bg_empty, &[]);
            pass.set_bind_group(3, &fs.bg_output, &[]);
            pass.dispatch_workgroups(wg_screen_x, wg_screen_y, 1);
        }

        let byte_len = (pixel_count * 4) as u64;
        encoder.copy_buffer_to_buffer(&fs.out_pixels_buf, 0, &fs.readback_buf, 0, byte_len);
        crate::submit(&st.queue, Some(encoder.finish()));

        map_readback_bytes(&st.device, &fs.readback_buf, pixel_count * 4)
    }
}

fn install_uploaded_scene(st: &mut VisState, scene: UploadedScene, occluded_cap: usize) {
    let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
    let needed_items = (scene.gpu_tri_cap + scene.gpu_voxel_cap).max(1);
    if needed_items > fs.active_items_capacity {
        let new_cap = needed_items.next_power_of_two();
        fs.active_items_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-active-items"),
            size: (new_cap * 8) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        fs.active_items_capacity = new_cap;
    }

    if occluded_cap > fs.occluded_cluster_capacity {
        let new_cap = occluded_cap.next_power_of_two();
        fs.occluded_clusters_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vis-occluded-clusters"),
            size: (new_cap * 8) as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        fs.occluded_cluster_capacity = new_cap;
    }

    fs.bg_scene = Some(make_scene_bg(
        &st.device,
        &st.bgl_scene,
        &scene,
        &fs.active_items_buf,
    ));
    fs.bg_output = make_output_bg(
        &st.device,
        &st.bgl_output,
        &fs.out_pixels_buf,
        &scene.gi_irradiance_buf,
        &st.albedo_tex_view,
    );
    rebuild_cull_and_compact_bgs(st, &scene, &mut fs);
    fs.hiz_valid = false;
    fs.last_vis_state = None;
    drop(fs);
    st.scene = Some(scene);
}

fn rebuild_cull_and_compact_bgs(st: &VisState, scene: &UploadedScene, fs: &mut DynamicFrameState) {
    fs.bg_cull = Some(make_cull_bg(
        &st.device,
        &st.bgl_cull,
        &st.cull_uniforms_buf,
        &fs.vis_buf,
        &fs.hiz_buf,
        &scene.clusters_buf,
        &st.cull_ids_buf,
        &st.cull_vis_buf,
        &st.cull_stats_buf,
    ));
    fs.bg_dag_compact = Some(make_dag_compact_bg(
        &st.device,
        &st.bgl_dag_compact,
        &st.dag_cut_uniforms_buf,
        &scene.clusters_buf,
        &scene.dag_meta_buf,
        &fs.hiz_buf,
        &fs.active_items_buf,
        &fs.occluded_clusters_buf,
        &st.indirect_buf,
        &st.dag_stats_buf,
        &scene.instances_buf,
    ));
}

#[allow(clippy::type_complexity)]
fn pack_gi_data(gi: Option<&VoxelGiGrid>) -> (Vec<[f32; 4]>, [f32; 3], f32, [u32; 4]) {
    match gi {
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
    }
}

fn pack_instances(scene: &DagScene) -> PackedInstances {
    let mut mesh_ranges = Vec::with_capacity(scene.meshes.len());
    let (mut cluster_offset, mut voxel_offset) = (0u32, 0u32);
    for slot in &scene.meshes {
        let cluster_count = slot.dag.clusters.len() as u32;
        mesh_ranges.push((cluster_offset, cluster_count, voxel_offset));
        cluster_offset += cluster_count;
        voxel_offset += slot.dag.voxels.len() as u32;
    }

    let mut instances = Vec::with_capacity(scene.instances.len().max(1));
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];
    let mut total_instanced_clusters = 0usize;
    for inst in &scene.instances {
        let (cluster_offset, cluster_count, voxel_offset) =
            mesh_ranges.get(inst.mesh_id).copied().unwrap_or((0, 0, 0));
        total_instanced_clusters += cluster_count as usize;
        let center = inst.world_bounds_center;
        let radius = inst.world_bounds_radius;
        for k in 0..3 {
            bounds_min[k] = bounds_min[k].min(center[k] - radius);
            bounds_max[k] = bounds_max[k].max(center[k] + radius);
        }
        let tint = inst.color_tint;
        instances.push(GpuInstance {
            model: inst.model_matrix,
            inv_model: inst.inv_model_matrix,
            sphere_center_scale: [center[0], center[1], center[2], inst.uniform_scale],
            mesh_range: [cluster_offset, cluster_count, voxel_offset, inst.flags],
            tint_and_radius: [tint[0], tint[1], tint[2], radius],
        });
    }
    if instances.is_empty() {
        instances.push(GpuInstance::zeroed());
    }
    if !bounds_min[0].is_finite() {
        bounds_min = [0.0; 3];
        bounds_max = [0.0; 3];
    }

    PackedInstances {
        mesh_ranges,
        instances,
        bounds_min,
        bounds_max,
        gpu_tri_cap: scene.total_instanced_tri_count().clamp(65_536, 4_194_304),
        gpu_voxel_cap: total_instanced_clusters.clamp(4_096, 524_288),
        occluded_cap: total_instanced_clusters.clamp(16_384, 524_288),
    }
}

fn encode_cluster_verts(c: &Cluster, out: &mut Vec<u32>) {
    for vi in 0..c.verts_q.len() {
        let q = c.verts_q[vi];
        let oct = c.normals_oct[vi];
        let col = c.colors[vi];
        let r = (col[0].clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (col[1].clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (col[2].clamp(0.0, 1.0) * 255.0).round() as u32;
        out.push(u32::from(q[0]) | (u32::from(q[1]) << 16));
        out.push(u32::from(q[2]));
        out.push(u32::from(oct[0]) | (u32::from(oct[1]) << 16));
        out.push(r | (g << 8) | (b << 16) | (255u32 << 24));
    }
}

fn pack_gpu_cluster(c: &Cluster, vert_offset: u32, tri_offset: u32) -> GpuCluster {
    GpuCluster {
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
    }
}

fn pack_gpu_dag_meta(dag: &ClusterDag, c: &Cluster, voxel_offset: u32) -> GpuDagClusterMeta {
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
        Some(vi) => (true, vi as u32 + voxel_offset),
        None => (false, 0),
    };
    let dag_flags = u32::from(has_child)
        | (u32::from(has_parent) << 1)
        | (u32::from(c.is_foliage) << 2)
        | (u32::from(has_voxel) << 3);

    GpuDagClusterMeta {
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
    }
}

fn pack_gpu_voxel_brick(b: &VoxelBrickLod) -> GpuVoxelBrick {
    let occ_lo = (b.occupancy & 0xFFFF_FFFF) as u32;
    let occ_hi = (b.occupancy >> 32) as u32;
    let occ_cnt = b.occupied_count().min(64);
    let flags = u32::from(b.is_foliage) | (occ_cnt << 8);
    let aniso_0_3 = u32::from(b.aniso_opacity[0])
        | (u32::from(b.aniso_opacity[1]) << 8)
        | (u32::from(b.aniso_opacity[2]) << 16)
        | (u32::from(b.aniso_opacity[3]) << 24);
    let aniso_4_5 = u32::from(b.aniso_opacity[4]) | (u32::from(b.aniso_opacity[5]) << 8);
    GpuVoxelBrick {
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
    }
}

fn compute_hiz_layout(width: u32, height: u32) -> (Vec<HizMipInfo>, usize) {
    let mut mips = Vec::with_capacity(MAX_HIZ_MIPS);
    let mut w = width.max(1);
    let mut h = height.max(1);
    let mut offset = 0_u32;
    for _ in 0..MAX_HIZ_MIPS {
        mips.push(HizMipInfo {
            width: w,
            height: h,
            offset,
        });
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

fn map_readback_bytes(
    device: &wgpu::Device,
    readback_buf: &wgpu::Buffer,
    byte_len: usize,
) -> Result<Vec<u8>, GpuError> {
    if byte_len == 0 {
        return Ok(Vec::new());
    }
    let slice = readback_buf.slice(0..byte_len as u64);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    crate::wait_idle(device);
    rx.recv()
        .map_err(|e| GpuError::BufferMap(format!("channel recv failed: {e}")))?
        .map_err(|e| GpuError::BufferMap(e.to_string()))?;

    let view_bytes = slice.get_mapped_range().expect("the buffer is mapped");
    let out = view_bytes.to_vec();
    drop(view_bytes);
    readback_buf.unmap();
    Ok(out)
}

fn map_readback_u32_vec(
    device: &wgpu::Device,
    readback_buf: &wgpu::Buffer,
    count: usize,
) -> Result<Vec<u32>, GpuError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes = map_readback_bytes(device, readback_buf, count * 4)?;
    Ok(bytemuck::cast_slice(&bytes).to_vec())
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

fn create_rgba8_albedo_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("vis-albedo-tex"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write_rgba8_texture(queue, &tex, width, height, rgba);
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn write_rgba8_texture(
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    width: u32,
    height: u32,
    rgba: &[u8],
) {
    let unpadded = (width as usize) * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded = unpadded.div_ceil(align) * align;
    let owned_padded;
    let data: &[u8] = if padded == unpadded {
        rgba
    } else {
        let mut buf = vec![0_u8; padded * height as usize];
        for row in 0..height as usize {
            let src = &rgba[row * unpadded..(row + 1) * unpadded];
            let dst = &mut buf[row * padded..row * padded + unpadded];
            dst.copy_from_slice(src);
        }
        owned_padded = buf;
        &owned_padded
    };
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded as u32),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

fn make_output_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    out_pixels_buf: &wgpu::Buffer,
    gi_irradiance_buf: &wgpu::Buffer,
    albedo_tex_view: &wgpu::TextureView,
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
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(albedo_tex_view),
            },
        ],
    })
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
        [
            -up[0] * cv + f[0] * sv,
            -up[1] * cv + f[1] * sv,
            -up[2] * cv + f[2] * sv,
        ],
        f,
    );
    let bot_n = normalize3_or(
        [
            up[0] * cv + f[0] * sv,
            up[1] * cv + f[1] * sv,
            up[2] * cv + f[2] * sv,
        ],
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
