//! Turns a level into a [`World`], from the same meshes the CPU renderer clusters.
//!
//! The playable ground follows the collision surface exactly. Only its shading normals are
//! smoothed. Scenery beyond the play area is subdivided and roughened, which gameplay cannot
//! reach.
use super::super::runner::{BEACON, Finish, PLATE as PLATE_TINT, Rig, Ring};
use super::super::{
    LevelMeshes, PlayableGame, SourceMesh, TERRAIN_GRID_N, cross3, jewel, norm3,
};
use super::look::{GROUND, LEAF, Look, STONE, TRUNK, textures};
use super::{ALERT, Vec3, linear, paint};
use foundation::rng::SplitMix64;
use gpu::scene::{Blade, Instance, LightVolume, Mesh, Vertex, World, noise};
use std::collections::HashMap;

/// Meshes that [`super::actors`] places every frame.
pub(super) const DRONE: u32 = 0;
pub(super) const DRONE_GLOW: u32 = 1;
pub(super) const GEM: u32 = 2;
pub(super) const OCTAHEDRON: u32 = 3;
pub(super) const CUBE: u32 = 4;
/// First mesh of the level itself.
const STATIC: u32 = 5;

/// Cells of the ground mesh along one side of the play area.
const GROUND_N: usize = TERRAIN_GRID_N * 2;

/// Builds everything that stays put. Also returns the lowest ground.
pub(super) fn world(game: &PlayableGame, look: &Look) -> (World, f32) {
    let LevelMeshes {
        size: (size_x, size_z),
        terrain,
        terrain_heights: heights,
        props,
        surroundings,
    } = super::super::level_meshes(game.authored_level.as_ref(), &game.biome_theme, game.habit);
    let (lo, hi) = heights
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &y| {
            (lo.min(y), hi.max(y))
        });
    let span = (hi - lo).max(1.0);

    let half = [size_x * 0.5, size_z * 0.5];
    let map = GroundMap::new(game, &heights);
    let mut far = Mesh::default();
    let (mut trunks, mut leaves) = (Mesh::default(), Mesh::default());
    standing(&props, &props.indices, &mut trunks, &mut leaves);
    if let Some(scenery) = &surroundings {
        let (shelf, objects) = split_ground(scenery);
        let (slopes, near): (Vec<_>, Vec<_>) = shelf.into_iter().partition(|tri| {
            tri.iter()
                .all(|&i| beyond(half, scenery.positions[i as usize]) > FAR_EDGE_M - 0.5)
        });
        append(&mut far, scenery, &near);
        roughen(&mut far, scenery, &slopes, half);
        standing(scenery, &objects, &mut trunks, &mut leaves);
    }
    // The ground material paints itself. Vertex colours are for everything else.
    for v in &mut far.vertices {
        v.color = [1.0; 3];
    }
    debug_assert_eq!(terrain.positions.len(), heights.len());

    let (mut stones, mut grass) = (Mesh::default(), Vec::new());
    if !game.habit {
        stones = scatter_stones(game, look);
        grass = scatter_grass(game, look, lo, span, &map);
    }
    let [drone, drone_glow] = drone();
    let mut meshes = vec![
        drone,
        drone_glow,
        gem(),
        octahedron(),
        Mesh::cuboid([1.0; 3]),
    ];
    let mut instances = Vec::new();
    for (mesh, material) in [
        (ground(game, &map), GROUND),
        (far, GROUND),
        (stones, STONE),
        (trunks, TRUNK),
        (leaves, LEAF),
    ] {
        if !mesh.indices.is_empty() {
            instances.push(Instance::at(meshes.len() as u32, material, [0.0; 3]));
            meshes.push(mesh);
        }
    }
    debug_assert_eq!(instances[0].mesh, STATIC);

    let grid = &game.gi_grid;
    let centre = 0.5 * grid.cell_size;
    // The grid holds sun and sky light that reached each cell. Its brightness says how open the
    // cell is and how much the ground around it throws back.
    let samples = grid.irradiance.iter().map(|&[r, g, b]| {
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let [r, g, b] = look.bounce.map(|v| v * (0.25 + 0.22 * luma));
        [r, g, b, 0.45 + 0.55 * (luma * 0.36).clamp(0.0, 1.0)]
    });
    let world = World {
        meshes,
        materials: look.materials(lo, span),
        textures: textures(),
        instances,
        grass,
        light_volume: Some(LightVolume {
            origin: grid.origin.map(|v| v + centre),
            spacing: grid.cell_size,
            size: [grid.nx, grid.ny, grid.nz].map(|v| v as u32),
            samples: samples.collect(),
        }),
    };
    (world, lo)
}

/// Copies the listed triangles and the vertices they use.
fn append(out: &mut Mesh, mesh: &SourceMesh, tris: &[[u32; 3]]) {
    let mut moved = vec![u32::MAX; mesh.positions.len()];
    for &i in tris.iter().flatten() {
        let v = i as usize;
        if moved[v] == u32::MAX {
            moved[v] = out.vertices.len() as u32;
            out.vertices.push(
                Vertex::new(mesh.positions[v], mesh.normals[v]).with_color(paint(mesh.colors[v])),
            );
        }
        out.indices.push(moved[v]);
    }
}

/// Source meshes carry colour only, so greenery is told apart from bark and stone by its hue.
fn standing(mesh: &SourceMesh, tris: &[[u32; 3]], trunks: &mut Mesh, leaves: &mut Mesh) {
    let green = |tri: &[u32; 3]| {
        let [r, g, b] = mesh.colors[tri[0] as usize];
        g > r.max(b) * 1.05 + 0.04
    };
    let (leafy, solid): (Vec<_>, Vec<_>) = tris.iter().copied().partition(green);
    append(trunks, mesh, &solid);
    append(leaves, mesh, &leafy);
}

/// The play area, fine enough to carry smooth normals and baked openness in its vertices.
fn ground(game: &PlayableGame, map: &GroundMap) -> Mesh {
    let side = GROUND_N + 1;
    let vertices = (0..side * side).map(|i| {
        let [x, z] = map.at(i % side, i / side);
        let position = [x, game.terrain_height_at(x, z), z];
        Vertex {
            openness: map.open[i],
            ..Vertex::new(position, map.normals[i])
        }
    });
    let mut mesh = Mesh {
        vertices: vertices.collect(),
        indices: Vec::new(),
    };
    for i in (0..side * GROUND_N).filter(|i| i % side != GROUND_N) {
        let [a, b, c, d] = [i, i + 1, i + side, i + side + 1].map(|v| v as u32);
        mesh.indices.extend([a, c, b, b, c, d]);
    }
    mesh
}

/// Splits scenery into the ground that continues the play area and the objects standing on it.
/// The ground is whatever is connected to the first vertex, which lies on the shared boundary.
fn split_ground(mesh: &SourceMesh) -> (Vec<[u32; 3]>, Vec<[u32; 3]>) {
    let mut parent: Vec<u32> = (0..mesh.positions.len() as u32).collect();
    fn root(parent: &mut [u32], mut i: u32) -> u32 {
        while parent[i as usize] != i {
            parent[i as usize] = parent[parent[i as usize] as usize];
            i = parent[i as usize];
        }
        i
    }
    for &[a, b, c] in &mesh.indices {
        for other in [b, c] {
            let (x, y) = (root(&mut parent, a), root(&mut parent, other));
            parent[x as usize] = y;
        }
    }
    let shelf = root(&mut parent, 0);
    mesh.indices
        .iter()
        .partition(|tri| root(&mut parent, tri[0]) == shelf)
}

/// Metres outside the play area, which reaches `half` from the origin along x and z.
fn beyond(half: [f32; 2], [x, _, z]: Vec3) -> f32 {
    (x.abs() - half[0]).max(z.abs() - half[1])
}

/// Ridged relief in 0..=1, in world metres.
fn crags(x: f32, z: f32) -> f32 {
    // Far larger than the scenery, so it never visibly repeats.
    const SPAN: f32 = 512.0;
    noise::ridged(x / SPAN + 0.37, z / SPAN + 0.61, 22, 5, 401)
}

/// Where the foothill shelf ends and the ridgelines start.
const FAR_EDGE_M: f32 = 10.0;

/// Subdivides the distant slopes and carves crags into them. Relief starts from zero at the
/// shelf, and an unchanged copy just underneath closes the hairline between the two densities.
fn roughen(out: &mut Mesh, mesh: &SourceMesh, tris: &[[u32; 3]], half: [f32; 2]) {
    const SPLIT: usize = 6;
    let ramp = |p: Vec3| ((beyond(half, p) - FAR_EDGE_M) / 16.0).clamp(0.0, 1.0);
    let mut backing = SourceMesh {
        positions: mesh.positions.clone(),
        normals: mesh.normals.clone(),
        colors: mesh.colors.clone(),
        indices: Vec::new(),
        is_foliage: false,
    };
    for p in &mut backing.positions {
        p[1] -= 0.4 * ramp(*p).min(0.1) * 10.0;
    }
    append(out, &backing, tris);

    let first = out.vertices.len() as u32;
    let mut known: HashMap<[u32; 3], u32> = HashMap::new();
    let (mut positions, mut bases, mut indices) = (Vec::new(), Vec::new(), Vec::new());
    for tri in tris {
        let corner = tri.map(|i| (mesh.positions[i as usize], mesh.normals[i as usize]));
        let mut at = |i: usize, j: usize| {
            // Barycentric steps in halves keep shared edges identical from both sides.
            let w = [SPLIT - i - j, i, j].map(|v| v as f32 / SPLIT as f32);
            let blend = |pick: fn(&(Vec3, Vec3)) -> Vec3| -> Vec3 {
                std::array::from_fn(|k| {
                    let mut terms: [f32; 3] = std::array::from_fn(|c| w[c] * pick(&corner[c])[k]);
                    terms.sort_by(f32::total_cmp);
                    terms.iter().sum()
                })
            };
            let mut p = blend(|c| c.0);
            // A thousandth of a metre is far below the spacing and above rounding error.
            let key = p.map(|v| ((v * 1000.0).round() as i32) as u32);
            *known.entry(key).or_insert_with(|| {
                p[1] += ramp(p) * 7.5 * (crags(p[0], p[2]) - 0.42);
                positions.push(p);
                bases.push(blend(|c| c.1));
                positions.len() as u32 - 1
            })
        };
        for i in 0..SPLIT {
            for j in 0..SPLIT - i {
                indices.push([at(i, j), at(i + 1, j), at(i, j + 1)]);
                if i + j + 2 <= SPLIT {
                    indices.push([at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)]);
                }
            }
        }
    }
    let mut normals = vec![[0.0_f32; 3]; positions.len()];
    for tri in &indices {
        let [a, b, c] = tri.map(|i| positions[i as usize]);
        let edge = |q: Vec3| -> Vec3 { std::array::from_fn(|k| q[k] - a[k]) };
        let mut n = cross3(edge(b), edge(c));
        if n[1] < 0.0 {
            n = n.map(|v| -v);
        }
        for &i in tri {
            for (sum, v) in normals[i as usize].iter_mut().zip(n) {
                *sum += v;
            }
        }
    }
    for ((p, base), n) in positions.iter().zip(bases).zip(normals) {
        let (own, t) = (norm3(n, [0.0, 1.0, 0.0]), ramp(*p).min(0.2) * 5.0);
        let n = std::array::from_fn(|k| base[k] + (own[k] - base[k]) * t);
        out.vertices
            .push(Vertex::new(*p, norm3(n, [0.0, 1.0, 0.0])));
    }
    out.indices
        .extend(indices.iter().flatten().map(|&i| first + i));
}

/// Smooth normals and baked openness at every vertex of the playable ground.
struct GroundMap {
    /// Metres across the ground, along x and z.
    size: [f32; 2],
    open: Vec<f32>,
    normals: Vec<Vec3>,
}

impl GroundMap {
    fn new(game: &PlayableGame, heights: &[f32]) -> Self {
        const N: usize = GROUND_N + 1;
        let size = <[f32; 2]>::from(game.terrain_world_extent());
        let step = size.map(|v| v / GROUND_N as f32);
        // A uniform cubic B-spline over the collision samples has continuous curvature, so the
        // grid cannot show up in the lighting.
        let cell = size.map(|v| v / TERRAIN_GRID_N as f32);
        let fine = GROUND_N as f32 / TERRAIN_GRID_N as f32;
        let sample = |ix: isize, iz: isize| {
            let c = |v: isize| v.clamp(0, TERRAIN_GRID_N as isize) as usize;
            heights[c(iz) * (TERRAIN_GRID_N + 1) + c(ix)]
        };
        let basis = |t: f32| {
            let (t2, t3) = (t * t, t * t * t);
            let value = [
                (1.0 - 3.0 * t + 3.0 * t2 - t3) / 6.0,
                (4.0 - 6.0 * t2 + 3.0 * t3) / 6.0,
                (1.0 + 3.0 * t + 3.0 * t2 - 3.0 * t3) / 6.0,
                t3 / 6.0,
            ];
            let slope = [
                -0.5 * (1.0 - t) * (1.0 - t),
                1.5 * t2 - 2.0 * t,
                -1.5 * t2 + t + 0.5,
                0.5 * t2,
            ];
            (value, slope)
        };
        let mut smoothed = Vec::with_capacity(N * N);
        let mut normals = Vec::with_capacity(N * N);
        for z in 0..N {
            let gz = z as f32 / fine;
            let (bz, dz) = basis(gz.fract());
            for x in 0..N {
                let gx = x as f32 / fine;
                let (bx, dx) = basis(gx.fract());
                let (mut h, mut sx, mut sz) = (0.0, 0.0, 0.0);
                for j in 0..4 {
                    for i in 0..4 {
                        let y = sample(gx as isize + i as isize - 1, gz as isize + j as isize - 1);
                        h += y * bx[i] * bz[j];
                        sx += y * dx[i] * bz[j];
                        sz += y * bx[i] * dz[j];
                    }
                }
                smoothed.push(h);
                normals.push(norm3([-sx / cell[0], 1.0, -sz / cell[1]], [0.0, 1.0, 0.0]));
            }
        }
        let open = (0..N * N)
            .map(|i| {
                let (x, z) = ((i % N) as isize, (i / N) as isize);
                // How far the surrounding ground rises above this point, over eight directions.
                let mut open = 0.0;
                for (dx, dz) in [
                    (1, 0),
                    (1, 1),
                    (0, 1),
                    (-1, 1),
                    (-1, 0),
                    (-1, -1),
                    (0, -1),
                    (1, -1),
                ] {
                    let mut rise = 0.0_f32;
                    for reach in [1, 3, 6, 11] {
                        let at = |v: isize| v.clamp(0, N as isize - 1) as usize;
                        let h = smoothed[at(z + dz * reach) * N + at(x + dx * reach)];
                        let run =
                            reach as f32 * (dx as f32 * step[0]).hypot(dz as f32 * step[1]);
                        rise = rise.max((h - smoothed[i]) / run);
                    }
                    // One minus the sine of the horizon angle.
                    open += 0.125 * (1.0 - rise / (1.0 + rise * rise).sqrt());
                }
                let [wx, wz] = ground_at(size, i % N, i / N);
                for prop in &game.props {
                    let d2 = (wx - prop.pos[0]).powi(2) + (wz - prop.pos[2]).powi(2);
                    let r = prop.radius;
                    open *= 1.0
                        - 0.55 * (-d2 / (1.7 * r * r)).exp()
                        - 0.22 * (-d2 / (9.0 * r * r)).exp();
                }
                open
            })
            .collect();
        Self {
            size,
            open,
            normals,
        }
    }

    fn at(&self, x: usize, z: usize) -> [f32; 2] {
        ground_at(self.size, x, z)
    }

    fn normal(&self, x: f32, z: f32) -> Vec3 {
        let at = |v: f32, size: f32| {
            ((v / size + 0.5) * GROUND_N as f32 + 0.5).clamp(0.0, GROUND_N as f32) as usize
        };
        self.normals[at(z, self.size[1]) * (GROUND_N + 1) + at(x, self.size[0])]
    }
}

/// Where a corner of the ground mesh is, along x and z.
fn ground_at(size: [f32; 2], x: usize, z: usize) -> [f32; 2] {
    let at = |i: usize, size: f32| i as f32 * (size / GROUND_N as f32) - size * 0.5;
    [at(x, size[0]), at(z, size[1])]
}

/// Loose stones, seeded per square metre so a level always looks the same.
fn scatter_stones(game: &PlayableGame, look: &Look) -> Mesh {
    let mut mesh = Mesh::default();
    let half = <[f32; 2]>::from(game.terrain_world_extent()).map(|v| v * 0.5);
    let [cells_x, cells_z] = half.map(|v| v.ceil() as i32);
    let mut rng = SplitMix64::new(game.biome_theme.canopy_seed ^ 0x5745_4e4f);
    let mut roll = |lo: f32, hi: f32| rng.range_f64(f64::from(lo), f64::from(hi)) as f32;
    for iz in -cells_z..cells_z {
        for ix in -cells_x..cells_x {
            if roll(0.0, 1.0) > look.scree {
                continue;
            }
            let (x, z) = (ix as f32 + roll(0.0, 1.0), iz as f32 + roll(0.0, 1.0));
            if x.abs() > half[0] || z.abs() > half[1] {
                continue;
            }
            // Mostly pebbles. Nothing is tall enough to look like it should block the runner.
            let size = 0.045 + 0.22 * roll(0.0, 1.0).powi(4);
            let squash = roll(0.5, 0.8);
            let tone = roll(0.75, 1.2);
            let (s, c) = roll(0.0, std::f32::consts::TAU).sin_cos();
            let y = game.terrain_height_at(x, z) + size * squash * 0.25;
            // A cube with its corners pulled in unevenly, faceted like split rock.
            let mut hull = [[0.0; 3]; 14];
            for (i, p) in hull.iter_mut().enumerate() {
                let dir = if i < 8 {
                    [0, 1, 2].map(|k| if i >> k & 1 == 0 { -0.577 } else { 0.577 })
                } else {
                    let axis = (i - 8) / 2;
                    let sign = if i % 2 == 0 { -1.0 } else { 1.0 };
                    [0, 1, 2].map(|k| if k == axis { sign } else { 0.0 })
                };
                let r = size * roll(0.72, 1.12);
                let [lx, ly, lz] = dir.map(|v| v * r);
                *p = [x + lx * c - lz * s, y + ly * squash, z + lx * s + lz * c];
            }
            for (axis, sign) in (0..6).map(|f| (f / 2, f % 2)) {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let corner = |a: usize, b: usize| (sign << axis) | (a << u) | (b << v);
                let rim = [corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1)];
                for i in 0..4 {
                    let tri = [
                        hull[8 + axis * 2 + sign],
                        hull[rim[i]],
                        hull[rim[(i + 1) % 4]],
                    ];
                    let edge = |q: Vec3| -> Vec3 { std::array::from_fn(|k| q[k] - tri[0][k]) };
                    let mut n = norm3(cross3(edge(tri[1]), edge(tri[2])), [0.0, 1.0, 0.0]);
                    if sign == 0 && n[axis] > 0.0 || sign == 1 && n[axis] < 0.0 {
                        // Yaw turns the axes, so orient against the stone's centre instead.
                        let out = [tri[0][0] - x, tri[0][1] - y, tri[0][2] - z];
                        if n[0] * out[0] + n[1] * out[1] + n[2] * out[2] < 0.0 {
                            n = n.map(|v| -v);
                        }
                    }
                    for p in tri {
                        mesh.indices.push(mesh.vertices.len() as u32);
                        mesh.vertices
                            .push(Vertex::new(p, n).with_color(look.stone.map(|v| v * tone)));
                    }
                }
            }
        }
    }
    mesh
}

fn scatter_grass(
    game: &PlayableGame,
    look: &Look,
    lo: f32,
    span: f32,
    map: &GroundMap,
) -> Vec<Blade> {
    let mut rng = SplitMix64::new(game.biome_theme.canopy_seed ^ 0x4752_4153);
    let mut blades = Vec::new();
    let [size_x, size_z] = map.size;
    for _ in 0..(look.grass_density * size_x * size_z) as usize {
        let mut roll = || rng.next_f64_unit() as f32;
        let (x, z) = (roll() * size_x - size_x * 0.5, roll() * size_z - size_z * 0.5);
        let (keep, yaw, tall, lean, tint) = (roll(), roll(), roll(), roll(), roll());
        // Meadows and bare patches a few metres across.
        let patch = 0.55
            + 0.30 * (x * 0.61 + 1.7 * (z * 0.37).sin()).sin()
            + 0.30 * (z * 0.53 - 1.3 * (x * 0.29).cos()).cos();
        let y = game.terrain_height_at(x, z);
        let slope = 1.0 - map.normal(x, z)[1];
        let altitude = (y - lo) / span;
        let fits = ((look.grass_line - altitude) * 8.0).clamp(0.0, 1.0)
            * ((0.20 - slope) * 12.0).clamp(0.0, 1.0);
        let clear = game
            .props
            .iter()
            .all(|p| (x - p.pos[0]).powi(2) + (z - p.pos[2]).powi(2) > (0.8 * p.radius).powi(2));
        if keep > patch * fits || !clear {
            continue;
        }
        let height = (0.25 + 0.75 * tall * tall) * (0.55 + 0.45 * patch.clamp(0.0, 1.0));
        // Higher ground is drier.
        let dry = (altitude * 0.9 + tint * 0.5 - 0.25).clamp(0.0, 1.0) * 0.75;
        let straw = [0.42, 0.30, 0.10];
        blades.push(Blade {
            root: [x, y - 0.02, z],
            yaw: yaw * std::f32::consts::TAU,
            height: 0.10 + 0.34 * height,
            lean: 2.0 * lean - 1.0,
            color: std::array::from_fn(|k| {
                let tip = look.grass_tip[k];
                (tip + (straw[k] - tip) * dry) * (0.55 + 0.6 * tint)
            }),
        });
    }
    blades
}

/// Four corners of a flat face as two triangles.
pub(super) fn quad(out: &mut Vec<Vertex>, p: [Vec3; 4], normal: Vec3, color: Vec3) {
    out.extend([0, 1, 2, 0, 2, 3].map(|i| Vertex::new(p[i], normal).with_color(color)));
}

fn unindexed(vertices: Vec<Vertex>) -> Mesh {
    Mesh {
        indices: (0..vertices.len() as u32).collect(),
        vertices,
    }
}

/// The patrol drone at the origin, facing -Z: its shell and its lights.
fn drone() -> [Mesh; 2] {
    let (mut shell, mut lights) = (Vec::new(), Vec::new());
    let mut rig = Rig {
        origin: [0.0; 3],
        facing: (0.0, 1.0),
        emit: |p, n, finish| match finish {
            Finish::Glow(color) => quad(&mut lights, p, n, linear(color)),
            Finish::Lit(color) => quad(&mut shell, p, n, paint(color)),
            Finish::Painted(_) => {}
        },
    };
    let hull = Finish::Lit([0.24, 0.27, 0.33]);
    let trim = Finish::Lit([0.78, 0.20, 0.16]);
    let glow = Finish::Glow(ALERT);
    let waist = Ring([0.0, 0.02, 0.0], 0.62, 0.72);
    let deck = Ring([0.0, 0.20, -0.06], 0.44, 0.50);
    rig.solid(
        Ring([0.0, -0.26, 0.0], 0.34, 0.44),
        Ring([0.0, -0.03, 0.0], 0.60, 0.70),
        hull,
    );
    rig.solid(Ring([0.0, -0.03, 0.0], 0.585, 0.685), waist, glow);
    rig.solid(waist, deck, hull);
    rig.solid(deck, Ring([0.0, 0.30, -0.10], 0.20, 0.26), trim);
    // Forward sensor, with a brow to shade it.
    rig.solid(
        Ring([0.0, 0.04, 0.60], 0.20, 0.10),
        Ring([0.0, 0.14, 0.52], 0.17, 0.10),
        glow,
    );
    rig.solid(
        Ring([0.0, 0.14, 0.54], 0.25, 0.15),
        Ring([0.0, 0.20, 0.42], 0.22, 0.14),
        Finish::Lit(PLATE_TINT),
    );
    for side in [-1.0_f32, 1.0] {
        let pod = Ring([side * 0.84, 0.06, -0.04], 0.17, 0.40);
        rig.solid(
            Ring([side * 0.66, -0.02, -0.04], 0.16, 0.12),
            Ring([side * 0.66, 0.05, -0.04], 0.16, 0.12),
            Finish::Lit(PLATE_TINT),
        );
        rig.solid(Ring([side * 0.84, -0.12, -0.04], 0.13, 0.32), pod, trim);
        rig.solid(pod, Ring([side * 0.84, 0.14, -0.08], 0.09, 0.26), hull);
        rig.solid(
            Ring([side * 0.84, -0.16, -0.04], 0.08, 0.24),
            Ring([side * 0.84, -0.12, -0.04], 0.10, 0.28),
            glow,
        );
    }
    rig.solid(
        Ring([0.0, 0.30, -0.18], 0.018, 0.018),
        Ring([0.0, 0.62, -0.26], 0.010, 0.010),
        Finish::Lit(PLATE_TINT),
    );
    rig.solid(
        Ring([0.0, 0.62, -0.26], 0.032, 0.032),
        Ring([0.0, 0.68, -0.26], 0.018, 0.018),
        Finish::Glow(BEACON),
    );
    [unindexed(shell), unindexed(lights)]
}

/// The campaign pickup, brighter towards its tips and its waist.
fn gem() -> Mesh {
    let points = jewel::vertices(0.0);
    let mut out = Vec::new();
    for facet in jewel::facets() {
        let local = facet.map(|i| points[i]);
        let n = jewel::outward(local);
        for p in local {
            let rim = (p[0].hypot(p[2]) / 0.62).powi(3) * 0.35 + (p[1].abs() - 0.5).max(0.0);
            let glow = 0.22 + rim.min(0.78);
            out.push(Vertex::new(p, n).with_color([glow; 3]));
        }
    }
    unindexed(out)
}

/// One metre from the centre to every point.
fn octahedron() -> Mesh {
    let mut out = Vec::new();
    for i in 0..8 {
        let sign = [0, 1, 2].map(|k| if i >> k & 1 == 0 { 1.0 } else { -1.0 });
        let tri: [Vec3; 3] = std::array::from_fn(|k| {
            let mut p = [0.0; 3];
            p[k] = sign[k];
            p
        });
        let n = norm3(sign, [0.0, 1.0, 0.0]);
        out.extend(tri.map(|p| Vertex::new(p, n)));
    }
    unindexed(out)
}

#[cfg(test)]
mod tests {
    use super::super::super::{LevelBiome, builtin_campaign_levels};
    use super::*;
    use live_link::level::{PlayableLevel, TerrainHeightfield};

    #[test]
    fn every_level_becomes_a_world_on_its_collision_surface() {
        for level in &builtin_campaign_levels() {
            stands_on_its_ground(level, [48.0, 48.0]);
        }
    }

    #[test]
    fn a_rectangular_map_keeps_its_shape() {
        for size in [[96.0, 31.0], [12.5, 96.0]] {
            let mut level = builtin_campaign_levels()[0].clone();
            level.entities.clear();
            // A gentle slope with one bump.
            level.heightfield = Some(TerrainHeightfield {
                ncols: 3,
                nrows: 3,
                heights: vec![0.0, 0.1, 0.2, 0.1, 0.3, 0.3, 0.2, 0.3, 0.4],
            });
            [level.terrain_world_size, _] = size;
            level.terrain_world_size_z = Some(size[1]);
            stands_on_its_ground(&level, size.map(|v| v * 0.5));
        }
    }

    fn stands_on_its_ground(level: &PlayableLevel, half: [f32; 2]) {
        let game = PlayableGame::from_level(Some(level), false);
        let (world, lo) = world(&game, &Look::new(&game.biome_theme));
        let mut reach = [0.0_f32; 2];
        for v in &world.meshes[STATIC as usize].vertices {
            let [x, y, z] = v.position;
            reach = [reach[0].max(x.abs()), reach[1].max(z.abs())];
            assert!((y - game.terrain_height_at(x, z)).abs() < 1e-3);
            assert!(y >= lo - 1e-3 && v.normal[1] > 0.3 && (0.0..=1.0).contains(&v.openness));
        }
        assert!((0..2).all(|k| (reach[k] - half[k]).abs() < 1e-3), "{reach:?}");
        for blade in &world.grass {
            let [x, y, z] = blade.root;
            assert!(x.abs() <= half[0] && z.abs() <= half[1]);
            assert!((y - game.terrain_height_at(x, z)).abs() < 0.05);
        }
        let bare = game.biome_theme.biome == LevelBiome::Volcanic;
        assert_eq!(world.grass.is_empty(), bare);
        assert!(world.instances.len() >= 4);
        // Everything the runner has to reach is on the ground.
        assert!(!game.crystals.is_empty() && !game.drones.is_empty());
        for at in game.crystals.iter().map(|c| c.pos) {
            assert!(at[0].abs() < half[0] && at[2].abs() < half[1], "{at:?}");
        }
        for drone in &game.drones {
            for &(c, r) in &drone.waypoints {
                let [x, z] = super::super::super::cell_to_world(c, r);
                assert!(x.abs() < half[0] + 1.5 && z.abs() < half[1] + 1.5);
            }
        }
    }
}
