//! The size of lights, and the shadows of lamps.
use super::*;
use gpu::scene::{MAX_LIGHTS, Panel, Quality};

/// Ground with a square of `half` metres at height `y` above it.
fn sheet_over_ground(half: f32, y: f32) -> World {
    World {
        meshes: vec![plane(20.0), plane(half)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, y, 0.0]),
        ],
        ..World::default()
    }
}

/// How bright each column of the middle rows is, from 0 in full shadow to 1 in full light.
fn profile(image: &CapturedImage) -> Vec<f32> {
    let (w, h) = (image.width, image.height);
    let linear = |v: f32| (v / 255.0).powf(2.2);
    let row = (0..w).map(|x| linear(mean(image, x..x + 1, h / 2 - 8..h / 2 + 8)[1]));
    let row: Vec<f32> = row.collect();
    let most = row.iter().copied().fold(0.0, f32::max);
    row.iter().map(|v| v / most).collect()
}

/// Columns between a tenth and nine tenths of the light.
fn edge(row: &[f32]) -> usize {
    row.iter().filter(|v| (0.1..0.9).contains(*v)).count()
}

#[test]
fn shadows_of_the_sun_soften_with_distance() {
    let _gpu = serial();
    // One edge of the shadow lies under the middle of the picture, 200 pixels to the metre.
    let width = |y: f32, quality: Quality| {
        let mut scene = capture(&sheet_over_ground(4.0, y));
        scene.renderer_mut().set_quality(quality);
        let mut env = sunny(unit([-1.0, 1.0, 0.0]), 4.0);
        env.sun.size = 0.03;
        env.sun.shadow_distance = 120.0;
        let mut camera = overhead(4.0 + y, 0.0, 2.0);
        camera.eye[1] = y.min(1.5) * 0.9;
        let image = scene.capture(&Frame::new(camera, env), 256, 256).unwrap();
        let metres = camera.eye[1] / 256.0;
        let row = profile(&image);
        assert!(
            row[4] < 0.05 && row[251] > 0.95,
            "{y}: {} {}",
            row[4],
            row[251]
        );
        edge(&row) as f32 * metres
    };
    let [near, far] = [0.6, 6.0].map(|y| width(y, Quality::HIGH));
    // Half its size to each side over the slanted way of 1.41 y, spread by the slanted ground.
    // A tent has eight tenths of its light within 0.55 of its foot.
    let expected = |y: f32| 0.55 * 2.0 * 0.03 * y * 2.0;
    assert!((0.5..2.0).contains(&(far / expected(6.0))), "{far}");
    assert!(near < 0.35 * far, "{near} {far}");
    let hard = [0.6, 6.0].map(|y| width(y, Quality::LOW));
    assert!(
        (hard[0] - hard[1]).abs() < 0.03 && hard[1] < 0.5 * far,
        "{hard:?}"
    );
}

#[test]
fn light_through_a_narrow_gap_has_no_dark_specks() {
    let _gpu = serial();
    // Ten centimetres between two sheets, half a metre up.
    let mut world = sheet_over_ground(2.0, 0.5);
    world.instances[1] = Instance::at(1, 0, [-2.05, 0.5, 0.0]);
    world.instances.push(Instance::at(1, 0, [2.05, 0.5, 0.0]));
    let mut scene = capture(&world);
    let mut env = sunny([0.0, 1.0, 0.0], 4.0);
    env.sun.size = 0.03;
    env.sun.shadow_distance = 120.0;
    let frame = Frame::new(overhead(0.0, 0.0, 0.45), env);
    let image = scene.capture(&frame, 256, 256).unwrap();
    let middle = (20..236).flat_map(|y| (122..134).map(move |x| (x, y)));
    let light: Vec<u8> = middle.map(|(x, y)| image.pixel(x, y)[1]).collect();
    let (low, high) = (light.iter().min().unwrap(), light.iter().max().unwrap());
    assert!(*high > 100 && high - low < 40, "{low} to {high}");
    assert!(image.pixel(10, 128)[1] < 20);
}

#[test]
fn lamps_cast_shadows_all_around() {
    let _gpu = serial();
    // A lamp in the middle of a room, and a small tile halfway to each of its six sides.
    let turned = |axis: usize, side: f32| {
        let mut rows = [[0.0; 4]; 3];
        rows[axis][1] = 1.0;
        rows[(axis + 1) % 3][2] = 1.0;
        rows[(axis + 2) % 3][0] = 1.0;
        rows[axis][3] = side;
        rows
    };
    let mut world = World {
        meshes: vec![plane(3.0), plane(0.3)],
        materials: vec![grey(0.6, 1.0)],
        ..World::default()
    };
    for (axis, side) in (0..3).flat_map(|axis| [(axis, 1.0), (axis, -1.0)]) {
        for (mesh, at) in [(0, 3.0), (1, 1.5)] {
            world.instances.push(Instance {
                mesh,
                material: 0,
                transform: turned(axis, side * at),
            });
        }
    }
    let mut scene = capture(&world);
    let lamp = |shadow| {
        [PointLight {
            color: [20.0; 3],
            range: 30.0,
            shadow,
            ..PointLight::default()
        }]
    };
    for (axis, side) in (0..3).flat_map(|axis| [(axis, 1.0), (axis, -1.0)]) {
        // From beside the tile towards the wall behind it.
        let mut eye = [0.0; 3];
        eye[axis] = side * 1.6;
        let mut forward = [0.0; 3];
        forward[axis] = side;
        let mut up = [0.0; 3];
        up[(axis + 1) % 3] = 1.0;
        let camera = Camera {
            eye,
            forward,
            up,
            fov_y: 2.0 * 0.9_f32.atan(),
            near: 0.05,
            parallel: None,
        };
        let [dark, lit] = [true, false].map(|shadow| {
            let lights = lamp(shadow);
            let frame = Frame {
                lights: &lights,
                ..Frame::new(camera, dark())
            };
            scene.capture(&frame, 128, 128).unwrap()
        });
        // The shadow is 0.6 m to each side, and 1.4 m away the picture shows 1.26 m.
        let ratio =
            |x: std::ops::Range<u32>| mean(&dark, x.clone(), 60..68)[1] / mean(&lit, x, 60..68)[1];
        assert!(
            ratio(60..68) < 0.1,
            "axis {axis} side {side}: {}",
            ratio(60..68)
        );
        assert!(
            ratio(40..44) < 0.1 && ratio(84..88) < 0.1,
            "axis {axis} side {side}"
        );
        assert!(
            ratio(20..26) > 0.95 && ratio(102..108) > 0.95,
            "axis {axis} side {side}"
        );
    }
}

#[test]
fn a_cone_casts_a_shadow_that_softens_with_the_size_of_its_lamp() {
    let _gpu = serial();
    let mut scene = capture(&sheet_over_ground(0.5, 1.0));
    let mut shot = |radius, shadow| {
        let lights = [PointLight {
            position: [0.0, 3.0, 0.0],
            color: [30.0; 3],
            range: 20.0,
            radius,
            cone: Some(Cone {
                direction: [0.0, -1.0, 0.0],
                inner: 0.7,
                outer: 0.8,
            }),
            shadow,
            ..PointLight::default()
        }];
        let mut camera = overhead(0.75, 0.0, 0.9);
        camera.near = 0.01;
        let frame = Frame {
            lights: &lights,
            ..Frame::new(camera, dark())
        };
        profile(&scene.capture(&frame, 256, 256).unwrap())
    };
    // The light itself falls off across the picture.
    let open = shot(0.01, false);
    let mut shot = |radius| {
        let row = shot(radius, true);
        let share: Vec<f32> = row.iter().zip(&open).map(|(v, o)| v / o).collect();
        let most = share.iter().copied().fold(0.0, f32::max);
        share.iter().map(|v| v / most).collect::<Vec<f32>>()
    };
    // Light from 3 m over an edge at 1 m puts the edge of the shadow at 0.75 m.
    let sharp = shot(0.01);
    let half = sharp.iter().position(|v| *v > 0.5).unwrap() as f32;
    assert!((half - 128.0).abs() < 6.0, "{half}");
    let soft = shot(0.2);
    // Half as wide as the lamp, by the distances on both sides of the sheet.
    let expected = 0.55 * 2.0 * 0.2 * 0.5 / (0.9 / 256.0);
    let wide = edge(&soft) as f32;
    assert!((0.6..1.7).contains(&(wide / expected)), "{wide} {expected}");
    assert!(edge(&sharp) < 20, "{}", edge(&sharp));
}

#[test]
fn a_panel_lights_like_all_of_its_points_and_shows_its_shape() {
    let _gpu = serial();
    let (across, along) = ([1.0, 0.0, 0.0], [0.0, 0.0, 0.4]);
    let lights = [PointLight {
        position: [0.0, 1.0, 0.0],
        color: [2.0; 3],
        range: 50.0,
        panel: Some(Panel { across, along }),
        ..PointLight::default()
    }];
    let draw = |material: Material, camera: Camera| {
        let mut scene = capture(&World {
            meshes: vec![plane(20.0)],
            materials: vec![material],
            instances: vec![Instance::at(0, 0, [0.0; 3])],
            ..World::default()
        });
        let frame = Frame {
            lights: &lights,
            ..Frame::new(camera, dark())
        };
        scene.capture(&frame, 256, 256).unwrap()
    };
    // Its radiance is 2 over its area of 1.6. A matte floor under it, seen from the side.
    let camera = |x: f32| Camera::look_at([x, 0.7, 3.0], [x, 0.0, 0.0], 0.05);
    for x in [0.0, 0.8, 2.0] {
        let n = 200;
        let mut light = 0.0;
        for i in 0..n * n {
            let u = ((i % n) as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let v = ((i / n) as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let d = [u - x, 1.0, 0.4 * v];
            light += 2.0 / dot(d, d).powi(2) / (n * n) as f32;
        }
        let got = mean(&draw(grey(0.6, 1.0), camera(x)), 120..136, 120..136)[1];
        // The surface layer takes a few percent and gives some back as a highlight.
        let want = shown([light * 0.6 / PI; 3])[1];
        assert!(
            (got - want).abs() < 0.06 * want + 2.0,
            "at {x}: {got} not {want}"
        );
    }
    // A mirror shows a rectangle, 2.5 times as wide as deep.
    let mirror = Surface {
        base_color: [1.0; 3],
        metallic: 1.0,
        roughness: 0.02,
        ..Surface::default()
    };
    let mut from_above = overhead(0.0, 0.0, 0.5);
    from_above.fov_y = 2.0 * 1.2_f32.atan();
    let image = draw(mirror.into(), from_above);
    let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 128;
    let wide = (0..256).filter(|x| bright(*x, 128)).count() as f32;
    let deep = (0..256).filter(|y| bright(128, *y)).count() as f32;
    // The mirrored panel is 1.5 m away, where the picture shows 3.6 m.
    assert!((wide - 2.0 / 3.6 * 256.0).abs() < 12.0, "{wide} {deep}");
    assert!((deep - 0.8 / 3.6 * 256.0).abs() < 12.0, "{wide} {deep}");
    let corner = (128 + (wide * 0.42) as u32, 128 + (deep * 0.42) as u32);
    assert!(bright(corner.0, corner.1), "corners are square");
}

/// A floor under a grid of lamps, each with a small shelf below it.
fn hall(lamps: i32) -> (World, Vec<PointLight>) {
    let mut world = World {
        meshes: vec![plane(3.0 * lamps as f32), plane(0.4)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut lights = Vec::new();
    for (x, z) in (0..lamps * lamps).map(|i| (i % lamps, i / lamps)) {
        let [x, z] = [x, z].map(|v| (v as f32 - 0.5 * (lamps - 1) as f32) * 4.0);
        world.instances.push(Instance::at(1, 0, [x, 1.0, z]));
        lights.push(PointLight {
            position: [x, 2.0, z],
            color: [6.0; 3],
            range: 3.0,
            shadow: true,
            ..PointLight::default()
        });
    }
    (world, lights)
}

#[test]
fn hundreds_of_lamps_each_light_their_own_place() {
    let _gpu = serial();
    let (mut world, mut lights) = hall(20);
    // Only the floor.
    world.instances.truncate(1);
    assert!(lights.len() == 400 && lights.len() <= MAX_LIGHTS);
    for light in &mut lights {
        light.shadow = false;
    }
    let mut scene = capture(&world);
    let mut shot = |lights: &[PointLight], [x, z]: [f32; 2]| {
        let frame = Frame {
            lights,
            ..Frame::new(overhead(x, z, 12.0), dark())
        };
        scene.capture(&frame, 256, 256).unwrap()
    };
    // Each place looks the same with all lamps as with only those that reach it.
    for at in [[0.0, 0.0], [-28.0, 24.0], [30.0, 30.0]] {
        let near: Vec<PointLight> = lights
            .iter()
            .filter(|l| {
                (l.position[0] - at[0]).abs() < 16.0 && (l.position[2] - at[1]).abs() < 16.0
            })
            .copied()
            .collect();
        assert!(near.len() < 80);
        let [all, few] = [shot(&lights, at), shot(&near, at)];
        let gap = (0..256 * 256).map(|i| {
            let [a, b] = [&all, &few].map(|image| image.pixel(i % 256, i / 256)[1]);
            a.abs_diff(b)
        });
        assert!(gap.max().unwrap() <= 1);
        // Added up by hand over the picture: for each point the falloff of every lamp in range,
        // times 0.6 * 0.96 / pi for the matte floor, through the Neutral curve and sRGB.
        let light = mean(&all, 0..256, 0..256)[1];
        assert!((light - 29.9).abs() < 1.0, "{light} at {at:?}");
    }
}

#[test]
fn quality_decides_what_lamps_and_corners_cost() {
    let _gpu = serial();
    let (world, lights) = hall(3);
    let mut scene = capture(&world);
    let mut env = uniform(0.4);
    env.post.occlusion = 1.0;
    env.post.bloom = 0.2;
    let mut shot = |quality: Quality, height: f32| {
        scene.renderer_mut().set_quality(quality);
        // One thing below each lamp.
        let below = |l: &PointLight| [l.position[0], height, l.position[2]];
        let moving: Vec<_> = lights
            .iter()
            .map(|l| Instance::at(1, 0, below(l)))
            .collect();
        let frame = Frame {
            lights: &lights,
            instances: &moving,
            ..Frame::new(overhead(0.0, 0.0, 9.0), env)
        };
        let image = scene.capture(&frame, 128, 128).unwrap();
        (image, scene.renderer().stats().lamp_maps)
    };
    let (best, first) = shot(Quality::BEST, 0.5);
    assert_eq!(first, 54);
    let (_, moved) = shot(Quality::BEST, 0.6);
    assert!(moved >= 9, "{moved}");
    // Few at a time, until all are up to date again.
    let low = Quality {
        lamp_shadows: Quality::BEST.lamp_shadows,
        ..Quality::LOW
    };
    let mut frames = Vec::new();
    while frames.last() != Some(&0) {
        frames.push(shot(low, 0.5).1);
    }
    assert_eq!(frames[0], low.lamp_updates);
    assert_eq!(frames.iter().sum::<u32>(), moved);
    // Then only the parts that were left out differ.
    let (again, _) = shot(Quality::BEST, 0.5);
    assert_eq!(again.rgba, best.rgba);

    let none = Quality {
        lamp_shadows: 0,
        ..Quality::BEST
    };
    let ((open, maps), (dark, _)) = (shot(none, 0.5), shot(Quality::BEST, 0.5));
    assert_eq!(maps, 0);
    let light = |image: &CapturedImage| mean(image, 0..128, 0..128)[1];
    assert!(light(&open) > light(&dark) + 2.0);
}

#[test]
fn quality_levels_have_names() {
    for (name, level) in Quality::LEVELS {
        assert_eq!(Quality::named(name), Some(level));
    }
    assert_eq!(Quality::named("ultra"), None);
}

#[test]
fn shadows_of_lamps_stay_until_something_in_them_moves() {
    let _gpu = serial();
    let (world, lights) = hall(3);
    let mut scene = capture(&world);
    let mut shot = |x: f32, lights: &[PointLight]| {
        let moving = [Instance::at(1, 0, [x, 0.6, 0.0])];
        let frame = Frame {
            lights,
            instances: &moving,
            ..Frame::new(overhead(0.0, 0.0, 9.0), dark())
        };
        let image = scene.capture(&frame, 256, 256).unwrap();
        (image, scene.renderer().stats().lamp_maps)
    };
    let (first, drawn) = shot(1.0, &lights);
    assert_eq!(drawn, 9 * 6);
    let (same, drawn) = shot(1.0, &lights);
    assert_eq!(drawn, 0);
    assert!(first.rgba == same.rgba);
    // Only maps that look at the shelf that moves.
    let (moved, drawn) = shot(1.6, &lights);
    assert!((1..=8).contains(&drawn), "{drawn}");
    assert!(moved.rgba != first.rgba);
    // What was kept is as good as new.
    let (world, _) = hall(3);
    scene.renderer_mut().load(&world).unwrap();
    let moving = [Instance::at(1, 0, [1.6, 0.6, 0.0])];
    let frame = Frame {
        lights: &lights,
        instances: &moving,
        ..Frame::new(overhead(0.0, 0.0, 9.0), dark())
    };
    let fresh = scene.capture(&frame, 256, 256).unwrap();
    assert_eq!(scene.renderer().stats().lamp_maps, 9 * 6);
    assert!(fresh.rgba == moved.rgba);
}
