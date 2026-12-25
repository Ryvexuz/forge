//! Two real windows, to try by hand and to check with a screen reader.
//!
//! ```text
//! windows [seconds] [gpu]
//! ```
//!
//! It closes by itself after the given time, 60 seconds if none is given, and
//! draws at most 60 frames a second. With `gpu` it uses the graphics card.

use std::time::{Duration, Instant};

use studio_ui::app::{Options, Runner, Screens};
use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::text::TextField;
use studio_ui::egui::{ViewportBuilder, ViewportId};
use studio_ui::gpu_screens::GpuScreens;
use studio_ui::software_screens::SoftwareScreens;
use studio_ui::{CentralPanel, theme};

fn main() -> Result<(), String> {
    let seconds = std::env::args()
        .nth(1)
        .map_or(Ok(60.0), |text| text.parse::<f64>())
        .map_err(|e| format!("seconds: {e}"))?;
    match std::env::args().nth(2).as_deref() {
        Some("gpu") => show(seconds, GpuScreens::default()),
        _ => show(seconds, SoftwareScreens::default()),
    }
}

fn show<S: Screens + 'static>(seconds: f64, screens: S) -> Result<(), String> {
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
    while Instant::now() < end && runner.step(&mut app)? {
        runner.sleep();
    }
    for problem in runner.take_problems() {
        eprintln!("{problem}");
    }
    Ok(())
}
