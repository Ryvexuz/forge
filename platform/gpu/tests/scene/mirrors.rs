//! What stands around, in the mirror of smooth surfaces.
use super::models::{File, HERE, factors, furthest};
use super::*;
use gpu::scene::{ModelId, Placed};

const SIZE: (u32, u32) = (640, 360);

/// Boxes, a leaning post and balls that glow, of which `mirror` is a copy below the ground.
fn things(mirror: bool) -> Vec<Instance> {
    let side = if mirror { -1.0 } else { 1.0 };
    let boxes = [
        (1, [-2.2, 1.0, -3.0], [0.5, 1.0, 0.5], 0.5),
        (2, [0.2, 0.6, -1.5], [0.6, 0.6, 0.3], -0.3),
        (3, [2.4, 1.6, -4.5], [0.4, 1.6, 0.8], 0.2),
        (4, [0.0, 2.5, -9.0], [7.0, 2.5, 0.2], 0.0),
        (2, [-0.9, 0.9, 0.0], [0.05, 0.9, 0.05], 0.0),
        (1, [1.2, 2.2, -2.6], [0.9, 0.08, 0.2], 0.4),
    ];
    boxes
        .into_iter()
        .map(|(material, [x, y, z], half, turn)| {
            Instance::at(0, material, [x, side * y, z])
                .turned(turn)
                .scaled(half)
        })
        .collect()
}

fn glowing(color: Vec3) -> Material {
    Surface {
        base_color: [0.0; 3],
        roughness: 1.0,
        emissive: color,
        ..Surface::default()
    }
    .into()
}

/// With a floor, with a copy of everything below it instead, or with neither.
#[derive(Clone, Copy, PartialEq)]
enum Below {
    Floor(f32),
    Copy,
    Nothing,
}

fn world(below: Below) -> World {
    let roughness = if let Below::Floor(roughness) = below {
        roughness
    } else {
        1.0
    };
    let floor = Surface {
        base_color: [1.0; 3],
        metallic: 1.0,
        roughness,
        ..Surface::default()
    };
    let mut instances = things(false);
    match below {
        Below::Floor(_) => instances.push(Instance::at(1, 0, [0.0; 3])),
        Below::Copy => instances.extend(things(true)),
        Below::Nothing => {}
    }
    World {
        meshes: vec![Mesh::cuboid([1.0; 3]), plane(30.0)],
        materials: vec![
            floor.into(),
            glowing([0.5, 0.05, 0.05]),
            glowing([0.05, 0.4, 0.1]),
            glowing([0.1, 0.15, 0.6]),
            glowing([0.3, 0.25, 0.1]),
        ],
        instances,
        ..World::default()
    }
}

/// Every direction has the same faint light, so what is not found shows that.
fn mirroring(share: f32) -> Environment {
    Environment {
        mirrors: share,
        ..uniform(0.05)
    }
}

fn camera(along: f32) -> Camera {
    Camera::look_at(
        [0.3 + along, 1.7, 4.0 - along],
        [0.3 * along, 0.7, -2.0],
        1.0,
    )
}

fn shot(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    scene.capture(frame, SIZE.0, SIZE.1).expect("capture")
}

/// The share of the picture in which colours are more than a tenth of the range apart.
fn apart(a: &CapturedImage, b: &CapturedImage) -> f32 {
    let (a, b) = (a.rgba.as_chunks::<4>().0, b.rgba.as_chunks::<4>().0);
    let off = |(a, b): &(&[u8; 4], &[u8; 4])| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 25);
    a.iter().zip(b).filter(off).count() as f32 / a.len() as f32
}

#[test]
fn a_mirror_on_the_ground_shows_what_stands_on_it() {
    let _gpu = serial();
    // A perfect mirror looks like a window to a copy of everything below the ground.
    let frame = Frame::new(camera(0.0), mirroring(1.0));
    let truth = shot(&mut capture(&world(Below::Copy)), &frame);
    let mut scene = capture(&world(Below::Floor(0.0)));
    // There is no picture before the first one.
    let first = shot(&mut scene, &frame);
    let image = shot(&mut scene, &frame);
    let (without, with) = (apart(&first, &truth), apart(&image, &truth));
    println!("{without} of the picture is off without, {with} with");
    assert!(without > 0.15, "{without}");
    assert!(with < 0.015, "{with}");

    // The same with the floor as a model, whose shader is another one.
    let floor = File::new(&plane(30.0), &factors([1.0; 3], 1.0, 0.0)).read();
    let mut scene = capture(&world(Below::Nothing));
    let id: ModelId = scene.renderer_mut().add_model(&floor).expect("a floor");
    let models = [Placed::new(id, HERE)];
    let frame = Frame {
        models: &models,
        ..frame
    };
    shot(&mut scene, &frame);
    let image = shot(&mut scene, &frame);
    let with = apart(&image, &truth);
    println!("{with} with a model");
    assert!(with < 0.015, "{with}");
}

#[test]
fn a_mirror_below_a_table_does_not_show_what_lies_on_it() {
    let _gpu = serial();
    // The picture has only the red top of a black table. From the floor one sees its lower side.
    let mut world = world(Below::Floor(0.0));
    world.instances = vec![
        Instance::at(1, 0, [0.0; 3]),
        Instance::at(0, 5, [0.0, 1.0, -2.0]).scaled([1.5, 0.01, 0.6]),
        Instance::at(0, 1, [0.0, 1.015, -2.0]).scaled([1.45, 0.005, 0.58]),
    ];
    world.materials.push(glowing([0.0; 3]));
    let mut scene = capture(&world);
    let camera = Camera::look_at([0.0, 2.2, 3.0], [0.0, 0.3, -1.5], 1.0);
    let frame = Frame::new(camera, mirroring(1.0));
    shot(&mut scene, &frame);
    let image = shot(&mut scene, &frame);
    // The table itself ends above the middle of the picture.
    let red = |rows: std::ops::Range<u32>| {
        let places = rows.flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
        places
            .filter(|&(x, y)| {
                let [r, g, ..] = image.pixel(x, y);
                r > g.saturating_add(40)
            })
            .count()
    };
    let (top, mirrored) = (red(0..150), red(170..SIZE.1));
    println!("{top} red pixels on the table, {mirrored} in the floor");
    assert!(top > 3_000, "{top}");
    // Its thin front edge is really seen there.
    assert!(mirrored < top / 10, "{mirrored} {top}");
}

#[test]
fn lanterns_leave_no_streaks_with_ends_in_a_mirror() {
    let _gpu = serial();
    // Rays from the floor pass behind small things that hang above it. The picture shows only their fronts, so
    // whether a ray went into one is a guess the further back it passed.
    let hang = |side: f32| {
        (0..7).map(move |i| {
            let at = i as f32 - 3.0;
            Instance::at(0, 5, [0.55 * at, side * 1.1, -4.0 - 0.9 * i as f32]).scaled([0.05; 3])
        })
    };
    let scene = |below: Below| {
        let mut world = world(below);
        world.instances = match below {
            Below::Floor(_) => vec![Instance::at(1, 0, [0.0; 3])],
            Below::Copy => hang(-1.0).collect(),
            Below::Nothing => Vec::new(),
        };
        world.instances.extend(hang(1.0));
        world.materials.push(glowing([0.8, 0.8, 0.8]));
        capture(&world)
    };
    let camera = Camera::look_at([0.0, 1.7, 3.0], [0.0, 0.3, -4.0], 0.8);
    let frame = Frame::new(camera, mirroring(1.0));
    let truth = shot(&mut scene(Below::Copy), &frame);
    let mut mirror = scene(Below::Floor(0.0));
    shot(&mut mirror, &frame);
    let image = shot(&mut mirror, &frame);
    // Only what the floor shows. A ray that goes into something from behind meets it further up in the picture
    // than it should, so a streak ends there.
    let light = |image: &CapturedImage| {
        let dark = i32::from(image.pixel(2, SIZE.1 - 3)[1]);
        let at = |x, y| i32::from(image.pixel(x, y)[1]) - dark;
        let floor = (0..SIZE.0).flat_map(|x| (SIZE.1 / 2..SIZE.1 - 1).map(move |y| (x, y)));
        let (mut all, mut step) = (0, 0);
        for (x, y) in floor {
            // The floor alternates between two neighbouring values.
            all += Some(at(x, y)).filter(|&light| light > 2).unwrap_or(0);
            step = step.max(at(x, y + 1) - at(x, y));
        }
        (all as f32, step)
    };
    let ((right, _), (shown, step)) = (light(&truth), light(&image));
    println!("{shown} for {right}, and by {step} at once where a streak ends");
    assert!(right > 20_000.0, "{right}");
    assert!((shown / right - 1.0).abs() < 0.1, "{shown} for {right}");
    assert!(step < 100, "{step}");
}

#[test]
fn a_lamp_that_may_not_be_there_does_not_outshine_what_is() {
    let _gpu = serial();
    // Lamps at night are far brighter than a screen. Even a hundredth of one is white.
    let hang = |side: f32| {
        (0..7).map(move |i| {
            let at = i as f32 - 3.0;
            Instance::at(0, 5, [0.55 * at, side * 1.1, -4.0 - 0.9 * i as f32]).scaled([0.05; 3])
        })
    };
    let scene = |below: Below| {
        let mut world = world(below);
        world.instances = match below {
            Below::Floor(_) => vec![Instance::at(1, 0, [0.0; 3])],
            Below::Copy => hang(-1.0).collect(),
            Below::Nothing => Vec::new(),
        };
        world.instances.extend(hang(1.0));
        world.materials.push(glowing([100.0; 3]));
        capture(&world)
    };
    let camera = Camera::look_at([0.0, 1.7, 3.0], [0.0, 0.3, -4.0], 0.8);
    let frame = Frame::new(camera, mirroring(1.0));
    let truth = shot(&mut scene(Below::Copy), &frame);
    let mut mirror = scene(Below::Floor(0.0));
    shot(&mut mirror, &frame);
    let image = shot(&mut mirror, &frame);
    let white = |image: &CapturedImage| {
        let floor = (0..SIZE.0).flat_map(|x| (SIZE.1 / 2..SIZE.1).map(move |y| (x, y)));
        floor.filter(|&(x, y)| image.pixel(x, y)[1] > 200).count() as f32
    };
    let (right, shown) = (white(&truth), white(&image));
    println!("{shown} pixels are white, and {right} should be");
    assert!(right > 200.0, "{right}");
    assert!((shown / right - 1.0).abs() < 0.25, "{shown} for {right}");
}

#[test]
fn mirrors_follow_a_moving_eye() {
    let _gpu = serial();
    let mut scene = capture(&world(Below::Floor(0.0)));
    for step in 0..=6 {
        shot(
            &mut scene,
            &Frame::new(camera(step as f32 * 0.1), mirroring(1.0)),
        );
    }
    let last = Frame::new(camera(0.7), mirroring(1.0));
    let moving = shot(&mut scene, &last);
    let truth = shot(&mut capture(&world(Below::Copy)), &last);
    let off = apart(&moving, &truth);
    println!("{off} of the picture is off");
    assert!(off < 0.022, "{off}");
    // After a jump the last picture is of no use.
    let away = Frame::new(camera(4.0), mirroring(1.0));
    let after = shot(&mut scene, &away);
    let fresh = shot(&mut capture(&world(Below::Floor(0.0))), &away);
    assert_eq!(furthest(&after, &fresh), 0);
}

#[test]
fn mirrors_fade_with_roughness_and_can_be_left_out() {
    let _gpu = serial();
    // How much the reflection of the green box gives to the floor below it.
    let green = |image: &CapturedImage| {
        let [r, g, b] = mean(image, 330..360, 250..270);
        g - 0.5 * (r + b)
    };
    let frame = |share| Frame::new(camera(0.0), mirroring(share));
    let shares = [0.0, 0.2, 0.35, 0.5].map(|roughness| {
        let mut scene = capture(&world(Below::Floor(roughness)));
        let without = shot(&mut scene, &frame(0.0));
        shot(&mut scene, &frame(1.0));
        let with = shot(&mut scene, &frame(1.0));
        if roughness > 0.4 {
            assert_eq!(furthest(&without, &with), 0);
        }
        let half = shot(&mut scene, &frame(0.5));
        assert!(green(&half) <= green(&with));
        // Neither the setting nor the quality leaves anything behind.
        assert_eq!(furthest(&without, &shot(&mut scene, &frame(0.0))), 0);
        scene.renderer_mut().set_quality(Quality {
            mirrors: 0,
            ..Quality::HIGH
        });
        assert_eq!(furthest(&without, &shot(&mut scene, &frame(1.0))), 0);
        green(&with)
    });
    println!("{shares:?}");
    assert!(shares.is_sorted_by(|a, b| a > b), "{shares:?}");
    assert!(shares[0] > 80.0 && shares[3] < 2.0, "{shares:?}");
}

/// Prints how long the picture takes with and without mirrors on a floor that fills most of it.
#[test]
#[ignore = "measures"]
fn time_of_mirrors() {
    let _gpu = serial();
    for roughness in [0.0, 0.3] {
        let mut scene = capture(&world(Below::Floor(roughness)));
        for (share, steps) in [(0.0, 64), (1.0, 32), (1.0, 64), (1.0, 128)] {
            let quality = Quality {
                mirrors: steps,
                ..Quality::HIGH
            };
            scene.renderer_mut().set_quality(quality);
            let frame = Frame::new(camera(0.0), mirroring(share));
            let mut times = Vec::new();
            for _ in 0..40 {
                scene.capture(&frame, 1920, 1080).expect("capture");
                times.extend(scene.renderer_mut().take_gpu_times());
            }
            times.sort_by(|a, b| a.total_ms.total_cmp(&b.total_ms));
            let t = times[times.len() / 2];
            let [depth, scene, post] = [t.depth_ms, t.scene_ms, t.post_ms];
            println!(
                "rough {roughness}, share {share}, {steps} steps: depth {depth:.2}, scene {scene:.2}, post {post:.2}"
            );
        }
    }
}
