//! The interface on a real graphics card, compared with the software renderer,
//! and a 3D view inside a panel. No window is opened.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use studio_ui::controls::button::{Button, ButtonKind, checkbox};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::slider::slider;
use studio_ui::controls::text::TextField;
use studio_ui::egui::{self, PaintCallbackInfo, RawInput};
use studio_ui::gpu_output::gpu::{
    GpuContext, GpuContextOptions, pollster, shared_context, shared_context_with, wgpu,
};
use studio_ui::gpu_output::{CallbackResources, CallbackTrait, GpuOutput, paint_callback};
use studio_ui::output::Tessellated;
use studio_ui::software::SoftwareRenderer;
use studio_ui::{CentralPanel, Color32, Context, Icon, Rect, Theme, Ui, pos2, vec2};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SIZE: [u32; 2] = [480, 320];

/// One GPU job at a time.
fn serial() -> MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

fn texture(ctx: &GpuContext, [width, height]: [u32; 2]) -> wgpu::Texture {
    ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test picture"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn read(ctx: &GpuContext, texture: &wgpu::Texture) -> Vec<Color32> {
    let (width, height) = (texture.width(), texture.height());
    let row = (width * 4).next_multiple_of(256);
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    ctx.queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    ctx.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = buffer.get_mapped_range(..).unwrap();
    data.chunks(row as usize)
        .flat_map(|line| line[..width as usize * 4].as_chunks::<4>().0)
        .map(|&[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a))
        .collect()
}

fn frame(ctx: &Context, scale: f32, app: &mut dyn FnMut(&mut Ui)) -> Tessellated {
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(SIZE[0] as f32, SIZE[1] as f32) / scale,
        )),
        ..RawInput::default()
    };
    let viewport = raw.viewports.entry(raw.viewport_id).or_default();
    viewport.native_pixels_per_point = Some(scale);
    let mut output = ctx.run_ui(raw, |ui| app(ui));
    Tessellated::from_output(ctx, &mut output)
}

/// Draws a frame with the graphics card and reads the picture back. Any
/// complaint of the driver layer fails the test.
fn draw(output: &mut GpuOutput, frame: Tessellated) -> Vec<Color32> {
    let ctx = output.context().clone();
    let scope = ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let target = texture(&ctx, SIZE);
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    let view = target.create_view(&Default::default());
    let first = output.draw(frame, &mut encoder, &view, SIZE, Some(Color32::BLACK));
    ctx.queue
        .submit(first.into_iter().chain([encoder.finish()]));
    let pixels = read(&ctx, &target);
    let error = pollster::block_on(scope.pop());
    assert!(error.is_none(), "{error:?}");
    pixels
}

fn at(pixels: &[Color32], x: usize, y: usize) -> Color32 {
    pixels[y * SIZE[0] as usize + x]
}

#[test]
fn both_renderers_draw_the_same_picture() {
    let _gpu = serial();
    for theme in Theme::ALL {
        for scale in [1.0, 1.5, 2.0] {
            let gpu = shared_context().expect("a Vulkan or DX12 adapter");
            let ctx = Context::default();
            studio_ui::install(&ctx, theme);
            let mut output = GpuOutput::new(gpu, FORMAT);
            let mut software = SoftwareRenderer::new(Color32::BLACK);
            let mut text = String::from("Hero Car");
            let mut app = |ui: &mut Ui| {
                CentralPanel::default().show(ui, |ui| {
                    ui.add(
                        Button::new("Render")
                            .kind(ButtonKind::Primary)
                            .icon(Icon::Play),
                    );
                    let _ = checkbox(ui, "Cast shadows", &mut [true]);
                    let _ = TextField::new("Name").width(150.0).show(ui, &mut text);
                    let _ = slider(
                        ui,
                        "Power",
                        &mut 0.4,
                        &NumberSpec::default().range(0.0, 1.0),
                        150.0,
                    );
                });
            };
            for _ in 0..3 {
                let Ok(()) = frame(&ctx, scale, &mut app).draw(&mut software, SIZE);
            }
            // A second context, because each renderer takes all texture changes.
            let ctx = Context::default();
            studio_ui::install(&ctx, theme);
            let mut pixels = Vec::new();
            for _ in 0..3 {
                pixels = draw(&mut output, frame(&ctx, scale, &mut app));
            }

            let (mut sum, mut far, mut most) = (0u64, 0usize, 0u8);
            for (a, b) in software.image.pixels.iter().zip(&pixels) {
                let off = (0..3)
                    .map(|c| a.to_array()[c].abs_diff(b.to_array()[c]))
                    .max()
                    .unwrap_or(0);
                sum += u64::from(off);
                far += usize::from(off > 8);
                most = most.max(off);
            }
            let mean = sum as f64 / pixels.len() as f64;
            println!(
                "{} {:.0}%: mean difference {mean:.4}, largest {most}, {far} of {} pixels above 8",
                theme.name(),
                scale * 100.0,
                pixels.len()
            );
            assert!(mean < 0.05, "mean {mean}");
            assert!(far * 2000 < pixels.len(), "{far} pixels differ");
        }
    }
}

/// Fills a picture the way a 3D renderer on the same device would.
fn render_view(ctx: &GpuContext, view: &wgpu::TextureView, color: [f64; 3]) {
    let [r, g, b] = color;
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    ctx.queue.submit([encoder.finish()]);
}

#[test]
fn a_view_on_the_same_device_shows_in_a_panel_without_a_copy() {
    let _gpu = serial();
    let gpu = shared_context().expect("a Vulkan or DX12 adapter");
    let output = Rc::new(RefCell::new(GpuOutput::new(gpu.clone(), FORMAT)));
    let ctx = Context::default();
    studio_ui::install(&ctx, Theme::Dark);

    let small = texture(&gpu, [200, 100]);
    let view = small.create_view(&Default::default());
    render_view(&gpu, &view, [1.0, 0.0, 0.0]);
    let id = output.borrow_mut().add_view(&view);
    let area = Rect::from_min_size(pos2(100.0, 50.0), vec2(200.0, 100.0));
    let mut app = |ui: &mut Ui| {
        egui::Image::new((id, area.size())).paint_at(ui, area);
    };
    let first = frame(&ctx, 1.0, &mut app);
    let pixels = draw(&mut output.borrow_mut(), first);
    let red = Color32::from_rgb(255, 0, 0);
    assert_eq!(at(&pixels, 101, 51), red);
    assert_eq!(at(&pixels, 298, 148), red);
    assert_ne!(at(&pixels, 98, 51), red);

    // The 3D renderer draws again. The interface needs no word of it.
    render_view(&gpu, &view, [0.0, 1.0, 0.0]);
    let second = frame(&ctx, 1.0, &mut app);
    let pixels = draw(&mut output.borrow_mut(), second);
    assert_eq!(at(&pixels, 200, 100), Color32::from_rgb(0, 255, 0));

    // The panel changed size, so there is a new picture under the same id.
    let large = texture(&gpu, [400, 200]);
    let view = large.create_view(&Default::default());
    render_view(&gpu, &view, [0.0, 0.0, 1.0]);
    output.borrow_mut().replace_view(id, &view);
    let third = frame(&ctx, 1.0, &mut app);
    let pixels = draw(&mut output.borrow_mut(), third);
    assert_eq!(at(&pixels, 200, 100), Color32::from_rgb(0, 0, 255));
    output.borrow_mut().remove_view(id);
}

/// Draws a triangle that covers its whole area.
struct Fill {
    format: wgpu::TextureFormat,
}

const SHADER: &str = "
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn fragment() -> @location(0) vec4f { return vec4f(1.0, 0.0, 1.0, 1.0); }
";

impl CallbackTrait for Fill {
    fn prepare(
        &self,
        device: &wgpu::Device,
        _: &wgpu::Queue,
        _: &studio_ui::gpu_output::ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        resources
            .entry::<Arc<wgpu::RenderPipeline>>()
            .or_insert_with(|| {
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: None,
                    source: wgpu::ShaderSource::Wgsl(SHADER.into()),
                });
                Arc::new(
                    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: None,
                        layout: None,
                        vertex: wgpu::VertexState {
                            module: &module,
                            entry_point: None,
                            compilation_options: Default::default(),
                            buffers: &[],
                        },
                        primitive: Default::default(),
                        depth_stencil: None,
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &module,
                            entry_point: None,
                            compilation_options: Default::default(),
                            targets: &[Some(self.format.into())],
                        }),
                        multiview_mask: None,
                        cache: None,
                    }),
                )
            });
        Vec::new()
    }

    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        if let Some(pipeline) = resources.get::<Arc<wgpu::RenderPipeline>>() {
            pass.set_pipeline(pipeline);
            pass.draw(0..3, 0..1);
        }
    }
}

#[test]
fn a_view_can_draw_in_the_interfaces_own_pass() {
    let _gpu = serial();
    let gpu = shared_context().expect("a Vulkan or DX12 adapter");
    let mut output = GpuOutput::new(gpu, FORMAT);
    let ctx = Context::default();
    studio_ui::install(&ctx, Theme::Dark);
    let area = Rect::from_min_size(pos2(40.0, 30.0), vec2(160.0, 90.0));
    let mark = Rect::from_min_size(pos2(60.0, 50.0), vec2(20.0, 20.0));
    let picture = frame(&ctx, 1.5, &mut |ui: &mut Ui| {
        let painter = ui.painter();
        painter.add(paint_callback(area, Fill { format: FORMAT }));
        // The interface goes on drawing over it.
        painter.rect_filled(mark, 0.0, Color32::WHITE);
    });
    let pixels = draw(&mut output, picture);
    let magenta = Color32::from_rgb(255, 0, 255);
    let point = |x: f32, y: f32| at(&pixels, (x * 1.5) as usize, (y * 1.5) as usize);
    assert_eq!(point(41.0, 31.0), magenta);
    assert_eq!(point(198.0, 118.0), magenta);
    assert_ne!(point(38.0, 31.0), magenta, "it stays in its area");
    assert_ne!(point(198.0, 122.0), magenta);
    assert_eq!(point(70.0, 60.0), Color32::WHITE);
}

/// Destroys the device under a running interface, as a driver reset does, and
/// goes on with another one.
#[test]
fn a_lost_device_is_replaced_and_nothing_is_forgotten() {
    let _gpu = serial();
    let own = || Arc::new(GpuContext::new(GpuContextOptions::default()).unwrap());
    let first = own();
    let mut output = GpuOutput::new(first.clone(), FORMAT);
    let ctx = Context::default();
    studio_ui::install(&ctx, Theme::Dark);

    // Three views, one of them given up, so the ids have a gap.
    let area = Rect::from_min_size(pos2(300.0, 200.0), vec2(100.0, 60.0));
    let red = |gpu: &GpuContext| {
        let view = texture(gpu, [100, 60]).create_view(&Default::default());
        render_view(gpu, &view, [1.0, 0.0, 0.0]);
        view
    };
    let ids = [0; 3].map(|_| output.add_view(&red(&first)));
    output.remove_view(ids[1]);
    let loaded = ctx.load_texture(
        "loaded",
        egui::ColorImage::filled([4, 4], Color32::GREEN),
        egui::TextureOptions::NEAREST,
    );
    let fill = Rect::from_min_size(pos2(420.0, 200.0), vec2(30.0, 30.0));
    let mut name = String::from("Lamp");
    let mut app = |ui: &mut Ui| {
        let _ = TextField::new("Name").width(150.0).show(ui, &mut name);
        ui.label("Fonts and icons live in one texture that grows");
        egui::Image::new((ids[2], area.size())).paint_at(ui, area);
        egui::Image::new((loaded.id(), vec2(20.0, 20.0))).paint_at(
            ui,
            Rect::from_min_size(pos2(300.0, 100.0), vec2(20.0, 20.0)),
        );
        ui.painter()
            .add(paint_callback(fill, Fill { format: FORMAT }));
    };
    let mut before = Vec::new();
    for _ in 0..3 {
        let next = frame(&ctx, 1.0, &mut app);
        before = draw(&mut output, next);
    }
    assert_eq!(at(&before, 350, 230), Color32::from_rgb(255, 0, 0));
    assert_eq!(at(&before, 310, 110), Color32::GREEN);
    assert_eq!(at(&before, 430, 210), Color32::from_rgb(255, 0, 255));
    assert_eq!((output.lost(), output.generation()), (None, 0));

    first.device.destroy();
    assert!(output.lost().is_some(), "the loss is noticed");
    // A frame in between brings new letters. They must not be lost with it.
    let mut other = |ui: &mut Ui| {
        ui.label("ÄÖÜ ßæø 0123456789 new letters");
    };
    let next = frame(&ctx, 1.0, &mut other);
    let target = texture(&own(), [1, 1]).create_view(&Default::default());
    let mut encoder = first.device.create_command_encoder(&Default::default());
    let buffers = output.draw(next, &mut encoder, &target, SIZE, None);
    assert!(buffers.is_empty(), "nothing is drawn on a lost device");

    let second = own();
    output.renew(second.clone(), FORMAT);
    assert_eq!((output.lost(), output.generation()), (None, 1));
    // Until the application is ready, its view is empty and the rest is there.
    let next = frame(&ctx, 1.0, &mut app);
    let waiting = draw(&mut output, next);
    assert_ne!(at(&waiting, 350, 230), Color32::from_rgb(255, 0, 0));
    assert_eq!(at(&waiting, 310, 110), Color32::GREEN);

    output.replace_view(ids[2], &red(&second));
    let next = frame(&ctx, 1.0, &mut app);
    let after = draw(&mut output, next);
    assert!(after == before, "the same picture as before the loss");

    // The letters of the frame that was not drawn.
    let next = frame(&ctx, 1.0, &mut other);
    let letters = draw(&mut output, next);
    let mut software = SoftwareRenderer::new(Color32::BLACK);
    let fresh = Context::default();
    studio_ui::install(&fresh, Theme::Dark);
    for _ in 0..2 {
        let Ok(()) = frame(&fresh, 1.0, &mut other).draw(&mut software, SIZE);
    }
    let far = letters
        .iter()
        .zip(&software.image.pixels)
        .filter(|(a, b)| (0..3).any(|c| a.to_array()[c].abs_diff(b.to_array()[c]) > 8))
        .count();
    assert_eq!(far, 0, "pixels that differ from a fresh interface");

    let new_id = output.add_view(&red(&second));
    assert!(!ids.contains(&new_id), "ids are not used twice");
}

/// The shared context must not hand out a device that is gone.
#[test]
fn a_lost_device_is_not_shared_any_more() {
    let _gpu = serial();
    let options = GpuContextOptions::default();
    let first = shared_context_with(options.clone()).unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &shared_context_with(options.clone()).unwrap()
    ));
    first.give_up("a test asked for it");
    assert_eq!(first.lost().as_deref(), Some("a test asked for it"));
    let second = shared_context_with(options).unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(second.lost(), None);
}
