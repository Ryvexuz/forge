//! Measures several windows that draw all the time, like panels with moving 3D
//! views on several screens.
//!
//! ```text
//! many_windows [most windows] [seconds for each count]
//! ```
//!
//! For 1, 2, … windows it prints how long the slowest and the usual frame of
//! all windows together took. It draws at most 60 times a second.

use std::time::{Duration, Instant};

use studio_ui::app::{Options, Runner};
use studio_ui::egui::{ViewportBuilder, ViewportId};
use studio_ui::gpu_screens::GpuScreens;
use studio_ui::{CentralPanel, Palette, vec2};

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut number = |standard: f64| {
        args.next()
            .map_or(Ok(standard), |text| text.parse::<f64>())
            .map_err(|e| e.to_string())
    };
    let most = number(4.0)? as usize;
    let seconds = number(2.0)?;
    for count in 1..=most {
        let options = Options {
            screen_reader: false,
            most_frames_per_second: 60.0,
            ..Options::default()
        };
        let mut runner = Runner::new("Window 1", options, GpuScreens::default())?;
        let start = Instant::now();
        let end = start + Duration::from_secs_f64(seconds + 0.5);
        let mut steps = Vec::new();
        let mut last = Instant::now();
        while Instant::now() < end {
            let begin = Instant::now();
            runner.step(&mut |ui| {
                moving(ui, start);
                for number in 2..=count {
                    let id = ViewportId::from_hash_of(number);
                    let builder = ViewportBuilder::default()
                        .with_title(format!("Window {number}"))
                        .with_inner_size([360.0, 240.0]);
                    ui.ctx()
                        .show_viewport_immediate(id, builder, |ui, _| moving(ui, start));
                }
            })?;
            let now = Instant::now();
            // The first pictures of new windows take longer.
            if start.elapsed().as_secs_f64() > 0.5 {
                let ms = |span: Duration| span.as_secs_f64() * 1000.0;
                steps.push((ms(now - begin), ms(now - last)));
            }
            last = now;
            runner.sleep();
        }
        let part = |mut values: Vec<f64>, part: f64| {
            values.sort_by(f64::total_cmp);
            let last = values.len().saturating_sub(1);
            values
                .get((last as f64 * part) as usize)
                .copied()
                .unwrap_or(f64::NAN)
        };
        let busy: Vec<f64> = steps.iter().map(|step| step.0).collect();
        let apart: Vec<f64> = steps.iter().map(|step| step.1).collect();
        println!(
            "{count} windows: {:.1} pictures a second each; a frame of all takes {:.2} ms, \
             95% under {:.2}, at most {:.2}; frames are {:.2} ms apart, 95% under {:.2}",
            steps.len() as f64 / seconds,
            part(busy.clone(), 0.5),
            part(busy.clone(), 0.95),
            part(busy, 1.0),
            part(apart.clone(), 0.5),
            part(apart, 0.95),
        );
        for problem in runner.take_problems() {
            println!("{problem}");
        }
    }
    Ok(())
}

fn moving(ui: &mut studio_ui::Ui, start: Instant) {
    CentralPanel::default().show(ui, |ui| {
        let area = ui.available_rect_before_wrap();
        let turn = start.elapsed().as_secs_f32() * 2.0;
        let pos = area.center() + vec2(turn.cos(), turn.sin()) * 60.0;
        let accent = Palette::of(ui).accent;
        ui.painter().circle_filled(pos, 24.0, accent);
        ui.label("Redraws all the time");
        ui.ctx().request_repaint();
    });
}
