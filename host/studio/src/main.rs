//! ```text
//! forge-studio [level or project folder]
//! ```

// A program with a window has no console on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use studio::files::system_dialogs;
use studio::settings::Store;
use studio::{Output, Studio};
use studio_ui::Ui;
use studio_ui::app::{Options, Runner, Screens};
use studio_ui::egui::ViewportId;
use studio_ui::gpu_screens::GpuScreens;
use studio_ui::software_screens::SoftwareScreens;

profiler::follow_memory!();

fn main() -> ExitCode {
    // Levels are edited and played in here.
    foundation::heap::give_back_large_blocks();
    threads::for_frames();
    let mut arguments = std::env::args_os().skip(1);
    let level = arguments.next().map(PathBuf::from);
    let unknown = level
        .as_ref()
        .is_some_and(|path| path.to_string_lossy().starts_with('-'));
    if unknown || arguments.next().is_some() {
        eprintln!("usage: forge-studio [level or project folder]");
        return ExitCode::from(2);
    }
    match start(level) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("forge-studio: {error}");
            ExitCode::FAILURE
        }
    }
}

fn start(level: Option<PathBuf>) -> Result<(), String> {
    let store = Store::of_user(|name| std::env::var_os(name));
    let mut studio = Studio::new(store, system_dialogs());
    let mut options = Options::default();
    options.window.size = studio.settings().window.map_or((1440, 900), Into::into);
    options.window.min_size = (640, 400);
    if let Some(level) = level {
        studio.open(&level);
    }
    match Runner::new("Studio", options, GpuScreens::default()) {
        Ok(mut runner) => {
            let output = runner.with_screens(|screens| screens.output());
            run(&mut runner, studio, output)
        }
        Err(error) => {
            studio.warn(format!(
                "There is no usable graphics card, so levels show as lines: {error}"
            ));
            let screens = SoftwareScreens::default();
            run(&mut Runner::new("Studio", options, screens)?, studio, None)
        }
    }
}

fn run<S: Screens + 'static>(
    runner: &mut Runner<S>,
    mut studio: Studio,
    output: Option<Output>,
) -> Result<(), String> {
    while runner.step(&mut |ui: &mut Ui| studio.show(ui, output.as_ref()))? {
        profiler::frame();
        for problem in runner.take_problems() {
            studio.warn(problem);
        }
        let size = runner.with_window(ViewportId::ROOT, |window| {
            let scale = window.scale();
            let (width, height) = window.size();
            [width, height].map(|side| (side as f32 / scale).round() as u32)
        });
        if let Some(size) = size.filter(|size| !size.contains(&0)) {
            studio.resized(size);
        }
        runner.sleep();
    }
    studio.finish()
}
