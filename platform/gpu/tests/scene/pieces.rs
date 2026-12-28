//! Large models that are only as fine as each piece of them has to be.
use super::models::{File, HERE, at, factors};
use super::*;
use gpu::scene::{Dress, ModelId, Placed, Quality, Smoothing};
use materials::{MaterialFile, compile};

const SIZE: (u32, u32) = (640, 360);

/// A ball with bumps of several sizes.
pub(super) fn boulder(rings: u32) -> Mesh {
    let mut mesh = Mesh::default();
    let sides = 2 * rings;
    let place = |ring: f32, side: f32| {
        let (sin, cos) = (PI * ring / rings as f32).sin_cos();
        let (s, c) = (2.0 * PI * side / sides as f32).sin_cos();
        let way = [sin * s, cos, sin * c];
        let [x, y, z] = way;
        let bumps = 0.08 * (5.0 * x + 1.0).sin() * (4.0 * y).cos()
            + 0.02 * (19.0 * z).sin() * (17.0 * x + 13.0 * y).cos()
            + 0.003 * (71.0 * y).sin() * (67.0 * z + 59.0 * x).sin();
        way.map(|v| v * (1.0 + bumps))
    };
    for ring in 0..=rings {
        for side in 0..=sides {
            let [r, s] = [ring as f32, side as f32];
            // The seam has the same numbers on both sides.
            let p = place(r, if side == sides { 0.0 } else { s });
            let along = |a: Vec3, b: Vec3| -> Vec3 { std::array::from_fn(|k| b[k] - a[k]) };
            let (u, v): (Vec3, Vec3) = (
                along(place(r - 0.1, s), place(r + 0.1, s)),
                along(place(r, s - 0.1), place(r, s + 0.1)),
            );
            let n = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let n = if ring == 0 || ring == rings { p } else { n };
            mesh.vertices.push(Vertex {
                uv: [s / sides as f32, r / rings as f32],
                ..Vertex::new(p, unit(n))
            });
        }
    }
    for ring in 0..rings {
        for side in 0..sides {
            let a = ring * (sides + 1) + side;
            let b = a + sides + 1;
            mesh.indices.extend([a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    mesh
}

struct Shown {
    scene: SceneCapture,
    id: ModelId,
}

impl Shown {
    fn new() -> Self {
        Self::of(&boulder(200))
    }

    fn of(mesh: &Mesh) -> Self {
        let mut scene = capture(&World {
            meshes: vec![plane(8.0)],
            materials: vec![grey(0.5, 0.9)],
            instances: vec![Instance::at(0, 0, [0.0, -1.0, 0.0])],
            ..World::default()
        });
        let model = File::new(mesh, &factors([0.6; 3], 0.0, 0.8)).read();
        let id = scene.renderer_mut().add_model(&model).unwrap();
        Self { scene, id }
    }

    /// The picture and how many triangles are in it.
    fn draw(&mut self, eye: Vec3, models: u32, placed: &[Placed]) -> (CapturedImage, u64) {
        self.scene.renderer_mut().set_quality(Quality {
            models,
            ..Quality::HIGH
        });
        let camera = Camera::look_at(eye, [0.0; 3], 0.9);
        let frame = Frame {
            models: placed,
            ..Frame::new(camera, sunny(unit([0.7, 0.6, 0.5]), 3.0))
        };
        // How many there are is known when the first is done.
        let mut draw = || (self.scene.capture(&frame, SIZE.0, SIZE.1)).expect("capture");
        draw();
        let image = draw();
        (image, self.scene.renderer().stats().triangles)
    }
}

/// How far two pictures are apart on the whole, and what part of the pixels by more than a few steps.
fn apart(a: &CapturedImage, b: &CapturedImage) -> (f32, f32) {
    let both = (a.rgba.as_chunks::<4>().0.iter()).zip(b.rgba.as_chunks::<4>().0);
    let (mut sum, mut many) = (0, 0);
    for (a, b) in both {
        let off = (0..3).map(|k| a[k].abs_diff(b[k])).max().unwrap_or(0);
        sum += u32::from(off);
        many += u32::from(off > 12);
    }
    let count = (a.rgba.len() / 4) as f32;
    (sum as f32 / count, many as f32 / count)
}

#[test]
fn a_large_model_is_fine_only_where_it_is_near() {
    let _gpu = serial();
    let mut shown = Shown::new();
    // With two for the ground.
    let whole = 4 * 200 * 200;
    let one = [Placed::new(shown.id, HERE)];
    for (away, part) in [(3.5, 6), (1.8, 3), (1.12, 5)] {
        let eye = [0.55, 0.45, 0.7];
        let length = dot(eye, eye).sqrt();
        let eye = eye.map(|v| v * away / length);
        let (all, most) = shown.draw(eye, 0, &one);
        let (less, few) = shown.draw(eye, 100, &one);
        let (mean, many) = apart(&all, &less);
        println!("{away}: {few} of {most} triangles, {mean} apart, {many} by a lot");
        assert_eq!(most, whole + 2);
        assert!(few * part < most, "{few} at {away}");
        assert!(mean < 0.8 && many < 0.012, "{mean} {many} at {away}");
    }
}

#[test]
fn copies_of_a_large_model_each_have_their_own_pieces() {
    let _gpu = serial();
    let mut shown = Shown::new();
    let id = shown.id;
    // One of them is mirrored and drawn out, one is far away, and one is behind the eye.
    let mut long = at([-1.6, 0.3, 0.0]);
    (long[0][0], long[1][1]) = (-0.6, 1.3);
    let all = [
        Placed::new(id, long),
        Placed::new(id, at([1.4, 0.0, 0.3])),
        Placed::new(id, at([1.0, 1.0, -30.0])),
        Placed::new(id, at([0.0, 0.0, 6.0])),
    ];
    let eye = [0.2, 0.9, 3.0];
    let (fine, most) = shown.draw(eye, 0, &all);
    let (less, few) = shown.draw(eye, 100, &all);
    let (mean, many) = apart(&fine, &less);
    println!("{few} of {most} triangles, {mean} apart, {many} by a lot");
    // The low sun shows every bump of the one on the right.
    assert!(few * 5 < most && mean < 2.8 && many < 0.06);
}

#[test]
fn a_large_model_has_its_pieces_in_a_material_of_nodes() {
    let _gpu = serial();
    let mut shown = Shown::new();
    // The same as its own, and one that lifts every point.
    let [same, lifted] = ["", r#", "offset": [0, 0.05, 0]"#].map(|more| {
        let set = format!(r#""color": [0.6, 0.6, 0.6], "roughness": 0.8{more}"#);
        let text = format!(
            r#"{{ "format": "material", "version": 1, "output": {{ "set": {{ {set} }} }} }}"#
        );
        let Ok(MaterialFile::Nodes(def)) = MaterialFile::from_json(&text) else {
            panic!("{text}");
        };
        let compiled = compile(&def, false).unwrap();
        shown.scene.renderer_mut().add_graph(compiled.into(), &[])
    });
    let place = |dresses| Placed {
        dresses,
        ..Placed::new(shown.id, HERE)
    };
    let dress = |graph| {
        [Dress {
            material: None,
            graph,
            values: &[],
        }]
    };
    let (same, lifted) = (dress(same), dress(lifted));
    let (own, same, lifted) = ([place(&[])], [place(&same)], [place(&lifted)]);
    let eye = [0.55, 0.45, 0.7].map(|v| v * 1.5);
    let (all, most) = shown.draw(eye, 0, &own);
    let (file, few) = shown.draw(eye, 100, &own);
    let (nodes, as_few) = shown.draw(eye, 100, &same);
    assert_eq!(few, as_few);
    assert!(few * 3 < most, "{few} of {most}");
    let (mean, many) = apart(&file, &nodes);
    assert!(mean < 0.1 && many < 1e-3, "{mean} {many}");
    // Nodes that move points count on having all of them.
    let (moved, count) = shown.draw(eye, 100, &lifted);
    assert_eq!(count, most);
    assert!(apart(&all, &moved).0 > 1.0);
}

#[test]
fn more_than_there_is_room_for_becomes_coarser() {
    let _gpu = serial();
    let mut shown = Shown::new();
    // The eye is close to all of them, for their size.
    let place = |i: u32| {
        let mut place = HERE.map(|row| row.map(|v| v * 3.0));
        place[0][3] = (i % 6) as f32 * 0.9 - 2.2;
        place[1][3] = (i / 6) as f32 * 0.7 - 1.0;
        place
    };
    let all: Vec<_> = (0..30).map(|i| Placed::new(shown.id, place(i))).collect();
    let eye = [0.4, 0.9, 4.2];
    let (fine, most) = shown.draw(eye, 0, &all);
    // As good as nothing may stray, so all would have nearly all of their triangles, and for the
    // shadows again.
    let (less, few) = shown.draw(eye, 1, &all);
    let (mean, many) = apart(&fine, &less);
    println!("{few} of {most} triangles, {mean} apart, {many} by a lot");
    assert!(
        few > 500_000 && few < 4 << 20 && few * 3 < most * 2,
        "{few}"
    );
    assert!(mean < 0.8 && many < 0.012, "{mean} {many}");
}

#[test]
#[ignore = "measures"]
fn time_of_large_models() {
    let _gpu = serial();
    let start = std::time::Instant::now();
    let mesh = boulder(700);
    println!("made in {} ms", start.elapsed().as_millis());
    let mut shown = Shown::of(&mesh);
    println!("there after {} ms", start.elapsed().as_millis());
    let one = [Placed::new(shown.id, HERE)];
    let many: Vec<Placed> = (0..25)
        .map(|i| at([(i % 5) as f32 * 2.3 - 4.6, 0.0, (i / 5) as f32 * -2.3]))
        .map(|place| Placed::new(shown.id, place))
        .collect();
    let cliff = |x: f32, z: f32| {
        let mut place = HERE.map(|row| row.map(|v| v * 20.0));
        (place[0][3], place[2][3]) = (x, z);
        Placed::new(shown.id, place)
    };
    let cliffs = [cliff(-21.0, -6.0), cliff(22.0, -9.0), cliff(2.0, -36.0)];
    let views = [
        ("between cliffs", [0.0, 1.0, 3.0], &cliffs[..]),
        ("filling the picture", [0.9, 0.7, 1.6], &one[..]),
        ("right before the eye", [0.45, 0.4, 0.95], &one[..]),
        ("25 of them", [0.3, 1.2, 3.0], &many[..]),
    ];
    for (name, eye, placed) in views {
        for models in [0, 100, 50] {
            shown.scene.renderer_mut().set_quality(Quality {
                models,
                ..Quality::HIGH
            });
            let camera = Camera::look_at(eye, [0.0; 3], 0.9);
            let frame = Frame {
                models: placed,
                ..Frame::new(camera, sunny(unit([0.7, 0.6, 0.5]), 3.0))
            };
            let mut times = Vec::new();
            for _ in 0..16 {
                (shown.scene.capture(&frame, 1920, 1080)).expect("capture");
                times.extend(shown.scene.renderer_mut().take_gpu_times());
            }
            times.sort_by(|a, b| a.total_ms.total_cmp(&b.total_ms));
            let t = times[times.len() / 2];
            println!(
                "{name}, {models}: {} triangles, pieces {:.2}, shadows {:.2}, depth {:.2}, scene {:.2}, all {:.2} ms",
                shown.scene.renderer().stats().triangles,
                t.part_ms[3],
                t.shadow_ms,
                t.depth_ms,
                t.scene_ms,
                t.total_ms
            );
        }
    }
}

#[test]
fn a_large_model_that_moves_is_followed_when_pictures_add_up() {
    let _gpu = serial();
    let mut shown = Shown::new();
    let renderer = shown.scene.renderer_mut();
    renderer.set_stills(false);
    let mut last = |smoothing, key: u64| {
        shown.scene.renderer_mut().set_quality(Quality {
            smoothing,
            ..Quality::HIGH
        });
        let all = (0..24).map(|i| {
            let time = i as f32 / 60.0;
            // Two metres a second to the side.
            let models = [Placed {
                key,
                ..Placed::new(shown.id, at([2.0 * time - 0.8, 0.0, 0.0]))
            }];
            let camera = Camera::look_at([0.0, 0.4, 3.0], [0.0; 3], 0.9);
            let frame = Frame {
                time,
                cut: i == 0,
                models: &models,
                ..Frame::new(camera, sunny(unit([0.7, 0.6, 0.5]), 3.0))
            };
            (shown.scene.capture(&frame, SIZE.0, SIZE.1)).expect("capture")
        });
        all.last().expect("some pictures")
    };
    let right = last(Smoothing::Samples, 0);
    let (known, _) = apart(&last(Smoothing::Temporal, 7), &right);
    let (unknown, _) = apart(&last(Smoothing::Temporal, 0), &right);
    println!("{known} when it is followed, {unknown} when not");
    assert!(known < 0.8 * unknown, "{known} {unknown}");
}
