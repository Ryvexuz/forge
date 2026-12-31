//! What surfaces are judged on: small places that are hard to get right, hills of a square
//! kilometre, and levels of real games from files.

#![allow(dead_code, reason = "tests and the example each use a part")]

use std::path::Path;
use std::sync::Arc;

use foundation::rng::Rng;
use foundation::vec::Vec3;
use navigation::{AgentShape, BuildSettings, Geometry, NavMesh, Volume};
use threads::Pool;

use crate::ground_file;

pub struct Scene {
    pub name: String,
    pub shape: AgentShape,
    pub settings: BuildSettings,
    pub sources: Vec<(u64, Arc<Geometry>)>,
    pub volumes: Vec<(u64, Volume)>,
    /// Where the ground is judged, and how finely.
    pub windows: Vec<([f32; 2], [f32; 2])>,
    pub step: f32,
    /// Where ways are judged, how finely, and whether that is all there is.
    pub range: ([f32; 2], [f32; 2]),
    pub range_step: f32,
    pub whole: bool,
}

impl Scene {
    pub fn mesh(&self) -> NavMesh {
        self.mesh_in(Pool::new(4))
    }

    pub fn mesh_in(&self, pool: Pool) -> NavMesh {
        self.mesh_with(self.settings.clone(), pool)
    }

    pub fn mesh_with(&self, settings: BuildSettings, pool: Pool) -> NavMesh {
        let settings = BuildSettings { pool, ..settings };
        let mut mesh = NavMesh::new(self.shape, settings).unwrap();
        for (id, geometry) in &self.sources {
            mesh.set_source(*id, geometry.clone()).unwrap();
        }
        for (id, volume) in &self.volumes {
            mesh.set_volume(*id, volume.clone()).unwrap();
        }
        mesh
    }

    fn small(name: &str, geometry: Vec<Geometry>, side: f32) -> Self {
        let sources = geometry.into_iter().map(Arc::new);
        Self {
            name: name.into(),
            shape: AgentShape::default(),
            settings: BuildSettings::default(),
            sources: (1..).zip(sources).collect(),
            volumes: Vec::new(),
            windows: vec![([0.0, 0.0], [side, side])],
            step: 0.025,
            range: ([0.0, 0.0], [side, side]),
            range_step: 0.05,
            whole: true,
        }
    }
}

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

fn face(geometry: &mut Geometry, corners: &[Vec3]) {
    let first = geometry.vertices.len() as u32;
    geometry.vertices.extend(corners);
    for i in 2..corners.len() as u32 {
        geometry.triangles.push([first, first + i - 1, first + i]);
    }
}

fn floor(geometry: &mut Geometry, low: [f32; 2], high: [f32; 2], y: f32) {
    let [x0, z0] = low;
    let [x1, z1] = high;
    face(
        geometry,
        &[v(x0, y, z0), v(x0, y, z1), v(x1, y, z1), v(x1, y, z0)],
    );
}

/// An upright box of `size` around `middle`, turned about the vertical, as a body of its own.
fn turned(geometry: &mut Geometry, middle: Vec3, size: Vec3, degrees: f32) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let corner = |x: f32, y: f32, z: f32| {
        let (x, z) = (x * size.x * 0.5, z * size.z * 0.5);
        v(
            middle.x + x * cos + z * sin,
            middle.y + y * size.y * 0.5,
            middle.z - x * sin + z * cos,
        )
    };
    let body = geometry.bodies.last().map_or(0, |last| last + 1);
    let before = geometry.triangles.len();
    let ring = [(-1.0, -1.0), (-1.0, 1.0), (1.0, 1.0), (1.0, -1.0)];
    face(geometry, &ring.map(|(x, z)| corner(x, 1.0, z)));
    let mut under = ring.map(|(x, z)| corner(x, -1.0, z));
    under.reverse();
    face(geometry, &under);
    for i in 0..4 {
        let (a, b) = (ring[i], ring[(i + 1) % 4]);
        face(
            geometry,
            &[
                corner(a.0, -1.0, a.1),
                corner(b.0, -1.0, b.1),
                corner(b.0, 1.0, b.1),
                corner(a.0, 1.0, a.1),
            ],
        );
    }
    geometry.solid = true;
    geometry
        .bodies
        .extend(vec![body; geometry.triangles.len() - before]);
}

pub fn put_box(geometry: &mut Geometry, low: Vec3, high: Vec3) {
    turned(geometry, (low + high) * 0.5, high - low, 0.0);
}

/// Walls with doors from hardly as wide as the agent on, straight and at angles.
pub fn doors() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [40.0; 2], 0.0);
    let mut walls = Geometry::default();
    let gaps = [0.82, 0.85, 0.9, 1.0, 1.2, 1.6];
    for (row, degrees) in [0.0f32, 8.0, 30.0, 45.0].into_iter().enumerate() {
        let (sin, cos) = degrees.to_radians().sin_cos();
        for (column, gap) in gaps.into_iter().enumerate() {
            // Walls around a yard of 5 m by 5 m with one door each.
            let middle = v(3.6 + column as f32 * 6.47, 1.25, 5.0 + row as f32 * 9.83);
            for side in 0..4 {
                let turn = degrees + side as f32 * 90.0;
                let (s, c) = turn.to_radians().sin_cos();
                let out = v(s, 0.0, c) * 2.0;
                if side == 0 {
                    let part = (4.2 - gap) * 0.5;
                    for sign in [-1.0, 1.0] {
                        let along = v(cos, 0.0, -sin) * (sign * (gap + part) * 0.5);
                        turned(&mut walls, middle + out + along, v(part, 2.5, 0.2), turn);
                    }
                } else {
                    turned(&mut walls, middle + out, v(4.2, 2.5, 0.2), turn);
                }
            }
        }
    }
    Scene::small("doors", vec![ground, walls], 40.0)
}

/// Straight stairs of several steepnesses and directions, and one that winds around a post twice.
pub fn stairs() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [32.0; 2], 0.0);
    let mut steps = Geometry::default();
    for (index, (rise, run)) in [(0.15, 0.3), (0.2, 0.25), (0.25, 0.3), (0.33, 0.35)]
        .into_iter()
        .enumerate()
    {
        for (row, degrees) in [0.0f32, 25.0].into_iter().enumerate() {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let from = v(2.5 + index as f32 * 7.0, 0.0, 2.0 + row as f32 * 8.0);
            let count = (2.4 / rise) as usize;
            for step in 0..count + 6 {
                let top = rise * (step.min(count) + 1) as f32;
                let along = (step as f32 + 0.5) * run;
                let middle = from + v(sin * along, top * 0.5, cos * along);
                turned(&mut steps, middle, v(1.4, top, run * 1.02), degrees);
            }
        }
    }
    let post = v(24.0, 0.0, 24.0);
    turned(&mut steps, post + v(0.0, 3.5, 0.0), v(0.5, 7.0, 0.5), 0.0);
    for step in 0..48 {
        let turn = step as f32 * 15.0;
        let (sin, cos) = turn.to_radians().sin_cos();
        let y = 0.13 * (step + 1) as f32 - 0.065;
        turned(
            &mut steps,
            post + v(sin * 1.6, y, cos * 1.6),
            v(1.1, 0.13, 2.4),
            turn,
        );
    }
    Scene::small("stairs", vec![ground, steps], 32.0)
}

/// Slopes just below and just above the limit, over borders of tiles, in several directions.
pub fn ramps() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [40.0; 2], 0.0);
    for (index, degrees) in [20.0f32, 35.0, 48.5, 51.5].into_iter().enumerate() {
        for (row, turn) in [0.0f32, 33.0, 90.0].into_iter().enumerate() {
            let (sin, cos) = turn.to_radians().sin_cos();
            let from = v(2.0 + index as f32 * 9.5, 0.0, 2.0 + row as f32 * 12.5);
            let run = 2.5 / degrees.to_radians().tan();
            let at = |x: f32, y: f32, z: f32| from + v(x * cos + z * sin, y, -x * sin + z * cos);
            let shift = if row == 2 { 3.5 } else { 0.0 };
            let at = |x: f32, y: f32, z: f32| at(x - shift, y, z);
            face(
                &mut ground,
                &[
                    at(0.0, 0.0, 0.0),
                    at(0.0, 2.5, run),
                    at(3.0, 2.5, run),
                    at(3.0, 0.0, 0.0),
                ],
            );
            face(
                &mut ground,
                &[
                    at(0.0, 2.5, run),
                    at(0.0, 2.5, run + 3.0),
                    at(3.0, 2.5, run + 3.0),
                    at(3.0, 2.5, run),
                ],
            );
        }
    }
    Scene::small("ramps", vec![ground], 40.0)
}

/// Ceilings that come down on whoever walks under them.
pub fn ceilings() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [24.0; 2], 0.0);
    let mut under = Geometry::default();
    for (index, y) in [1.7, 1.76, 1.84, 1.95, 2.3].into_iter().enumerate() {
        let x = 1.0 + index as f32 * 4.5;
        put_box(&mut under, v(x, y, 1.0), v(x + 3.0, y + 0.3, 8.0));
    }
    // One that slopes from 3 m down to the ground, facing down.
    face(
        &mut ground,
        &[
            v(2.0, 3.0, 11.0),
            v(20.0, 3.0, 11.0),
            v(20.0, 0.1, 22.0),
            v(2.0, 0.1, 22.0),
        ],
    );
    Scene::small("ceilings", vec![ground, under], 24.0)
}

/// Walls of 2 cm, and of no thickness at all.
pub fn thin_walls() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [24.0; 2], 0.0);
    let mut walls = Geometry::default();
    for i in 0..5 {
        let z = 2.0 + i as f32 * 2.13;
        turned(
            &mut walls,
            v(5.5, 1.0, z),
            v(9.0, 2.0, 0.02),
            i as f32 * 6.0,
        );
        // Both sides of a sheet.
        let (a, b) = (v(13.0, 0.0, z), v(22.0, 0.0, z + i as f32 * 0.9));
        let up = v(0.0, 2.0, 0.0);
        face(&mut ground, &[a, b, b + up, a + up]);
        face(&mut ground, &[a, a + up, b + up, b]);
    }
    for i in 0..6 {
        let x = 2.0 + i as f32 * 3.7;
        turned(
            &mut walls,
            v(x, 1.0, 18.5),
            v(0.02, 2.0, 8.0),
            i as f32 * 9.0,
        );
    }
    Scene::small("thin walls", vec![ground, walls], 24.0)
}

/// Three floors over each other with holes in them, and ramps from one to the next.
pub fn storeys() -> Scene {
    let mut ground = Geometry::default();
    floor(&mut ground, [0.0; 2], [30.0; 2], 0.0);
    let mut parts = Geometry::default();
    for level in 0..2 {
        let y = 2.6 * (level + 1) as f32;
        let hole = 4.0 + level as f32 * 13.0;
        for (low, high) in [
            ([3.0, 3.0], [27.0, 6.0]),
            ([3.0, 14.0], [27.0, 27.0]),
            ([3.0, 6.0], [hole, 14.0]),
            ([hole + 6.0, 6.0], [27.0, 14.0]),
        ] {
            put_box(
                &mut parts,
                v(low[0], y - 0.3, low[1]),
                v(high[0], y, high[1]),
            );
        }
        let (from, to) = (y - 2.6, y);
        face(
            &mut ground,
            &[
                v(hole + 1.0, from, 6.5),
                v(hole + 1.0, to, 14.0),
                v(hole + 4.0, to, 14.0),
                v(hole + 4.0, from, 6.5),
            ],
        );
    }
    let mut rng = Rng::from_seed(3);
    for _ in 0..24 {
        let level = rng.gen_range_usize(3) as f32;
        let at = v(
            rng.range_f32(4.0, 26.0),
            level * 2.6 + 0.6,
            rng.range_f32(15.0, 26.0),
        );
        let size = v(rng.range_f32(0.4, 1.8), 1.2, rng.range_f32(0.4, 1.8));
        turned(&mut parts, at, size, rng.range_f32(0.0, 90.0));
    }
    Scene::small("storeys", vec![ground, parts], 30.0)
}

/// Rough ground, as large terrain has it, with posts and stones on it.
pub fn rough() -> Scene {
    const COUNT: u32 = 80;
    let mut rng = Rng::from_seed(9);
    let mut ground = Geometry::default();
    let bumps: Vec<[f32; 4]> = (0..60)
        .map(|_| {
            [
                rng.range_f32(0.0, 40.0),
                rng.range_f32(0.0, 40.0),
                rng.range_f32(-1.6, 2.4),
                rng.range_f32(1.0, 5.0),
            ]
        })
        .collect();
    let height = |x: f32, z: f32| {
        let each = bumps.iter().map(|&[bx, bz, tall, wide]| {
            let away = ((x - bx).powi(2) + (z - bz).powi(2)) / (wide * wide);
            tall * (1.0 - away.min(1.0)).powi(2)
        });
        each.sum::<f32>()
    };
    for z in 0..=COUNT {
        for x in 0..=COUNT {
            let (x, z) = (x as f32 * 0.5, z as f32 * 0.5);
            ground.vertices.push(v(x, height(x, z), z));
        }
    }
    let row = COUNT + 1;
    for z in 0..COUNT {
        for x in 0..COUNT {
            let a = z * row + x;
            ground.triangles.push([a, a + row, a + row + 1]);
            ground.triangles.push([a, a + row + 1, a + 1]);
        }
    }
    let mut things = Geometry::default();
    for _ in 0..90 {
        let (x, z) = (rng.range_f32(1.0, 39.0), rng.range_f32(1.0, 39.0));
        let wide = rng.range_f32(0.15, 1.6);
        let tall = rng.range_f32(0.5, 3.0);
        turned(
            &mut things,
            v(x, height(x, z), z),
            v(wide, tall, wide),
            rng.range_f32(0.0, 90.0),
        );
    }
    Scene::small("rough", vec![ground, things], 40.0)
}

/// Kerbs, holes that were dug, and round posts of 16 sides.
pub fn holes() -> Scene {
    let mut ground = Geometry::default();
    let wide = |x: f32, z: f32| ([x, z], [x + 4.0, z + 4.0]);
    for z in 0..7 {
        for x in 0..7 {
            let (low, high) = wide(x as f32 * 4.0, z as f32 * 4.0);
            let y = match (x * 3 + z * 5) % 7 {
                0 => -1.5,
                1 | 2 => 0.2,
                3 => 0.33,
                _ => 0.0,
            };
            floor(&mut ground, low, high, y);
        }
    }
    let mut posts = Geometry::default();
    let mut rng = Rng::from_seed(4);
    for body in 0..40 {
        let middle = v(rng.range_f32(1.0, 27.0), 0.0, rng.range_f32(1.0, 27.0));
        let radius = rng.range_f32(0.1, 0.9);
        let at = |i: usize, y: f32| {
            let (sin, cos) = (i as f32 / 16.0 * std::f32::consts::TAU).sin_cos();
            middle + v(sin * radius, y, cos * radius)
        };
        let before = posts.triangles.len();
        let top: Vec<Vec3> = (0..16).map(|i| at(i, 2.0)).collect();
        face(&mut posts, &top);
        for i in 0..16 {
            face(
                &mut posts,
                &[at(i, -2.0), at(i + 1, -2.0), at(i + 1, 2.0), at(i, 2.0)],
            );
        }
        let more = posts.triangles.len() - before;
        posts.bodies.extend(vec![body; more]);
    }
    posts.solid = true;
    Scene::small("holes and posts", vec![ground, posts], 28.0)
}

pub fn small() -> Vec<Scene> {
    vec![
        doors(),
        stairs(),
        ramps(),
        ceilings(),
        thin_walls(),
        storeys(),
        rough(),
        holes(),
    ]
}

/// The hills of `nav_bench`: 1 km by 1 km with 2,000 boxes.
pub fn hills() -> Scene {
    const SIZE: f32 = 1000.0;
    const QUADS: u32 = 500;
    let mut rng = Rng::from_seed(1);
    let knots: Vec<f32> = (0..17 * 17).map(|_| rng.range_f32(0.0, 24.0)).collect();
    let height = |x: f32, z: f32| {
        let (gx, gz) = (x / 62.5, z / 62.5);
        let (ix, iz) = ((gx as usize).min(15), (gz as usize).min(15));
        let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
        let (tx, tz) = (smooth(gx - ix as f32), smooth(gz - iz as f32));
        let at = |x: usize, z: usize| knots[z * 17 + x];
        let near = at(ix, iz) + (at(ix + 1, iz) - at(ix, iz)) * tx;
        let far = at(ix, iz + 1) + (at(ix + 1, iz + 1) - at(ix, iz + 1)) * tx;
        near + (far - near) * tz
    };
    let mut ground = Geometry::default();
    let spacing = SIZE / QUADS as f32;
    for z in 0..=QUADS {
        for x in 0..=QUADS {
            let (x, z) = (x as f32 * spacing, z as f32 * spacing);
            ground.vertices.push(v(x, height(x, z), z));
        }
    }
    let row = QUADS + 1;
    for z in 0..QUADS {
        for x in 0..QUADS {
            let a = z * row + x;
            ground.triangles.push([a, a + row, a + row + 1]);
            ground.triangles.push([a, a + row + 1, a + 1]);
        }
    }
    let mut boxes = Geometry::default();
    for _ in 0..2000 {
        let (x, z) = (rng.range_f32(5.0, 990.0), rng.range_f32(5.0, 990.0));
        let size = v(
            rng.range_f32(0.8, 6.0),
            rng.range_f32(0.8, 4.0) + 0.5,
            rng.range_f32(0.8, 6.0),
        );
        let base = v(x, height(x, z) - 0.5, z);
        put_box(&mut boxes, base, base + size);
    }
    let mut scene = Scene::small("hills of 1 km", vec![ground, boxes], SIZE);
    scene.look_at(&mut Rng::from_seed(2));
    scene
}

impl Scene {
    /// Picks squares to judge a large place by.
    fn look_at(&mut self, rng: &mut Rng) {
        let points = || self.sources.iter().flat_map(|(_, all)| &all.vertices);
        let (low, high) = points().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(low, high), &at| (low.min(at), high.max(at)),
        );
        let place = |rng: &mut Rng, side: f32| {
            let mut from = |low: f32, high: f32| {
                let room = (high - low - side).max(0.0);
                low + rng.next_f32_unit() * room
            };
            let corner = [from(low.x, high.x), from(low.z, high.z)];
            (corner, corner.map(|v| v + side))
        };
        self.windows = (0..6).map(|_| place(rng, 20.0)).collect();
        let middle = (low + high) * 0.5;
        let side = 32.0f32;
        self.range = (
            [(middle.x - side).max(low.x), (middle.z - side).max(low.z)],
            [(middle.x + side).min(high.x), (middle.z + side).min(high.z)],
        );
        self.range_step = 0.1;
        self.whole = false;
    }
}

/// A level that `walk_ground` wrote.
pub fn level(file: &Path) -> Scene {
    let ground = ground_file::read(&std::fs::read(file).unwrap()).unwrap();
    let mut scene = Scene {
        name: file.file_stem().unwrap().to_string_lossy().into_owned(),
        shape: ground.shape,
        settings: BuildSettings {
            cell_size: ground.cell_size,
            ..BuildSettings::default()
        },
        sources: ground
            .sources
            .into_iter()
            .map(|(id, geometry)| (id, Arc::new(geometry)))
            .collect(),
        volumes: ground.volumes,
        windows: Vec::new(),
        step: 0.025,
        range: ([0.0; 2], [0.0; 2]),
        range_step: 0.1,
        whole: false,
    };
    scene.look_at(&mut Rng::from_seed(7));
    scene
}
