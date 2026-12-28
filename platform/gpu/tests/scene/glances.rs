//! Rays of their own for what really smooth surfaces mirror.
use super::bounce::bouncing;
use super::models::{File, at, ball, factors, front, shot};
use super::*;
use gpu::scene::{ModelId, Placed, Rows};

/// A square between -1 and 1 that faces along z.
fn board() -> Mesh {
    let corner = |x: f32, y: f32| {
        let mut vertex = Vertex::new([x, y, 0.0], [0.0, 0.0, 1.0]);
        vertex.uv = [0.5 + 0.5 * x, 0.5 - 0.5 * y];
        vertex
    };
    Mesh {
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
    }
}

/// Squares in many colours.
fn painted() -> File {
    let paint = r#"{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0,"roughnessFactor":1}}"#;
    let mut file = File::new(&board(), paint);
    let texels: Vec<[u8; 4]> = (0..64_u32)
        .map(|i| {
            let part = |k: u32| 40 + ((i * 97 + 31 * k * (i % 5 + 1)) % 200) as u8;
            [part(0), part(1), part(2), 255]
        })
        .collect();
    file.image(8, &texels, 9728);
    file
}

/// The same place in a mirror at z = 0.
fn mirrored(rows: Rows) -> Rows {
    let [x, y, z] = rows;
    [x, y, z.map(|v| -v)]
}

fn scaled(size: f32, [x, y, z]: Vec3) -> Rows {
    [
        [size, 0.0, 0.0, x],
        [0.0, size, 0.0, y],
        [0.0, 0.0, size, z],
    ]
}

/// How far two pictures are apart where the pane is, as a share of the second.
fn apart(a: &CapturedImage, b: &CapturedImage) -> f32 {
    let (mut off, mut all) = (0.0, 0.0);
    for (a, b) in a.rgba.chunks(4).zip(b.rgba.chunks(4)) {
        for k in 0..3 {
            off += f32::from(a[k].abs_diff(b[k]));
            all += f32::from(b[k]);
        }
    }
    off / all
}

#[test]
fn a_smooth_pane_shows_what_is_behind_the_eye_with_its_picture() {
    let _gpu = serial();
    let mirror = File::new(&board(), &factors([1.0; 3], 1.0, 0.0)).read();
    let [wall, ball] = [
        painted().read(),
        File::new(&ball(24), &factors([0.6, 0.1, 0.05], 0.0, 1.0)).read(),
    ];
    let around = |z: f32| {
        let mut env = uniform(0.4);
        env.sun = sunny(unit([0.3, 0.8, z]), 1.0).sun;
        Environment {
            mirrors: 1.0,
            ..bouncing(env)
        }
    };
    // What the eye does not see, once behind it and once where the mirror would show it.
    let turned: Rows = [
        [5.0, 0.0, 0.0, 0.0],
        [0.0, 5.0, 0.0, 0.0],
        [0.0, 0.0, -5.0, 8.0],
    ];
    let things = |scene: &mut SceneCapture| {
        [(&wall, turned), (&ball, at([0.8, -0.3, 6.0]))].map(|(model, rows)| {
            let id = scene.renderer_mut().add_model(model).unwrap();
            (id, rows)
        })
    };
    let look = |scene: &mut SceneCapture, env: &Environment, all: &[(ModelId, Rows)]| {
        let placed: Vec<Placed> = all
            .iter()
            .map(|(id, rows)| Placed::new(*id, *rows))
            .collect();
        for _ in 0..60 {
            shot(scene, front(4.0), env, &placed);
        }
        shot(scene, front(4.0), env, &placed)
    };
    let mut scene = capture(&World::default());
    let behind = things(&mut scene);
    let there = behind.map(|(id, rows)| (id, mirrored(rows)));
    let want = look(&mut scene, &around(0.6), &there);
    let pane = scene.renderer_mut().add_model(&mirror).unwrap();
    let all = [(pane, scaled(3.0, [0.0; 3])), behind[0], behind[1]];
    let got = look(&mut scene, &around(-0.6), &all);
    // The card's own units, if it has any, find the same as shaders do.
    scene.renderer_mut().set_quality(Quality {
        ray_units: false,
        ..Quality::HIGH
    });
    let slow = look(&mut scene, &around(-0.6), &all);
    scene.renderer_mut().set_quality(Quality {
        glances: false,
        ..Quality::HIGH
    });
    let without = look(&mut scene, &around(-0.6), &all);
    if let Ok(to) = std::env::var("GLANCES_TO") {
        let all = [
            ("want", &want),
            ("got", &got),
            ("slow", &slow),
            ("without", &without),
        ];
        for (name, image) in all {
            let png = mediaio::png::export_rgba_png_bytes(128, 128, &image.rgba).unwrap();
            std::fs::write(format!("{to}/{name}.png"), png).unwrap();
        }
    }
    let [with, without] = [&got, &without].map(|image| apart(image, &want));
    let units = apart(&got, &slow);
    println!("{units:.4} of the light depends on what follows the rays");
    assert!(units < 0.004, "{units}");
    println!("{with:.3} of the light is off with rays of its own, and {without:.3} without");
    assert!(with < 0.08 && with < 0.4 * without, "{with} and {without}");
}
