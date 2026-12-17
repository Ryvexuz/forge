//! Shared Hardware & Portable Compute Ray-Query Service (`RayQueryService`).
//!
//! Provides batched `batch_closest_hit` and `batch_any_hit` queries over single or instanced
//! triangle meshes using `VK_KHR_ray_query` (`HardwareRayQuery`) on supported adapters (e.g.
//! RTX 4050 Vulkan) with automatic fallback to 2-level `ComputeBvh` on DX12 WARP / other adapters.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::rt_types::{
    AccelBuildStats, GpuBvhNode, GpuRtTriangle, RayTracingBackend, RtScene, add3, max3, min3,
    mul3_s, sub3,
};
use crate::{
    BackendKind, GpuContext, GpuContextOptions, GpuError, WGPU_INIT_LOCK, shared_context_with,
};

pub const RAY_QUERY_HW_WGSL: &str = include_str!("../shaders/ray_query_hw.wgsl");
pub const RAY_QUERY_BVH_WGSL: &str = include_str!("../shaders/ray_query_bvh.wgsl");

pub(crate) const HW_RT_FEATURES: wgpu::Features = wgpu::Features::EXPERIMENTAL_RAY_TRACING_ACCELERATION_STRUCTURE
    .union(wgpu::Features::EXPERIMENTAL_RAY_QUERY);

/// Batched ray descriptor (`32` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct RayQueryInput {
    pub origin: [f32; 3],
    pub t_min: f32,
    pub dir: [f32; 3],
    pub t_max: f32,
}

/// Batched closest-hit intersection result (`32` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct RayQueryHit {
    pub t: f32,
    pub u: f32,
    pub v: f32,
    pub primitive_index: u32,
    pub instance_index: u32,
    pub front_face: u32,
    pub hit: u32,
    pub _pad: u32,
}

/// Instance placement for multi-mesh TLAS ray queries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayQueryInstance {
    pub mesh_id: u32,
    /// Row-major `3x4` affine transform matrix (`[r0c0, r0c1, r0c2, tx, r1..., r2...]`).
    pub transform: [f32; 12],
    pub custom_index: u32,
    pub mask: u8,
}

impl RayQueryInstance {
    #[must_use]
    pub const fn identity(mesh_id: u32, custom_index: u32) -> Self {
        Self {
            mesh_id,
            transform: [
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
            ],
            custom_index,
            mask: 0xFF,
        }
    }
}

/// Output of a batched ray-query dispatch with wall time and throughput (`Mrays/s`).
#[derive(Debug, Clone, PartialEq)]
pub struct RayBatchOutput<T> {
    pub results: Vec<T>,
    pub wall_ms: f64,
    pub mrays_per_sec: f64,
    pub active_backend: RayTracingBackend,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BatchParams {
    ray_count: u32,
    instance_count: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct CompactTri {
    p0: [f32; 3],
    orig_index: u32,
    e1: [f32; 3],
    _pad0: u32,
    e2: [f32; 3],
    _pad1: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ComputeTlasInstance {
    inv_row0: [f32; 4],
    inv_row1: [f32; 4],
    inv_row2: [f32; 4],
    aabb_min: [f32; 3],
    blas_node_offset: u32,
    aabb_max: [f32; 3],
    blas_tri_offset: u32,
    custom_index: u32,
    mask: u32,
    _pad0: u32,
    _pad1: u32,
}

struct MeshAccelMeta {
    blas_node_offset: u32,
    blas_tri_offset: u32,
    local_aabb_min: [f32; 3],
    local_aabb_max: [f32; 3],
}

enum AccelState {
    None,
    Hardware {
        blases: Vec<wgpu::Blas>,
        _vbufs: Vec<wgpu::Buffer>,
        _ibufs: Vec<wgpu::Buffer>,
        tlas_pkg: wgpu::TlasPackage,
        instance_count: u32,
    },
    Compute {
        mesh_metas: Vec<MeshAccelMeta>,
        instances_buf: wgpu::Buffer,
        nodes_buf: wgpu::Buffer,
        tris_buf: wgpu::Buffer,
        instance_count: u32,
    },
}

struct ServiceState {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    closest_pipeline: wgpu::ComputePipeline,
    any_pipeline: wgpu::ComputePipeline,
    params_buf: wgpu::Buffer,
    accel: AccelState,
}

/// Builds (or rebuilds after an instance edit) the ray-query TLAS from `instances`.
///
/// Vulkan SYNC-HAZARD-READ-AFTER-WRITE on wgpu-core 24.0.5's instances_buffer: the safe
/// `build_acceleration_structures` records vkCmdCopyBuffer into it and
/// vkCmdBuildAccelerationStructuresKHR reading it in one command buffer, and wgpu-hal 24.0.4's
/// barrier misses SHADER_READ at ACCELERATION_STRUCTURE_BUILD. As in `compute_rt::build_tlas`,
/// serialize the instance records through the Vulkan HAL into a separate `TLAS_INPUT` buffer,
/// wait for that upload, then build from it. Other backends keep the safe path. Remove after the
/// wgpu upgrade fixes the barrier.
fn build_rq_tlas(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    pkg: &wgpu::TlasPackage,
    blases: &[wgpu::Blas],
    instances: &[RayQueryInstance],
) -> Result<(), GpuError> {
    if instances.is_empty() || instances.len() > pkg.get().len() || instances.len() > 1 << 24 {
        return Err(GpuError::InvalidInput("invalid TLAS instance count".into()));
    }
    if instances
        .iter()
        .any(|inst| inst.mesh_id as usize >= blases.len())
    {
        return Err(GpuError::InvalidInput("invalid TLAS mesh_id".into()));
    }
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "android"))]
    {
        use wgpu::hal::Device as _;
        // SAFETY: the callback only serializes descriptors, never retaining or destroying the device.
        let records = unsafe {
            device.as_hal::<wgpu::hal::api::Vulkan, _, _>(|vk| {
                let Some(vk) = vk else { return Ok(None) };
                let mut bytes = Vec::with_capacity(64 * instances.len());
                for inst in instances {
                    let blas_address = blases[inst.mesh_id as usize].handle().ok_or_else(|| {
                        GpuError::InvalidInput("missing Vulkan BLAS address".into())
                    })?;
                    bytes.extend(vk.tlas_instance_to_bytes(wgpu::hal::TlasInstance {
                        transform: inst.transform,
                        custom_index: inst.custom_index & 0x00FF_FFFF,
                        mask: inst.mask,
                        blas_address,
                    }));
                }
                Ok::<_, GpuError>(Some(bytes))
            })
        }?;
        if let Some(bytes) = records {
            let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rq-tlas-input"),
                contents: &bytes,
                usage: wgpu::BufferUsages::TLAS_INPUT,
            });
            queue.submit([]);
            device.poll(wgpu::Maintain::Wait);
            let entry = wgpu::TlasBuildEntry {
                tlas: pkg.tlas(),
                instance_buffer: &input,
                instance_count: instances.len() as u32,
            };
            // SAFETY: the Vulkan HAL encoded exactly one valid record per instance, each naming
            // a BLAS that both callers built and waited for. `AccelState::Hardware` keeps those
            // BLASes alive and unchanged for as long as the TLAS exists, including updates.
            unsafe {
                encoder.build_acceleration_structures_unsafe_tlas([], [&entry]);
            }
            queue.submit([encoder.finish()]);
            device.poll(wgpu::Maintain::Wait);
            return Ok(());
        }
    }
    encoder.build_acceleration_structures(std::iter::empty(), std::iter::once(pkg));
    queue.submit(Some(encoder.finish()));
    device.poll(wgpu::Maintain::Wait);
    Ok(())
}

pub(crate) fn create_mapped_blas_buffers(
    device: &wgpu::Device,
    tris: &[GpuRtTriangle],
    label_prefix: &str,
) -> (wgpu::Buffer, wgpu::Buffer, wgpu::BlasTriangleGeometrySizeDescriptor) {
    let vert_count = tris.len() * 3;
    let vert_bytes = (vert_count * 12).max(16) as u64;
    let idx_bytes = (vert_count * 4).max(4) as u64;

    let vbuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(&format!("{label_prefix}-verts")),
        size: vert_bytes,
        usage: wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::STORAGE,
        mapped_at_creation: true,
    });
    {
        let mut view = vbuf.slice(..).get_mapped_range_mut();
        let dst: &mut [[f32; 3]] = bytemuck::cast_slice_mut(&mut view[..vert_count * 12]);
        for (ti, tri) in tris.iter().enumerate() {
            let base = ti * 3;
            dst[base] = tri.p0;
            dst[base + 1] = add3(tri.p0, tri.e1);
            dst[base + 2] = add3(tri.p0, tri.e2);
        }
    }
    vbuf.unmap();

    let ibuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(&format!("{label_prefix}-indices")),
        size: idx_bytes,
        usage: wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::INDEX,
        mapped_at_creation: true,
    });
    {
        let mut view = ibuf.slice(..).get_mapped_range_mut();
        let dst: &mut [u32] = bytemuck::cast_slice_mut(&mut view[..vert_count * 4]);
        for (i, slot) in dst.iter_mut().enumerate() {
            *slot = i as u32;
        }
    }
    ibuf.unmap();

    let size_desc = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: vert_count as u32,
        index_format: Some(wgpu::IndexFormat::Uint32),
        index_count: Some(vert_count as u32),
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    (vbuf, ibuf, size_desc)
}

/// Reusable GPU ray-query service for collision detection, CAD, robotics, and simulation.
pub struct RayQueryService {
    context: Arc<GpuContext>,
    adapter_name: String,
    backend: BackendKind,
    device_type: wgpu::DeviceType,
    active_rt_backend: RayTracingBackend,
    supports_hw_rt: bool,
    state: Option<ServiceState>,
}

impl Drop for RayQueryService {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.state.take());
    }
}

fn bgl_storage(binding: u32, read_only: bool, min_size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(min_size),
        },
        count: None,
    }
}

impl RayQueryService {
    /// Initializes a [`RayQueryService`] using the shared [`GpuContext`].
    pub fn new(rt_backend: RayTracingBackend) -> Result<Self, GpuError> {
        let context = shared_context_with(GpuContextOptions {
            preferred_backend: None,
            required_features: wgpu::Features::empty(),
            require_hardware: rt_backend == RayTracingBackend::HardwareRayQuery,
        })?;
        Self::with_context(context, rt_backend)
    }

    /// Initializes a [`RayQueryService`] pinned to a specific [`BackendKind`].
    pub fn with_backend(
        backend: BackendKind,
        rt_backend: RayTracingBackend,
    ) -> Result<Self, GpuError> {
        let context = shared_context_with(GpuContextOptions {
            preferred_backend: Some(backend),
            required_features: wgpu::Features::empty(),
            require_hardware: rt_backend == RayTracingBackend::HardwareRayQuery,
        })?;
        Self::with_context(context, rt_backend)
    }

    /// Initializes a [`RayQueryService`] on top of an existing shared [`GpuContext`].
    pub fn with_context(
        context: Arc<GpuContext>,
        rt_backend: RayTracingBackend,
    ) -> Result<Self, GpuError> {
        let backend = context.backend;
        let info = context.adapter.get_info();
        let supports_hw_rt = context.features.contains(HW_RT_FEATURES)
            && !context.is_software_fallback();

        let active_rt_backend = match rt_backend {
            RayTracingBackend::Auto => {
                if supports_hw_rt {
                    RayTracingBackend::HardwareRayQuery
                } else {
                    RayTracingBackend::ComputeBvh
                }
            }
            RayTracingBackend::HardwareRayQuery => {
                if !supports_hw_rt {
                    return Err(GpuError::InvalidInput(format!(
                        "adapter '{}' ({backend}) does not support EXPERIMENTAL_RAY_TRACING_ACCELERATION_STRUCTURE | EXPERIMENTAL_RAY_QUERY",
                        info.name
                    )));
                }
                RayTracingBackend::HardwareRayQuery
            }
            RayTracingBackend::ComputeBvh => RayTracingBackend::ComputeBvh,
        };

        let device = context.device.clone();
        let queue = context.queue.clone();

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let (bgl, closest_pipeline, any_pipeline) = if active_rt_backend
            == RayTracingBackend::HardwareRayQuery
        {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("ray_query_hw.wgsl"),
                source: wgpu::ShaderSource::Wgsl(RAY_QUERY_HW_WGSL.into()),
            });
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("rq-hw-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(std::mem::size_of::<BatchParams>() as u64),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::AccelerationStructure,
                        count: None,
                    },
                    bgl_storage(2, true, std::mem::size_of::<RayQueryInput>() as u64),
                    bgl_storage(3, false, std::mem::size_of::<RayQueryHit>() as u64),
                    bgl_storage(4, false, 4),
                ],
            });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rq-hw-pl"),
                bind_group_layouts: &[&bgl],
                push_constant_ranges: &[],
            });
            let closest = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("rq-hw-closest"),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some("batch_closest_hit"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            let any = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("rq-hw-any"),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some("batch_any_hit"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            (bgl, closest, any)
        } else {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("ray_query_bvh.wgsl"),
                source: wgpu::ShaderSource::Wgsl(RAY_QUERY_BVH_WGSL.into()),
            });
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("rq-bvh-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(std::mem::size_of::<BatchParams>() as u64),
                        },
                        count: None,
                    },
                    bgl_storage(1, true, std::mem::size_of::<ComputeTlasInstance>() as u64),
                    bgl_storage(2, true, std::mem::size_of::<GpuBvhNode>() as u64),
                    bgl_storage(3, true, std::mem::size_of::<CompactTri>() as u64),
                    bgl_storage(4, true, std::mem::size_of::<RayQueryInput>() as u64),
                    bgl_storage(5, false, std::mem::size_of::<RayQueryHit>() as u64),
                    bgl_storage(6, false, 4),
                ],
            });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rq-bvh-pl"),
                bind_group_layouts: &[&bgl],
                push_constant_ranges: &[],
            });
            let closest = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("rq-bvh-closest"),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some("batch_closest_hit"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            let any = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("rq-bvh-any"),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some("batch_any_hit"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            (bgl, closest, any)
        };

        if let Some(err) = pollster::block_on(device.pop_error_scope()) {
            return Err(GpuError::InvalidInput(format!(
                "RayQueryService pipeline validation failed: {err}"
            )));
        }

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-params"),
            size: std::mem::size_of::<BatchParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            context,
            adapter_name: info.name,
            backend,
            device_type: info.device_type,
            active_rt_backend,
            supports_hw_rt,
            state: Some(ServiceState {
                device,
                queue,
                bgl,
                closest_pipeline,
                any_pipeline,
                params_buf,
                accel: AccelState::None,
            }),
        })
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

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    #[must_use]
    pub const fn active_rt_backend(&self) -> RayTracingBackend {
        self.active_rt_backend
    }

    #[must_use]
    pub const fn supports_hardware_ray_query(&self) -> bool {
        self.supports_hw_rt
    }

    /// Uploads a single [`RtScene`] as 1 BLAS + 1 identity TLAS instance (or BVH2 on fallback).
    pub fn upload_scene(&mut self, scene: &mut RtScene) -> Result<AccelBuildStats, GpuError> {
        scene.ensure_bvh_built()?;
        let tris = scene.triangles.clone();
        self.upload_meshes_and_instances(&[tris], &[RayQueryInstance::identity(0, 0)])
    }

    /// Uploads one or more triangle meshes (`BLAS`es) and instanced transforms (`TLAS`).
    pub fn upload_meshes_and_instances(
        &mut self,
        meshes: &[Vec<GpuRtTriangle>],
        instances: &[RayQueryInstance],
    ) -> Result<AccelBuildStats, GpuError> {
        if meshes.is_empty() || instances.is_empty() {
            return Err(GpuError::InvalidInput(
                "RayQueryService requires at least 1 mesh and 1 instance".to_owned(),
            ));
        }
        for (i, inst) in instances.iter().enumerate() {
            if (inst.mesh_id as usize) >= meshes.len() {
                return Err(GpuError::InvalidInput(format!(
                    "instance {i} references out-of-bounds mesh_id {}",
                    inst.mesh_id
                )));
            }
        }

        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("RayQueryService dropped".to_owned()))?;

        let total_tris: u32 = meshes.iter().map(|m| m.len() as u32).sum();

        if self.active_rt_backend == RayTracingBackend::HardwareRayQuery {
            let t_blas0 = Instant::now();
            let mut blases = Vec::with_capacity(meshes.len());
            let mut vbufs = Vec::with_capacity(meshes.len());
            let mut ibufs = Vec::with_capacity(meshes.len());
            let mut size_descs = Vec::with_capacity(meshes.len());

            for (mi, mesh) in meshes.iter().enumerate() {
                if mesh.is_empty() {
                    return Err(GpuError::InvalidInput(format!("mesh {mi} has 0 triangles")));
                }
                let (vbuf, ibuf, sz) = create_mapped_blas_buffers(&state.device, mesh, "rq-blas");
                let blas = state.device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("rq-blas"),
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles {
                        descriptors: vec![sz.clone()],
                    },
                );
                vbufs.push(vbuf);
                ibufs.push(ibuf);
                size_descs.push(sz);
                blases.push(blas);
            }

            state.queue.submit(std::iter::empty());
            state.device.poll(wgpu::Maintain::Wait);
            let mut enc_blas = state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rq-blas-build"),
                });
            {
                let entries: Vec<wgpu::BlasBuildEntry<'_>> = blases
                    .iter()
                    .enumerate()
                    .map(|(i, blas)| wgpu::BlasBuildEntry {
                        blas,
                        geometry: wgpu::BlasGeometries::TriangleGeometries(vec![
                            wgpu::BlasTriangleGeometry {
                                size: &size_descs[i],
                                vertex_buffer: &vbufs[i],
                                first_vertex: 0,
                                vertex_stride: 12,
                                index_buffer: Some(&ibufs[i]),
                                first_index: Some(0),
                                transform_buffer: None,
                                transform_buffer_offset: None,
                            },
                        ]),
                    })
                    .collect();
                enc_blas.build_acceleration_structures(entries.iter(), std::iter::empty());
            }
            state.queue.submit(Some(enc_blas.finish()));
            state.device.poll(wgpu::Maintain::Wait);
            let blas_build_ms = t_blas0.elapsed().as_secs_f64() * 1e3;

            let t_tlas0 = Instant::now();
            let tlas = state.device.create_tlas(&wgpu::CreateTlasDescriptor {
                label: Some("rq-tlas"),
                max_instances: instances.len() as u32,
                flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE
                    | wgpu::AccelerationStructureFlags::ALLOW_UPDATE,
                update_mode: wgpu::AccelerationStructureUpdateMode::Build,
            });
            let mut tlas_pkg = wgpu::TlasPackage::new(tlas);
            for (idx, inst) in instances.iter().enumerate() {
                tlas_pkg[idx] = Some(wgpu::TlasInstance::new(
                    &blases[inst.mesh_id as usize],
                    inst.transform,
                    inst.custom_index & 0x00FF_FFFF,
                    inst.mask,
                ));
            }
            // R04: Vulkan instances_buffer ordering (see `build_rq_tlas`), covered by
            // tests/ray_query_sync.rs under Khronos synchronization validation.
            build_rq_tlas(
                &state.device,
                &state.queue,
                "rq-tlas-build",
                &tlas_pkg,
                &blases,
                instances,
            )?;
            let tlas_build_ms = t_tlas0.elapsed().as_secs_f64() * 1e3;

            state.accel = AccelState::Hardware {
                blases,
                _vbufs: vbufs,
                _ibufs: ibufs,
                tlas_pkg,
                instance_count: instances.len() as u32,
            };

            Ok(AccelBuildStats {
                backend: RayTracingBackend::HardwareRayQuery,
                blas_build_ms,
                tlas_build_ms,
                bvh_build_ms: 0.0,
                tri_count: total_tris,
                blas_count: meshes.len() as u32,
                instance_count: instances.len() as u32,
            })
        } else {
            let t_bvh0 = Instant::now();
            let mut all_nodes = Vec::new();
            let mut all_tris = Vec::new();
            let mut mesh_metas = Vec::with_capacity(meshes.len());

            for mesh in meshes {
                let mut tmp_scene = RtScene::new();
                tmp_scene.add_material(crate::rt_types::GpuRtMaterial::diffuse([1.0; 3]));
                for (orig_idx, tri) in mesh.iter().enumerate() {
                    let mut t = *tri;
                    t.material_id = 0;
                    t.light_id = orig_idx as u32;
                    tmp_scene.triangles.push(t);
                }
                // Build BVH2 while preserving original triangle indices in `light_id`!
                let (nodes, compact_tris) = build_compact_bvh(mesh);
                let node_off = all_nodes.len() as u32;
                let tri_off = all_tris.len() as u32;
                let aabb_min = nodes[0].aabb_min;
                let aabb_max = nodes[0].aabb_max;
                all_nodes.extend_from_slice(&nodes);
                all_tris.extend_from_slice(&compact_tris);
                mesh_metas.push(MeshAccelMeta {
                    blas_node_offset: node_off,
                    blas_tri_offset: tri_off,
                    local_aabb_min: aabb_min,
                    local_aabb_max: aabb_max,
                });
            }
            let bvh_build_ms = t_bvh0.elapsed().as_secs_f64() * 1e3;

            let t_tlas0 = Instant::now();
            let comp_instances = build_compute_instances(&mesh_metas, instances);
            let instances_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rq-comp-instances"),
                contents: cast_slice(&comp_instances),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            });
            let nodes_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rq-comp-nodes"),
                contents: cast_slice(&all_nodes),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let tris_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rq-comp-tris"),
                contents: cast_slice(&all_tris),
                usage: wgpu::BufferUsages::STORAGE,
            });
            let tlas_build_ms = t_tlas0.elapsed().as_secs_f64() * 1e3;

            state.accel = AccelState::Compute {
                mesh_metas,
                instances_buf,
                nodes_buf,
                tris_buf,
                instance_count: instances.len() as u32,
            };

            Ok(AccelBuildStats {
                backend: RayTracingBackend::ComputeBvh,
                blas_build_ms: 0.0,
                tlas_build_ms,
                bvh_build_ms,
                tri_count: total_tris,
                blas_count: meshes.len() as u32,
                instance_count: instances.len() as u32,
            })
        }
    }

    /// Updates TLAS instance transforms/masks dynamically without rebuilding BLAS geometry.
    pub fn update_tlas_instances(&mut self, instances: &[RayQueryInstance]) -> Result<f64, GpuError> {
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("RayQueryService dropped".to_owned()))?;
        let t0 = Instant::now();
        match &mut state.accel {
            AccelState::None => {
                return Err(GpuError::InvalidInput(
                    "no geometry uploaded to RayQueryService".to_owned(),
                ));
            }
            AccelState::Hardware {
                blases,
                tlas_pkg,
                instance_count,
                ..
            } => {
                if instances.len() > tlas_pkg.get().len() {
                    return Err(GpuError::InvalidInput(
                        "update_tlas_instances exceeded initial max_instances".to_owned(),
                    ));
                }
                // Validate before touching `tlas_pkg`/`instance_count` so a rejected update
                // leaves the previous TLAS state intact.
                if instances.is_empty() {
                    return Err(GpuError::InvalidInput(
                        "update_tlas_instances needs at least one instance".to_owned(),
                    ));
                }
                if instances.iter().any(|inst| inst.mesh_id as usize >= blases.len()) {
                    return Err(GpuError::InvalidInput(
                        "update_tlas_instances mesh_id out of range".to_owned(),
                    ));
                }
                for (i, slot) in tlas_pkg.get_mut_slice(0..tlas_pkg.get().len()).unwrap().iter_mut().enumerate() {
                    if let Some(inst) = instances.get(i) {
                        *slot = Some(wgpu::TlasInstance::new(
                            &blases[inst.mesh_id as usize],
                            inst.transform,
                            inst.custom_index & 0x00FF_FFFF,
                            inst.mask,
                        ));
                    } else {
                        *slot = None;
                    }
                }
                *instance_count = instances.len() as u32;
                build_rq_tlas(
                    &state.device,
                    &state.queue,
                    "rq-tlas-update",
                    tlas_pkg,
                    blases,
                    instances,
                )?;
            }
            AccelState::Compute {
                mesh_metas,
                instances_buf,
                instance_count,
                ..
            } => {
                if instances.len() > (*instance_count as usize) {
                    return Err(GpuError::InvalidInput(
                        "update_tlas_instances exceeded initial instance buffer size".to_owned(),
                    ));
                }
                let comp = build_compute_instances(mesh_metas, instances);
                state.queue.write_buffer(instances_buf, 0, cast_slice(&comp));
                *instance_count = instances.len() as u32;
            }
        }
        Ok(t0.elapsed().as_secs_f64() * 1e3)
    }

    /// Executes a batch of closest-hit ray queries across the uploaded TLAS/BVH.
    pub fn batch_closest_hit(
        &mut self,
        rays: &[RayQueryInput],
    ) -> Result<RayBatchOutput<RayQueryHit>, GpuError> {
        if rays.is_empty() {
            return Ok(RayBatchOutput {
                results: Vec::new(),
                wall_ms: 0.0,
                mrays_per_sec: 0.0,
                active_backend: self.active_rt_backend,
            });
        }
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| GpuError::InvalidInput("RayQueryService dropped".to_owned()))?;
        let n = rays.len() as u32;
        let hit_bytes = (rays.len() * std::mem::size_of::<RayQueryHit>()) as u64;
        let rays_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rq-rays"),
            contents: cast_slice(rays),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let hits_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-hits"),
            size: hit_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let any_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-any-dummy"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let readback = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-hits-readback"),
            size: hit_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (inst_count, bg) = create_batch_bind_group(state, &rays_buf, &hits_buf, &any_buf)?;
        let bp = BatchParams {
            ray_count: n,
            instance_count: inst_count,
            _pad0: 0,
            _pad1: 0,
        };
        state.queue.write_buffer(&state.params_buf, 0, bytemuck::bytes_of(&bp));

        let t0 = Instant::now();
        let mut enc = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rq-closest-enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rq-closest-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&state.closest_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(n.div_ceil(64), 1, 1);
        }
        enc.copy_buffer_to_buffer(&hits_buf, 0, &readback, 0, hit_bytes);
        let _warp_guard = if self.device_type == wgpu::DeviceType::Cpu {
            Some(crate::WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        state.queue.submit(Some(enc.finish()));
        let raw = map_read(&state.device, &readback, hit_bytes as usize)?;
        let elapsed_s = t0.elapsed().as_secs_f64();
        let results: Vec<RayQueryHit> = cast_slice(&raw).to_vec();
        Ok(RayBatchOutput {
            results,
            wall_ms: elapsed_s * 1e3,
            mrays_per_sec: (f64::from(n) / 1e6) / elapsed_s.max(1e-9),
            active_backend: self.active_rt_backend,
        })
    }

    /// Executes a batch of any-hit occlusion queries (`1` = occluded, `0` = clear).
    pub fn batch_any_hit(&mut self, rays: &[RayQueryInput]) -> Result<RayBatchOutput<u32>, GpuError> {
        if rays.is_empty() {
            return Ok(RayBatchOutput {
                results: Vec::new(),
                wall_ms: 0.0,
                mrays_per_sec: 0.0,
                active_backend: self.active_rt_backend,
            });
        }
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| GpuError::InvalidInput("RayQueryService dropped".to_owned()))?;
        let n = rays.len() as u32;
        let any_bytes = (rays.len() * std::mem::size_of::<u32>()) as u64;
        let rays_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rq-rays-any"),
            contents: cast_slice(rays),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let hits_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-hits-dummy"),
            size: std::mem::size_of::<RayQueryHit>() as u64,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let any_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-any-out"),
            size: any_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = state.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rq-any-readback"),
            size: any_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (inst_count, bg) = create_batch_bind_group(state, &rays_buf, &hits_buf, &any_buf)?;
        let bp = BatchParams {
            ray_count: n,
            instance_count: inst_count,
            _pad0: 0,
            _pad1: 0,
        };
        state.queue.write_buffer(&state.params_buf, 0, bytemuck::bytes_of(&bp));

        let t0 = Instant::now();
        let mut enc = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rq-any-enc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rq-any-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&state.any_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(n.div_ceil(64), 1, 1);
        }
        enc.copy_buffer_to_buffer(&any_buf, 0, &readback, 0, any_bytes);
        let _warp_guard = if self.device_type == wgpu::DeviceType::Cpu {
            Some(crate::WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        state.queue.submit(Some(enc.finish()));
        let raw = map_read(&state.device, &readback, any_bytes as usize)?;
        let elapsed_s = t0.elapsed().as_secs_f64();
        let results: Vec<u32> = cast_slice(&raw).to_vec();
        Ok(RayBatchOutput {
            results,
            wall_ms: elapsed_s * 1e3,
            mrays_per_sec: (f64::from(n) / 1e6) / elapsed_s.max(1e-9),
            active_backend: self.active_rt_backend,
        })
    }
}

fn create_batch_bind_group(
    state: &ServiceState,
    rays_buf: &wgpu::Buffer,
    hits_buf: &wgpu::Buffer,
    any_buf: &wgpu::Buffer,
) -> Result<(u32, wgpu::BindGroup), GpuError> {
    match &state.accel {
        AccelState::None => Err(GpuError::InvalidInput(
            "no geometry uploaded to RayQueryService".to_owned(),
        )),
        AccelState::Hardware {
            tlas_pkg,
            instance_count,
            ..
        } => {
            let bg = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rq-hw-bg"),
                layout: &state.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: state.params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: tlas_pkg.as_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: rays_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: hits_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: any_buf.as_entire_binding(),
                    },
                ],
            });
            Ok((*instance_count, bg))
        }
        AccelState::Compute {
            instances_buf,
            nodes_buf,
            tris_buf,
            instance_count,
            ..
        } => {
            let bg = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rq-bvh-bg"),
                layout: &state.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: state.params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: instances_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: nodes_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: tris_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: rays_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: hits_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: any_buf.as_entire_binding(),
                    },
                ],
            });
            Ok((*instance_count, bg))
        }
    }
}

struct CompactBuildItem {
    tri: CompactTri,
    bmin: [f32; 3],
    bmax: [f32; 3],
    centroid: [f32; 3],
}

fn build_compact_bvh(mesh: &[GpuRtTriangle]) -> (Vec<GpuBvhNode>, Vec<CompactTri>) {
    let mut items: Vec<CompactBuildItem> = mesh
        .iter()
        .enumerate()
        .map(|(idx, tri)| {
            let p1 = add3(tri.p0, tri.e1);
            let p2 = add3(tri.p0, tri.e2);
            let bmin = min3(tri.p0, min3(p1, p2));
            let bmax = max3(tri.p0, max3(p1, p2));
            CompactBuildItem {
                tri: CompactTri {
                    p0: tri.p0,
                    orig_index: idx as u32,
                    e1: tri.e1,
                    _pad0: 0,
                    e2: tri.e2,
                    _pad1: 0,
                },
                bmin,
                bmax,
                centroid: mul3_s(add3(bmin, bmax), 0.5),
            }
        })
        .collect();
    let mut nodes = Vec::with_capacity(mesh.len() * 2);
    let count = items.len();
    build_compact_bvh_rec(&mut items, 0, count, &mut nodes);
    let tris = items.into_iter().map(|i| i.tri).collect();
    (nodes, tris)
}

fn build_compact_bvh_rec(
    items: &mut [CompactBuildItem],
    offset: usize,
    count: usize,
    nodes: &mut Vec<GpuBvhNode>,
) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut cmin = [f32::INFINITY; 3];
    let mut cmax = [f32::NEG_INFINITY; 3];
    for it in &items[..count] {
        bmin = min3(bmin, it.bmin);
        bmax = max3(bmax, it.bmax);
        cmin = min3(cmin, it.centroid);
        cmax = max3(cmax, it.centroid);
    }
    bmin = sub3(bmin, [1e-4; 3]);
    bmax = add3(bmax, [1e-4; 3]);
    let node_idx = nodes.len();
    if count <= 4 {
        nodes.push(GpuBvhNode {
            aabb_min: bmin,
            right_or_first: offset as u32,
            aabb_max: bmax,
            tri_count: count as u32,
        });
        return;
    }
    let ext = sub3(cmax, cmin);
    let mut axis = 0_usize;
    if ext[1] > ext[axis] {
        axis = 1;
    }
    if ext[2] > ext[axis] {
        axis = 2;
    }
    let mid = count / 2;
    items[..count].select_nth_unstable_by(mid, |a, b| a.centroid[axis].total_cmp(&b.centroid[axis]));
    nodes.push(GpuBvhNode {
        aabb_min: bmin,
        right_or_first: 0,
        aabb_max: bmax,
        tri_count: 0,
    });
    build_compact_bvh_rec(&mut items[..mid], offset, mid, nodes);
    let right_idx = nodes.len();
    build_compact_bvh_rec(&mut items[mid..count], offset + mid, count - mid, nodes);
    nodes[node_idx].right_or_first = right_idx as u32;
}

fn build_compute_instances(
    metas: &[MeshAccelMeta],
    instances: &[RayQueryInstance],
) -> Vec<ComputeTlasInstance> {
    instances
        .iter()
        .map(|inst| {
            let meta = &metas[inst.mesh_id as usize];
            let (wmin, wmax) = transform_aabb(&inst.transform, meta.local_aabb_min, meta.local_aabb_max);
            let inv = invert_affine_3x4(&inst.transform);
            ComputeTlasInstance {
                inv_row0: inv[0],
                inv_row1: inv[1],
                inv_row2: inv[2],
                aabb_min: wmin,
                blas_node_offset: meta.blas_node_offset,
                aabb_max: wmax,
                blas_tri_offset: meta.blas_tri_offset,
                custom_index: inst.custom_index & 0x00FF_FFFF,
                mask: u32::from(inst.mask),
                _pad0: 0,
                _pad1: 0,
            }
        })
        .collect()
}

fn transform_aabb(m: &[f32; 12], bmin: [f32; 3], bmax: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let mut wmin = [f32::INFINITY; 3];
    let mut wmax = [f32::NEG_INFINITY; 3];
    for sx in [bmin[0], bmax[0]] {
        for sy in [bmin[1], bmax[1]] {
            for sz in [bmin[2], bmax[2]] {
                let p = [
                    m[0] * sx + m[1] * sy + m[2] * sz + m[3],
                    m[4] * sx + m[5] * sy + m[6] * sz + m[7],
                    m[8] * sx + m[9] * sy + m[10] * sz + m[11],
                ];
                wmin = min3(wmin, p);
                wmax = max3(wmax, p);
            }
        }
    }
    (sub3(wmin, [1e-4; 3]), add3(wmax, [1e-4; 3]))
}

fn invert_affine_3x4(m: &[f32; 12]) -> [[f32; 4]; 3] {
    let a00 = m[0];
    let a01 = m[1];
    let a02 = m[2];
    let tx = m[3];
    let a10 = m[4];
    let a11 = m[5];
    let a12 = m[6];
    let ty = m[7];
    let a20 = m[8];
    let a21 = m[9];
    let a22 = m[10];
    let tz = m[11];

    let c00 = a11 * a22 - a12 * a21;
    let c01 = a02 * a21 - a01 * a22;
    let c02 = a01 * a12 - a02 * a11;
    let c10 = a12 * a20 - a10 * a22;
    let c11 = a00 * a22 - a02 * a20;
    let c12 = a02 * a10 - a00 * a12;
    let c20 = a10 * a21 - a11 * a20;
    let c21 = a01 * a20 - a00 * a21;
    let c22 = a00 * a11 - a01 * a10;

    let det = a00 * c00 + a01 * c10 + a02 * c20;
    let inv_det = if det.abs() > 1e-12 { 1.0 / det } else { 0.0 };

    let r00 = c00 * inv_det;
    let r01 = c01 * inv_det;
    let r02 = c02 * inv_det;
    let r10 = c10 * inv_det;
    let r11 = c11 * inv_det;
    let r12 = c12 * inv_det;
    let r20 = c20 * inv_det;
    let r21 = c21 * inv_det;
    let r22 = c22 * inv_det;

    [
        [r00, r01, r02, -(r00 * tx + r01 * ty + r02 * tz)],
        [r10, r11, r12, -(r10 * tx + r11 * ty + r12 * tz)],
        [r20, r21, r22, -(r20 * tx + r21 * ty + r22 * tz)],
    ]
}

pub(crate) fn map_read(
    device: &wgpu::Device,
    buf: &wgpu::Buffer,
    len: usize,
) -> Result<Vec<u8>, GpuError> {
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);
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
