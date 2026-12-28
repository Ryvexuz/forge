//! What rough surfaces mirror is sharp where it touches them, and softer the further away it is.
use super::bounce::bouncing;
use super::decals::{on_ground, white};
use super::graphs::{all as everywhere, def, wear};
use super::models::{File, at, factors};
use super::*;
use gpu::scene::{Decal, Dress, ModelId, Placed};
use materials::Value;

const SIDE: u32 = 192;

/// Light for each of the values that a grey pixel can have.
fn lights() -> Vec<f32> {
    let steps = 400;
    let known: Vec<(f32, f32)> = (0..=steps)
        .map(|i| i as f32 / steps as f32)
        .map(|light| (shown([light; 3])[1], light))
        .collect();
    let of = |value: f32| {
        let after = known.partition_point(|(shown, _)| *shown < value);
        let [low, high] = [after.max(1) - 1, after.clamp(1, steps)].map(|i| known[i]);
        let part = (value - low.0) / (high.0 - low.0).max(1e-3);
        low.1 + (high.1 - low.1) * part.clamp(0.0, 1.0)
    };
    (0..=255).map(|value| of(value as f32)).collect()
}

/// Ground of metal, six metres wide, whose normals all lean by `lean`.
fn floor(roughness: f32, lean: Vec3) -> File {
    let corner = |x: f32, z: f32| Vertex::new([x, 0.0, z], lean);
    let mesh = Mesh {
        vertices: vec![
            corner(-3.0, 3.0),
            corner(3.0, 3.0),
            corner(3.0, -3.0),
            corner(-3.0, -3.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
    };
    File::new(&mesh, &factors([1.0; 3], 1.0, roughness))
}

/// Which way small mirrors face that make up a surface as rough as this, as many for each as there are of them.
fn facets(roughness: f32, count: u32) -> Vec<Vec3> {
    let alpha = roughness * roughness;
    (0..count)
        .map(|i| {
            let part = (i as f32 + 0.5) / count as f32;
            let turn = 2.0 * PI * i.reverse_bits() as f32 / 4_294_967_296.0;
            let slope = alpha * (part / (1.0 - part)).sqrt();
            unit([slope * turn.cos(), 1.0, slope * turn.sin()])
        })
        .collect()
}

struct Room {
    scene: SceneCapture,
    things: Vec<(ModelId, Vec3)>,
    camera: Camera,
    environment: Environment,
}

impl Room {
    /// Posts and a board that stand on the floor, and lamps under a ceiling that is not in the picture.
    fn new(world: &World) -> Self {
        let mut scene = capture(world);
        let mut add = |half: Vec3, light: f32| {
            let file = File::new(&Mesh::cuboid(half), &factors([light; 3], 0.0, 1.0)).read();
            scene.renderer_mut().add_model(&file).unwrap()
        };
        let post = add([0.08, 0.5, 0.08], 0.9);
        let board = add([0.5, 0.7, 0.04], 0.75);
        let wall = add([3.0, 2.5, 0.05], 0.05);
        let beam = add([0.15, 0.05, 3.0], 0.9);
        let ceiling = add([3.0, 0.05, 3.0], 0.05);
        let mut things = vec![
            (post, [-0.7, 0.5, 0.6]),
            (post, [0.1, 0.5, 0.0]),
            (board, [0.9, 0.7, -0.8]),
            (wall, [0.0, 2.5, -3.0]),
            (ceiling, [0.0, 3.2, 0.0]),
        ];
        things.extend((-3..=3).map(|i| (beam, [i as f32 * 0.8, 2.9, 0.0])));
        let forward = unit([0.0, -0.75, -1.0]);
        Self {
            scene,
            things,
            camera: Camera {
                eye: [0.0, 1.7, 2.6],
                forward,
                up: [0.0, 1.0, 0.0],
                fov_y: 1.0,
                near: 0.05,
                parallel: None,
            },
            environment: Environment {
                mirrors: 1.0,
                ..bouncing(uniform(0.5))
            },
        }
    }

    fn look(&mut self, floor: &File, frames: u32) -> CapturedImage {
        self.look_at(Some(floor), &[], &[], frames)
    }

    /// Without a floor if the world has one already.
    fn look_at(
        &mut self,
        floor: Option<&File>,
        dresses: &[Dress],
        decals: &[Decal],
        frames: u32,
    ) -> CapturedImage {
        let floor = floor.map(|file| {
            let read = file.read();
            self.scene.renderer_mut().add_model(&read).unwrap()
        });
        let mut placed: Vec<Placed> = self
            .things
            .iter()
            .map(|(id, place)| Placed::new(*id, at(*place)))
            .collect();
        placed.extend(floor.map(|id| Placed {
            dresses,
            ..Placed::new(id, at([0.0; 3]))
        }));
        let frame = Frame {
            models: &placed,
            decals,
            ..Frame::new(self.camera, self.environment)
        };
        for _ in 1..frames {
            self.scene.capture(&frame, SIDE, SIDE).unwrap();
        }
        let image = self.scene.capture(&frame, SIDE, SIDE).unwrap();
        if let Some(id) = floor {
            self.scene.renderer_mut().remove_model(id);
        }
        image
    }

    /// The way from a pixel to the eye, if the floor is there.
    fn toward_eye(&self, x: u32, y: u32) -> Option<Vec3> {
        let forward = self.camera.forward;
        let tan = (0.5 * self.camera.fov_y).tan();
        let to = |i: u32| ((i as f32 + 0.5) / SIDE as f32 * 2.0 - 1.0) * tan;
        // The eye looks along -z and down.
        let up = [0.0, -forward[2], forward[1]];
        let way: Vec3 =
            std::array::from_fn(|k| forward[k] - up[k] * to(y) + if k == 0 { to(x) } else { 0.0 });
        let far = self.camera.eye[1] / -way[1];
        let at = [
            self.camera.eye[0] + way[0] * far,
            self.camera.eye[2] + way[2] * far,
        ];
        (way[1] < 0.0 && at.iter().all(|v| v.abs() < 2.8)).then(|| unit(way.map(|v| -v)))
    }
}

/// A rough surface is made of small mirrors, so what it shows is the mean of what they show.
#[test]
fn what_a_rough_floor_mirrors_gets_softer_with_distance() {
    let _gpu = serial();
    let light = lights();
    let up = [0.0, 1.0, 0.0];
    let mut room = Room::new(&World::default());
    room.look(&floor(0.2, up), 60);
    let mut all = Vec::new();
    for roughness in [0.1_f32, 0.2, 0.3] {
        let got = room.look(&floor(roughness, up), 12);
        let mut sum = vec![[0.0_f32; 2]; (SIDE * SIDE) as usize];
        let alpha2 = roughness.powi(4);
        let shaded = |cosine: f32| {
            let c2 = cosine * cosine;
            0.5 * ((1.0 + alpha2 * (1.0 - c2) / c2).sqrt() - 1.0)
        };
        for facet in facets(roughness, 96) {
            let image = room.look(&floor(0.0, facet), 4);
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let Some(view) = room.toward_eye(x, y) else {
                        continue;
                    };
                    let along = dot(view, facet);
                    let out = 2.0 * along * facet[1] - view[1];
                    if along <= 0.0 || out <= 0.0 {
                        continue;
                    }
                    let seen = 1.0 / (1.0 + shaded(view[1]) + shaded(out));
                    let share = seen * along / (view[1] * facet[1]);
                    let into = &mut sum[(y * SIDE + x) as usize];
                    into[0] += share * light[usize::from(image.pixel(x, y)[1])];
                    into[1] += share;
                }
            }
        }
        let (mut off, mut whole) = (0.0, 0.0);
        let mut want = vec![0_u8; sum.len() * 4];
        let mut have = want.clone();
        for (i, [seen, share]) in sum.iter().enumerate() {
            if *share == 0.0 {
                continue;
            }
            let truth = seen / share;
            let value = light[usize::from(got.pixel(i as u32 % SIDE, i as u32 / SIDE)[1])];
            // What a renderer leaves out of a white metal is another matter.
            off += (value - truth).abs();
            whole += truth;
            let grey = |v: f32| (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
            want[4 * i..4 * i + 4].copy_from_slice(&[grey(truth), grey(truth), grey(truth), 255]);
            have[4 * i..4 * i + 4].copy_from_slice(&[grey(value), grey(value), grey(value), 255]);
        }
        println!(
            "a roughness of {roughness}: {:.3} of the light is off",
            off / whole
        );
        all.push(off / whole);
        if let Ok(to) = std::env::var("MIRRORS_TO") {
            for (name, rgba) in [("want", &want), ("have", &have)] {
                let png = mediaio::png::export_rgba_png_bytes(SIDE, SIDE, rgba).unwrap();
                std::fs::write(format!("{to}/{name}-{roughness}.png"), png).unwrap();
            }
        }
    }
    assert!(all.iter().all(|off| *off < 0.06), "{all:?}");
}

/// Puddles and the like are smooth on ground that is not, and mirror as much as if it were. So do materials of nodes.
#[test]
fn smooth_decals_and_nodes_mirror_like_a_smooth_floor() {
    let _gpu = serial();
    let up = [0.0, 1.0, 0.0];
    let light = lights();
    let dull = |mesh| World {
        meshes: vec![mesh],
        materials: vec![grey(0.5, 0.9)],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    };
    let rough = File::new(&plane(3.0), &factors([0.5; 3], 0.0, 0.9));
    let mut all = Vec::new();
    for (name, world, floor) in [
        ("a decal on a model", World::default(), Some(&rough)),
        ("a decal on a mesh", dull(plane(3.0)), None),
        ("nodes", World::default(), Some(&rough)),
    ] {
        let mut wanted = Room::new(&World::default());
        let want = wanted.look(&self::floor(0.05, up), 60);
        let mut room = Room::new(&world);
        let metal = def(&[(
            "output",
            &[],
            &[
                ("color", Value::Numbers(vec![1.0; 3])),
                ("metallic", Value::Number(1.0)),
                ("roughness", Value::Number(0.05)),
            ],
        )]);
        let graph = wear(&mut room.scene, &metal);
        let dress = [everywhere(graph, &[])];
        let wet = Decal {
            metallic: 1.0,
            roughness: 0.05,
            ..Decal::new(
                white(&mut room.scene),
                on_ground([0.0; 3], [12.0, 0.4, 12.0]),
            )
        };
        let mut off = |glances: bool| {
            room.scene.renderer_mut().set_quality(Quality {
                glances,
                ..Quality::HIGH
            });
            let got = match name {
                "nodes" => room.look_at(floor, &dress, &[], 60),
                _ => room.look_at(floor, &[], &[wet], 60),
            };
            let (mut off, mut whole) = (0.0, 0.0);
            for (x, y) in (0..SIDE * SIDE).map(|i| (i % SIDE, i / SIDE)) {
                if room.toward_eye(x, y).is_some() {
                    let [got, want] =
                        [&got, &want].map(|image| light[usize::from(image.pixel(x, y)[1])]);
                    off += (got - want).abs();
                    whole += want;
                }
            }
            if let Ok(to) = std::env::var("MIRRORS_TO") {
                for (file, image) in [
                    (format!("wet-{name}-{glances}"), &got),
                    ("wet".into(), &want),
                ] {
                    let png = mediaio::png::export_rgba_png_bytes(SIDE, SIDE, &image.rgba).unwrap();
                    std::fs::write(format!("{to}/{file}.png"), png).unwrap();
                }
            }
            off / whole
        };
        let [with, without] = [true, false].map(&mut off);
        println!("{name}: {with:.3} of the light is off, and {without:.3} without rays");
        all.push((with, without));
    }
    assert!(
        (all.iter()).all(|(with, without)| *with < 0.03 && *with < 0.3 * without),
        "{all:?}"
    );
}
