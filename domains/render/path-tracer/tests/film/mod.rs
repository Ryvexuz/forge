//! What film pictures have to cope with, for judging how rays are traced: used by the tests and by
//! `examples/tracing.rs`. Models from outside Git are left out where they are not on the disk.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use foundation::rng::Rng;
use gpu::compute_rt::{GpuRtMaterial, MAT_EMISSIVE, RtCamera, RtEnvironment, RtInstance, RtScene};
use path_tracer::embree_rt::{CpuRtAccel, resolve_hit_triangle};
use path_tracer::hair::CompactHairSegment;
use scene::gltf::{GlbDocument, import_gltf_file};

pub type V = [f32; 3];

pub fn add(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] + b[i])
}
pub fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}
pub fn times(a: V, s: f32) -> V {
    a.map(|v| v * s)
}
pub fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn unit(a: V) -> V {
    times(a, 1.0 / dot(a, a).sqrt().max(1e-30))
}

/// A direction, all equally likely.
pub fn any_direction(rng: &mut Rng) -> V {
    let y = rng.range_f32(-1.0, 1.0);
    let turn = rng.range_f32(0.0, std::f32::consts::TAU);
    let r = (1.0 - y * y).max(0.0).sqrt();
    [r * turn.cos(), y, r * turn.sin()]
}

/// A scene with where to look from and what lights it.
pub struct Shot {
    pub name: &'static str,
    pub scene: RtScene,
    pub camera: RtCamera,
    pub env: RtEnvironment,
    /// Shadow rays go here, or to the sun.
    pub lamp: Option<V>,
}

pub fn paint(color: V, roughness: f32) -> GpuRtMaterial {
    GpuRtMaterial {
        base_color: color,
        roughness,
        metallic: 0.0,
        ..GpuRtMaterial::default()
    }
}

pub fn daylight() -> RtEnvironment {
    RtEnvironment {
        enabled: true,
        sun_enabled: true,
        ..RtEnvironment::default()
    }
}

/// Where models that are not in Git lie on this computer.
fn models() -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("FORGE_FILM_MODELS")
        .into_iter()
        .map(PathBuf::from)
        .collect();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        places.push(home.join(".local/share/broadsword-sdk/khronos-fidelity/Models"));
    }
    for up in Path::new(env!("CARGO_MANIFEST_DIR")).ancestors() {
        places.push(up.join("build"));
    }
    places
}

pub fn model(name: &str) -> Option<PathBuf> {
    models()
        .into_iter()
        .map(|at| at.join(name))
        .find(|at| at.is_file())
}

pub fn load(path: &Path) -> GlbDocument {
    let bytes = std::fs::read(path).expect("model");
    let folder = path.parent().expect("folder").to_owned();
    import_gltf_file(&bytes, |uri| {
        // Pictures are not needed to trace, and some are large.
        if uri.ends_with(".bin") {
            std::fs::read(folder.join(uri)).map_err(|e| e.to_string())
        } else {
            Ok(Vec::new())
        }
    })
    .expect("glTF")
}

/// Every triangle that the file shows, moved by `place`.
pub fn add_model(scene: &mut RtScene, model: &GlbDocument, mut place: impl FnMut(V) -> V) {
    let first = scene.materials.len() as u32;
    for m in &model.materials {
        let c = m.base_color_factor;
        scene.add_material(paint(
            [c[0] * 0.7, c[1] * 0.7, c[2] * 0.7],
            m.roughness_factor.max(0.3),
        ));
    }
    let bare = scene.add_material(paint([0.7; 3], 0.6));
    for (node, shown) in model.nodes.iter().zip(&model.shown) {
        let Some(mesh) = node.mesh.filter(|_| *shown) else {
            continue;
        };
        let m = &node.world_matrix;
        for part in &model.meshes[mesh].primitives {
            let corners: Vec<V> = part
                .positions
                .iter()
                .map(|p| {
                    let p = p.map(f64::from);
                    // Skins place their own corners; at rest that is where the file has them.
                    let world: V = if node.skin.is_some() {
                        p.map(|v| v as f32)
                    } else {
                        std::array::from_fn(|r| {
                            (m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3]) as f32
                        })
                    };
                    place(world)
                })
                .collect();
            let material = part.material.map_or(bare, |at| first + at as u32);
            for t in part.indices.as_chunks::<3>().0 {
                let [a, b, c] = t.map(|i| corners[i as usize]);
                let n = cross(sub(b, a), sub(c, a));
                if dot(n, n) > 0.0 {
                    scene.add_triangle(a, b, c, material);
                }
            }
        }
    }
}

/// A living room with a lamp: some walls of two triangles beside finely cut furniture.
pub fn room() -> Shot {
    let mut s = RtScene::new();
    let wall = s.add_material(paint([0.75, 0.72, 0.68], 0.9));
    let wood = s.add_material(paint([0.45, 0.28, 0.15], 0.4));
    let cloth = s.add_material(paint([0.25, 0.35, 0.55], 0.95));
    let lamp = s.add_material(GpuRtMaterial {
        material_type: MAT_EMISSIVE,
        emission: [18.0, 16.0, 13.0],
        ..GpuRtMaterial::default()
    });
    let (w, h, d) = (3.0, 2.7, 4.0);
    s.add_quad([-w, 0.0, d], [w, 0.0, d], [w, 0.0, -d], [-w, 0.0, -d], wood);
    s.add_quad([-w, h, -d], [w, h, -d], [w, h, d], [-w, h, d], wall);
    s.add_quad([-w, 0.0, -d], [w, 0.0, -d], [w, h, -d], [-w, h, -d], wall);
    s.add_quad([w, 0.0, d], [-w, 0.0, d], [-w, h, d], [w, h, d], wall);
    s.add_quad([-w, 0.0, d], [-w, 0.0, -d], [-w, h, -d], [-w, h, d], wall);
    s.add_quad([w, 0.0, -d], [w, 0.0, d], [w, h, d], [w, h, -d], wall);
    s.add_quad(
        [-0.5, h - 0.02, -0.5],
        [0.5, h - 0.02, -0.5],
        [0.5, h - 0.02, 0.5],
        [-0.5, h - 0.02, 0.5],
        lamp,
    );
    // A table with things on it, chairs, shelves full of books, and cushions.
    s.add_box([-0.9, 0.70, -0.6], [0.9, 0.75, 0.6], wood);
    for (x, z) in [(-0.8, -0.5), (0.8, -0.5), (-0.8, 0.5), (0.8, 0.5)] {
        s.add_box([x - 0.03, 0.0, z - 0.03], [x + 0.03, 0.7, z + 0.03], wood);
    }
    for i in 0..12 {
        let turn = i as f32 * 0.55;
        s.add_uv_sphere(
            [0.7 * turn.cos(), 0.80, 0.4 * turn.sin()],
            0.05,
            48,
            64,
            cloth,
        );
    }
    for side in [-1.4_f32, 1.4] {
        s.add_box([side - 0.25, 0.42, -0.25], [side + 0.25, 0.47, 0.25], wood);
        s.add_box(
            [side + side.signum() * 0.2, 0.47, -0.25],
            [side + side.signum() * 0.25 + 0.03, 1.0, 0.25],
            wood,
        );
        for (x, z) in [(-0.22, -0.22), (0.22, -0.22), (-0.22, 0.22), (0.22, 0.22)] {
            s.add_box(
                [side + x - 0.02, 0.0, z - 0.02],
                [side + x + 0.02, 0.42, z + 0.02],
                wood,
            );
        }
        s.add_uv_sphere([side, 0.52, 0.0], 0.18, 96, 128, cloth);
    }
    let mut rng = Rng::from_seed(5);
    for shelf in 0..5 {
        let y = 0.3 + 0.42 * shelf as f32;
        s.add_box([-w + 0.01, y - 0.02, -3.2], [-w + 0.31, y, 1.2], wood);
        let mut z = -3.18;
        while z < 1.15 {
            let thick = rng.range_f32(0.015, 0.05);
            let high = rng.range_f32(0.2, 0.36);
            s.add_box(
                [-w + 0.05, y, z],
                [-w + rng.range_f32(0.2, 0.28), y + high, z + thick],
                if rng.next_u64() & 1 == 0 { cloth } else { wall },
            );
            z += thick + 0.002;
        }
    }
    Shot {
        name: "room",
        scene: s,
        camera: RtCamera::look_at(
            [2.4, 1.6, 3.4],
            [-0.6, 0.8, -0.8],
            [0.0, 1.0, 0.0],
            1.0,
            0.0,
            3.0,
        ),
        env: RtEnvironment::default(),
        lamp: Some([0.0, 2.66, 0.0]),
    }
}

/// The hall of columns and arches that everybody measures in.
pub fn hall() -> Option<Shot> {
    let mut s = RtScene::new();
    add_model(&mut s, &load(&model("Sponza/glTF/Sponza.gltf")?), |p| p);
    Some(Shot {
        name: "hall",
        scene: s,
        camera: RtCamera::look_at(
            [-8.0, 1.8, 0.4],
            [2.0, 2.6, -0.6],
            [0.0, 1.0, 0.0],
            1.1,
            0.0,
            3.0,
        ),
        env: RtEnvironment {
            sun_dir: unit([0.15, 1.0, 0.1]),
            ..daylight()
        },
        lamp: None,
    })
}

/// A street with 2.8 million triangles.
pub fn street() -> Option<Shot> {
    let mut s = RtScene::new();
    add_model(
        &mut s,
        &load(&model("bistro/scene/BistroExterior.gltf")?),
        |p| p,
    );
    Some(Shot {
        name: "street",
        scene: s,
        camera: RtCamera::look_at(
            [-18.0, 3.0, -1.0],
            [0.0, 3.5, 2.0],
            [0.0, 1.0, 0.0],
            1.0,
            0.0,
            3.0,
        ),
        env: daylight(),
        lamp: None,
    })
}

/// Twenty thousand helmets that lie on hills. As triangles they would be 300 million.
pub fn copies() -> Option<Shot> {
    let mut s = RtScene::new();
    let mut one = RtScene::new();
    add_model(
        &mut one,
        &load(&model("DamagedHelmet/glTF-Binary/DamagedHelmet.glb")?),
        |p| p,
    );
    s.materials = one.materials.clone();
    s.add_prototype(&one.triangles);
    let mut rng = Rng::from_seed(9);
    let height = |x: f32, z: f32| 3.0 * (x * 0.05).sin() * (z * 0.07).cos();
    for i in 0..20_000 {
        let (x, z) = ((i % 200) as f32 - 100.0, (i / 200) as f32 * 2.0 - 100.0);
        let (x, z) = (x + rng.range_f32(-0.4, 0.4), z + rng.range_f32(-0.8, 0.8));
        let (turn, size) = (
            rng.range_f32(0.0, std::f32::consts::TAU),
            rng.range_f32(0.3, 0.7),
        );
        let (sin, cos) = (turn.sin() * size, turn.cos() * size);
        let mut copy = RtInstance::identity(0);
        copy.transform = [
            cos,
            0.0,
            sin,
            x, //
            0.0,
            size,
            0.0,
            height(x, z) + size * 0.8, //
            -sin,
            0.0,
            cos,
            z,
        ];
        s.add_instance(copy);
    }
    let ground = s.add_material(paint([0.4, 0.45, 0.3], 0.9));
    let at = |x: i32, z: i32| [x as f32, height(x as f32, z as f32), z as f32];
    for z in (-110..110).step_by(2) {
        for x in (-110..110).step_by(2) {
            s.add_quad(
                at(x, z + 2),
                at(x + 2, z + 2),
                at(x + 2, z),
                at(x, z),
                ground,
            );
        }
    }
    Some(Shot {
        name: "copies",
        scene: s,
        camera: RtCamera::look_at(
            [0.0, 9.0, 80.0],
            [0.0, 1.0, 30.0],
            [0.0, 1.0, 0.0],
            0.9,
            0.0,
            3.0,
        ),
        env: daylight(),
        lamp: None,
    })
}

/// Cables, blades and fans: thousands of times longer than wide, in all directions.
pub fn slivers() -> Shot {
    let mut s = RtScene::new();
    let steel = s.add_material(paint([0.6; 3], 0.5));
    let mut rng = Rng::from_seed(3);
    let at = |rng: &mut Rng, r: f32| -> V { std::array::from_fn(|_| rng.range_f32(-r, r)) };
    for _ in 0..60_000 {
        let from = at(&mut rng, 5.0);
        let long = times(any_direction(&mut rng), rng.range_f32(0.5, 8.0));
        let wide = times(
            unit(cross(long, any_direction(&mut rng))),
            rng.range_f32(0.0002, 0.006),
        );
        s.add_triangle(from, add(from, long), add(from, wide), steel);
    }
    // Round plates cut into thin slices that all meet in the middle.
    for _ in 0..12 {
        let (middle, up) = (at(&mut rng, 4.0), any_direction(&mut rng));
        let x = unit(cross(up, [0.3, 0.9, 0.1]));
        let z = cross(up, x);
        let rim = |i: usize| {
            let turn = i as f32 / 4000.0 * std::f32::consts::TAU;
            add(
                middle,
                add(times(x, 1.5 * turn.cos()), times(z, 1.5 * turn.sin())),
            )
        };
        for i in 0..4000 {
            s.add_triangle(middle, rim(i), rim((i + 1) % 4000), steel);
        }
    }
    Shot {
        name: "slivers",
        scene: s,
        camera: RtCamera::look_at([0.0, 2.0, 12.0], [0.0; 3], [0.0, 1.0, 0.0], 0.9, 0.0, 3.0),
        env: daylight(),
        lamp: None,
    }
}

/// Clothed figures in front of a curtain. The figures turn in the hips and the curtain waves.
pub fn bending(time: f32) -> Option<Shot> {
    let figure = load(&model("rocketbox/out/worker.glb")?);
    let mut s = RtScene::new();
    for i in 0..12 {
        let (x, z) = ((i % 4) as f32 * 1.1 - 1.65, (i / 4) as f32 * -1.2);
        // The file has the figure lying on its back.
        add_model(&mut s, &figure, |p| {
            let p = [p[0], p[2], -p[1]];
            let turn = (p[1] - 0.9).max(0.0) * (time * 2.0 + i as f32).sin();
            let (sin, cos) = turn.sin_cos();
            [
                x + p[0] * cos + p[2] * sin,
                p[1],
                z - p[0] * sin + p[2] * cos,
            ]
        });
    }
    let cloth = s.add_material(paint([0.6, 0.15, 0.12], 0.9));
    let at = |i: i32, j: i32| -> V {
        let (x, y) = (i as f32 * 0.016 - 4.0, j as f32 * 0.016);
        let wave = 0.15 * (x * 6.0 + time * 3.0).sin() + 0.03 * (y * 9.0 - time * 5.0 + x).sin();
        [x, y, -3.5 + wave * (1.2 - 0.3 * y)]
    };
    for j in 0..200 {
        for i in 0..500 {
            s.add_quad(
                at(i, j),
                at(i + 1, j),
                at(i + 1, j + 1),
                at(i, j + 1),
                cloth,
            );
        }
    }
    let floor = s.add_material(paint([0.5; 3], 0.6));
    s.add_quad(
        [-6.0, 0.0, 6.0],
        [6.0, 0.0, 6.0],
        [6.0, 0.0, -6.0],
        [-6.0, 0.0, -6.0],
        floor,
    );
    Some(Shot {
        name: "bending",
        scene: s,
        camera: RtCamera::look_at(
            [0.6, 1.5, 4.0],
            [0.0, 1.1, 0.0],
            [0.0, 1.0, 0.0],
            0.9,
            0.0,
            3.0,
        ),
        env: daylight(),
        lamp: None,
    })
}

/// A head of hair on a clothed figure: `strands` of sixteen pieces each, 0.08 mm thick at the root.
pub fn hair(strands: usize) -> Vec<CompactHairSegment> {
    let mut rng = Rng::from_seed(21);
    let middle: V = [0.0, 1.70, 0.0];
    let mut all = Vec::with_capacity(strands * 16);
    for strand in 0..strands {
        // Roots on the upper and back part of the head.
        let root = loop {
            let d = any_direction(&mut rng);
            if d[1] > 0.45 || (d[2] < 0.1 && d[1] > -0.3) {
                break d;
            }
        };
        let mut p = add(middle, times(root, 0.10));
        let mut go = add(times(root, 0.012), times(any_direction(&mut rng), 0.004));
        let curl = rng.range_f32(0.0, std::f32::consts::TAU);
        for i in 0..16 {
            go = add(times(go, 0.86), [0.0, -0.0028, 0.0]);
            let turn = curl + i as f32 * 0.9;
            let mut next = add(p, add(go, [0.0015 * turn.cos(), 0.0, 0.0015 * turn.sin()]));
            // Hair lies on the head and does not go into it.
            let from = sub(next, middle);
            let far = dot(from, from).sqrt();
            if far < 0.103 {
                next = add(middle, times(from, 0.103 / far));
            }
            let r = |at: usize| 0.00004 * (1.0 - at as f32 / 20.0);
            all.push(CompactHairSegment {
                p0: p,
                r0: r(i),
                p1: next,
                r1: r(i + 1),
                u0: i as f32 / 16.0,
                u1: (i + 1) as f32 / 16.0,
                strand_id: strand as u32,
                material_id: 0,
            });
            p = next;
        }
    }
    all
}

#[derive(Debug, Clone, Copy)]
pub struct TestRay {
    pub from: V,
    pub dir: V,
    pub most: f32,
}

/// The rays of a picture, in the order a renderer asks for them.
pub struct Rays {
    pub first: Vec<TestRay>,
    pub shadow: Vec<TestRay>,
    pub scattered: Vec<TestRay>,
}

pub fn camera_rays(camera: &RtCamera, wide: u32, high: u32) -> Vec<TestRay> {
    let half = (camera.fov_y_rad * 0.5).tan();
    let mut rays = Vec::with_capacity((wide * high) as usize);
    for y in 0..high {
        for x in 0..wide {
            let sx =
                ((x as f32 + 0.37) / wide as f32 * 2.0 - 1.0) * half * wide as f32 / high as f32;
            let sy = (1.0 - (y as f32 + 0.59) / high as f32 * 2.0) * half;
            let dir = unit(add(
                camera.forward,
                add(times(camera.right, sx), times(camera.up, sy)),
            ));
            rays.push(TestRay {
                from: camera.origin,
                dir,
                most: 1e20,
            });
        }
    }
    rays
}

/// Follows the light of a picture for two bounces with whatever `accel` says.
pub fn picture_rays(shot: &Shot, accel: &dyn CpuRtAccel, wide: u32, high: u32) -> Rays {
    let first = camera_rays(&shot.camera, wide, high);
    let mut rng = Rng::from_seed(77);
    let (mut shadow, mut scattered) = (Vec::new(), Vec::new());
    for &ray in &first {
        let mut ray = ray;
        for _ in 0..2 {
            let Some(hit) = accel.intersect_closest(ray.from, ray.dir, 1e-5, ray.most) else {
                break;
            };
            let (tri, _) = resolve_hit_triangle(&shot.scene, hit);
            let mut n = unit(cross(tri.e1, tri.e2));
            if dot(n, ray.dir) > 0.0 {
                n = times(n, -1.0);
            }
            let from = add(add(ray.from, times(ray.dir, hit.t)), times(n, 1e-4));
            let (dir, most) = match shot.lamp {
                Some(lamp) => {
                    let to = add(
                        lamp,
                        [rng.range_f32(-0.5, 0.5), 0.0, rng.range_f32(-0.5, 0.5)],
                    );
                    let way = sub(to, from);
                    (unit(way), dot(way, way).sqrt() * 0.999)
                }
                None => (
                    unit(add(shot.env.sun_dir, times(any_direction(&mut rng), 0.04))),
                    1e20,
                ),
            };
            if dot(dir, n) > 0.0 {
                shadow.push(TestRay { from, dir, most });
            }
            let dir = unit(add(n, times(any_direction(&mut rng), 0.999)));
            ray = TestRay {
                from,
                dir,
                most: 1e20,
            };
            scattered.push(ray);
        }
    }
    Rays {
        first,
        shadow,
        scattered,
    }
}
