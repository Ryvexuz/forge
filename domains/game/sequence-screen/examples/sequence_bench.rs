//! Measures the editor with a made-up cutscene: `sequence_bench <empty folder> [roles] [keys]`.
//!
//! Each time is a whole frame on one thread: input, layout, the accessibility tree, what the
//! level is told and turning shapes into triangles. Drawing the triangles is not part of it. The
//! window has 1920 by 1080 points. What stands in for the level only evaluates the sequence.

use std::path::Path;
use std::time::{Duration, Instant};

use sequence::{ClipDef, Curve, CutDef, Key as CurveKey, RoleDef, SequenceDef, SoundDef};
use sequence_screen::{Around, Files, Rehearsal, SequenceScreen, Thing};
use studio_ui::accesskit::TreeUpdate;
use studio_ui::egui::{
    Event, MouseWheelSource, MouseWheelUnit, PointerButton, RawInput, TouchPhase,
};
use studio_ui::{Context, Key, Modifiers, Pos2, Rect, Theme, Vec2, pos2, vec2};

const LENGTH: f32 = 300.0;

struct Bench {
    ctx: Context,
    screen: SequenceScreen,
    level: Rehearsal,
    time: f64,
    /// Where the ruler is, which knows about the playhead.
    ruler: Rect,
}

impl Bench {
    fn open(root: &Path, path: &str, roles: usize) -> Self {
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        ctx.enable_accesskit();
        let mut level = Rehearsal::default();
        for role in 0..roles {
            level
                .things
                .insert(format!("Role {role}"), Thing::default());
        }
        let screen = SequenceScreen::open(root, path).expect("the sequence");
        Self {
            ctx,
            screen,
            level,
            time: 0.0,
            ruler: Rect::NOTHING,
        }
    }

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
        let (screen, level) = (&mut self.screen, &mut self.level);
        let output = self.ctx.run_ui(raw, |ui| {
            let mut around = Around {
                stage: level,
                files: Files::default(),
                active: true,
            };
            screen.show(ui, &mut around);
        });
        let shapes = output.shapes.clone();
        let triangles = self.ctx.tessellate(shapes, output.pixels_per_point);
        std::hint::black_box(&triangles);
        let took = start.elapsed();
        self.look_for_ruler(output.platform_output.accesskit_update.as_ref());
        output.drop_without_applying_deltas();
        took
    }

    fn look_for_ruler(&mut self, tree: Option<&TreeUpdate>) {
        let nodes = tree.into_iter().flat_map(|tree| &tree.nodes);
        let mut found = nodes.filter(|(_, node)| node.label() == Some("Playhead"));
        if let Some(bounds) = found.find_map(|(_, node)| node.bounds()) {
            let corner = |x: f64, y: f64| pos2(x as f32, y as f32);
            self.ruler =
                Rect::from_min_max(corner(bounds.x0, bounds.y0), corner(bounds.x1, bounds.y1));
        }
    }

    /// Frames as often as a screen shows them, like in use.
    fn frames(
        &mut self,
        count: usize,
        mut events: impl FnMut(usize) -> Vec<Event>,
    ) -> Vec<Duration> {
        let one = |at| {
            let took = self.frame(events(at));
            std::thread::sleep(Duration::from_micros(16_667).saturating_sub(took));
            took
        };
        (0..count).map(one).collect()
    }
}

fn report(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let ms = |at: usize| times[at].as_secs_f64() * 1000.0;
    let last = times.len() - 1;
    println!(
        "{what:<40} middle {:>6.2} ms   99 of 100 {:>6.2} ms   slowest {:>6.2} ms   ({} frames)",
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

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn wheel(lines: f32, modifiers: Modifiers) -> Vec<Event> {
    vec![Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: Vec2::new(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Unknown,
        modifiers,
    }]
}

/// Roles that all go about, with the keys spread evenly over their nine curves, five clips for
/// each, and cuts and sounds.
fn large(roles: usize, keys: usize) -> SequenceDef {
    let each = keys / roles / 9;
    let curve = |of: usize| {
        let key = |at: usize| {
            let value = ((at * 7 + of * 13) % 23) as f32 / 4.0;
            CurveKey::new(LENGTH * at as f32 / each as f32, value)
        };
        Curve::new((0..each).map(key).collect())
    };
    let role = |number: usize| {
        let mut role = RoleDef {
            name: format!("Role {number}"),
            ..RoleDef::default()
        };
        for (axis, one) in role.moves.curves_mut().enumerate() {
            *one = curve(number + axis);
        }
        let clip = |at: usize| ClipDef {
            at: LENGTH * at as f32 / 5.0,
            length: LENGTH / 5.0 + 1.0,
            clip: "walk".to_owned(),
            ..ClipDef::default()
        };
        role.clips = (0..5).map(clip).collect();
        role
    };
    let cut = |at: usize| CutDef {
        at: at as f32 * 5.0,
        camera: Some(format!("Role {}", at % roles)),
        blend: 0.0,
    };
    let sound = |at: usize| SoundDef {
        at: at as f32 * 3.0,
        sound: "bell.wav".to_owned(),
        ..SoundDef::default()
    };
    SequenceDef {
        length: LENGTH,
        roles: (0..roles).map(role).collect(),
        cuts: (0..60).map(cut).collect(),
        sounds: (0..100).map(sound).collect(),
        ..SequenceDef::default()
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let root = args.next().expect("name a folder to write to");
    let mut number = |usual: usize| {
        args.next()
            .map_or(usual, |n| n.parse().expect("a whole number"))
    };
    let (roles, keys) = (number(200), number(50_000));
    let root = Path::new(&root);
    std::fs::create_dir_all(root).expect("the folder");
    let def = large(roles, keys);
    let text = def.to_json().expect("it can be written");
    std::fs::write(root.join("large.bsseq"), &text).expect("the file");
    let count: usize = (def.roles.iter())
        .flat_map(|role| role.moves.curves())
        .map(|curve| curve.0.len())
        .sum();
    println!("{roles} roles, {count} keys, {} KB", text.len() / 1024);

    let start = Instant::now();
    let mut bench = Bench::open(root, "large.bsseq", roles);
    println!(
        "opening the file{:>31.2} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
    report("first frames", bench.frames(3, |_| Vec::new()));
    let middle = pos2(900.0, 400.0);
    bench.frames(5, |_| vec![Event::PointerMoved(middle)]);
    report("nothing happens", bench.frames(120, |_| Vec::new()));
    report(
        "the pointer goes over the tracks",
        bench.frames(120, |at| {
            let by = at as f32;
            vec![Event::PointerMoved(
                middle + vec2(by * 3.0 - 180.0, by * 2.0 - 100.0),
            )]
        }),
    );
    bench.frames(1, |_| vec![Event::PointerMoved(middle)]);
    let scroll = |at: usize| wheel(if at < 60 { -3.0 } else { 3.0 }, Modifiers::NONE);
    report("scrolling through the tracks", bench.frames(120, scroll));
    let zoom = |at: usize| wheel(if at < 60 { 0.5 } else { -0.5 }, Modifiers::CTRL);
    report("zooming in and out", bench.frames(120, zoom));
    // The wheel stops at the closest view, so it is now far away from the cutscene.
    bench.screen.command("everything");
    bench.frames(2, |_| Vec::new());

    // With everything open, and later all keys chosen.
    bench.screen.command("open_all");
    report("opening all tracks", bench.frames(2, |_| Vec::new()));
    report("scrolling with all tracks open", bench.frames(120, scroll));
    bench.screen.command("run");
    report("playing", bench.frames(180, |_| Vec::new()));
    bench.screen.command("run");
    bench.frames(2, |_| Vec::new());
    // Below the notes, in the first half.
    let ruler = bench.ruler.lerp_inside(vec2(0.3, 0.8));
    bench.frames(2, |_| vec![Event::PointerMoved(ruler)]);
    bench.frames(1, |_| vec![button(ruler, true)]);
    let before = bench.screen.time();
    report(
        "dragging the playhead",
        bench.frames(120, |at| {
            vec![Event::PointerMoved(ruler + vec2(at as f32 * 4.0, 0.0))]
        }),
    );
    bench.frames(1, |_| vec![button(ruler, false)]);
    let after = bench.screen.time();
    assert!(
        (after - before).abs() > 1.0,
        "the playhead was not dragged: from {before} to {after}, at {ruler:?} in {:?}",
        bench.ruler
    );

    bench.screen.command("select_all");
    report("choosing everything", bench.frames(2, |_| Vec::new()));
    let revision = bench.screen.revision();
    report(
        "moving everything by a frame",
        bench.frames(30, |_| key(Key::ArrowRight, Modifiers::ALT)),
    );
    assert!(bench.screen.revision() > revision, "nothing was moved");
    report(
        "undoing and redoing that",
        bench.frames(30, |at| match at % 2 {
            0 => key(Key::Z, Modifiers::CTRL),
            _ => key(Key::Z, Modifiers::CTRL | Modifiers::SHIFT),
        }),
    );
    bench.screen.command("curves");
    report(
        "opening the curves of everything",
        bench.frames(2, |_| Vec::new()),
    );
    report("the curves of everything", bench.frames(60, |_| Vec::new()));

    bench.screen.command("select_none");
    report("nothing chosen", bench.frames(30, |_| Vec::new()));
    let start = Instant::now();
    bench.screen.save().expect("it is written");
    println!("saving{:>41.2} ms", start.elapsed().as_secs_f64() * 1000.0);
}
