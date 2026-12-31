//! A window that is not on the screen: it gives a screen its input and takes what it draws.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use studio_ui::accesskit::{Role, TreeUpdate};
use studio_ui::egui::{Event, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase, ViewportId};
use studio_ui::gpu_output::GpuOutput;
use studio_ui::gpu_output::gpu::wgpu;
use studio_ui::output::Tessellated;
use studio_ui::{Color32, Context, Key, Modifiers, PointerButton, Pos2, Rect, Theme, Ui, Vec2};
use studio_ui::{pos2, vec2};

use crate::memory;

/// What one frame took on the thread of the window.
#[derive(Clone, Copy, Default)]
pub struct Cost {
    /// The code of the screen and the toolkit under it: input, layout, painting.
    pub asked: Duration,
    /// Turning shapes into what the graphics card gets.
    pub turned: Duration,
    /// Handing that to the graphics card.
    pub handed: Duration,
    /// The graphics card itself.
    pub card: Option<Duration>,
    pub taken: [u64; 2],
}

impl Cost {
    pub fn whole(&self) -> Duration {
        self.asked + self.turned + self.handed
    }
}

pub struct Window {
    pub ctx: Context,
    app: Box<dyn FnMut(&mut Ui)>,
    pub size: Vec2,
    pub scale: f32,
    time: f64,
    pointer: Pos2,
    card: Option<Card>,
    tree: Option<TreeUpdate>,
}

/// The size in points and the scale, from `SIZE` in pixels and `SCALE`.
fn usual_size() -> (Vec2, f32) {
    let scale = std::env::var("SCALE").map_or(1.0, |scale| scale.parse().expect("a number"));
    let size = std::env::var("SIZE").unwrap_or_else(|_| "1920x1080".to_owned());
    let (width, height) = size.split_once('x').expect("such as 1920x1080");
    let side = |text: &str| text.parse::<f32>().expect("a number") / scale;
    (vec2(side(width), side(height)), scale)
}

impl Window {
    pub fn new(card: bool, app: impl FnMut(&mut Ui) + 'static) -> Self {
        // As for a window of the application.
        studio_ui::memory::keep_for_frames();
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        let (size, scale) = usual_size();
        Self {
            ctx,
            app: Box::new(app),
            size,
            scale,
            time: 0.0,
            pointer: pos2(-1.0, -1.0),
            card: card.then(Card::new),
            tree: None,
        }
    }

    pub fn frame(&mut self, events: Vec<Event>) -> Cost {
        self.time += 1.0 / 60.0;
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            focused: true,
            events,
            ..RawInput::default()
        };
        let window = raw.viewports.entry(ViewportId::ROOT).or_default();
        window.native_pixels_per_point = Some(self.scale);

        let before = memory::taken();
        let start = Instant::now();
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(raw, |ui| app(ui));
        let asked = start.elapsed();
        let start = Instant::now();
        let frame = Tessellated::from_output(&self.ctx, &mut output);
        let turned = start.elapsed();
        let mut cost = Cost {
            asked,
            turned,
            ..Cost::default()
        };
        let size = [self.size.x, self.size.y].map(|side| (side * self.scale).round() as u32);
        match &mut self.card {
            Some(card) => (cost.handed, cost.card) = card.draw(frame, size),
            None => frame.discard(),
        }
        let after = memory::taken();
        cost.taken = [after[0] - before[0], after[1] - before[1]];
        self.tree = output.platform_output.accesskit_update.take();
        cost
    }

    pub fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.frame(Vec::new());
        }
    }

    /// Frames until something is ready.
    pub fn until(&mut self, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(120), "no end: {what}");
            self.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(4));
        }
        self.frames(30);
    }

    /// Where a control is, by what a screen reader hears. Only this makes the tree for screen
    /// readers, as in the application, where it is there only if one runs.
    pub fn find(&mut self, role: Role, name: &str) -> Rect {
        self.find_by(role, name, |own| own == name)
    }

    /// The first control of a role whose name will do. `what` is only for the message.
    pub fn find_by(&mut self, role: Role, what: &str, named: impl Fn(&str) -> bool) -> Rect {
        self.ctx.enable_accesskit();
        self.frames(3);
        self.ctx.disable_accesskit();
        let tree = self.tree.take().expect("a tree for screen readers");
        let fits = |node: &&studio_ui::accesskit::Node| {
            node.role() == role && named(node.label().unwrap_or_default())
        };
        let found = tree.nodes.iter().map(|(_, node)| node).find(fits);
        let Some(bounds) = found.and_then(|node| node.bounds()) else {
            let all = tree.nodes.iter().map(|(_, node)| node);
            let all: Vec<_> = all
                .filter(|node| node.role() != Role::Label)
                .map(|node| format!("{:?} {:?}", node.role(), node.label()))
                .collect();
            panic!("no {role:?} {what:?} among {}", all.join(", "));
        };
        let corner = |x: f64, y: f64| pos2(x as f32, y as f32);
        self.frames(1);
        Rect::from_min_max(corner(bounds.x0, bounds.y0), corner(bounds.x1, bounds.y1))
    }

    pub fn point(&mut self, at: Pos2) -> Cost {
        self.pointer = at;
        self.frame(vec![Event::PointerMoved(at)])
    }

    pub fn press(&mut self, down: bool) -> Cost {
        self.press_with(PointerButton::Primary, down)
    }

    pub fn press_with(&mut self, button: PointerButton, down: bool) -> Cost {
        self.frame(vec![Event::PointerButton {
            pos: self.pointer,
            button,
            pressed: down,
            modifiers: Modifiers::NONE,
        }])
    }

    pub fn click(&mut self, at: Pos2) {
        // Far enough from the last one not to be a double click.
        self.time += 1.0;
        self.point(at);
        self.press(true);
        self.press(false);
        self.frames(20);
    }

    // --- cases ------------------------------------------------------------

    /// Runs a case, and says what its frames took.
    pub fn case(
        &mut self,
        case: &Case,
        count: usize,
        mut one: impl FnMut(&mut Self, usize) -> Cost,
    ) {
        if !case.wanted {
            return;
        }
        // What came before may still move.
        self.frames(30);
        let costs: Vec<Cost> = (0..count).map(|at| one(self, at)).collect();
        report(case.name, &costs);
    }

    pub fn wheel(&mut self, lines: f32, modifiers: Modifiers) -> Cost {
        self.frame(wheel(lines, modifiers))
    }

    /// Down for one half of the time and up again for the other.
    pub fn scroll(&mut self, case: &Case, at: Pos2, lines: f32) {
        self.point(at);
        self.case(case, 240, |window, i| {
            window.wheel(if i < 120 { -lines } else { lines }, Modifiers::NONE)
        });
    }

    /// Holds a button at `from` and goes to `to` and back.
    pub fn drag(&mut self, case: &Case, button: PointerButton, from: Pos2, to: Pos2) {
        if !case.wanted {
            return;
        }
        self.time += 1.0;
        self.point(from);
        self.press_with(button, true);
        self.case(case, 200, |window, i| {
            let part = 1.0 - (i as f32 / 100.0 - 1.0).abs();
            window.point(from.lerp(to, part))
        });
        self.press_with(button, false);
        self.frames(20);
    }

    /// The window becomes smaller and larger again.
    pub fn resize(&mut self, case: &Case) {
        let full = self.size;
        self.case(case, 120, |window, i| {
            let part = 1.0 - (i as f32 / 60.0 - 1.0).abs();
            window.size = (full - full * 0.3 * part).round();
            window.frame(Vec::new())
        });
        self.size = full;
        self.frames(5);
    }
}

pub struct Case {
    name: &'static str,
    wanted: bool,
}

impl Case {
    pub fn new(name: &'static str, only: Option<&str>) -> Self {
        let wanted = only.is_none_or(|only| name.contains(only));
        Self { name, wanted }
    }

    pub fn wants(&self) -> bool {
        self.wanted
    }
}

pub fn wheel(lines: f32, modifiers: Modifiers) -> Vec<Event> {
    vec![Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers,
    }]
}

pub fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
    let event = |pressed| Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers,
    };
    vec![event(true), event(false)]
}

/// Prints the head of the table that [`report`] fills.
pub fn head(screen: &str) {
    println!(
        "\n{screen:<26} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>8} {:>8}",
        "middle", "99/100", "worst", "asked", "turned", "handed", "allocs", "kB"
    );
}

/// Whole frames in milliseconds, then the parts of the middle one, then what a frame takes from
/// the memory, and the time of the graphics card.
fn report(what: &str, costs: &[Cost]) {
    let sorted = |of: &dyn Fn(&Cost) -> Duration| {
        let mut all: Vec<f64> = costs
            .iter()
            .map(|cost| of(cost).as_secs_f64() * 1e3)
            .collect();
        all.sort_by(f64::total_cmp);
        all
    };
    let middle = |all: &[f64]| all[(all.len() - 1) / 2];
    let whole = sorted(&Cost::whole);
    let mean =
        |at: usize| costs.iter().map(|cost| cost.taken[at]).sum::<u64>() / costs.len() as u64;
    print!(
        "{what:<26} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>8} {:>8.1}",
        middle(&whole),
        whole[(whole.len() - 1) * 99 / 100],
        whole[whole.len() - 1],
        middle(&sorted(&|cost| cost.asked)),
        middle(&sorted(&|cost| cost.turned)),
        middle(&sorted(&|cost| cost.handed)),
        mean(0),
        mean(1) as f64 / 1024.0,
    );
    if costs.iter().all(|cost| cost.card.is_some()) {
        let card = sorted(&|cost| cost.card.unwrap_or_default());
        print!(
            "   card {:>6.3} worst {:>6.3}",
            middle(&card),
            card[card.len() - 1]
        );
    }
    println!();
}

/// Draws into a picture on the graphics card and asks how long that took.
struct Card {
    output: GpuOutput,
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readback: wgpu::Buffer,
    target: Option<wgpu::Texture>,
}

impl Card {
    fn new() -> Self {
        let output = GpuOutput::without_window().expect("a graphics card");
        let ctx = output.context();
        println!("graphics card: {}", ctx.adapter_info.name);
        assert!(ctx.features.contains(wgpu::Features::TIMESTAMP_QUERY));
        let buffer = |usage| {
            ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("times"),
                size: 32,
                usage,
                mapped_at_creation: false,
            })
        };
        use wgpu::BufferUsages as Usage;
        Self {
            queries: ctx.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("times"),
                ty: wgpu::QueryType::Timestamp,
                count: 4,
            }),
            resolved: buffer(Usage::QUERY_RESOLVE | Usage::COPY_SRC),
            readback: buffer(Usage::MAP_READ | Usage::COPY_DST),
            target: None,
            output,
        }
    }

    fn draw(&mut self, frame: Tessellated, size: [u32; 2]) -> (Duration, Option<Duration>) {
        let ctx = self.output.context().clone();
        let old = self.target.take();
        let fits = old.filter(|it| [it.width(), it.height()] == size);
        let target = fits.unwrap_or_else(|| {
            ctx.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("window"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.output.format(),
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        });
        let view = target.create_view(&Default::default());
        let start = Instant::now();
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        self.mark(&mut encoder, 0);
        let first = self
            .output
            .draw(frame, &mut encoder, &view, size, Some(Color32::BLACK));
        self.mark(&mut encoder, 2);
        encoder.resolve_query_set(&self.queries, 0..4, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.readback, 0, 32);
        (ctx.queue).submit(first.into_iter().chain([encoder.finish()]));
        let handed = start.elapsed();

        // The next frame would only wait for this one.
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, |_| {});
        let waited = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        waited.expect("the graphics card answers");
        let ticks: Vec<u64> = {
            let bytes = self.readback.slice(..).get_mapped_range().expect("read");
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|it| u64::from_le_bytes(*it))
                .collect()
        };
        self.readback.unmap();
        let period = f64::from(ctx.queue.get_timestamp_period());
        let took = ticks[3].saturating_sub(ticks[0]) as f64 * period;
        self.target = Some(target);
        (handed, Some(Duration::from_secs_f64(took / 1e9)))
    }

    /// An empty pass that notes the time before and after it.
    fn mark(&self, encoder: &mut wgpu::CommandEncoder, first: u32) {
        drop(encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("time"),
            timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                query_set: &self.queries,
                beginning_of_pass_write_index: Some(first),
                end_of_pass_write_index: Some(first + 1),
            }),
        }));
    }
}

/// An empty folder with this name in the one for the measurements.
pub fn emptied(folder: &std::path::Path, name: &str) -> PathBuf {
    let to = folder.join(name);
    let _ = std::fs::remove_dir_all(&to);
    std::fs::create_dir_all(&to).expect("a folder to write to");
    to.canonicalize().expect("it is there")
}
