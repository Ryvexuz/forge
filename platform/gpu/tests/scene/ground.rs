//! Height fields: their shape, their layers and changing them while they are shown.
use super::*;
use gpu::scene::{Backdrop, Ground, GroundLayer, GroundMix, Picture, Region};

fn hills(columns: u32, rows: u32, spacing: f32) -> Vec<f32> {
    let height = |i: u32| {
        let x = (i % columns) as f32 * spacing;
        let z = (i / columns) as f32 * spacing;
        2.5 * (x * 0.21).sin() * (z * 0.17).cos() + 0.4 * (x * 0.9 + z * 0.6).sin()
    };
    (0..columns * rows).map(height).collect()
}

fn ground<'a>(columns: u32, rows: u32, spacing: f32, heights: &'a [f32]) -> Ground<'a> {
    Ground {
        center: [0.0; 3],
        size: [(columns - 1) as f32 * spacing, (rows - 1) as f32 * spacing],
        columns,
        rows,
        heights,
        layers: &[],
        mix: None,
    }
}

fn flat(tint: Vec3) -> GroundLayer<'static> {
    GroundLayer {
        tint,
        roughness: 1.0,
        ..GroundLayer::default()
    }
}

/// Mean and largest difference between two images, in steps of 255.
fn gap(a: &CapturedImage, b: &CapturedImage) -> (f64, u8) {
    let each = a.rgba.iter().zip(&b.rgba).map(|(a, b)| a.abs_diff(*b));
    let sum: f64 = each.clone().map(f64::from).sum();
    (sum / a.rgba.len() as f64, each.max().unwrap_or(0))
}

#[test]
fn ground_looks_like_the_same_shape_as_a_mesh() {
    let _gpu = serial();
    let (side, spacing) = (65, 0.5);
    let heights = hills(side, side, spacing);
    let at = |x: u32, z: u32| heights[(z.min(side - 1) * side + x.min(side - 1)) as usize];
    let vertices = (0..side * side).map(|i| {
        let (x, z) = (i % side, i / side);
        let (left, up) = (x.saturating_sub(1), z.saturating_sub(1));
        let (right, down) = ((x + 1).min(side - 1), (z + 1).min(side - 1));
        let dx = (at(right, z) - at(left, z)) / ((right - left) as f32 * spacing);
        let dz = (at(x, down) - at(x, up)) / ((down - up) as f32 * spacing);
        let half = (side - 1) as f32 * spacing * 0.5;
        Vertex::new(
            [
                x as f32 * spacing - half,
                at(x, z),
                z as f32 * spacing - half,
            ],
            unit([-dx, 1.0, -dz]),
        )
    });
    let cells = (0..side - 1).flat_map(|z| (0..side - 1).map(move |x| z * side + x));
    let mesh = Mesh {
        vertices: vertices.collect(),
        indices: cells
            .flat_map(|a| {
                let (b, c, d) = (a + 1, a + side, a + side + 1);
                [a, c, d, a, d, b]
            })
            .collect(),
    };
    let mut env = sunny(unit([0.7, 0.5, 0.2]), 3.0);
    env.sky.ambient = 1.0;
    let camera = Camera::look_at([9.0, 5.0, 11.0], [0.0, 0.0, 0.0], 0.9);
    let mut scene = capture(&World {
        meshes: vec![mesh],
        materials: vec![grey(0.5, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    });
    let expected = scene.capture(&Frame::new(camera, env), 320, 240).unwrap();

    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&ground(side, side, spacing, &heights))
        .unwrap();
    let mut frame = Frame::new(camera, env);
    let ids = [id];
    frame.grounds = &ids;
    let seen = scene.capture(&frame, 320, 240).unwrap();
    let (mean, _) = gap(&seen, &expected);
    // A mesh takes its normals from its corners and ground takes them from between its points.
    assert!(mean < 0.6, "{mean}");
    scene.renderer_mut().remove_ground(id);
    assert!(matches!(
        scene.capture(&frame, 32, 32),
        Err(GpuError::InvalidInput(_))
    ));
    let mut empty = Frame::new(camera, env);
    empty.grounds = &[];
    let empty = scene.capture(&empty, 320, 240).unwrap();
    assert!(gap(&empty, &expected).0 > 10.0);
}

#[test]
fn large_ground_has_no_holes_and_stays_cheap() {
    let _gpu = serial();
    let (side, spacing) = (2049, 0.5);
    let heights = hills(side, side, spacing);
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&ground(side, side, spacing, &heights))
        .unwrap();
    let ids = [id];
    let mut most = 0;
    for step in 0..6 {
        let t = step as f32;
        // Low over the hills, looking down enough to keep the horizon out of the picture.
        let eye = [t * 31.7 - 90.0, 8.0 + 9.0 * t, 60.0 - t * 17.3];
        let to = [eye[0] + 20.0 * t.cos(), 0.0, eye[2] + 20.0 * t.sin()];
        let mut frame = Frame::new(Camera::look_at(eye, to, 0.5), sunny([0.3, 0.8, 0.2], 3.0));
        frame.environment.sky.ambient = 1.0;
        frame.backdrop = Backdrop::Clear;
        frame.grounds = &ids;
        let image = scene.capture(&frame, 480, 360).unwrap();
        let holes = image.rgba.iter().skip(3).step_by(4).filter(|a| **a < 255);
        assert_eq!(holes.count(), 0, "{step}");
        most = most.max(scene.renderer().stats().triangles);
    }
    // All of it would be 8.4 million.
    assert!((20_000..500_000).contains(&most), "{most}");
}

#[test]
fn a_brush_leaves_the_same_picture_as_new_ground() {
    let _gpu = serial();
    let (side, spacing) = (257, 0.5);
    let before = hills(side, side, spacing);
    let layers = [flat([0.7, 0.2, 0.1]), flat([0.1, 0.6, 0.2])];
    let half: Vec<u8> = (0..33 * 33)
        .flat_map(|i| if i % 33 < 16 { [255, 0] } else { [0, 255] })
        .collect();
    let mix = |shares| {
        Some(GroundMix {
            columns: 33,
            rows: 33,
            shares,
        })
    };
    let region = Region {
        column: 100,
        row: 90,
        columns: 50,
        rows: 60,
    };
    let raised: Vec<f32> = (0..50 * 60)
        .map(|i| {
            let (x, z) = ((i % 50) as f32 - 24.5, (i / 50) as f32 - 29.5);
            6.0 * (-(x * x + z * z) / 150.0).exp()
        })
        .collect();
    let mut after = before.clone();
    for (i, h) in raised.iter().enumerate() {
        after[(90 + i / 50) * 257 + 100 + i % 50] = *h;
    }
    let mut painted = half.clone();
    for row in 10..20 {
        for column in 4..12 {
            let at = (row * 33 + column) * 2;
            painted[at..at + 2].copy_from_slice(&[55, 200]);
        }
    }
    let brush: Vec<u8> = [55, 200].repeat(80);

    let mut env = sunny(unit([0.8, 0.5, 0.2]), 3.0);
    env.sky.ambient = 1.0;
    // The hill stands beyond the second shadow map, so its shadow has to come from the kept one.
    env.sun.shadow_distance = 120.0;
    let camera = Camera::look_at([40.0, 30.0, 45.0], [-4.0, 0.0, -4.0], 0.9);
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            layers: &layers,
            mix: mix(&half),
            ..ground(side, side, spacing, &before)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(camera, env);
    frame.grounds = &ids;
    let old = scene.capture(&frame, 320, 240).unwrap();
    let renderer = scene.renderer_mut();
    renderer.set_heights(id, region, &raised).unwrap();
    let tiles = Region {
        column: 4,
        row: 10,
        columns: 8,
        rows: 10,
    };
    renderer.set_ground_mix(id, tiles, &brush).unwrap();
    let changed = scene.capture(&frame, 320, 240).unwrap();
    assert!(gap(&old, &changed).0 > 1.0);

    let renderer = scene.renderer_mut();
    let outside = Region {
        column: 210,
        ..region
    };
    for bad in [
        renderer.set_heights(id, outside, &raised),
        renderer.set_heights(id, region, &raised[1..]),
        renderer.set_heights(id, region, &[f32::NAN; 3000]),
        renderer.set_ground_mix(id, tiles, &brush[2..]),
    ] {
        assert!(matches!(bad, Err(GpuError::InvalidInput(_))));
    }
    renderer
        .replace_ground(
            id,
            &Ground {
                layers: &layers,
                mix: mix(&painted),
                ..ground(side, side, spacing, &after)
            },
        )
        .unwrap();
    let fresh = scene.capture(&frame, 320, 240).unwrap();
    assert_eq!(gap(&changed, &fresh), (0.0, 0));
}

#[test]
fn layers_lie_where_the_mix_puts_them() {
    let _gpu = serial();
    // Five layers, so that both textures of shares count. From -X to +X: only the fifth, halfway
    // from the fifth to the first, only the first.
    let layers = [
        flat([0.8, 0.0, 0.0]),
        flat([0.0; 3]),
        flat([0.0; 3]),
        flat([0.0; 3]),
        flat([0.0, 0.0, 0.8]),
    ];
    let row = [
        [0, 0, 0, 0, 255],
        [0, 0, 0, 0, 255],
        [255, 0, 0, 0, 0],
        [255, 0, 0, 0, 0],
    ];
    let shares = row.concat().repeat(4);
    let heights = [0.0; 25];
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            layers: &layers,
            mix: Some(GroundMix {
                columns: 4,
                rows: 4,
                shares: &shares,
            }),
            ..ground(5, 5, 3.0, &heights)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(overhead(0.0, 0.0, 12.0), uniform(1.0));
    frame.grounds = &ids;
    let image = scene.capture(&frame, 240, 240).unwrap();
    let column = |x: u32| mean(&image, x..x + 4, 100..140);
    let near = |a: [f32; 3], b: Vec3| {
        // Besides its colour a surface this rough reflects a little less than two percent.
        let b = shown(b.map(|v| v * 0.982 + 0.018));
        assert!((0..3).all(|k| (a[k] - b[k]).abs() < 5.0), "{a:?} {b:?}");
    };
    near(column(10), [0.0, 0.0, 0.8]);
    near(column(118), [0.4, 0.0, 0.4]);
    near(column(226), [0.8, 0.0, 0.0]);
}

#[test]
fn pictures_do_not_stretch_on_cliffs() {
    let _gpu = serial();
    // Checks half a metre wide on a slope of 80 degrees.
    let checks: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            let v = if (i % 64 / 32) ^ (i / 64 / 32) == 0 {
                40
            } else {
                220
            };
            [v, v, v, 255]
        })
        .collect();
    let picture = Picture {
        width: 64,
        height: 64,
        rgba: checks,
    };
    let layers = [GroundLayer {
        color: Some(&picture),
        tile: 1.0,
        ..GroundLayer::default()
    }];
    let heights: Vec<f32> = (0..33 * 33)
        .map(|i| (i / 33) as f32 * -0.5 * 5.67)
        .collect();
    let mut scene = capture(&World::default());
    let id = scene
        .renderer_mut()
        .add_ground(&Ground {
            center: [0.0, 45.36, 0.0],
            layers: &layers,
            ..ground(33, 33, 0.5, &heights)
        })
        .unwrap();
    let ids = [id];
    let mut frame = Frame::new(
        Camera::look_at([0.0, 0.0, 6.0], [0.0; 3], 0.6),
        uniform(1.0),
    );
    frame.grounds = &ids;
    let image = scene.capture(&frame, 256, 256).unwrap();
    let bright = |x: u32, y: u32| image.pixel(x, y)[1] > 150;
    let across: usize = (0..256)
        .map(|y| {
            (1..256)
                .filter(|&x| bright(x, y) != bright(x - 1, y))
                .count()
        })
        .sum();
    let down: usize = (0..256)
        .map(|x| {
            (1..256)
                .filter(|&y| bright(x, y) != bright(x, y - 1))
                .count()
        })
        .sum();
    let ratio = across as f32 / down as f32;
    assert!(
        across > 1000 && (0.7..1.5).contains(&ratio),
        "{across} {down}"
    );
}
