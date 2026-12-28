//! What moves while the shutter is open, against the average of many moments of that time.
use super::models::{File, at, ball, factors};
use super::*;
use gpu::scene::{Model, Placed, Quality, Smoothing};

const SIZE: (u32, u32) = (640, 400);
const STEP: f32 = 1.0 / 60.0;
const LAST: u32 = 24;

/// Posts before a wall of squares that are not very different: how the edges of what stands still come out
/// is not what this is about.
fn world() -> World {
    let mut instances = Vec::new();
    for i in 0..9 {
        let x = -2.0 + 0.5 * i as f32;
        instances.push(Instance::at(0, 1, [x, 0.0, -1.0]));
    }
    for (i, j) in (0..24).flat_map(|i| (0..12).map(move |j| (i, j))) {
        let place = [i as f32 * 0.5 - 6.0, j as f32 * 0.5 - 3.0, -4.0];
        instances.push(Instance::at(1, (i + j) % 2, place));
    }
    World {
        meshes: vec![
            Mesh::cuboid([0.03, 1.4, 0.03]),
            Mesh::cuboid([0.25, 0.25, 0.02]),
        ],
        materials: vec![grey(0.32, 1.0), grey(0.42, 0.8)],
        instances,
        ..World::default()
    }
}

/// A ball with stripes, so that it shows when it turns.
fn striped() -> Model {
    let mesh = ball(24);
    let mut file = File::new(&mesh, &factors([0.9, 0.4, 0.1], 0.0, 0.8));
    let stripe = |v: &Vertex| [(v.position[0] * 9.0).sin().mul_add(0.45, 0.55); 3];
    file.attribute("COLOR_0", mesh.vertices.iter().map(stripe));
    file.read()
}

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// The light of each pixel, of which `fine` by `fine` of the picture make one.
fn light(image: &CapturedImage, fine: usize) -> Vec<f32> {
    let (w, h) = (SIZE.0 as usize, SIZE.1 as usize);
    let steps: [f32; 256] = std::array::from_fn(|v| linear(v as u8) / (fine * fine) as f32);
    let mut out = vec![0.0; w * h * 3];
    for (i, pixel) in image.rgba.chunks(4).enumerate() {
        let (x, y) = (i % (w * fine) / fine, i / (w * fine) / fine);
        for (k, v) in pixel[..3].iter().enumerate() {
            out[(y * w + x) * 3 + k] += steps[usize::from(*v)];
        }
    }
    out
}

/// The root of the mean square between two pictures, both in the steps of a screen.
fn apart(a: &[f32], b: &[f32]) -> f32 {
    let shown = |v: f32| 255.0 * v.max(0.0).powf(1.0 / 2.2);
    let pairs = a.iter().zip(b);
    let all = pairs.map(|(a, b)| (shown(*a) - shown(*b)).powi(2));
    (all.sum::<f32>() / a.len() as f32).sqrt()
}

fn kept(name: &str, light: &[f32]) {
    let Ok(folder) = std::env::var("SHUTTER_PICTURES") else {
        return;
    };
    let shown = |v: &f32| (255.0 * v.max(0.0).powf(1.0 / 2.2)).round().min(255.0) as u8;
    let mut file = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
    file.extend(light.iter().map(shown));
    std::fs::write(format!("{folder}/{name}.ppm"), file).unwrap();
}

/// How fast the ball goes by in metres a second, how fast it turns, and how fast the view turns, both in
/// radians a second.
#[derive(Clone, Copy)]
struct Going {
    ball: f32,
    turning: f32,
    view: f32,
}

fn shot(
    scene: &mut SceneCapture,
    model: gpu::scene::ModelId,
    going: Going,
    (time, shutter): (f32, f32),
    fine: u32,
) -> Vec<f32> {
    let mut env = uniform(0.7);
    env.post.bloom = 0.0;
    env.post.shutter = shutter;
    // The last picture is taken when all is in the middle.
    let since = time - (LAST - 1) as f32 * STEP;
    let yaw = going.view * since;
    let camera = Camera::look_at([0.0, 0.0, 3.0], [yaw.sin(), 0.0, 3.0 - yaw.cos()], 0.9);
    let (s, c) = (going.turning * since).sin_cos();
    let mut place = at([going.ball * since + 0.1, 0.1, 0.4]);
    // What turns is long and thin, or one would hardly see it.
    let (wide, high) = if going.turning > 0.0 {
        (0.1, 0.9)
    } else {
        (0.4, 0.4)
    };
    (place[0][0], place[0][1]) = (c * wide, -s * high);
    (place[1][0], place[1][1]) = (s * wide, c * high);
    place[2][2] = wide;
    let models = [Placed {
        key: 1,
        ..Placed::new(model, place)
    }];
    let frame = Frame {
        time,
        models: &models,
        ..Frame::new(camera, env)
    };
    let image = scene.capture(&frame, SIZE.0 * fine, SIZE.1 * fine);
    light(&image.expect("capture"), fine as usize)
}

#[test]
fn what_moves_is_smeared_as_on_film() {
    let _gpu = serial();
    let scene = |smoothing| {
        let mut scene = capture(&world());
        let renderer = scene.renderer_mut();
        renderer.set_stills(false);
        renderer.set_quality(Quality {
            smoothing,
            models: 0,
            ..Quality::HIGH
        });
        let model = scene.renderer_mut().add_model(&striped()).unwrap();
        (scene, model)
    };
    let (mut samples, sample_model) = scene(Smoothing::Samples);
    let (mut adding, model) = scene(Smoothing::Temporal);
    let mut last = |going, shutter| {
        // A new clip: time runs backwards.
        let all = (0..LAST).map(|i| shot(&mut adding, model, going, (i as f32 * STEP, shutter), 1));
        all.last().expect("pictures")
    };
    let still = Going {
        ball: 0.0,
        turning: 0.0,
        view: 0.0,
    };
    // Where nothing moves nothing changes.
    let off = apart(&last(still, 1.0), &last(still, 0.0));
    assert!(off < 0.05, "{off}");
    let mut far = 0.0_f32;
    for (name, open, going) in [
        (
            "ball",
            0.5,
            Going {
                ball: 12.0,
                ..still
            },
        ),
        (
            "pointer",
            0.5,
            Going {
                turning: 15.0,
                ..still
            },
        ),
        ("view", 0.5, Going { view: 2.0, ..still }),
        (
            "both",
            1.0,
            Going {
                ball: -6.0,
                turning: 0.0,
                view: 1.0,
            },
        ),
    ] {
        const COUNT: u32 = 16;
        let mut truth = vec![0.0; (SIZE.0 * SIZE.1 * 3) as usize];
        for i in 0..COUNT {
            let part = (i as f32 + 0.5) / COUNT as f32 - 0.5;
            let time = ((LAST - 1) as f32 + part * open) * STEP;
            let one = shot(&mut samples, sample_model, going, (time, 0.0), 2);
            for (sum, v) in truth.iter_mut().zip(one) {
                *sum += v / COUNT as f32;
            }
        }
        let (without, with) = (last(going, 0.0), last(going, open));
        for (kind, picture) in [("truth", &truth), ("without", &without), ("with", &with)] {
            kept(&format!("{name}-{kind}"), picture);
        }
        let [without, with] = [&without, &with].map(|p| apart(p, &truth));
        println!("{name}: {without:.2} without, {with:.2} with");
        far = far.max(with / without);
    }
    assert!(far < 0.5, "{far}");
}
