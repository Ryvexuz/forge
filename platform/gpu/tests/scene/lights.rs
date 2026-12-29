//! The size of lights, and the shadows of lamps.
use super::models::{File, at, ball, factors, furthest};
use super::*;
use gpu::scene::{MAX_LIGHTS, Panel, Placed, Quality};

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
fn a_wide_edge_under_a_low_sun_lies_where_it_should() {
    let _gpu = serial();
    // The top of a wall two metres high throws its shadow to the middle of the picture. Each centimetre that a map
    // is read above the ground would move the edge by five. From this height the first map and the second both have it,
    // and wide edges come from the second.
    let low = 12.0_f32.to_radians();
    let mut world = sheet_over_ground(0.01, 0.0);
    world.meshes.push(Mesh::cuboid([0.02, 1.0, 8.0]));
    world.instances[1] = Instance::at(2, 0, [-2.0 / low.tan() - 0.02, 1.0, 0.0]);
    let mut scene = capture(&world);
    let mut env = sunny([-low.cos(), low.sin(), 0.0], 12.0);
    env.sun.size = 0.03;
    env.sun.shadow_distance = 100.0;
    let mut camera = overhead(0.0, 0.0, 10.2);
    camera.fov_y = 2.0 * (2.5_f32 / 10.2).atan();
    let metres = 5.0 / 256.0;
    let image = scene.capture(&Frame::new(camera, env), 256, 256).unwrap();
    let row = profile(&image);
    let half = row.iter().position(|v| *v > 0.5).expect("light");
    let off = (half as f32 - 128.0) * metres;
    // How far single pixels are from the mean of those around them.
    let at = |x: u32, y: u32| f32::from(image.pixel(x, y)[1]);
    let inside = (1..255).flat_map(|y| (1..255).map(move |x| (x, y)));
    let speck = inside.map(|(x, y)| {
        let around = [at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1)];
        (at(x, y) - around.iter().sum::<f32>() / 4.0).abs()
    });
    let speck = speck.fold(0.0, f32::max);
    println!(
        "the edge is {off} m off, and {} wide, specks of {speck}",
        edge(&row) as f32 * metres
    );
    assert!(row[4] < 0.05 && row[251] > 0.95, "{} {}", row[4], row[251]);
    assert!(off.abs() < 0.1, "{off}");
    assert!(speck < 12.0, "{speck}");
}

#[test]
fn the_ground_behind_a_wall_is_dark_up_to_it_under_a_low_sun() {
    let _gpu = serial();
    // Half a metre of wall in a sun four degrees high, whose shadow is seven metres long. What is less than about a
    // metre away along such light can hardly be told from the ground itself in a map of shadows.
    let low = 4.0_f32.to_radians();
    let mut world = sheet_over_ground(0.01, 0.0);
    world.meshes.push(Mesh::cuboid([0.02, 0.25, 8.0]));
    world.instances[1] = Instance::at(2, 0, [-2.0, 0.25, 0.0]);
    let mut scene = capture(&world);
    let mut env = sunny([-low.cos(), low.sin(), 0.0], 12.0);
    env.sun.size = 0.03;
    env.sun.shadow_distance = 100.0;
    let mut camera = overhead(0.0, 0.0, 10.2);
    camera.fov_y = 2.0 * (2.5_f32 / 10.2).atan();
    let image = scene.capture(&Frame::new(camera, env), 256, 256).unwrap();
    let row = profile(&image);
    let column = |metres: f32| (128.0 + metres * 256.0 / 5.0) as usize;
    let behind = &row[column(-1.9)..column(2.0)];
    let most = behind.iter().copied().fold(0.0, f32::max);
    let lit = behind.iter().filter(|v| **v > 0.05).count();
    println!("behind the wall {most} of the light, more than 0.05 in {lit} columns");
    assert!(row[4] > 0.8, "{}", row[4]);
    assert!(most < 0.05, "{most}");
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

/// Holes of a few centimetres in a roof, as between leaves. Each lets a round spot of light through, with an
/// edge that gets darker step by step.
#[test]
fn small_spots_of_light_have_no_dark_specks() {
    let _gpu = serial();
    const STEP: f32 = 0.16;
    let mut world = sheet_over_ground(0.01, 0.0);
    world.meshes.push(Mesh::cuboid([0.06, 0.01, 0.08]));
    world.meshes.push(Mesh::cuboid([0.08, 0.01, 0.05]));
    world.instances.truncate(1);
    for (x, z) in (-14..=14).flat_map(|z| (-14..=14).map(move |x| (x, z))) {
        let at = [x as f32 * STEP, 2.0, z as f32 * STEP];
        let next = [at[0] + 0.5 * STEP, 2.0, at[2] + 0.02];
        world.instances.push(Instance::at(2, 0, at));
        world.instances.push(Instance::at(3, 0, next));
    }
    let mut scene = capture(&world);
    let mut env = sunny(unit([0.2, 1.0, 0.1]), 4.0);
    // In finer maps the samples that look for shade lie close enough together, and in coarser ones they
    // are not needed.
    for reach in [60.0, 120.0, 180.0, 240.0] {
        env.sun.shadow_distance = reach;
        let frame = Frame::new(overhead(0.0, 0.0, 0.8), env);
        let image = scene.capture(&frame, 256, 256).unwrap();
        let at = |x: u32, y: u32| i32::from(image.pixel(x, y)[1]);
        let (mut specks, mut lit) = (0, 0);
        for (x, y) in (1..255).flat_map(|y| (1..255).map(move |x| (x, y))) {
            let around = [at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1)];
            lit += i32::from(at(x, y) > 60);
            specks += i32::from(at(x, y) + 12 < *around.iter().min().unwrap());
        }
        println!("{reach} m: {specks} dark specks, {lit} pixels in the light");
        assert!(lit > 1_000 && specks == 0, "{reach}: {specks} {lit}");
    }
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
                takes: 255,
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

/// While something moves in the light of a lamp, what stands still there is copied, and of what bends only the
/// texels around the joints that move are drawn again.
#[test]
fn shadows_of_lamps_in_which_much_moves_are_as_good_as_new() {
    let _gpu = serial();
    let (world, lights) = hall(1);
    // Large triangles, some of which hang on both joints.
    let mesh = ball(4);
    let mut bent = File::new(&mesh, &factors([0.7; 3], 0.0, 0.6));
    let high = |y: f32| if y > 0.1 { 1.0 } else { 0.0 };
    bent.skin(mesh.vertices.iter().map(|v| high(v.position[1])));
    let bent = bent.read();
    let [mut kept, mut fresh] = [(); 2].map(|()| capture(&world));
    let model = kept.renderer_mut().add_model(&bent).unwrap();
    assert_eq!(fresh.renderer_mut().add_model(&bent).unwrap(), model);
    let mut before = None;
    for i in 0..12 {
        // One moves all the time, one from the sixth picture on, and one joint only in some of them.
        let step = i as f32 * 0.07;
        let moving = [
            Instance::at(1, 0, [step - 1.0, 0.5, -1.4]),
            Instance::at(1, 0, [-1.2, 0.7, (step - 0.35).max(0.0) - 0.8]),
        ];
        let swing = (i / 3) as f32 * 0.6;
        // Far enough apart that most of what is between them is near neither.
        let pose = [at([0.0; 3]), at([5.0, 0.0, swing])];
        let mut place = at([-1.0, 0.5, 1.1]);
        for (axis, row) in place.iter_mut().enumerate() {
            row[axis] = 0.4;
        }
        let placed = [Placed {
            joints: &pose,
            ..Placed::new(model, place)
        }];
        let frame = Frame {
            lights: &lights,
            instances: &moving,
            models: &placed,
            ..Frame::new(overhead(0.0, 0.0, 6.0), dark())
        };
        let old = kept.capture(&frame, 256, 256).unwrap();
        fresh.renderer_mut().load(&world).unwrap();
        let new = fresh.capture(&frame, 256, 256).unwrap();
        assert_eq!(fresh.renderer().stats().lamp_maps, 6);
        assert!(old.rgba == new.rgba, "picture {i}");
        assert!(before.replace(old.rgba) != Some(new.rgba), "nothing moved");
    }
}

/// Balls of several materials on a floor, all of them models, and the sun with lamps over them.
fn lit_models() -> (SceneCapture, Vec<Placed<'static>>, Vec<PointLight>) {
    let mut scene = SceneCapture::new().expect("a Vulkan or DX12 adapter");
    let paint = |metal: f32, rough: f32, more: &str| {
        format!(
            r#"{{"pbrMetallicRoughness":{{"baseColorFactor":[0.7,0.5,0.4,1],
            "metallicFactor":{metal},"roughnessFactor":{rough}}}{more}}}"#
        )
    };
    let coat = r#","extensions":{"KHR_materials_clearcoat":{"clearcoatFactor":1}}"#;
    let mut models = Vec::new();
    let mut place = |mesh: &Mesh, paint: String, x: f32, y: f32| {
        let model = File::new(mesh, &paint).read();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        models.push(Placed::new(id, at([x, y, 0.0])));
    };
    place(&plane(8.0), paint(0.0, 0.5, ""), 0.0, 0.0);
    let ball = ball(24);
    place(&ball, paint(0.0, 0.9, ""), -3.3, 1.3);
    place(&ball, paint(1.0, 0.15, ""), -1.1, 1.3);
    place(&ball, paint(0.0, 0.02, ""), 1.1, 1.3);
    place(&ball, paint(0.0, 0.6, coat), 3.3, 1.3);
    let lamp = |x: f32, z: f32, radius: f32| PointLight {
        position: [x, 2.6, z],
        color: [5.0, 4.0, 3.0],
        range: 7.0,
        radius,
        ..PointLight::default()
    };
    let spot = PointLight {
        cone: Some(Cone {
            direction: [0.2, -1.0, -0.3],
            inner: 0.3,
            outer: 0.6,
        }),
        ..lamp(0.0, 2.0, 0.05)
    };
    (
        scene,
        models,
        vec![lamp(-2.2, 1.6, 0.0), lamp(2.2, 0.8, 0.4), spot],
    )
}

fn lit_view() -> (Camera, Environment) {
    let camera = Camera::look_at([0.0, 4.0, 9.0], [0.0, 0.8, 0.0], 0.6);
    let mut env = sunny([-0.5, 1.0, 0.4], 1.0);
    env.sun.size = 0.03;
    (camera, env)
}

#[test]
fn shaders_for_plain_lamps_draw_what_general_ones_do() {
    let _gpu = serial();
    let (mut scene, models, plain) = lit_models();
    let (camera, env) = lit_view();
    // Hardly any light, but enough for the general shaders to be needed.
    let faint = PointLight {
        position: [0.0, 1.0, -6.0],
        color: [1e-6; 3],
        range: 0.5,
        ..PointLight::default()
    };
    let panel = PointLight {
        panel: Some(Panel {
            across: [0.1, 0.0, 0.0],
            along: [0.0, 0.1, 0.0],
        }),
        ..faint
    };
    let caster = PointLight {
        shadow: true,
        ..faint
    };
    for quality in [Quality::LOW, Quality::HIGH] {
        scene.renderer_mut().set_quality(quality);
        let mut shot = |more: Option<PointLight>, lamps: &[PointLight]| {
            let lights: Vec<_> = lamps.iter().copied().chain(more).collect();
            let frame = Frame {
                models: &models,
                lights: &lights,
                ..Frame::new(camera, env)
            };
            scene.capture(&frame, 320, 180).unwrap()
        };
        let fast = shot(None, &plain);
        assert!(furthest(&fast, &shot(None, &[])) > 60);
        for special in [panel, caster] {
            let general = shot(Some(special), &plain);
            let off = furthest(&fast, &general);
            assert!(off <= 1, "{off} of 255 with {special:?}");
        }
    }
}

#[test]
fn a_frame_need_not_wait_for_the_fastest_shaders() {
    let _gpu = serial();
    let (mut scene, models, lights) = lit_models();
    let (camera, env) = lit_view();
    let frame = Frame {
        models: &models,
        lights: &lights,
        ..Frame::new(camera, env)
    };
    let mut shot = |waits: bool, quality: Quality| {
        let renderer = scene.renderer_mut();
        renderer.set_wait_for_shaders(waits);
        renderer.set_quality(quality);
        let image = scene.capture(&frame, 320, 180).unwrap();
        (image, scene.renderer().stats().compiling)
    };
    assert!(!shot(true, Quality::HIGH).1, "waited");
    // Hard edges need others. The first picture asks for them.
    let (first, compiling) = shot(false, Quality::LOW);
    assert!(compiling);
    let mut tries = 0;
    let last = loop {
        let (image, compiling) = shot(false, Quality::LOW);
        assert!(furthest(&first, &image) <= 1);
        if !compiling {
            break image;
        }
        tries += 1;
        assert!(tries < 600, "they never come");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(furthest(&last, &shot(true, Quality::LOW).0), 0);
}

/// Four thin posts around a wide lamp, as of a lantern, hide a tenth of it, and a small lamp behind one of them whole.
#[test]
fn the_bars_of_a_lantern_belong_to_the_lamp() {
    let _gpu = serial();
    let mut world = World {
        meshes: vec![plane(20.0), Mesh::cuboid([0.02, 0.25, 0.02])],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut floor = |bars: bool, radius: f32| {
        world.instances.truncate(1);
        for [x, z] in [[0.2, 0.2], [-0.2, 0.2], [0.2, -0.2], [-0.2, -0.2]] {
            if bars {
                world.instances.push(Instance::at(1, 0, [x, 2.0, z]));
            }
        }
        let mut scene = capture(&world);
        let lights = [PointLight {
            position: [0.0, 2.0, 0.0],
            color: [20.0; 3],
            range: 12.0,
            radius,
            shadow: true,
            ..PointLight::default()
        }];
        let frame = Frame {
            lights: &lights,
            ..Frame::new(overhead(2.0, 2.0, 2.0), super::dark())
        };
        mean(
            &scene.capture(&frame, 160, 160).expect("render"),
            76..84,
            76..84,
        )[1]
    };
    let (open, wide) = (floor(false, 0.2), floor(true, 0.2));
    let small = floor(true, 0.02);
    println!("{open} without bars, {wide} with them, {small} from a small lamp");
    assert!((open - wide).abs() < 0.05 * open && small < 0.05 * open);
}

#[test]
fn the_glass_of_a_lamp_lets_its_light_out() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    // A ball of one metre whose upper half is of metal, so that it is two draws of one model.
    let whole = ball(24);
    let mut bulb = |glow: f32| {
        let glass = format!(r#"{{"emissiveFactor":[{glow},{glow},{glow}]}}"#);
        let middle = whole.indices.len() / 2;
        let half = |range: std::ops::Range<usize>| whole.indices[range].to_vec();
        let upper = Mesh {
            indices: half(0..middle),
            ..whole.clone()
        };
        let mut file = File::new(&upper, &format!("{{}},{glass}"));
        file.piece(&half(middle..whole.indices.len()), 1);
        scene.renderer_mut().add_model(&file.read()).unwrap()
    };
    let (glowing, dark) = (bulb(0.01), bulb(0.0));
    let lamp = [PointLight {
        position: [0.0, 1.9, 0.0],
        color: [10.0; 3],
        range: 12.0,
        shadow: true,
        ..PointLight::default()
    }];
    let mut floor = |models: &[Placed]| {
        let frame = Frame {
            models,
            lights: &lamp,
            ..Frame::new(overhead(0.0, 0.0, 12.0), super::dark())
        };
        // Beside the ball, which hides what is under it.
        let image = scene.capture(&frame, 160, 160).expect("render");
        mean(&image, 104..110, 76..84)[1]
    };
    let place = |id| [Placed::new(id, at([0.0, 2.0, 0.0]))];
    let (bare, lit, shut) = (floor(&[]), floor(&place(glowing)), floor(&place(dark)));
    println!("{bare} without a ball, {lit} in one that glows, {shut} in one that does not");
    assert!(bare > 60.0 && (bare - lit).abs() < 2.0 && shut < 3.0);
}
