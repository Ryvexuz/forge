//! Hardware `wgpu` persistent-buffer renderer for 5M+ polygon interactive sculpting.

use std::fmt;

use bytemuck::{Pod, Zeroable, cast_slice};

use crate::dyntopo::DyntopoChunkEdit;
use crate::mesh::SculptMesh;

pub const OFFSCREEN_SIZE: u32 = 512;
const SCULPT_WGSL: &str = include_str!("../shaders/sculpt.wgsl");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuSculptError {
    NoAdapter,
    RequestDevice(String),
    CapacityExceeded(&'static str),
    BufferMap(String),
}

impl fmt::Display for GpuSculptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAdapter => write!(f, "no hardware wgpu adapter available"),
            Self::RequestDevice(m) => write!(f, "wgpu request_device failed: {m}"),
            Self::CapacityExceeded(k) => write!(f, "GPU buffer capacity exceeded `{k}`"),
            Self::BufferMap(m) => write!(f, "GPU buffer map failed: {m}"),
        }
    }
}

impl std::error::Error for GpuSculptError {}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct GpuVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct CameraUniforms {
    pub view_proj: [[f32; 4]; 4],
    pub light_dir: [f32; 4],
    pub camera_pos: [f32; 4],
    pub brush_pos_radius: [f32; 4],
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm3(v: [f32; 3]) -> [f32; 3] {
    let l = dot3(v, v).sqrt().max(1e-8);
    [v[0] / l, v[1] / l, v[2] / l]
}

fn mul_mat4(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut out = [[0.0_f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] = a[0][r] * b[c][0]
                + a[1][r] * b[c][1]
                + a[2][r] * b[c][2]
                + a[3][r] * b[c][3];
        }
    }
    out
}

fn look_at_rh(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> [[f32; 4]; 4] {
    let f = norm3(sub3(target, eye));
    let s = norm3(cross3(f, up));
    let u = cross3(s, f);
    [
        [s[0], u[0], -f[0], 0.0],
        [s[1], u[1], -f[1], 0.0],
        [s[2], u[2], -f[2], 0.0],
        [-dot3(s, eye), -dot3(u, eye), dot3(f, eye), 1.0],
    ]
}

fn perspective_rh(fovy_rad: f32, aspect: f32, near: f32, far: f32) -> [[f32; 4]; 4] {
    let f = 1.0 / (0.5 * fovy_rad).tan();
    let nf = 1.0 / (near - far);
    [
        [f / aspect, 0.0, 0.0, 0.0],
        [0.0, f, 0.0, 0.0],
        [0.0, 0.0, far * nf, -1.0],
        [0.0, 0.0, far * near * nf, 0.0],
    ]
}

impl CameraUniforms {
    #[must_use]
    pub fn orbit(yaw_rad: f32, pitch_rad: f32, distance: f32, brush_pos_radius: [f32; 4]) -> Self {
        let cp = pitch_rad.cos();
        let eye = [
            distance * cp * yaw_rad.sin(),
            distance * pitch_rad.sin(),
            distance * cp * yaw_rad.cos(),
        ];
        let view = look_at_rh(eye, [0.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        let proj = perspective_rh(48.0_f32.to_radians(), 1.0, 0.1, 100.0);
        let view_proj = mul_mat4(proj, view);
        let ld = norm3([0.55, 0.80, 0.45]);
        Self {
            view_proj,
            light_dir: [ld[0], ld[1], ld[2], 0.0],
            camera_pos: [eye[0], eye[1], eye[2], 1.0],
            brush_pos_radius,
        }
    }

    #[must_use]
    pub fn default_sculpt(brush_pos_radius: [f32; 4]) -> Self {
        Self::orbit(0.25, 0.72, 10.5, brush_pos_radius)
    }
}

/// Persistent GPU buffers + `wgpu` offscreen render pipeline for interactive 5M+ polygon sculpting.
pub struct GpuSculptRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    backend_tag: String,
    adapter_desc: String,
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    readback_buf: wgpu::Buffer,
    padded_bpr: u32,
    cpu_verts: Vec<GpuVertex>,
    vert_capacity: usize,
    tri_capacity: usize,
    active_index_count: u32,
    size: u32,
}

impl GpuSculptRenderer {
    /// Connects to a hardware GPU adapter and uploads the initial mesh into persistent vertex/index buffers.
    pub fn new(
        mesh: &SculptMesh,
        extra_verts: usize,
        extra_tris: usize,
    ) -> Result<Self, GpuSculptError> {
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
        .ok_or(GpuSculptError::NoAdapter)?;

        let info = adapter.get_info();
        let limits = adapter.limits();
        let backend_str = match info.backend {
            wgpu::Backend::Vulkan => "Vulkan",
            wgpu::Backend::Dx12 => "Dx12",
            wgpu::Backend::Gl => "Gl",
            wgpu::Backend::Metal => "Metal",
            other => {
                let _ = other;
                "Other"
            }
        };
        let sanitized_name = info.name.replace(' ', "_");
        let backend_tag = format!("{backend_str}:{sanitized_name}");
        let adapter_desc = format!("{:?} ({}, {:?})", info.backend, info.name, info.device_type);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("sculpt-gpu-device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits.clone(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuSculptError::RequestDevice(e.to_string()))?;

        let vert_capacity = mesh.positions.len() + extra_verts;
        let tri_capacity = mesh.triangles.len() + extra_tris;
        let vbuf_bytes = (vert_capacity * std::mem::size_of::<GpuVertex>()) as u64;
        let ibuf_bytes = (tri_capacity * 3 * std::mem::size_of::<u32>()) as u64;
        if vbuf_bytes > limits.max_buffer_size || ibuf_bytes > limits.max_buffer_size {
            return Err(GpuSculptError::CapacityExceeded("max_buffer_size"));
        }

        let mut cpu_verts = Vec::with_capacity(vert_capacity);
        for (p, n) in mesh.positions.iter().zip(&mesh.normals) {
            cpu_verts.push(GpuVertex {
                position: [p[0] as f32, p[1] as f32, p[2] as f32],
                normal: [n[0] as f32, n[1] as f32, n[2] as f32],
            });
        }

        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt-vb"),
            size: vbuf_bytes,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        {
            let mut view = vertex_buffer.slice(..).get_mapped_range_mut();
            let src = cast_slice(&cpu_verts);
            view[..src.len()].copy_from_slice(src);
        }
        vertex_buffer.unmap();

        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt-ib"),
            size: ibuf_bytes,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        {
            let mut view = index_buffer.slice(..).get_mapped_range_mut();
            let dst: &mut [u32] = bytemuck::cast_slice_mut(&mut view);
            for (ti, &[a, b, c]) in mesh.triangles.iter().enumerate() {
                let base = ti * 3;
                dst[base] = a as u32;
                dst[base + 1] = b as u32;
                dst[base + 2] = c as u32;
            }
        }
        index_buffer.unmap();

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt-cam-ub"),
            size: std::mem::size_of::<CameraUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sculpt-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(
                        std::mem::size_of::<CameraUniforms>() as u64,
                    ),
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sculpt-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sculpt-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sculpt.wgsl"),
            source: wgpu::ShaderSource::Wgsl(SCULPT_WGSL.into()),
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sculpt-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex>() as wgpu::BufferAddress,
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
                            format: wgpu::VertexFormat::Float32x3,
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
                module: &shader,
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

        let size = OFFSCREEN_SIZE;
        let extent = wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        };
        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sculpt-color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sculpt-depth"),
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

        let unpadded_bpr = size * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sculpt-readback"),
            size: (padded_bpr as u64) * (size as u64),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            device,
            queue,
            backend_tag,
            adapter_desc,
            vertex_buffer,
            index_buffer,
            uniform_buffer,
            bind_group,
            pipeline,
            color_tex,
            color_view,
            depth_view,
            readback_buf,
            padded_bpr,
            cpu_verts,
            vert_capacity,
            tri_capacity,
            active_index_count: (mesh.triangles.len() * 3) as u32,
            size,
        })
    }

    #[must_use]
    pub fn backend_tag(&self) -> &str {
        &self.backend_tag
    }

    #[must_use]
    pub fn adapter_desc(&self) -> &str {
        &self.adapter_desc
    }

    #[must_use]
    pub fn active_triangle_count(&self) -> usize {
        self.active_index_count as usize / 3
    }

    #[must_use]
    pub fn render_size(&self) -> u32 {
        self.size
    }

    /// Uploads ONLY the coalesced dirty vertex spans to the persistent GPU vertex buffer.
    pub fn upload_dirty_spans(
        &mut self,
        mesh: &SculptMesh,
        spans: &[(u32, u32)],
    ) -> Result<usize, GpuSculptError> {
        if mesh.positions.len() > self.vert_capacity {
            return Err(GpuSculptError::CapacityExceeded("vertex_buffer"));
        }
        if mesh.positions.len() > self.cpu_verts.len() {
            self.cpu_verts.resize(
                mesh.positions.len(),
                GpuVertex {
                    position: [0.0; 3],
                    normal: [0.0, 1.0, 0.0],
                },
            );
        }
        let stride = std::mem::size_of::<GpuVertex>() as u64;
        let mut uploaded_bytes = 0_usize;
        for &(start, len) in spans {
            let s = start as usize;
            let e = s + (len as usize);
            if e > mesh.positions.len() {
                return Err(GpuSculptError::CapacityExceeded("vertex_span"));
            }
            for i in s..e {
                let p = mesh.positions[i];
                let n = mesh.normals[i];
                self.cpu_verts[i] = GpuVertex {
                    position: [p[0] as f32, p[1] as f32, p[2] as f32],
                    normal: [n[0] as f32, n[1] as f32, n[2] as f32],
                };
            }
            let bytes = cast_slice(&self.cpu_verts[s..e]);
            self.queue
                .write_buffer(&self.vertex_buffer, (s as u64) * stride, bytes);
            uploaded_bytes += bytes.len();
        }
        Ok(uploaded_bytes)
    }

    /// Uploads a localized dynamic-topology edit (new/dirty vertices + modified triangle indices).
    pub fn upload_dyntopo_edit(
        &mut self,
        mesh: &SculptMesh,
        edit: &DyntopoChunkEdit,
    ) -> Result<usize, GpuSculptError> {
        if mesh.positions.len() > self.vert_capacity {
            return Err(GpuSculptError::CapacityExceeded("vertex_buffer"));
        }
        if edit.active_tri_count > self.tri_capacity {
            return Err(GpuSculptError::CapacityExceeded("index_buffer"));
        }
        let mut uploaded = self.upload_dirty_spans(mesh, &edit.dirty_vert_spans)?;
        if let Some(vi) = edit.new_vertex {
            let already_covered = edit
                .dirty_vert_spans
                .iter()
                .any(|&(s, l)| (vi as u32) >= s && (vi as u32) < s + l);
            if !already_covered {
                uploaded += self.upload_dirty_spans(mesh, &[(vi as u32, 1)])?;
            }
        }
        for &(ti, tri) in &edit.updated_tris {
            let bytes = cast_slice(&tri);
            self.queue
                .write_buffer(&self.index_buffer, (ti as u64) * 12, bytes);
            uploaded += bytes.len();
        }
        self.active_index_count = (edit.active_tri_count * 3) as u32;
        Ok(uploaded)
    }

    fn encode_render_pass(&self, encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sculpt-render-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.08,
                        g: 0.10,
                        b: 0.14,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.active_index_count, 0, 0..1);
    }

    /// Submits a full active-mesh render pass (drawing all `active_index_count / 3` triangles)
    /// and optionally blocks on the GPU fence (`Maintain::Wait`).
    pub fn render_frame(&self, camera: &CameraUniforms, sync: bool) {
        self.queue
            .write_buffer(&self.uniform_buffer, 0, cast_slice(std::slice::from_ref(camera)));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sculpt-frame-enc"),
            });
        self.encode_render_pass(&mut encoder);
        self.queue.submit(Some(encoder.finish()));
        if sync {
            self.device.poll(wgpu::Maintain::Wait);
        }
    }

    /// Renders a frame and reads back tight `size x size` RGBA8 pixels from the offscreen color target.
    pub fn render_and_readback(&self, camera: &CameraUniforms) -> Result<Vec<u8>, GpuSculptError> {
        self.queue
            .write_buffer(&self.uniform_buffer, 0, cast_slice(std::slice::from_ref(camera)));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sculpt-readback-enc"),
            });
        self.encode_render_pass(&mut encoder);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bpr),
                    rows_per_image: Some(self.size),
                },
            },
            wgpu::Extent3d {
                width: self.size,
                height: self.size,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = self.readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        let map_res = rx
            .recv()
            .map_err(|e| GpuSculptError::BufferMap(format!("channel recv failed: {e}")))?;
        map_res.map_err(|e| GpuSculptError::BufferMap(e.to_string()))?;

        let data = slice.get_mapped_range();
        let unpadded_bpr = (self.size * 4) as usize;
        let padded_bpr = self.padded_bpr as usize;
        let mut tight = Vec::with_capacity(unpadded_bpr * (self.size as usize));
        if padded_bpr == unpadded_bpr {
            tight.extend_from_slice(&data[..unpadded_bpr * (self.size as usize)]);
        } else {
            for row in 0..(self.size as usize) {
                let start = row * padded_bpr;
                tight.extend_from_slice(&data[start..start + unpadded_bpr]);
            }
        }
        drop(data);
        self.readback_buf.unmap();
        Ok(tight)
    }
}
