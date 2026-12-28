//! Many copies of a model, the flat pictures that stand in for them, and grass.
use super::graphs::{all, def, wear, word};
use super::models::{File, at, ball, factors, furthest};
use super::*;
use gpu::scene::{
    Backdrop, Cloth, Dress, GraphId, Ground, GroundLayer, Meadow, Model, ModelId, Particle,
    ParticleBatch, ParticleLook, Placed, Press, Quality, Rows, Smoothing, Stand, StandCopy,
    StandLevel, StandPatch,
};
use materials::{Blend, MaterialDef, Sides, Value, compile};
use std::sync::Arc;

/// A trunk, a crown that is not in the middle and a red fruit, so every side looks different. The
/// crown has the material of leaves, which are cut out.
fn tree(place: &str) -> Model {
    let mut mesh = Mesh::default();
    let add = |mesh: &mut Mesh, piece: Mesh, middle: Vec3, size: f32| {
        let first = mesh.vertices.len() as u32;
        mesh.vertices.extend(piece.vertices.iter().map(|v| Vertex {
            position: std::array::from_fn(|k| v.position[k] * size + middle[k]),
            ..*v
        }));
        let indices = piece.indices.iter();
        indices.map(|i| i + first).collect::<Vec<_>>()
    };
    let trunk = add(
        &mut mesh,
        Mesh::cuboid([0.15, 1.0, 0.15]),
        [0.0, 1.0, 0.0],
        1.0,
    );
    let crown = add(&mut mesh, ball(20), [0.2, 2.6, 0.0], 0.9);
    let fruit = add(&mut mesh, ball(12), [-0.9, 1.9, 0.3], 0.5);
    mesh.indices = trunk;
    let leaves = factors([0.1, 0.5, 0.1], 0.0, 0.9);
    let leaves = format!(r#"{{"alphaMode":"MASK",{}"#, &leaves[1..]);
    let bark = factors([0.4, 0.25, 0.1], 0.0, 0.9);
    let red = factors([0.8, 0.05, 0.05], 0.0, 0.9);
    let mut file = File::new(&mesh, &format!("{bark},{leaves},{red}"));
    file.place = place.into();
    file.piece(&crown, 1);
    file.piece(&fruit, 2);
    file.read()
}

fn copy(place: Rows) -> StandCopy {
    StandCopy {
        place,
        tint: [1.0; 3],
        sway: 0.0,
        luck: 1.0,
    }
}

/// Turned about the vertical, made larger, and moved.
fn put(p: Vec3, turn: f32, size: f32) -> Rows {
    let (s, c) = turn.sin_cos();
    [
        [c * size, 0.0, s * size, p[0]],
        [0.0, size, 0.0, p[1]],
        [-s * size, 0.0, c * size, p[2]],
    ]
}

fn looking(from: Vec3, to: Vec3) -> Camera {
    Camera {
        eye: from,
        forward: unit(std::array::from_fn(|k| to[k] - from[k])),
        up: [0.0, 1.0, 0.0],
        fov_y: 2.0 * 0.5_f32.atan(),
        near: 0.1,
        parallel: None,
    }
}

fn day() -> Environment {
    let mut env = uniform(0.5);
    env.sun.direction = unit([0.5, 0.8, 0.4]);
    env.sun.color = [3.0; 3];
    env.sun.shadow_distance = 60.0;
    env
}

fn shot(scene: &mut SceneCapture, frame: &Frame) -> CapturedImage {
    let image = scene.capture(frame, 160, 160).expect("capture");
    if let Ok(dir) = std::env::var("DEBUG_SHOTS") {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::write(format!("{dir}/s{n:03}.rgba"), &image.rgba).unwrap();
    }
    image
}

fn stand<'a>(patch: &'a StandPatch, levels: &'a [StandLevel], flat: Option<ModelId>) -> Stand<'a> {
    Stand {
        patch,
        levels,
        flat,
        dresses: &[],
        reach: 1000.0,
        shadows: true,
    }
}

fn always(model: ModelId) -> [StandLevel; 1] {
    [StandLevel { model, from: 0.0 }]
}

/// It is only there for the flat one to stand in for.
fn never(model: ModelId) -> [StandLevel; 1] {
    [StandLevel {
        model,
        from: f32::INFINITY,
    }]
}

fn cover(image: &CapturedImage, x: u32, y: u32) -> u8 {
    image.rgba[(y * image.width + x) as usize * 4 + 3]
}

/// Pixels that something covers, and their mean colour.
fn covered(image: &CapturedImage) -> (f32, [f32; 3]) {
    let (mut count, mut sum) = (0.0, [0.0; 3]);
    for y in 0..image.height {
        for x in 0..image.width {
            let p = image.pixel(x, y);
            let share = f32::from(cover(image, x, y)) / 255.0;
            count += share;
            for k in 0..3 {
                sum[k] += f32::from(p[k]) * share;
            }
        }
    }
    (count, sum.map(|v| v / count.max(1.0)))
}

#[test]
fn copies_look_like_models_that_are_placed_one_by_one() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut scene = capture(&world);
    // One that sits elsewhere in its file, and is smaller there.
    let model = tree(r#","translation":[0.3,0.1,-0.2],"scale":[0.8,0.8,0.8]"#);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let places = [
        put([0.0, 0.0, 0.0], 0.3, 1.0),
        put([-3.0, 0.0, -2.0], 2.0, 1.4),
        put([2.5, 0.0, 1.0], 4.0, 0.7),
    ];
    let env = day();
    let camera = looking([1.0, 4.0, 11.0], [0.0, 1.2, 0.0]);
    let models = places.map(|place| Placed::new(id, place));
    let one_by_one = shot(
        &mut scene,
        &Frame {
            models: &models,
            ..Frame::new(camera, env)
        },
    );
    let patch = StandPatch::new(&places.map(copy), model.bounds()).unwrap();
    let levels = always(id);
    let stands = [stand(&patch, &levels, None)];
    let together = shot(
        &mut scene,
        &Frame {
            stands: &stands,
            ..Frame::new(camera, env)
        },
    );
    let off = furthest(&one_by_one, &together);
    assert!(off <= 2, "{off} levels apart");
    assert_eq!(scene.renderer_mut().stats().plants, 3);
    let bare = shot(&mut scene, &Frame::new(camera, env));
    assert!(furthest(&bare, &together) > 60, "nothing was drawn");
}

#[test]
fn copies_are_as_fine_as_models_that_are_placed_one_by_one() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = File::new(&ball(64), &factors([0.4, 0.5, 0.3], 0.0, 0.8)).read();
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let levels = always(id);
    let mut last = u64::MAX;
    for (away, size) in [(4.0, 1.0), (20.0, 1.0), (60.0, 0.5)] {
        // What is larger by as much as it is further away is as fine.
        for larger in [1.0, 30.0] {
            let place = put([0.0; 3], 0.4, size * larger);
            let camera = looking([0.0, 0.0, away * larger], [0.0; 3]);
            let mut seen = |models: &[Placed], stands: &[Stand]| {
                let frame = Frame {
                    models,
                    stands,
                    ..Frame::new(camera, day())
                };
                let image = shot(&mut scene, &frame);
                (image, scene.renderer().stats().triangles)
            };
            let patch = StandPatch::new(&[copy(place)], model.bounds()).unwrap();
            let far = Stand {
                reach: 1.0e4,
                ..stand(&patch, &levels, None)
            };
            let (placed, count) = seen(&[Placed::new(id, place)], &[]);
            let (planted, own) = seen(&[], &[far]);
            assert_eq!(own, count, "{larger} times {size} at {away} m");
            let off = furthest(&placed, &planted);
            assert!(
                off <= 2,
                "{off} levels apart, {larger} times {size} at {away} m"
            );
            assert!(if larger > 1.0 {
                own == last
            } else {
                own < last
            });
            last = own;
        }
    }
}

/// A twig all over with needles, each a sliver of its own, or a thick one with a few bumps.
fn twig(needles: bool) -> Model {
    let mut mesh = Mesh::cuboid(if needles {
        [0.01, 1.0, 0.01]
    } else {
        [0.3, 1.0, 0.3]
    });
    for i in 0..600 {
        let (sin, cos) = (i as f32 * 2.4).sin_cos();
        let y = i as f32 / 300.0 - 1.0;
        let (from, long, wide) = if needles {
            (0.0, 0.15, 0.012)
        } else {
            (0.3, 0.02, 0.01)
        };
        let first = mesh.vertices.len() as u32;
        let out = [cos, 0.3, sin];
        let corner = |along: f32, up: f32| {
            let at = [out[0] * along, y + out[1] * along + up, out[2] * along];
            Vertex::new(at, [0.0, 1.0, 0.0])
        };
        mesh.vertices.extend([
            corner(from, -wide),
            corner(from, wide),
            corner(from + long, 0.0),
        ]);
        mesh.indices.extend([0, 1, 2, 2, 1, 0].map(|k| first + k));
    }
    File::new(&mesh, &factors([0.1, 0.4, 0.1], 0.0, 0.9)).read()
}

#[test]
fn needles_are_thinned_and_do_not_vanish() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut cover = |model: &Model| {
        let id = scene.renderer_mut().add_model(model).unwrap();
        let patch = StandPatch::new(&[copy(put([0.0; 3], 0.0, 1.0))], model.bounds()).unwrap();
        let levels = always(id);
        let frame = Frame {
            stands: &[stand(&patch, &levels, None)],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, 1.0, 12.0], [0.0; 3]), day())
        };
        covered(&shot(&mut scene, &frame)).0
    };
    let bare = {
        let mesh = Mesh::cuboid([0.01, 1.0, 0.01]);
        cover(&File::new(&mesh, &factors([0.1; 3], 0.0, 0.9)).read())
    };
    let full = twig(true);
    let light = full.lighter().expect("it has much to leave out");
    // The two ends of the twig are as small as needles.
    assert_eq!((full.triangles(), light.triangles()), (1212, 410));
    let [full, light] = [&full, &light].map(&mut cover);
    println!("{bare} without needles, {light} with some of {full}");
    assert!(full > bare * 3.0);
    assert!((0.7..1.1).contains(&(light / full)));
    // Nobody misses what adds next to nothing.
    let light = twig(false).lighter().unwrap();
    assert_eq!(light.triangles(), 12);
}

#[test]
fn a_flat_picture_stands_in_for_a_model_from_every_side() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree("");
    let renderer = scene.renderer_mut();
    let id = renderer.add_model(&model).unwrap();
    let flat = renderer.add_model(&model.impostor()).unwrap();
    // Turned, so that the side has to be chosen as the tree has it.
    let patch = StandPatch::new(&[copy(put([5.0, 1.0, -2.0], 1.1, 1.5))], model.bounds()).unwrap();
    // The flat one knows how its parts keep the sky from each other.
    let mut light = day();
    light.post.occlusion = 1.0;
    let mut worst = (0.0_f32, 0.0_f32);
    for i in 0..12 {
        let around = i as f32 * 0.55;
        let up = [0.05, 0.5, 1.1][i % 3];
        let away = [
            around.sin() * f32::cos(up),
            up.sin(),
            around.cos() * f32::cos(up),
        ];
        let middle = [5.0, 3.5, -2.0];
        let eye = std::array::from_fn(|k| middle[k] + away[k] * 60.0);
        let frame = Frame {
            backdrop: Backdrop::Clear,
            // It is for what is far away, where the eye sees all of it from the same side.
            ..Frame::new(
                Camera {
                    fov_y: 0.13,
                    ..looking(eye, middle)
                },
                light,
            )
        };
        let mut take = |levels: &[StandLevel], flat| {
            let stands = [stand(&patch, levels, flat)];
            shot(
                &mut scene,
                &Frame {
                    stands: &stands,
                    ..frame
                },
            )
        };
        let real = covered(&take(&always(id), None));
        let pretended = covered(&take(&never(id), Some(flat)));
        assert!(real.0 > 1500.0, "{real:?}");
        let size = (pretended.0 / real.0 - 1.0).abs();
        let shade = (0..3).map(|k| (pretended.1[k] - real.1[k]).abs());
        let shade = shade.fold(0.0, f32::max);
        worst = (worst.0.max(size), worst.1.max(shade));
        assert!(size < 0.12, "side {i}: {real:?} and {pretended:?}");
        assert!(shade < 16.0, "side {i}: {real:?} and {pretended:?}");
    }
    println!("at most {worst:?} apart");
}

/// A ball full of leaves that face any way.
fn crown() -> Model {
    let mut mesh = Mesh::default();
    let mut dice = 7_u32;
    let mut roll = || {
        dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (dice >> 8) as f32 / (1 << 23) as f32 - 1.0
    };
    while mesh.vertices.len() < 4 * 1200 {
        let [middle, across, other] = [(); 3].map(|()| [roll(), roll(), roll()]);
        if dot(middle, middle) > 1.0 || dot(across, across) > 1.0 || dot(other, other) > 1.0 {
            continue;
        }
        let across = unit(across);
        let lean = dot(across, other);
        let along = unit(std::array::from_fn(|k| other[k] - across[k] * lean));
        let normal = [
            across[1] * along[2] - across[2] * along[1],
            across[2] * along[0] - across[0] * along[2],
            across[0] * along[1] - across[1] * along[0],
        ];
        let first = mesh.vertices.len() as u32;
        for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let at = |k: usize| middle[k] + 0.07 * (across[k] * a + along[k] * b);
            let corner = Vertex::new(std::array::from_fn(at), normal);
            mesh.vertices.push(corner);
        }
        mesh.indices.extend([0, 1, 2, 0, 2, 3].map(|n| first + n));
    }
    let green = factors([0.12, 0.3, 0.05], 0.0, 0.8);
    let leaf = r#""extensions":{"KHR_materials_diffuse_transmission":{
        "diffuseTransmissionFactor":0.4,"diffuseTransmissionColorFactor":[0.2,0.4,0.05]}}"#;
    let of = format!(
        r#"{{"alphaMode":"MASK","doubleSided":true,{leaf},{}"#,
        &green[1..]
    );
    File::new(&mesh, &of).read()
}

/// Leaves shade each other, and those that are smaller than a pixel still face any way.
#[test]
fn a_flat_crown_is_as_bright_as_its_leaves() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = crown();
    let renderer = scene.renderer_mut();
    let id = renderer.add_model(&model).unwrap();
    let flat = renderer.add_model(&model.impostor()).unwrap();
    let patch = StandPatch::new(&[copy(put([0.0; 3], 0.0, 1.0))], model.bounds()).unwrap();
    // With the sun behind the eye, beside it and in front of it, and without.
    let sun = |turn: f32| Environment {
        sun: super::sunny(unit([turn.sin(), 0.8, turn.cos()]), 3.0).sun,
        ..dark()
    };
    let lights = [sun(0.4), sun(1.6), sun(2.8), uniform(0.6)];
    for (i, mut env) in lights.into_iter().enumerate() {
        env.post.occlusion = 1.0;
        env.sun.shadow_distance = 8.0;
        let mut take = |away: f32, levels: &[StandLevel], flat| {
            let stands = [stand(&patch, levels, flat)];
            let camera = looking([0.0, 0.1 * away, away], [0.0; 3]);
            let frame = Frame {
                backdrop: Backdrop::Clear,
                stands: &stands,
                ..Frame::new(
                    Camera {
                        fov_y: 2.4 / away,
                        ..camera
                    },
                    env,
                )
            };
            // From further away lit and dark leaves become one as light, not as what a screen is told.
            let image = shot(&mut scene, &frame);
            let (mut count, mut sum) = (0.0, 0.0);
            for (x, y) in (0..image.height).flat_map(|y| (0..image.width).map(move |x| (x, y))) {
                let share = f32::from(cover(&image, x, y)) / 255.0;
                count += share;
                sum += (f32::from(image.pixel(x, y)[1]) / 255.0).powf(2.2) * share;
            }
            (sum / count).powf(1.0 / 2.2) * 255.0
        };
        let real = take(4.0, &always(id), None);
        let near = take(20.0, &never(id), Some(flat));
        let far = take(100.0, &never(id), Some(flat));
        println!("light {i}: {real} for the leaves, {near} and {far} flat");
        assert!((near - real).abs() < 10.0, "{near} instead of {real}");
        assert!((far - near).abs() < 3.0, "{far} from further away");
    }
}

#[test]
fn wind_bends_all_of_a_plant_in_every_pass() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree(r#","translation":[0.0,0.2,0.0]"#);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let levels = always(id);
    let mut env = day();
    env.wind = [3.0, 0.0];
    let mut take = |sway: f32, time: f32| {
        let plant = StandCopy {
            sway,
            ..copy(at([0.0; 3]))
        };
        let patch = StandPatch::new(&[plant], model.bounds()).unwrap();
        let stands = [stand(&patch, &levels, None)];
        shot(
            &mut scene,
            &Frame {
                stands: &stands,
                time,
                backdrop: Backdrop::Clear,
                ..Frame::new(looking([0.0, 1.8, 9.0], [0.0, 1.8, 0.0]), env)
            },
        )
    };
    let (still, later) = (take(0.0, 1.0), take(0.0, 2.0));
    assert_eq!(furthest(&still, &later), 0, "a stone moves");
    let calm = covered(&still).0;
    let mut last = still;
    for time in [1.0, 1.7, 2.9] {
        let bent = take(1.0, time);
        assert!(furthest(&bent, &last) > 60, "nothing moves at {time}");
        // Holes would show if the passes did not agree on where it is.
        let share = covered(&bent).0 / calm;
        assert!((0.95..1.05).contains(&share), "{share} at {time}");
        // The foot stays where it is.
        let foot = |image: &CapturedImage| {
            let row = (0..160).filter(|x| cover(image, *x, 138) > 128);
            (row.clone().min(), row.max())
        };
        assert_eq!(foot(&bent), foot(&last), "at {time}");
        last = bent;
    }
}

#[test]
fn leaves_glow_with_the_light_behind_them() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mut quad = plane(1.0);
    for corner in &mut quad.vertices {
        let [x, _, z] = corner.position;
        (corner.position, corner.normal) = ([x, -z, 0.0], [0.0, 0.0, 1.0]);
    }
    let matte = factors([0.6, 0.6, 0.6], 0.0, 1.0);
    let leaf = |share: f32| {
        let of = format!(
            r#"{{"doubleSided":true,"extensions":{{"KHR_materials_diffuse_transmission":{{
            "diffuseTransmissionFactor":{share:?},
            "diffuseTransmissionColorFactor":[0.6,0.6,0.6]}}}},{}"#,
            &matte[1..]
        );
        File::new(&quad, &of).read()
    };
    let mut take = |model: &Model, from: f32| {
        let id = scene.renderer_mut().add_model(model).unwrap();
        let mut env = super::dark();
        env.sun.direction = [0.0, 0.0, from];
        env.sun.color = [3.0; 3];
        let frame = Frame {
            models: &[Placed::new(id, at([0.0; 3]))],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, 0.0, 3.0], [0.0; 3]), env)
        };
        mean(&shot(&mut scene, &frame), 70..90, 70..90)[1]
    };
    let plain = take(&File::new(&quad, &matte).read(), 1.0);
    let through = take(&leaf(1.0), -1.0);
    assert!((plain - through).abs() < 8.0, "{plain} and {through}");
    // What goes through is not reflected.
    let before = take(&leaf(1.0), 1.0);
    assert!(before < 60.0, "{before}");
    let half = take(&leaf(0.5), -1.0);
    assert!(half < through - 20.0 && half > 60.0, "{half}");
    assert!(take(&leaf(0.0), -1.0) < 2.0);
}

#[test]
fn leaves_on_cards_fade_before_they_are_seen_from_the_side() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let paint = |leaf: &str| {
        let matte = factors([0.6, 0.6, 0.6], 0.0, 1.0);
        let of = format!(
            r#"{{"alphaMode":"MASK","doubleSided":true,{leaf}{}"#,
            &matte[1..]
        );
        File::new(&plane(1.0), &of).read()
    };
    let leaf = paint(
        r#""extensions":{"KHR_materials_diffuse_transmission":{"diffuseTransmissionFactor":0.4}},"#,
    );
    // How much of the picture a card covers that lies flat, from so many degrees above it.
    let mut seen = |model: &Model, sway: f32, degrees: f32| {
        let id = scene.renderer_mut().add_model(model).unwrap();
        let card = StandCopy {
            sway,
            ..copy(put([0.0; 3], 0.0, 1.0))
        };
        let patch = StandPatch::new(&[card], model.bounds()).unwrap();
        let levels = always(id);
        let (up, back) = degrees.to_radians().sin_cos();
        let frame = Frame {
            stands: &[stand(&patch, &levels, None)],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, 8.0 * up, 8.0 * back], [0.0; 3]), day())
        };
        covered(&shot(&mut scene, &frame)).0
    };
    let above = seen(&leaf, 1.0, 40.0);
    let still = seen(&leaf, 0.0, 40.0);
    assert!((above / still - 1.0).abs() < 0.02, "{above} and {still}");
    let side = seen(&leaf, 1.0, 6.0);
    assert!(side < 1.0, "{side} pixels of a streak");
    // On the way there it is half gone.
    let share = seen(&leaf, 1.0, 12.4) / seen(&leaf, 0.0, 12.4);
    assert!((0.2..0.8).contains(&share), "{share}");
    // What does not sway or lets no light through is no leaf.
    for (model, sway) in [(&leaf, 0.0), (&paint(""), 1.0)] {
        let side = seen(model, sway, 6.0);
        assert!(side > 100.0, "{side}");
    }
}

/// Needles that are much smaller than a pixel: neither do they grow together to a sheet, nor do they vanish.
#[test]
fn leaves_too_small_to_see_cover_their_share() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    // Squares of two by two texels, of which so many are there, 64 times along each side.
    let paint = |there: usize, through: f32| {
        let of = format!(
            r#"{{"alphaMode":"MASK","alphaCutoff":0.4,"doubleSided":true,
            "pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}},"metallicFactor":0}},
            "extensions":{{"KHR_materials_diffuse_transmission":{{"diffuseTransmissionFactor":{through:?}}}}}}}"#
        );
        let mut sheet = File::new(&plane(1.0), &of);
        let corners = plane(1.0).vertices;
        sheet.attributes.clear();
        sheet.attribute("POSITION", corners.iter().map(|v| v.position));
        sheet.attribute("NORMAL", corners.iter().map(|v| v.normal));
        sheet.attribute("TEXCOORD_0", corners.iter().map(|v| v.uv.map(|c| c * 64.0)));
        let texels = [0, 1, 2, 3].map(|i| [90, 160, 60, 255 * u8::from(i < there)]);
        sheet.image(2, &texels, 9729);
        sheet.read()
    };
    // From as far up as one of the flat pictures shows it. The flat ones stand in for it with `far`.
    let mut seen = |model: &Model, far: bool| {
        let renderer = scene.renderer_mut();
        let id = renderer.add_model(model).unwrap();
        let flat = far.then(|| renderer.add_model(&model.impostor()).unwrap());
        let patch = StandPatch::new(&[copy(put([0.0; 3], 0.0, 1.0))], model.bounds()).unwrap();
        let levels = if far { never(id) } else { always(id) };
        let (up, back) = 66_f32.to_radians().sin_cos();
        let frame = Frame {
            stands: &[stand(&patch, &levels, flat)],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, 6.0 * up, 6.0 * back], [0.0; 3]), day())
        };
        covered(&shot(&mut scene, &frame)).0
    };
    let whole = [false, true].map(|far| seen(&paint(4, 0.5), far));
    for there in 1..4 {
        let wanted = there as f32 / 4.0;
        for far in [false, true] {
            let share = seen(&paint(there, 0.5), far) / whole[usize::from(far)];
            assert!(
                (share - wanted).abs() < 0.06,
                "{share} instead of {wanted}, far: {far}"
            );
        }
    }
    // Other materials end where they say.
    assert_eq!(seen(&paint(1, 0.0), false), 0.0);
    assert!((seen(&paint(2, 0.0), false) / whole[0] - 1.0).abs() < 0.01);
}

#[test]
fn a_crown_keeps_the_light_of_the_sky_from_what_is_below() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(40.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let model = scene.renderer_mut().add_model(&tree("")).expect("model");
    // Four trees whose crowns meet above the place we look at.
    let places = [[1.6, 1.6], [-1.6, 1.6], [1.6, -1.6], [-1.6, -1.6]];
    let places = places.map(|[x, z]| put([x, 0.0, z], 0.0, 2.0));
    let copies = places.map(copy);
    let bounds = tree("").bounds();
    let patch = StandPatch::new(&copies, bounds).expect("patch");
    let levels = always(model);
    let stands = [stand(&patch, &levels, None)];
    let models = places.map(|place| Placed::new(model, place));
    let environment = Environment {
        bounce: 1.0,
        ..uniform(0.5)
    };
    let camera = looking([0.0, 1.0, 9.0], [0.0, 0.2, 0.0]);
    let empty = Frame::new(camera, environment);
    let mut settled = |frame: &Frame| {
        for _ in 0..80 {
            scene.capture(frame, 160, 160).expect("capture");
        }
        let image = shot(&mut scene, frame);
        mean(&image, 70..90, 84..90)[1]
    };
    let open = settled(&empty);
    let placed = settled(&Frame {
        models: &models,
        ..empty
    });
    let planted = settled(&Frame {
        stands: &stands,
        ..empty
    });
    println!("{open} without trees, {placed} below models and {planted} below plants");
    assert!(planted < 0.8 * open, "{planted} of {open}");
    assert!((planted - placed).abs() < 4.0, "{planted} against {placed}");
}

#[test]
fn plants_get_simpler_and_then_vanish_with_distance() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree("");
    let renderer = scene.renderer_mut();
    let id = renderer.add_model(&model).unwrap();
    let flat = renderer.add_model(&model.impostor()).unwrap();
    let copies: Vec<StandCopy> = (0..100)
        .map(|i| StandCopy {
            luck: (i * 37 % 100) as f32 / 100.0,
            ..copy(put(
                [(i % 20) as f32 * 4.0 - 38.0, 0.0, (i / 20) as f32 * -4.0],
                i as f32,
                1.0,
            ))
        })
        .collect();
    let patch = StandPatch::new(&copies, model.bounds()).unwrap();
    let levels = [StandLevel {
        model: id,
        from: 18.0,
    }];
    let stands = [Stand {
        reach: 200.0,
        ..stand(&patch, &levels, Some(flat))
    }];
    let mut seen = Vec::new();
    for away in [30.0, 90.0, 160.0, 190.0, 250.0] {
        shot(
            &mut scene,
            &Frame {
                stands: &stands,
                ..Frame::new(looking([0.0, 6.0, away], [0.0, 2.0, 0.0]), day())
            },
        );
        let stats = scene.renderer_mut().stats();
        seen.push((stats.plants, stats.triangles));
    }
    let whole = u64::from(model_triangles());
    // The nearest row is about twenty pixels high.
    assert!(seen[0].1 > whole * 4, "{seen:?}");
    assert_eq!(seen[1], (100, 200), "all of them flat");
    assert!(
        (20..100).contains(&seen[2].0) && seen[3].0 < seen[2].0,
        "{seen:?}"
    );
    assert_eq!(seen[4], (0, 0));

    // Lower quality takes the simple ones earlier and leaves none out.
    scene.renderer_mut().set_quality(Quality::LOW);
    let camera = looking([0.0, 6.0, 30.0], [0.0, 2.0, 0.0]);
    shot(
        &mut scene,
        &Frame {
            stands: &stands,
            ..Frame::new(camera, day())
        },
    );
    let stats = scene.renderer_mut().stats();
    let count = seen[0].0;
    assert!(count > 40, "{seen:?}");
    assert_eq!(
        (stats.plants, stats.triangles),
        (count, 2 * u64::from(count))
    );
}

fn model_triangles() -> u32 {
    let balls = ball(20).indices.len() + ball(12).indices.len();
    (balls + Mesh::cuboid([1.0; 3]).indices.len()) as u32 / 3
}

#[test]
fn shadows_of_plants_follow_the_list_near_and_far() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(300.0)],
        materials: vec![grey(0.6, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut scene = capture(&world);
    let model = tree("");
    let renderer = scene.renderer_mut();
    let id = renderer.add_model(&model).unwrap();
    let flat = renderer.add_model(&model.impostor()).unwrap();
    let mut env = day();
    env.sun.direction = unit([1.0, 1.0, 0.0]);
    env.sun.shadow_distance = 200.0;
    let (levels, hidden) = (always(id), never(id));
    for (size, distance) in [(1.0, 12.0_f32), (4.0, 120.0)] {
        let patch = StandPatch::new(&[copy(put([0.0; 3], 0.0, size))], model.bounds()).unwrap();
        for (levels, flat) in [(&levels, None), (&hidden, Some(flat))] {
            // Its crown is 2.6 times its size up, and the sun halfway.
            let shadow = [-2.4 * size, 0.0, 0.0];
            let eye = [shadow[0], distance * 0.5, distance];
            let mut dark = |stands: &[Stand]| {
                let image = shot(
                    &mut scene,
                    &Frame {
                        stands,
                        ..Frame::new(looking(eye, shadow), env)
                    },
                );
                mean(&image, 78..82, 78..82)[1]
            };
            let bare = dark(&[]);
            let shaded = dark(&[stand(&patch, levels, flat)]);
            assert!(shaded < bare - 40.0, "{shaded} of {bare} at {distance} m");
            assert_eq!(dark(&[]), bare, "it stays at {distance} m");
        }
    }
}

#[test]
fn lamps_throw_shadows_of_plants() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut scene = capture(&world);
    let model = tree("");
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let lights = [PointLight {
        position: [4.0, 4.4, 0.0],
        color: [60.0; 3],
        range: 20.0,
        shadow: true,
        ..PointLight::default()
    }];
    let patch = StandPatch::new(&[copy(at([0.0; 3]))], model.bounds()).unwrap();
    let levels = always(id);
    let mut dark = |stands: &[Stand]| {
        let camera = looking([-5.0, 6.0, 8.0], [-5.5, 0.0, 0.0]);
        let frame = Frame {
            stands,
            lights: &lights,
            ..Frame::new(camera, dark_sky())
        };
        // The maps of lamps take turns.
        shot(&mut scene, &frame);
        mean(&shot(&mut scene, &frame), 76..84, 76..84)[1]
    };
    let bare = dark(&[]);
    let shaded = dark(&[stand(&patch, &levels, None)]);
    assert!(shaded < bare * 0.6, "{shaded} of {bare}");
    assert_eq!(dark(&[]), bare);
}

/// What stands in the shadow of a roof gets nothing from the lamp above it, and what stands beside it all.
#[test]
fn grass_and_smoke_lie_in_the_shadow_of_lamps() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([4.0, 0.2, 10.0])],
        materials: vec![grey(0.0, 1.0)],
        instances: vec![Instance::at(0, 0, [4.0, 4.0, 0.0])],
        ..World::default()
    });
    let blades: Vec<Blade> = (0..80 * 80)
        .map(|i| Blade {
            root: [
                (i % 80) as f32 * 0.1 - 4.0,
                0.0,
                (i / 80) as f32 * 0.1 - 4.0,
            ],
            yaw: i as f32 * 2.4,
            height: 0.4,
            lean: 0.1,
            color: [0.6; 3],
        })
        .collect();
    let meadow = Meadow::new(&blades, 60.0, 1.0).unwrap();
    let puffs = [-2.5, 3.0].map(|x| Particle {
        position: [x, 1.0, 0.0],
        size: 2.0,
        ..Particle::default()
    });
    let smoke = ParticleBatch {
        look: ParticleLook {
            lit: 1.0,
            ..ParticleLook::default()
        },
        particles: &puffs,
        bounds: ([0.0; 3], 8.0),
    };
    let camera = looking([0.0, 3.0, 9.0], [0.0, 0.5, 0.0]);
    for (meadows, particles) in [(&[&meadow][..], &[][..]), (&[][..], &[smoke][..])] {
        let mut sides = |shadow| {
            let lights = [PointLight {
                position: [0.0, 8.0, 0.0],
                color: [60.0; 3],
                range: 30.0,
                shadow,
                ..PointLight::default()
            }];
            let frame = Frame {
                meadows,
                particles,
                lights: &lights,
                backdrop: Backdrop::Clear,
                ..Frame::new(camera, dark_sky())
            };
            // The maps of lamps take turns.
            shot(&mut scene, &frame);
            let image = shot(&mut scene, &frame);
            // Left and right of the middle, without a strip where the shadow begins.
            [8..64, 96..152].map(|x| mean(&image, x, 60..110)[1])
        };
        let (free, kept) = (sides(false), sides(true));
        println!("without shadows {free:?}, with them {kept:?}");
        assert!(free[0] > 20.0 && free[1] > 20.0, "{free:?}");
        assert!(
            (kept[0] - free[0]).abs() < 0.02 * free[0],
            "{free:?} {kept:?}"
        );
        assert!(kept[1] < 1.0, "{free:?} {kept:?}");
    }
}

fn dark_sky() -> Environment {
    super::dark()
}

#[test]
fn grass_comes_in_patches_and_thins_with_distance() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let blades: Vec<Blade> = (0..6400)
        .map(|i| Blade {
            root: [
                (i % 80) as f32 * 0.1 - 4.0,
                0.0,
                (i / 80) as f32 * 0.1 - 4.0,
            ],
            yaw: i as f32 * 2.4,
            height: 0.4,
            lean: 0.1,
            color: [0.1, 0.6, 0.1],
        })
        .collect();
    let meadow = Meadow::new(&blades, 60.0, 1.0).unwrap();
    let mut counts = Vec::new();
    for away in [6.0, 40.0, 55.0, 80.0] {
        let image = shot(
            &mut scene,
            &Frame {
                meadows: &[&meadow],
                backdrop: Backdrop::Clear,
                ..Frame::new(looking([0.0, 3.0, away], [0.0, 0.0, 0.0]), day())
            },
        );
        counts.push(scene.renderer_mut().stats().blades);
        if away == 6.0 {
            let (count, [r, g, b]) = covered(&image);
            assert!(
                count > 3000.0 && g > r * 1.5 && g > b * 1.5,
                "{count}: {r} {g} {b}"
            );
        }
    }
    assert_eq!(counts[0], 6400);
    assert!(
        counts[1] < 6400 && counts[2] < counts[1] && counts[2] > 0,
        "{counts:?}"
    );
    assert_eq!(counts[3], 0);

    // Quality takes blades away where they are close together, and not once more where they are few.
    let mut poor = Vec::new();
    for (away, plants) in [(6.0, 40), (55.0, 40), (55.0, 0)] {
        let quality = Quality {
            plants,
            ..Quality::HIGH
        };
        scene.renderer_mut().set_quality(quality);
        let camera = looking([0.0, 3.0, away], [0.0, 0.0, 0.0]);
        let meadows = &[&meadow];
        shot(
            &mut scene,
            &Frame {
                meadows,
                ..Frame::new(camera, day())
            },
        );
        poor.push(scene.renderer_mut().stats().blades);
    }
    assert_eq!(poor, [2560, counts[2].min(2560), 0]);
}

/// The picture of how much grass there is repeats, and a slope far away once was dark where it did.
#[test]
fn grass_takes_no_light_from_ground_far_away() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let layers = [GroundLayer {
        tint: [0.7; 3],
        roughness: 1.0,
        ..GroundLayer::default()
    }];
    let ground = Ground {
        center: [100.0, 0.0, 0.0],
        size: [320.0; 2],
        columns: 65,
        rows: 65,
        heights: &[0.0; 65 * 65],
        layers: &layers,
        mix: None,
    };
    let ground = scene.renderer_mut().add_ground(&ground).expect("ground");
    let blades: Vec<Blade> = (0..80 * 80)
        .map(|i| Blade {
            root: [
                0.2 * (i % 80) as f32 - 8.0,
                0.0,
                0.2 * (i / 80) as f32 - 8.0,
            ],
            yaw: i as f32 * 2.4,
            height: 0.4,
            lean: 0.0,
            color: [0.0; 3],
        })
        .collect();
    let meadow = Meadow::new(&blades, 60.0, 0.0).unwrap();
    let camera = Camera::look_at([0.0, 30.0, 0.0], [144.0, 0.0, 0.0], 0.3);
    let mut seen = |meadows: &[&Meadow]| {
        let frame = Frame {
            meadows,
            grounds: &[ground],
            ..Frame::new(camera, sunny([0.6, 0.7, 0.2], 1.0))
        };
        scene.capture(&frame, 256, 144).expect("capture").rgba
    };
    let (with, without) = (seen(&[&meadow]), seen(&[]));
    assert_eq!(with, without);
}

/// Black grass on white ground, seen from above. Between the blades it is as dark as leaves make it that stand
/// upright and face all ways.
#[test]
fn grass_takes_light_from_the_ground_below_it() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let layers = [GroundLayer {
        tint: [0.7; 3],
        roughness: 1.0,
        ..GroundLayer::default()
    }];
    let ground = Ground {
        center: [0.0; 3],
        size: [64.0; 2],
        columns: 65,
        rows: 65,
        heights: &[0.0; 65 * 65],
        layers: &layers,
        mix: None,
    };
    let ground = scene.renderer_mut().add_ground(&ground).expect("ground");
    let height = 0.4_f32;
    let blades: Vec<Blade> = (0..80 * 160)
        .map(|i| Blade {
            root: [
                -16.0 + 0.2 * (i % 80) as f32,
                0.0,
                -16.0 + 0.2 * (i / 80) as f32,
            ],
            yaw: i as f32 * 2.4,
            height,
            lean: 0.0,
            color: [0.0; 3],
        })
        .collect();
    let meadow = Meadow::new(&blades, 60.0, 0.0).unwrap();
    // Four blades on each of 25 roots a square metre.
    let leaf = 25.0 * 2.0 * (0.0024 + 0.009 * height) * height * 0.7 * 3.55;
    let light: [f32; 256] = std::array::from_fn(|value| super::bounce::light_of(value as f32));
    let up = 0.5_f32;
    let sun = [(1.0 - up * up).sqrt(), up, 0.0];
    let slant = (1.0 - up * up).sqrt() / up * 2.0 / PI;
    for (env, expected) in [
        (sunny(sun, 1.0), (-leaf * slant).exp()),
        (uniform(0.5), (-leaf * 0.9).exp()),
    ] {
        let mut below = |x: f32| {
            let frame = Frame {
                meadows: &[&meadow],
                grounds: &[ground],
                ..Frame::new(overhead(x, 0.0, 6.0), env)
            };
            let image = scene.capture(&frame, 256, 256).expect("capture");
            let mut all: Vec<f32> = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| light[usize::from(p[1])])
                .collect();
            all.sort_by(f32::total_cmp);
            // Neither blades nor their edges.
            all[all.len() * 3 / 4]
        };
        let (under, open) = (below(-7.0), below(7.0));
        let left = under / open;
        println!("{leaf:.2} of leaf leaves {left:.3}, and {expected:.3} by the sum");
        assert!((left - expected).abs() < 0.05, "{left} {expected}");
    }
}

#[test]
fn grass_gives_way_and_gets_up_again() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let blades: Vec<Blade> = (0..60 * 60)
        .map(|i| Blade {
            root: [
                -3.0 + 0.1 * (i % 60) as f32,
                0.0,
                -3.0 + 0.1 * (i / 60) as f32,
            ],
            yaw: i as f32 * 2.4,
            height: 0.4,
            lean: 0.0,
            color: [0.1, 0.6, 0.1],
        })
        .collect();
    let meadow = Meadow::new(&blades, 60.0, 0.0).unwrap();
    let mut look = |seconds: f32, presses: &[Press]| {
        let frame = Frame {
            time: seconds,
            presses,
            meadows: &[&meadow],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, 0.25, 6.0], [0.0, 0.25, 0.0]), day())
        };
        shot(&mut scene, &frame)
    };
    // How much of the upper part of the grass there is in columns of the picture. All of it stands in a row
    // from the camera to the back, so it takes a path to see through.
    let upper = |image: &CapturedImage, columns: std::ops::Range<u32>| {
        let rows = image.height * 5 / 12..image.height / 2;
        let all = rows.flat_map(|y| columns.clone().map(move |x| (x, y)));
        let all: Vec<f32> = all
            .map(|(x, y)| f32::from(cover(image, x, y)) / 255.0)
            .collect();
        all.iter().sum::<f32>() / all.len() as f32
    };
    let before = look(0.0, &[]);
    // Somebody walks from the back to the front.
    let mut after = None;
    for step in 0..=60 {
        let press = Press {
            at: [0.0, 0.0, -3.0 + 0.1 * step as f32],
            radius: 0.35,
        };
        after = Some(look(0.05 * step as f32, &[press]));
    }
    let after = after.unwrap();
    let (w, middle) = (before.width, before.width / 2);
    let (path, beside) = (middle - w / 60..middle + w / 60, w / 8..w / 4);
    let [had, has] = [&before, &after].map(|image| upper(image, path.clone()));
    println!("on the path {has:.2} of what was {had:.2}");
    assert!(had > 0.2 && has < 0.35 * had, "{had} {has}");
    let [had, has] = [&before, &after].map(|image| upper(image, beside.clone()));
    assert!((has / had - 1.0).abs() < 0.05, "{had} {has}");
    // It stands as before, and stays so when the clock begins again.
    assert_eq!(look(20.0, &[]), look(21.0, &[]));
    assert_eq!(look(20.0, &[]), before);
    assert_eq!(look(0.0, &[]), before);
    // Something that floats over the grass leaves it as it is.
    let over = Press {
        at: [0.0, 1.0, 0.0],
        radius: 1.0,
    };
    assert_eq!(look(1.0, &[over]), before);
}

#[test]
fn small_plants_give_way_and_trees_do_not() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree("");
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let bounds = model.bounds();
    let mut look = |size: f32, press: Option<Press>| {
        let patch = StandPatch::new(&[copy(put([0.0; 3], 0.0, size))], bounds).unwrap();
        let stand = Stand {
            patch: &patch,
            levels: &always(id),
            flat: None,
            dresses: &[],
            reach: 100.0,
            shadows: false,
        };
        let away = 6.0 * size;
        let frame = Frame {
            presses: press.as_slice(),
            stands: &[stand],
            backdrop: Backdrop::Clear,
            ..Frame::new(looking([0.0, size, away], [0.0, size, 0.0]), day())
        };
        let image = shot(&mut scene, &frame);
        // Where its middle is in the picture, right and up from that of the picture, in pixels.
        let (w, h) = (image.width, image.height);
        let spots = (0..h).flat_map(|y| (0..w).map(move |x| (x, y)));
        let seen: Vec<_> = spots
            .filter(|&(x, y)| cover(&image, x, y) > 128)
            .map(|(x, y)| (x as f32 - 0.5 * w as f32, 0.5 * h as f32 - y as f32))
            .collect();
        assert!(seen.len() > 50, "{}", seen.len());
        let sum = seen.iter().fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        [sum.0, sum.1].map(|v| v / seen.len() as f32)
    };
    let beside = |size: f32| Press {
        at: [-0.3 * size, 0.0, 0.0],
        radius: size,
    };
    let [stood, lies] = [None, Some(beside(0.15))].map(|press| look(0.15, press));
    assert!(
        lies[0] > stood[0] + 3.0 && lies[1] < stood[1] - 3.0,
        "{stood:?} {lies:?}"
    );
    assert_eq!(look(1.5, None), look(1.5, Some(beside(1.5))));
}

/// Far away a root has fewer blades, which are wider by as much.
#[test]
fn far_grass_covers_as_much_with_fewer_blades() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![plane(60.0)],
        materials: vec![grey(0.0, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let light: [f32; 256] = std::array::from_fn(|value| super::bounce::light_of(value as f32));
    let blades: Vec<Blade> = (0..6400)
        .map(|i| Blade {
            root: [
                (i % 80) as f32 * 0.4 - 16.0 + 0.13 * (i % 3) as f32,
                0.0,
                (i / 80) as f32 * 0.4 - 16.0 + 0.11 * (i % 7) as f32,
            ],
            yaw: i as f32 * 2.4,
            height: 0.4,
            lean: 0.3 * (i as f32 * 1.7).sin(),
            color: [0.1, 0.6, 0.1],
        })
        .collect();
    let meadow = Meadow::new(&blades, 1000.0, 1.0).unwrap();
    let mut worst = 0.0_f32;
    // Pixels of 0.01 to 0.14 metres. In a game they get that large at 170 metres.
    for (away, sides) in [
        (12.0_f32, &[640, 320, 160][..]),
        (25.0, &[640, 320, 160]),
        (45.0, &[640, 320]),
    ] {
        // From all sides, and from so high up that hardly any blade hides another.
        let mut look = |side: u32| {
            let mut share = 0.0;
            for turn in 0..8 {
                let (sin, cos) = (turn as f32 * 0.8).sin_cos();
                let camera = looking([away * sin, 0.8 * away, away * cos], [0.0; 3]);
                let frame = Frame {
                    meadows: &[&meadow],
                    ..Frame::new(camera, day())
                };
                let image = scene.capture(&frame, side, side).expect("capture");
                let green = |p: &[u8; 4]| light[usize::from(p[1])] - light[usize::from(p[0])];
                let all = image.rgba.as_chunks::<4>().0.iter().map(green);
                share += all.sum::<f32>() / (8 * side * side) as f32;
            }
            share
        };
        let fine = look(1280);
        for &side in sides {
            let coarse = look(side);
            println!("{away} m: {coarse:.4} with {side} pixels, {fine:.4} with 1280");
            worst = worst.max((coarse / fine - 1.0).abs());
        }
    }
    assert!(worst < 0.25, "{worst}");
}

/// A field with 100 roots on each square metre. With `PICTURES` set to a folder it is also saved there.
#[test]
#[ignore = "measures"]
fn time_of_grass() {
    let _gpu = serial();
    let soil = Surface {
        base_color: [0.16, 0.12, 0.07],
        roughness: 1.0,
        ..Surface::default()
    };
    let mut scene = capture(&World {
        meshes: vec![plane(80.0)],
        materials: vec![soil.into()],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let part = |v: f32| v.sin().mul_add(43758.547, 0.0).rem_euclid(1.0);
    let patch = |n: i32| {
        let blade = |i: i32| {
            let luck = |k: f32| part((n * 14_400 + i) as f32 * 0.137 + k);
            Blade {
                root: [
                    ((n % 10 - 5) * 12) as f32 + ((i % 120) as f32 + luck(1.0)) * 0.1,
                    0.0,
                    (-(n / 10) * 12) as f32 - ((i / 120) as f32 + luck(2.0)) * 0.1 + 6.0,
                ],
                yaw: luck(3.0) * 6.3,
                height: 0.12 + 0.3 * luck(4.0),
                lean: luck(5.0) * 2.0 - 1.0,
                color: [0.2, 0.3, 0.07].map(|c| c * (0.55 + 0.45 * luck(6.0))),
            }
        };
        Meadow::new(&(0..14_400).map(blade).collect::<Vec<_>>(), 60.0, 1.0).unwrap()
    };
    let meadows: Vec<Meadow> = (0..60).map(patch).collect();
    let meadows: Vec<&Meadow> = meadows.iter().collect();
    let mut env = Environment::default();
    env.sun.direction = unit([0.6, 0.5, -0.5]);
    env.sun.shadow_distance = 60.0;
    let out = std::env::var("PICTURES").ok();
    for (name, eye, to) in [
        ("standing", [0.0, 1.65, 3.0], [0.0, 1.0, -5.0]),
        ("low", [0.0, 0.5, 3.0], [1.0, 0.4, -5.0]),
        ("down", [0.0, 1.65, 3.0], [0.0, 0.0, 1.5]),
        ("down on nothing", [0.0, 1.65, 3.0], [0.0, 0.0, 1.5]),
        ("standing, with time", [0.0, 1.65, 3.0], [0.0, 1.0, -5.0]),
        ("down, with time", [0.0, 1.65, 3.0], [0.0, 0.0, 1.5]),
    ] {
        let camera = Camera {
            fov_y: 1.0,
            ..looking(eye, to)
        };
        let frame = Frame {
            meadows: if name.ends_with("nothing") {
                &[]
            } else {
                &meadows
            },
            ..Frame::new(camera, env)
        };
        let timed = name.ends_with("time");
        let renderer = scene.renderer_mut();
        renderer.set_stills(!timed);
        renderer.set_quality(Quality {
            smoothing: if timed {
                Smoothing::Temporal
            } else {
                Smoothing::Samples
            },
            ..Quality::HIGH
        });
        let mut times = Vec::new();
        let mut last = None;
        for _ in 0..40 {
            last = Some(scene.capture(&frame, 1920, 1080).expect("render"));
            times.extend(scene.renderer_mut().take_gpu_times());
        }
        times.sort_by(|a, b| a.total_ms.total_cmp(&b.total_ms));
        let t = times[times.len() / 2];
        println!(
            "{name}: grown in {:.2}, solid {:.2}, of {:.2} ms",
            t.part_ms[11], t.part_ms[12], t.total_ms
        );
        if let (Some(out), Some(image)) = (&out, last) {
            let png = mediaio::export_rgba_png_bytes(image.width, image.height, &image.rgba);
            std::fs::write(format!("{out}/grass_{name}.png"), png.unwrap()).unwrap();
        }
    }
}

/// Blue all over, with holes above a height of the model if there is one.
fn blue(cut: Option<f32>) -> MaterialDef {
    let color = ("color", Value::of(&[0.05, 0.1, 0.9]));
    let Some(cut) = cut else {
        return def(&[("output", &[], &[color])]);
    };
    let mut def = def(&[
        ("position", &[], &[("in", word("model"))]),
        (
            "subtract",
            &[("b", "1.y")],
            &[("a", Value::Number(cut + 0.5))],
        ),
        ("output", &[("alpha", "2")], &[color]),
    ]);
    (def.blend, def.sides) = (Blend::Cut, Sides::Both);
    def
}

fn on(material: u32, graph: GraphId) -> Dress<'static> {
    Dress {
        material: Some(material),
        ..all(graph, &[])
    }
}

/// Copies in a material of nodes look like models that wear it one by one, and others do not notice.
#[test]
fn a_stand_wears_materials_of_nodes_and_its_neighbour_stays_as_it_was() {
    let _gpu = serial();
    let world = World {
        meshes: vec![plane(20.0)],
        materials: vec![grey(0.6, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let mut scene = capture(&world);
    let model = tree(r#","translation":[0.3,0.1,-0.2],"scale":[0.8,0.8,0.8]"#);
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let camera = looking([0.0, 3.0, 11.0], [0.0, 1.2, 0.0]);
    let places = [[-2.5, 0.0, 0.0], [2.5, 0.0, 0.0]].map(|p| put(p, 0.7, 1.0));
    let patches = places.map(|place| StandPatch::new(&[copy(place)], model.bounds()).unwrap());
    let levels = always(id);
    let mut planted = |scene: &mut SceneCapture, dresses: [&[Dress]; 2]| {
        let mut stands = [0, 1].map(|i| stand(&patches[i], &levels, None));
        for (stand, dresses) in stands.iter_mut().zip(dresses) {
            stand.dresses = dresses;
        }
        let frame = Frame {
            stands: &stands,
            ..Frame::new(camera, day())
        };
        shot(scene, &frame)
    };
    let before = planted(&mut scene, [&[], &[]]);
    let [plain, holes] = [blue(None), blue(Some(1.6))].map(|def| wear(&mut scene, &def));
    assert!(planted(&mut scene, [&[], &[]]).rgba == before.rgba);
    // On all of it, on its crown alone, and with holes that let the light through.
    let whole = [all(plain, &[])];
    let crown = [on(1, plain)];
    let some = [on(1, holes), on(0, plain)];
    for (which, dresses) in [&whole[..], &crown, &some].into_iter().enumerate() {
        let after = planted(&mut scene, [&[], dresses]);
        let half = |image: &CapturedImage, right: bool| {
            let rows = image.rgba.chunks(image.width as usize * 4);
            let split = image.width as usize * 2;
            rows.flat_map(|row| if right { &row[split..] } else { &row[..split] })
                .copied()
                .collect::<Vec<_>>()
        };
        assert!(half(&after, false) == half(&before, false), "{which}");
        assert!(half(&after, true) != half(&before, true), "{which}");
        let mut models = places.map(|place| Placed::new(id, place));
        models[1].dresses = dresses;
        let frame = Frame {
            models: &models,
            ..Frame::new(camera, day())
        };
        let off = furthest(&shot(&mut scene, &frame), &after);
        assert!(off <= 2, "{which}: {off} levels apart");
    }
    let again = planted(&mut scene, [&[], &[]]);
    assert!(again.rgba == before.rgba, "something was left behind");
}

/// From far away its flat picture wears the same, with the same holes.
#[test]
fn a_flat_picture_shows_what_the_plant_wears() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree("");
    let id = scene.renderer_mut().add_model(&model).unwrap();
    // Stripes of the model's own colour and of none, in the coordinates of the crown.
    let mut stripes = def(&[
        ("own", &[], &[]),
        ("coordinates", &[], &[("scale", Value::of(&[6.0, 6.0]))]),
        ("fraction", &[("x", "2.x")], &[]),
        ("output", &[("color", "1.color"), ("alpha", "3")], &[]),
    ]);
    (stripes.blend, stripes.sides) = (Blend::Cut, Sides::Both);
    for (name, def, on_crown) in [("blue", blue(None), false), ("stripes", stripes, true)] {
        let graph = wear(&mut scene, &def);
        let dress = [if on_crown {
            on(1, graph)
        } else {
            all(graph, &[])
        }];
        let cloth = Cloth {
            material: dress[0].material,
            compiled: Arc::new(compile(&def, false).unwrap()),
            pictures: Vec::new(),
        };
        let flat = model.dressed(&[cloth]).impostor();
        let flat = scene.renderer_mut().add_model(&flat).unwrap();
        let bounds = model.bounds();
        let patch = StandPatch::new(&[copy(at([0.0; 3]))], bounds).unwrap();
        let mut take = |levels: &[StandLevel], flat, dresses: &[Dress]| {
            let stands = [Stand {
                dresses,
                ..stand(&patch, levels, flat)
            }];
            let camera = Camera {
                fov_y: 0.12,
                ..looking([20.0, 6.0, 55.0], [0.0, 1.8, 0.0])
            };
            let frame = Frame {
                backdrop: Backdrop::Clear,
                stands: &stands,
                ..Frame::new(camera, day())
            };
            covered(&shot(&mut scene, &frame))
        };
        let plain = take(&always(id), None, &[]);
        let real = take(&always(id), None, &dress);
        let pretended = take(&never(id), Some(flat), &dress);
        println!("{name}: {plain:?}, {real:?} and {pretended:?}");
        assert!((pretended.0 / real.0 - 1.0).abs() < 0.12, "{name}");
        for k in 0..3 {
            assert!((pretended.1[k] - real.1[k]).abs() < 20.0, "{name}");
        }
        let apart = (0..3).map(|k| (plain.1[k] - real.1[k]).abs());
        assert!(apart.fold(0.0, f32::max) > 40.0 || real.0 < plain.0 * 0.8);
    }
}

#[test]
fn stands_that_cannot_be_drawn_are_refused() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = tree("");
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let patch = StandPatch::new(&[copy(at([0.0; 3]))], model.bounds()).unwrap();
    let levels = always(id);
    let good = stand(&patch, &levels, None);
    let mut refused = |stand: Stand| {
        let frame = Frame {
            stands: &[stand],
            ..Frame::new(looking([0.0, 1.0, 5.0], [0.0; 3]), day())
        };
        matches!(
            scene.capture(&frame, 64, 64),
            Err(GpuError::InvalidInput(_))
        )
    };
    assert!(!refused(good));
    assert!(refused(Stand {
        levels: &[],
        ..good
    }));
    assert!(refused(Stand { reach: 0.0, ..good }));
    assert!(refused(Stand {
        flat: Some(id),
        ..good
    }));
    let mut other = capture(&World::default());
    let nobodys = [all(wear(&mut other, &blue(None)), &[])];
    assert!(refused(Stand {
        dresses: &nobodys,
        ..good
    }));
    let mut bad = copy(at([0.0; 3]));
    bad.place[1][3] = f32::NAN;
    assert!(StandPatch::new(&[bad], model.bounds()).is_err());
    bad.place = [[0.0; 4]; 3];
    assert!(StandPatch::new(&[bad], model.bounds()).is_err());
}
