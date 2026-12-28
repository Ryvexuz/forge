//! Particles and trails: order, softness, flipbooks, light and fog.
use super::*;
use gpu::scene::{
    Blend, Facing, Particle, ParticleBatch, ParticleLook, Picture, PictureId, RibbonBatch,
    RibbonPoint,
};

const FRONT: Camera = Camera {
    eye: [0.0, 0.0, 10.0],
    forward: [0.0, 0.0, -1.0],
    up: [0.0, 1.0, 0.0],
    // Ten metres from bottom to top at the origin.
    fov_y: 0.927_295_2,
    near: 0.1,
    parallel: None,
};

/// No light at all, and a black sky behind what can be seen through.
fn night() -> Environment {
    uniform(0.0)
}

/// A picture of plain cells, one for each colour.
fn cells(scene: &mut SceneCapture, colors: &[[u8; 4]]) -> PictureId {
    let row: Vec<u8> = colors.iter().flat_map(|c| c.repeat(16)).collect();
    let picture = Picture {
        width: 16 * colors.len() as u32,
        height: 16,
        rgba: row.repeat(16),
    };
    scene.renderer_mut().add_picture(&picture.into()).unwrap()
}

fn shot(
    scene: &mut SceneCapture,
    env: Environment,
    camera: Camera,
    batches: &[ParticleBatch],
) -> CapturedImage {
    let mut frame = Frame::new(camera, env);
    frame.particles = batches;
    scene.capture(&frame, 200, 200).unwrap()
}

fn around(look: ParticleLook, particles: &[Particle]) -> ParticleBatch<'_> {
    ParticleBatch {
        look,
        particles,
        bounds: ([0.0; 3], 30.0),
    }
}

fn near(a: [u8; 3], b: Vec3, slack: f32) {
    let off = (0..3).map(|k| (f32::from(a[k]) - b[k]).abs());
    assert!(off.fold(0.0, f32::max) <= slack, "{a:?} {b:?}");
}

#[test]
fn particles_lie_over_each_other_by_distance() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    let look = ParticleLook {
        picture,
        ..ParticleLook::default()
    };
    // Half see-through sheets in the wrong order.
    let sheet = |z: f32, color: Vec3| Particle {
        position: [0.0, 0.0, z],
        size: 4.0,
        color: [color[0], color[1], color[2], 0.5],
        ..Particle::default()
    };
    let [red, green, blue] = [[0.6, 0.0, 0.0], [0.0, 0.6, 0.0], [0.0, 0.0, 0.6]];
    let sheets = [sheet(1.0, blue), sheet(-2.0, red), sheet(0.0, green)];
    let expected = shown([0.075, 0.15, 0.3]);
    let one = shot(&mut scene, night(), FRONT, &[around(look, &sheets)]);
    near(one.pixel(100, 100), expected, 2.0);
    // The same from one batch for each, and seen from a parallel view.
    let apart = [&sheets[..1], &sheets[1..2], &sheets[2..]].map(|s| ParticleBatch {
        bounds: (s[0].position, 3.0),
        ..around(look, s)
    });
    let many = shot(&mut scene, night(), FRONT, &apart);
    assert_eq!(one.rgba, many.rgba);
    let parallel = Camera::orthographic([0.0; 3], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], 10.0);
    let side = shot(&mut scene, night(), parallel, &[around(look, &sheets)]);
    near(side.pixel(100, 100), expected, 2.0);
    // Nothing of a batch whose bounds are out of view.
    let hidden = ParticleBatch {
        bounds: ([100.0, 0.0, 0.0], 3.0),
        ..around(look, &sheets)
    };
    assert_eq!(
        shot(&mut scene, night(), FRONT, &[hidden]).pixel(100, 100),
        [0; 3]
    );
}

#[test]
fn glass_and_particles_sort_together() {
    let _gpu = serial();
    let glass = Material {
        surface: Surface {
            base_color: [0.0; 3],
            emissive: [0.0, 0.4, 0.0],
            ..Surface::default()
        },
        opacity: 0.5,
        ..Material::default()
    };
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([4.0, 4.0, 0.001])],
        materials: vec![glass],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    let look = ParticleLook {
        picture,
        ..ParticleLook::default()
    };
    let at = |z: f32| {
        [Particle {
            position: [0.0, 0.0, z],
            size: 3.0,
            color: [1.0, 0.0, 0.0, 1.0],
            ..Particle::default()
        }]
    };
    let mut red = |z: f32| {
        let one = at(z);
        let batch = ParticleBatch {
            bounds: ([0.0, 0.0, z], 2.0),
            ..around(look, &one)
        };
        shot(&mut scene, night(), FRONT, &[batch]).pixel(100, 100)
    };
    let (behind, before) = (red(-2.0), red(2.0));
    near(before, shown([1.0, 0.0, 0.0]), 2.0);
    assert!(behind[0] < before[0] && behind[1] > 60, "{behind:?}");
}

#[test]
fn soft_particles_fade_into_a_wall_and_hard_ones_end_at_it() {
    let _gpu = serial();
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([20.0, 20.0, 1.0])],
        materials: vec![grey(0.0, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0, 0.0, -1.0])],
        ..World::default()
    });
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    // It lies on the ground and runs into the wall.
    let sheet = [Particle {
        size: 8.0,
        color: [0.5, 0.5, 0.5, 1.0],
        ..Particle::default()
    }];
    let camera = Camera::look_at([0.0, 6.0, 6.0], [0.0; 3], 0.9);
    let mut column = |soft: f32| {
        let look = ParticleLook {
            picture,
            facing: Facing::Flat,
            soft,
            ..ParticleLook::default()
        };
        let image = shot(&mut scene, night(), camera, &[around(look, &sheet)]);
        let light: Vec<i32> = (0..200)
            .map(|y| i32::from(image.pixel(100, y)[1]))
            .collect();
        let step = light.windows(2).map(|w| (w[1] - w[0]).abs());
        // Without the lower border of the sheet.
        step.take(150).max().unwrap()
    };
    let (hard, soft) = (column(0.0), column(1.5));
    assert!(hard > 40 && soft < 20, "{hard} {soft}");
}

#[test]
fn flipbook_pictures_blend_and_do_not_leak() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 255],
    ];
    let picture = Some(cells(&mut scene, &colors));
    let look = ParticleLook {
        picture,
        grid: [4, 1],
        ..ParticleLook::default()
    };
    let mut at = |frame: f32, size: f32| {
        let one = [Particle {
            size,
            frame,
            color: [0.5, 0.5, 0.5, 1.0],
            ..Particle::default()
        }];
        shot(&mut scene, night(), FRONT, &[around(look, &one)])
    };
    let image = at(1.0, 6.0);
    // 120 pixels across, all of them green up to the border.
    for x in [42, 100, 157] {
        near(image.pixel(x, 100), shown([0.0, 0.5, 0.0]), 2.0);
    }
    let small = at(1.0, 0.2);
    near(small.pixel(100, 100), shown([0.0, 0.5, 0.0]), 3.0);
    near(
        at(1.25, 6.0).pixel(100, 100),
        shown([0.0, 0.375, 0.125]),
        2.0,
    );
    // After the last comes the first.
    near(at(3.5, 6.0).pixel(100, 100), shown([0.5, 0.25, 0.25]), 2.0);
    assert_eq!(at(5.0, 6.0).rgba, image.rgba);
}

#[test]
fn blends_and_facings_do_what_they_say() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let picture = Some(cells(&mut scene, &[[255, 255, 255, 128]]));
    let mut lit = |look: ParticleLook, one: Particle| {
        shot(&mut scene, uniform(0.2), FRONT, &[around(look, &[one])])
    };
    let look = ParticleLook {
        picture,
        ..ParticleLook::default()
    };
    let one = Particle {
        size: 4.0,
        color: [0.5, 0.0, 0.0, 1.0],
        ..Particle::default()
    };
    let half = 128.0 / 255.0;
    for (blend, expected) in [
        (
            Blend::Alpha,
            [0.5 * half + 0.2 * (1.0 - half), 0.2 * (1.0 - half)],
        ),
        (Blend::Add, [0.5 * half + 0.2, 0.2]),
        (
            Blend::Premultiplied,
            [0.5 + 0.2 * (1.0 - half), 0.2 * (1.0 - half)],
        ),
    ] {
        let image = lit(ParticleLook { blend, ..look }, one);
        let [red, rest] = expected;
        near(image.pixel(100, 100), shown([red, rest, rest]), 2.5);
    }
    // Width and height in pixels, at twenty to the metre.
    let mut size = |facing: Facing, one: Particle| {
        let image = lit(ParticleLook { facing, ..look }, one);
        let on = |x: u32, y: u32| image.pixel(x, y)[1] < 100;
        let count = |p: &dyn Fn(u32) -> bool| (0..200).filter(|v| p(*v)).count() as f32;
        [count(&|x| on(x, 100)), count(&|y| on(100, y))]
    };
    let mut check = |facing, one, expected: [f32; 2]| {
        let size = size(facing, one);
        assert!(
            (0..2).all(|k| (size[k] - expected[k]).abs() <= 2.0),
            "{facing:?}: {size:?} {expected:?}"
        );
    };
    let tall = Particle {
        size: 1.0,
        aspect: 3.0,
        ..one
    };
    check(Facing::Camera, tall, [20.0, 60.0]);
    let turned = Particle {
        angle: PI / 2.0,
        ..tall
    };
    check(Facing::Camera, turned, [60.0, 20.0]);
    check(Facing::Upright, tall, [20.0, 60.0]);
    let moving = Particle {
        aspect: 1.0,
        velocity: [8.0, 0.0, 0.0],
        ..tall
    };
    check(Facing::Velocity { stretch: 0.25 }, moving, [60.0, 20.0]);
}

#[test]
fn puffs_take_light_shadow_and_fog_from_the_scene() {
    let _gpu = serial();
    // A roof that shades the right half.
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([5.0, 0.2, 10.0])],
        materials: vec![grey(0.0, 1.0)],
        instances: vec![Instance::at(0, 0, [7.5, 8.0, 0.0])],
        ..World::default()
    });
    let look = ParticleLook {
        lit: 1.0,
        ..ParticleLook::default()
    };
    let puff = |x: f32, y: f32| Particle {
        position: [x, y, 0.0],
        size: 2.0,
        ..Particle::default()
    };
    let both = [puff(-3.0, 0.0), puff(4.0, 0.0)];
    let mut sun = night();
    sun.sun = sunny([0.0, 1.0, 0.0], 3.0).sun;
    let image = shot(&mut scene, sun, FRONT, &[around(look, &both)]);
    let [top, bottom] = [92, 108].map(|y| image.pixel(40, y)[1]);
    assert!(top > bottom + 15, "{top} {bottom}");
    assert_eq!(image.pixel(180, 100), [0; 3]);
    // Unlit ones keep their colour in the shade.
    let own = ParticleLook::default();
    let image = shot(&mut scene, sun, FRONT, &[around(own, &both)]);
    assert!(image.pixel(180, 100)[1] > 200);

    // Far away in fog of the colour of the sky a dark puff disappears, and a glow fades.
    let mut env = uniform(0.4);
    env.fog.start = 0.0;
    env.fog.range = 50.0;
    env.fog.limit = 1.0;
    env.fog.falloff = 0.0;
    let far = [Particle {
        position: [0.0, 0.0, -400.0],
        size: 200.0,
        color: [0.0, 0.0, 0.0, 1.0],
        ..Particle::default()
    }];
    for blend in [Blend::Alpha, Blend::Add] {
        let batch = ParticleBatch {
            bounds: (far[0].position, 200.0),
            ..around(ParticleLook { blend, ..own }, &far)
        };
        let image = shot(&mut scene, env, FRONT, &[batch]);
        let (here, sky) = (image.pixel(100, 100), image.pixel(10, 10));
        near(here, sky.map(f32::from), 2.0);
    }
}

#[test]
fn trails_are_as_wide_as_their_points_and_fade_along_them() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    let point = |x: f32, y: f32, opacity: f32| RibbonPoint {
        position: [x, y, 0.0],
        width: 1.0,
        color: [0.5, 0.5, 0.5, opacity],
        along: 0.0,
    };
    // One straight trail that fades, and one with a corner. Nothing joins them.
    let points = [
        point(-4.0, 3.0, 1.0),
        point(0.0, 3.0, 0.5),
        point(4.0, 3.0, 0.0),
        point(-4.0, -4.0, 1.0),
        point(0.0, -4.0, 1.0),
        point(0.0, 0.0, 1.0),
    ];
    let ribbons = [RibbonBatch {
        look: ParticleLook {
            picture,
            ..ParticleLook::default()
        },
        points: &points,
        strips: &[0..3, 3..6],
        bounds: ([0.0; 3], 8.0),
    }];
    let mut frame = Frame::new(FRONT, night());
    frame.ribbons = &ribbons;
    let image = scene.capture(&frame, 200, 200).unwrap();
    let height = |x: u32, y: std::ops::Range<u32>| y.filter(|&y| image.pixel(x, y)[1] > 20).count();
    assert!((18..=22).contains(&height(40, 0..100)));
    near(image.pixel(60, 40), shown([0.375; 3]), 3.0);
    near(image.pixel(140, 40), shown([0.125; 3]), 3.0);
    assert_eq!(image.pixel(60, 100), [0; 3]);
    // As wide right after the corner at row 180 as at its end at row 100.
    for y in [104, 140, 165] {
        let wide = (0..200).filter(|&x| image.pixel(x, y)[1] > 20).count();
        assert!((19..=21).contains(&wide), "{y}: {wide}");
    }
    assert_eq!(scene.capture(&frame, 200, 200).unwrap().rgba, image.rgba);
}

#[test]
fn many_particles_give_the_same_picture_twice_in_both_formats() {
    let _gpu = serial();
    let random = |i: u32, k: u32| ((i * 3 + k).wrapping_mul(2_654_435_761) >> 8) as f32 / 1.7e7;
    let smoke: Vec<Particle> = (0..20_000)
        .map(|i| Particle {
            position: std::array::from_fn(|k| (random(i, k as u32) - 0.5) * 6.0),
            size: 0.4,
            color: [0.5, 0.45, 0.4, 0.3],
            ..Particle::default()
        })
        .collect();
    let context = SceneCapture::new().unwrap().renderer().context().clone();
    let images = [Detail::Full, Detail::Compact].map(|detail| {
        let mut scene = SceneCapture::with_context(context.clone(), detail).unwrap();
        scene.load(&World::default()).unwrap();
        let batch = [around(ParticleLook::default(), &smoke)];
        let [a, b] = [0; 2].map(|_| shot(&mut scene, uniform(0.8), FRONT, &batch));
        assert_eq!(a.rgba, b.rgba);
        a
    });
    // About a hundred layers in the middle. Rounding in every one of them must not add up.
    let [full, compact] = images.map(|image| mean(&image, 80..120, 80..120));
    assert!(
        (0..3).all(|k| (full[k] - compact[k]).abs() < 3.0),
        "{full:?} {compact:?}"
    );
}

#[test]
fn many_particles_lie_over_each_other_as_few_do() {
    // Many are drawn in tiles, which must not show. Few are not.
    const GROUP: usize = 1000;
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let random = |i: usize, k: u32| {
        let mixed = (i as u32 * 8 + k + 1).wrapping_mul(2_654_435_761);
        ((mixed ^ (mixed >> 15)).wrapping_mul(2_246_822_519) >> 8) as f32 / (1 << 24) as f32
    };
    let facings = [
        Facing::Camera,
        Facing::Upright,
        Facing::Velocity { stretch: 0.4 },
        Facing::Flat,
    ];
    // Up to 20 pixels wide, and wide enough for the half-size layer.
    for (width, size) in [(0.05, (400, 300)), (0.3, (1100, 700))] {
        for facing in facings {
            let all: Vec<Particle> = (0..3 * GROUP)
                .map(|i| {
                    let away = 34.0 - 0.01 * i as f32;
                    let [x, y] = [0, 1].map(|k| (random(i, k) - 0.5) * away);
                    let [r, g, b] = [2, 3, 4].map(|k| random(i, k));
                    Particle {
                        position: [x * 1.5, y, 10.0 - away],
                        size: width * away * (0.6 + 0.4 * random(i, 5)),
                        aspect: 0.5 + random(i, 6),
                        angle: 6.0 * random(i, 7),
                        velocity: [r - 0.5, g - 0.5, b - 0.5],
                        color: [r, g, b, 0.6],
                        ..Particle::default()
                    }
                })
                .collect();
            let look = ParticleLook {
                facing,
                ..ParticleLook::default()
            };
            let apart: Vec<ParticleBatch> = all
                .chunks(GROUP)
                .map(|some| ParticleBatch {
                    bounds: (some[GROUP / 2].position, 60.0),
                    ..around(look, some)
                })
                .collect();
            let mut mixed = all.clone();
            for i in 0..mixed.len() {
                mixed.swap(i, (random(i, 0) * all.len() as f32) as usize);
            }
            let one = [ParticleBatch {
                bounds: ([0.0, 0.0, -10.0], 60.0),
                ..around(look, &mixed)
            }];
            let [few, many] = [&apart[..], &one[..]].map(|batches| {
                let mut frame = Frame::new(FRONT, night());
                frame.particles = batches;
                scene.capture(&frame, size.0, size.1).unwrap()
            });
            let lit = few.rgba.chunks(4).filter(|p| p[..3] != [0; 3]).count();
            assert!(lit * 4 > few.rgba.len() / 4, "{lit}");
            let other = few.rgba.iter().zip(&many.rgba).filter(|(a, b)| a != b);
            assert_eq!(other.count(), 0, "{facing:?} {width}");
        }
    }
}

#[test]
fn large_smoke_at_half_size_keeps_clean_edges() {
    let _gpu = serial();
    // A bright pole in front of dark smoke, and smoke in front of another one.
    let glowing: Material = Surface {
        base_color: [0.0; 3],
        emissive: [0.6; 3],
        ..Surface::default()
    }
    .into();
    let mut scene = capture(&World {
        meshes: vec![Mesh::cuboid([0.5, 20.0, 0.5])],
        materials: vec![glowing],
        instances: vec![
            Instance::at(0, 0, [-2.013, 0.0, 1.0]).turned(0.3),
            Instance::at(0, 0, [2.013, 0.0, -3.0]).turned(0.3),
        ],
        ..World::default()
    });
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    let look = ParticleLook {
        picture,
        ..ParticleLook::default()
    };
    // One sheet over most of the view, and the same cut into pieces that count as small.
    let whole = [Particle {
        size: 6.5,
        color: [0.05, 0.05, 0.05, 1.0],
        ..Particle::default()
    }];
    let side = 13;
    let pieces: Vec<Particle> = (0..side * side)
        .map(|i| Particle {
            position: [
                (i % side) as f32 * 0.5 - 3.0,
                (i / side) as f32 * 0.5 - 3.0,
                0.0,
            ],
            size: 0.5,
            ..whole[0]
        })
        .collect();
    let mut draw =
        |sheet: &[Particle]| shot(&mut scene, uniform(0.3), FRONT, &[around(look, sheet)]);
    let (half, full) = (draw(&whole), draw(&pieces));
    for (x, y) in (40..160).flat_map(|y| (40..160).map(move |x| (x, y))) {
        let (a, b) = (half.pixel(x, y)[1], full.pixel(x, y)[1]);
        assert!(a.abs_diff(b) <= 2, "{x} {y}: {a} at half size, {b} at full");
    }
    // Each pixel of the edge lies between the pole and the smoke, but for the last bit, which noise
    // rounds up or down.
    let row: Vec<u8> = (40..90).map(|x| half.pixel(x, 100)[1]).collect();
    let [dark, bright] = [half.pixel(100, 100)[1], half.pixel(56, 100)[1]];
    assert!(bright > dark + 60, "{bright} {dark}");
    assert!(
        row.iter().all(|v| (dark - 1..=bright + 1).contains(v)),
        "{row:?}"
    );
    assert!(
        half.pixel(131, 100)[1].abs_diff(dark) <= 1,
        "the pole behind is hidden"
    );
}

#[test]
fn smoke_is_as_grey_as_its_particles() {
    let _gpu = serial();
    // A hundred thin layers in the format with few bits. Each would lose a little colour.
    let context = SceneCapture::new().unwrap().renderer().context().clone();
    let mut scene = SceneCapture::with_context(context, Detail::Compact).unwrap();
    scene.load(&World::default()).unwrap();
    let picture = Some(cells(&mut scene, &[[255; 4]]));
    let sheets: Vec<Particle> = (0..100)
        .map(|i| Particle {
            position: [0.0, 0.0, i as f32 * -0.01],
            size: 3.0,
            color: [0.3, 0.3, 0.3, 0.04],
            ..Particle::default()
        })
        .collect();
    let look = ParticleLook {
        picture,
        ..ParticleLook::default()
    };
    let image = shot(&mut scene, uniform(0.6), FRONT, &[around(look, &sheets)]);
    let share = 0.96_f32.powi(100);
    let expected = shown([0.3 * (1.0 - share) + 0.6 * share; 3]);
    let found = mean(&image, 90..110, 90..110);
    assert!(
        (0..3).all(|k| (found[k] - expected[k]).abs() < 2.0),
        "{found:?} {expected:?}"
    );
}

#[test]
fn bad_looks_are_refused() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let gone = cells(&mut scene, &[[255; 4]]);
    scene.renderer_mut().remove_picture(gone);
    let one = [Particle::default()];
    for look in [
        ParticleLook {
            picture: Some(gone),
            ..ParticleLook::default()
        },
        ParticleLook {
            grid: [0, 4],
            ..ParticleLook::default()
        },
    ] {
        let batch = [around(look, &one)];
        let mut frame = Frame::new(FRONT, night());
        frame.particles = &batch;
        assert!(matches!(
            scene.capture(&frame, 16, 16),
            Err(GpuError::InvalidInput(_))
        ));
    }
    let empty = Picture {
        width: 4,
        height: 4,
        rgba: vec![0; 3],
    };
    assert!(scene.renderer_mut().add_picture(&empty.into()).is_err());
}
