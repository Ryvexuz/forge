//! Simpler versions of models where they are small in the picture.
use super::models::{File, HERE, at, ball, factors, furthest};
use super::*;
use gpu::scene::{Placed, Quality, SceneStats};

fn from(distance: f32) -> Camera {
    Camera {
        eye: [0.0, 0.0, distance],
        forward: [0.0, 0.0, -1.0],
        up: [0.0, 1.0, 0.0],
        fov_y: 0.5,
        near: 0.1,
        parallel: None,
    }
}

fn draw(
    scene: &mut SceneCapture,
    camera: Camera,
    quality: u32,
    models: &[Placed],
) -> (CapturedImage, SceneStats) {
    scene.renderer_mut().set_quality(Quality {
        models: quality,
        ..Quality::HIGH
    });
    let frame = Frame {
        models,
        ..Frame::new(camera, sunny(unit([0.4, 0.6, 1.0]), 3.0))
    };
    let image = scene.capture(&frame, 256, 256).expect("capture");
    (image, scene.renderer().stats())
}

#[test]
fn a_model_gets_simpler_where_nobody_sees_it() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let model = File::new(&ball(64), &factors([0.6; 3], 0.0, 0.8)).read();
    let loaded = scene.renderer().loader().load(&model).unwrap();
    let versions = loaded.versions();
    assert_eq!(versions[0], (0.0, 2 * 64 * 128));
    assert!(versions.len() >= 4, "{versions:?}");
    for pair in versions.windows(2) {
        assert!(pair[1].0 > pair[0].0 && pair[1].1 * 10 <= pair[0].1 * 7);
    }
    let id = scene.renderer_mut().add_model(&model).unwrap();
    let placed = [Placed::new(id, HERE)];
    let mut last = u64::MAX;
    for away in [3.0, 10.0, 40.0, 150.0] {
        let (all, whole) = draw(&mut scene, from(away), 0, &placed);
        let (less, simple) = draw(&mut scene, from(away), 100, &placed);
        assert!(simple.triangles < last && simple.triangles <= whole.triangles);
        last = simple.triangles;
        // Its edge may move by up to a pixel, half of one on the whole.
        let radius = 128.0 / (0.25_f32.tan() * (away * away - 1.0_f32).sqrt());
        let mut inside = (0.0, 0.0);
        let mut edge = 0.0;
        for (i, (a, b)) in (0..).zip(
            all.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(less.rgba.as_chunks::<4>().0),
        ) {
            let [x, y] = [i % 256, i / 256].map(|v| v as f32 - 127.5);
            let off: u32 = (0..3).map(|k| u32::from(a[k].abs_diff(b[k]))).sum();
            let from = x.hypot(y) - radius;
            if from < -2.0 {
                inside = (inside.0 + off as f32 / 3.0, inside.1 + 1.0);
            } else if from < 2.0 {
                edge += off as f32 / 3.0;
            } else {
                assert_eq!(off, 0, "{from} pixels off the edge at {away}");
            }
        }
        let (inside, edge) = (
            inside.0 / f32::max(inside.1, 1.0),
            edge / (2.0 * PI * radius),
        );
        println!("{away}: {inside} inside and {edge} for each pixel of the edge");
        // A pixel is a larger part of a small ball, and its light turns by as much.
        let most = 1.5 + 30.0 / radius;
        assert!(
            inside < most && edge < 0.5 * 200.0,
            "{inside} {edge} at {away}"
        );
    }
    // A large one is as fine as one nearby.
    let large = [Placed::new(id, HERE.map(|row| row.map(|v| v * 50.0)))];
    let (_, simple) = draw(&mut scene, from(500.0), 100, &large);
    let (_, near) = draw(&mut scene, from(10.0), 100, &placed);
    assert_eq!(simple.triangles, near.triangles);
    // Two at different distances each have their own.
    let two = [
        Placed::new(id, HERE),
        Placed::new(id, at([0.0, 5.0, -140.0])),
    ];
    let (_, both) = draw(&mut scene, from(10.0), 100, &two);
    assert!(both.triangles > near.triangles && both.triangles < near.triangles * 3 / 2);
}

/// A straight pipe along y from -1 to 1, with rings that only matter once it bends.
fn pipe() -> Mesh {
    let (rings, sides) = (33, 24);
    let mut mesh = Mesh::default();
    for ring in 0..rings {
        for side in 0..=sides {
            let (s, c) = (2.0 * PI * side as f32 / sides as f32).sin_cos();
            let y = 2.0 * ring as f32 / (rings - 1) as f32 - 1.0;
            let place = [0.2 * s, y, 0.2 * c];
            mesh.vertices.push(Vertex::new(place, [s, 0.0, c]));
        }
    }
    let row = sides + 1;
    for ring in 0..rings - 1 {
        for side in 0..sides {
            let a = ring * row + side;
            let b = a + row;
            mesh.indices.extend([a, a + 1, b, a + 1, b + 1, b]);
        }
    }
    mesh
}

#[test]
fn what_bends_keeps_the_rings_that_it_bends_at() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    let mesh = pipe();
    let paint = factors([0.6; 3], 0.0, 0.8);
    let straight = File::new(&mesh, &paint).read();
    let mut limb = File::new(&mesh, &paint);
    // The upper half hangs on the second joint, with a short way between.
    limb.skin((mesh.vertices.iter()).map(|v| (v.position[1] * 4.0 + 0.5).clamp(0.0, 1.0)));
    let limb = limb.read();
    let fewest = |model| {
        let loaded = scene.renderer().loader().load(model).unwrap();
        // As coarse as a hundredth of its length allows.
        let versions = loaded.versions().into_iter();
        let fine = versions.take_while(|(error, _)| *error < 0.02);
        fine.last().unwrap().1
    };
    assert!(fewest(&straight) * 3 / 2 < fewest(&limb));

    let id = scene.renderer_mut().add_model(&limb).unwrap();
    // The upper half leans over sideways, about the middle.
    let (s, c) = 1.2_f32.sin_cos();
    let lean = [[c, s, 0.0, 0.0], [-s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let joints = [HERE, lean];
    let placed = [Placed {
        joints: &joints,
        ..Placed::new(id, HERE)
    }];
    for away in [30.0, 60.0] {
        let (all, whole) = draw(&mut scene, from(away), 0, &placed);
        let (less, simple) = draw(&mut scene, from(away), 100, &placed);
        assert!(simple.triangles < whole.triangles, "at {away}");
        let far = furthest(&all, &less);
        let off: u32 = (all.rgba.iter().zip(&less.rgba))
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        let high = 256.0 / (0.25_f32.tan() * away);
        assert!(
            (off as f32) < high * 4.0 * 3.0 * 20.0,
            "{off} {far} at {away}"
        );
    }
}

/// Sheets all over in a ball, each a piece of its own that is seen from both sides.
fn leafy(count: u32, long: f32, wide: f32) -> Mesh {
    let mut mesh = Mesh::default();
    let luck = |i: u32, k: u32| {
        (((i * 4 + k) as f32 * 0.618_034 + (k * i % 97) as f32 * 0.37) % 1.0) * 2.0 - 1.0
    };
    for i in 0..count {
        let way = unit([luck(i, 0), luck(i, 1), luck(i, 2) + 0.01]);
        let middle = way.map(|v| v * (0.5 + 0.5 * luck(i, 3).abs()));
        let along = unit([way[1], -way[0], 0.3]);
        let side = [way[2], 0.2, -way[0]];
        let first = mesh.vertices.len() as u32;
        for (a, b) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let at = std::array::from_fn(|k| middle[k] + along[k] * a * long + side[k] * b * wide);
            mesh.vertices.push(Vertex::new(at, way));
        }
        mesh.indices
            .extend([0, 1, 2, 0, 2, 3, 2, 1, 0, 3, 2, 0].map(|k| first + k));
    }
    mesh
}

#[test]
fn leaves_do_not_vanish_one_by_one() {
    let _gpu = serial();
    let mut scene = capture(&World::default());
    // Leaves as pictures, and needles of which there are so many that the model is cut into pieces.
    for (count, long, wide) in [(400, 0.12, 0.08), (10_000, 0.05, 0.01)] {
        let model = File::new(
            &leafy(count, long, wide),
            &factors([0.2, 0.5, 0.1], 0.0, 0.8),
        )
        .read();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        let placed = [Placed::new(id, HERE)];
        for away in [6.0, 20.0, 60.0] {
            let mut cover = |quality| {
                scene.renderer_mut().set_quality(Quality {
                    models: quality,
                    ..Quality::HIGH
                });
                let frame = Frame {
                    models: &placed,
                    backdrop: gpu::scene::Backdrop::Clear,
                    ..Frame::new(from(away), sunny(unit([0.4, 0.6, 1.0]), 3.0))
                };
                let image = scene.capture(&frame, 256, 256).expect("capture");
                let pixels = image.rgba.as_chunks::<4>().0.iter();
                pixels.map(|p| f32::from(p[3]) / 255.0).sum::<f32>()
            };
            let [all, less] = [0, 100].map(&mut cover);
            println!("{count} leaves cover {less} of {all} pixels {away} m away");
            assert!(all > 1.0 && (0.75..1.1).contains(&(less / all)));
        }
    }
}
