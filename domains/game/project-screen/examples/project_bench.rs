//! Measures the screen with a made-up project: `project_bench <empty folder> [files]`.
//!
//! Writes the files, so use a folder on the disk you want to know about. Delete it afterwards.
//! Each time is a whole frame on one thread: input, layout, the accessibility tree and turning
//! shapes into triangles. Drawing the triangles is not part of it. The window has 1920 by 1080
//! points. The search and the pictures are made by other threads at the same time.

use std::path::Path;
use std::time::{Duration, Instant};

use project_screen::ProjectScreen;
use studio_ui::egui::{Event, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase};
use studio_ui::{Context, Key, Modifiers, Rect, Theme, Vec2, pos2, vec2};

#[path = "../tests/common/large.rs"]
mod large;

struct Bench {
    ctx: Context,
    files: ProjectScreen,
    time: f64,
}

impl Bench {
    fn frame(&mut self, events: Vec<Event>) -> Duration {
        self.time += 1.0 / 60.0;
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
            time: Some(self.time),
            focused: true,
            events,
            ..RawInput::default()
        };
        let start = Instant::now();
        let files = &mut self.files;
        let output = self.ctx.run_ui(raw, |ui| {
            files.update(ui.ctx());
            let _ = files.show(ui);
        });
        let triangles = self
            .ctx
            .tessellate(output.shapes.clone(), output.pixels_per_point);
        std::hint::black_box(&triangles);
        let took = start.elapsed();
        output.drop_without_applying_deltas();
        took
    }

    /// Frames as often as a screen shows them, like in use.
    fn frames(
        &mut self,
        count: usize,
        mut events: impl FnMut(usize) -> Vec<Event>,
    ) -> Vec<Duration> {
        (0..count)
            .map(|i| {
                let took = self.frame(events(i));
                std::thread::sleep(Duration::from_micros(16_667).saturating_sub(took));
                took
            })
            .collect()
    }

    fn until(&mut self, done: impl Fn(&ProjectScreen) -> bool) -> (Duration, Vec<Duration>) {
        let start = Instant::now();
        let mut times = Vec::new();
        loop {
            times.extend(self.frames(1, |_| Vec::new()));
            if done(&self.files) {
                return (start.elapsed(), times);
            }
        }
    }
}

fn report(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let ms = |at: usize| times[at].as_secs_f64() * 1000.0;
    let last = times.len() - 1;
    println!(
        "{what:<34} middle {:>6.2} ms   99 of 100 {:>6.2} ms   slowest {:>6.2} ms   ({} frames)",
        ms(last / 2),
        ms(last * 99 / 100),
        ms(last),
        times.len(),
    );
}

fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
    let event = |pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    vec![event(true), event(false)]
}

fn wheel(lines: f32) -> Vec<Event> {
    vec![Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: Vec2::new(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    }]
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = args.next().expect("name a folder to write to");
    let count: usize = args
        .next()
        .map_or(100_000, |n| n.parse().expect("a number of files"));
    let root = Path::new(&root);
    std::fs::create_dir_all(root).expect("the folder");
    if std::fs::read_dir(root)
        .expect("the folder")
        .next()
        .is_none()
    {
        large::write(root, count);
    }
    let ctx = Context::default();
    studio_ui::install(&ctx, Theme::Dark);
    ctx.enable_accesskit();
    let mut it = Bench {
        ctx,
        files: ProjectScreen::default(),
        time: 0.0,
    };

    let ctx = it.ctx.clone();
    it.files.rescan(&ctx, root);
    let (took, times) = it.until(|files| !files.scanning());
    println!(
        "{count} files are there after {:.0} ms",
        took.as_secs_f64() * 1000.0
    );
    report("while the project is read", times);
    it.files.rescan(&ctx, root);
    let (took, times) = it.until(|files| !files.scanning());
    println!(
        "looking for changes takes {:.0} ms",
        took.as_secs_f64() * 1000.0
    );
    report("while looking for changes", times);

    it.files.reveal(&large::path(0, count));
    it.frames(120, |_| Vec::new());
    println!("a folder with {} files:", count / 10);
    report("at rest", it.frames(200, |_| Vec::new()));
    it.frames(2, |_| vec![Event::PointerMoved(pos2(900.0, 600.0))]);
    report("scrolling", it.frames(400, |_| wheel(-1.0)));
    let (took, _) = it.until(|files| !files.drawing());
    println!(
        "the pictures are there {:.0} ms later",
        took.as_secs_f64() * 1000.0
    );
    report("scrolling fast", it.frames(300, |_| wheel(-20.0)));
    println!(
        "pictures take {:.1} MB",
        it.files.picture_bytes() as f64 / 1e6
    );

    // The whole project, by typing into the search.
    it.files.search_for("oak");
    report("while searching", it.frames(60, |_| Vec::new()));
    it.files.search_for("_");
    report(
        "while everything is searched",
        it.frames(60, |_| Vec::new()),
    );
    report(
        "everything in one grid, scrolling",
        it.frames(300, |_| wheel(-20.0)),
    );
    it.files.as_list = true;
    report(
        "everything in one list, scrolling",
        it.frames(300, |_| wheel(-20.0)),
    );
    let press = |pressed| Event::PointerButton {
        pos: pos2(900.0, 600.0),
        button: studio_ui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    it.frames(3, |i| {
        if i < 2 {
            vec![press(i == 0)]
        } else {
            Vec::new()
        }
    });
    report(
        "selecting everything",
        it.frames(1, |_| key(Key::A, Modifiers::COMMAND)),
    );
    report("with everything selected", it.frames(200, |_| Vec::new()));
}
