//! Shared GPU Compute & Hardware Ray-Query Path-Tracer, Texture Atlas,
//! Skin/Eye/Hair/Cloth Materials, HDRI 2D-CDF Importance Sampling, AOVs, & OCIO 3D-LUT Pipeline.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Zeroable, cast_slice};
use wgpu::util::DeviceExt;

pub use crate::ray_query::{
    RAY_QUERY_BVH_WGSL, RAY_QUERY_HW_WGSL, RayBatchOutput, RayQueryHit, RayQueryInput,
    RayQueryInstance, RayQueryService,
};
pub use crate::rt_types::{
    AccelBuildStats, GpuAddressMode, GpuBvhNode, GpuHdriEnvMap, GpuLut3D, GpuRtAreaLight,
    GpuRtInstance, GpuRtMaterial, GpuRtTriangle, GpuTextureAtlas, GpuTextureDesc,
    GpuTextureFilter, GpuTextureFormat, INVALID_ID, MAT_CLOTH, MAT_DIELECTRIC, MAT_DIFFUSE,
    MAT_EMISSIVE, MAT_EYE, MAT_FLAG_ALPHA_STOCHASTIC, MAT_FLAG_DOUBLE_SIDED,
    MAT_FLAG_OPACITY_FROM_ALPHA, MAT_FLAG_ORM_PACKED, MAT_FLAG_THIN_WALLED,
    MAT_FLAG_EXPLICIT_ABSORPTION, MAT_FLAG_DIELECTRIC_PRIO_MASK, MAT_FLAG_DIELECTRIC_PRIO_SHIFT,
    MAT_HAIR, MAT_METALLIC_ROUGHNESS, MAT_SKIN, RayTracingBackend, RtCamera, RtEnvironment,
    RtInstance, RtLutDomain, RtMeshPrototype, RtRenderOptions, RtRenderOutput, RtRenderParams,
    RtScene, RtToneMapMode, TRI_FLAG_DOUBLE_SIDED, white_balance_rgb,
};

use crate::ray_query::{HW_RT_FEATURES, map_read};
use crate::rt_types::{
    EPS_HIT, INV_PI, PI, RtUniforms, T_MAX_INF, add3, cross3, dot3, len3, lerp3, mul3_c, mul3_s,
    normalize3, reflect3, refract3, sub3,
};
use crate::{
    BackendKind, GpuContext, GpuContextOptions, GpuError, WGPU_INIT_LOCK, shared_context_with,
};

/// Embedded WGSL compute BVH2 path-tracing shader source.
pub const COMPUTE_RT_WGSL: &str = include_str!("../shaders/compute_rt.wgsl");

/// Embedded WGSL display tonemap shader source (`ComputeBvh` pass 2).
pub const COMPUTE_TONEMAP_WGSL: &str = include_str!("../shaders/compute_tonemap.wgsl");

/// Embedded WGSL hardware ray-query path-tracing shader source (`VK_KHR_ray_query`).
pub const HW_RAY_QUERY_WGSL: &str = include_str!("../shaders/hw_ray_query.wgsl");

struct UploadedRtScene {
    bvh_buf: Option<wgpu::Buffer>,
    tris_buf: wgpu::Buffer,
    mats_buf: wgpu::Buffer,
    lights_buf: wgpu::Buffer,
    instances_buf: wgpu::Buffer,
    node_count: u32,
    tri_count: u32,
    mat_count: u32,
    light_count: u32,
    instance_count: u32,
    atlas: GpuTextureAtlas,
    blases: Vec<wgpu::Blas>,
    _blas_vbufs: Vec<wgpu::Buffer>,
    _blas_ibufs: Vec<wgpu::Buffer>,
    proto_offsets: Vec<u32>,
    tlas_pkg: Option<wgpu::TlasPackage>,
    accel_stats: AccelBuildStats,
}

struct LutMeta {
    entries: Vec<[f32; 4]>,
    size: u32,
    mode: u32,
    is_display_srgb: u32,
    epsilon: f32,
    max_linear: f32,
    domain_min: [f32; 4],
    domain_max: [f32; 4],
}

struct PackedTables {
    buf: wgpu::Buffer,
    tex_count: u32,
    tex_meta_vec4_off: u32,
    texel_vec4_off: u32,
    lut_vec4_off: u32,
    hdri_tex_id: u32,
    hdri_w: u32,
    hdri_h: u32,
    hdri_marginal_vec4_off: u32,
    hdri_cond_vec4_off: u32,
    hdri_total_weight: f32,
}

struct FrameTargets {
    width: u32,
    height: u32,
    aov_enabled: bool,
    accum_buf: wgpu::Buffer,
    rgba8_buf: wgpu::Buffer,
    rgba8_readback: wgpu::Buffer,
    hdr_readback: wgpu::Buffer,
    stats_buf: wgpu::Buffer,
    stats_readback: wgpu::Buffer,
}

struct HardwarePipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

struct RtState {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bvh_bgl: wgpu::BindGroupLayout,
    bvh_pipeline: wgpu::ComputePipeline,
    tonemap_pipeline: wgpu::ComputePipeline,
    hardware: Option<HardwarePipeline>,
    uniforms_buf: wgpu::Buffer,
    uploaded_scene: Option<UploadedRtScene>,
    lut: LutMeta,
    hdri: Option<GpuHdriEnvMap>,
    packed_tables: PackedTables,
    tables_dirty: bool,
    targets: Option<FrameTargets>,
}

/// Persistent GPU path-tracer supporting both `HardwareRayQuery` (`VK_KHR_ray_query`)
/// and portable `ComputeBvh` fallback across Vulkan & DX12.
pub struct GpuPathTracer {
    context: Arc<GpuContext>,
    adapter_name: String,
    backend: BackendKind,
    device_type: wgpu::DeviceType,
    supports_hw_rt: bool,
    active_rt_backend: RayTracingBackend,
    state: Option<RtState>,
}

impl Drop for GpuPathTracer {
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

fn common_bgl_entries(binding1: wgpu::BindGroupLayoutEntry) -> [wgpu::BindGroupLayoutEntry; 9] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(std::mem::size_of::<RtUniforms>() as u64),
            },
            count: None,
        },
        binding1,
        bgl_storage(2, true, std::mem::size_of::<GpuRtTriangle>() as u64),
        bgl_storage(3, true, std::mem::size_of::<GpuRtMaterial>() as u64),
        bgl_storage(4, true, std::mem::size_of::<GpuRtAreaLight>() as u64),
        bgl_storage(5, true, 16),
        bgl_storage(6, false, 16),
        bgl_storage(7, false, 4),
        bgl_storage(8, false, 4),
    ]
}

impl HardwarePipeline {
    fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let report = std::env::var_os("FORGE_REPORT_ADAPTER").is_some();
        if report {
            eprintln!("rt-hw-pipeline: creating hardware ray-query shader and pipeline");
        }
        let started = Instant::now();
        device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hw_ray_query.wgsl"),
            source: wgpu::ShaderSource::Wgsl(HW_RAY_QUERY_WGSL.into()),
        });
        let mut entries = Vec::with_capacity(10);
        entries.extend_from_slice(&common_bgl_entries(wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::AccelerationStructure,
            count: None,
        }));
        entries.push(bgl_storage(
            9,
            true,
            std::mem::size_of::<GpuRtInstance>() as u64,
        ));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt-hw-bgl"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rt-hw-pl"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let compile_started = Instant::now();
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rt-hw-pipeline"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let compile_ms = compile_started.elapsed().as_secs_f64() * 1e3;
        let validation = pollster::block_on(device.pop_error_scope());
        let out_of_memory = pollster::block_on(device.pop_error_scope());
        if report {
            eprintln!(
                "rt-hw-pipeline: create_compute_pipeline={compile_ms:.3} ms total={:.3} ms",
                started.elapsed().as_secs_f64() * 1e3
            );
        }
        if let Some(err) = out_of_memory {
            return Err(GpuError::InvalidInput(format!(
                "rt-hw-pipeline out of memory: {err}"
            )));
        }
        if let Some(err) = validation {
            return Err(GpuError::InvalidInput(format!(
                "rt-hw-pipeline validation failed: {err}"
            )));
        }
        Ok(Self { layout, pipeline })
    }
}

impl GpuPathTracer {
    /// Initializes a `GpuPathTracer` with `RayTracingBackend::Auto` (prefers HW Ray Query on
    /// RTX Vulkan, automatically falls back to `ComputeBvh` on DX12 WARP / non-HW-RT adapters).
    pub fn new() -> Result<Self, GpuError> {
        Self::with_rt_backend(RayTracingBackend::Auto)
    }

    /// Initializes a `GpuPathTracer` pinned to a specific [`BackendKind`].
    pub fn with_backend(backend: BackendKind) -> Result<Self, GpuError> {
        Self::with_backend_and_rt(backend, RayTracingBackend::Auto)
    }

    /// Initializes a `GpuPathTracer` requesting a specific [`RayTracingBackend`].
    pub fn with_rt_backend(rt_backend: RayTracingBackend) -> Result<Self, GpuError> {
        let context = shared_context_with(GpuContextOptions {
            preferred_backend: None,
            required_features: wgpu::Features::empty(),
            require_hardware: rt_backend == RayTracingBackend::HardwareRayQuery,
        })?;
        Self::with_context(context, rt_backend)
    }

    /// Initializes a `GpuPathTracer` pinned to both [`BackendKind`] and [`RayTracingBackend`].
    pub fn with_backend_and_rt(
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

    /// Initializes a `GpuPathTracer` on top of an existing shared [`GpuContext`].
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
                        "adapter '{}' ({backend}) lacks EXPERIMENTAL_RAY_TRACING_ACCELERATION_STRUCTURE | EXPERIMENTAL_RAY_QUERY",
                        info.name
                    )));
                }
                RayTracingBackend::HardwareRayQuery
            }
            RayTracingBackend::ComputeBvh => RayTracingBackend::ComputeBvh,
        };

        let request_hw = supports_hw_rt && rt_backend != RayTracingBackend::ComputeBvh;
        let device = context.device.clone();
        let queue = context.queue.clone();

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let bvh_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compute_rt.wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPUTE_RT_WGSL.into()),
        });
        let tonemap_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compute_tonemap.wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPUTE_TONEMAP_WGSL.into()),
        });
        let bvh_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt-bvh-bgl"),
            entries: &common_bgl_entries(bgl_storage(1, true, std::mem::size_of::<GpuBvhNode>() as u64)),
        });
        let bvh_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rt-bvh-pl"),
            bind_group_layouts: &[&bvh_bgl],
            push_constant_ranges: &[],
        });
        let bvh_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rt-bvh-pipeline"),
            layout: Some(&bvh_pl),
            module: &bvh_shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let tonemap_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rt-tonemap-pipeline"),
            layout: Some(&bvh_pl),
            module: &tonemap_shader,
            entry_point: Some("tonemap_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        if let Some(err) = pollster::block_on(device.pop_error_scope()) {
            return Err(GpuError::InvalidInput(format!(
                "compute_rt pipeline validation failed: {err}"
            )));
        }

        let uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rt-uniforms"),
            size: std::mem::size_of::<RtUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let lut = disabled_lut_meta();
        let packed_tables = pack_tables(&device, None, &lut, None);

        Ok(Self {
            context,
            adapter_name: info.name,
            backend,
            device_type: info.device_type,
            supports_hw_rt: request_hw,
            active_rt_backend,
            state: Some(RtState {
                device,
                queue,
                bvh_bgl,
                bvh_pipeline,
                tonemap_pipeline,
                hardware: None,
                uniforms_buf,
                uploaded_scene: None,
                lut,
                hdri: None,
                packed_tables,
                tables_dirty: false,
                targets: None,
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

    /// Switches active ray-tracing backend between `HardwareRayQuery` and `ComputeBvh`
    /// when the device was initialized with hardware ray-query support. Re-upload
    /// the scene after switching to build the selected backend's acceleration data.
    pub fn set_rt_backend(&mut self, rt_backend: RayTracingBackend) -> Result<(), GpuError> {
        let resolved = match rt_backend {
            RayTracingBackend::Auto => {
                if self.supports_hw_rt {
                    RayTracingBackend::HardwareRayQuery
                } else {
                    RayTracingBackend::ComputeBvh
                }
            }
            RayTracingBackend::HardwareRayQuery => {
                if !self.supports_hw_rt {
                    return Err(GpuError::InvalidInput(
                        "HardwareRayQuery not enabled on this GpuPathTracer instance".to_owned(),
                    ));
                }
                RayTracingBackend::HardwareRayQuery
            }
            RayTracingBackend::ComputeBvh => RayTracingBackend::ComputeBvh,
        };
        self.active_rt_backend = resolved;
        Ok(())
    }

    #[must_use]
    pub fn last_accel_build_stats(&self) -> Option<AccelBuildStats> {
        self.state
            .as_ref()
            .and_then(|s| s.uploaded_scene.as_ref())
            .map(|u| u.accel_stats)
    }

    /// Builds acceleration structures (BLAS/TLAS for `HardwareRayQuery`, or CPU BVH2 for `ComputeBvh`)
    /// and uploads triangles, materials, lights, instances, and textures.
    pub fn upload_scene(&mut self, scene: &mut RtScene) -> Result<(), GpuError> {
        let logical_tris = scene.checked_triangle_count()?;
        let want_hw = self.active_rt_backend == RayTracingBackend::HardwareRayQuery;
        // The instanced shader indexes only prototype triangles. Mixed inputs
        // use a single identity BLAS/TLAS over the complete world mesh, so a
        // transform edit requires a fresh upload instead of a TLAS-only refit.
        let use_instanced_hw = want_hw && !scene.instances.is_empty() && scene.direct_triangles().is_empty();
        let bvh_build_ms = if !want_hw {
            let t_bvh0 = Instant::now();
            scene.ensure_bvh_built()?;
            t_bvh0.elapsed().as_secs_f64() * 1e3
        } else {
            scene.ensure_lights_ready()?;
            if !use_instanced_hw {
                scene.materialize_world_triangles()?;
            }
            0.0
        };

        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;

        // Auto can select hardware even when callers only upload compute scenes.
        // Cache the pair only after validation succeeds, across backend switches.
        if want_hw && state.hardware.is_none() {
            state.hardware = Some(HardwarePipeline::new(&state.device)?);
        }

        let bvh_buf = if !want_hw {
            Some(state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-bvh-nodes"),
                contents: cast_slice(&scene.bvh_nodes),
                usage: wgpu::BufferUsages::STORAGE,
            }))
        } else {
            None
        };
        let tri_slice: &[GpuRtTriangle] = if use_instanced_hw {
            &scene.proto_triangles
        } else {
            &scene.triangles
        };
        let tris_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt-triangles"),
            contents: cast_slice(tri_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let mats_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt-materials"),
            contents: cast_slice(&scene.materials),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let dummy_light = [GpuRtAreaLight::zeroed()];
        let light_slice: &[GpuRtAreaLight] = if scene.lights.is_empty() {
            &dummy_light
        } else {
            &scene.lights
        };
        let lights_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt-lights"),
            contents: cast_slice(light_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let dummy_inst = [GpuRtInstance::zeroed()];
        let gpu_instances: Vec<GpuRtInstance> = if use_instanced_hw {
            scene
                .instances
                .iter()
                .map(|inst| {
                    let off = scene.prototypes[inst.prototype_id as usize].tri_offset;
                    inst.to_gpu(off)
                })
                .collect()
        } else {
            Vec::new()
        };
        let inst_slice: &[GpuRtInstance] = if gpu_instances.is_empty() {
            &dummy_inst
        } else {
            &gpu_instances
        };
        let instances_buf = state.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt-hw-instances"),
            contents: cast_slice(inst_slice),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let mut blases: Vec<wgpu::Blas> = Vec::new();
        let mut blas_vbufs: Vec<wgpu::Buffer> = Vec::new();
        let mut blas_ibufs: Vec<wgpu::Buffer> = Vec::new();
        let mut proto_offsets: Vec<u32> = Vec::new();
        let mut tlas_pkg = None;
        let mut blas_build_ms = 0.0;
        let mut tlas_build_ms = 0.0;

        if want_hw {
            if use_instanced_hw {
                let mut size_descs = Vec::with_capacity(scene.prototypes.len());
                proto_offsets.reserve(scene.prototypes.len());
                for (pi, proto) in scene.prototypes.iter().enumerate() {
                    let start = proto.tri_offset as usize;
                    let end = start + (proto.tri_count as usize);
                    let tris = &scene.proto_triangles[start..end];
                    let (vbuf, ibuf, size_desc) = create_blas_buffers(&state.device, tris, pi);
                    proto_offsets.push(proto.tri_offset);
                    blas_vbufs.push(vbuf);
                    blas_ibufs.push(ibuf);
                    size_descs.push(size_desc);
                }
                for (pi, size_desc) in size_descs.iter().enumerate() {
                    let b = state.device.create_blas(
                        &wgpu::CreateBlasDescriptor {
                            label: Some(&format!("rt-hw-blas-{pi}")),
                            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                        },
                        wgpu::BlasGeometrySizeDescriptors::Triangles {
                            descriptors: vec![size_desc.clone()],
                        },
                    );
                    blases.push(b);
                }
                state.queue.submit(std::iter::empty());
                state.device.poll(wgpu::Maintain::Wait);
                let t_b0 = Instant::now();
                let mut enc_b = state
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("rt-hw-blas-batch-enc"),
                    });
                let geoms: Vec<wgpu::BlasGeometries<'_>> = (0..blases.len())
                    .map(|pi| {
                        wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                            size: &size_descs[pi],
                            vertex_buffer: &blas_vbufs[pi],
                            first_vertex: 0,
                            vertex_stride: 12,
                            index_buffer: Some(&blas_ibufs[pi]),
                            first_index: Some(0),
                            transform_buffer: None,
                            transform_buffer_offset: None,
                        }])
                    })
                    .collect();
                let entries: Vec<wgpu::BlasBuildEntry<'_>> = blases
                    .iter()
                    .zip(geoms)
                    .map(|(b, g)| wgpu::BlasBuildEntry {
                        blas: b,
                        geometry: g,
                    })
                    .collect();
                enc_b.build_acceleration_structures(entries.iter(), std::iter::empty());
                state.queue.submit(Some(enc_b.finish()));
                state.device.poll(wgpu::Maintain::Wait);
                blas_build_ms = t_b0.elapsed().as_secs_f64() * 1e3;
            } else {
                let (vbuf, ibuf, size_desc) = create_blas_buffers(&state.device, tri_slice, 0);
                let b = state.device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("rt-hw-blas"),
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles {
                        descriptors: vec![size_desc.clone()],
                    },
                );

                state.queue.submit(std::iter::empty());
                state.device.poll(wgpu::Maintain::Wait);
                let t_b0 = Instant::now();
                let mut enc_b = state
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("rt-hw-blas-enc"),
                    });
                let entry = wgpu::BlasBuildEntry {
                    blas: &b,
                    geometry: wgpu::BlasGeometries::TriangleGeometries(vec![
                        wgpu::BlasTriangleGeometry {
                            size: &size_desc,
                            vertex_buffer: &vbuf,
                            first_vertex: 0,
                            vertex_stride: 12,
                            index_buffer: Some(&ibuf),
                            first_index: Some(0),
                            transform_buffer: None,
                            transform_buffer_offset: None,
                        },
                    ]),
                };
                enc_b.build_acceleration_structures(std::iter::once(&entry), std::iter::empty());
                state.queue.submit(Some(enc_b.finish()));
                state.device.poll(wgpu::Maintain::Wait);
                blas_build_ms = t_b0.elapsed().as_secs_f64() * 1e3;

                blases.push(b);
                blas_vbufs.push(vbuf);
                blas_ibufs.push(ibuf);
            }

            let t_t0 = Instant::now();
            let identity = [RtInstance::identity(0)];
            let instances = if use_instanced_hw { scene.instances.as_slice() } else { &identity };
            let tlas = state.device.create_tlas(&wgpu::CreateTlasDescriptor {
                label: Some("rt-hw-tlas"),
                max_instances: instances.len() as u32,
                flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE
                    | wgpu::AccelerationStructureFlags::ALLOW_UPDATE,
                update_mode: wgpu::AccelerationStructureUpdateMode::Build,
            });
            let mut pkg = wgpu::TlasPackage::new(tlas);
            build_tlas(&state.device, &state.queue, &mut pkg, &blases, instances)?;
            tlas_build_ms = t_t0.elapsed().as_secs_f64() * 1e3;
            tlas_pkg = Some(pkg);
        }

        let instance_count = if use_instanced_hw {
            scene.instances.len() as u32
        } else {
            0
        };
        let accel_stats = AccelBuildStats {
            backend: self.active_rt_backend,
            blas_build_ms,
            tlas_build_ms,
            bvh_build_ms,
            tri_count: logical_tris,
            blas_count: blases.len() as u32,
            instance_count: if tlas_pkg.is_some() {
                if use_instanced_hw {
                    scene.instances.len() as u32
                } else {
                    1
                }
            } else {
                0
            },
        };

        state.uploaded_scene = Some(UploadedRtScene {
            bvh_buf,
            tris_buf,
            mats_buf,
            lights_buf,
            instances_buf,
            node_count: scene.bvh_nodes.len() as u32,
            tri_count: tri_slice.len() as u32,
            mat_count: scene.materials.len() as u32,
            light_count: scene.lights.len() as u32,
            instance_count,
            atlas: scene.texture_atlas.clone(),
            blases,
            _blas_vbufs: blas_vbufs,
            _blas_ibufs: blas_ibufs,
            proto_offsets,
            tlas_pkg,
            accel_stats,
        });
        state.tables_dirty = true;
        Ok(())
    }

    /// Updates instance transforms/materials on an already-uploaded instanced scene by
    /// updating only the TLAS + instance buffer without rebuilding any BLAS.
    pub fn update_tlas_instances(&mut self, instances: &[RtInstance]) -> Result<f64, GpuError> {
        if self.active_rt_backend != RayTracingBackend::HardwareRayQuery {
            return Err(GpuError::InvalidInput("TLAS updates require HardwareRayQuery".into()));
        }
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;
        let uploaded = state
            .uploaded_scene
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("no scene uploaded to GpuPathTracer".to_owned()))?;
        let pkg = uploaded
            .tlas_pkg
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("TLAS not initialized for HW RT".to_owned()))?;
        if uploaded.proto_offsets.is_empty() || instances.len() != (uploaded.instance_count as usize) {
            return Err(GpuError::InvalidInput(format!(
                "update_tlas_instances expects {} instances matching uploaded TLAS, got {}",
                uploaded.instance_count,
                instances.len()
            )));
        }

        let t0 = Instant::now();
        let mut gpu_instances = Vec::with_capacity(instances.len());
        for (idx, inst) in instances.iter().enumerate() {
            let pid = inst.prototype_id as usize;
            let off = *uploaded.proto_offsets.get(pid).ok_or_else(|| {
                GpuError::InvalidInput(format!("instance {idx} prototype_id {pid} out of bounds"))
            })?;
            gpu_instances.push(inst.to_gpu(off));
        }
        build_tlas(&state.device, &state.queue, pkg, &uploaded.blases, instances)?;
        state.queue.write_buffer(&uploaded.instances_buf, 0, cast_slice(&gpu_instances));
        let tlas_ms = t0.elapsed().as_secs_f64() * 1e3;
        uploaded.accel_stats.blas_build_ms = 0.0;
        uploaded.accel_stats.tlas_build_ms = tlas_ms;
        Ok(tlas_ms)
    }

    /// Uploads (or disables with `None`) an optional 3D LUT buffer for ACES/sRGB display output.
    pub fn set_lut3d(&mut self, lut: Option<&GpuLut3D>) -> Result<(), GpuError> {
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;
        state.lut = match lut {
            None => disabled_lut_meta(),
            Some(l) => {
                let (mode, epsilon, max_linear, dmin, dmax) = match l.domain {
                    RtLutDomain::Linear { min, max } => (
                        1_u32,
                        1e-3_f32,
                        1.0_f32,
                        [min[0], min[1], min[2], 0.0],
                        [max[0], max[1], max[2], 1.0],
                    ),
                    RtLutDomain::Log2Shaper {
                        epsilon,
                        max_linear,
                    } => (2_u32, epsilon, max_linear, [0.0; 4], [1.0; 4]),
                };
                LutMeta {
                    entries: l.entries.clone(),
                    size: l.size,
                    mode,
                    is_display_srgb: u32::from(l.is_display_srgb),
                    epsilon,
                    max_linear,
                    domain_min: dmin,
                    domain_max: dmax,
                }
            }
        };
        state.tables_dirty = true;
        Ok(())
    }

    /// Uploads (or clears with `None`) an equirectangular HDRI environment map + 2D CDFs.
    pub fn set_hdri_env(&mut self, hdri: Option<&GpuHdriEnvMap>) -> Result<(), GpuError> {
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;
        state.hdri = hdri.cloned();
        state.tables_dirty = true;
        Ok(())
    }

    /// Dispatches one path-tracing pass (single-shot or progressive accumulation) on the GPU.
    pub fn render(
        &mut self,
        camera: &RtCamera,
        env: &RtEnvironment,
        params: &RtRenderParams,
    ) -> Result<RtRenderOutput, GpuError> {
        self.render_with_options(camera, env, &RtRenderOptions::from(*params))
    }

    /// Dispatches one path-tracing pass with extended exposure EV, white balance, and AOV options.
    pub fn render_with_options(
        &mut self,
        camera: &RtCamera,
        env: &RtEnvironment,
        options: &RtRenderOptions,
    ) -> Result<RtRenderOutput, GpuError> {
        let params = &options.params;
        if params.width == 0
            || params.height == 0
            || params.samples_per_dispatch == 0
            || params.max_bounces == 0
        {
            return Err(GpuError::InvalidInput(
                "width, height, samples_per_dispatch, and max_bounces must be > 0".to_owned(),
            ));
        }

        // On CPU/software adapters (e.g. DX12 WARP), split multi-sample dispatches into
        // 1-sample command-buffer submissions so Windows WDDM 2s TDR never preempts the pass.
        if self.device_type == wgpu::DeviceType::Cpu && params.samples_per_dispatch > 1 {
            let total_spp = params.samples_per_dispatch;
            let mut total_rays = 0_u64;
            let t_all = Instant::now();
            let mut last_out: Option<RtRenderOutput> = None;
            for s in 0..total_spp {
                let is_last = s + 1 == total_spp;
                let sub_opt = RtRenderOptions {
                    params: RtRenderParams {
                        samples_per_dispatch: 1,
                        sample_offset: params.sample_offset + s,
                        reset_accum: params.reset_accum && s == 0,
                        readback_hdr: params.readback_hdr && is_last,
                        ..*params
                    },
                    output_aovs: options.output_aovs,
                    ..*options
                };
                let sub = self.render_single_dispatch(camera, env, &sub_opt, is_last)?;
                total_rays += sub.total_rays;
                last_out = Some(sub);
            }
            let mut out = last_out.expect("total_spp > 1");
            let elapsed_s = t_all.elapsed().as_secs_f64();
            out.total_rays = total_rays;
            out.wall_ms = elapsed_s * 1e3;
            out.mrays_per_sec = (total_rays as f64 / 1e6) / elapsed_s.max(1e-9);
            return Ok(out);
        }

        self.render_single_dispatch(camera, env, options, true)
    }

    fn render_single_dispatch(
        &mut self,
        camera: &RtCamera,
        env: &RtEnvironment,
        options: &RtRenderOptions,
        readback_aovs: bool,
    ) -> Result<RtRenderOutput, GpuError> {
        let params = &options.params;

        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;

        if state.tables_dirty {
            let atlas_ref = state.uploaded_scene.as_ref().map(|s| &s.atlas);
            state.packed_tables = pack_tables(
                &state.device,
                atlas_ref,
                &state.lut,
                state.hdri.as_ref(),
            );
            state.tables_dirty = false;
        }

        let scene = state
            .uploaded_scene
            .as_ref()
            .ok_or_else(|| GpuError::InvalidInput("no scene uploaded to GpuPathTracer".to_owned()))?;

        if scene.accel_stats.backend != self.active_rt_backend {
            return Err(GpuError::InvalidInput(
                "ray-tracing backend changed; call upload_scene before rendering".into(),
            ));
        }
        let px_count = (params.width as usize)
            .checked_mul(params.height as usize)
            .ok_or_else(|| GpuError::InvalidInput("framebuffer size overflow".to_owned()))?;
        let accum_slots = if options.output_aovs { 3 } else { 1 };
        let accum_bytes = (px_count * accum_slots * 16) as u64;
        let rgba8_bytes = (px_count * 4) as u64;

        let wg_x = params.width.div_ceil(8);
        let wg_y = params.height.div_ceil(8);
        let stats_bytes = u64::from(wg_x) * u64::from(wg_y) * 4;
        let need_alloc = state.targets.as_ref().is_none_or(|t| {
            t.width != params.width
                || t.height != params.height
                || (options.output_aovs && !t.aov_enabled)
        });
        if need_alloc {
            let alloc_slots = if options.output_aovs { 3 } else { 1 };
            let alloc_bytes = (px_count * alloc_slots * 16) as u64;
            let accum_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-accum-buffers"),
                size: alloc_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let rgba8_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-out-rgba8"),
                size: rgba8_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let rgba8_readback = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-rgba8-readback"),
                size: rgba8_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let hdr_readback = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-hdr-readback"),
                size: alloc_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            // Naga 24 SPIR-V diagnostics from spirv-val for the two ray counters:
            // VUID-StandaloneSpirv-MemorySemantics-10871 (atomicAdd):
            // "AtomicIAdd: Memory Semantics with at least one Vulkan-supported storage class
            // semantics bit set (UniformMemory, WorkgroupMemory, ImageMemory, or OutputMemory)
            // must use a non-relaxed memory order (Acquire, Release, or AcquireRelease)"
            // VUID-StandaloneSpirv-None-10684 (workgroup scratch):
            // "Invalid explicit layout decorations on type for operand '78[%78]', the Workgroup
            // storage class has a explicit layout from the ArrayStride decoration."
            let stats_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-ray-stats"),
                // One group total and 63 scratch counters per 8x8 workgroup.
                size: stats_bytes * 64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let stats_readback = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-ray-stats-readback"),
                size: stats_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            state.targets = Some(FrameTargets {
                stats_buf,
                stats_readback,
                width: params.width,
                height: params.height,
                aov_enabled: options.output_aovs,
                accum_buf,
                rgba8_buf,
                rgba8_readback,
                hdr_readback,
            });
        }
        let targets = state.targets.as_ref().expect("targets initialized");

        let use_hw = self.active_rt_backend == RayTracingBackend::HardwareRayQuery;

        let uniforms = build_uniforms(camera, env, options, scene, &state.lut, &state.packed_tables, use_hw);
        state
            .queue
            .write_buffer(&state.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));

        let (pipeline, bg) = if use_hw {
            let hardware = state
                .hardware
                .as_ref()
                .expect("hardware pipeline built at upload");
            let tlas_pkg = scene
                .tlas_pkg
                .as_ref()
                .expect("hardware TLAS built at upload");
            let bg = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rt-hw-bg"),
                layout: &hardware.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: state.uniforms_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: tlas_pkg.as_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: scene.tris_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: scene.mats_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: scene.lights_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: state.packed_tables.buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: targets.accum_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: targets.rgba8_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: targets.stats_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: scene.instances_buf.as_entire_binding(),
                    },
                ],
            });
            (&hardware.pipeline, bg)
        } else {
            let bvh_buf = scene.bvh_buf.as_ref().ok_or_else(|| {
                GpuError::InvalidInput(
                    "ComputeBvh buffer not built; call upload_scene after set_rt_backend(ComputeBvh)"
                        .to_owned(),
                )
            })?;
            let bg = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rt-bvh-bg"),
                layout: &state.bvh_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: state.uniforms_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: bvh_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: scene.tris_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: scene.mats_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: scene.lights_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: state.packed_tables.buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: targets.accum_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: targets.rgba8_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: targets.stats_buf.as_entire_binding(),
                    },
                ],
            });
            (&state.bvh_pipeline, bg)
        };

        let want_aovs_now = options.output_aovs && readback_aovs;
        let need_accum_readback = params.readback_hdr || want_aovs_now;

        let t0 = Instant::now();
        let mut encoder = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rt-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rt-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        if !use_hw && options.readback_display {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rt-tonemap-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&state.tonemap_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        if options.readback_display {
            encoder.copy_buffer_to_buffer(&targets.rgba8_buf, 0, &targets.rgba8_readback, 0, rgba8_bytes);
        }
        encoder.copy_buffer_to_buffer(&targets.stats_buf, 0, &targets.stats_readback, 0, stats_bytes);
        if need_accum_readback {
            encoder.copy_buffer_to_buffer(&targets.accum_buf, 0, &targets.hdr_readback, 0, accum_bytes);
        }
        let _warp_guard = if self.device_type == wgpu::DeviceType::Cpu {
            Some(crate::WARP_EXEC_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
        } else {
            None
        };
        state.queue.submit(Some(encoder.finish()));

        let display_rgba8 = if options.readback_display {
            map_read(&state.device, &targets.rgba8_readback, rgba8_bytes as usize)?
        } else {
            Vec::new()
        };
        let stats_raw = map_read(&state.device, &targets.stats_readback, stats_bytes as usize)?;
        let total_rays = stats_raw.as_chunks::<4>().0.iter()
            .map(|&bytes| u64::from(u32::from_le_bytes(bytes)))
            .sum::<u64>();
        let elapsed_s = t0.elapsed().as_secs_f64();
        let wall_ms = elapsed_s * 1e3;
        let mrays_per_sec = (total_rays as f64 / 1e6) / elapsed_s.max(1e-9);

        let eff_exposure = params.exposure_scale * options.exposure_ev.exp2();
        let wb = white_balance_rgb(options.white_balance_temp_k, options.white_balance_tint);

        let (total_samples, hdr_rgba32f, albedo_aov, normal_aov, depth_aov) =
            if need_accum_readback {
                let raw = map_read(&state.device, &targets.hdr_readback, accum_bytes as usize)?;
                let slice: &[[f32; 4]] = cast_slice(&raw);
                let total_s = slice[..px_count]
                    .first()
                    .map_or(params.samples_per_dispatch, |v| v[3].round() as u32);
                let hdr = if params.readback_hdr {
                    Some(
                        slice[..px_count]
                            .iter()
                            .map(|v| {
                                let inv = 1.0 / v[3].max(1.0);
                                [
                                    v[0] * inv * eff_exposure * wb[0],
                                    v[1] * inv * eff_exposure * wb[1],
                                    v[2] * inv * eff_exposure * wb[2],
                                    1.0,
                                ]
                            })
                            .collect(),
                    )
                } else {
                    None
                };

                let (alb, norm, depth) = if want_aovs_now {
                    let alb_slice = &slice[px_count..2 * px_count];
                    let nd_slice = &slice[2 * px_count..3 * px_count];
                    let mut a_out = Vec::with_capacity(px_count);
                    let mut n_out = Vec::with_capacity(px_count);
                    let mut d_out = Vec::with_capacity(px_count);
                    for i in 0..px_count {
                        let ts = slice[i][3].max(1.0);
                        let inv_s = 1.0 / ts;
                        a_out.push([
                            alb_slice[i][0] * inv_s,
                            alb_slice[i][1] * inv_s,
                            alb_slice[i][2] * inv_s,
                            1.0,
                        ]);
                        let hits = alb_slice[i][3];
                        if hits > 0.5 {
                            let n = normalize3([nd_slice[i][0], nd_slice[i][1], nd_slice[i][2]]);
                            n_out.push([n[0], n[1], n[2], (hits * inv_s).clamp(0.0, 1.0)]);
                            d_out.push(nd_slice[i][3] / hits);
                        } else {
                            n_out.push([0.0, 0.0, 0.0, 0.0]);
                            d_out.push(0.0);
                        }
                    }
                    (Some(a_out), Some(n_out), Some(d_out))
                } else {
                    (None, None, None)
                };

                (total_s, hdr, alb, norm, depth)
            } else {
                (
                    if params.reset_accum {
                        params.samples_per_dispatch
                    } else {
                        params.sample_offset + params.samples_per_dispatch
                    },
                    None,
                    None,
                    None,
                    None,
                )
            };

        Ok(RtRenderOutput {
            width: params.width,
            height: params.height,
            total_samples,
            total_rays,
            wall_ms,
            mrays_per_sec,
            display_rgba8,
            hdr_rgba32f,
            albedo_aov,
            normal_aov,
            depth_aov,
            active_backend: if use_hw {
                RayTracingBackend::HardwareRayQuery
            } else {
                RayTracingBackend::ComputeBvh
            },
        })
    }
}

fn disabled_lut_meta() -> LutMeta {
    LutMeta {
        entries: vec![[0.0, 0.0, 0.0, 1.0]],
        size: 1,
        mode: 0,
        is_display_srgb: 0,
        epsilon: 1e-3,
        max_linear: 1.0,
        domain_min: [0.0; 4],
        domain_max: [1.0; 4],
    }
}

fn pack_tables(
    device: &wgpu::Device,
    atlas: Option<&GpuTextureAtlas>,
    lut: &LutMeta,
    hdri: Option<&GpuHdriEnvMap>,
) -> PackedTables {
    let mut table: Vec<[f32; 4]> = Vec::new();
    let lut_vec4_off = table.len() as u32;
    table.extend_from_slice(&lut.entries);

    let mut metas = atlas.map_or_else(Vec::new, |a| a.metas.clone());
    let mut texels = atlas.map_or_else(Vec::new, |a| a.texels.clone());
    let mut hdri_tex_id = INVALID_ID;
    let mut hdri_w = 1_u32;
    let mut hdri_h = 1_u32;
    let mut hdri_total_weight = 0.0_f32;

    if let Some(h) = hdri {
        hdri_tex_id = metas.len() as u32;
        hdri_w = h.width;
        hdri_h = h.height;
        hdri_total_weight = h.total_weight;
        let mut mip_offsets = [0_u32; 16];
        mip_offsets[0] = texels.len() as u32;
        texels.extend_from_slice(&h.pixels);
        metas.push(crate::rt_types::GpuTextureMeta {
            width: h.width,
            height: h.height,
            mip_count: 1,
            filter: GpuTextureFilter::Bilinear as u32,
            address_u: GpuAddressMode::Repeat as u32,
            address_v: GpuAddressMode::Clamp as u32,
            flags: 0,
            _pad: 0,
            mip_offsets,
        });
    }

    let tex_count = metas.len() as u32;
    let tex_meta_vec4_off = table.len() as u32;
    for m in &metas {
        table.extend_from_slice(&m.to_vec4s());
    }

    let texel_vec4_off = table.len() as u32;
    table.extend_from_slice(&texels);

    let hdri_marginal_vec4_off = table.len() as u32;
    if let Some(h) = hdri {
        push_f32_packed_vec4(&mut table, &h.marginal_cdf);
    }
    let hdri_cond_vec4_off = table.len() as u32;
    if let Some(h) = hdri {
        push_f32_packed_vec4(&mut table, &h.conditional_cdf);
    }
    if table.is_empty() {
        table.push([0.0; 4]);
    }

    let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("rt-atlas-and-tables"),
        contents: cast_slice(&table),
        usage: wgpu::BufferUsages::STORAGE,
    });

    PackedTables {
        buf,
        tex_count,
        tex_meta_vec4_off,
        texel_vec4_off,
        lut_vec4_off,
        hdri_tex_id,
        hdri_w,
        hdri_h,
        hdri_marginal_vec4_off,
        hdri_cond_vec4_off,
        hdri_total_weight,
    }
}

fn push_f32_packed_vec4(dst: &mut Vec<[f32; 4]>, src: &[f32]) {
    for chunk in src.chunks(4) {
        let mut v = [0.0_f32; 4];
        for (i, &val) in chunk.iter().enumerate() {
            v[i] = val;
        }
        dst.push(v);
    }
}

/// Vulkan SYNC-HAZARD-READ-AFTER-WRITE on wgpu-core 24.0.5's instances_buffer:
/// vkCmdCopyBuffer writes it, then vkCmdBuildAccelerationStructuresKHR reads it.
/// wgpu-hal 24.0.4 permits AS_READ | AS_WRITE but misses SHADER_READ at
/// ACCELERATION_STRUCTURE_BUILD. The safe API encodes both commands together.
/// Upload the HAL records separately and wait before the build. Remove after
/// the wgpu upgrade fixes the barrier.
fn build_tlas(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pkg: &mut wgpu::TlasPackage,
    blases: &[wgpu::Blas],
    instances: &[RtInstance],
) -> Result<(), GpuError> {
    if instances.is_empty() || instances.len() != pkg.get().len() || instances.len() > 1 << 24 {
        return Err(GpuError::InvalidInput("invalid TLAS instance count".into()));
    }
    for (idx, inst) in instances.iter().enumerate() {
        let blas = blases
            .get(inst.prototype_id as usize)
            .ok_or_else(|| GpuError::InvalidInput("invalid TLAS prototype".into()))?;
        let m = inst.transform.map(f64::from);
        let det = m[0] * (m[5] * m[10] - m[6] * m[9]) - m[1] * (m[4] * m[10] - m[6] * m[8])
            + m[2] * (m[4] * m[9] - m[5] * m[8]);
        if det == 0.0 || !m.iter().all(|v| v.is_finite()) {
            return Err(GpuError::InvalidInput(format!(
                "invalid TLAS transform {idx}"
            )));
        }
        pkg[idx] = Some(wgpu::TlasInstance::new(
            blas,
            inst.transform,
            idx as u32,
            0xff,
        ));
    }
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rt-hw-tlas-enc"),
    });
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "android"))]
    {
        use wgpu::hal::Device as _;
        // SAFETY: the callback only serializes descriptors, never retaining or destroying the device.
        let records = unsafe {
            device.as_hal::<wgpu::hal::api::Vulkan, _, _>(|vk| {
                let Some(vk) = vk else { return Ok(None) };
                let mut bytes = Vec::with_capacity(64 * instances.len());
                for (idx, inst) in instances.iter().enumerate() {
                    let blas_address =
                        blases[inst.prototype_id as usize].handle().ok_or_else(|| {
                            GpuError::InvalidInput("missing Vulkan BLAS address".into())
                        })?;
                    bytes.extend(vk.tlas_instance_to_bytes(wgpu::hal::TlasInstance {
                        transform: inst.transform,
                        custom_index: idx as u32,
                        mask: 0xff,
                        blas_address,
                    }));
                }
                Ok::<_, GpuError>(Some(bytes))
            })
        }?;
        if let Some(bytes) = records {
            let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-tlas-input"),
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
            // SAFETY: the Vulkan HAL encoded exactly one valid record per slot.
            // Both callers wait for BLAS construction. UploadedRtScene retains
            // the BLASes unchanged for every use, including through TLAS updates.
            unsafe {
                encoder.build_acceleration_structures_unsafe_tlas([], [&entry]);
            }
            queue.submit([encoder.finish()]);
            device.poll(wgpu::Maintain::Wait);
            return Ok(());
        }
    }
    encoder.build_acceleration_structures([], [&*pkg]);
    queue.submit([encoder.finish()]);
    device.poll(wgpu::Maintain::Wait);
    Ok(())
}

fn create_blas_buffers(
    device: &wgpu::Device,
    tris: &[GpuRtTriangle],
    idx: usize,
) -> (wgpu::Buffer, wgpu::Buffer, wgpu::BlasTriangleGeometrySizeDescriptor) {
    crate::ray_query::create_mapped_blas_buffers(device, tris, &format!("rt-hw-blas-{idx}"))
}

fn build_uniforms(
    cam: &RtCamera,
    env: &RtEnvironment,
    options: &RtRenderOptions,
    scene: &UploadedRtScene,
    lut: &LutMeta,
    tables: &PackedTables,
    use_hw: bool,
) -> RtUniforms {
    let params = &options.params;
    let aspect = (params.width as f32) / (params.height as f32);
    let sun_dir = normalize3(env.sun_dir);
    let sun_cos = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
    let eff_exposure = params.exposure_scale * options.exposure_ev.exp2();
    let wb = white_balance_rgb(options.white_balance_temp_k, options.white_balance_tint);
    let hdri_active = env.hdri_enabled && tables.hdri_tex_id != INVALID_ID && env.hdri_intensity > 0.0;

    RtUniforms {
        cam_origin: [cam.origin[0], cam.origin[1], cam.origin[2], cam.fov_y_rad],
        cam_forward: [
            cam.forward[0],
            cam.forward[1],
            cam.forward[2],
            cam.aperture_radius,
        ],
        cam_right: [cam.right[0], cam.right[1], cam.right[2], cam.focus_distance],
        cam_up: [cam.up[0], cam.up[1], cam.up[2], aspect],
        env_zenith: [
            env.zenith[0],
            env.zenith[1],
            env.zenith[2],
            if env.enabled { 1.0 } else { 0.0 },
        ],
        env_horizon: [env.horizon[0], env.horizon[1], env.horizon[2], sun_cos],
        env_sun_dir: [
            sun_dir[0],
            sun_dir[1],
            sun_dir[2],
            if env.sun_enabled { 1.0 } else { 0.0 },
        ],
        env_sun_radiance: [
            env.sun_radiance[0],
            env.sun_radiance[1],
            env.sun_radiance[2],
            eff_exposure,
        ],
        wb_params: [wb[0], wb[1], wb[2], env.hdri_rotation_rad],
        hdri_fparams: [
            if hdri_active { env.hdri_intensity } else { 0.0 },
            tables.hdri_total_weight,
            0.0,
            0.0,
        ],
        img_params: [
            params.width,
            params.height,
            params.samples_per_dispatch,
            params.max_bounces,
        ],
        rng_params: [
            params.base_seed,
            params.sample_offset,
            u32::from(params.reset_accum),
            params.tone_map as u32,
        ],
        scene_counts: [
            if use_hw { scene.instance_count } else { scene.node_count },
            scene.tri_count,
            scene.mat_count,
            scene.light_count,
        ],
        lut_params: [
            lut.size,
            lut.mode,
            lut.is_display_srgb,
            u32::from(options.output_aovs),
        ],
        lut_shaper: [lut.epsilon, lut.max_linear, 0.0, 0.0],
        lut_domain_min: lut.domain_min,
        lut_domain_max: lut.domain_max,
        atlas_offsets: [
            tables.tex_count,
            tables.tex_meta_vec4_off,
            tables.texel_vec4_off,
            tables.lut_vec4_off,
        ],
        hdri_params: [
            if hdri_active { tables.hdri_tex_id } else { INVALID_ID },
            tables.hdri_w,
            tables.hdri_h,
            tables.hdri_marginal_vec4_off,
        ],
        hdri_params2: [tables.hdri_cond_vec4_off, 0, 0, 0],
    }
}

/// Builds a canonical Cornell-box + PBR test scene with diffuse walls, emissive ceiling light,
/// brushed metal sphere, and glass dielectric sphere.
#[must_use]
pub fn cornell_pbr_test_scene() -> (RtScene, RtCamera, RtEnvironment) {
    let mut scene = RtScene::new();
    let white = scene.add_material(GpuRtMaterial::diffuse([0.73, 0.73, 0.73]));
    let red = scene.add_material(GpuRtMaterial::diffuse([0.65, 0.08, 0.08]));
    let green = scene.add_material(GpuRtMaterial::diffuse([0.12, 0.55, 0.14]));
    let gold_metal =
        scene.add_material(GpuRtMaterial::metallic_roughness([0.95, 0.76, 0.34], 1.0, 0.16));
    let glass = scene.add_material(GpuRtMaterial::dielectric([0.97, 0.99, 1.0], 1.5));
    let light = scene.add_material(GpuRtMaterial::emissive([16.0, 14.5, 12.0]));

    scene.add_quad([-1.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 0.0, -1.0], [-1.0, 0.0, -1.0], white);
    scene.add_quad([-1.0, 2.0, -1.0], [1.0, 2.0, -1.0], [1.0, 2.0, 1.0], [-1.0, 2.0, 1.0], white);
    scene.add_quad([-1.0, 0.0, -1.0], [1.0, 0.0, -1.0], [1.0, 2.0, -1.0], [-1.0, 2.0, -1.0], white);
    scene.add_quad([-1.0, 0.0, 1.0], [-1.0, 0.0, -1.0], [-1.0, 2.0, -1.0], [-1.0, 2.0, 1.0], red);
    scene.add_quad([1.0, 0.0, -1.0], [1.0, 0.0, 1.0], [1.0, 2.0, 1.0], [1.0, 2.0, -1.0], green);
    scene.add_quad([-0.35, 1.99, -0.35], [0.35, 1.99, -0.35], [0.35, 1.99, 0.35], [-0.35, 1.99, 0.35], light);

    scene.add_box([-0.68, 0.0, -0.58], [-0.12, 0.55, -0.02], white);
    scene.add_uv_sphere([-0.40, 0.90, -0.30], 0.35, 16, 24, gold_metal);
    scene.add_uv_sphere([0.42, 0.36, 0.12], 0.36, 16, 24, glass);

    let cam = RtCamera::look_at(
        [0.0, 1.0, 2.85],
        [0.0, 0.95, 0.0],
        [0.0, 1.0, 0.0],
        42.0_f32.to_radians(),
        0.0,
        2.85,
    );
    let env = RtEnvironment::default();
    (scene, cam, env)
}

// ============================================================================
// Deterministic CPU Reference Path-Tracer (exact mirror of WGSL shaders)
// ============================================================================

#[inline]
fn pcg_next_cpu(state: &mut u32) -> u32 {
    let old = *state;
    *state = old.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((old >> ((old >> 28) + 4)) ^ old).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn pcg_hash_cpu(v: u32) -> u32 {
    let mut s = v;
    pcg_next_cpu(&mut s)
}

#[inline]
fn rand_f32_cpu(state: &mut u32) -> f32 {
    (pcg_next_cpu(state) as f32) * (1.0 / 4_294_967_296.0)
}

#[inline]
fn init_rng_cpu(px: u32, py: u32, sample_idx: u32, base_seed: u32) -> u32 {
    // Mix dimensions in order. XOR of independent hashes aliases (row, sample) and
    // (sample, row), and repeats entire paths when the seed equals the sample index.
    let sequence = pcg_hash_cpu(sample_idx ^ pcg_hash_cpu(base_seed));
    let s = pcg_hash_cpu(px ^ pcg_hash_cpu(py ^ sequence));
    if s == 0 { 1 } else { s }
}

#[derive(Clone, Copy)]
struct CpuHit {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: usize,
}

fn safe_inv_dir_cpu(d: [f32; 3]) -> [f32; 3] {
    [
        1.0 / if d[0].abs() < 1e-9 { 1e-9 } else { d[0] },
        1.0 / if d[1].abs() < 1e-9 { 1e-9 } else { d[1] },
        1.0 / if d[2].abs() < 1e-9 { 1e-9 } else { d[2] },
    ]
}

fn intersect_aabb_cpu(orig: [f32; 3], inv_dir: [f32; 3], bmin: [f32; 3], bmax: [f32; 3], t_max: f32) -> f32 {
    let mut t_enter = 0.0_f32;
    let mut t_exit = t_max;
    for c in 0..3 {
        let t0 = (bmin[c] - orig[c]) * inv_dir[c];
        let t1 = (bmax[c] - orig[c]) * inv_dir[c];
        t_enter = t_enter.max(t0.min(t1));
        t_exit = t_exit.min(t0.max(t1));
    }
    if t_enter <= t_exit { t_enter } else { -1.0 }
}

fn intersect_tri_cpu(
    tris: &[GpuRtTriangle],
    orig: [f32; 3],
    dir: [f32; 3],
    t_max: f32,
    tri_idx: usize,
    best: &mut CpuHit,
) {
    let tri = &tris[tri_idx];
    let pvec = cross3(dir, tri.e2);
    let det = dot3(tri.e1, pvec);
    if det.abs() < 1e-8 {
        return;
    }
    let inv_det = 1.0 / det;
    let tvec = sub3(orig, tri.p0);
    let u = dot3(tvec, pvec) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return;
    }
    let qvec = cross3(tvec, tri.e1);
    let v = dot3(dir, qvec) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return;
    }
    let t = dot3(tri.e2, qvec) * inv_det;
    if t > 1e-5 && t < t_max {
        best.hit = true;
        best.t = t;
        best.u = u;
        best.v = v;
        best.tri_idx = tri_idx;
    }
}

fn tex_lod_cpu(atlas: &GpuTextureAtlas, tex_id: u32, cone_radius: f32, n_dot_v: f32) -> f32 {
    if let Some(desc) = atlas.desc(tex_id) {
        let dim = desc.width.max(desc.height) as f32;
        (cone_radius * dim / n_dot_v.abs().max(0.15)).max(1.0).log2().max(0.0)
    } else {
        0.0
    }
}

fn hit_is_opaque_cpu(
    scene: &RtScene,
    tri_idx: usize,
    u: f32,
    v: f32,
    cone_radius: f32,
    rng: &mut u32,
) -> bool {
    let tri = &scene.triangles[tri_idx];
    let mat = &scene.materials[tri.material_id as usize];
    if mat.opacity_tex == INVALID_ID && mat.opacity >= 0.999 {
        return true;
    }
    let w = 1.0 - u - v;
    let uv = [
        (tri.uv0[0] * w + tri.uv1[0] * u + tri.uv2[0] * v) * mat.uv_scale[0] + mat.uv_offset[0],
        (tri.uv0[1] * w + tri.uv1[1] * u + tri.uv2[1] * v) * mat.uv_scale[1] + mat.uv_offset[1],
    ];
    let mut alpha = mat.opacity;
    if mat.opacity_tex != INVALID_ID {
        let lod = tex_lod_cpu(&scene.texture_atlas, mat.opacity_tex, cone_radius, 1.0);
        let s = scene.texture_atlas.sample_rgba(mat.opacity_tex, uv, lod);
        let use_w = (mat.flags & MAT_FLAG_OPACITY_FROM_ALPHA) != 0 || mat.opacity_tex == mat.albedo_tex;
        alpha *= if use_w { s[3] } else { s[0] };
    }
    if (mat.flags & MAT_FLAG_ALPHA_STOCHASTIC) != 0 {
        return rand_f32_cpu(rng) <= alpha;
    }
    if mat.alpha_cutoff > 0.0 {
        return alpha >= mat.alpha_cutoff;
    }
    alpha >= 0.999 || rand_f32_cpu(rng) <= alpha
}

fn trace_closest_raw_cpu(scene: &RtScene, orig: [f32; 3], dir: [f32; 3], rays: &mut u64) -> CpuHit {
    *rays += 1;
    let mut best = CpuHit {
        hit: false,
        t: T_MAX_INF,
        u: 0.0,
        v: 0.0,
        tri_idx: 0,
    };
    if scene.bvh_nodes.is_empty() {
        return best;
    }
    let inv_dir = safe_inv_dir_cpu(dir);
    if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[0].aabb_min, scene.bvh_nodes[0].aabb_max, best.t) < 0.0 {
        return best;
    }
    let mut stack = [0_usize; 64];
    let mut sp = 1_usize;
    while sp > 0 {
        sp -= 1;
        let idx = stack[sp];
        let node = &scene.bvh_nodes[idx];
        if node.tri_count > 0 {
            let first = node.right_or_first as usize;
            for i in 0..(node.tri_count as usize) {
                intersect_tri_cpu(&scene.triangles, orig, dir, best.t, first + i, &mut best);
            }
        } else {
            let l = idx + 1;
            let r = node.right_or_first as usize;
            let tl = intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[l].aabb_min, scene.bvh_nodes[l].aabb_max, best.t);
            let tr = intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[r].aabb_min, scene.bvh_nodes[r].aabb_max, best.t);
            if tl >= 0.0 && tr >= 0.0 {
                if tl <= tr {
                    if sp < 64 { stack[sp] = r; sp += 1; }
                    if sp < 64 { stack[sp] = l; sp += 1; }
                } else {
                    if sp < 64 { stack[sp] = l; sp += 1; }
                    if sp < 64 { stack[sp] = r; sp += 1; }
                }
            } else if tl >= 0.0 {
                if sp < 64 { stack[sp] = l; sp += 1; }
            } else if tr >= 0.0 && sp < 64 {
                stack[sp] = r;
                sp += 1;
            }
        }
    }
    best
}

fn trace_closest_cpu(
    scene: &RtScene,
    orig: [f32; 3],
    dir: [f32; 3],
    cone_radius: f32,
    rng: &mut u32,
    rays: &mut u64,
) -> CpuHit {
    let mut cur_orig = orig;
    for _ in 0..16 {
        let mut h = trace_closest_raw_cpu(scene, cur_orig, dir, rays);
        if !h.hit {
            return h;
        }
        if hit_is_opaque_cpu(scene, h.tri_idx, h.u, h.v, cone_radius, rng) {
            let world_hit = add3(cur_orig, mul3_s(dir, h.t));
            h.t = len3(sub3(world_hit, orig));
            return h;
        }
        cur_orig = add3(cur_orig, mul3_s(dir, h.t + EPS_HIT));
    }
    CpuHit {
        hit: false,
        t: T_MAX_INF,
        u: 0.0,
        v: 0.0,
        tri_idx: 0,
    }
}

fn trace_occluded_raw_cpu(scene: &RtScene, orig: [f32; 3], dir: [f32; 3], t_max: f32, rays: &mut u64) -> CpuHit {
    *rays += 1;
    let mut best = CpuHit { hit: false, t: t_max, u: 0.0, v: 0.0, tri_idx: 0 };
    if scene.bvh_nodes.is_empty() {
        return best;
    }
    let inv_dir = safe_inv_dir_cpu(dir);
    if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[0].aabb_min, scene.bvh_nodes[0].aabb_max, t_max) < 0.0 {
        return best;
    }
    let mut stack = [0_usize; 64];
    let mut sp = 1_usize;
    while sp > 0 {
        sp -= 1;
        let idx = stack[sp];
        let node = &scene.bvh_nodes[idx];
        if node.tri_count > 0 {
            let first = node.right_or_first as usize;
            for i in 0..(node.tri_count as usize) {
                intersect_tri_cpu(&scene.triangles, orig, dir, best.t, first + i, &mut best);
                if best.hit {
                    let mat = &scene.materials[scene.triangles[best.tri_idx].material_id as usize];
                    if mat.material_type != MAT_DIELECTRIC
                        && mat.opacity_tex == INVALID_ID
                        && mat.opacity >= 0.999
                    {
                        return best;
                    }
                }
            }
        } else {
            let l = idx + 1;
            let r = node.right_or_first as usize;
            if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[l].aabb_min, scene.bvh_nodes[l].aabb_max, best.t) >= 0.0 && sp < 64 {
                stack[sp] = l;
                sp += 1;
            }
            if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[r].aabb_min, scene.bvh_nodes[r].aabb_max, best.t) >= 0.0 && sp < 64 {
                stack[sp] = r;
                sp += 1;
            }
        }
    }
    best
}

fn eval_dielectric_fresnel_cpu(cos_i_in: f32, eta: f32) -> f32 {
    let cos_i = cos_i_in.clamp(0.0, 1.0);
    let sin2_t = eta * eta * (1.0 - cos_i * cos_i).max(0.0);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
    let rs = (eta * cos_i - cos_t) / (eta * cos_i + cos_t).max(1e-6);
    let rp = (cos_i - eta * cos_t) / (cos_i + eta * cos_t).max(1e-6);
    (0.5 * (rs * rs + rp * rp)).clamp(0.0, 1.0)
}

fn dielectric_sigma_a_cpu(mat: &GpuRtMaterial) -> [f32; 3] {
    if (mat.flags & MAT_FLAG_EXPLICIT_ABSORPTION) != 0 {
        return [
            mat.subsurface_radius[0].max(0.0),
            mat.subsurface_radius[1].max(0.0),
            mat.subsurface_radius[2].max(0.0),
        ];
    }
    if (mat.flags & MAT_FLAG_THIN_WALLED) != 0 {
        return [0.0; 3];
    }
    [
        (-mat.base_color[0].clamp(1e-3, 1.0).ln() * 4.0).max(0.0),
        (-mat.base_color[1].clamp(1e-3, 1.0).ln() * 4.0).max(0.0),
        (-mat.base_color[2].clamp(1e-3, 1.0).ln() * 4.0).max(0.0),
    ]
}

fn sample_ggx_vndf_cpu(n: [f32; 3], wo: [f32; 3], alpha: f32, u1: f32, u2: f32) -> [f32; 3] {
    let onb = build_onb_cpu(n);
    let (t1, t2) = (onb[0], onb[1]);
    let ve = [dot3(wo, t1), dot3(wo, t2), dot3(wo, n).max(1e-4)];
    let vh = normalize3([alpha * ve[0], alpha * ve[1], ve[2]]);
    let lensq = vh[0] * vh[0] + vh[1] * vh[1];
    let vt1 = if lensq > 1e-10 {
        let inv = 1.0 / lensq.sqrt();
        [-vh[1] * inv, vh[0] * inv, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let vt2 = cross3(vh, vt1);
    let r = u1.clamp(0.0, 0.999_999).sqrt();
    let phi = 2.0 * PI * u2;
    let p1 = r * phi.cos();
    let mut p2 = r * phi.sin();
    let s = 0.5 * (1.0 + vh[2]);
    p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * p2;
    let pz = (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
    let nh = [
        p1 * vt1[0] + p2 * vt2[0] + pz * vh[0],
        p1 * vt1[1] + p2 * vt2[1] + pz * vh[1],
        p1 * vt1[2] + p2 * vt2[2] + pz * vh[2],
    ];
    let ne = normalize3([alpha * nh[0], alpha * nh[1], nh[2].max(0.0)]);
    normalize3(add3(mul3_s(t1, ne[0]), add3(mul3_s(t2, ne[1]), mul3_s(n, ne[2]))))
}

#[derive(Clone, Copy)]
struct CpuMedEntry {
    mat_id: u32,
    ior: f32,
    prio: u32,
    sigma: [f32; 3],
}

fn med_active_cpu(stack: &[CpuMedEntry], skip_mat: Option<u32>) -> (f32, u32, [f32; 3]) {
    let mut best_ior = 1.0_f32;
    let mut best_prio = 0_u32;
    let mut best_sig = [0.0_f32; 3];
    let mut found = false;
    for e in stack {
        if Some(e.mat_id) == skip_mat {
            continue;
        }
        if !found || e.prio >= best_prio {
            found = true;
            best_prio = e.prio;
            best_ior = e.ior;
            best_sig = e.sigma;
        }
    }
    (best_ior, best_prio, best_sig)
}

fn med_push_cpu(stack: &mut Vec<CpuMedEntry>, entry: CpuMedEntry) {
    if let Some(slot) = stack.iter_mut().find(|e| e.mat_id == entry.mat_id) {
        *slot = entry;
    } else if stack.len() < 4 {
        stack.push(entry);
    }
}

fn med_remove_cpu(stack: &mut Vec<CpuMedEntry>, mat_id: u32) {
    if let Some(pos) = stack.iter().position(|e| e.mat_id == mat_id) {
        stack.remove(pos);
    }
}

fn trace_shadow_transmittance_cpu(
    scene: &RtScene,
    orig: [f32; 3],
    dir: [f32; 3],
    t_max: f32,
    rng: &mut u32,
    rays: &mut u64,
) -> [f32; 3] {
    let mut cur_orig = orig;
    let mut rem_t = t_max;
    let mut tr = [1.0_f32; 3];
    let mut in_mat = INVALID_ID;
    let mut enter_t = 0.0_f32;
    let mut traveled = 0.0_f32;
    for _ in 0..16 {
        if rem_t <= EPS_HIT {
            return tr;
        }
        let h = trace_occluded_raw_cpu(scene, cur_orig, dir, rem_t, rays);
        if !h.hit {
            return tr;
        }
        let tri = &scene.triangles[h.tri_idx];
        let mid = tri.material_id;
        let mat = &scene.materials[mid as usize];
        traveled += h.t;
        if mat.material_type == MAT_DIELECTRIC {
            // Smooth solids bend the light path, already sampled by BSDF continuation.
            // Match the delta cutoff below. Keep the approximation for rough or mapped glass.
            if mat.flags & MAT_FLAG_THIN_WALLED == 0
                && (mat.ior - 1.0).abs() > 1e-6
                && mat.roughness_tex == INVALID_ID
                && mat.roughness <= 0.025
            {
                return [0.0; 3];
            }
            let gn = normalize3(cross3(tri.e1, tri.e2));
            let fs = eval_dielectric_fresnel_cpu(dot3(dir, gn).abs(), 1.0 / mat.ior.max(1.01));
            if (mat.flags & MAT_FLAG_THIN_WALLED) != 0 {
                tr = mul3_c(mul3_s(tr, 1.0 - fs), mat.base_color);
            } else if dot3(dir, gn) < 0.0 {
                tr = mul3_s(tr, 1.0 - fs);
                in_mat = mid;
                enter_t = traveled;
            } else {
                if in_mat == mid {
                    let seg_d = (traveled - enter_t).max(0.0);
                    let sig = dielectric_sigma_a_cpu(mat);
                    tr = mul3_c(
                        tr,
                        [
                            (-sig[0] * seg_d).exp(),
                            (-sig[1] * seg_d).exp(),
                            (-sig[2] * seg_d).exp(),
                        ],
                    );
                    in_mat = INVALID_ID;
                }
                tr = mul3_s(tr, 1.0 - fs);
            }
            if tr[0].max(tr[1]).max(tr[2]) < 1e-3 {
                return [0.0; 3];
            }
        } else if hit_is_opaque_cpu(scene, h.tri_idx, h.u, h.v, 0.02, rng) {
            return [0.0; 3];
        }
        let adv = h.t + EPS_HIT;
        cur_orig = add3(cur_orig, mul3_s(dir, adv));
        rem_t -= adv;
    }
    tr
}

#[allow(dead_code)]
fn trace_occluded_cpu(
    scene: &RtScene,
    orig: [f32; 3],
    dir: [f32; 3],
    t_max: f32,
    rng: &mut u32,
    rays: &mut u64,
) -> bool {
    let tr = trace_shadow_transmittance_cpu(scene, orig, dir, t_max, rng, rays);
    tr[0].max(tr[1]).max(tr[2]) <= 0.0
}

fn build_onb_cpu(n: [f32; 3]) -> [[f32; 3]; 3] {
    let up = if n[2].abs() < 0.999 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let t = normalize3(cross3(up, n));
    let b = cross3(n, t);
    [t, b, n]
}

fn mul_onb_cpu(onb: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    normalize3([
        onb[0][0] * v[0] + onb[1][0] * v[1] + onb[2][0] * v[2],
        onb[0][1] * v[0] + onb[1][1] * v[1] + onb[2][1] * v[2],
        onb[0][2] * v[0] + onb[1][2] * v[1] + onb[2][2] * v[2],
    ])
}

fn sample_concentric_disk_cpu(u1: f32, u2: f32) -> [f32; 2] {
    let sx = 2.0 * u1 - 1.0;
    let sy = 2.0 * u2 - 1.0;
    if sx == 0.0 && sy == 0.0 {
        return [0.0, 0.0];
    }
    let (r, theta) = if sx.abs() > sy.abs() {
        (sx, (PI * 0.25) * (sy / sx))
    } else {
        (sy, (PI * 0.5) - (PI * 0.25) * (sx / sy))
    };
    [r * theta.cos(), r * theta.sin()]
}

fn sample_cosine_hemisphere_cpu(n: [f32; 3], u1: f32, u2: f32) -> [f32; 3] {
    let d = sample_concentric_disk_cpu(u1, u2);
    let z = (1.0 - d[0] * d[0] - d[1] * d[1]).max(0.0).sqrt();
    mul_onb_cpu(build_onb_cpu(n), [d[0], d[1], z])
}

fn sample_ggx_half_cpu(n: [f32; 3], alpha: f32, u1: f32, u2: f32) -> [f32; 3] {
    let phi = 2.0 * PI * u1;
    let a2 = alpha * alpha;
    let cos_t = ((1.0 - u2) / (1.0 + (a2 - 1.0) * u2).max(1e-8)).max(0.0).sqrt();
    let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
    mul_onb_cpu(build_onb_cpu(n), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t])
}

fn power_heuristic_cpu(a: f32, b: f32) -> f32 {
    let a2 = a * a;
    let d = a2 + b * b;
    if d > 1e-12 { a2 / d } else { 0.0 }
}

fn fresnel_schlick_cpu(cos_t: f32, f0: [f32; 3]) -> [f32; 3] {
    let m = (1.0 - cos_t).clamp(0.0, 1.0);
    let m5 = m * m * m * m * m;
    [
        f0[0] + (1.0 - f0[0]) * m5,
        f0[1] + (1.0 - f0[1]) * m5,
        f0[2] + (1.0 - f0[2]) * m5,
    ]
}

fn ggx_d_cpu(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (PI * d * d).max(1e-8)
}

fn ggx_g1_cpu(n_dot_x: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let denom = n_dot_x + (a2 + (1.0 - a2) * n_dot_x * n_dot_x).max(1e-8).sqrt();
    (2.0 * n_dot_x) / denom.max(1e-8)
}

struct CpuSurfaceMat {
    base_color: [f32; 3],
    emission: [f32; 3],
    roughness: f32,
    metallic: f32,
    ior: f32,
    ao: f32,
    material_type: u32,
    subsurface_color: [f32; 3],
    subsurface_weight: f32,
    subsurface_radius: [f32; 3],
    anisotropy: f32,
    sheen_color: [f32; 3],
    sheen_roughness: f32,
    coat_weight: f32,
    coat_roughness: f32,
    specular_lobe_mix: f32,
    transmission: f32,
    hair_shift: f32,
    hair_azimuthal_roughness: f32,
    tangent: [f32; 3],
    bitangent: [f32; 3],
    is_iris: bool,
}

fn build_surface_mat_cpu(
    scene: &RtScene,
    tri: &GpuRtTriangle,
    mat: &GpuRtMaterial,
    u: f32,
    v: f32,
    cone_radius: f32,
    ray_dir: [f32; 3],
) -> (CpuSurfaceMat, [f32; 3]) {
    let w = 1.0 - u - v;
    let interp_n = normalize3(add3(
        mul3_s(tri.n0, w),
        add3(mul3_s(tri.n1, u), mul3_s(tri.n2, v)),
    ));
    let n_base = if dot3(interp_n, ray_dir) < 0.0 {
        interp_n
    } else {
        mul3_s(interp_n, -1.0)
    };
    let interp_t = add3(mul3_s(tri.t0, w), add3(mul3_s(tri.t1, u), mul3_s(tri.t2, v)));
    let mut t = sub3(interp_t, mul3_s(n_base, dot3(n_base, interp_t)));
    if dot3(t, t) < 1e-8 {
        let up = if n_base[2].abs() < 0.999 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
        t = normalize3(cross3(up, n_base));
    } else {
        t = normalize3(t);
    }
    let b = mul3_s(normalize3(cross3(n_base, t)), tri.tangent_sign);
    let uv = [
        (tri.uv0[0] * w + tri.uv1[0] * u + tri.uv2[0] * v) * mat.uv_scale[0] + mat.uv_offset[0],
        (tri.uv0[1] * w + tri.uv1[1] * u + tri.uv2[1] * v) * mat.uv_scale[1] + mat.uv_offset[1],
    ];
    let n_dot_v = dot3(n_base, ray_dir).abs();
    let atlas = &scene.texture_atlas;

    let mut n = n_base;
    if mat.normal_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.normal_tex, cone_radius, n_dot_v);
        let nm = atlas.sample_rgba(mat.normal_tex, uv, lod);
        let ts = normalize3([
            (nm[0] * 2.0 - 1.0) * mat.normal_strength,
            (nm[1] * 2.0 - 1.0) * mat.normal_strength,
            (nm[2] * 2.0 - 1.0).max(0.02),
        ]);
        n = normalize3(add3(
            mul3_s(t, ts[0]),
            add3(mul3_s(b, ts[1]), mul3_s(n_base, ts[2])),
        ));
    }
    if mat.height_tex != INVALID_ID && mat.bump_scale.abs() > 1e-6 {
        let desc = atlas.desc(mat.height_tex).copied().unwrap_or_default();
        let hw = desc.width.max(1) as f32;
        let hh = desc.height.max(1) as f32;
        let lod = tex_lod_cpu(atlas, mat.height_tex, cone_radius, n_dot_v);
        let h0 = atlas.sample_rgba(mat.height_tex, uv, lod)[0];
        let hu = atlas.sample_rgba(mat.height_tex, [uv[0] + 1.0 / hw, uv[1]], lod)[0];
        let hv = atlas.sample_rgba(mat.height_tex, [uv[0], uv[1] + 1.0 / hh], lod)[0];
        let du = (hu - h0) * mat.bump_scale * 8.0;
        let dv = (hv - h0) * mat.bump_scale * 8.0;
        n = normalize3(sub3(sub3(n, mul3_s(t, du)), mul3_s(b, dv)));
    }

    let mut t_o = sub3(t, mul3_s(n, dot3(n, t)));
    if dot3(t_o, t_o) < 1e-8 {
        let up = if n[2].abs() < 0.999 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
        t_o = normalize3(cross3(up, n));
    } else {
        t_o = normalize3(t_o);
    }
    let b_o = mul3_s(normalize3(cross3(n, t_o)), tri.tangent_sign);

    let mut base_color = mat.base_color;
    let mut is_iris = false;
    if mat.material_type == MAT_EYE {
        let dx = uv[0] - 0.5;
        let dy = uv[1] - 0.5;
        let r_outer = (dx * dx + dy * dy).sqrt();
        if r_outer < mat.eye_iris_radius {
            is_iris = true;
            let eta = 1.0 / mat.ior.max(1.01);
            let refr = refract3(ray_dir, n, eta);
            let uv_s = [
                uv[0] + dot3(refr, t_o) * mat.transmission,
                uv[1] + dot3(refr, b_o) * mat.transmission,
            ];
            let r_in = ((uv_s[0] - 0.5).powi(2) + (uv_s[1] - 0.5).powi(2)).sqrt();
            if r_in < mat.eye_pupil_radius {
                base_color = [0.015, 0.015, 0.018];
            } else if mat.albedo_tex != INVALID_ID {
                let lod = tex_lod_cpu(atlas, mat.albedo_tex, cone_radius, n_dot_v);
                let s = atlas.sample_rgba(mat.albedo_tex, uv_s, lod);
                base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
            }
            let edge0 = mat.eye_iris_radius * 0.85;
            let edge1 = mat.eye_iris_radius;
            let t_lim = ((r_outer - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
            let smooth = t_lim * t_lim * (3.0 - 2.0 * t_lim);
            base_color = mul3_s(base_color, 1.0 - 0.55 * smooth);
        } else if mat.albedo_tex != INVALID_ID {
            let lod = tex_lod_cpu(atlas, mat.albedo_tex, cone_radius, n_dot_v);
            let s = atlas.sample_rgba(mat.albedo_tex, uv, lod);
            base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
        }
    } else if mat.albedo_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.albedo_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.albedo_tex, uv, lod);
        base_color = mul3_c(base_color, [s[0], s[1], s[2]]);
    }

    let mut rough = mat.roughness;
    if mat.roughness_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.roughness_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.roughness_tex, uv, lod);
        rough *= if (mat.flags & MAT_FLAG_ORM_PACKED) != 0 { s[1] } else { s[0] };
    }
    let mut metallic = mat.metallic;
    if mat.metallic_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.metallic_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.metallic_tex, uv, lod);
        metallic *= if (mat.flags & MAT_FLAG_ORM_PACKED) != 0 { s[2] } else { s[0] };
    }
    let mut ao = 1.0;
    if mat.ao_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.ao_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.ao_tex, uv, lod)[0];
        ao = 1.0 + (s - 1.0) * mat.ao_strength.clamp(0.0, 1.0);
    }
    let mut emission = mat.emission;
    if mat.emissive_tex != INVALID_ID {
        let lod = tex_lod_cpu(atlas, mat.emissive_tex, cone_radius, n_dot_v);
        let s = atlas.sample_rgba(mat.emissive_tex, uv, lod);
        emission = mul3_c(emission, [s[0], s[1], s[2]]);
    }

    (
        CpuSurfaceMat {
            base_color,
            emission,
            roughness: rough,
            metallic,
            ior: mat.ior,
            ao,
            material_type: mat.material_type,
            subsurface_color: mat.subsurface_color,
            subsurface_weight: mat.subsurface_weight,
            subsurface_radius: mat.subsurface_radius,
            anisotropy: mat.anisotropy,
            sheen_color: mat.sheen_color,
            sheen_roughness: mat.sheen_roughness,
            coat_weight: mat.coat_weight,
            coat_roughness: mat.coat_roughness,
            specular_lobe_mix: mat.specular_lobe_mix,
            transmission: mat.transmission,
            hair_shift: mat.hair_shift,
            hair_azimuthal_roughness: mat.hair_azimuthal_roughness,
            tangent: t_o,
            bitangent: b_o,
            is_iris,
        },
        n,
    )
}

fn eval_brdf_pdf_cpu(sm: &CpuSurfaceMat, n: [f32; 3], wo: [f32; 3], wi: [f32; 3]) -> ([f32; 3], f32) {
    let n_dot_l = dot3(n, wi);
    let n_dot_v = dot3(n, wo);

    if sm.material_type == MAT_HAIR {
        let t_strand = sm.tangent;
        let sin_ti = dot3(wi, t_strand).clamp(-0.999, 0.999);
        let sin_to = dot3(wo, t_strand).clamp(-0.999, 0.999);
        let theta_i = sin_ti.asin();
        let theta_o = sin_to.asin();
        let theta_h = 0.5 * (theta_i + theta_o);
        let theta_d = 0.5 * (theta_o - theta_i);
        let cos_td = theta_d.cos().max(0.08);
        let wi_p = sub3(wi, mul3_s(t_strand, sin_ti));
        let wo_p = sub3(wo, mul3_s(t_strand, sin_to));
        let lwi = len3(wi_p);
        let lwo = len3(wo_p);
        let cos_phi = if lwi > 1e-5 && lwo > 1e-5 {
            dot3(mul3_s(wi_p, 1.0 / lwi), mul3_s(wo_p, 1.0 / lwo)).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let beta_r = sm.roughness.clamp(0.04, 0.65);
        let gauss = |x: f32, b: f32| {
            let bb = b.max(0.03);
            (-(x * x) / (2.0 * bb * bb)).exp() / ((2.0 * PI).sqrt() * bb)
        };
        let m_r = gauss(theta_h - sm.hair_shift, beta_r);
        let m_trt = gauss(theta_h + 1.5 * sm.hair_shift, beta_r * 2.0);
        let m_tt = gauss(theta_h + 0.5 * sm.hair_shift, beta_r * 0.55);
        let f_r = fresnel_schlick_cpu(cos_td, [0.046; 3])[0];
        let n_r = 0.25 * (0.5 + 0.5 * cos_phi).max(0.0).sqrt();
        let az_var = (2.0 * sm.hair_azimuthal_roughness * sm.hair_azimuthal_roughness).max(0.03);
        let n_trt = (-((cos_phi - 1.0).powi(2)) / az_var).exp() * 0.45 + 0.12;
        let n_tt = (-((cos_phi + 1.0).powi(2)) / az_var).exp() * 0.55;
        let r_lobe = [m_r * f_r * n_r; 3];
        let trt_lobe = mul3_s(mul3_c(sm.base_color, sm.base_color), m_trt * n_trt * (1.0 - f_r));
        let tt_lobe = mul3_s(sm.base_color, m_tt * n_tt * (1.0 - f_r));
        let multi = mul3_s(sm.base_color, 0.14 * INV_PI);
        let f_total = add3(mul3_s(add3(r_lobe, add3(trt_lobe, tt_lobe)), 1.0 / (cos_td * cos_td).max(0.12)), multi);
        let pdf = n_dot_l.abs().max(0.15) * (0.5 * INV_PI);
        return (mul3_s(f_total, sm.ao), pdf);
    }

    if sm.material_type == MAT_DIELECTRIC {
        let rough = sm.roughness.clamp(0.04, 1.0);
        if rough <= 0.08 {
            return ([0.0; 3], 0.0);
        }
        let alpha = rough * rough;
        let ior = sm.ior.max(1.01);
        let eta_r = 1.0 / ior;
        if n_dot_l > 0.0 && n_dot_v > 0.0 {
            let h = normalize3(add3(wo, wi));
            let n_dot_h = dot3(n, h).max(0.0);
            let v_dot_h = dot3(wo, h).max(0.0);
            let f_term = eval_dielectric_fresnel_cpu(v_dot_h, eta_r);
            let d_term = ggx_d_cpu(n_dot_h, alpha);
            let g_term = ggx_g1_cpu(n_dot_v, alpha) * ggx_g1_cpu(n_dot_l, alpha);
            let spec = (f_term * d_term * g_term) / (4.0 * n_dot_v * n_dot_l).max(1e-6);
            let pdf_spec = (f_term * d_term * ggx_g1_cpu(n_dot_v, alpha)) / (4.0 * n_dot_v).max(1e-6);
            return ([spec; 3], pdf_spec);
        } else if n_dot_l < 0.0 && n_dot_v > 0.0 {
            let eta_t = ior;
            let h_raw = mul3_s(add3(wo, mul3_s(wi, eta_t)), -1.0);
            let h_len2 = dot3(h_raw, h_raw);
            if h_len2 <= 1e-10 {
                return ([0.0; 3], 0.0);
            }
            let mut h = mul3_s(h_raw, 1.0 / h_len2.sqrt());
            if dot3(n, h) < 0.0 {
                h = mul3_s(h, -1.0);
            }
            let wo_dot_h = dot3(wo, h);
            let wi_dot_h = dot3(wi, h);
            if wo_dot_h <= 0.0 || wi_dot_h >= 0.0 {
                return ([0.0; 3], 0.0);
            }
            let n_dot_h = dot3(n, h).max(0.0);
            let f_term = eval_dielectric_fresnel_cpu(wo_dot_h, eta_r);
            let d_term = ggx_d_cpu(n_dot_h, alpha);
            let g_term = ggx_g1_cpu(n_dot_v, alpha) * ggx_g1_cpu(-n_dot_l, alpha);
            let denom = wo_dot_h + eta_t * wi_dot_h;
            let denom2 = (denom * denom).max(1e-8);
            let jac = (eta_t * eta_t * wi_dot_h.abs()) / denom2;
            let btdf = ((1.0 - f_term) * d_term * g_term * wo_dot_h * jac) / (n_dot_v * (-n_dot_l)).max(1e-6);
            let pdf_t = ((1.0 - f_term) * d_term * ggx_g1_cpu(n_dot_v, alpha) * wo_dot_h * jac) / n_dot_v.max(1e-6);
            return (mul3_s(sm.base_color, btdf), pdf_t);
        }
        return ([0.0; 3], 0.0);
    }

    if sm.material_type == MAT_CLOTH && n_dot_l < 0.0 && sm.transmission > 0.0 && n_dot_v > 0.0 {
        let back_cos = -n_dot_l;
        return (
            mul3_s(sm.base_color, sm.transmission * sm.ao * INV_PI),
            sm.transmission * back_cos * INV_PI,
        );
    }

    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return ([0.0; 3], 0.0);
    }
    if sm.material_type == MAT_DIFFUSE {
        return (mul3_s(sm.base_color, sm.ao * INV_PI), n_dot_l * INV_PI);
    }

    let h = normalize3(add3(wo, wi));
    let n_dot_h = dot3(n, h).max(0.0);
    let v_dot_h = dot3(wo, h).max(0.0);

    if sm.material_type == MAT_METALLIC_ROUGHNESS {
        let rough = sm.roughness.clamp(0.02, 1.0);
        let alpha = rough * rough;
        let metallic = sm.metallic.clamp(0.0, 1.0);
        let f0 = lerp3([0.04; 3], sm.base_color, metallic);
        let f_term = fresnel_schlick_cpu(v_dot_h, f0);
        let d_term = ggx_d_cpu(n_dot_h, alpha);
        let g_term = ggx_g1_cpu(n_dot_v, alpha) * ggx_g1_cpu(n_dot_l, alpha);
        let spec = mul3_s(f_term, d_term * g_term / (4.0 * n_dot_v * n_dot_l).max(1e-6));
        let kd = mul3_s(sub3([1.0; 3], f_term), 1.0 - metallic);
        let diff = mul3_s(mul3_c(kd, sm.base_color), sm.ao * INV_PI);
        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
        let pdf_spec = (d_term * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return (add3(diff, spec), p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }

    if sm.material_type == MAT_SKIN {
        let a1 = sm.roughness.clamp(0.04, 1.0);
        let alpha1 = a1 * a1;
        let a2 = sm.coat_roughness.clamp(0.15, 0.95);
        let alpha2 = a2 * a2;
        let d1 = ggx_d_cpu(n_dot_h, alpha1);
        let g1 = ggx_g1_cpu(n_dot_v, alpha1) * ggx_g1_cpu(n_dot_l, alpha1);
        let d2 = ggx_d_cpu(n_dot_h, alpha2);
        let g2 = ggx_g1_cpu(n_dot_v, alpha2) * ggx_g1_cpu(n_dot_l, alpha2);
        let f_spec = fresnel_schlick_cpu(v_dot_h, [0.028; 3]);
        let dg_mix = d1 * g1 + (d2 * g2 - d1 * g1) * sm.specular_lobe_mix;
        let spec = mul3_s(f_spec, dg_mix * (0.65 + sm.coat_weight) / (4.0 * n_dot_v * n_dot_l).max(1e-6));

        let wrap = ((n_dot_l + 0.35 * sm.subsurface_weight) / (1.0 + 0.35 * sm.subsurface_weight)).clamp(0.0, 1.0);
        let mut sss_col = [0.0_f32; 3];
        for c in 0..3 {
            let bd = sm.subsurface_radius[c].max(0.05);
            let prof = ((-3.0 * (1.0 - n_dot_l) / bd).exp() + (-(1.0 - n_dot_l) / bd).exp()) * 0.5;
            let blended = sm.base_color[c] * (0.5 + 0.5 * prof) + sm.subsurface_color[c] * (0.14 * wrap);
            sss_col[c] = sm.base_color[c] + (blended - sm.base_color[c]) * sm.subsurface_weight;
        }
        let diff = mul3_s(mul3_c(sub3([1.0; 3], f_spec), sss_col), sm.ao * INV_PI);
        let d_mix = d1 + (d2 - d1) * sm.specular_lobe_mix;
        let pdf_spec = (d_mix * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return (add3(diff, spec), 0.28 * pdf_spec + 0.72 * pdf_diff);
    }

    if sm.material_type == MAT_EYE {
        let eta = (sm.ior - 1.0) / (sm.ior + 1.0);
        let f_coat = mul3_s(fresnel_schlick_cpu(v_dot_h, [eta * eta; 3]), sm.coat_weight);
        let ac = sm.coat_roughness.clamp(0.01, 0.25);
        let alpha_c = ac * ac;
        let dc = ggx_d_cpu(n_dot_h, alpha_c);
        let gc = ggx_g1_cpu(n_dot_v, alpha_c) * ggx_g1_cpu(n_dot_l, alpha_c);
        let spec = mul3_s(f_coat, (dc * gc) / (4.0 * n_dot_v * n_dot_l).max(1e-6));
        let mut body = sm.base_color;
        if !sm.is_iris {
            let wrap = ((n_dot_l + 0.25 * sm.subsurface_weight) / (1.0 + 0.25 * sm.subsurface_weight)).clamp(0.0, 1.0);
            body = lerp3(body, add3(body, mul3_s(sm.subsurface_color, 0.08 * wrap)), sm.subsurface_weight);
        }
        let diff = mul3_s(mul3_c(sub3([1.0; 3], f_coat), body), sm.ao * INV_PI);
        let pdf_spec = (dc * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        return (add3(diff, spec), 0.45 * pdf_spec + 0.55 * n_dot_l * INV_PI);
    }

    if sm.material_type == MAT_CLOTH {
        let rough = sm.roughness.clamp(0.04, 1.0);
        let alpha = rough * rough;
        let aniso = sm.anisotropy.clamp(-0.9, 0.9);
        let ax = (alpha * (1.0 + aniso)).max(0.01);
        let ay = (alpha * (1.0 - aniso)).max(0.01);
        let ht = dot3(h, sm.tangent) / ax;
        let hb = dot3(h, sm.bitangent) / ay;
        let da_denom = ht * ht + hb * hb + n_dot_h * n_dot_h;
        let d_aniso = 1.0 / (PI * ax * ay * da_denom * da_denom).max(1e-6);
        let g_aniso = ggx_g1_cpu(n_dot_v, alpha) * ggx_g1_cpu(n_dot_l, alpha);
        let f_spec = fresnel_schlick_cpu(v_dot_h, [0.04; 3]);
        let spec = mul3_s(f_spec, (d_aniso * g_aniso) / (4.0 * n_dot_v * n_dot_l).max(1e-6));
        let inv_r = 1.0 / sm.sheen_roughness.clamp(0.05, 1.0);
        let sin_th = (1.0 - n_dot_h * n_dot_h).max(0.0).sqrt();
        let charlie_d = (2.0 + inv_r) * sin_th.max(1e-4).powf(inv_r) / (2.0 * PI);
        let charlie_v = 1.0 / (4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v)).max(1e-4);
        let sheen = mul3_s(sm.sheen_color, charlie_d * charlie_v);
        let diff = mul3_s(
            mul3_c(sub3([1.0; 3], f_spec), sm.base_color),
            (1.0 - sm.transmission.clamp(0.0, 0.95)) * sm.ao * INV_PI,
        );
        let pdf_spec = (ggx_d_cpu(n_dot_h, alpha) * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = (1.0 - sm.transmission) * n_dot_l * INV_PI;
        return (add3(add3(diff, spec), sheen), 0.25 * pdf_spec + 0.75 * pdf_diff);
    }

    ([0.0; 3], 0.0)
}

fn eval_hdri_cpu(hdri: &GpuHdriEnvMap, dir: [f32; 3], env: &RtEnvironment) -> [f32; 3] {
    let d = normalize3(dir);
    let theta = d[1].clamp(-1.0, 1.0).acos();
    let phi = d[2].atan2(d[0]) + env.hdri_rotation_rad;
    let u = (phi / (2.0 * PI)).rem_euclid(1.0);
    let v = (theta / PI).clamp(0.0, 1.0);
    let fx = u * (hdri.width as f32) - 0.5;
    let fy = v * (hdri.height as f32) - 0.5;
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let tx = fx - (x0 as f32);
    let ty = fy - (y0 as f32);
    let fetch = |x: i32, y: i32| -> [f32; 4] {
        let ix = x.rem_euclid(hdri.width as i32) as usize;
        let iy = y.clamp(0, hdri.height as i32 - 1) as usize;
        hdri.pixels[iy * (hdri.width as usize) + ix]
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);
    let mut rgb = [0.0_f32; 3];
    for ch in 0..3 {
        let a = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let b = c01[ch] + (c11[ch] - c01[ch]) * tx;
        rgb[ch] = (a + (b - a) * ty) * env.hdri_intensity;
    }
    rgb
}

fn eval_env_cpu(
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    dir: [f32; 3],
    include_sun: bool,
) -> [f32; 3] {
    let mut rad = if env.hdri_enabled && env.hdri_intensity > 0.0 {
        if let Some(h) = hdri {
            eval_hdri_cpu(h, dir, env)
        } else {
            [0.0; 3]
        }
    } else if env.enabled {
        if dir[1] >= 0.0 {
            lerp3(env.horizon, env.zenith, dir[1].clamp(0.0, 1.0).max(1e-6).powf(0.6))
        } else {
            mul3_s(env.horizon, 0.25)
        }
    } else {
        [0.0; 3]
    };
    if include_sun && env.sun_enabled {
        let sun_cos = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        if dot3(dir, normalize3(env.sun_dir)) >= sun_cos {
            rad = add3(rad, env.sun_radiance);
        }
    }
    rad
}

#[allow(clippy::too_many_arguments)]
fn sample_direct_cpu(
    scene: &RtScene,
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    hit_pos: [f32; 3],
    n: [f32; 3],
    wo: [f32; 3],
    sm: &CpuSurfaceMat,
    rng: &mut u32,
    rays: &mut u64,
) -> [f32; 3] {
    let mut direct = [0.0_f32; 3];
    let allow_back = sm.material_type == MAT_HAIR
        || (sm.material_type == MAT_CLOTH && sm.transmission > 0.0)
        || (sm.material_type == MAT_DIELECTRIC && sm.roughness > 0.08);
    let num_lights = scene.lights.len();

    if num_lights > 0 {
        let pick = ((rand_f32_cpu(rng) * (num_lights as f32)) as usize).min(num_lights - 1);
        let light = &scene.lights[pick];
        let r1 = rand_f32_cpu(rng);
        let r2 = rand_f32_cpu(rng);
        let sr1 = r1.sqrt();
        let b1 = sr1 * (1.0 - r2);
        let b2 = sr1 * r2;
        let light_pt = add3(light.p0, add3(mul3_s(light.e1, b1), mul3_s(light.e2, b2)));
        let to_light = sub3(light_pt, hit_pos);
        let dist2 = dot3(to_light, to_light);
        let dist = dist2.max(1e-12).sqrt();
        let wi = mul3_s(to_light, 1.0 / dist);
        let cos_raw = dot3(n, wi);
        let cos_surf = if allow_back { cos_raw.abs().max(0.15) } else { cos_raw };
        if cos_surf > 0.0 && dist > 1e-4 {
            let light_n = normalize3(cross3(light.e1, light.e2));
            let cos_light = dot3(light_n, mul3_s(wi, -1.0)).abs();
            if cos_light > 1e-6 && light.area > 1e-8 {
                let pdf_light = dist2 / (cos_light * light.area * (num_lights as f32));
                let (brdf, pdf_bsdf) = eval_brdf_pdf_cpu(sm, n, wo, wi);
                if pdf_light > 1e-8 && pdf_bsdf > 1e-8 {
                    let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                    let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                    let shadow_tr = trace_shadow_transmittance_cpu(scene, shadow_orig, wi, dist - 2.0 * EPS_HIT, rng, rays);
                    if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                        let w_mis = power_heuristic_cpu(pdf_light, pdf_bsdf);
                        let contrib = mul3_s(mul3_c(mul3_c(brdf, shadow_tr), light.emission), cos_surf * w_mis / pdf_light);
                        direct = add3(direct, contrib);
                    }
                }
            }
        }
    }

    if env.sun_enabled {
        let sun_dir = normalize3(env.sun_dir);
        let cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        let cos_t = cos_max + (1.0 - cos_max) * rand_f32_cpu(rng);
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let phi = 2.0 * PI * rand_f32_cpu(rng);
        let wi = mul_onb_cpu(build_onb_cpu(sun_dir), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t]);
        let cos_raw = dot3(n, wi);
        let cos_surf = if allow_back { cos_raw.abs().max(0.15) } else { cos_raw };
        if cos_surf > 0.0 {
            let omega = (2.0 * PI * (1.0 - cos_max)).max(1e-7);
            let pdf_sun = 1.0 / omega;
            let (brdf, pdf_bsdf) = eval_brdf_pdf_cpu(sm, n, wo, wi);
            if pdf_bsdf > 1e-8 {
                let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                let shadow_tr = trace_shadow_transmittance_cpu(scene, shadow_orig, wi, T_MAX_INF, rng, rays);
                if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                    let w_mis = power_heuristic_cpu(pdf_sun, pdf_bsdf);
                    let contrib = mul3_s(mul3_c(mul3_c(brdf, shadow_tr), env.sun_radiance), cos_surf * w_mis / pdf_sun);
                    direct = add3(direct, contrib);
                }
            }
        }
    }

    if env.hdri_enabled && env.hdri_intensity > 0.0
        && let Some(h) = hdri {
            let (wi, pdf_env) = h.sample(rand_f32_cpu(rng), rand_f32_cpu(rng), env.hdri_rotation_rad);
            let cos_raw = dot3(n, wi);
            let cos_surf = if allow_back { cos_raw.abs().max(0.15) } else { cos_raw };
            if cos_surf > 0.0 && pdf_env > 1e-8 {
                let (brdf, pdf_bsdf) = eval_brdf_pdf_cpu(sm, n, wo, wi);
                if pdf_bsdf > 1e-8 {
                    let s_sign = if cos_raw >= 0.0 { 1.0 } else { -1.0 };
                    let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT * s_sign));
                    let shadow_tr = trace_shadow_transmittance_cpu(scene, shadow_orig, wi, T_MAX_INF, rng, rays);
                    if shadow_tr[0].max(shadow_tr[1]).max(shadow_tr[2]) > 0.0 {
                        let env_rad = eval_env_cpu(env, Some(h), wi, false);
                        let w_mis = power_heuristic_cpu(pdf_env, pdf_bsdf);
                        let contrib = mul3_s(mul3_c(mul3_c(brdf, shadow_tr), env_rad), cos_surf * w_mis / pdf_env);
                        direct = add3(direct, contrib);
                    }
                }
            }
        }

    direct
}

/// Deterministic CPU reference path-tracer mirroring both WGSL shaders 1:1.
pub fn cpu_trace_scene(
    scene: &mut RtScene,
    cam: &RtCamera,
    env: &RtEnvironment,
    lut: Option<&GpuLut3D>,
    params: &RtRenderParams,
) -> Result<RtRenderOutput, GpuError> {
    cpu_trace_scene_with_options(scene, cam, env, None, lut, &RtRenderOptions::from(*params))
}

/// Deterministic CPU reference path-tracer with optional [`GpuHdriEnvMap`].
pub fn cpu_trace_scene_ex(
    scene: &mut RtScene,
    cam: &RtCamera,
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    lut: Option<&GpuLut3D>,
    params: &RtRenderParams,
) -> Result<RtRenderOutput, GpuError> {
    cpu_trace_scene_with_options(scene, cam, env, hdri, lut, &RtRenderOptions::from(*params))
}

/// Deterministic CPU reference path-tracer with optional [`GpuHdriEnvMap`], exposure EV,
/// white balance, and AOV outputs.
pub fn cpu_trace_scene_with_options(
    scene: &mut RtScene,
    cam: &RtCamera,
    env: &RtEnvironment,
    hdri: Option<&GpuHdriEnvMap>,
    lut: Option<&GpuLut3D>,
    options: &RtRenderOptions,
) -> Result<RtRenderOutput, GpuError> {
    let params = &options.params;
    if params.width == 0
        || params.height == 0
        || params.samples_per_dispatch == 0
        || params.max_bounces == 0
    {
        return Err(GpuError::InvalidInput(
            "width, height, samples_per_dispatch, and max_bounces must be > 0".to_owned(),
        ));
    }
    scene.ensure_bvh_built()?;

    let t0 = Instant::now();
    let w = params.width;
    let h = params.height;
    let n_px = (w as usize) * (h as usize);
    let aspect = (w as f32) / (h as f32);
    let half_h = (cam.fov_y_rad * 0.5).tan();
    let half_w = half_h * aspect;
    let sun_dir_norm = normalize3(env.sun_dir);
    let sun_cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
    let eff_exposure = params.exposure_scale * options.exposure_ev.exp2();
    let wb = white_balance_rgb(options.white_balance_temp_k, options.white_balance_tint);

    let mut hdr = vec![[0.0_f32; 4]; n_px];
    let mut alb_aov = if options.output_aovs { Some(vec![[0.0_f32; 4]; n_px]) } else { None };
    let mut norm_aov = if options.output_aovs { Some(vec![[0.0_f32; 4]; n_px]) } else { None };
    let mut depth_aov = if options.output_aovs { Some(vec![0.0_f32; n_px]) } else { None };
    let mut display_rgba8 = Vec::with_capacity(n_px * 4);
    let mut total_rays = 0_u64;

    for py in 0..h {
        for px in 0..w {
            let mut sum = [0.0_f32; 3];
            let mut sum_alb = [0.0_f32; 3];
            let mut sum_norm = [0.0_f32; 3];
            let mut sum_depth = 0.0_f32;
            let mut sum_hits = 0.0_f32;

            for s in 0..params.samples_per_dispatch {
                let mut rng = init_rng_cpu(px, py, params.sample_offset + s, params.base_seed);
                let jx = rand_f32_cpu(&mut rng);
                let jy = rand_f32_cpu(&mut rng);
                let ndc_x = (((px as f32) + jx) / (w as f32)) * 2.0 - 1.0;
                let ndc_y = 1.0 - (((py as f32) + jy) / (h as f32)) * 2.0;

                let pinhole_dir = normalize3(add3(
                    cam.forward,
                    add3(
                        mul3_s(cam.right, ndc_x * half_w),
                        mul3_s(cam.up, ndc_y * half_h),
                    ),
                ));
                let (mut ray_orig, mut ray_dir) = if cam.aperture_radius > 0.0 {
                    let d = sample_concentric_disk_cpu(rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                    let focus_pt = add3(cam.origin, mul3_s(pinhole_dir, cam.focus_distance));
                    let ro = add3(
                        cam.origin,
                        add3(
                            mul3_s(cam.right, d[0] * cam.aperture_radius),
                            mul3_s(cam.up, d[1] * cam.aperture_radius),
                        ),
                    );
                    (ro, normalize3(sub3(focus_pt, ro)))
                } else {
                    (cam.origin, pinhole_dir)
                };

                let mut rad = [0.0_f32; 3];
                let mut throughput = [1.0_f32; 3];
                let mut prev_was_delta = true;
                let mut prev_bsdf_pdf = 1.0_f32;
                let mut cone_angle = (2.0 * half_h) / (h as f32).max(1.0);
                let mut cone_dist = 0.0_f32;

                let mut med_stack: Vec<CpuMedEntry> = Vec::with_capacity(4);
                let mut bounce = 0_u32;
                let mut diel_bounces = 0_u32;
                let max_diel_bounces = 12_u32;

                for _path_step in 0..(params.max_bounces + max_diel_bounces) {
                    if bounce >= params.max_bounces {
                        break;
                    }
                    let est_r = ((cone_dist + 1.0) * cone_angle).max(1e-4);
                    let hit = trace_closest_cpu(scene, ray_orig, ray_dir, est_r, &mut rng, &mut total_rays);
                    if !hit.hit {
                        let has_hdri = env.hdri_enabled && env.hdri_intensity > 0.0 && hdri.is_some();
                        if prev_was_delta || (!env.sun_enabled && !has_hdri) {
                            rad = add3(rad, mul3_c(throughput, eval_env_cpu(env, hdri, ray_dir, true)));
                        } else {
                            let sky = if let (true, Some(hd)) = (has_hdri, hdri) {
                                let p_h = hd.pdf(ray_dir, env.hdri_rotation_rad);
                                mul3_s(eval_env_cpu(env, Some(hd), ray_dir, false), power_heuristic_cpu(prev_bsdf_pdf, p_h))
                            } else {
                                eval_env_cpu(env, hdri, ray_dir, false)
                            };
                            let sun = if env.sun_enabled && dot3(ray_dir, sun_dir_norm) >= sun_cos_max {
                                let omega = (2.0 * PI * (1.0 - sun_cos_max)).max(1e-7);
                                mul3_s(env.sun_radiance, power_heuristic_cpu(prev_bsdf_pdf, 1.0 / omega))
                            } else {
                                [0.0; 3]
                            };
                            rad = add3(rad, mul3_c(throughput, add3(sky, sun)));
                        }
                        if bounce == 0 && diel_bounces == 0 && options.output_aovs {
                            let env_c = eval_env_cpu(env, hdri, ray_dir, true);
                            sum_alb = add3(sum_alb, [env_c[0].clamp(0.0, 1.0), env_c[1].clamp(0.0, 1.0), env_c[2].clamp(0.0, 1.0)]);
                        }
                        break;
                    }

                    if !med_stack.is_empty() {
                        let (_, _, cur_sig) = med_active_cpu(&med_stack, None);
                        let t_clamp = hit.t.min(1e4);
                        throughput = mul3_c(
                            throughput,
                            [
                                (-cur_sig[0] * t_clamp).exp(),
                                (-cur_sig[1] * t_clamp).exp(),
                                (-cur_sig[2] * t_clamp).exp(),
                            ],
                        );
                    }

                    cone_dist += hit.t;
                    let tri = &scene.triangles[hit.tri_idx];
                    let mat = &scene.materials[tri.material_id as usize];
                    let hit_pos = add3(ray_orig, mul3_s(ray_dir, hit.t));
                    let bw = 1.0 - hit.u - hit.v;
                    let interp_n = normalize3(add3(
                        mul3_s(tri.n0, bw),
                        add3(mul3_s(tri.n1, hit.u), mul3_s(tri.n2, hit.v)),
                    ));
                    let geom_n = normalize3(cross3(tri.e1, tri.e2));
                    let front_face = dot3(ray_dir, geom_n) < 0.0;

                    let (sm, n) = build_surface_mat_cpu(
                        scene,
                        tri,
                        mat,
                        hit.u,
                        hit.v,
                        cone_dist * cone_angle,
                        ray_dir,
                    );
                    cone_angle = cone_angle.max(sm.roughness * 0.25);

                    if bounce == 0 && diel_bounces == 0 && options.output_aovs {
                        let a = if mat.material_type == MAT_EMISSIVE {
                            [sm.emission[0].clamp(0.0, 1.0), sm.emission[1].clamp(0.0, 1.0), sm.emission[2].clamp(0.0, 1.0)]
                        } else {
                            sm.base_color
                        };
                        sum_alb = add3(sum_alb, a);
                        sum_norm = add3(sum_norm, n);
                        sum_depth += hit.t;
                        sum_hits += 1.0;
                    }

                    if mat.material_type == MAT_EMISSIVE {
                        if prev_was_delta || tri.light_id == INVALID_ID || scene.lights.is_empty() {
                            rad = add3(rad, mul3_c(throughput, sm.emission));
                        } else {
                            let light = &scene.lights[tri.light_id as usize];
                            let cos_light = dot3(geom_n, mul3_s(ray_dir, -1.0)).abs();
                            if cos_light > 1e-6 && light.area > 1e-8 {
                                let pdf_light =
                                    (hit.t * hit.t) / (cos_light * light.area * (scene.lights.len() as f32));
                                let w_bsdf = power_heuristic_cpu(prev_bsdf_pdf, pdf_light);
                                rad = add3(rad, mul3_s(mul3_c(throughput, sm.emission), w_bsdf));
                            }
                        }
                        break;
                    }

                    if mat.emissive_tex != INVALID_ID || dot3(sm.emission, sm.emission) > 1e-8 {
                        rad = add3(rad, mul3_c(throughput, sm.emission));
                    }

                    let wo = mul3_s(ray_dir, -1.0);
                    if mat.material_type == MAT_DIFFUSE {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let wi = sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                        let pdf = dot3(n, wi).max(0.0) * INV_PI;
                        if pdf <= 1e-7 {
                            break;
                        }
                        throughput = mul3_c(throughput, mul3_s(sm.base_color, sm.ao));
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                        bounce += 1;
                    } else if mat.material_type == MAT_METALLIC_ROUGHNESS {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let rough = sm.roughness.clamp(0.02, 1.0);
                        let alpha = rough * rough;
                        let metallic = sm.metallic.clamp(0.0, 1.0);
                        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
                        let wi = if rand_f32_cpu(&mut rng) < p_spec {
                            let hv = sample_ggx_half_cpu(n, alpha, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                            reflect3(mul3_s(wo, -1.0), hv)
                        } else {
                            sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng))
                        };
                        let n_dot_l = dot3(n, wi);
                        if n_dot_l <= 0.0 {
                            break;
                        }
                        let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                        if pdf <= 1e-7 {
                            break;
                        }
                        throughput = mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                        bounce += 1;
                    } else if mat.material_type == MAT_DIELECTRIC {
                        let mut n_eff = if front_face { interp_n } else { mul3_s(interp_n, -1.0) };
                        if dot3(wo, n_eff) <= 1e-4 {
                            n_eff = if front_face { geom_n } else { mul3_s(geom_n, -1.0) };
                        }
                        if dot3(wo, n_eff) <= 1e-4 {
                            n_eff = normalize3(add3(n_eff, mul3_s(wo, 1e-3 - dot3(wo, n_eff))));
                        }
                        let mat_ior = sm.ior.max(1.01);
                        let is_thin = (mat.flags & MAT_FLAG_THIN_WALLED) != 0;
                        let mat_prio = (mat.flags & MAT_FLAG_DIELECTRIC_PRIO_MASK) >> MAT_FLAG_DIELECTRIC_PRIO_SHIFT;
                        let mat_sigma = dielectric_sigma_a_cpu(mat);

                        let mut skip_interface = false;
                        let mut eta = 1.0_f32;
                        if is_thin {
                            eta = 1.0 / mat_ior;
                        } else if front_face {
                            let (cur_ior, cur_prio, _) = med_active_cpu(&med_stack, None);
                            if !med_stack.is_empty() && mat_prio < cur_prio {
                                med_push_cpu(&mut med_stack, CpuMedEntry { mat_id: tri.material_id, ior: mat_ior, prio: mat_prio, sigma: mat_sigma });
                                skip_interface = true;
                            } else {
                                eta = cur_ior / mat_ior;
                            }
                        } else if let Some(slot) = med_stack.iter().find(|e| e.mat_id == tri.material_id).copied() {
                            let (cur_ior, cur_prio, _) = med_active_cpu(&med_stack, None);
                            if slot.prio < cur_prio {
                                med_remove_cpu(&mut med_stack, tri.material_id);
                                skip_interface = true;
                            } else {
                                let (next_ior, _, _) = med_active_cpu(&med_stack, Some(tri.material_id));
                                eta = cur_ior / next_ior;
                            }
                        } else if med_stack.is_empty() {
                            eta = mat_ior;
                        } else {
                            skip_interface = true;
                        }

                        if skip_interface {
                            ray_orig = add3(hit_pos, mul3_s(ray_dir, EPS_HIT));
                        } else if is_thin {
                            let cos_i = dot3(wo, n_eff).clamp(0.0, 1.0);
                            let f_val = eval_dielectric_fresnel_cpu(cos_i, eta);
                            if rand_f32_cpu(&mut rng) < f_val {
                                ray_dir = normalize3(reflect3(mul3_s(wo, -1.0), n_eff));
                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                            } else {
                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                throughput = mul3_c(throughput, sm.base_color);
                            }
                            prev_was_delta = true;
                            prev_bsdf_pdf = 1.0;
                        } else if sm.roughness <= 0.025 {
                            let cos_i = dot3(wo, n_eff).clamp(0.0, 1.0);
                            let sin2_t = eta * eta * (1.0 - cos_i * cos_i).max(0.0);
                            let f_val = eval_dielectric_fresnel_cpu(cos_i, eta);
                            let r_f = rand_f32_cpu(&mut rng);
                            if sin2_t >= 1.0 || r_f < f_val {
                                ray_dir = normalize3(reflect3(mul3_s(wo, -1.0), n_eff));
                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                            } else {
                                let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
                                ray_dir = normalize3(add3(mul3_s(wo, -eta), mul3_s(n_eff, eta * cos_i - cos_t)));
                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                if front_face {
                                    med_push_cpu(&mut med_stack, CpuMedEntry { mat_id: tri.material_id, ior: mat_ior, prio: mat_prio, sigma: mat_sigma });
                                } else {
                                    med_remove_cpu(&mut med_stack, tri.material_id);
                                }
                            }
                            prev_was_delta = true;
                            prev_bsdf_pdf = 1.0;
                        } else {
                            if sm.roughness > 0.08 {
                                let d = sample_direct_cpu(scene, env, hdri, hit_pos, n_eff, wo, &sm, &mut rng, &mut total_rays);
                                rad = add3(rad, mul3_c(throughput, d));
                            }
                            let rough = sm.roughness.clamp(0.025, 1.0);
                            let alpha = rough * rough;
                            let m = sample_ggx_vndf_cpu(n_eff, wo, alpha, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                            let wo_dot_m = dot3(wo, m).clamp(0.0, 1.0);
                            let sin2_t = eta * eta * (1.0 - wo_dot_m * wo_dot_m).max(0.0);
                            let f_val = eval_dielectric_fresnel_cpu(wo_dot_m, eta);
                            let r_f = rand_f32_cpu(&mut rng);
                            if sin2_t >= 1.0 || r_f < f_val {
                                let wi = normalize3(reflect3(mul3_s(wo, -1.0), m));
                                let n_dot_l = dot3(n_eff, wi);
                                if n_dot_l <= 0.0 { break; }
                                throughput = mul3_s(throughput, ggx_g1_cpu(n_dot_l, alpha).min(1.0));
                                ray_dir = wi;
                                ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                            } else {
                                let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
                                let wi = normalize3(add3(mul3_s(wo, -eta), mul3_s(m, eta * wo_dot_m - cos_t)));
                                let n_dot_l = -dot3(n_eff, wi);
                                if n_dot_l <= 0.0 { break; }
                                throughput = mul3_s(throughput, ggx_g1_cpu(n_dot_l, alpha).min(1.0));
                                ray_dir = wi;
                                ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                                if front_face {
                                    med_push_cpu(&mut med_stack, CpuMedEntry { mat_id: tri.material_id, ior: mat_ior, prio: mat_prio, sigma: mat_sigma });
                                } else {
                                    med_remove_cpu(&mut med_stack, tri.material_id);
                                }
                            }
                            prev_was_delta = sm.roughness <= 0.08;
                            prev_bsdf_pdf = 1.0;
                        }
                        if diel_bounces < max_diel_bounces {
                            diel_bounces += 1;
                        } else {
                            bounce += 1;
                        }
                    } else if mat.material_type == MAT_SKIN {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let a1 = sm.roughness.clamp(0.04, 1.0);
                        let a2 = sm.coat_roughness.clamp(0.15, 0.95);
                        let wi = if rand_f32_cpu(&mut rng) < 0.28 {
                            let alpha = if rand_f32_cpu(&mut rng) < sm.specular_lobe_mix { a2 * a2 } else { a1 * a1 };
                            let hv = sample_ggx_half_cpu(n, alpha, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                            reflect3(mul3_s(wo, -1.0), hv)
                        } else {
                            sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng))
                        };
                        let n_dot_l = dot3(n, wi);
                        if n_dot_l <= 0.0 { break; }
                        let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                        if pdf <= 1e-7 { break; }
                        throughput = mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                        bounce += 1;
                    } else if mat.material_type == MAT_EYE {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let ac = sm.coat_roughness.clamp(0.01, 0.25);
                        let wi = if rand_f32_cpu(&mut rng) < 0.45 {
                            let hv = sample_ggx_half_cpu(n, ac * ac, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                            reflect3(mul3_s(wo, -1.0), hv)
                        } else {
                            sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng))
                        };
                        let n_dot_l = dot3(n, wi);
                        if n_dot_l <= 0.0 { break; }
                        let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                        if pdf <= 1e-7 { break; }
                        throughput = mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                        bounce += 1;
                    } else if mat.material_type == MAT_HAIR {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let hemi_n = if rand_f32_cpu(&mut rng) < 0.65 { n } else { mul3_s(n, -1.0) };
                        let wi = sample_cosine_hemisphere_cpu(hemi_n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                        let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                        let cos_w = dot3(n, wi).abs().max(0.15);
                        if pdf <= 1e-7 { break; }
                        throughput = mul3_c(throughput, mul3_s(brdf, cos_w / pdf));
                        let sgn = if dot3(n, wi) >= 0.0 { 1.0 } else { -1.0 };
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT * sgn));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                        bounce += 1;
                    } else if mat.material_type == MAT_CLOTH {
                        let d = sample_direct_cpu(scene, env, hdri, hit_pos, n, wo, &sm, &mut rng, &mut total_rays);
                        rad = add3(rad, mul3_c(throughput, d));
                        let rough = sm.roughness.clamp(0.04, 1.0);
                        let alpha = rough * rough;
                        let r_pick = rand_f32_cpu(&mut rng);
                        if sm.transmission > 0.0 && r_pick < sm.transmission {
                            let wi = sample_cosine_hemisphere_cpu(mul3_s(n, -1.0), rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                            let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                            let back_cos = (-dot3(n, wi)).max(0.0);
                            if pdf <= 1e-7 || back_cos <= 0.0 { break; }
                            throughput = mul3_c(throughput, mul3_s(brdf, back_cos / pdf));
                            ray_orig = add3(hit_pos, mul3_s(n, -EPS_HIT));
                            ray_dir = wi;
                            prev_was_delta = false;
                            prev_bsdf_pdf = pdf;
                        } else {
                            let wi = if rand_f32_cpu(&mut rng) < 0.25 {
                                let hv = sample_ggx_half_cpu(n, alpha, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                                reflect3(mul3_s(wo, -1.0), hv)
                            } else {
                                sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng))
                            };
                            let n_dot_l = dot3(n, wi);
                            if n_dot_l <= 0.0 { break; }
                            let (brdf, pdf) = eval_brdf_pdf_cpu(&sm, n, wo, wi);
                            if pdf <= 1e-7 { break; }
                            throughput = mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                            ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                            ray_dir = wi;
                            prev_was_delta = false;
                            prev_bsdf_pdf = pdf;
                        }
                        bounce += 1;
                    }

                    if bounce >= 2 && mat.material_type != MAT_DIELECTRIC {
                        let p_survive = throughput[0]
                            .max(throughput[1])
                            .max(throughput[2])
                            .clamp(0.05, 0.95);
                        if rand_f32_cpu(&mut rng) > p_survive {
                            break;
                        }
                        throughput = mul3_s(throughput, 1.0 / p_survive);
                    }
                }
                sum = add3(sum, [rad[0].max(0.0), rad[1].max(0.0), rad[2].max(0.0)]);
            }

            let inv_s = 1.0 / (params.samples_per_dispatch as f32);
            let mean = mul3_c(mul3_s(sum, eff_exposure * inv_s), wb);
            let px_idx = (py * w + px) as usize;
            hdr[px_idx] = [mean[0], mean[1], mean[2], 1.0];

            if let (Some(a_v), Some(n_v), Some(d_v)) = (&mut alb_aov, &mut norm_aov, &mut depth_aov) {
                a_v[px_idx] = [sum_alb[0] * inv_s, sum_alb[1] * inv_s, sum_alb[2] * inv_s, 1.0];
                if sum_hits > 0.5 {
                    let nn = normalize3(sum_norm);
                    n_v[px_idx] = [nn[0], nn[1], nn[2], (sum_hits * inv_s).clamp(0.0, 1.0)];
                    d_v[px_idx] = sum_depth / sum_hits;
                }
            }

            if options.readback_display {
                let disp = match (params.tone_map, lut) {
                    (RtToneMapMode::Lut3D, Some(l)) => {
                        let c = l.sample_trilinear(mean);
                        if l.is_display_srgb { c } else { linear_to_srgb_cpu(c) }
                    }
                    (RtToneMapMode::AcesFilmic, _) => linear_to_srgb_cpu(aces_filmic_cpu(mean)),
                    _ => linear_to_srgb_cpu(mean),
                };
                display_rgba8.push((disp[0].clamp(0.0, 1.0) * 255.0).round() as u8);
                display_rgba8.push((disp[1].clamp(0.0, 1.0) * 255.0).round() as u8);
                display_rgba8.push((disp[2].clamp(0.0, 1.0) * 255.0).round() as u8);
                display_rgba8.push(255);
            }
        }
    }

    let elapsed_s = t0.elapsed().as_secs_f64();
    let wall_ms = elapsed_s * 1e3;
    let mrays_per_sec = (total_rays as f64 / 1e6) / elapsed_s.max(1e-9);

    Ok(RtRenderOutput {
        width: w,
        height: h,
        total_samples: params.samples_per_dispatch,
        total_rays,
        wall_ms,
        mrays_per_sec,
        display_rgba8,
        hdr_rgba32f: if params.readback_hdr { Some(hdr) } else { None },
        albedo_aov: alb_aov,
        normal_aov: norm_aov,
        depth_aov,
        active_backend: RayTracingBackend::ComputeBvh,
    })
}

/// Computes RGB RMSE and max absolute difference across two `RGBA32F` buffers.
#[must_use]
pub fn compute_rmse_hdr(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f64, f64) {
    let mut sq = 0.0_f64;
    let mut max_abs = 0.0_f64;
    let mut n = 0_usize;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for ch in 0..3 {
            let e = (f64::from(pa[ch]) - f64::from(pb[ch])).abs();
            max_abs = max_abs.max(e);
            sq += e * e;
            n += 1;
        }
    }
    let rmse = if n > 0 { (sq / (n as f64)).sqrt() } else { 0.0 };
    (rmse, max_abs)
}

/// Computes normalized `[0, 1]` RMSE and worst channel byte diff across two `RGBA8` buffers.
#[must_use]
pub fn compute_rmse_rgba8(a: &[u8], b: &[u8]) -> (f64, u8) {
    let mut sq = 0.0_f64;
    let mut worst = 0_u8;
    let mut n = 0_usize;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        for ch in 0..3 {
            let d_u8 = pa[ch].abs_diff(pb[ch]);
            worst = worst.max(d_u8);
            let e = f64::from(d_u8) / 255.0;
            sq += e * e;
            n += 1;
        }
    }
    let rmse = if n > 0 { (sq / (n as f64)).sqrt() } else { 0.0 };
    (rmse, worst)
}

fn linear_to_srgb_ch_cpu(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.max(1e-6).powf(1.0 / 2.4) - 0.055
    }
}

fn linear_to_srgb_cpu(rgb: [f32; 3]) -> [f32; 3] {
    [
        linear_to_srgb_ch_cpu(rgb[0]),
        linear_to_srgb_ch_cpu(rgb[1]),
        linear_to_srgb_ch_cpu(rgb[2]),
    ]
}

fn aces_filmic_cpu(rgb: [f32; 3]) -> [f32; 3] {
    let map = |x: f32| -> f32 {
        ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
    };
    [map(rgb[0]), map(rgb[1]), map(rgb[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_distinguishes_row_sample_and_seed() {
        let mut paths = std::collections::HashSet::new();
        for seed in [17, 41, 83, 139] {
            for row in 0..40 {
                for sample in 0..1024 {
                    let state = init_rng_cpu(11, row, sample, seed);
                    assert!(paths.insert(state), "duplicate row={row} sample={sample} seed={seed}");
                }
            }
        }
    }

    fn straight_link(material: GpuRtMaterial, slab: bool) -> [f32; 3] {
        let mut scene = RtScene::new();
        let mat = scene.add_material(material);
        scene.add_quad(
            [-1., 1., -1.], [1., 1., -1.], [1., 1., 1.], [-1., 1., 1.], mat,
        );
        if slab {
            scene.add_quad(
                [-1., 2., 1.], [1., 2., 1.], [1., 2., -1.], [-1., 2., -1.], mat,
            );
        }
        scene.ensure_bvh_built().unwrap();
        trace_shadow_transmittance_cpu(
            &scene, [0.25, 0., 0.], [0., 1., 0.], 3., &mut 17, &mut 0,
        )
    }

    #[test]
    fn refracting_solid_has_no_straight_light_connection() {
        let glass = GpuRtMaterial::dielectric([1.; 3], 1.5);
        assert_eq!(straight_link(glass, true), [0.; 3]);
        assert_eq!(straight_link(glass.with_roughness(0.025), true), [0.; 3]);
        let rough = straight_link(glass.with_roughness(0.025f32.next_up()), true);
        assert!((rough[0] - 0.96 * 0.96).abs() < 1e-6, "{rough:?}");
    }

    #[test]
    fn thin_sheet_and_index_matched_volume_keep_straight_transmission() {
        let sheet = GpuRtMaterial::dielectric([1., 0.5, 0.25], 1.5).with_thin_walled(true);
        // At normal incidence, Fresnel reflectance is ((1.5 - 1) / (1.5 + 1))².
        let tr = straight_link(sheet, false);
        for (actual, expected) in tr.into_iter().zip([0.96, 0.48, 0.24]) {
            assert!((actual - expected).abs() < 1e-6, "{tr:?}");
        }
        let volume = GpuRtMaterial::dielectric([1.; 3], 1.).with_absorption([0., 1., 2.]);
        let tr = straight_link(volume, true);
        // Unit thickness, allowing for the surface offset and numerical IOR clamp.
        for (actual, expected) in tr.into_iter().zip([1., (-1f32).exp(), (-2f32).exp()]) {
            assert!((actual - expected).abs() < 1e-3, "{tr:?}");
        }
    }
}
