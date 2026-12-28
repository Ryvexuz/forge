//! Clouds with depth.
use super::bounce::light_of;
use super::*;
use gpu::scene::{Air, CloudLayer, Clouds, Smoothing, Sun};

fn cloudy(cover: f32, direction: Vec3, drift: [f32; 2]) -> Environment {
    let mut env = dark();
    env.sun = Sun {
        direction,
        color: [1.0; 3],
        ..env.sun
    };
    env.sky.air = Some(Air::default());
    env.sky.ambient = 1.0;
    env.sky.clouds = Some(Clouds {
        color: [1.0; 3],
        cover,
        layer: Some(CloudLayer {
            drift,
            ..CloudLayer::default()
        }),
    });
    env
}

const HIGH_SUN: Vec3 = [0.3, 0.9, 0.2];
const STILL: [f32; 2] = [0.0; 2];

fn at_time(camera: Camera, env: Environment, time: f32) -> Frame<'static> {
    Frame {
        time,
        ..Frame::new(camera, env)
    }
}

/// How much two pictures differ on average, in steps of 255.
fn apart(a: &CapturedImage, b: &CapturedImage) -> f32 {
    let sum: u32 = (a.rgba.iter().zip(&b.rgba))
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum();
    sum as f32 / a.rgba.len() as f32
}

/// The sky above the horizon.
fn upward() -> Camera {
    Camera::look_at([0.0, 2.0, 0.0], [-0.6, 2.5, -0.8], 1.2)
}

#[test]
fn clouds_made_a_part_at_a_time_are_as_made_at_once() {
    let _gpu = serial();
    for drift in [STILL, [20.0, 10.0]] {
        let mut env = cloudy(0.5, HIGH_SUN, drift);
        env.sun.color = [4.0; 3];
        let mut steady = capture(&World::default());
        steady.renderer_mut().set_stills(false);
        steady.renderer_mut().set_quality(Quality {
            smoothing: Smoothing::Samples,
            ..Quality::default()
        });
        // Three pictures' worth of frames.
        for i in 0..384 {
            let frame = at_time(upward(), env, 100.0 + i as f32 / 60.0);
            steady.capture(&frame, 64, 64).expect("capture");
        }
        // The first of a new size shows the picture of the whole sky, and from then on rays of its own come in.
        let mut own = |i: u32| {
            let frame = at_time(upward(), env, 100.0 + (384 + i) as f32 / 60.0);
            (frame, steady.capture(&frame, 512, 512).expect("capture"))
        };
        let (first, coarse) = own(0);
        for i in 1..95 {
            own(i);
        }
        let (frame, parts) = own(95);
        let first = capture(&World::default())
            .capture(&first, 512, 512)
            .expect("capture");
        let whole = capture(&World::default())
            .capture(&frame, 512, 512)
            .expect("capture");
        let mut before = frame;
        before.time -= 40.0;
        let other = capture(&World::default())
            .capture(&before, 512, 512)
            .expect("capture");
        let (off, moved) = (apart(&parts, &whole), apart(&other, &whole));
        let coarse = apart(&coarse, &first);
        println!(
            "drift {drift:?}: {off} apart, at first {coarse}, and {moved} from 40 seconds ago"
        );
        assert!(off <= 0.6 && coarse <= 2.0, "{off} {coarse}");
        assert!(drift == STILL || moved > 4.0 * off, "{moved} {off}");
    }
}

#[test]
fn clouds_stay_sharp_behind_a_post_while_the_view_turns() {
    let _gpu = serial();
    let post = World {
        meshes: vec![plane(3.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [-3.5, 4.0, -5.0])],
        ..World::default()
    };
    let mut env = cloudy(0.5, HIGH_SUN, [20.0, 10.0]);
    env.sun.color = [4.0; 3];
    let look = |i: u32| {
        let turn = 0.6 - i as f32 * 0.002;
        let camera = Camera::look_at([0.0, 2.0, 0.0], [-turn.sin(), 2.6, -turn.cos()], 0.7);
        at_time(camera, env, 100.0 + i as f32 / 60.0)
    };
    let mut turning = capture(&post);
    turning.renderer_mut().set_stills(false);
    turning.renderer_mut().set_quality(Quality {
        smoothing: Smoothing::Samples,
        ..Quality::default()
    });
    for i in 0..120 {
        turning.capture(&look(i), 768, 768).expect("capture");
    }
    // With another size it begins anew, with the picture of the whole sky.
    let [own, coarse] = [768, 770].map(|size| {
        let mut alone = capture(&post);
        let [a, b] = [&mut turning, &mut alone]
            .map(|scene| scene.capture(&look(120), size, size).expect("capture"));
        apart(&a, &b)
    });
    println!("{own} apart while the view turns, and {coarse} without rays of its own");
    assert!(own < 0.85 * coarse, "{own} {coarse}");
}

#[test]
fn ice_veils_the_sky_and_shades_nothing() {
    let _gpu = serial();
    let mut scene = capture(&field());
    let sun = unit(HIGH_SUN);
    // Beside the sun, away from it, and the ground.
    let mut light = |ice: f32, cover: f32| {
        let mut env = cloudy(cover, HIGH_SUN, STILL);
        env.sun.color = [1.5; 3];
        env.sky.clouds = env.sky.clouds.map(|clouds| Clouds {
            layer: clouds.layer.map(|layer| CloudLayer { ice, ..layer }),
            ..clouds
        });
        let eye = [0.0, 5.0, 0.0];
        [
            [sun[0] + 0.25, sun[1], sun[2]],
            [-0.8, 0.7, -0.4],
            [0.0, -1.0, 0.01],
        ]
        .map(|way| {
            let camera = Camera::look_at(eye, std::array::from_fn(|k| eye[k] + way[k]), 0.4);
            let image = scene
                .capture(&at_time(camera, env, 0.0), 64, 64)
                .expect("capture");
            mean(&image, 8..56, 8..56).map(light_of)
        })
    };
    let [none, some, full] = [0.0, 0.5, 1.0].map(|ice| light(ice, 0.0));
    println!("{none:.3?}\n{some:.3?}\n{full:.3?}");
    for at in [0, 1] {
        // It is white, so it adds most to red, of which the sky has least.
        assert!(some[at][0] > 1.03 * none[at][0] && full[at][0] > 1.03 * some[at][0]);
        let blue = |light: [f32; 3]| light[2] / light[0];
        assert!(blue(full[at]) < 0.8 * blue(none[at]));
    }
    // Ice throws most light on.
    assert!(full[0][1] - none[0][1] > 2.0 * (full[1][1] - none[1][1]));
    let [before, after] = [none, full].map(|light| light[2][1]);
    assert!((0.95..1.3).contains(&(after / before)), "{before} {after}");
}

/// White ground, 6 km wide.
fn field() -> World {
    World {
        meshes: vec![plane(3000.0)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

#[test]
fn clouds_cover_the_share_that_was_asked_for() {
    let _gpu = serial();
    let mut scene = capture(&field());
    const COUNT: u32 = 12;
    let mut shares = Vec::new();
    for cover in [0.0, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
        // From below the clouds down to the field, at several times for more of them.
        let mut share = 0.0;
        for i in 0..COUNT {
            let mut ground = |sun: Vec3| {
                let mut env = cloudy(cover, HIGH_SUN, [60.0, 0.0]);
                env.sun.color = sun;
                let camera = Camera::look_at([0.0, 1000.0, 0.0], [0.0, 0.0, 1.0], 2.2);
                let frame = at_time(camera, env, 100.0 * i as f32);
                scene.capture(&frame, 128, 128).expect("capture")
            };
            let lit = ground([1.5; 3]);
            let light = |x: u32, y: u32| mean(&lit, x..x + 4, y..y + 4).map(light_of)[1];
            // Sunny is what is much brighter than the darkest.
            let all: Vec<f32> = (0..32 * 32)
                .map(|at| light(at % 32 * 4, at / 32 * 4))
                .collect();
            let air = Air::default();
            let up = unit(HIGH_SUN)[1];
            let sunny = 0.5 * 1.5 * air.sunlight(0.1, up, 0.0047)[1] * up / PI;
            let open = all.iter().filter(|light| **light > 0.6 * sunny).count();
            share += open as f32 / (all.len() as u32 * COUNT) as f32;
        }
        println!("cover {cover}: the sun gets to {share:.3} of the ground");
        shares.push((cover, share));
    }
    for pair in shares.windows(2) {
        assert!(pair[0].1 > pair[1].1, "{pair:?}");
    }
    for (cover, share) in shares {
        assert!((share - (1.0 - cover)).abs() < 0.12, "{cover} {share}");
    }
}

#[test]
fn a_place_is_in_the_shade_where_a_cloud_hides_the_sun() {
    let _gpu = serial();
    let mut scene = capture(&field());
    let sun = unit(HIGH_SUN);
    let (mut agree, mut shady) = (0, 0);
    let count = 40;
    for i in 0..count {
        let mut env = cloudy(0.5, HIGH_SUN, STILL);
        let x = (i % 8) as f32 * 700.0 - 2450.0;
        let z = (i / 8) as f32 * 900.0 - 1800.0;
        env.sun.color = [1.5; 3];
        let down = Camera::look_at([x, 5.0, z], [x, 0.0, z + 0.01], 0.3);
        let image = scene
            .capture(&at_time(down, env, 0.0), 16, 16)
            .expect("capture");
        let ground = light_of(mean(&image, 4..12, 4..12)[1]);
        let direct = 0.5 * 1.5 * Air::default().sunlight(0.1, sun[1], 0.0047)[1] * sun[1] / PI;
        // What is left of the sun itself, which is so bright that it is shown in steps of its light.
        env.sun.color = [0.004; 3];
        env.sky.disc = 1.0;
        let eye = [x, 0.5, z];
        let up = Camera::look_at(eye, std::array::from_fn(|k| eye[k] + sun[k]), 0.004);
        let image = scene
            .capture(&at_time(up, env, 0.0), 16, 16)
            .expect("capture");
        let disc = light_of(mean(&image, 6..10, 6..10)[1]);
        let open = Air::default().sunlight(0.1, sun[1], 0.0047)[1] * 0.004 * 400.0;
        let (lit, seen) = (ground > 0.6 * direct, disc > 0.5 * open.min(0.7));
        println!("{x} {z}: ground {ground:.3} of {direct:.3}, sun {disc:.3} of {open:.3}");
        agree += u32::from(lit == seen);
        shady += u32::from(!lit);
    }
    assert!((8..=32).contains(&shady), "{shady}");
    // Edges are softer in the shade than in the sky.
    assert!(agree * 10 >= count * 9, "{agree} of {count}");
}

#[test]
fn a_full_cover_lets_as_much_light_through_as_theory_says() {
    let _gpu = serial();
    let mut scene = capture(&field());
    let mut light = |cover: f32, sun: f32| {
        let mut env = cloudy(cover, HIGH_SUN, STILL);
        env.sun.color = [sun; 3];
        let camera = Camera::look_at([0.0, 5.0, 0.0], [0.0, 0.0, 0.01], 0.3);
        let image = scene
            .capture(&at_time(camera, env, 0.0), 16, 16)
            .expect("capture");
        light_of(mean(&image, 4..12, 4..12)[1]) / sun
    };
    let (open, closed) = (light(0.0, 2.0), light(1.0, 2.0));
    println!("open {open:.4}, closed {closed:.4}, {:.3}", closed / open);
    // Layers of cloud that hide the sun let through a tenth to a half of its light.
    let share = closed / open;
    assert!((0.1..0.5).contains(&share), "{share}");
}

#[test]
fn shade_moves_evenly_with_the_clouds_and_the_sun() {
    let _gpu = serial();
    let mut scene = capture(&field());
    scene.renderer_mut().set_stills(false);
    scene.renderer_mut().set_quality(Quality {
        smoothing: Smoothing::Samples,
        ..Quality::default()
    });
    // An afternoon in ten seconds, seen from below the clouds.
    let mut shot = |i: u32| {
        let turn = 0.6 + i as f32 / 600.0 * 0.5;
        let mut env = cloudy(0.5, [turn.sin(), turn.cos(), 0.2], [20.0, 0.0]);
        env.sun.color = [1.5; 3];
        let camera = Camera::look_at([0.0, 1000.0, 0.0], [0.0, 0.0, 1.0], 1.2);
        let frame = at_time(camera, env, 10.0 + i as f32 / 60.0);
        scene.capture(&frame, 160, 120).expect("capture")
    };
    let mut last = shot(0);
    let steps: Vec<f32> = (1..600)
        .map(|i| {
            let next = shot(i);
            let step = apart(&last, &next);
            last = next;
            step
        })
        .collect();
    let mean = steps.iter().sum::<f32>() / steps.len() as f32;
    let most = steps.iter().copied().fold(0.0, f32::max);
    println!("from picture to picture {mean} on average and {most} at most");
    assert!(mean > 0.0 && most < 5.0 * mean + 0.3, "{mean} {most}");
}
