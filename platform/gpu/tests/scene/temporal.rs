//! Pictures that add up over time, against pictures with many samples of the same moment.
use super::graphs::{all, def, wear};
use super::models::{File, HERE, at, ball, factors};
use super::*;
use gpu::scene::{
    Adapt, Backdrop, Blend, Display, Line, Meadow, Model, ModelId, Outline, Particle,
    ParticleBatch, ParticleLook, Placed, Post, Rows, Smoothing, Stand, StandCopy, StandLevel,
    StandPatch, WAVES, Water, WaterShape,
};
use materials::{Blend as Sort, Value};

const SIZE: (u32, u32) = (240, 160);
const STEP: f32 = 1.0 / 60.0;

fn quality(smoothing: Smoothing) -> Quality {
    Quality {
        smoothing,
        bloom: false,
        // The pictures to compare with are larger and would take finer versions, and more blades for each
        // root of grass. At a quarter they never have more than one.
        models: 0,
        plants: 25,
        ..Quality::HIGH
    }
}

/// From here on its pictures add up, drawn at this share of their size.
fn add_up(scene: &mut SceneCapture, scale: f32) {
    let renderer = scene.renderer_mut();
    renderer.set_stills(false);
    renderer.set_quality(quality(Smoothing::Temporal));
    renderer.set_scale(scale);
}

/// The last of so many pictures of what `show` hands out for each.
fn clip(
    scene: &mut SceneCapture,
    count: u32,
    mut show: impl FnMut(&mut SceneCapture, u32) -> CapturedImage,
) -> CapturedImage {
    let all = (0..count).map(|i| show(scene, i));
    all.last().expect("some pictures")
}

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// One picture on its own with four by four times four samples for each pixel.
fn truth(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    let (w, h) = SIZE;
    let renderer = scene.renderer_mut();
    renderer.set_stills(true);
    renderer.set_quality(quality(Smoothing::Samples));
    renderer.set_scale(1.0);
    let large = scene.capture(frame, w * 4, h * 4).expect("capture");
    let mut rgba = Vec::new();
    for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
        let mut sum = [0.0; 3];
        for (dx, dy) in (0..4).flat_map(|dy| (0..4).map(move |dx| (dx, dy))) {
            let p = large.pixel(x * 4 + dx, y * 4 + dy);
            sum = std::array::from_fn(|k| sum[k] + linear(p[k]) / 16.0);
        }
        rgba.extend(sum.map(|v| (srgb(v) * 255.0).round() as u8));
        rgba.push(255);
    }
    CapturedImage {
        width: w,
        height: h,
        rgba,
    }
}

fn srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// How far two pictures are apart, as a root of mean squares.
fn apart(a: &CapturedImage, b: &CapturedImage) -> f32 {
    let pairs = a.rgba.iter().zip(&b.rgba);
    let sum: f32 = pairs.map(|(a, b)| f32::from(a.abs_diff(*b)).powi(2)).sum();
    (sum / (a.width * a.height * 3) as f32).sqrt()
}

fn shot(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    scene.capture(frame, SIZE.0, SIZE.1).expect("capture")
}

/// Wires, posts and tiles, nearer and farther away.
fn lattice() -> World {
    let mut instances = vec![Instance::at(0, 0, [0.0, -1.0, 0.0])];
    for i in 0..9 {
        let x = -2.0 + 0.5 * i as f32;
        instances.push(Instance::at(1, 1, [x, 0.0, -1.0]).turned(0.1 * i as f32));
        instances.push(Instance::at(2, 2, [0.0, -0.4 + 0.2 * i as f32, -2.0]));
        instances.push(Instance::at(
            3,
            1,
            [x * 1.5, -0.98, 0.5 - 0.6 * (i % 4) as f32],
        ));
    }
    World {
        meshes: vec![
            plane(20.0),
            Mesh::cuboid([0.015, 1.0, 0.015]),
            Mesh::cuboid([5.0, 0.008, 0.008]),
            Mesh::cuboid([0.3, 0.02, 0.15]),
        ],
        materials: vec![grey(0.3, 1.0), grey(0.8, 0.8), grey(0.02, 0.8)],
        instances,
        ..World::default()
    }
}

fn day() -> Environment {
    let mut env = uniform(0.5);
    env.sun.direction = unit([0.5, 0.8, 0.4]);
    env.sun.color = [3.0; 3];
    env.sun.shadow_distance = 20.0;
    env
}

fn view(x: f32) -> Camera {
    Camera::look_at([x, 0.3, 3.0], [x * 0.8, 0.0, -1.0], 0.9)
}

/// A ball with dark and light stripes, so that one sees where its surface is.
fn striped(more: impl FnOnce(&mut File, &Mesh)) -> Model {
    let mesh = ball(24);
    let mut file = File::new(&mesh, &factors([0.8, 0.5, 0.2], 0.0, 0.8));
    let stripe = |v: &Vertex| {
        let light = (v.position[0] * 9.0).sin().mul_add(0.45, 0.55);
        [light; 3]
    };
    file.attribute("COLOR_0", mesh.vertices.iter().map(stripe));
    more(&mut file, &mesh);
    file.read()
}

#[test]
fn a_still_view_comes_close_to_many_samples() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let frame = Frame::new(view(0.2), day());
    let truth = truth(&mut scene, &frame);
    for scale in [1.0, 0.6] {
        let renderer = scene.renderer_mut();
        renderer.set_stills(false);
        renderer.set_quality(quality(Smoothing::Samples));
        renderer.set_scale(scale);
        let samples = apart(&shot(&mut scene, &frame), &truth);
        add_up(&mut scene, scale);
        let last = clip(&mut scene, 60, |scene, _| shot(scene, &frame));
        let many = apart(&last, &truth);
        println!("{scale}: {many} with time, {samples} with samples");
        assert!(many < 0.8 * samples, "{scale}: {many} {samples}");
        // By now the picture has come to rest.
        let change = apart(&last, &shot(&mut scene, &frame));
        println!("{scale}: {change} from one picture to the next");
        assert!(change < 2.0, "{scale}: {change}");
    }
}

#[test]
fn the_same_pictures_come_out_every_time() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    add_up(&mut scene, 0.77);
    let mut run = |cut: bool| {
        clip(&mut scene, 12, |scene, i| {
            let t = i as f32 * STEP;
            let models = [Placed {
                key: 5,
                ..Placed::new(model, at([4.0 * t - 1.0, 0.0, 0.0]))
            }];
            let frame = Frame {
                time: t,
                cut: cut && i == 0,
                models: &models,
                ..Frame::new(view(t), day())
            };
            shot(scene, &frame)
        })
    };
    let first = run(false);
    // Time runs backwards from the end of a clip to its start, which is as good as a cut.
    assert_eq!(first, run(false));
    assert_eq!(first, run(true));
}

#[test]
fn nothing_is_left_of_what_was_before_a_cut() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let frame = |x: f32, time: f32, cut: bool| Frame {
        time,
        cut,
        ..Frame::new(view(x), day())
    };
    add_up(&mut scene, 0.6);
    let fresh = shot(&mut scene, &frame(0.3, 0.0, false));
    for i in 1..10 {
        shot(&mut scene, &frame(0.0, i as f32 * STEP, false));
    }
    let after = shot(&mut scene, &frame(0.3, 10.0 * STEP, true));
    assert_eq!(fresh, after);
    // Somewhere else altogether nobody has to say so.
    let away = Frame {
        time: 11.0 * STEP,
        ..Frame::new(
            Camera::look_at([0.0, 0.3, 3.0], [0.0, 0.0, 9.0], 0.9),
            day(),
        )
    };
    shot(&mut scene, &away);
    let back = shot(&mut scene, &frame(0.3, 12.0 * STEP, false));
    assert_eq!(fresh, back);
}

#[test]
fn a_model_stays_sharp_however_it_moves() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let renderer = scene.renderer_mut();
    let rigid = renderer.add_model(&striped(|_, _| {})).unwrap();
    let morphed = striped(|file, mesh| file.target(mesh.vertices.iter().map(|_| [1.0, 0.0, 0.0])));
    let morphed = renderer.add_model(&morphed).unwrap();
    let skinned = striped(|file, mesh| file.skin(mesh.vertices.iter().map(|_| 0.5)));
    let skinned = renderer.add_model(&skinned).unwrap();
    const LAST: u32 = 24;
    // Three metres a second to the side.
    let x = |i: u32| 3.0 * i as f32 * STEP - 0.8;
    let mut run = |key: u64, way: u32| {
        add_up(&mut scene, 0.77);
        let show = |scene: &mut SceneCapture, i: u32, take: fn(&mut _, &Frame) -> _| {
            let weights = [x(i)];
            let pose: [Rows; 2] = [at([x(i), 0.0, 0.0]); 2];
            let models = [match way {
                0 => Placed::new(rigid, at([x(i), 0.0, 0.0])),
                1 => Placed {
                    weights: &weights,
                    ..Placed::new(morphed, HERE)
                },
                _ => Placed {
                    joints: &pose,
                    ..Placed::new(skinned, HERE)
                },
            }];
            let models = models.map(|p| Placed { key, ..p });
            let frame = Frame {
                time: i as f32 * STEP,
                cut: i == 0,
                models: &models,
                ..Frame::new(view(0.0), day())
            };
            take(scene, &frame)
        };
        let last = clip(&mut scene, LAST, |scene, i| show(scene, i, shot));
        let truth = show(&mut scene, LAST - 1, truth);
        (apart(&last, &truth), last)
    };
    let (unknown, _) = run(0, 0);
    let (known, by_place) = run(1, 0);
    println!("{known} when it knows the way, {unknown} when not");
    assert!(known < 0.9 * unknown, "{known} {unknown}");
    for way in [1, 2] {
        let (error, image) = run(1, way);
        assert!(error < known * 1.05, "{way}: {error} {known}");
        // Joints round a little differently, which a pixel at the rim may show.
        let other = apart(&image, &by_place);
        assert!(other < 0.3, "{way}: {other}");
    }
}

/// Nodes that move the points of a model by time, once for a whole surface and once for one with holes.
#[test]
fn what_nodes_move_stays_sharp() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = scene.renderer_mut().add_model(&striped(|_, _| {}));
    let model = model.unwrap();
    const LAST: u32 = 24;
    // Holes come from the stripes, so that they move along.
    let own = [
        ("color", "1.color"),
        ("roughness", "1.roughness"),
        ("offset", "4"),
        ("alpha", "1.color"),
    ];
    for (blend, wires) in [(Sort::Solid, &own[..3]), (Sort::Cut, &own[..])] {
        let going = |speed: f32| {
            let mut going = def(&[
                ("own", &[], &[]),
                ("time", &[], &[]),
                ("multiply", &[("a", "2")], &[("b", Value::Number(speed))]),
                ("join", &[("x", "3")], &[]),
                ("output", wires, &[]),
            ]);
            (going.reach, going.blend) = (2.0, blend);
            going
        };
        let [going, staying] = [3.0, 0.0].map(|speed| wear(&mut scene, &going(speed)));
        let mut run = |graph, speed: f32| {
            let dresses = [all(graph, &[])];
            let frame = |i: u32, take: &mut dyn FnMut(&Frame) -> CapturedImage| {
                let x = speed * i as f32 * STEP - 0.8;
                let models = [Placed {
                    key: 1,
                    dresses: &dresses,
                    ..Placed::new(model, at([x, 0.0, 0.0]))
                }];
                take(&Frame {
                    time: i as f32 * STEP,
                    cut: i == 0,
                    models: &models,
                    ..Frame::new(view(0.0), day())
                })
            };
            add_up(&mut scene, 0.77);
            let last = clip(&mut scene, LAST, |scene, i| {
                frame(i, &mut |frame| shot(scene, frame))
            });
            let truth = frame(LAST - 1, &mut |frame| truth(&mut scene, frame));
            (apart(&last, &truth), last)
        };
        let (known, by_place) = run(staying, 3.0);
        let (error, by_nodes) = run(going, 0.0);
        let other = apart(&by_nodes, &by_place);
        println!("{blend:?}: {error} by nodes, {known} by its place, {other} apart");
        assert!(error < known * 1.05, "{blend:?}: {error} {known}");
        assert!(other < 0.3, "{blend:?}: {other}");
    }
}

#[test]
fn nothing_trails_behind_what_moves() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    for scale in [0.77, 1.0] {
        add_up(&mut scene, scale);
        nothing_trails(&mut scene, model);
    }
}

fn nothing_trails(scene: &mut SceneCapture, model: ModelId) {
    // Nine metres a second, so far that it is out of view in the end.
    let mut run = |there: bool, count: u32| {
        clip(scene, count, |scene, i| {
            let t = i as f32 * STEP;
            let models = [Placed {
                key: 1,
                visible: there,
                ..Placed::new(model, at([9.0 * t - 2.0, 0.3, 0.2]))
            }];
            let frame = Frame {
                time: t,
                cut: i == 0,
                models: &models,
                ..Frame::new(view(0.0), day())
            };
            shot(scene, &frame)
        })
    };
    let (with, without) = (run(true, 30), run(false, 30));
    let mut worst = 0.0_f32;
    // At 0.48 s it is 2.35 m to the right. It has left the left half ten pictures ago, and its shadow has
    // about five ago. That was darker by 90, of which no more than a seventh may be left at the edges.
    for y in (0..SIZE.1 - 8).step_by(8) {
        for x in (0..SIZE.0 / 2).step_by(8) {
            let [a, b] = [&with, &without].map(|image| mean(image, x..x + 8, y..y + 8));
            worst = (0..3).map(|k| (a[k] - b[k]).abs()).fold(worst, f32::max);
        }
    }
    println!("{worst} of the shadow is left");
    assert!(worst < 90.0 / 7.0, "{worst}");
}

/// How many pixels are clearly unlike all of `truth` within two pixels around them.
fn strays(image: &CapturedImage, truth: &CapturedImage) -> usize {
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let at = |image: &CapturedImage, x: usize, y: usize, k: usize| image.rgba[(y * w + x) * 4 + k];
    let stray = |x: usize, y: usize| {
        (0..3).any(|k| {
            let around = (y - 2..=y + 2).flat_map(|v| (x - 2..=x + 2).map(move |u| (u, v)));
            let all: Vec<u8> = around.map(|(u, v)| at(truth, u, v, k)).collect();
            let (least, most) = (all.iter().min().unwrap(), all.iter().max().unwrap());
            let own = at(image, x, y, k);
            own > most.saturating_add(20) || own < least.saturating_sub(20)
        })
    };
    let places = (2..h - 2).flat_map(|y| (2..w - 2).map(move |x| (x, y)));
    places.filter(|&(x, y)| stray(x, y)).count()
}

#[test]
fn nothing_stays_on_thin_things_that_has_passed_them() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    // The first quarter is what one sees.
    let blades: Vec<Blade> = (0..3600)
        .map(|i| i % 900)
        .map(|i| Blade {
            root: [
                -2.4 + 0.16 * (i % 30) as f32,
                -1.0,
                1.0 - 0.1 * (i / 30) as f32,
            ],
            yaw: i as f32,
            height: 0.9,
            lean: 0.3,
            color: [0.2, 0.5, 0.1],
        })
        .collect();
    let meadow = Meadow::new(&blades, 30.0, 1.0).unwrap();
    let look = ParticleLook {
        blend: Blend::Add,
        ..ParticleLook::default()
    };
    // Sparks that rise in front of grass, and a camera that goes by at six metres a second. When all
    // that is thin kept what had been in front of it, sparks left 144 such pixels more than there are
    // without them, and the camera 1,895.
    let mut still = 0;
    for (speed, count) in [(0.0, 0), (0.0, 24), (6.0, 0)] {
        let mut strayed = 0;
        for i in 20..24 {
            let frame = |i: u32, with: &mut dyn FnMut(&Frame) -> CapturedImage| {
                let t = i as f32 * STEP;
                let sparks: Vec<Particle> = (0..count)
                    .map(|k| Particle {
                        position: [
                            -1.1 + 0.095 * k as f32,
                            -0.9 + (0.37 * k as f32 + 1.8 * t).fract() * 1.2,
                            1.1,
                        ],
                        size: 0.03,
                        color: [9.0, 3.0, 0.5, 1.0],
                        ..Particle::default()
                    })
                    .collect();
                let particles = [ParticleBatch {
                    look,
                    particles: &sparks,
                    bounds: ([0.0, -0.3, 1.1], 2.0),
                }];
                let x = speed * t - 1.0;
                let camera = Camera::look_at([x, 0.0, 2.6], [x, 0.0, -1.0], 0.9);
                with(&Frame {
                    time: t,
                    cut: i == 0,
                    particles: if count > 0 { &particles } else { &[] },
                    meadows: &[&meadow],
                    ..Frame::new(camera, day())
                })
            };
            let truth = frame(i, &mut |frame| truth(&mut scene, frame));
            add_up(&mut scene, 0.6);
            let last = clip(&mut scene, i + 1, |scene, i| {
                frame(i, &mut |frame| shot(scene, frame))
            });
            strayed += strays(&last, &truth);
        }
        println!("{strayed} strays with {count} sparks at {speed} metres a second");
        match (speed > 0.0, count) {
            (false, 0) => still = strayed,
            (false, _) => assert!(strayed < still + 50, "{strayed} {still}"),
            (true, _) => assert!(strayed < 1000, "{strayed}"),
        }
    }
}

#[test]
fn a_slow_camera_shows_thin_things_truer_than_samples() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let frame = |i: u32| Frame {
        time: i as f32 * STEP,
        cut: i == 0,
        ..Frame::new(view(0.004 * i as f32), day())
    };
    let truths: Vec<_> = (20..28).map(|i| truth(&mut scene, &frame(i))).collect();
    let mut error = |smoothing, scale| {
        add_up(&mut scene, scale);
        scene.renderer_mut().set_quality(quality(smoothing));
        let all: Vec<_> = (0..28).map(|i| shot(&mut scene, &frame(i))).collect();
        let pairs = all[20..].iter().zip(&truths);
        pairs.map(|(a, b)| apart(a, b)).sum::<f32>() / 8.0
    };
    for scale in [0.6, 0.77, 1.0] {
        let samples = error(Smoothing::Samples, scale);
        let temporal = error(Smoothing::Temporal, scale);
        println!("{scale}: {temporal} with time, {samples} with samples");
        assert!(temporal < 0.85 * samples, "{scale}: {temporal} {samples}");
    }
}

#[test]
fn particles_and_glass_show_at_once_and_go_at_once() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    add_up(&mut scene, 0.77);
    let puff = [Particle {
        position: [0.0, 0.2, 1.0],
        size: 1.2,
        color: [0.9, 0.2, 0.1, 0.8],
        ..Particle::default()
    }];
    let batches = [ParticleBatch {
        look: ParticleLook::default(),
        particles: &puff,
        bounds: ([0.0, 0.2, 1.0], 1.0),
    }];
    let frame = |i: u32, there: bool| Frame {
        time: i as f32 * STEP,
        cut: i == 0,
        particles: if there { &batches } else { &[] },
        ..Frame::new(view(0.0), day())
    };
    // All else is grey, so what is more red than green comes from the particle and from nothing else.
    let middle = |image: &CapturedImage| {
        let [red, green, _] = mean(image, 114..126, 62..74);
        red - green
    };
    let always = clip(&mut scene, 20, |scene, i| shot(scene, &frame(i, true)));
    let never = clip(&mut scene, 20, |scene, i| shot(scene, &frame(i, false)));
    let [always, never] = [&always, &never].map(middle);
    assert!(always - never > 30.0, "{always:?} {never:?}");
    let mut seen = Vec::new();
    for i in 0..28 {
        let there = (12..20).contains(&i);
        let now = middle(&shot(&mut scene, &frame(i, there)));
        seen.push((now - never) / (always - never));
    }
    println!("{seen:.2?}");
    // Most of it in the first picture, and all but a trace in the second.
    assert!(seen[12] > 0.7 && seen[13] > 0.9, "{seen:.2?}");
    assert!(seen[20] < 0.35 && seen[21] < 0.12, "{seen:.2?}");
}

#[test]
fn another_size_keeps_what_has_been_found() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let frame = Frame::new(view(0.2), day());
    let truth = truth(&mut scene, &frame);
    add_up(&mut scene, 0.77);
    let before = clip(&mut scene, 40, |scene, _| shot(scene, &frame));
    scene.renderer_mut().set_scale(0.68);
    let after = shot(&mut scene, &frame);
    let fresh = Frame { cut: true, ..frame };
    let fresh = shot(&mut scene, &fresh);
    let [before, after, fresh] = [before, after, fresh].map(|image| apart(&image, &truth));
    println!("{before}, then {after}, and {fresh} from nothing");
    assert!(after < before * 1.25, "{before} {after}");
    assert!(after < 0.7 * fresh, "{after} {fresh}");
}

#[test]
fn wind_moves_grass_and_plants_without_a_blur() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    // The first quarter is what one sees.
    let blades: Vec<Blade> = (0..1600)
        .map(|i| i % 400)
        .map(|i| Blade {
            root: [
                -1.6 + 0.16 * (i % 20) as f32,
                -1.0,
                1.2 - 0.12 * (i / 20) as f32,
            ],
            yaw: i as f32,
            height: 0.8,
            lean: 0.3,
            color: [0.2, 0.5, 0.1],
        })
        .collect();
    let meadow = Meadow::new(&blades, 30.0, 1.0).unwrap();
    let model = striped(|_, _| {});
    let copies = [StandCopy {
        place: at([0.6, 0.6, 0.0]),
        tint: [1.0; 3],
        sway: 3.0,
        luck: 0.5,
    }];
    let patch = StandPatch::new(&copies, model.bounds()).unwrap();
    let model = scene.renderer_mut().add_model(&model).unwrap();
    let levels = [StandLevel { model, from: 0.0 }];
    let stands = [Stand {
        patch: &patch,
        levels: &levels,
        flat: None,
        dresses: &[],
        reach: 100.0,
        shadows: true,
    }];
    let meadows = [&meadow];
    let frame = |i: u32| Frame {
        time: 3.0 + i as f32 * STEP,
        cut: i == 0,
        meadows: &meadows,
        stands: &stands,
        ..Frame::new(view(0.0), day())
    };
    let truth = truth(&mut scene, &frame(30));
    // Where all of it moves, little adds up. At full size four samples for each pixel are better then,
    // and at the smaller ones that pictures are drawn at in practice they are not.
    for (scale, most) in [(1.0, 1.3), (0.77, 0.95), (0.6, 0.9)] {
        add_up(&mut scene, scale);
        let moving = clip(&mut scene, 31, |scene, i| shot(scene, &frame(i)));
        let renderer = scene.renderer_mut();
        renderer.set_quality(quality(Smoothing::Samples));
        let samples = shot(&mut scene, &frame(30));
        let [moving, samples] = [moving, samples].map(|image| apart(&image, &truth));
        println!("{scale}: {moving} in the wind, {samples} with samples");
        assert!(moving < most * samples, "{scale}: {moving} {samples}");
    }
}

#[test]
fn marks_are_as_sharp_as_ever_and_stay_in_place() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    let models = [Placed::new(model, at([0.5, 0.2, 0.0]))];
    let lines = [Line {
        width: 2.0,
        ..Line::new([-1.0, 0.8, 0.0], [1.5, 0.5, 0.0], [1.0, 0.0, 0.0])
    }];
    let outlines = [Outline {
        models: &[0],
        color: [0.0, 1.0, 0.0, 1.0],
        width: 3.0,
        ..Outline::default()
    }];
    let frame = Frame {
        models: &models,
        lines: &lines,
        outlines: &outlines,
        ..Frame::new(view(0.0), day())
    };
    let renderer = scene.renderer_mut();
    renderer.set_quality(quality(Smoothing::Samples));
    renderer.set_stills(false);
    renderer.set_scale(0.6);
    let alone = shot(&mut scene, &frame);
    let marked = |image: &CapturedImage| -> Vec<bool> {
        let texels = image.rgba.as_chunks::<4>().0;
        let is = |p: &[u8; 4]| p[0] > 200 && p[1] < 90 || p[1] > 200 && p[0] < 90;
        texels.iter().map(is).collect()
    };
    let expected = marked(&alone);
    let all = expected.iter().filter(|m| **m).count();
    assert!(all > 200, "{all}");
    add_up(&mut scene, 0.6);
    for i in 0..10 {
        let now = marked(&shot(&mut scene, &frame));
        let other = now.iter().zip(&expected).filter(|(a, b)| a != b).count();
        assert!(other * 12 < all, "picture {i}: {other} of {all}");
    }
}

#[test]
fn views_that_cannot_add_up_have_samples_instead() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let parallel = Camera::orthographic([0.0, 0.0, 3.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], 3.0);
    let frames = [
        Frame::new(parallel, day()),
        Frame {
            display: Display::Wire,
            ..Frame::new(view(0.0), day())
        },
        Frame {
            backdrop: Backdrop::Clear,
            ..Frame::new(view(0.0), day())
        },
    ];
    let mut run = |smoothing| {
        let renderer = scene.renderer_mut();
        renderer.set_stills(false);
        renderer.set_quality(quality(smoothing));
        let pictures = frames.iter().map(|frame| shot(&mut scene, frame));
        pictures.collect::<Vec<_>>()
    };
    let samples = run(Smoothing::Samples);
    assert_eq!(samples, run(Smoothing::Temporal));
}

/// A clip of a view that goes to the side at a metre a second past something fast, drawn `dimmed` so many
/// stops and shown as much brighter again by `post`.
fn dimmed(
    scene: &mut SceneCapture,
    model: ModelId,
    stops: f32,
    post: impl Fn(&mut Post, u32),
    count: u32,
) -> Vec<CapturedImage> {
    let less = (-stops).exp2();
    (0..count)
        .map(|i| {
            let t = i as f32 * STEP;
            let mut env = day();
            env.sun.color = env.sun.color.map(|v| v * less);
            env.sky.ambient *= less;
            env.sky.disc = 0.0;
            env.sky.glow_strength = 0.0;
            post(&mut env.post, i);
            // Nobody says that it moves, so that its trail has to be found out.
            let models = [Placed::new(model, at([5.0 * t - 1.0, 0.0, 0.0]))];
            let frame = Frame {
                time: t,
                cut: i == 0,
                models: &models,
                ..Frame::new(view(t), env)
            };
            shot(scene, &frame)
        })
        .collect()
}

#[test]
fn a_night_that_eyes_are_used_to_adds_up_as_a_day_does() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    add_up(&mut scene, 0.77);
    let day = dimmed(&mut scene, model, 0.0, |_, _| {}, 16);
    let used_to_it = |post: &mut Post, _| {
        post.adapt = Some(Adapt {
            stops: [6.0; 2],
            ..Adapt::default()
        });
    };
    let night = dimmed(&mut scene, model, 6.0, used_to_it, 16);
    // The sky behind is painted, and no part of this.
    let ground = |image: &CapturedImage| CapturedImage {
        height: 60,
        rgba: image.rgba[(SIZE.0 * (SIZE.1 - 60) * 4) as usize..].to_vec(),
        ..*image
    };
    let off = apart(&ground(&day[15]), &ground(&night[15]));
    println!("{off} between day and night");
    assert!(off < 1.0, "{off}");
}

#[test]
fn a_change_of_exposure_is_seen_at_once() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    add_up(&mut scene, 0.77);
    let from = |start: u32| {
        move |post: &mut Post, i: u32| post.exposure = if i >= start { 0.25 } else { 1.0 }
    };
    let changed = dimmed(&mut scene, model, 0.0, from(12), 14);
    let always = dimmed(&mut scene, model, 0.0, from(0), 14);
    let before = apart(&changed[11], &always[11]);
    for i in [12, 13] {
        let off = apart(&changed[i], &always[i]);
        println!("{off} at {i}, {before} before");
        assert!(before > 20.0 && off < 1.0, "{i}: {off} {before}");
    }
}

#[test]
fn light_goes_out_and_eyes_get_used_to_it_as_fast_with_time_as_with_samples() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let model = striped(|_, _| {});
    let model = scene.renderer_mut().add_model(&model).unwrap();
    let both = [Smoothing::Temporal, Smoothing::Samples].map(|smoothing| {
        add_up(&mut scene, 1.0);
        scene.renderer_mut().set_quality(quality(smoothing));
        (0..40)
            .map(|i| {
                let mut env = day();
                // Somebody puts out most of the light.
                let less = if i < 10 { 1.0 } else { 0.05 };
                env.sun.color = env.sun.color.map(|v| v * less);
                env.sky.ambient *= less;
                env.post.adapt = Some(Adapt::default());
                let models = [Placed::new(model, HERE)];
                let frame = Frame {
                    time: i as f32 * STEP,
                    cut: i == 0,
                    models: &models,
                    ..Frame::new(view(0.0), env)
                };
                let image = shot(&mut scene, &frame);
                mean(&image, 0..SIZE.0, 100..SIZE.1)[1]
            })
            .collect::<Vec<_>>()
    });
    let [with, without] = &both;
    println!("{with:.1?}\n{without:.1?}");
    // It got dark, and exposure is on its way back up.
    assert!(without[10] < 0.5 * without[9] && without[39] > 1.3 * without[10]);
    for (i, (a, b)) in with.iter().zip(without).enumerate() {
        // Nothing thin goes on glowing in the light that is gone, which was 15 in the first picture.
        assert!((a - b).abs() < 1.5, "{i}: {a} {b}");
    }
}

#[test]
fn mirrors_show_the_same_with_time_as_with_samples() {
    let _gpu = serial();
    let mut world = lattice();
    world.materials[0].surface.metallic = 1.0;
    world.materials[0].surface.roughness = 0.05;
    world.materials[0].surface.base_color = [0.9; 3];
    let mut scene = capture(&world);
    let mut last = |smoothing, scale, mirrors: f32| {
        add_up(&mut scene, scale);
        scene.renderer_mut().set_quality(quality(smoothing));
        clip(&mut scene, 24, |scene, i| {
            let mut env = day();
            env.mirrors = mirrors;
            let frame = Frame {
                time: i as f32 * STEP,
                cut: i == 0,
                ..Frame::new(view(0.01 * i as f32), env)
            };
            shot(scene, &frame)
        })
    };
    let right = last(Smoothing::Samples, 1.0, 1.0);
    let without = apart(&last(Smoothing::Samples, 1.0, 0.0), &right);
    let plain = {
        let [a, b] = [(Smoothing::Temporal, 1.0), (Smoothing::Samples, 1.0)]
            .map(|(smoothing, scale)| last(smoothing, scale, 0.0));
        apart(&a, &b)
    };
    let with = apart(&last(Smoothing::Temporal, 1.0, 1.0), &right);
    println!("{with} with time, {plain} where nothing is mirrored, {without} without mirrors");
    assert!(with < plain + 0.25 * without, "{with} {plain} {without}");
}

#[test]
fn waves_leave_nothing_behind_as_they_go() {
    let _gpu = serial();
    let mut scene = capture(&lattice());
    let env = day();
    // High waves of murky water with foam that go past the posts as fast as such waves do.
    let water = |t: f32| {
        let mut waves = [[0.0; 4]; WAVES];
        waves[0] = [0.4, 2.0, 0.35, -4.5 * t];
        waves[1] = [-1.1, 2.9, 0.04, -5.5 * t];
        [Water {
            shape: WaterShape::Lake {
                middle: [0.0, -0.5, 0.0],
                right: [1.0, 0.0],
                half: [15.0; 2],
            },
            waves,
            time: f64::from(t),
            flow: [0.0; 2],
            color: [0.01, 0.05, 0.06],
            clear: 0.05,
            foam: 1.0,
            at_eye: None,
        }]
    };
    let at =
        |scene: &mut SceneCapture, i: u32, draw: fn(&mut SceneCapture, &Frame) -> CapturedImage| {
            let t = i as f32 * STEP;
            let frame = Frame {
                time: t,
                cut: i == 0,
                waters: &water(t),
                ..Frame::new(view(0.0), env)
            };
            draw(scene, &frame)
        };
    add_up(&mut scene, 1.0);
    let time = clip(&mut scene, 30, |scene, i| at(scene, i, shot));
    let still = at(&mut scene, 0, truth);
    let right = at(&mut scene, 29, truth);
    let samples = at(&mut scene, 29, shot);
    let [time, samples, moved] = [&time, &samples, &still].map(|image| apart(image, &right));
    println!("{time} with time, {samples} with samples, {moved} from the first to the last");
    // With the movement of a surface that lies still it is 1.15.
    assert!(time < 1.1 * samples, "{time} {samples}");
    assert!(time < 0.5 * moved, "{time} {moved}");
}
