//! The moon beside the sun of a computed sky.
use super::bounce::light_of;
use super::*;
use gpu::scene::{Air, Moon, Sun};

/// In degrees above the horizon, and around from where the sun is.
fn toward(up: f32, around: f32) -> Vec3 {
    let (up, around) = (up.to_radians(), around.to_radians());
    [up.cos() * around.cos(), up.sin(), up.cos() * around.sin()]
}

fn evening(sun_up: f32, power: f32, moon: Option<Moon>) -> Environment {
    let mut env = dark();
    env.sun = Sun {
        direction: toward(sun_up, 0.0),
        color: [power; 3],
        ..env.sun
    };
    env.sky.ambient = 1.0;
    env.sky.air = Some(Air {
        stars: 0.0,
        ..Air::default()
    });
    env.sky.moon = moon;
    env
}

fn brightness(image: &CapturedImage) -> Vec<f32> {
    let texels = image.rgba.as_chunks::<4>().0;
    texels.iter().map(|p| light_of(f32::from(p[1]))).collect()
}

/// Ground with a ball on it that casts a shadow.
fn yard() -> SceneCapture {
    capture(&World {
        meshes: vec![plane(50.0), Mesh::sphere(1.0, 24)],
        materials: vec![grey(0.5, 1.0)],
        instances: vec![
            Instance::at(0, 0, [0.0; 3]),
            Instance::at(1, 0, [0.0, 1.0, 0.0]),
        ],
        ..World::default()
    })
}

#[test]
fn a_moon_lights_the_night_as_a_sun_that_dim_would() {
    let _gpu = serial();
    let mut scene = yard();
    let camera = Camera::look_at([6.0, 5.0, 6.0], [0.0, 0.8, 0.0], 1.2);
    let moon = Moon {
        direction: toward(35.0, 130.0),
        color: [2.0, 2.0, 1.9],
        size: 0.0047,
        full: true,
        ..Moon::default()
    };
    let mut alone = evening(0.0, 0.0, None);
    alone.sun = Sun {
        direction: moon.direction,
        color: moon.color,
        ..alone.sun
    };
    let mut shown = |env| {
        let image = scene
            .capture(&Frame::new(camera, env), 160, 120)
            .expect("capture");
        brightness(&image)
    };
    let want = shown(alone);
    let got = shown(evening(-40.0, 3.0, Some(moon)));
    let off = got.iter().zip(&want).map(|(a, b)| (a - b).abs());
    let most = off.fold(0.0_f32, f32::max);
    let (dark, bright) = want
        .iter()
        .fold((1.0_f32, 0.0_f32), |(a, b), v| (a.min(*v), b.max(*v)));
    println!("from {dark} to {bright}, off by {most}");
    assert!(bright > 4.0 * dark, "there is a shadow");
    assert!(most < 0.02 * bright, "{most}");
}

#[test]
fn how_much_of_the_moon_there_is_depends_on_the_sun() {
    let given = |around: f32| {
        let moon = Moon {
            direction: toward(0.0, around),
            color: [1.0; 3],
            ..Moon::default()
        };
        moon.light(toward(0.0, 0.0))[0]
    };
    // Allen's magnitudes: a half moon gives a tenth of the light of a full one.
    assert!((given(180.0) - 1.0).abs() < 1e-3);
    assert!((0.07..0.11).contains(&given(90.0)), "{}", given(90.0));
    assert!(given(10.0) < 0.002, "{}", given(10.0));

    let _gpu = serial();
    let mut scene = capture(&World::default());
    // The moon in the west and its face as large as the picture.
    let direction = toward(30.0, 90.0);
    let camera = Camera::look_at([0.0; 3], direction, 0.12);
    let mut face = |env: Environment| {
        let image = scene
            .capture(&Frame::new(camera, env), 200, 200)
            .expect("capture");
        brightness(&image)
    };
    let moon = |full| {
        Some(Moon {
            direction,
            size: 0.05,
            face: 0.3,
            full,
            color: [0.01; 3],
        })
    };
    let full = face(evening(-30.0, 3.0, moon(true)));
    let part = face(evening(-30.0, 3.0, moon(false)));
    let bright = |image: &[f32], side: std::ops::Range<usize>| {
        let on = |i: &(usize, &f32)| side.contains(&(i.0 % 200)) && *i.1 > 0.02;
        image.iter().enumerate().filter(on).count() as f32
    };
    let (all, half) = (bright(&full, 0..200), bright(&part, 0..200));
    println!("{all} pixels of a full moon, {half} of this one");
    let round = PI * (0.05 / 0.06_f32.tan() * 100.0).powi(2);
    assert!((all / round - 1.0).abs() < 0.06, "{all} for {round}");
    // The sun is around to the left from there, and below.
    // They stand 104 degrees apart, so five eighths of it are in the light.
    assert!((0.56..0.66).contains(&(half / all)), "{half}");
    let (left, right) = (bright(&part, 0..100), bright(&part, 100..200));
    assert!(
        left.max(right) > 2.0 * left.min(right),
        "{left} and {right}"
    );
    // It has seas, as dark as on the map.
    let there: Vec<f32> = full.iter().copied().filter(|v| *v > 0.02).collect();
    let mean = there.iter().sum::<f32>() / there.len() as f32;
    let rough = there.iter().map(|v| (v / mean - 1.0).powi(2)).sum::<f32>() / there.len() as f32;
    assert!((rough.sqrt() / 0.521 - 1.0).abs() < 0.03, "{}", rough.sqrt());
}

#[test]
fn light_goes_from_the_sun_to_the_moon_without_a_jump() {
    let _gpu = serial();
    let mut scene = yard();
    let moon = Moon {
        direction: toward(25.0, 170.0),
        color: [0.02; 3],
        full: true,
        ..Moon::default()
    };
    let mut last: Option<f32> = None;
    let mut least = f32::MAX;
    for i in 0..60 {
        let up = 1.0 - 0.1 * i as f32;
        let mut env = evening(up, 3.0, Some(moon));
        env.post.exposure = 8.0;
        let frame = Frame::new(overhead(8.0, 0.0, 2.0), env);
        let image = scene.capture(&frame, 16, 16).expect("capture");
        let light = brightness(&image).iter().sum::<f32>() / 256.0;
        if let Some(last) = last {
            assert!(
                (0.8..1.03).contains(&(light / last)),
                "{last} to {light} at {up}"
            );
        }
        last = Some(light);
        least = least.min(light);
    }
    let mut env = evening(-30.0, 3.0, Some(moon));
    env.post.exposure = 8.0;
    let frame = Frame::new(overhead(8.0, 0.0, 2.0), env);
    let image = scene.capture(&frame, 16, 16).expect("capture");
    let night = brightness(&image).iter().sum::<f32>() / 256.0;
    println!("{least} at the end of the evening, {night} at night");
    assert!(
        night > 0.02,
        "the moon is what is left of the light, {night}"
    );
}

#[test]
fn by_day_the_moon_is_as_bright_as_a_cloud() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let direction = toward(50.0, 120.0);
    let camera = Camera::look_at([0.0; 3], direction, 0.4);
    let mut middle = |moon| {
        let mut env = evening(40.0, 6.0, moon);
        env.post.exposure = 0.7;
        let image = scene
            .capture(&Frame::new(camera, env), 64, 64)
            .expect("capture");
        brightness(&image)[32 * 64 + 32]
    };
    let sky = middle(None);
    let moon = middle(Some(Moon {
        direction,
        size: 0.03,
        full: true,
        ..Moon::default()
    }));
    println!("sky {sky}, moon {moon}");
    assert!((1.3..4.0).contains(&(moon / sky)), "{}", moon / sky);
}
