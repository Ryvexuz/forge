//! Direct `wgpu::Surface<'static>` swapchain presenter for RGBA8 studio framebuffers.

use std::num::NonZeroIsize;

use crate::{BackendKind, GpuError, SURFACE_BLIT_WGSL, WGPU_INIT_LOCK, backend_from_wgpu};

/// Swapchain presenter blitting CPU/GPU `RGBA8` framebuffers to a native window surface
/// via a WGSL fullscreen textured-triangle render pipeline (`surface_blit.wgsl`).
pub struct SurfacePresenter {
    backend: BackendKind,
    adapter_name: String,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    src_tex: wgpu::Texture,
    src_view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    src_format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    upload_scratch: Vec<u8>,
}

impl SurfacePresenter {
    /// Creates a `wgpu::Surface<'static>` swapchain presenter bound to a Win32 `HWND` / `HINSTANCE`.
    ///
    /// # Safety / Validity
    /// `hwnd` must refer to a live Win32 window whose lifetime outlives this `SurfacePresenter`.
    pub fn from_win32_hwnd(
        hwnd: isize,
        hinstance: isize,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        #[cfg(not(windows))]
        {
            let _ = (hwnd, hinstance, width, height);
            return Err(GpuError::InvalidInput(
                "Win32 SurfacePresenter requires Windows".to_owned(),
            ));
        }
        #[cfg(windows)]
        {
            let Some(hwnd_nz) = NonZeroIsize::new(hwnd) else {
                return Err(GpuError::InvalidInput("Win32 HWND must be non-zero".to_owned()));
            };
            let mut handle = wgpu::rwh::Win32WindowHandle::new(hwnd_nz);
            handle.hinstance = NonZeroIsize::new(hinstance);
            let raw_window = wgpu::rwh::RawWindowHandle::Win32(handle);
            let raw_display =
                wgpu::rwh::RawDisplayHandle::Windows(wgpu::rwh::WindowsDisplayHandle::new());
            // SAFETY: Caller passes a live Win32 HWND that outlives the returned SurfacePresenter.
            unsafe { Self::from_raw_handles(raw_display, raw_window, width, height) }
        }
    }

    /// Creates a `SurfacePresenter` from raw `raw-window-handle` (`wgpu::rwh`) display and window handles.
    ///
    /// # Safety
    /// Both `raw_display_handle` and `raw_window_handle` must remain valid for the lifetime of the presenter.
    pub unsafe fn from_raw_handles(
        raw_display_handle: wgpu::rwh::RawDisplayHandle,
        raw_window_handle: wgpu::rwh::RawWindowHandle,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(format!(
                "surface dimensions must be > 0 (got {width}x{height})"
            )));
        }

        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let env_backends = wgpu::Backends::from_env();
        let backends =
            env_backends.unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL);
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });

        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle,
            raw_window_handle,
        };
        let surface = unsafe { instance.create_surface_unsafe(target) }
            .map_err(|e| GpuError::RequestDevice(format!("create_surface failed: {e}")))?;

        let fallback_err_kind = if env_backends == Some(wgpu::Backends::DX12) {
            BackendKind::Dx12
        } else {
            BackendKind::Vulkan
        };
        let adapter = pick_surface_adapter(&instance, &surface, env_backends, backends)
            .ok_or(GpuError::NoAdapter(fallback_err_kind))?;

        let info = adapter.get_info();
        let backend = backend_from_wgpu(info.backend).unwrap_or(fallback_err_kind);

        let caps = surface.get_capabilities(&adapter);
        if caps.formats.is_empty() || caps.present_modes.is_empty() {
            return Err(GpuError::InvalidInput(
                "surface reported no supported formats or present modes".to_owned(),
            ));
        }

        // Prefer non-sRGB BGRA8/RGBA8 when available so RGBA8 UI/VisBuffer values display 1:1.
        // If only an sRGB swapchain format is exposed, tag the upload texture as Rgba8UnormSrgb
        // so sRGB->linear->sRGB round-trips identically.
        let surface_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let src_format = if surface_format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let present_mode = [
            wgpu::PresentMode::Mailbox,
            wgpu::PresentMode::Immediate,
            wgpu::PresentMode::Fifo,
        ]
        .into_iter()
        .find(|m| caps.present_modes.contains(m))
        .unwrap_or(caps.present_modes[0]);
        let alpha_mode = caps
            .alpha_modes
            .iter()
            .copied()
            .find(|m| *m == wgpu::CompositeAlphaMode::Opaque)
            .unwrap_or(caps.alpha_modes[0]);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("broadsword-surface-presenter"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuError::RequestDevice(e.to_string()))?;

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width,
            height,
            present_mode,
            alpha_mode,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &config);

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("surface_blit.wgsl"),
            source: wgpu::ShaderSource::Wgsl(SURFACE_BLIT_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surface-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("surface-blit-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("surface-blit-pipeline"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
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
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("surface-blit-sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let (src_tex, src_view, bind_group) =
            create_source_texture(&device, &bgl, &sampler, src_format, width, height);

        if let Some(err) = pollster::block_on(device.pop_error_scope()) {
            return Err(GpuError::InvalidInput(format!(
                "surface presenter pipeline validation failed: {err}"
            )));
        }

        Ok(Self {
            backend,
            adapter_name: info.name,
            surface,
            device,
            queue,
            config,
            pipeline,
            bgl,
            sampler,
            src_tex,
            src_view,
            bind_group,
            src_format,
            width,
            height,
            upload_scratch: Vec::new(),
        })
    }

    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    #[must_use]
    pub const fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Reconfigures the swapchain and backing upload texture for a new client size.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidInput(format!(
                "surface resize dimensions must be > 0 (got {width}x{height})"
            )));
        }
        if width == self.width && height == self.height {
            return Ok(());
        }
        self.width = width;
        self.height = height;
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        let (src_tex, src_view, bind_group) = create_source_texture(
            &self.device,
            &self.bgl,
            &self.sampler,
            self.src_format,
            width,
            height,
        );
        self.src_tex = src_tex;
        self.src_view = src_view;
        self.bind_group = bind_group;
        Ok(())
    }

    /// Uploads tight row-major `RGBA8` pixels and presents to the swapchain via WGSL blit.
    pub fn present_rgba8(&mut self, rgba8: &[u8], width: u32, height: u32) -> Result<(), GpuError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| GpuError::InvalidInput("framebuffer size overflow".to_owned()))?;
        if width == 0 || height == 0 || rgba8.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "present_rgba8 expected {expected} bytes for {width}x{height}, got {}",
                rgba8.len()
            )));
        }
        if width != self.width || height != self.height {
            self.resize(width, height)?;
        }

        let unpadded = (width as usize) * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let padded = unpadded.div_ceil(align) * align;
        let upload_bytes: &[u8] = if padded == unpadded {
            rgba8
        } else {
            self.upload_scratch.resize(padded * (height as usize), 0);
            for row in 0..(height as usize) {
                let src = &rgba8[row * unpadded..(row + 1) * unpadded];
                let dst = &mut self.upload_scratch[row * padded..row * padded + unpadded];
                dst.copy_from_slice(src);
            }
            &self.upload_scratch
        };

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            upload_bytes,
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

        let frame = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.config);
                self.surface
                    .get_current_texture()
                    .map_err(|e| GpuError::BufferMap(format!("surface acquire failed: {e}")))?
            }
            Err(e) => {
                return Err(GpuError::BufferMap(format!("surface acquire failed: {e}")));
            }
        };

        let target_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("surface-blit-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("surface-blit-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        Ok(())
    }
}

fn create_source_texture(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView, wgpu::BindGroup) {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("surface-blit-src"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("surface-blit-bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (tex, view, bg)
}

fn pick_surface_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
    env_backends: Option<wgpu::Backends>,
    backends: wgpu::Backends,
) -> Option<wgpu::Adapter> {
    let env_adapter_name = std::env::var("WGPU_ADAPTER_NAME")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let adapters: Vec<wgpu::Adapter> = instance
        .enumerate_adapters(backends)
        .into_iter()
        .filter(|a| a.is_surface_supported(surface))
        .collect();

    if let Some(ref needle) = env_adapter_name {
        if let Some(found) = adapters
            .iter()
            .find(|a| a.get_info().name.to_ascii_lowercase().contains(needle))
            .cloned()
        {
            return Some(found);
        }
        if let Some(fallback) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(surface),
            force_fallback_adapter: true,
        })) {
            if fallback.get_info().name.to_ascii_lowercase().contains(needle) {
                return Some(fallback);
            }
        }
    }

    if env_backends.is_some() {
        let best = adapters
            .iter()
            .max_by_key(|a| match a.get_info().device_type {
                wgpu::DeviceType::DiscreteGpu => 4_u8,
                wgpu::DeviceType::IntegratedGpu => 3_u8,
                wgpu::DeviceType::VirtualGpu => 2_u8,
                wgpu::DeviceType::Other => 1_u8,
                wgpu::DeviceType::Cpu => 0_u8,
            })
            .cloned();
        if best.is_some() {
            return best;
        }
    } else if let Some(vk_hw) = adapters
        .iter()
        .filter(|a| a.get_info().backend == wgpu::Backend::Vulkan)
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
        })
        .cloned()
    {
        return Some(vk_hw);
    }

    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: Some(surface),
        force_fallback_adapter: false,
    }))
    .or_else(|| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(surface),
            force_fallback_adapter: true,
        }))
    })
}
