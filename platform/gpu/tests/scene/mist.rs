//! Light that hangs in the air, against what adding it up along each ray gives.
use super::bounce::light_of;
use super::*;
use gpu::scene::{Mist, Quality};
use std::f32::consts::PI;

const DEEP: f32 = 12.0;

/// Looks along z at a wall that sends nothing back, `DEEP` metres away.
fn view() -> Camera {
    Camera::look_at([0.0; 3], [0.0, 0.0, DEEP], 0.8)
}

fn wall(material: Material) -> World {
    let mut wall = Mesh::cuboid([40.0, 40.0, 0.5]);
    wall.vertices
        .iter_mut()
        .for_each(|v| v.position[2] += DEEP + 0.5);
    World {
        meshes: vec![wall],
        materials: vec![material],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

/// The way through a pixel of a picture with 128 by 128 of them, one metre along the view.
fn way(x: u32, y: u32) -> [f32; 3] {
    let side = 0.4_f32.tan();
    let part = |at: u32| (at as f32 + 0.5) / 64.0 - 1.0;
    // Looking along z, x goes to the left.
    [-part(x) * side, -part(y) * side, 1.0]
}

fn length(v: [f32; 3]) -> f32 {
    v.iter().map(|c| c * c).sum::<f32>().sqrt()
}

/// Share of light that goes on by an angle with this cosine, over all directions.
fn thrown(k: f32, cosine: f32) -> f32 {
    (1.0 - k * k) / (4.0 * PI * (1.0 + k * k - 2.0 * k * cosine).powf(1.5))
}

#[test]
fn even_mist_takes_and_gives_as_much_as_it_should() {
    let _gpu = serial();
    let mut env = uniform(0.4);
    env.mist = Some(Mist {
        density: 0.05,
        ..Mist::default()
    });
    let frame = Frame::new(view(), env);
    let mut black = capture(&wall(grey(0.0, 1.0)));
    // What the wall sends back by itself, as even a black surface has some shine.
    let clear = |scene: &mut SceneCapture| {
        let env = Environment { mist: None, ..env };
        let image = scene.capture(&Frame::new(view(), env), 128, 128);
        light_of(image.expect("render").pixel(64, 64)[1].into())
    };
    let bare = clear(&mut black);
    let image = black.capture(&frame, 128, 128).expect("render");
    for (x, y) in [(64, 64), (5, 64), (5, 5), (120, 90)] {
        let long = length(way(x, y)) * DEEP;
        let left = (-0.05 * long).exp();
        let light = light_of(image.pixel(x, y)[1].into());
        let right = 0.4 * (1.0 - left) + bare * left;
        println!("{x} {y}: {light:.4}, {right:.4} would be right");
        assert!((light / right - 1.0).abs() < 0.04);
    }
}

#[test]
fn a_lamp_lights_the_mist_around_it() {
    let _gpu = serial();
    let (at, strength, k) = ([1.2_f32, 0.5, 5.0], 6.0, 0.4);
    let density = 0.04;
    let mut env = dark();
    env.mist = Some(Mist {
        density,
        forward: k,
        ..Mist::default()
    });
    let lamp = PointLight {
        position: at,
        color: [strength; 3],
        range: 200.0,
        ..PointLight::default()
    };
    let mut scene = capture(&wall(grey(0.0, 1.0)));
    let frame = Frame {
        lights: &[lamp],
        ..Frame::new(view(), env)
    };
    // The light in each cell is looked for in one place in each frame.
    for _ in 0..60 {
        scene.draw(&frame, 128, 128).expect("render");
    }
    let image = scene.capture(&frame, 128, 128).expect("render");
    let bare = scene
        .capture(
            &Frame {
                environment: Environment { mist: None, ..env },
                ..frame
            },
            128,
            128,
        )
        .expect("render");
    let mut worst = 0.0_f32;
    for (x, y) in [(64, 64), (40, 40), (90, 90), (10, 64), (64, 110), (20, 48)] {
        let ray = way(x, y);
        let long = length(ray);
        let steps = 20_000;
        let step = DEEP * long / steps as f32;
        let light: f32 = (0..steps)
            .map(|i| {
                let t = (i as f32 + 0.5) * step;
                let place = ray.map(|v| v / long * t);
                let to: [f32; 3] = std::array::from_fn(|k| at[k] - place[k]);
                let far = length(to);
                let cosine = (0..3).map(|k| ray[k] / long * to[k] / far).sum();
                strength / (far * far) * thrown(k, cosine) * density * (-density * t).exp() * step
            })
            .sum();
        let light = light + light_of(bare.pixel(x, y)[1].into()) * (-density * DEEP * long).exp();
        let shown = light_of(mean(&image, x - 1..x + 2, y - 1..y + 2)[1]);
        println!("{x} {y}: {shown:.4}, {light:.4} would be right");
        worst = worst.max((shown / light - 1.0).abs());
    }
    println!("{worst:.3} off at most");
    assert!(worst < 0.08, "{worst}");
}

/// A torch across the view. The cells of the mist are larger than the lamp and the beginning of its
/// cone, and must not show there.
#[test]
fn a_torch_begins_without_blocks() {
    let _gpu = serial();
    let (at, strength, density) = ([0.45_f32, 0.0, 3.0], 60.0, 0.03);
    let mut env = dark();
    env.mist = Some(Mist {
        density,
        forward: 0.0,
        ..Mist::default()
    });
    let (inner, outer) = (0.12_f32, 0.35_f32);
    let torch = PointLight {
        position: at,
        color: [strength; 3],
        range: 40.0,
        cone: Some(Cone {
            direction: [-1.0, 0.0, 0.0],
            inner,
            outer,
        }),
        ..PointLight::default()
    };
    let mut scene = capture(&wall(grey(0.0, 1.0)));
    let frame = Frame {
        lights: &[torch],
        ..Frame::new(view(), env)
    };
    for _ in 0..60 {
        scene.draw(&frame, 128, 128).expect("render");
    }
    let image = scene.capture(&frame, 128, 128).expect("render");
    let light_at = |x: u32, y: u32| {
        let ray = way(x, y);
        let long = length(ray);
        let steps = 4_000;
        let step = DEEP * long / steps as f32;
        (0..steps)
            .map(|i| {
                let t = (i as f32 + 0.5) * step;
                let from: [f32; 3] = std::array::from_fn(|k| ray[k] / long * t - at[k]);
                let far = length(from).max(1e-3);
                let facing = -from[0] / far;
                let share = (facing - outer.cos()) / (inner.cos() - outer.cos());
                let share = share.clamp(0.0, 1.0).powi(2);
                strength * share / (far * far * 4.0 * PI) * density * (-density * t).exp() * step
            })
            .sum::<f32>()
    };
    // Up to a cell away counts as the same place.
    let cell = 2_i32;
    let mut worst = (0.0_f32, 0, 0);
    for y in (20..108).step_by(3) {
        for x in (20..108).step_by(3) {
            let shown = light_of(image.pixel(x, y)[1].into());
            let mut most = 0.0_f32;
            for dy in [-cell, 0, cell] {
                for dx in [-cell, 0, cell] {
                    let near = light_at(x.strict_add_signed(dx), y.strict_add_signed(dy));
                    most = most.max(near);
                }
            }
            let over = shown - most;
            if over > worst.0 {
                worst = (over, x, y);
            }
        }
    }
    println!(
        "{worst:?} too bright at most, {} there",
        light_at(worst.1, worst.2)
    );
    assert!(worst.0 < 0.006, "{worst:?}");
}

#[test]
fn air_in_the_shadow_is_dark() {
    let _gpu = serial();
    let mut world = wall(grey(0.0, 1.0));
    // A roof over one half of the view.
    world.meshes.push(Mesh::cuboid([10.0, 0.1, 20.0]));
    world.instances.push(Instance::at(1, 0, [10.0, 6.0, 0.0]));
    let mut env = dark();
    env.sun.direction = [0.0, 1.0, 0.0];
    env.sun.color = [4.0; 3];
    env.mist = Some(Mist {
        density: 0.05,
        forward: 0.0,
        ..Mist::default()
    });
    let mut scene = capture(&world);
    let frame = Frame::new(view(), env);
    for _ in 0..40 {
        scene.draw(&frame, 128, 128).expect("render");
    }
    let image = scene.capture(&frame, 128, 128).expect("render");
    // x goes to the left.
    let [shade, sun] = [20, 108].map(|x| light_of(image.pixel(x, 64)[1].into()));
    let long = length(way(108, 64)) * DEEP;
    let right = 4.0 / (4.0 * PI) * (1.0 - (-0.05 * long).exp());
    println!("in the sun {sun:.4}, {right:.4} would be right, and in the shade {shade:.4}");
    assert!((sun / right - 1.0).abs() < 0.05);
    assert!(image.pixel(20, 64)[1] <= 2);
}

#[test]
fn mist_stays_in_place_when_the_eye_moves() {
    let _gpu = serial();
    let mut env = dark();
    env.mist = Some(Mist {
        density: 0.05,
        ..Mist::default()
    });
    let lamp = PointLight {
        position: [0.0, 0.5, 5.0],
        color: [5.0; 3],
        range: 60.0,
        ..PointLight::default()
    };
    let from = |x: f32| Frame {
        camera: Camera::look_at([x, 0.0, 0.0], [0.3 * x, 0.0, 10.0], 0.8),
        lights: std::slice::from_ref(&lamp),
        ..Frame::new(view(), env)
    };
    let mut still = capture(&wall(grey(0.0, 1.0)));
    let mut moving = capture(&wall(grey(0.0, 1.0)));
    for i in 0..60 {
        still.draw(&from(1.0), 128, 128).expect("render");
        let x = 1.0 - (59 - i) as f32 * 0.03;
        moving.draw(&from(x), 128, 128).expect("render");
    }
    let still = still.capture(&from(1.0), 128, 128).expect("render");
    let moving = moving.capture(&from(1.0), 128, 128).expect("render");
    let mut worst = 0.0_f32;
    for (x, y) in (8..120)
        .step_by(16)
        .flat_map(|x| (8..120).step_by(16).map(move |y| (x, y)))
    {
        let [a, b] = [&still, &moving].map(|image| light_of(mean(image, x..x + 4, y..y + 4)[1]));
        worst = worst.max((a - b).abs() / a.max(0.05));
    }
    // At 1.8 metres a second what is known is a few frames old, and the lamp throws its light on past the eye.
    println!("{worst:.3} off at most");
    assert!(worst < 0.15, "{worst}");
}

#[test]
fn mist_lies_low_and_can_be_left_out() {
    let _gpu = serial();
    let mut env = uniform(0.4);
    env.mist = Some(Mist {
        density: 0.2,
        height: Some(0.5),
        floor: -2.0,
        ..Mist::default()
    });
    let frame = Frame::new(view(), env);
    let mut scene = capture(&wall(grey(0.0, 1.0)));
    let image = scene.capture(&frame, 128, 128).expect("render");
    let [up, down] = [5, 122].map(|y| light_of(image.pixel(64, y)[1].into()));
    println!("above {up:.4}, below {down:.4}");
    assert!(down > 5.0 * up);
    let without = Environment { mist: None, ..env };
    let clear = scene
        .capture(&Frame::new(view(), without), 128, 128)
        .expect("render");
    let quality = Quality {
        mist: 0,
        ..Quality::HIGH
    };
    scene.renderer_mut().set_quality(quality);
    let left_out = scene.capture(&frame, 128, 128).expect("render");
    assert_eq!(left_out.rgba, clear.rgba);
}

/// Prints how long the picture takes with mist, for a sun and eight lamps with shadows.
#[test]
#[ignore = "measures"]
fn time_of_mist() {
    let _gpu = serial();
    let mut scene = capture(&wall(grey(0.5, 0.6)));
    let lamps: Vec<_> = (0..8)
        .map(|i| PointLight {
            position: [i as f32 * 2.0 - 7.0, 1.0, 6.0],
            color: [4.0; 3],
            range: 12.0,
            shadow: true,
            ..PointLight::default()
        })
        .collect();
    let env = Environment {
        mist: Some(Mist::default()),
        ..Environment::default()
    };
    let frame = Frame {
        lights: &lamps,
        ..Frame::new(view(), env)
    };
    for mist in [0, 64, 96, 128, 160] {
        let quality = Quality {
            mist,
            ..Quality::HIGH
        };
        scene.renderer_mut().set_quality(quality);
        let mut times = Vec::new();
        for _ in 0..40 {
            scene.capture(&frame, 1920, 1080).expect("render");
            times.extend(scene.renderer_mut().take_gpu_times());
        }
        times.sort_by(|a, b| a.total_ms.total_cmp(&b.total_ms));
        let t = times[times.len() / 2];
        println!("{mist}: {:.2} ms of {:.2}", t.part_ms[1], t.total_ms);
    }
}
