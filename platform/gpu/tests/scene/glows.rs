//! Small things that glow light what is around them.
use super::bounce::light_of;
use super::models::{File, HERE, at};
use super::*;
use gpu::scene::{Panel, Placed};

/// What a floor sends back from beside a bar that glows with a radiance of one, by adding up its side
/// and its ends as seen from there.
fn beside(bar: Vec3, half: Vec3, at: Vec3) -> f32 {
    let mut sum = 0.0;
    let steps = 60;
    for axis in [0, 2] {
        let side = (at[axis] - bar[axis]).signum();
        let front = side * (at[axis] - bar[axis]) - half[axis];
        if front <= 0.0 {
            continue;
        }
        let other = 2 - axis;
        for (i, j) in (0..steps).flat_map(|i| (0..steps).map(move |j| (i, j))) {
            let part = |i: i32| (i as f32 + 0.5) / steps as f32 * 2.0 - 1.0;
            let mut p = bar;
            p[axis] += side * half[axis];
            p[other] += part(i) * half[other];
            p[1] += part(j) * half[1];
            let ray = [p[0] - at[0], p[1] - at[1], p[2] - at[2]];
            let long = dot(ray, ray);
            let area = 4.0 * half[other] * half[1] / (steps * steps) as f32;
            sum += area * ray[1].max(0.0) * front / (long * long);
        }
    }
    sum
}

fn glowing(radiance: f32) -> Material {
    let mut out = grey(0.0, 1.0);
    out.surface.emissive = [radiance; 3];
    out
}

#[test]
fn a_bar_that_glows_lights_the_floor_beside_it() {
    let _gpu = serial();
    let (bar, half) = ([0.0, 0.1, 0.0], [0.6, 0.1, 0.1]);
    let mut scene = capture(&World {
        meshes: vec![plane(20.0), Mesh::cuboid(half)],
        materials: vec![grey(0.5, 1.0), glowing(2.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3]), Instance::at(1, 1, bar)],
        ..World::default()
    });
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    let camera = overhead(0.0, 0.0, 2.0);
    let frame = Frame::new(camera, env);
    let mut picture = |lights: &[PointLight]| {
        let frame = Frame { lights, ..frame };
        for _ in 0..60 {
            scene.capture(&frame, 64, 64).expect("render");
        }
        scene.capture(&frame, 256, 256).expect("render")
    };
    let image = picture(&[]);
    let pixel = |x: f32, z: f32| {
        let at = |v: f32| (128.0 + v * 128.0) as u32;
        (at(x), at(z))
    };
    let mut far_off = 0.0_f32;
    for (x, z) in [
        (0.0, 0.25),
        (0.0, 0.5),
        (0.3, 0.8),
        (0.5, -0.5),
        (0.9, 0.0),
        (-0.9, 0.3),
    ] {
        let (column, row) = pixel(x, z);
        let light = light_of(f32::from(image.pixel(column, row)[1]));
        // The middle of the pixel.
        let place = |i: u32| (i as f32 + 0.5 - 128.0) / 128.0;
        let exact =
            0.5 / std::f32::consts::PI * 2.0 * beside(bar, half, [place(column), 0.0, place(row)]);
        println!("{x} {z}: {light:.4}, {exact:.4} would be right");
        far_off = far_off.max((light / exact - 1.0).abs());
    }
    assert!(far_off < 0.12, "{far_off}");

    // A lamp that somebody has put there is for the same light.
    let lamp = PointLight {
        position: [0.0, 0.4, 0.0],
        color: [0.5; 3],
        radius: 0.1,
        ..PointLight::default()
    };
    let both = picture(&[lamp]);
    let (column, row) = pixel(0.0, 0.8);
    let light = light_of(f32::from(both.pixel(column, row)[1]));
    let long = 0.8_f32 * 0.8 + 0.4 * 0.4;
    let alone = 0.5 / std::f32::consts::PI * 0.5 * 0.4 / long.powf(1.5);
    println!("with a lamp {light:.4}, {alone:.4} would be right");
    assert!((light / alone - 1.0).abs() < 0.12);
}

/// The same bar with lamps that somebody has placed on its sides, which have exact highlights.
#[test]
fn a_bar_that_glows_shines_on_a_floor_as_placed_lamps_do() {
    let _gpu = serial();
    let (bar, half) = ([0.0, 0.15, 0.0], [0.8, 0.15, 0.1]);
    let world = |bar_material| World {
        meshes: vec![plane(20.0), Mesh::cuboid(half)],
        materials: vec![grey(0.1, 0.5), bar_material],
        instances: vec![Instance::at(0, 0, [0.0; 3]), Instance::at(1, 1, bar)],
        ..World::default()
    };
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    let camera = Camera::look_at([0.0, 0.8, 3.0], [0.0, 0.0, 0.6], 0.6);
    let side = PointLight {
        position: [0.0, 0.15, 0.11],
        color: [3.0 * 4.0 * half[0] * half[1]; 3],
        range: 30.0,
        panel: Some(Panel {
            across: [half[0], 0.0, 0.0],
            along: [0.0, half[1], 0.0],
        }),
        ..PointLight::default()
    };
    let picture = |world: World, lights: &[PointLight]| {
        let mut scene = capture(&world);
        let frame = Frame {
            lights,
            ..Frame::new(camera, env)
        };
        scene.capture(&frame, 256, 256).expect("render")
    };
    let glowing = picture(world(glowing(3.0)), &[]);
    let placed = picture(world(grey(0.0, 1.0)), &[side]);
    let mut worst = 0.0_f32;
    for row in (140..250).step_by(12) {
        let light = |image: &CapturedImage| light_of(mean(image, 118..138, row..row + 4)[1]);
        let (a, b) = (light(&glowing), light(&placed));
        println!("row {row}: {a:.4} for what glows, {b:.4} for a lamp");
        worst = worst.max((a / b - 1.0).abs());
    }
    println!("{worst:.2} off at most");
    assert!(worst < 0.2, "{worst}");
}

#[test]
fn light_from_far_behind_a_low_step_has_no_holes() {
    let _gpu = serial();
    // Plates of iron that lie two centimetres higher than the rest of the floor, and a glowing bar behind them.
    let iron = Surface {
        base_color: [0.5; 3],
        metallic: 0.5,
        roughness: 0.5,
        ..Surface::default()
    };
    let mut scene = capture(&World {
        meshes: vec![
            plane(30.0),
            Mesh::cuboid([12.0, 0.01, 2.0]),
            Mesh::cuboid([3.0, 0.2, 0.1]),
        ],
        materials: vec![iron.into(), glowing(20.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 0.01, 2.0]).turned(0.3),
            Instance::at(2, 1, [0.0, 0.5, -6.0]),
        ],
        ..World::default()
    });
    let mut env = dark();
    env.bounce = 1.0;
    let camera = Camera::look_at([0.0, 1.7, 14.0], [0.0; 3], 0.4);
    let frame = Frame::new(camera, env);
    for _ in 0..60 {
        scene.capture(&frame, 64, 36).expect("render");
    }
    let image = scene.capture(&frame, 960, 540).expect("render");
    // The side of the plates that faces the camera gets no light. It is three pixels high here, all else is lit.
    let at = |x: u32, y: u32| f32::from(image.pixel(x, y)[1]);
    let mut holes = 0;
    for x in 360..600 {
        let dark = (240..350).filter(|&y| {
            let around = at(x, y - 8).min(at(x, y + 8));
            around > 16.0 && at(x, y) < 0.8 * around
        });
        holes += dark.count().saturating_sub(4);
    }
    println!("{holes} pixels are holes");
    assert!(holes < 5, "{holes}");
}

/// Bars that glow, in one file with these middles.
fn bars(middles: &[Vec3]) -> File {
    let one = Mesh::cuboid([0.6, 0.1, 0.1]);
    let mut all = Mesh::default();
    for middle in middles {
        let first = all.vertices.len() as u32;
        all.indices.extend(one.indices.iter().map(|i| first + i));
        all.vertices.extend(one.vertices.iter().map(|v| Vertex {
            position: std::array::from_fn(|k| v.position[k] + middle[k]),
            ..*v
        }));
    }
    let glow = r#"{"pbrMetallicRoughness":{"baseColorFactor":[0,0,0,1]},"emissiveFactor":[1,0.8,0.5],
        "extensions":{"KHR_materials_emissive_strength":{"emissiveStrength":3}}}"#;
    File::new(&all, glow)
}

#[test]
fn a_street_in_one_model_is_lit_like_one_in_many() {
    let _gpu = serial();
    let middles: Vec<Vec3> = (0..24).map(|i| [8.0 * i as f32, 0.1, 0.0]).collect();
    let mut scene = capture(&World {
        meshes: vec![plane(400.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let renderer = scene.renderer_mut();
    let street = renderer.add_model(&bars(&middles).read()).unwrap();
    let single = renderer.add_model(&bars(&[[0.0; 3]]).read()).unwrap();
    let street = [Placed::new(street, HERE)];
    let singles: Vec<Placed> = (middles.iter())
        .map(|middle| Placed::new(single, at(*middle)))
        .collect();
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    for i in [0, 11, 23] {
        let mut picture = |models: &[Placed]| {
            let camera = overhead(middles[i][0], 0.0, 2.0);
            let frame = Frame {
                models,
                ..Frame::new(camera, env)
            };
            for _ in 0..60 {
                scene.capture(&frame, 64, 64).expect("render");
            }
            scene.capture(&frame, 128, 128).expect("render")
        };
        let [one, many] = [picture(&street), picture(&singles)];
        // Beside the bar and further away.
        for y in [84, 100, 120] {
            let [a, b] = [&one, &many].map(|image| light_of(f32::from(image.pixel(64, y)[1])));
            println!("bar {i}, row {y}: {a:.4} in one model and {b:.4} in many");
            assert!(b > 0.005 && (a / b - 1.0).abs() < 0.1);
        }
    }
}

#[test]
fn a_model_of_which_a_part_can_move_is_lit_all_the_same() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(50.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    // The second bar of the file sways, as a lantern does in the wind.
    let mut file = bars(&[[0.0, 0.1, 0.0]]);
    let times = file.floats([[0.0], [1.0]].into_iter());
    let places = file.floats([[4.0, 0.0, 0.0], [4.2, 0.0, 0.0]].into_iter());
    file.place = r#","children":[1]},{"mesh":0,"translation":[4,0,0]"#.into();
    file.more = format!(
        r#","animations":[{{"channels":[{{"sampler":0,"target":{{"node":1,"path":"translation"}}}}],
        "samplers":[{{"input":{times},"output":{places}}}]}}]"#
    );
    let renderer = scene.renderer_mut();
    let model = file.read();
    assert_eq!(model.joints(), 1);
    let whole = renderer.add_model(&model).unwrap();
    let single = renderer
        .add_model(&bars(&[[0.0, 0.1, 0.0]]).read())
        .unwrap();
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    // At rest, and with the second bar half a metre further on.
    let moved = [at([4.5, 0.0, 0.0])];
    for (joints, second) in [(&[][..], 4.0), (&moved[..], 4.5)] {
        let mut picture = |models: &[Placed], x: f32| {
            let frame = Frame {
                models,
                ..Frame::new(overhead(x, 0.0, 2.0), env)
            };
            for _ in 0..60 {
                scene.capture(&frame, 64, 64).expect("render");
            }
            let image = scene.capture(&frame, 128, 128).expect("render");
            light_of(f32::from(image.pixel(64, 100)[1]))
        };
        let one = Placed {
            joints,
            ..Placed::new(whole, HERE)
        };
        let two = [0.0, second].map(|x| Placed::new(single, at([x, 0.0, 0.0])));
        for x in [0.0, second] {
            let [a, b] = [picture(&[one], x), picture(&two, x)];
            println!("beside {x}: {a:.4} in one model and {b:.4} in two");
            assert!(b > 0.005 && (a / b - 1.0).abs() < 0.1);
        }
    }
}

#[test]
fn balls_and_blocks_that_glow_light_the_floor_below() {
    let _gpu = serial();
    // A ball sends as much to a place as a disc of its size that faces it. A block sends as much on the whole as
    // a ball with the same surface.
    let (radius, half, high) = (0.12_f32, 0.08_f32, 0.6_f32);
    let alike = (6.0 * half * half / PI).sqrt();
    for (mesh, radius) in [
        (Mesh::sphere(radius, 12), radius),
        (Mesh::cuboid([half; 3]), alike),
    ] {
        let mut scene = capture(&World {
            meshes: vec![plane(20.0), mesh],
            materials: vec![grey(0.5, 1.0), glowing(6.0)],
            instances: vec![
                Instance::at(0, 0, [0.0; 3]),
                Instance::at(1, 1, [0.0, high, 0.0]),
            ],
            ..World::default()
        });
        let mut env = dark();
        env.bounce = 1.0;
        env.sky.ground = [0.0; 3];
        let frame = Frame::new(overhead(0.0, 0.0, 3.0), env);
        let image = scene.capture(&frame, 256, 256).expect("render");
        for column in [168, 188, 208] {
            let light = light_of(mean(&image, column..column + 2, 127..129)[1]);
            // The picture shows 1.5 metres each way.
            let away = (column as f32 + 1.0 - 128.0) / 128.0 * 1.5;
            let long = away.hypot(high);
            let exact = 0.5 * 6.0 * (radius / long).powi(2) * high / long;
            println!("{away:.2} away: {light:.4}, {exact:.4} would be right");
            assert!((light / exact - 1.0).abs() < 0.2);
        }
    }
}

#[test]
fn a_post_beside_a_bulb_casts_a_shadow_with_smooth_edges() {
    let _gpu = serial();
    let (radius, high) = (0.05_f32, 0.8_f32);
    let mut scene = capture(&World {
        meshes: vec![
            plane(20.0),
            Mesh::sphere(radius, 12),
            Mesh::cuboid([0.05, 0.5, 0.05]),
        ],
        materials: vec![grey(0.5, 1.0), glowing(60.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 1, [0.0, high, 0.0]),
            // Turned, so that no edge of its shadow follows the pixels.
            Instance::at(2, 0, [0.45, 0.5, 0.2]).turned(0.4),
        ],
        ..World::default()
    });
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    let frame = Frame::new(overhead(0.0, 0.0, 3.0), env);
    let side = 256;
    let image = scene.capture(&frame, side, side).expect("render");
    // The picture shows 1.5 metres each way, and has the other side of z above.
    let light = |x: f32, z: f32| {
        let at = |v: f32| ((v / 1.5 * 0.5 + 0.5) * side as f32) as u32;
        light_of(mean(&image, at(x)..at(x) + 2, at(z)..at(z) + 2)[1])
    };
    let (dark, lit) = (light(0.9, 0.4), light(-0.9, 0.4));
    println!("{dark:.4} behind the post, {lit:.4} on the other side");
    // What a small ball that shines with 60 gives to a grey floor there.
    let long2 = 0.9 * 0.9 + 0.4 * 0.4 + high * high;
    let right = 0.5 * 60.0 * radius * radius / long2 * high / long2.sqrt();
    assert!((lit / right - 1.0).abs() < 0.1, "{lit} for {right}");
    assert!(dark < 0.35 * lit, "{dark} of {lit}");
    // At four times the size and scaled down it looks the same.
    let fine = scene.capture(&frame, 4 * side, 4 * side).expect("render");
    let mut most = 0.0_f32;
    let mut sum = 0.0;
    for (x, y) in (0..side).flat_map(|y| (0..side).map(move |x| (x, y))) {
        let right = mean(&fine, 4 * x..4 * x + 4, 4 * y..4 * y + 4)[1];
        let off = (f32::from(image.pixel(x, y)[1]) - right).abs();
        most = most.max(off);
        sum += off;
    }
    let off = sum / (side * side) as f32;
    println!("{most} of 255 off at most, {off:.3} on average");
    assert!(off < 0.6, "{off}");
}

#[test]
fn a_row_of_bulbs_lights_as_much_whichever_of_them_leads() {
    let _gpu = serial();
    // More of them than there are channels, each within reach of all.
    let bulbs = (0..9).map(|i| Instance::at(1, 1, [0.5 * i as f32 - 2.0, 0.6, 0.3]));
    let world = |posts: usize| {
        let posts = (0..posts).map(|i| {
            Instance::at(2, 0, [0.45 * i as f32 - 1.8, 0.2, -0.2]).turned(0.5 + 0.2 * i as f32)
        });
        World {
            meshes: vec![
                plane(20.0),
                Mesh::sphere(0.05, 12),
                Mesh::cuboid([0.03, 0.2, 0.03]),
            ],
            materials: vec![grey(0.5, 1.0), glowing(20.0)],
            instances: std::iter::once(Instance::at(0, 0, [0.0; 3]))
                .chain(bulbs.clone())
                .chain(posts)
                .collect(),
            ..World::default()
        }
    };
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    let frame = Frame::new(overhead(0.0, 0.0, 3.0), env);
    let side = 256;
    // On an empty floor there is nothing that pixels could find better for themselves.
    let mut empty = capture(&world(0));
    let own = empty.capture(&frame, side, side).expect("render");
    empty.renderer_mut().set_quality(Quality {
        sharp_glows: 0,
        ..Quality::HIGH
    });
    let half = empty.capture(&frame, side, side).expect("render");
    let apart = (own.rgba.iter().zip(&half.rgba)).map(|(a, b)| a.abs_diff(*b));
    let apart = apart.max().unwrap_or(0);
    println!("{apart} of 255 between both ways");
    assert!(mean(&own, 120..136, 120..136)[1] > 60.0);
    assert!(apart <= 3, "{apart}");
    // Among posts it is close to what more pixels show.
    let mut among = capture(&world(9));
    let image = among.capture(&frame, side, side).expect("render");
    let fine = among.capture(&frame, 4 * side, 4 * side).expect("render");
    let all = (0..side).flat_map(|y| (0..side).map(move |x| (x, y)));
    let off: f32 = all
        .map(|(x, y)| {
            let right = mean(&fine, 4 * x..4 * x + 4, 4 * y..4 * y + 4)[1];
            (f32::from(image.pixel(x, y)[1]) - right).abs()
        })
        .sum();
    let off = off / (side * side) as f32;
    println!("{off:.3} of 255 off on average");
    assert!(off < 1.0, "{off}");
}

#[test]
fn light_that_is_kept_for_a_frame_looks_like_light_found_anew() {
    let _gpu = serial();
    // Bulbs above posts, and an eye that goes past them and turns.
    let bulbs = (0..6).map(|i| Instance::at(1, 1, [0.8 * i as f32 - 2.0, 0.6, 0.3]));
    let posts = (0..9).map(|i| {
        Instance::at(2, 0, [0.45 * i as f32 - 1.8, 0.2, -0.2]).turned(0.5 + 0.2 * i as f32)
    });
    let world = World {
        meshes: vec![
            plane(20.0),
            Mesh::sphere(0.05, 12),
            Mesh::cuboid([0.03, 0.2, 0.03]),
        ],
        materials: vec![grey(0.5, 1.0), glowing(20.0)],
        instances: std::iter::once(Instance::at(0, 0, [0.0; 3]))
            .chain(bulbs)
            .chain(posts)
            .collect(),
        ..World::default()
    };
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    // The one finds the light of every pixel in every frame.
    let [mut anew, mut keeps] = [true, false].map(|stills| {
        let mut scene = capture(&world);
        scene.renderer_mut().set_stills(stills);
        scene
    });
    let mut last: Option<CapturedImage> = None;
    for step in 0..24 {
        // First it stands still. Probes learn more all the time, so a pixel shows something from what is found now to
        // what was found in the frame before.
        let along = 0.03 * (step - 9_i32).max(0) as f32;
        let camera = Camera::look_at([along - 0.3, 1.1, 1.8], [0.5 * along, 0.2, -0.2], 1.0);
        let frame = Frame::new(camera, env);
        let [right, image] = [&mut anew, &mut keeps].map(|s| {
            // A game says in each frame what quality it wants.
            s.renderer_mut().set_quality(Quality {
                // Pictures that add up differ from one to the next by more than this is about.
                smoothing: Smoothing::Samples,
                ..Quality::HIGH
            });
            s.capture(&frame, 480, 270).expect("render")
        });
        assert!(!anew.renderer().stats().light_kept);
        assert_eq!(keeps.renderer().stats().light_kept, step > 0, "{step}");
        let apart = right
            .rgba
            .iter()
            .zip(&image.rgba)
            .map(|(a, b)| a.abs_diff(*b));
        let (most, sum) = apart.fold((0, 0), |(most, sum), v| (v.max(most), sum + u32::from(v)));
        let off = sum as f32 / right.rgba.len() as f32;
        println!("{step}: {most} of 255 off at most, {off:.3} on average");
        assert!(mean(&right, 100..380, 100..200)[1] > 20.0);
        if step < 10 {
            let old = last.as_ref().unwrap_or(&right).rgba.iter();
            let range = right
                .rgba
                .iter()
                .zip(old)
                .map(|(a, b)| (a.min(b), a.max(b)));
            let out = range.zip(&image.rgba);
            let out =
                out.map(|((low, high), v)| low.saturating_sub(*v).max(v.saturating_sub(*high)));
            let out = out.max().unwrap_or(0);
            assert!(out <= 1, "{step}: {out}");
        } else {
            assert!(off < 0.3, "{step}: {off}");
        }
        last = Some(right);
    }
}

#[test]
fn window_bars_in_the_light_of_a_lantern_look_as_they_do_up_close() {
    let _gpu = serial();
    // Bars right in front of a wall, and something that glows close to them. Light falls on each side of a bar in
    // another way.
    let mut instances = vec![
        Instance::at(0, 0, [0.0; 3]),
        Instance::at(1, 0, [0.0, 2.0, 6.0]),
        Instance::at(3, 1, [0.4, 1.0, 5.3]),
    ];
    for i in -14..=14 {
        let (along, wide) = (0.17 * i as f32, 0.04);
        let bar = |at, half| Instance::at(2, 0, at).scaled(half);
        instances.push(bar([along, 1.0, 5.85], [wide, 1.5, 0.05]));
        instances.push(bar([0.0, 1.0 + along, 5.85], [3.0, wide, 0.05]));
    }
    let mut scene = capture(&World {
        meshes: vec![
            plane(20.0),
            Mesh::cuboid([6.0, 2.0, 0.1]),
            Mesh::cuboid([1.0; 3]),
            Mesh::cuboid([0.6, 0.1, 0.1]),
        ],
        materials: vec![grey(0.5, 1.0), glowing(6.0)],
        instances,
        ..World::default()
    });
    let mut env = dark();
    env.bounce = 1.0;
    env.sky.ground = [0.0; 3];
    let camera = Camera::look_at([-0.6, 1.4, 0.0], [0.2, 0.7, 6.0], 0.5);
    let frame = Frame::new(camera, env);
    let (width, height) = (320, 180);
    for _ in 0..60 {
        scene.capture(&frame, 64, 36).expect("render");
    }
    let image = scene.capture(&frame, width, height).expect("render");
    let fine = scene
        .capture(&frame, 4 * width, 4 * height)
        .expect("render");
    let (mut far, mut sum) = (0, 0.0);
    for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
        let right = mean(&fine, 4 * x..4 * x + 4, 4 * y..4 * y + 4)[1];
        let off = (f32::from(image.pixel(x, y)[1]) - right).abs();
        far += usize::from(off > 40.0);
        sum += off;
    }
    let off = sum / (width * height) as f32;
    println!("{far} pixels are far off, and all by {off:.2} on average");
    // One look at a time for four pixels leaves some. Where a bar 10 centimetres in front of the wall counts as the
    // same surface there are 2,200, and 2,700 where one of the four around is taken as it is.
    assert!(far < 1100, "{far} pixels are far off");
}
