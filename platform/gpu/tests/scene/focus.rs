//! What a lens blurs, against the average of many pictures from all over its opening.
use super::*;
use gpu::scene::{Focus, Quality, Smoothing};

const SIZE: (u32, u32) = (960, 540);
/// Where the lens focuses.
const SHARP_M: f32 = 3.0;
const ANGLE: f32 = 0.35;

/// Posts before the focus, in it and behind it, a wall far behind them with small lamps on it, all of which
/// shine by themselves, so that they look the same from everywhere.
fn world() -> World {
    let mut materials = Vec::new();
    for color in [
        [0.9, 0.25, 0.1],
        [0.15, 0.6, 0.9],
        [0.7, 0.7, 0.65],
        [0.12, 0.2, 0.1],
        [9.0, 8.0, 5.0],
        [0.03, 0.03, 0.05],
    ] {
        let mut material = grey(0.0, 1.0);
        material.surface.emissive = color;
        materials.push(material);
    }
    World {
        meshes: vec![
            Mesh::cuboid([0.03, 2.0, 0.03]),
            Mesh::cuboid([0.2, 0.2, 0.05]),
            Mesh::cuboid([0.025; 3]),
        ],
        materials,
        ..World::default()
    }
}

fn things() -> Vec<Instance> {
    let mut all = Vec::new();
    for i in 0..5 {
        let x = i as f32 - 2.0;
        all.push(Instance::at(0, 0, [x * 0.16 + 0.05, -2.02, -1.1]));
        all.push(Instance::at(0, 1, [x * 0.26, -1.75, -SHARP_M]));
        all.push(Instance::at(0, 2, [x * 0.5 + 0.15, -1.6, -5.0]));
    }
    for (i, j) in (0..20).flat_map(|i| (0..12).map(move |j| (i, j))) {
        let at = [i as f32 * 0.4 - 3.8, j as f32 * 0.4 - 2.2, -12.0];
        all.push(Instance::at(1, if (i + j) % 2 == 0 { 3 } else { 5 }, at));
        if (i * 5 + j * 3) % 11 == 0 {
            all.push(Instance::at(2, 4, [at[0] + 0.1, at[1], -11.9]));
        }
    }
    all
}

/// As they look from beside the middle of the opening: what is in focus stays where it is in the picture.
fn seen_from([x, y]: [f32; 2], all: &[Instance]) -> Vec<Instance> {
    let lean = |instance: &Instance| {
        let mut out = *instance;
        let [a, b, c] = out.transform;
        out.transform = [
            std::array::from_fn(|k| a[k] - c[k] * x / SHARP_M - if k == 3 { x } else { 0.0 }),
            std::array::from_fn(|k| b[k] - c[k] * y / SHARP_M - if k == 3 { y } else { 0.0 }),
            c,
        ];
        out
    };
    all.iter().map(lean).collect()
}

fn frame(instances: &[Instance], focus: Option<Focus>, time: f32) -> Frame<'_> {
    let mut env = dark();
    env.post.exposure = 0.1;
    env.post.bloom = 0.0;
    env.post.focus = focus;
    let camera = Camera::look_at([0.0; 3], [0.0, 0.0, -1.0], ANGLE);
    Frame {
        instances,
        time,
        ..Frame::new(camera, env)
    }
}

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn light(image: &CapturedImage) -> Vec<f32> {
    let pixels = image.rgba.chunks(4);
    pixels
        .flat_map(|p| [p[0], p[1], p[2]].map(linear))
        .collect()
}

/// The root of the mean square between two pictures, both in the steps of a screen.
fn apart(a: &[f32], b: &[f32]) -> f32 {
    let shown = |v: f32| 255.0 * v.max(0.0).powf(1.0 / 2.2);
    let all = a
        .iter()
        .zip(b)
        .map(|(a, b)| (shown(*a) - shown(*b)).powi(2));
    (all.sum::<f32>() / a.len() as f32).sqrt()
}

fn scene(smoothing: Smoothing) -> SceneCapture {
    let mut scene = capture(&world());
    let renderer = scene.renderer_mut();
    renderer.set_stills(false);
    renderer.set_quality(Quality {
        smoothing,
        ..Quality::HIGH
    });
    scene
}

/// Where points of an even spread over the opening are, for one that is a metre across.
fn spread(count: u32) -> impl Iterator<Item = [f32; 2]> {
    (0..count).map(move |i| {
        let away = 0.5 * ((i as f32 + 0.5) / count as f32).sqrt();
        let (y, x) = (i as f32 * 2.399_963).sin_cos();
        [x * away, y * away]
    })
}

fn kept(name: &str, light: &[f32]) {
    let Ok(folder) = std::env::var("FOCUS_PICTURES") else {
        return;
    };
    let shown = |v: &f32| (255.0 * v.max(0.0).powf(1.0 / 2.2)).round().min(255.0) as u8;
    let mut file = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
    file.extend(light.iter().map(shown));
    std::fs::write(format!("{folder}/{name}.ppm"), file).unwrap();
}

#[test]
fn what_is_out_of_focus_looks_as_through_a_real_lens() {
    let _gpu = serial();
    let things = things();
    let mut samples = scene(Smoothing::Samples);
    let mut shot = |all: &[Instance], focus| {
        let image = samples.capture(&frame(all, focus, 0.0), SIZE.0, SIZE.1);
        light(&image.expect("capture"))
    };
    let plain = shot(&things, None);
    // Through a hole as small as a needle's everything is sharp.
    let tiny = Focus {
        distance: SHARP_M,
        stop: 500.0,
        blades: 0,
    };
    let off = apart(&shot(&things, Some(tiny)), &plain);
    assert!(off < 0.3, "{off}");
    let mut adding = scene(Smoothing::Temporal);
    for stop in [2.8, 1.4] {
        // As wide as the opening of a lens that shows as much on a full frame.
        let open = 0.012 / (0.5 * ANGLE).tan() / stop;
        const COUNT: u32 = 100;
        let mut truth = vec![0.0; plain.len()];
        for [x, y] in spread(COUNT) {
            let one = shot(&seen_from([x * open, y * open], &things), None);
            truth
                .iter_mut()
                .zip(one)
                .for_each(|(sum, v)| *sum += v / COUNT as f32);
        }
        let focus = Focus {
            distance: SHARP_M,
            stop,
            blades: 0,
        };
        let own = shot(&things, Some(focus));
        let mut last = Vec::new();
        for i in 0..24 {
            let frame = frame(&things, Some(focus), i as f32 / 60.0);
            let image = adding.capture(&frame, SIZE.0, SIZE.1);
            last = light(&image.expect("capture"));
        }
        let [without, with, added] = [&plain, &own, &last].map(|p| apart(p, &truth));
        println!("f/{stop}: {without:.2} without, {with:.2} with samples, {added:.2} over time");
        for (name, picture) in [("truth", &truth), ("samples", &own), ("time", &last)] {
            kept(&format!("{name}-{stop}"), picture);
        }
        // What is behind the blurred posts no single picture knows.
        assert!(with < 0.45 * without && added < 0.45 * without);
    }
}
