//! Parallel views.
use super::*;

/// The view of a level editor: along `forward`, `height` metres from bottom to top.
fn parallel(eye: Vec3, forward: Vec3, up: Vec3, height: f32) -> Camera {
    Camera::orthographic(eye, forward, up, height)
}

/// Middle and size in pixels of what is brighter than a tenth.
fn spot(image: &CapturedImage) -> [f32; 4] {
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for y in 0..image.height {
        for x in 0..image.width {
            if image.pixel(x, y).iter().any(|v| *v > 25) {
                for (k, v) in [x as f32, y as f32].into_iter().enumerate() {
                    low[k] = low[k].min(v);
                    high[k] = high[k].max(v + 1.0);
                }
            }
        }
    }
    [
        0.5 * (low[0] + high[0]),
        0.5 * (low[1] + high[1]),
        high[0] - low[0],
        high[1] - low[1],
    ]
}

#[test]
fn a_parallel_view_shows_everything_in_scale() {
    let _gpu = serial();
    let glow: Material = Surface {
        emissive: [1.0; 3],
        ..Surface::default()
    }
    .into();
    let views = [
        ([0.0, -1.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.6, -0.64, -0.48], [0.0, 1.0, 0.0]),
    ];
    let eye = [2.0, 1.0, -3.0];
    for (forward, up) in views {
        let forward = unit(forward);
        let cross = |a: Vec3, b: Vec3| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let right = unit(cross(forward, up));
        let above = cross(right, forward);
        // 24 m from bottom to top on 240 pixels. Near, far, and behind the eye.
        for depth in [3.0, 700.0, -40.0] {
            let at: Vec3 = std::array::from_fn(|k| {
                eye[k] + forward[k] * depth + right[k] * 7.0 - above[k] * 4.0
            });
            let mut scene = capture(&World {
                meshes: vec![Mesh::sphere(1.0, 24)],
                materials: vec![glow.clone()],
                instances: vec![Instance::at(0, 0, at)],
                ..World::default()
            });
            let mut env = dark();
            for color in [
                &mut env.sky.zenith,
                &mut env.sky.horizon,
                &mut env.sky.below,
                &mut env.sky.haze,
            ] {
                *color = [0.0; 3];
            }
            let frame = Frame::new(parallel(eye, forward, up, 24.0), env);
            let [x, y, wide, high] = spot(&scene.capture(&frame, 360, 240).unwrap());
            assert!(
                (x - 250.0).abs() < 1.1 && (y - 160.0).abs() < 1.1,
                "{forward:?} at {depth}: {x} {y}"
            );
            assert!(
                (wide - 20.0).abs() < 2.1 && (high - 20.0).abs() < 2.1,
                "{wide} {high}"
            );
        }
    }
}

#[test]
fn a_parallel_view_is_lit_like_one_from_far_away() {
    let _gpu = serial();
    // A box and a ball on the ground, a pane above them.
    let mut scene = capture(&World {
        meshes: vec![plane(30.0), Mesh::cuboid([1.0; 3]), Mesh::sphere(1.2, 32)],
        materials: vec![grey(0.5, 0.7), grey(0.7, 0.3)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 1, [-2.0, 1.0, 0.0]),
            Instance::at(2, 1, [2.0, 1.2, 1.0]),
        ],
        ..World::default()
    });
    let mut env = sunny(unit([0.5, 0.7, 0.4]), 3.0);
    env.sky.ambient = 1.0;
    env.sun.shadow_distance = 60.0;
    env.post.occlusion = 1.0;
    let forward = unit([-0.3, -0.8, -0.5]);
    let eye = |away: f32| forward.map(|v| v * -away);
    let shot = |scene: &mut SceneCapture, camera| {
        scene.capture(&Frame::new(camera, env), 240, 240).unwrap()
    };
    let flat = shot(
        &mut scene,
        parallel(eye(20.0), forward, [0.0, 1.0, 0.0], 12.0),
    );
    // The same with fog, which a parallel view leaves out.
    let mut foggy = env;
    foggy.fog.limit = 1.0;
    foggy.fog.start = 0.0;
    foggy.fog.range = 5.0;
    let camera = parallel(eye(20.0), forward, [0.0, 1.0, 0.0], 12.0);
    let clear = scene.capture(&Frame::new(camera, foggy), 240, 240).unwrap();
    assert_eq!(clear.rgba, flat.rgba);

    // Close enough to keep its shadow maps fine, far enough to see nearly parallel.
    let mut from = Camera::look_at(eye(45.0), [0.0; 3], 2.0 * (6.0_f32 / 45.0).atan());
    from.near = 10.0;
    let seen = shot(&mut scene, from);
    let average = |image: &CapturedImage, x: u32, y: u32| mean(image, x..x + 20, y..y + 20)[1];
    // Away from edges, which perspective moves.
    let mut off = 0;
    for i in 0..144 {
        let (x, y) = (i % 12 * 20, i / 12 * 20);
        let (a, b) = (average(&flat, x, y), average(&seen, x, y));
        off += usize::from((a - b).abs() > 0.08 * b + 3.0);
    }
    assert!(off < 15, "{off} of 144 parts differ");
    // Both show the dark side of the box, its shadow and lit ground.
    let greys: Vec<f32> = (0..144)
        .map(|i| average(&flat, i % 12 * 20, i / 12 * 20))
        .collect();
    let most = greys.iter().copied().fold(0.0, f32::max);
    // In shadow only the sky is left, which gives more than a third of the light.
    let dark = greys.iter().filter(|v| **v < 0.8 * most).count();
    assert!((5..60).contains(&dark), "{dark} {greys:?}");
}

#[test]
fn shadows_of_a_parallel_view_stay_in_place_at_every_scale() {
    let _gpu = serial();
    // The edge of a sheet 3 m up, with the sun at 45 degrees: its shadow ends at x = 5 + 3.
    let mut scene = capture(&World {
        meshes: vec![plane(200.0), plane(5.0)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 3.0, 0.0]),
        ],
        ..World::default()
    });
    let mut env = sunny(unit([-1.0, 1.0, 0.0]), 3.0);
    env.sun.shadow_distance = 1.0;
    for height in [4.0_f32, 40.0, 300.0] {
        let camera = parallel([8.0, 50.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0], height);
        let image = scene.capture(&Frame::new(camera, env), 200, 200).unwrap();
        let pixel = height / 200.0;
        let row: Vec<bool> = (0..200).map(|x| image.pixel(x, 100)[1] > 90).collect();
        // From the middle outwards, away from the sheet and towards it.
        assert!(row[104..].iter().all(|lit| *lit), "{height}");
        let dark = ((2.0 / pixel) as usize).clamp(2, 100);
        assert!(row[100 - dark..98].iter().all(|lit| !*lit), "{height}");
    }
}

#[test]
fn a_parallel_view_needs_a_height() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    for height in [0.0, -3.0, f32::NAN, f32::INFINITY] {
        let camera = parallel([0.0; 3], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], height);
        let result = scene.capture(&Frame::new(camera, dark()), 16, 16);
        assert!(matches!(result, Err(GpuError::InvalidInput(_))));
    }
}

#[test]
fn the_first_picture_is_like_all_that_follow() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(60.0), plane(1.0)],
        materials: vec![grey(0.5, 1.0), grey(0.7, 0.3)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 1, [0.5, 0.5, 0.0]),
        ],
        ..World::default()
    };
    let mut dusk = Environment::default();
    dusk.sun.color = [0.0; 3];
    for environment in [Environment::default(), dusk] {
        let mut scene = capture(&world);
        let camera = Camera::look_at([4.0, 3.0, 6.0], [0.0; 3], 0.9);
        let frame = Frame::new(camera, environment);
        let first = scene.capture(&frame, 128, 128).unwrap();
        for i in 1..4 {
            let next = scene.capture(&frame, 128, 128).unwrap();
            let gaps = first
                .rgba
                .iter()
                .zip(&next.rgba)
                .map(|(a, b)| a.abs_diff(*b));
            assert_eq!(gaps.max(), Some(0), "picture {i}");
        }
    }
}
