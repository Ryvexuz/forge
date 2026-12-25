//! Hardware-accelerated `wgpu` PBR metallic-roughness renderer matching the CPU `render_pbr` pipeline.

use crate::camera::Camera;
use crate::color::encode_srgb;
use crate::framebuffer::Framebuffer;
use crate::ibl::{BrdfLut, EnvMap};
use crate::math::{Mat4, Vec3};
use crate::pbr::{
    AntiAlias, Coverage, PbrObject, PbrScene, RgbaTexture, blend_draw_order,
    resolve_blended_display, validate_pbr,
};
use crate::post::HdrImage;
use crate::raster::{LightSpace, RenderError};
use bytemuck::{cast_slice, Pod, Zeroable};
use gpu::{shared_context, GpuContext};
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, OnceLock};
use wgpu::util::DeviceExt;

const PBR_WGSL: &str = include_str!("../shaders/pbr.wgsl");

/// Color format of a scene with `Coverage::Blend` surfaces. `Rgba32Float` is not blendable without
/// `FLOAT32_BLENDABLE`, an optional feature, so blended scenes render to half floats on every adapter.
const BLEND_HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Accumulated blend coverage, in the red channel.
const BLEND_COVERAGE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Pipelines for scenes with `Coverage::Blend` surfaces, built the first time such a scene is drawn.
struct BlendPipelines {
    /// `fs_hdr` into [`BLEND_HDR_FORMAT`], depth write on: the opaque and mask surfaces.
    opaque_cull: wgpu::RenderPipeline,
    opaque_nocull: wgpu::RenderPipeline,
    /// `fs_hdr_blend`, `BlendState::ALPHA_BLENDING`, depth test on and depth write off.
    blend_cull: wgpu::RenderPipeline,
    blend_nocull: wgpu::RenderPipeline,
}

/// The extra target and pipelines `execute_pass` needs to draw blended surfaces.
struct BlendPass<'a> {
    coverage_view: &'a wgpu::TextureView,
    pipelines: &'a BlendPipelines,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    eye_pos: [f32; 4],
    light_dir: [f32; 4],
    light_color: [f32; 4],
    hemi_up: [f32; 4],
    hemi_sky: [f32; 4],
    hemi_ground: [f32; 4],
    env_const: [f32; 4],
    viewport: [f32; 4],
    shadow_centre: [f32; 4],
    shadow_right: [f32; 4],
    shadow_up: [f32; 4],
    shadow_fwd: [f32; 4],
    shadow_bias: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ObjectUniform {
    model: [[f32; 4]; 4],
    normal_mat: [[f32; 4]; 4],
    base_color: [f32; 4],
    pbr_factors: [f32; 4],
    emissive: [f32; 4],
}

struct IblCache {
    env: Option<(Arc<EnvMap>, wgpu::TextureView)>,
    lut: Option<(Arc<BrdfLut>, wgpu::TextureView)>,
}

/// Real-time `wgpu` metallic-roughness PBR renderer.
///
/// Matches the camera conventions, Cook-Torrance GGX BRDF, split-sum IBL, Khronos PBR Neutral
/// tonemapping, and linear-to-sRGB encoding of `Renderer::render_pbr`.
pub struct GpuPbrRenderer {
    context: Arc<GpuContext>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_summary: String,
    hdr_format: wgpu::TextureFormat,
    frame_bgl: wgpu::BindGroupLayout,
    object_bgl: wgpu::BindGroupLayout,
    shadow_frame_bgl: wgpu::BindGroupLayout,
    shadow_obj_bgl: wgpu::BindGroupLayout,
    pipeline_srgb_cull: wgpu::RenderPipeline,
    pipeline_srgb_nocull: wgpu::RenderPipeline,
    pipeline_hdr_cull: wgpu::RenderPipeline,
    pipeline_hdr_nocull: wgpu::RenderPipeline,
    pipeline_shadow: wgpu::RenderPipeline,
    shader: wgpu::ShaderModule,
    main_layout: wgpu::PipelineLayout,
    blend_pipelines: OnceLock<BlendPipelines>,
    linear_repeat_sampler: wgpu::Sampler,
    default_white_srgb_view: wgpu::TextureView,
    default_white_linear_view: wgpu::TextureView,
    dummy_shadow_view: wgpu::TextureView,
    ibl_cache: Mutex<IblCache>,
}

impl GpuPbrRenderer {
    /// Initializes a `wgpu` device using the shared [`GpuContext`], preferring a hardware adapter
    /// and falling back to a software adapter (e.g. WARP on headless CI) if none is found.
    pub fn new() -> Result<Self, RenderError> {
        let context = shared_context()
            .map_err(|e| RenderError::Unsupported(format!("gpu shared_context failed: {e}")))?;
        Self::with_context(context)
    }

    /// Initializes a [`GpuPbrRenderer`] on top of an existing shared [`GpuContext`].
    pub fn with_context(context: Arc<GpuContext>) -> Result<Self, RenderError> {
        let adapter_summary = context.backend_label();
        let rgba32f_features = context
            .adapter
            .get_texture_format_features(wgpu::TextureFormat::Rgba32Float);
        let hdr_format = if rgba32f_features
            .allowed_usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            wgpu::TextureFormat::Rgba32Float
        } else {
            wgpu::TextureFormat::Rgba16Float
        };
        let device = context.device.clone();
        let queue = context.queue.clone();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pbr-wgsl"),
            source: wgpu::ShaderSource::Wgsl(PBR_WGSL.into()),
        });

        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr-frame-bgl"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT, size_of::<FrameUniform>() as u64),
                texture_2d_entry(1, wgpu::ShaderStages::FRAGMENT, wgpu::TextureSampleType::Float { filterable: false }),
                texture_2d_entry(2, wgpu::ShaderStages::FRAGMENT, wgpu::TextureSampleType::Float { filterable: false }),
                texture_2d_entry(3, wgpu::ShaderStages::FRAGMENT, wgpu::TextureSampleType::Depth),
            ],
        });

        let object_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr-object-bgl"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT, size_of::<ObjectUniform>() as u64),
                texture_2d_entry(1, wgpu::ShaderStages::FRAGMENT, wgpu::TextureSampleType::Float { filterable: true }),
                sampler_entry(2, wgpu::ShaderStages::FRAGMENT),
                texture_2d_entry(3, wgpu::ShaderStages::FRAGMENT, wgpu::TextureSampleType::Float { filterable: true }),
                sampler_entry(4, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let shadow_frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr-shadow-frame-bgl"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX, size_of::<FrameUniform>() as u64)],
        });
        let shadow_obj_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr-shadow-obj-bgl"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX, size_of::<ObjectUniform>() as u64)],
        });

        let main_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pbr-main-layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&object_bgl)],
            immediate_size: 0,
        });

        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pbr-shadow-layout"),
            bind_group_layouts: &[Some(&shadow_frame_bgl), Some(&shadow_obj_bgl)],
            immediate_size: 0,
        });

        let pipeline_srgb_cull = create_main_pipeline(
            &device,
            &main_layout,
            &shader,
            "fs_main",
            wgpu::TextureFormat::Rgba8Unorm,
            Some(wgpu::Face::Back),
            "pbr-srgb-cull",
        );
        let pipeline_srgb_nocull = create_main_pipeline(
            &device,
            &main_layout,
            &shader,
            "fs_main",
            wgpu::TextureFormat::Rgba8Unorm,
            None,
            "pbr-srgb-nocull",
        );
        let pipeline_hdr_cull = create_main_pipeline(
            &device,
            &main_layout,
            &shader,
            "fs_hdr",
            hdr_format,
            Some(wgpu::Face::Back),
            "pbr-hdr-cull",
        );
        let pipeline_hdr_nocull = create_main_pipeline(
            &device,
            &main_layout,
            &shader,
            "fs_hdr",
            hdr_format,
            None,
            "pbr-hdr-nocull",
        );

        let pipeline_shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pbr-shadow-pipeline"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_shadow"),
                buffers: &[Some(vertex_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let linear_repeat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pbr-linear-repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let white = RgbaTexture { width: 1, height: 1, rgba: vec![255, 255, 255, 255] };
        let default_white_srgb_view = upload_rgba_texture(&device, &queue, &white, wgpu::TextureFormat::Rgba8UnormSrgb, "default-white-srgb");
        let default_white_linear_view = upload_rgba_texture(&device, &queue, &white, wgpu::TextureFormat::Rgba8Unorm, "default-white-linear");
        let dummy_shadow = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy-shadow"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy_shadow_view = dummy_shadow.create_view(&wgpu::TextureViewDescriptor::default());

        Ok(Self {
            context,
            device,
            queue,
            adapter_summary,
            hdr_format,
            frame_bgl,
            object_bgl,
            shadow_frame_bgl,
            shadow_obj_bgl,
            pipeline_srgb_cull,
            pipeline_srgb_nocull,
            pipeline_hdr_cull,
            pipeline_hdr_nocull,
            pipeline_shadow,
            shader,
            main_layout,
            blend_pipelines: OnceLock::new(),
            linear_repeat_sampler,
            default_white_srgb_view,
            default_white_linear_view,
            dummy_shadow_view,
            ibl_cache: Mutex::new(IblCache { env: None, lut: None }),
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

    /// Human-readable description of the selected adapter and backend.
    pub fn adapter_summary(&self) -> &str {
        &self.adapter_summary
    }

    /// Renders `scene` into an 8-bit sRGB [`Framebuffer`].
    pub fn render_pbr(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
    ) -> Result<Framebuffer, RenderError> {
        validate_pbr(scene)?;
        let (w, h) = validate_dimensions(width, height)?;
        let bg = scene.background_srgb & 0x00FF_FFFF;

        if has_blend(scene) {
            // Blending happens in linear radiance, so a blended scene renders HDR and is resolved
            // on the CPU by the same rule as the software renderer.
            let scale: u32 = match scene.aa {
                AntiAlias::None => 1,
                AntiAlias::Ssaa2 => 2,
            };
            let rw = width
                .checked_mul(scale)
                .ok_or_else(|| RenderError::Unsupported("SSAA2 dimensions overflow".into()))?;
            let rh = height
                .checked_mul(scale)
                .ok_or_else(|| RenderError::Unsupported("SSAA2 dimensions overflow".into()))?;
            let _ = validate_dimensions(rw, rh)?;
            let layers = self.render_blend_layers(scene, camera, rw, rh)?;
            let mut fb =
                Framebuffer::new(w, h).map_err(|e| RenderError::Unsupported(e.to_string()))?;
            resolve_blended_display(
                &layers.radiance,
                &layers.opaque,
                &layers.coverage,
                w,
                h,
                scale as usize,
                bg,
                scene.exposure,
                fb.pixels_mut(),
            );
            return Ok(fb);
        }

        match scene.aa {
            AntiAlias::None => {
                let raw = self.render_srgb_pass(scene, camera, width, height, bg)?;
                let mut fb = Framebuffer::new(w, h)
                    .map_err(|e| RenderError::Unsupported(e.to_string()))?;
                let pixels = fb.pixels_mut();
                for (i, dst) in pixels.iter_mut().enumerate() {
                    let off = i * 4;
                    *dst = ((raw[off] as u32) << 16)
                        | ((raw[off + 1] as u32) << 8)
                        | (raw[off + 2] as u32);
                }
                Ok(fb)
            }
            AntiAlias::Ssaa2 => {
                let rw = width.checked_mul(2).ok_or_else(|| RenderError::Unsupported("SSAA2 dimensions overflow".into()))?;
                let rh = height.checked_mul(2).ok_or_else(|| RenderError::Unsupported("SSAA2 dimensions overflow".into()))?;
                let (rw_u, rh_u) = validate_dimensions(rw, rh)?;
                let hdr = self.render_hdr_pass(scene, camera, rw, rh)?;
                let mut fb = Framebuffer::new(w, h)
                    .map_err(|e| RenderError::Unsupported(e.to_string()))?;
                let pixels = fb.pixels_mut();
                let bg_ch = [(bg >> 16) & 255, (bg >> 8) & 255, bg & 255];
                for y in 0..h {
                    for x in 0..w {
                        let mut acc = [0.0f32; 3];
                        let mut covered = 0u32;
                        for sy in 0..2 {
                            for sx in 0..2 {
                                let idx = (y * 2 + sy) * rw_u + (x * 2 + sx);
                                if hdr.covered[idx] {
                                    covered += 1;
                                    acc[0] += hdr.radiance[idx][0];
                                    acc[1] += hdr.radiance[idx][1];
                                    acc[2] += hdr.radiance[idx][2];
                                }
                            }
                        }
                        pixels[y * w + x] = if covered == 0 {
                            bg
                        } else if covered == 4 {
                            encode_srgb([acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25], scene.exposure)
                        } else {
                            let mut sum = [0u32; 3];
                            for sy in 0..2 {
                                for sx in 0..2 {
                                    let idx = (y * 2 + sy) * rw_u + (x * 2 + sx);
                                    let sample = if hdr.covered[idx] {
                                        let encoded = encode_srgb(hdr.radiance[idx], scene.exposure);
                                        [(encoded >> 16) & 255, (encoded >> 8) & 255, encoded & 255]
                                    } else {
                                        bg_ch
                                    };
                                    sum[0] += sample[0];
                                    sum[1] += sample[1];
                                    sum[2] += sample[2];
                                }
                            }
                            let ch = |s: u32| (s + 2) / 4;
                            (ch(sum[0]) << 16) | (ch(sum[1]) << 8) | ch(sum[2])
                        };
                    }
                }
                debug_assert_eq!(hdr.height, rh_u);
                Ok(fb)
            }
        }
    }

    /// Renders `scene` into scene-referred linear [`HdrImage`] radiance.
    pub fn render_pbr_hdr(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
    ) -> Result<HdrImage, RenderError> {
        validate_pbr(scene)?;
        if scene.aa != AntiAlias::None {
            return Err(RenderError::Unsupported(
                "the HDR path takes one sample per pixel; AntiAlias::Ssaa2 stays on render_pbr".into(),
            ));
        }
        let _ = validate_dimensions(width, height)?;
        if has_blend(scene) {
            return self
                .render_blend_layers(scene, camera, width, height)
                .map(BlendLayers::into_hdr);
        }
        self.render_hdr_pass(scene, camera, width, height)
    }

    fn blend_pipelines(&self) -> &BlendPipelines {
        self.blend_pipelines.get_or_init(|| {
            let opaque = |cull, label| {
                create_main_pipeline(
                    &self.device,
                    &self.main_layout,
                    &self.shader,
                    "fs_hdr",
                    BLEND_HDR_FORMAT,
                    cull,
                    label,
                )
            };
            let blend = |cull, label| {
                create_blend_pipeline(&self.device, &self.main_layout, &self.shader, cull, label)
            };
            BlendPipelines {
                opaque_cull: opaque(Some(wgpu::Face::Back), "pbr-blendscene-opaque-cull"),
                opaque_nocull: opaque(None, "pbr-blendscene-opaque-nocull"),
                blend_cull: blend(Some(wgpu::Face::Back), "pbr-blend-cull"),
                blend_nocull: blend(None, "pbr-blend-nocull"),
            }
        })
    }

    /// Draws a scene with blended surfaces: opaque and mask surfaces first, then the blended
    /// triangles back to front, into a half-float radiance target and a coverage target.
    fn render_blend_layers(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
    ) -> Result<BlendLayers, RenderError> {
        let pipelines = self.blend_pipelines();
        let make_target = |format, label| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let color_tex = make_target(BLEND_HDR_FORMAT, "pbr-blendscene-target");
        let coverage_tex = make_target(BLEND_COVERAGE_FORMAT, "pbr-blend-coverage");
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let coverage_view = coverage_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let clear = wgpu::Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: -2.0,
        };
        self.execute_pass(
            scene,
            camera,
            width,
            height,
            &color_view,
            clear,
            &pipelines.opaque_cull,
            &pipelines.opaque_nocull,
            Some(BlendPass {
                coverage_view: &coverage_view,
                pipelines,
            }),
        );
        let n = width as usize * height as usize;
        let color_raw = self.readback_texture(&color_tex, width, height, 8);
        let coverage_raw = self.readback_texture(&coverage_tex, width, height, 8);
        let color: &[u16] = cast_slice(&color_raw);
        let cov: &[u16] = cast_slice(&coverage_raw);
        let mut layers = BlendLayers {
            width: width as usize,
            height: height as usize,
            radiance: vec![[0.0; 3]; n],
            opaque: vec![false; n],
            coverage: vec![0.0; n],
            depth: vec![f32::INFINITY; n],
        };
        for i in 0..n {
            let off = i * 4;
            let marker = f16_to_f32(color[off + 3]);
            layers.radiance[i] = [
                f16_to_f32(color[off]),
                f16_to_f32(color[off + 1]),
                f16_to_f32(color[off + 2]),
            ];
            layers.coverage[i] = f16_to_f32(cov[off]);
            if marker >= -1.5 && marker.is_finite() {
                layers.opaque[i] = true;
                layers.depth[i] = marker;
            }
        }
        Ok(layers)
    }

    fn render_srgb_pass(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
        bg_srgb: u32,
    ) -> Result<Vec<u8>, RenderError> {
        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr-srgb-target"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let clear = wgpu::Color {
            r: ((bg_srgb >> 16) & 255) as f64 / 255.0,
            g: ((bg_srgb >> 8) & 255) as f64 / 255.0,
            b: (bg_srgb & 255) as f64 / 255.0,
            a: 1.0,
        };
        self.execute_pass(
            scene,
            camera,
            width,
            height,
            &color_view,
            clear,
            &self.pipeline_srgb_cull,
            &self.pipeline_srgb_nocull,
            None,
        );
        Ok(self.readback_texture(&color_tex, width, height, 4))
    }

    fn render_hdr_pass(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
    ) -> Result<HdrImage, RenderError> {
        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr-hdr-target"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.hdr_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let clear = wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: -2.0 };
        self.execute_pass(
            scene,
            camera,
            width,
            height,
            &color_view,
            clear,
            &self.pipeline_hdr_cull,
            &self.pipeline_hdr_nocull,
            None,
        );

        let w = width as usize;
        let h = height as usize;
        let mut hdr = HdrImage::new(w, h)
            .map_err(|e| RenderError::Unsupported(e.to_string()))?;

        match self.hdr_format {
            wgpu::TextureFormat::Rgba32Float => {
                let raw = self.readback_texture(&color_tex, width, height, 16);
                let floats: &[f32] = cast_slice(&raw);
                for i in 0..w * h {
                    let off = i * 4;
                    let a = floats[off + 3];
                    if a >= -1.5 && a.is_finite() {
                        hdr.covered[i] = true;
                        hdr.radiance[i] = [floats[off], floats[off + 1], floats[off + 2]];
                        hdr.depth[i] = a;
                    }
                }
            }
            wgpu::TextureFormat::Rgba16Float => {
                let raw = self.readback_texture(&color_tex, width, height, 8);
                let halves: &[u16] = cast_slice(&raw);
                for i in 0..w * h {
                    let off = i * 4;
                    let a = f16_to_f32(halves[off + 3]);
                    if a >= -1.5 && a.is_finite() {
                        hdr.covered[i] = true;
                        hdr.radiance[i] = [
                            f16_to_f32(halves[off]),
                            f16_to_f32(halves[off + 1]),
                            f16_to_f32(halves[off + 2]),
                        ];
                        hdr.depth[i] = a;
                    }
                }
            }
            other => {
                return Err(RenderError::Unsupported(format!("unexpected HDR format {other:?}")));
            }
        }
        Ok(hdr)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_pass(
        &self,
        scene: &PbrScene,
        camera: &Camera,
        width: u32,
        height: u32,
        color_view: &wgpu::TextureView,
        clear_color: wgpu::Color,
        cull_pipeline: &wgpu::RenderPipeline,
        nocull_pipeline: &wgpu::RenderPipeline,
        blend: Option<BlendPass<'_>>,
    ) {
        let (env_view, lut_view) = self.ensure_ibl_views(scene);
        let to_light = scene.light.to_light.normalize_recip();
        let light_space = scene.shadow.as_ref().map(|s| LightSpace::new(s, to_light));
        let (z_min, z_max) = shadow_z_bounds(scene, light_space.as_ref());

        let frame_uniform = build_frame_uniform(scene, camera, width, height, to_light, light_space.as_ref(), z_min, z_max);
        let frame_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pbr-frame-uniform"),
            contents: cast_slice(&[frame_uniform]),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let prepared = self.prepare_objects(scene);

        let shadow_view_owned = if let (Some(s), Some(_)) = (&scene.shadow, &light_space) {
            let map_size = s.map_size as u32;
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pbr-shadow-map"),
                size: wgpu::Extent3d { width: map_size, height: map_size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            Some(tex.create_view(&wgpu::TextureViewDescriptor::default()))
        } else {
            None
        };

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pbr-encoder"),
        });

        if let Some(shadow_view) = &shadow_view_owned {
            let shadow_frame_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pbr-shadow-frame-bg"),
                layout: &self.shadow_frame_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: frame_buf.as_entire_binding() }],
            });
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr-shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: shadow_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&self.pipeline_shadow);
            rpass.set_bind_group(0, &shadow_frame_bg, &[]);
            for obj in &prepared {
                if !obj.casts_shadow || obj.blend || obj.index_count == 0 {
                    continue;
                }
                rpass.set_bind_group(1, &obj.shadow_bg, &[]);
                rpass.set_vertex_buffer(0, obj.vb.slice(..));
                rpass.set_index_buffer(obj.ib.slice(..), wgpu::IndexFormat::Uint32);
                rpass.draw_indexed(0..obj.index_count, 0, 0..1);
            }
        }

        let shadow_bind_view = shadow_view_owned.as_ref().unwrap_or(&self.dummy_shadow_view);
        let frame_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pbr-frame-bg"),
            layout: &self.frame_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: frame_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&env_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&lut_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(shadow_bind_view) },
            ],
        });

        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr-depth"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr-main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear_color), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            for obj in &prepared {
                if obj.blend || obj.index_count == 0 {
                    continue;
                }
                let pipe = if obj.double_sided { nocull_pipeline } else { cull_pipeline };
                rpass.set_pipeline(pipe);
                rpass.set_bind_group(0, &frame_bg, &[]);
                rpass.set_bind_group(1, &obj.bg, &[]);
                rpass.set_vertex_buffer(0, obj.vb.slice(..));
                rpass.set_index_buffer(obj.ib.slice(..), wgpu::IndexFormat::Uint32);
                rpass.draw_indexed(0..obj.index_count, 0, 0..1);
            }
        }

        if let Some(bp) = blend {
            self.encode_blend_pass(
                &mut encoder,
                scene,
                camera,
                &prepared,
                &frame_bg,
                color_view,
                &depth_view,
                &bp,
            );
        }

        gpu::submit(&self.queue, std::iter::once(encoder.finish()));
        gpu::wait_idle(&self.device);
    }

    /// Draws the `Coverage::Blend` triangles in [`blend_draw_order`], each run of consecutive
    /// triangles from one object as one indexed draw, over the opaque color and depth.
    #[allow(clippy::too_many_arguments)]
    fn encode_blend_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scene: &PbrScene,
        camera: &Camera,
        prepared: &[PreparedObject],
        frame_bg: &wgpu::BindGroup,
        color_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        bp: &BlendPass<'_>,
    ) {
        // Per object, its triangles in global draw order; and the runs that interleave objects.
        let mut sorted: Vec<Vec<u32>> = vec![Vec::new(); prepared.len()];
        let mut runs: Vec<(usize, u32, u32)> = Vec::new();
        for (oi, ti) in blend_draw_order(scene.objects, camera.position, camera.forward()) {
            let Some(tri) = prepared[oi].triangles[ti] else {
                continue;
            };
            let first = (sorted[oi].len() / 3) as u32;
            sorted[oi].extend_from_slice(&tri);
            match runs.last_mut() {
                Some((last, _, count)) if *last == oi => *count += 1,
                _ => runs.push((oi, first, 1)),
            }
        }
        let index_buffers: Vec<Option<wgpu::Buffer>> = sorted
            .iter()
            .map(|idx| {
                (!idx.is_empty()).then(|| {
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("pbr-blend-sorted-ib"),
                            contents: cast_slice(idx),
                            usage: wgpu::BufferUsages::INDEX,
                        })
                })
            })
            .collect();
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pbr-blend-pass"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: bp.coverage_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        for (oi, first, count) in runs {
            let (obj, Some(ib)) = (&prepared[oi], &index_buffers[oi]) else {
                continue;
            };
            let pipe = if obj.double_sided {
                &bp.pipelines.blend_nocull
            } else {
                &bp.pipelines.blend_cull
            };
            rpass.set_pipeline(pipe);
            rpass.set_bind_group(0, frame_bg, &[]);
            rpass.set_bind_group(1, &obj.bg, &[]);
            rpass.set_vertex_buffer(0, obj.vb.slice(..));
            rpass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
            rpass.draw_indexed(first * 3..(first + count) * 3, 0, 0..1);
        }
    }

    fn ensure_ibl_views(&self, scene: &PbrScene) -> (wgpu::TextureView, wgpu::TextureView) {
        let mut cache = self.ibl_cache.lock().unwrap_or_else(|e| e.into_inner());
        let env_view = match &cache.env {
            Some((arc, view)) if Arc::ptr_eq(arc, &scene.image.env) => view.clone(),
            _ => {
                let view = upload_env_texture(&self.device, &self.queue, &scene.image.env);
                cache.env = Some((Arc::clone(&scene.image.env), view.clone()));
                view
            }
        };
        let lut_view = match &cache.lut {
            Some((arc, view)) if Arc::ptr_eq(arc, &scene.image.lut) => view.clone(),
            _ => {
                let view = upload_lut_texture(&self.device, &self.queue, &scene.image.lut);
                cache.lut = Some((Arc::clone(&scene.image.lut), view.clone()));
                view
            }
        };
        (env_view, lut_view)
    }

    fn prepare_objects(&self, scene: &PbrScene) -> Vec<PreparedObject> {
        let mut tex_cache: HashMap<(usize, usize, u32, u32, bool), wgpu::TextureView> = HashMap::new();
        let mut out = Vec::with_capacity(scene.objects.len());

        for obj in scene.objects {
            let (vb, ib, index_count, triangles) = upload_mesh(&self.device, obj);
            let cutoff = match obj.material.coverage {
                Coverage::Mask { cutoff } => cutoff,
                Coverage::Opaque | Coverage::BlendAsOpaque | Coverage::Blend => -1.0,
            };
            let ubo = ObjectUniform {
                model: transpose_mat4(&obj.model),
                normal_mat: transpose_normal_mat4(&obj.model),
                base_color: [
                    obj.material.base_color[0],
                    obj.material.base_color[1],
                    obj.material.base_color[2],
                    obj.material.alpha,
                ],
                pbr_factors: [obj.material.metallic, obj.material.roughness, cutoff, 0.0],
                emissive: [
                    obj.material.emissive[0],
                    obj.material.emissive[1],
                    obj.material.emissive[2],
                    0.0,
                ],
            };
            let ubo_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("pbr-obj-ubo"),
                contents: cast_slice(&[ubo]),
                usage: wgpu::BufferUsages::UNIFORM,
            });

            let base_view = match &obj.material.base_color_tex {
                Some(tex) => {
                    let key = (tex.rgba.as_ptr() as usize, tex.rgba.len(), tex.width, tex.height, true);
                    tex_cache
                        .entry(key)
                        .or_insert_with(|| {
                            upload_rgba_texture(
                                &self.device,
                                &self.queue,
                                tex,
                                wgpu::TextureFormat::Rgba8UnormSrgb,
                                "base-color",
                            )
                        })
                        .clone()
                }
                None => self.default_white_srgb_view.clone(),
            };

            let mr_view = match &obj.material.metallic_roughness_tex {
                Some(tex) => {
                    let key = (tex.rgba.as_ptr() as usize, tex.rgba.len(), tex.width, tex.height, false);
                    tex_cache
                        .entry(key)
                        .or_insert_with(|| {
                            upload_rgba_texture(
                                &self.device,
                                &self.queue,
                                tex,
                                wgpu::TextureFormat::Rgba8Unorm,
                                "metallic-roughness",
                            )
                        })
                        .clone()
                }
                None => self.default_white_linear_view.clone(),
            };

            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pbr-obj-bg"),
                layout: &self.object_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubo_buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&base_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear_repeat_sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&mr_view) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.linear_repeat_sampler) },
                ],
            });
            let shadow_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pbr-shadow-obj-bg"),
                layout: &self.shadow_obj_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: ubo_buf.as_entire_binding() }],
            });

            out.push(PreparedObject {
                vb,
                ib,
                index_count,
                bg,
                shadow_bg,
                double_sided: obj.material.double_sided,
                casts_shadow: obj.casts_shadow,
                blend: obj.material.coverage.is_blend(),
                triangles,
            });
        }
        out
    }

    fn readback_texture(&self, texture: &wgpu::Texture, width: u32, height: u32, bpp: u32) -> Vec<u8> {
        let unpadded = width * bpp;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = unpadded.div_ceil(align) * align;
        let buf_size = (padded as u64) * (height as u64);

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pbr-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pbr-copy-readback"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        gpu::submit(&self.queue, std::iter::once(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        gpu::wait_idle(&self.device);
        rx.recv().expect("readback channel").expect("map_async failed");

        let mapped = slice.get_mapped_range().expect("the buffer is mapped");
        let mut out = Vec::with_capacity((unpadded * height) as usize);
        for row in 0..height as usize {
            let start = row * padded as usize;
            out.extend_from_slice(&mapped[start..start + unpadded as usize]);
        }
        drop(mapped);
        staging.unmap();
        out
    }
}

struct PreparedObject {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    index_count: u32,
    bg: wgpu::BindGroup,
    shadow_bg: wgpu::BindGroup,
    double_sided: bool,
    casts_shadow: bool,
    /// `Coverage::Blend`: skipped by the shadow and opaque draws, drawn by the blend pass.
    blend: bool,
    /// For each source triangle, its three entries in `vb`; `None` when the upload dropped it.
    triangles: Vec<Option<[u32; 3]>>,
}

/// A blended scene read back from the GPU: per pixel, the radiance (premultiplied over black where
/// no opaque surface landed), whether an opaque or mask surface landed, the blend coverage and depth.
struct BlendLayers {
    width: usize,
    height: usize,
    radiance: Vec<[f32; 3]>,
    opaque: Vec<bool>,
    coverage: Vec<f32>,
    depth: Vec<f32>,
}

impl BlendLayers {
    /// The same layout `Renderer::render_pbr_hdr` returns for a blended scene.
    fn into_hdr(self) -> HdrImage {
        let n = self.radiance.len();
        let mut hdr = HdrImage {
            width: self.width,
            height: self.height,
            radiance: self.radiance,
            covered: vec![false; n],
            depth: self.depth,
        };
        for i in 0..n {
            hdr.covered[i] = self.opaque[i] || self.coverage[i] > 0.0;
            if !hdr.covered[i] {
                hdr.radiance[i] = [0.0; 3];
            }
        }
        hdr
    }
}

fn has_blend(scene: &PbrScene) -> bool {
    scene.objects.iter().any(|o| o.material.coverage.is_blend())
}

fn validate_dimensions(width: u32, height: u32) -> Result<(usize, usize), RenderError> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || w.checked_mul(h).is_none() {
        return Err(RenderError::Unsupported(format!("image size {width}x{height} is invalid")));
    }
    Ok((w, h))
}

fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages, min_size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(min_size),
        },
        count: None,
    }
}

fn texture_2d_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    sample_type: wgpu::TextureSampleType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: size_of::<GpuVertex>() as wgpu::BufferAddress,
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
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x2,
            },
        ],
    }
}

fn create_main_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    fs_entry: &str,
    format: wgpu::TextureFormat,
    cull_mode: Option<wgpu::Face>,
    label: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(vertex_layout())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Source-over in linear radiance: `BlendState::ALPHA_BLENDING` on the radiance target with the alpha
/// channel masked off (it carries the opaque depth marker), and on the coverage target. Depth is
/// tested but not written.
fn create_blend_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    cull_mode: Option<wgpu::Face>,
    label: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: &[Some(vertex_layout())],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_hdr_blend"),
            targets: &[
                Some(wgpu::ColorTargetState {
                    format: BLEND_HDR_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::COLOR,
                }),
                Some(wgpu::ColorTargetState {
                    format: BLEND_COVERAGE_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                }),
            ],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn upload_mesh(
    device: &wgpu::Device,
    obj: &PbrObject,
) -> (wgpu::Buffer, wgpu::Buffer, u32, Vec<Option<[u32; 3]>>) {
    let mesh = obj.mesh;
    let has_uv = mesh.uvs.len() == mesh.positions.len();
    let mut triangles: Vec<Option<[u32; 3]>> = Vec::with_capacity(mesh.triangles.len());
    let (vertices, indices): (Vec<GpuVertex>, Vec<u32>) = if mesh.normals.is_empty() {
        let mut verts = Vec::with_capacity(mesh.triangles.len() * 3);
        let mut idx = Vec::with_capacity(mesh.triangles.len() * 3);
        for t in &mesh.triangles {
            let p0 = mesh.positions[t[0] as usize];
            let p1 = mesh.positions[t[1] as usize];
            let p2 = mesh.positions[t[2] as usize];
            let n = (p1 - p0).cross(p2 - p0);
            let len = n.length();
            if len <= 0.0 || !len.is_finite() {
                triangles.push(None);
                continue;
            }
            let n = n * (1.0 / len);
            let base = verts.len() as u32;
            for &vi in t {
                let p = mesh.positions[vi as usize];
                let uv = if has_uv { mesh.uvs[vi as usize] } else { [0.0, 0.0] };
                verts.push(GpuVertex {
                    position: [p.x, p.y, p.z],
                    normal: [n.x, n.y, n.z],
                    uv,
                });
            }
            idx.extend_from_slice(&[base, base + 1, base + 2]);
            triangles.push(Some([base, base + 1, base + 2]));
        }
        (verts, idx)
    } else {
        let mut verts = Vec::with_capacity(mesh.positions.len());
        for i in 0..mesh.positions.len() {
            let p = mesh.positions[i];
            let n = mesh.normals[i];
            let uv = if has_uv { mesh.uvs[i] } else { [0.0, 0.0] };
            verts.push(GpuVertex {
                position: [p.x, p.y, p.z],
                normal: [n.x, n.y, n.z],
                uv,
            });
        }
        let mut idx = Vec::with_capacity(mesh.triangles.len() * 3);
        for t in &mesh.triangles {
            idx.extend_from_slice(t);
            triangles.push(Some(*t));
        }
        (verts, idx)
    };

    let index_count = indices.len() as u32;
    let vb_data: &[u8] = if vertices.is_empty() { &[0; 32] } else { cast_slice(&vertices) };
    let ib_data: &[u8] = if indices.is_empty() { &[0; 4] } else { cast_slice(&indices) };
    let vb = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("pbr-vb"),
        contents: vb_data,
        usage: wgpu::BufferUsages::VERTEX,
    });
    let ib = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("pbr-ib"),
        contents: ib_data,
        usage: wgpu::BufferUsages::INDEX,
    });
    (vb, ib, index_count, triangles)
}

fn upload_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &RgbaTexture,
    format: wgpu::TextureFormat,
    label: &str,
) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: tex.width, height: tex.height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &tex.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(tex.width * 4),
            rows_per_image: Some(tex.height),
        },
        wgpu::Extent3d { width: tex.width, height: tex.height, depth_or_array_layers: 1 },
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn upload_env_texture(device: &wgpu::Device, queue: &wgpu::Queue, env: &EnvMap) -> wgpu::TextureView {
    let (w, h, mips_count, data): (u32, u32, u32, Vec<[f32; 4]>) = if let Some(c) = env.constant_color() {
        (1, 1, 1, vec![[c[0], c[1], c[2], 1.0]])
    } else {
        let w = env.width() as u32;
        let h = env.height() as u32;
        let mips = env.mips();
        let m_count = mips.len() as u32;
        let mut pixels = Vec::with_capacity((w * h * m_count) as usize);
        for mip in mips {
            for px in mip {
                pixels.push([px[0], px[1], px[2], 1.0]);
            }
        }
        (w, h, m_count, pixels)
    };
    let atlas_h = h * mips_count;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pbr-env-atlas"),
        size: wgpu::Extent3d { width: w, height: atlas_h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        cast_slice(&data),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 16),
            rows_per_image: Some(atlas_h),
        },
        wgpu::Extent3d { width: w, height: atlas_h, depth_or_array_layers: 1 },
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn upload_lut_texture(device: &wgpu::Device, queue: &wgpu::Queue, lut: &BrdfLut) -> wgpu::TextureView {
    let s = lut.size() as u32;
    let scale = lut.scale();
    let bias = lut.bias();
    let mut pixels = Vec::with_capacity((s * s) as usize);
    for i in 0..(s * s) as usize {
        pixels.push([scale[i], bias[i], 0.0, 1.0]);
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pbr-brdf-lut"),
        size: wgpu::Extent3d { width: s, height: s, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        cast_slice(&pixels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(s * 16),
            rows_per_image: Some(s),
        },
        wgpu::Extent3d { width: s, height: s, depth_or_array_layers: 1 },
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn shadow_z_bounds(scene: &PbrScene, light_space: Option<&LightSpace>) -> (f32, f32) {
    let Some(ls) = light_space else {
        return (-1.0, 1.0);
    };
    let mut z_min = f32::INFINITY;
    let mut z_max = f32::NEG_INFINITY;
    for obj in scene
        .objects
        .iter()
        .filter(|o| o.casts_shadow && !o.material.coverage.is_blend())
    {
        for &p in &obj.mesh.positions {
            let w = obj.model.transform_point3(p);
            let d = (w - ls.centre).dot(ls.forward);
            z_min = z_min.min(d);
            z_max = z_max.max(d);
        }
    }
    if !z_min.is_finite() || !z_max.is_finite() {
        (-1.0, 1.0)
    } else {
        (z_min - 1.0, z_max + 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_frame_uniform(
    scene: &PbrScene,
    camera: &Camera,
    width: u32,
    height: u32,
    to_light: Vec3,
    light_space: Option<&LightSpace>,
    z_min: f32,
    z_max: f32,
) -> FrameUniform {
    let vp = camera.view_proj();
    let hemi_up = scene.image.hemisphere.up.normalize_recip();
    let env_const = scene.image.env.constant_color();
    let env_is_const = if env_const.is_some() { 1.0 } else { 0.0 };
    let env_c = env_const.unwrap_or([0.0, 0.0, 0.0]);
    let env_mips = scene.image.env.mips().len().max(1) as f32;

    let (shadow_enabled, shadow_centre, shadow_right, shadow_up, shadow_fwd, shadow_bias) =
        match (&scene.shadow, light_space) {
            (Some(s), Some(ls)) => {
                let texel_scale = 2.0 * s.focus_radius / s.map_size as f32;
                let reach = s.bias_const_texels + scene.pcf_radius as f32;
                (
                    1.0,
                    [ls.centre.x, ls.centre.y, ls.centre.z, ls.inv_radius],
                    [ls.right.x, ls.right.y, ls.right.z, ls.size],
                    [ls.up.x, ls.up.y, ls.up.z, texel_scale],
                    [ls.forward.x, ls.forward.y, ls.forward.z, reach],
                    [s.bias_slope, s.max_slope, z_min, z_max],
                )
            }
            _ => (0.0, [0.0; 4], [0.0, 0.0, 0.0, 1.0], [0.0; 4], [0.0; 4], [0.0, 0.0, -1.0, 1.0]),
        };

    FrameUniform {
        view_proj: transpose_mat4(&vp),
        eye_pos: [camera.position.x, camera.position.y, camera.position.z, scene.exposure],
        light_dir: [to_light.x, to_light.y, to_light.z, scene.image.intensity],
        light_color: [scene.light.color[0], scene.light.color[1], scene.light.color[2], env_is_const],
        hemi_up: [hemi_up.x, hemi_up.y, hemi_up.z, env_mips],
        hemi_sky: [
            scene.image.hemisphere.sky[0],
            scene.image.hemisphere.sky[1],
            scene.image.hemisphere.sky[2],
            scene.image.env.width() as f32,
        ],
        hemi_ground: [
            scene.image.hemisphere.ground[0],
            scene.image.hemisphere.ground[1],
            scene.image.hemisphere.ground[2],
            scene.image.env.height() as f32,
        ],
        env_const: [env_c[0], env_c[1], env_c[2], scene.image.lut.size() as f32],
        viewport: [width as f32, height as f32, shadow_enabled, scene.pcf_radius as f32],
        shadow_centre,
        shadow_right,
        shadow_up,
        shadow_fwd,
        shadow_bias,
    }
}

fn transpose_mat4(m: &Mat4) -> [[f32; 4]; 4] {
    let mut cols = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            cols[c][r] = m.m[r][c];
        }
    }
    cols
}

fn transpose_normal_mat4(m: &Mat4) -> [[f32; 4]; 4] {
    [
        [m.m[0][0], m.m[1][0], m.m[2][0], 0.0],
        [m.m[0][1], m.m[1][1], m.m[2][1], 0.0],
        [m.m[0][2], m.m[1][2], m.m[2][2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

use foundation::f16::f16_to_f32;
