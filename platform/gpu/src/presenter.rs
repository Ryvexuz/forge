//! Direct `wgpu::Surface<'static>` swapchain presenter for RGBA8 studio framebuffers.

use std::ffi::c_void;
#[cfg(windows)]
use std::num::NonZeroIsize;
use std::ptr::NonNull;
use std::sync::Arc;

use wgpu::rwh;

use crate::{
    AdapterSummary, BackendKind, GpuContext, GpuContextOptions, GpuDevice, GpuError,
    SURFACE_BLIT_WGSL, shared_context,
};

/// Borrowed native handles. The host retains ownership of the window and display.
#[derive(Debug, Clone, Copy)]
pub enum NativeSurfaceTarget {
    Win32 {
        hwnd: isize,
        hinstance: isize,
    },
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
    Xlib {
        display: *mut c_void,
        window: u64,
        screen: i32,
    },
}

impl NativeSurfaceTarget {
    pub(crate) fn raw(self) -> Result<(rwh::RawDisplayHandle, rwh::RawWindowHandle), GpuError> {
        let non_null = |ptr, name| {
            NonNull::new(ptr).ok_or_else(|| GpuError::InvalidInput(format!("null {name}")))
        };
        match self {
            #[cfg(windows)]
            Self::Win32 { hwnd, hinstance } => {
                let hwnd = NonZeroIsize::new(hwnd)
                    .ok_or_else(|| GpuError::InvalidInput("Win32 HWND must be non-zero".into()))?;
                let mut handle = rwh::Win32WindowHandle::new(hwnd);
                handle.hinstance = NonZeroIsize::new(hinstance);
                Ok((rwh::WindowsDisplayHandle::new().into(), handle.into()))
            }
            #[cfg(not(windows))]
            Self::Win32 { .. } => Err(GpuError::InvalidInput(
                "Win32 SurfacePresenter requires Windows".into(),
            )),
            Self::Wayland { display, surface } => Ok((
                rwh::WaylandDisplayHandle::new(non_null(display, "wl_display")?).into(),
                rwh::WaylandWindowHandle::new(non_null(surface, "wl_surface")?).into(),
            )),
            Self::Xlib {
                display,
                window,
                screen,
            } => {
                if window == 0 || screen < 0 {
                    return Err(GpuError::InvalidInput(
                        "invalid Xlib window or screen".into(),
                    ));
                }
                #[cfg(any(windows, target_pointer_width = "32"))]
                let window = u32::try_from(window)
                    .map_err(|_| GpuError::InvalidInput("Xlib window ID overflow".into()))?;
                Ok((
                    rwh::XlibDisplayHandle::new(Some(non_null(display, "X display")?), screen)
                        .into(),
                    rwh::XlibWindowHandle::new(window).into(),
                ))
            }
        }
    }
}

fn choose_present_mode(
    modes: &[wgpu::PresentMode],
    requested: Option<&str>,
) -> Result<wgpu::PresentMode, GpuError> {
    use wgpu::PresentMode::{Fifo, Immediate, Mailbox};
    if let Some(value) = requested {
        let mode = match value.trim().to_ascii_lowercase().as_str() {
            "fifo" => Fifo,
            "mailbox" => Mailbox,
            "immediate" => Immediate,
            _ => {
                return Err(GpuError::InvalidInput(format!(
                    "invalid FORGE_PRESENT_MODE={value}"
                )));
            }
        };
        return modes
            .contains(&mode)
            .then_some(mode)
            .ok_or_else(|| GpuError::InvalidInput(format!("surface does not support {mode:?}")));
    }
    [Mailbox, Immediate, Fifo]
        .into_iter()
        .find(|m| modes.contains(m))
        .or_else(|| modes.first().copied())
        .ok_or_else(|| GpuError::InvalidInput("surface has no present modes".into()))
}

pub(crate) fn choose_alpha_mode(
    modes: &[wgpu::CompositeAlphaMode],
    prefer_premultiplied: bool,
) -> Result<wgpu::CompositeAlphaMode, GpuError> {
    use wgpu::CompositeAlphaMode::{Opaque, PreMultiplied};
    modes
        .iter()
        .copied()
        .find(|m| *m == Opaque)
        .or_else(|| {
            (prefer_premultiplied && modes.contains(&PreMultiplied)).then_some(PreMultiplied)
        })
        .or_else(|| modes.first().copied())
        .ok_or_else(|| GpuError::InvalidInput("surface has no alpha modes".into()))
}

/// Swapchain presenter blitting CPU/GPU `RGBA8` framebuffers to a native window surface
/// via a WGSL fullscreen textured-triangle render pipeline (`surface_blit.wgsl`).
pub struct SurfacePresenter {
    ctx: Arc<GpuContext>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    blit: BlitPipeline,
    skipped_frames: u64,
    readback: Option<FrameReadback>,
}

impl SurfacePresenter {
    /// Creates a `wgpu::Surface<'static>` swapchain presenter bound to a Win32 `HWND` / `HINSTANCE`,
    /// sharing the process-wide [`GpuContext`] when surface-compatible.
    ///
    /// # Safety / Validity
    /// `hwnd` must refer to a live Win32 window whose lifetime outlives this `SurfacePresenter`.
    pub fn from_win32_hwnd(
        hwnd: isize,
        hinstance: isize,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        Self::from_win32_hwnd_inner(None, hwnd, hinstance, width, height)
    }

    /// Creates a `wgpu::Surface<'static>` swapchain presenter bound to a Win32 `HWND` / `HINSTANCE`
    /// using an explicit shared [`GpuContext`].
    pub fn from_win32_hwnd_with_context(
        ctx: Arc<GpuContext>,
        hwnd: isize,
        hinstance: isize,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        Self::from_win32_hwnd_inner(Some(ctx), hwnd, hinstance, width, height)
    }

    fn from_win32_hwnd_inner(
        ctx: Option<Arc<GpuContext>>,
        hwnd: isize,
        hinstance: isize,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let target = NativeSurfaceTarget::Win32 { hwnd, hinstance };
        // SAFETY: The Win32 host keeps the HWND alive until the presenter is dropped.
        unsafe {
            match ctx {
                Some(ctx) => Self::from_native_with_context(ctx, target, width, height),
                None => Self::from_native(target, width, height),
            }
        }
    }

    /// Creates a presenter for a native window using the supplied context.
    ///
    /// # Safety
    /// The matching native display and window must be valid for this thread
    /// and remain live until the presenter is dropped.
    pub unsafe fn from_native_with_context(
        ctx: Arc<GpuContext>,
        target: NativeSurfaceTarget,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let (display, window) = target.raw()?;
        // SAFETY: The caller guarantees these handles' validity and lifetime.
        unsafe { Self::from_raw_handles_with_context(ctx, display, window, width, height) }
    }

    /// Creates a presenter, reusing the shared context when compatible.
    ///
    /// # Safety
    /// The matching native display and window must be valid for this thread
    /// and remain live until the presenter is dropped.
    pub unsafe fn from_native(
        target: NativeSurfaceTarget,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let (display, window) = target.raw()?;
        // SAFETY: The caller guarantees these handles' validity and lifetime.
        unsafe { Self::from_raw_handles(display, window, width, height) }
    }

    /// Creates a `SurfacePresenter` from raw `raw-window-handle` (`wgpu::rwh`) display and window handles
    /// using an explicit shared [`GpuContext`].
    ///
    /// # Safety
    /// Both `raw_display_handle` and `raw_window_handle` must remain valid for the lifetime of the presenter.
    pub unsafe fn from_raw_handles_with_context(
        ctx: Arc<GpuContext>,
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
        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        };
        // SAFETY: caller upholds handle validity.
        let surface = unsafe { ctx.instance.create_surface_unsafe(target) }
            .map_err(|e| GpuError::RequestDevice(format!("create_surface failed: {e}")))?;
        if !ctx.adapter.is_surface_supported(&surface) {
            return Err(GpuError::InvalidInput(format!(
                "adapter '{}' ({}) does not support presenting to this surface",
                ctx.adapter_info.name, ctx.backend
            )));
        }
        Self::finish_init(ctx, surface, width, height)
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

        if let Ok(ctx) = shared_context() {
            let target = wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display_handle),
                raw_window_handle,
            };
            // SAFETY: caller upholds handle validity.
            if let Ok(surface) = unsafe { ctx.instance.create_surface_unsafe(target) }
                && ctx.adapter.is_surface_supported(&surface)
            {
                return Self::finish_init(ctx, surface, width, height);
            }
        }

        // SAFETY: caller upholds handle validity.
        let (ctx, surface) = unsafe {
            GpuContext::new_with_surface(
                GpuContextOptions::default(),
                raw_display_handle,
                raw_window_handle,
            )?
        };
        Self::finish_init(Arc::new(ctx), surface, width, height)
    }

    fn finish_init(
        ctx: Arc<GpuContext>,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        validate_size(&ctx, width, height)?;
        let caps = surface.get_capabilities(&ctx.adapter);
        let requested_mode = if cfg!(target_os = "linux") {
            std::env::var("FORGE_PRESENT_MODE").ok()
        } else {
            None
        };
        let present_mode = choose_present_mode(&caps.present_modes, requested_mode.as_deref())?;
        let alpha_mode = choose_alpha_mode(&caps.alpha_modes, cfg!(target_os = "linux"))?;
        let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if cfg!(target_os = "linux")
            && std::env::var("FORGE_SURFACE_READBACK").as_deref() == Ok("1")
            && caps.usages.contains(wgpu::TextureUsages::COPY_SRC)
        {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        // Preserve byte values through an unorm target or a paired sRGB source and target.
        let surface_format = caps
            .formats
            .iter()
            .copied()
            .filter(|format| {
                !usage.contains(wgpu::TextureUsages::COPY_SRC)
                    || matches!(
                        format.remove_srgb_suffix(),
                        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                    )
            })
            .min_by_key(|format| format.is_srgb())
            .ok_or_else(|| GpuError::InvalidInput("no compatible surface format".into()))?;
        let config = wgpu::SurfaceConfiguration {
            usage,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode,
            alpha_mode,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 1,
        };
        let blit = BlitPipeline::new(&ctx.device, surface_format, width, height)?;
        crate::configure_surface(&surface, &ctx.device, &config);
        Ok(Self {
            ctx,
            surface,
            config,
            blit,
            skipped_frames: 0,
            readback: None,
        })
    }

    #[must_use]
    pub const fn present_mode(&self) -> wgpu::PresentMode {
        self.config.present_mode
    }

    #[must_use]
    pub const fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    /// Reads the last captured frame in RGBA order. Linux capture requires
    /// FORGE_SURFACE_READBACK=1 and a surface supporting COPY_SRC.
    pub fn read_back_rgba8(&mut self) -> Result<Vec<u8>, GpuError> {
        self.readback
            .as_ref()
            .ok_or_else(|| GpuError::InvalidInput("no captured surface frame".into()))?
            .read(&self.ctx)
    }

    #[must_use]
    pub fn context(&self) -> &Arc<GpuContext> {
        &self.ctx
    }

    #[must_use]
    pub fn backend(&self) -> BackendKind {
        self.ctx.backend
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.ctx.adapter_info.name
    }

    #[must_use]
    pub fn adapter_info(&self) -> &AdapterSummary {
        &self.ctx.adapter_info
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.ctx.is_software_fallback()
    }

    #[must_use]
    pub fn backend_label(&self) -> String {
        self.ctx.backend_label()
    }

    #[must_use]
    pub const fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Reconfigures the swapchain and backing upload texture for a new client size.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), GpuError> {
        validate_size(&self.ctx, width, height)?;
        if self.size() != (width, height) {
            self.config.width = width;
            self.config.height = height;
            crate::configure_surface(&self.surface, &self.ctx.device, &self.config);
            self.blit.resize(&self.ctx.device, width, height);
            self.readback = None;
        }
        Ok(())
    }

    /// Uploads tight row-major RGBA8 pixels. On Linux an acquire timeout increments
    /// [`Self::skipped_frames`] without submitting a frame.
    pub fn present_rgba8(&mut self, rgba8: &[u8], width: u32, height: u32) -> Result<(), GpuError> {
        validate_pixels(rgba8, width, height)?;
        self.resize(width, height)?;
        let frame = acquire_frame(
            || acquired(self.surface.get_current_texture()),
            || crate::configure_surface(&self.surface, &self.ctx.device, &self.config),
            &mut self.skipped_frames,
        )?;
        let Some(frame) = frame else {
            return Ok(());
        };
        let mut encoder = self.blit.draw(&self.ctx, rgba8, &frame.texture);
        if self.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
            self.readback = Some(FrameReadback::encode(
                &self.ctx,
                &mut encoder,
                &frame.texture,
            )?);
        }
        crate::submit(&self.ctx.queue, Some(encoder.finish()));
        self.ctx.queue.present(frame);
        Ok(())
    }
}

/// Why a surface gave no image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoImage {
    /// The compositor had none to give, or the window is hidden. Try again next frame.
    NotNow,
    /// The surface must be configured again first.
    Stale,
    Invalid,
}

/// Some compositors report every image as suboptimal. It still presents correctly, and the
/// presenters already follow the size of their window.
pub(crate) fn acquired(
    texture: wgpu::CurrentSurfaceTexture,
) -> Result<wgpu::SurfaceTexture, NoImage> {
    use wgpu::CurrentSurfaceTexture as Current;
    match texture {
        Current::Success(frame) | Current::Suboptimal(frame) => Ok(frame),
        Current::Timeout | Current::Occluded => Err(NoImage::NotNow),
        Current::Outdated | Current::Lost => Err(NoImage::Stale),
        Current::Validation => Err(NoImage::Invalid),
    }
}

fn acquire_frame<T>(
    mut acquire: impl FnMut() -> Result<T, NoImage>,
    reconfigure: impl FnOnce(),
    skipped: &mut u64,
) -> Result<Option<T>, GpuError> {
    let result = match acquire() {
        Err(NoImage::Stale) => {
            reconfigure();
            acquire()
        }
        result => result,
    };
    match result {
        Ok(frame) => Ok(Some(frame)),
        Err(NoImage::NotNow) if !cfg!(windows) => {
            *skipped += 1;
            Ok(None)
        }
        Err(e) => Err(GpuError::BufferMap(format!("surface acquire failed: {e:?}"))),
    }
}

pub(crate) fn validate_size(ctx: &GpuContext, width: u32, height: u32) -> Result<(), GpuError> {
    let limit = ctx.limits.max_texture_dimension_2d;
    if width == 0 || height == 0 || width.max(height) > limit {
        return Err(GpuError::InvalidInput(format!(
            "invalid texture size {width}x{height}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_pixels(rgba8: &[u8], width: u32, height: u32) -> Result<(), GpuError> {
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
    Ok(())
}

pub(crate) struct BlitPipeline {
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    src_tex: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

impl BlitPipeline {
    pub(crate) fn new(
        device: &wgpu::Device,
        surface_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let src_format = if surface_format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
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
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = crate::render_pipeline(device, &wgpu::RenderPipelineDescriptor {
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
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("surface-blit-sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let (src_tex, bind_group) =
            create_source_texture(device, &bgl, &sampler, src_format, width, height);

        if let Some(err) = pollster::block_on(scope.pop()) {
            return Err(GpuError::InvalidInput(format!(
                "surface presenter pipeline validation failed: {err}"
            )));
        }

        Ok(Self {
            pipeline,
            bgl,
            sampler,
            src_tex,
            bind_group,
        })
    }

    pub(crate) fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        (self.src_tex, self.bind_group) = create_source_texture(
            device,
            &self.bgl,
            &self.sampler,
            self.src_tex.format(),
            width,
            height,
        );
    }

    pub(crate) fn draw(
        &self,
        ctx: &GpuContext,
        rgba8: &[u8],
        target: &wgpu::Texture,
    ) -> wgpu::CommandEncoder {
        // Queue::write_texture accepts tightly packed rows, including odd widths.
        ctx.queue.write_texture(
            self.src_tex.as_image_copy(),
            rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.src_tex.width() * 4),
                rows_per_image: None,
            },
            self.src_tex.size(),
        );
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("surface-blit-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("surface-blit-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder
    }
}

fn create_source_texture(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::BindGroup) {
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
    (tex, bg)
}

/// A copy recorded before presentation, mapped only on request.
pub(crate) struct FrameReadback {
    buffer: wgpu::Buffer,
    row_bytes: u32,
    pitch: u32,
    bgra: bool,
}

impl FrameReadback {
    pub(crate) fn encode(
        ctx: &Arc<GpuContext>,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
    ) -> Result<Self, GpuError> {
        let row_bytes = texture.width() * 4;
        let pitch = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let size = u64::from(pitch) * u64::from(texture.height());
        if size > ctx.limits.max_buffer_size || usize::try_from(size).is_err() {
            return Err(GpuError::InvalidInput(
                "frame exceeds readback buffer limits".into(),
            ));
        }
        let buffer = GpuDevice::from_context(ctx.clone()).readback_buffer(size);
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        Ok(Self {
            buffer,
            row_bytes,
            pitch,
            bgra: texture.format().remove_srgb_suffix() == wgpu::TextureFormat::Bgra8Unorm,
        })
    }

    pub(crate) fn read(&self, ctx: &Arc<GpuContext>) -> Result<Vec<u8>, GpuError> {
        let mut bytes = GpuDevice::from_context(ctx.clone())
            .map_readback(&self.buffer, self.buffer.size() as usize)?;
        let pitch = self.pitch as usize;
        let tight = self.row_bytes as usize;
        if tight != pitch {
            let height = bytes.len() / pitch;
            for row in 1..height {
                bytes.copy_within(row * pitch..row * pitch + tight, row * tight);
            }
            bytes.truncate(height * tight);
        }
        if self.bgra {
            for px in bytes.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use wgpu::CompositeAlphaMode::{Opaque, PostMultiplied, PreMultiplied};
    use wgpu::PresentMode::{Fifo, Immediate, Mailbox};

    #[test]
    fn rejects_null_handles_and_zero_size() {
        let ptr = NonNull::<c_void>::dangling().as_ptr();
        for (display, surface) in [(null_mut(), ptr), (ptr, null_mut())] {
            let target = NativeSurfaceTarget::Wayland { display, surface };
            assert!(matches!(target.raw(), Err(GpuError::InvalidInput(_))));
        }
        let target = NativeSurfaceTarget::Xlib {
            display: ptr,
            window: 0,
            screen: 0,
        };
        assert!(matches!(target.raw(), Err(GpuError::InvalidInput(_))));
        assert!(matches!(
            validate_pixels(&[], 0, 1),
            Err(GpuError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_pixels(&[], 1, 0),
            Err(GpuError::InvalidInput(_))
        ));
    }

    #[test]
    fn native_handle_fields_survive_conversion() {
        let mut display = 0u8;
        let mut surface = 0u8;
        let display = std::ptr::from_mut(&mut display).cast();
        let surface = std::ptr::from_mut(&mut surface).cast();
        let target = NativeSurfaceTarget::Wayland { display, surface };
        let (rwh::RawDisplayHandle::Wayland(d), rwh::RawWindowHandle::Wayland(w)) =
            target.raw().unwrap()
        else {
            panic!("expected Wayland handles");
        };
        assert_eq!(d.display.as_ptr(), display);
        assert_eq!(w.surface.as_ptr(), surface);
        let target = NativeSurfaceTarget::Xlib {
            display,
            window: 123,
            screen: 2,
        };
        let (rwh::RawDisplayHandle::Xlib(d), rwh::RawWindowHandle::Xlib(w)) = target.raw().unwrap()
        else {
            panic!("expected Xlib handles");
        };
        assert_eq!(d.display.unwrap().as_ptr(), display);
        assert_eq!(d.screen, 2);
        assert_eq!(w.window, 123);
    }

    #[test]
    fn surface_modes_follow_capabilities_and_explicit_requests() {
        let all = [Fifo, Immediate, Mailbox];
        assert_eq!(choose_present_mode(&all, None), Ok(Mailbox));
        assert_eq!(choose_present_mode(&all[..2], None), Ok(Immediate));
        assert_eq!(choose_present_mode(&[Fifo], None), Ok(Fifo));
        for (name, expected) in [
            ("fifo", Fifo),
            ("mailbox", Mailbox),
            ("immediate", Immediate),
        ] {
            assert_eq!(choose_present_mode(&all, Some(name)), Ok(expected));
        }
        assert!(choose_present_mode(&[], None).is_err());
        assert!(choose_present_mode(&[Fifo], Some("mailbox")).is_err());
        assert!(choose_present_mode(&all, Some("unknown")).is_err());
        assert_eq!(
            choose_alpha_mode(&[PreMultiplied, Opaque], true),
            Ok(Opaque)
        );
        assert_eq!(
            choose_alpha_mode(&[PostMultiplied, PreMultiplied], true),
            Ok(PreMultiplied)
        );
        assert_eq!(choose_alpha_mode(&[PreMultiplied], true), Ok(PreMultiplied));
        assert!(choose_alpha_mode(&[], true).is_err());
        assert_eq!(
            choose_alpha_mode(&[PostMultiplied, PreMultiplied], false),
            Ok(PostMultiplied)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn timeouts_count_once_even_after_reconfigure() {
        use NoImage::{Invalid, NotNow, Stale};
        let mut skipped = 0;
        for (first, second, expected) in [
            (Err(NotNow), None, None),
            (Err(Stale), Some(Err(NotNow)), None),
            (Err(Stale), Some(Ok(7)), Some(7)),
        ] {
            let retry = second.is_some();
            let mut calls = [Some(first), second].into_iter().flatten();
            let mut reconfigured = false;
            assert_eq!(
                acquire_frame(
                    || calls.next().unwrap(),
                    || reconfigured = true,
                    &mut skipped
                ),
                Ok(expected)
            );
            assert_eq!(reconfigured, retry);
        }
        assert!(acquire_frame::<()>(|| Err(Invalid), || unreachable!(), &mut skipped).is_err());
        assert_eq!(skipped, 2);
    }
}
