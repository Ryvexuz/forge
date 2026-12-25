//! Two real windows, to try by hand and to check with a screen reader.
//!
//! ```text
//! windows [seconds] [gpu [lose]]
//! ```
//!
//! It closes by itself after the given time, 60 seconds if none is given, and
//! draws at most 60 frames a second. With `gpu` it uses the graphics card and
//! shows a 3D view, which here is only a colour. With `lose` it gives the
//! graphics device up after a third of the time and has to go on by itself.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use studio_ui::app::{Options, Runner, Screens};
use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::text::TextField;
use studio_ui::egui::{ViewportBuilder, ViewportId};
use studio_ui::gpu_output::GpuOutput;
use studio_ui::gpu_output::gpu::wgpu;
use studio_ui::gpu_screens::GpuScreens;
use studio_ui::software_screens::SoftwareScreens;
use studio_ui::{CentralPanel, TextureId, theme, vec2};

fn main() -> Result<(), String> {
    let seconds = std::env::args()
        .nth(1)
        .map_or(Ok(60.0), |text| text.parse::<f64>())
        .map_err(|e| format!("seconds: {e}"))?;
    match std::env::args().nth(2).as_deref() {
        Some("gpu") => {
            let lose = std::env::args().nth(3).as_deref() == Some("lose");
            show_on_gpu(seconds, lose)
        }
        _ => show(
            seconds,
            SoftwareScreens::default(),
            &Cell::new(None),
            |_| (),
        ),
    }
}

/// Draws the 3D view, the way a renderer on the interface's device would.
fn draw_view(output: &GpuOutput) -> wgpu::TextureView {
    let ctx = output.context();
    let view = ctx
        .device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("3D view"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 0.1,
                    g: 0.4,
                    b: 0.7,
                    a: 1.0,
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    ctx.queue.submit([encoder.finish()]);
    view
}

fn show_on_gpu(seconds: f64, lose: bool) -> Result<(), String> {
    let id = Rc::new(Cell::new(None));
    let mut screens = GpuScreens::default();
    let known = id.clone();
    screens.on_new_device(move |output| {
        if let Some(id) = known.get() {
            let view = draw_view(output);
            output.replace_view(id, &view);
        }
    });
    let start = Instant::now();
    let mut lost = !lose;
    show(seconds, screens, &id, |runner| {
        let Some(output) = runner.with_screens(|screens| screens.output()) else {
            return;
        };
        if id.get().is_none() {
            let mut output = output.borrow_mut();
            let view = draw_view(&output);
            id.set(Some(output.add_view(&view)));
        }
        if !lost && start.elapsed().as_secs_f64() > seconds / 3.0 {
            lost = true;
            let output = output.borrow();
            println!("giving up {}", output.context().adapter_info.name);
            output.context().give_up("the example asked for it");
        }
    })
}

fn show<S: Screens + 'static>(
    seconds: f64,
    screens: S,
    view: &Cell<Option<TextureId>>,
    mut before_step: impl FnMut(&Runner<S>),
) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let options = Options {
        most_frames_per_second: 60.0,
        ..Options::default()
    };
    let mut runner = Runner::new("Studio windows", options, screens)?;
    let mut name = String::from("Lamp");
    let mut power = [60.0];
    let mut on = [true];
    let mut details = false;
    let mut presses = 0;
    let mut app = |ui: &mut studio_ui::Ui| {
        CentralPanel::default().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = theme::space::M;
            TextField::new("Name").width(220.0).show(ui, &mut name);
            NumberField::new("Power", NumberSpec::default())
                .width(120.0)
                .show(ui, &mut power);
            checkbox(ui, "Switched on", &mut on);
            if ui.add(Button::new("Press")).clicked() {
                presses += 1;
            }
            ui.label(format!("Pressed {presses} times"));
            if ui.add(Button::new("Details").selected(details)).clicked() {
                details = !details;
            }
            if let Some(id) = view.get() {
                ui.image((id, vec2(64.0, 64.0)));
            }
        });
        if details {
            let builder = ViewportBuilder::default()
                .with_title("Details")
                .with_inner_size([320.0, 200.0]);
            let id = ViewportId::from_hash_of("details");
            ui.ctx().show_viewport_immediate(id, builder, |ui, _| {
                CentralPanel::default().show(ui, |ui| {
                    ui.label(format!("{name} uses {} W", power[0]));
                    TextField::new("Name in details")
                        .width(220.0)
                        .show(ui, &mut name);
                });
                if ui.input(|input| input.viewport().close_requested()) {
                    details = false;
                }
            });
        }
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    };
    while Instant::now() < end {
        before_step(&runner);
        if !runner.step(&mut app)? {
            break;
        }
        runner.sleep();
    }
    for problem in runner.take_problems() {
        eprintln!("{problem}");
    }
    Ok(())
}
