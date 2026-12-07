//! Compute Visibility Buffer renderer (`wgpu` WGSL) for `adaptive-geom` Cluster DAGs & Voxel Bricks.

use std::num::NonZeroU64;
use std::sync::Mutex;

use adaptive_geom::{CameraView, Cluster, ClusterDag, CutSelection, VoxelBrickLod, VoxelGiGrid};
use bytemuck::{Pod, Zeroable};

use crate::{BackendKind, GpuError, VISBUFFER_WGSL, WGPU_INIT_LOCK, backend_from_wgpu};

const MAX_ACTIVE_TRIS: usize = 262_143;
const MAX_ACTIVE_VOXELS: usize = 262_144;
const MAX_LARGE_TRIS: u32 = 16_384;
const MAX_LARGE_VOXELS: u32 = 8_192;
const LARGE_QUEUE_U32S: usize = (MAX_LARGE_TRIS as usize) * 16 + (MAX_LARGE_VOXELS as usize) * 5;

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
    geom_data_buf: wgpu::Buffer,
    voxel_bricks_buf: wgpu::Buffer,
    gi_irradiance_buf: wgpu::Buffer,
    gi_origin: [f32; 3],
    gi_inv_cell: f32,
    gi_dims: [u32; 4],
    cluster_meta: Vec<ClusterMeta>,
    voxel_meta: Vec<VoxelMeta>,
}

struct DynamicFrameState {
    vis_buf: wgpu::Buffer,
    out_pixels_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    pixel_capacity: usize,

    active_items_buf: wgpu::Buffer,
    active_items_capacity: usize,

    bg_frame: wgpu::BindGroup,
    bg_output: wgpu::BindGroup,
    bg_scene: Option<wgpu::BindGroup>,

    scratch_active_items: Vec<u32>,
}

struct VisState {
    device: wgpu::Device,
    queue: wgpu::Queue,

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
    bg_empty: wgpu::BindGroup,
    bg_large: wgpu::BindGroup,

    frame_state: Mutex<DynamicFrameState>,
    scene: Option<UploadedScene>,
}

/// GPU Compute Visibility Buffer renderer for `adaptive-geom` Cluster DAGs & Voxel Bricks.
pub struct GpuVisBufferRenderer {
    adapter_name: String,
    adapter_backend: BackendKind,
    state: Option<VisState>,
    partial_upload_count: u64,
    last_partial_upload_bytes: usize,
}

impl Drop for GpuVisBufferRenderer {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.state.take());
    }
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
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

fn pick_visbuffer_adapter(instance: &wgpu::Instance) -> Option<wgpu::Adapter> {
    // Prefer discrete/integrated Vulkan GPU first (e.g. RTX 4050 Vulkan locally),
    // then any hardware adapter across Vulkan/DX12/GL, then WARP/fallback.
    let vk_hw = instance
        .enumerate_adapters(wgpu::Backends::VULKAN)
        .into_iter()
        .filter(|a| {
            matches!(
                a.get_info().device_type,
                wgpu::DeviceType::DiscreteGpu
                    | wgpu::DeviceType::IntegratedGpu
                    | wgpu::DeviceType::VirtualGpu
            )
        })
        .max_by_key(|a| match a.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 3_u8,
            wgpu::DeviceType::IntegratedGpu => 2_u8,
            _ => 1_u8,
        });
    if vk_hw.is_some() {
        return vk_hw;
    }

    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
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
}

impl GpuVisBufferRenderer {
    /// Initializes a `wgpu` device (hardware Vulkan/DX12 preferred, WARP fallback if unavailable)
    /// and compiles all Visibility Buffer compute pipelines.
    pub fn new() -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL,
            ..Default::default()
        });

        let adapter = pick_visbuffer_adapter(&instance).ok_or(GpuError::NoAdapter(BackendKind::Vulkan))?;
        let info = adapter.get_info();
        let adapter_backend = backend_from_wgpu(info.backend).unwrap_or(BackendKind::Vulkan);
        let limits = adapter.limits();

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("broadsword-gpu-visbuffer"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuError::RequestDevice(e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("visbuffer.wgsl"),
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

        let frame_state = DynamicFrameState {
            vis_buf,
            out_pixels_buf,
            readback_buf,
            pixel_capacity: initial_pixels,
            active_items_buf,
            active_items_capacity: initial_active_items,
            bg_frame,
            bg_output,
            bg_scene: None,
            scratch_active_items: Vec::with_capacity(65_536),
        };

        Ok(Self {
            adapter_name: info.name,
            adapter_backend,
            state: Some(VisState {
                device,
                queue,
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
                bg_empty,
                bg_large,
                frame_state: Mutex::new(frame_state),
                scene: None,
            }),
            partial_upload_count: 0,
            last_partial_upload_bytes: 0,
        })
    }

    /// Returns the active GPU adapter name.
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Returns the active `wgpu` backend (`Vulkan`, `Dx12`, or `Gl`).
    #[must_use]
    pub const fn adapter_backend(&self) -> BackendKind {
        self.adapter_backend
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

    /// Uploads a `ClusterDag` (clusters, quantized vertices, triangles, 4x4x4 voxel bricks)
    /// and an optional 3D `VoxelGiGrid` irradiance field to GPU storage buffers.
    pub fn upload_scene(&mut self, dag: &ClusterDag, gi: Option<&VoxelGiGrid>) {
        let mut gpu_clusters = Vec::with_capacity(dag.clusters.len().max(1));
        let mut geom_data: Vec<u32> = Vec::with_capacity(dag.clusters.len() * 192);
        let mut cluster_meta = Vec::with_capacity(dag.clusters.len());

        for c in &dag.clusters {
            let vert_offset = geom_data.len() as u32;
            encode_cluster_verts(c, &mut geom_data);
            let tri_offset = geom_data.len() as u32;
            for &[a, b, d] in &c.tris {
                geom_data.push((a as u32) | ((b as u32) << 8) | ((d as u32) << 16));
            }

            gpu_clusters.push(pack_gpu_cluster(c, vert_offset, tri_offset));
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
        }
        if geom_data.is_empty() {
            geom_data.push(0);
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

        let st = self.state.as_mut().expect("visbuffer state alive");
        let clusters_buf = create_storage_init(&st.device, "vis-clusters", &gpu_clusters);
        let geom_data_buf = create_storage_init(&st.device, "vis-geom-data", &geom_data);
        let voxel_bricks_buf = create_storage_init(&st.device, "vis-voxel-bricks", &gpu_bricks);
        let gi_irradiance_buf = create_storage_init(&st.device, "vis-gi-irradiance", &gi_data);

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

        let mut fs = st.frame_state.lock().unwrap_or_else(|e| e.into_inner());
        let bg_scene = make_scene_bg(&st.device, &st.bgl_scene, &scene, &fs.active_items_buf);
        fs.bg_scene = Some(bg_scene);
        drop(fs);
        st.scene = Some(scene);
    }

    /// Partially updates only the vertex buffers, cluster metadata, and paired voxel bricks
    /// for `dirty_cluster_ids` using targeted `queue.write_buffer` calls.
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

            meta.sphere_center = c.sphere_center;
            meta.sphere_radius = c.sphere_radius;

            if let Some(bi) = c.voxel_brick_idx {
                if let (Some(brick), Some(vmeta)) = (dag.voxels.get(bi), scene.voxel_meta.get_mut(bi))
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
            }

            if let Some(gid) = c.parent_group {
                cur_groups.push(gid);
            }
        }

        // Propagate refitted bounding spheres on ancestor cluster metadata.
        cur_groups.sort_unstable();
        cur_groups.dedup();
        let mut next_groups = Vec::new();
        while !cur_groups.is_empty() {
            next_groups.clear();
            for &gid in &cur_groups {
                let Some(group) = dag.groups.get(gid) else {
                    continue;
                };
                for &pid in &group.parent_clusters {
                    if let (Some(pc), Some(pmeta)) =
                        (dag.clusters.get(pid), scene.cluster_meta.get_mut(pid))
                    {
                        pmeta.sphere_center = pc.sphere_center;
                        pmeta.sphere_radius = pc.sphere_radius;
                        let gpu_parent = pack_gpu_cluster(pc, pmeta.vert_offset, pmeta.tri_offset);
                        let pbytes = bytemuck::bytes_of(&gpu_parent);
                        st.queue.write_buffer(
                            &scene.clusters_buf,
                            (pid as u64) * (std::mem::size_of::<GpuCluster>() as u64),
                            pbytes,
                        );
                        bytes_written += pbytes.len();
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

        self.partial_upload_count += 1;
        self.last_partial_upload_bytes = bytes_written;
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
            GpuError::InvalidInput("GpuVisBufferRenderer::render called before upload_scene".to_owned())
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
                fs.scratch_active_items.push(base | ti);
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
            fs.scratch_active_items.push(vi as u32);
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

        let pixel_count = (width as usize) * (height as usize);
        if pixel_count > fs.pixel_capacity {
            let new_cap = pixel_count.next_power_of_two();
            fs.vis_buf = create_pixel_storage_buf(&st.device, "vis-depth-id", new_cap * 2);
            fs.out_pixels_buf = create_pixel_storage_buf(&st.device, "vis-out-pixels", new_cap);
            fs.readback_buf = create_readback_buf(&st.device, new_cap);
            fs.pixel_capacity = new_cap;
            fs.bg_frame = make_frame_bg(
                &st.device,
                &st.bgl_frame,
                &st.uniforms_buf,
                &fs.vis_buf,
                &st.indirect_buf,
            );
            fs.bg_output = make_output_bg(&st.device, &st.bgl_output, &fs.out_pixels_buf);
        }

        let needed_items = fs.scratch_active_items.len().max(1);
        if needed_items > fs.active_items_capacity {
            let new_cap = needed_items.next_power_of_two();
            fs.active_items_buf = st.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("vis-active-items"),
                size: (new_cap * 4) as u64,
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

        let sun_dir = normalize3_or([0.45, 0.85, 0.30], [0.0, 1.0, 0.0]);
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
                pass.dispatch_workgroups(1, 1, 1);
            }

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
                    pass.dispatch_workgroups_indirect(&st.indirect_buf, 0);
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
                    pass.dispatch_workgroups_indirect(&st.indirect_buf, 16);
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
                    pass.dispatch_workgroups_indirect(&st.indirect_buf, 0);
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
                    pass.dispatch_workgroups_indirect(&st.indirect_buf, 16);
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
        st.queue.submit(Some(encoder.finish()));

        let slice = fs.readback_buf.slice(0..byte_len);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        st.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| GpuError::BufferMap(format!("channel recv failed: {e}")))?
            .map_err(|e| GpuError::BufferMap(e.to_string()))?;

        let view_bytes = slice.get_mapped_range();
        let pixels = view_bytes.to_vec();
        drop(view_bytes);
        fs.readback_buf.unmap();

        Ok(pixels)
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
