//! Measures the editor without a window: starting, frames at rest, frames with the mouse and the
//! wheel, changes of the level, and what a quiet editor does by itself.
//!
//! ```text
//! cargo build --release -p studio --example editor_cost
//! editor_cost [--card] LEVEL [part of the name of a measurement]
//! ```
//!
//! Each number is the whole frame on the thread of the window: input, layout, the pictures and
//! turning shapes into triangles. With `--card` the picture of the level is drawn as well, as in the
//! application. Allocations are those of that thread alone, and they are the same in every run.
//! Without `--card` no graphics card is used and the level shows as lines.
//!
//! Work on a copy of the project: one measurement saves the level.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use foundation::vec::{DVec3, Vec3};
use studio::settings::Store;
use studio::{Output, Studio};
use studio_ui::egui::{Event, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase, ViewportId};
use studio_ui::gpu_output::GpuOutput;
use studio_ui::output::Tessellated;
use studio_ui::{Context, Modifiers, Pos2, Rect, Theme, pos2, vec2};
use viewport_tools::Change;

struct Counted;

thread_local! {
    static CALLS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

fn count(bytes: usize) {
    let _ = CALLS.try_with(|calls| calls.set(calls.get() + 1));
    let _ = BYTES.try_with(|all| all.set(all.get() + bytes as u64));
}

// SAFETY: everything is passed on to the system's allocator as it came.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps the rules of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller keeps the rules of `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        // SAFETY: the caller keeps the rules of `realloc`.
        unsafe { System.realloc(old, layout, size) }
    }
    unsafe fn dealloc(&self, old: *mut u8, layout: Layout) {
        // SAFETY: the caller keeps the rules of `dealloc`.
        unsafe { System.dealloc(old, layout) }
    }
}

#[global_allocator]
static MEMORY: Counted = Counted;

#[derive(Clone, Copy)]
struct Cost {
    took: Duration,
    calls: u64,
    bytes: u64,
}

fn cost<R>(work: impl FnOnce() -> R) -> (R, Cost) {
    let (calls, bytes) = (CALLS.get(), BYTES.get());
    let start = Instant::now();
    let done = work();
    let took = start.elapsed();
    let cost = Cost {
        took,
        calls: CALLS.get() - calls,
        bytes: BYTES.get() - bytes,
    };
    (done, cost)
}

const SIZE: [u32; 2] = [1920, 1080];

struct Bench {
    ctx: Context,
    studio: Studio,
    output: Option<Output>,
    time: f64,
    begun: Instant,
    /// When the interface wants its next frame.
    alarm: Arc<Mutex<Option<Instant>>>,
    only: Option<String>,
    /// Whether the person works in this window.
    focused: bool,
}

impl Bench {
    fn frame(&mut self, events: Vec<Event>) -> Cost {
        self.time += 1.0 / 60.0;
        self.frame_at(self.time, events)
    }

    fn frame_at(&mut self, time: f64, events: Vec<Event>) -> Cost {
        let [width, height] = SIZE.map(|side| side as f32);
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height))),
            time: Some(time),
            focused: self.focused,
            events,
            ..RawInput::default()
        };
        let window = raw.viewports.entry(ViewportId::ROOT).or_default();
        window.native_pixels_per_point = Some(1.0);
        *self.alarm.lock().unwrap() = None;
        let (studio, output, ctx) = (&mut self.studio, &self.output, &self.ctx);
        let (_, cost) = cost(|| {
            let mut done = ctx.run_ui(raw, |ui| studio.show(ui, output.as_ref()));
            let frame = Tessellated::from_output(ctx, &mut done);
            match output {
                Some(output) => output.borrow_mut().skip(frame),
                None => frame.discard(),
            }
            studio.serve();
        });
        cost
    }

    fn wanted(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|only| name.contains(only))
    }

    fn frames(&mut self, name: &str, count: usize, mut events: impl FnMut(usize) -> Vec<Event>) {
        if !self.wanted(name) {
            return;
        }
        // What came before may still move.
        for _ in 0..30 {
            self.frame(Vec::new());
        }
        let costs = (0..count).map(|i| self.frame(events(i))).collect();
        report(name, costs);
    }

    /// Frames until nothing is read or looked for any more, and how long that takes.
    fn loaded(&mut self) -> Duration {
        let start = Instant::now();
        let mut costs = Vec::new();
        loop {
            costs.push(self.frame(Vec::new()));
            let level = self.studio.level().expect("a level is open");
            let files = level.files();
            let busy = level.session().loading() > 0 || level.session().laying();
            if !busy && !files.scanning() && !files.drawing() {
                report("frames until everything is read", costs);
                return start.elapsed();
            }
            assert!(start.elapsed() < Duration::from_secs(120), "never at rest");
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    /// As the window does it: frames only when something asks for one.
    fn quiet(&mut self, name: &str, seconds: f64) {
        if !self.wanted(name) {
            return;
        }
        let (start, used) = (Instant::now(), cpu());
        let mut frames = Vec::new();
        self.time = self.time.max(self.begun.elapsed().as_secs_f64());
        let ahead = self.time - self.begun.elapsed().as_secs_f64();
        while start.elapsed().as_secs_f64() < seconds {
            if (*self.alarm.lock().unwrap()).is_some_and(|at| at <= Instant::now()) {
                let time = self.begun.elapsed().as_secs_f64() + ahead;
                self.time = time;
                frames.push(self.frame_at(time, Vec::new()));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!(
            "{:<40} {:.1} frames a second, {:.2} % of one core",
            name,
            frames.len() as f64 / seconds,
            (cpu() - used) / seconds * 100.0
        );
    }
}

fn report(what: &str, mut costs: Vec<Cost>) {
    let mean = |of: fn(&Cost) -> u64| costs.iter().map(of).sum::<u64>() / costs.len() as u64;
    let (calls, bytes) = (mean(|cost| cost.calls), mean(|cost| cost.bytes));
    costs.sort_by_key(|cost| cost.took);
    let ms = |at: usize| costs[at].took.as_secs_f64() * 1000.0;
    let last = costs.len() - 1;
    println!(
        "{what:<34} middle {:>7.3} ms   95 of 100 {:>7.3}   slowest {:>7.3}   {calls:>7} allocations {:>8.1} kB",
        ms(last / 2),
        ms(last * 95 / 100),
        ms(last),
        bytes as f64 / 1024.0,
    );
}

fn once(what: &str, cost: Cost) {
    println!(
        "{what:<34}        {:>7.2} ms   {:>9} allocations {:>8.2} MB",
        cost.took.as_secs_f64() * 1000.0,
        cost.calls,
        cost.bytes as f64 / 1048576.0,
    );
}

/// Seconds that all threads of this process have worked.
fn cpu() -> f64 {
    let text = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = text.rsplit_once(')').map_or("", |(_, rest)| rest);
    let ticks = fields.split_whitespace().skip(11).take(2);
    ticks.filter_map(|n| n.parse::<f64>().ok()).sum::<f64>() / 100.0
}

fn memory(what: &str) {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let of = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name));
        let number = line.and_then(|line| line.split_whitespace().next()?.parse::<u64>().ok());
        number.unwrap_or(0) / 1024
    };
    println!(
        "{what:<34} {} MB of memory, at most {}",
        of("VmRSS:"),
        of("VmHWM:")
    );
}

fn wheel(lines: f32) -> Vec<Event> {
    vec![Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    }]
}

/// How long a person has waited since the program began.
fn waited(what: &str, begun: Instant) {
    let ms = begun.elapsed().as_secs_f64() * 1000.0;
    println!("{what:<34}        {ms:>7.0} ms since the start");
}

fn main() {
    let begun = Instant::now();
    game_runtime::world::keep_pipelines("studio");
    let mut arguments: Vec<_> = std::env::args().skip(1).collect();
    let card = arguments.first().is_some_and(|first| first == "--card");
    if card {
        arguments.remove(0);
    }
    let mut arguments = arguments.into_iter();
    let level = PathBuf::from(arguments.next().expect("name a level"));
    let only = arguments.next();

    let (output, took) = cost(|| {
        card.then(|| GpuOutput::without_window().expect("a graphics card"))
            .map(|output| Rc::new(RefCell::new(output)))
    });
    if card {
        once("the graphics card", took);
    }
    let alarm = Arc::new(Mutex::new(None));
    let (ctx, took) = cost(|| {
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        ctx
    });
    once("fonts and theme", took);
    let set = alarm.clone();
    ctx.set_request_repaint_callback(move |info| {
        let at = Instant::now() + info.delay.min(Duration::from_secs(1000));
        let mut alarm = set.lock().unwrap();
        *alarm = Some(alarm.map_or(at, |known: Instant| known.min(at)));
    });
    let mut it = Bench {
        ctx,
        studio: Studio::new(Store::none(), Box::new(|_, _| channel().1)),
        output,
        time: 0.0,
        begun,
        alarm,
        only,
        focused: true,
    };
    once("the first frame of the start page", it.frame(Vec::new()));
    once("the second", it.frame(Vec::new()));
    it.frames("start page", 200, |_| Vec::new());
    memory("start page");

    let (_, took) = cost(|| it.studio.open(Path::new(&level)));
    once("opening the level", took);
    once("its first frame", it.frame(Vec::new()));
    waited("the level shows after", begun);
    once("its second frame", it.frame(Vec::new()));
    let took = it.loaded();
    println!(
        "{:<34}        {:>7.0} ms",
        "everything is read after",
        took.as_secs_f64() * 1000.0
    );
    waited("all of it shows after", begun);
    {
        let level = it.studio.level().unwrap();
        println!(
            "{} objects, {} assets",
            level.session().editor.objects().count(),
            level.session().editor.level().assets.len()
        );
    }
    // What is made for the picture goes on for a while.
    let start = Instant::now();
    let mut costs = Vec::new();
    while start.elapsed() < Duration::from_secs(5) {
        costs.push(it.frame(Vec::new()));
        std::thread::sleep(Duration::from_millis(16));
    }
    report("the five seconds after that", costs);
    memory("with the level");

    it.frames("at rest", 300, |_| Vec::new());
    it.quiet("left alone", 6.0);
    it.focused = false;
    it.quiet("left alone while another window is used", 6.0);
    it.focused = true;
    let line = |from: Pos2, to: Pos2, count: usize| {
        move |i: usize| vec![Event::PointerMoved(from.lerp(to, i as f32 / count as f32))]
    };
    let over = |x: f32| line(pos2(x, 130.0), pos2(x, 600.0), 200);
    it.frames("mouse over the objects", 200, over(150.0));
    it.frames("mouse over the view", 200, over(900.0));
    it.frames(
        "mouse over the files",
        200,
        line(pos2(700.0, 800.0), pos2(1300.0, 1000.0), 200),
    );
    it.frame(vec![Event::PointerMoved(pos2(150.0, 400.0))]);
    it.frames("scrolling the objects", 300, |_| wheel(-3.0));
    it.frame(vec![Event::PointerMoved(pos2(1000.0, 900.0))]);
    it.frames("scrolling the files", 300, |_| wheel(-3.0));
    it.frame(vec![Event::PointerMoved(pos2(900.0, 400.0))]);

    // The last object of the level itself that has a model.
    let editor = &it.studio.level().unwrap().session().editor;
    let level_ids: Vec<u64> = editor.level().entities.keys().copied().collect();
    let one = level_ids
        .iter()
        .rev()
        .find(|&&id| editor.model(id).is_some());
    let one = *one.or(level_ids.last()).expect("an object");
    macro_rules! editor {
        () => {
            it.studio.level_mut().unwrap().session_mut().editor
        };
    }
    editor!().select([one]);
    it.frames("one object is chosen", 200, |_| Vec::new());
    let mut costs = Vec::new();
    let mut after = Vec::new();
    for i in 0..20 {
        let mut to = editor!().local(one).unwrap();
        to.translation += Vec3::new(0.1 * i as f32, 0.0, 0.0);
        let (done, took) = cost(|| editor!().set_local(one, to));
        done.unwrap();
        costs.push(took);
        after.push(it.frame(Vec::new()));
    }
    report("moving it", costs);
    report("the frame after", after);
    for (name, back) in [("undo", true), ("redo", false)] {
        let mut costs = Vec::new();
        let mut after = Vec::new();
        for _ in 0..20 {
            let editor = &mut editor!();
            let (_, took) = cost(|| if back { editor.undo() } else { editor.redo() });
            costs.push(took);
            after.push(it.frame(Vec::new()));
        }
        report(name, costs);
        report("the frame after", after);
    }
    let mut costs = Vec::new();
    assert!(editor!().begin_drag());
    for i in 0..100 {
        editor!().drag_to(&Change::Move(DVec3::X * 0.02 * f64::from(i)));
        costs.push(it.frame(Vec::new()));
    }
    editor!().cancel_drag();
    report("one object is dragged", costs);
    editor!().select(level_ids.iter().copied());
    once("the frame after choosing all", it.frame(Vec::new()));
    it.frames("everything is chosen", 100, |_| Vec::new());
    editor!().select([]);
    // First as scripts do it, then as the window does.
    for (beside, name) in [
        (false, "saving"),
        (false, "saving"),
        (true, "saving beside the window"),
        (true, "saving beside the window"),
    ] {
        let session = it.studio.level_mut().unwrap().session_mut();
        session.save_beside(beside);
        let (done, took) = cost(|| session.save(true));
        done.unwrap();
        once(name, took);
        session.finish_saving();
        session.take_saved().transpose().unwrap();
    }
    it.frames("at rest in the end", 200, |_| Vec::new());
    memory("in the end");
}
