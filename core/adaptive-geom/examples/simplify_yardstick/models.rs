//! What is measured: models of our games, a cliff that is made here, and one that was broken on purpose.
//! There is no scanned person among our models. The scans are of wood and stone.
use scene::gltf::{GlbAlphaMode, GlbDocument, import_gltf_file};
use std::path::{Path, PathBuf};

pub type V3 = [f32; 3];

pub fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|k| a[k] - b[k])
}
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn unit(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 0.0 {
        a.map(|v| v / l)
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub at: V3,
    pub normal: V3,
    pub uv: [f32; 2],
    pub color: V3,
    pub joints: [u16; 4],
    pub weights: [f32; 4],
    /// Which material it has.
    pub part: u32,
}

/// A picture in all its sizes, each half as wide as the one before.
#[derive(Default)]
pub struct Texture {
    pub levels: Vec<(u32, u32, Vec<[f32; 4]>)>,
}

impl Texture {
    fn new(width: u32, height: u32, texels: Vec<[f32; 4]>) -> Self {
        let mut levels = vec![(width, height, texels)];
        while levels.last().is_some_and(|(w, h, _)| *w > 1 && *h > 1) {
            let (w, h, from) = levels.last().expect("one");
            let (half_w, half_h) = (w / 2, h / 2);
            let mut to = Vec::with_capacity((half_w * half_h) as usize);
            for y in 0..half_h {
                for x in 0..half_w {
                    let at = |i: u32, j: u32| from[((2 * y + j) * w + 2 * x + i) as usize];
                    let four = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                    to.push(std::array::from_fn(|k| {
                        four.iter().map(|t| t[k]).sum::<f32>() * 0.25
                    }));
                }
            }
            levels.push((half_w, half_h, to));
        }
        Self { levels }
    }
}

pub struct Look {
    pub color: [f32; 4],
    pub texture: Option<Texture>,
    pub cutoff: Option<f32>,
    /// Whether its triangles are drawn from behind too.
    pub both_sides: bool,
}

/// A model, all of its materials in one list of triangles, with a radius of one.
pub struct Shape {
    pub name: String,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub looks: Vec<Look>,
    /// Where each joint takes the model in another pose, as rows. Empty without joints.
    pub pose: Vec<[[f32; 4]; 3]>,
}

/// Every case by name.
pub const ALL: [&str; 10] = [
    "worker", "furnace", "house", "trunk", "boulder", "shrub", "fir", "nettles", "broken", "cliff",
];

pub fn load(name: &str) -> Result<Shape, String> {
    let games =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/game/game-runtime/examples");
    let (known, file, mesh) = match name {
        // A figure with joints and nine materials.
        "worker" => ("worker", "foundry/models/worker_3.glb", 0),
        // Hard edges, many materials.
        "furnace" => ("furnace", "foundry/models/furnace.glb", 0),
        // Hard edges only, colours instead of pictures.
        "house" => ("house", "ferry/models/ferry_house.glb", 0),
        // Scanned, one picture.
        "trunk" => ("trunk", "wood/models/trunk.glb", 0),
        // Scanned, more vertices than triangles because of its seams.
        "boulder" => ("boulder", "wood/models/stone_low.glb", 0),
        "shrub" => ("shrub", "wood/models/shrub_a.glb", 0),
        "fir" => ("fir", "wood/models/fir_a.glb", 0),
        "nettles" => ("nettles", "wood/models/nettles.glb", 0),
        "broken" => ("broken", "wood/models/stump.glb", 0),
        "cliff" => return Ok(cliff(1000)),
        // Any other, to see whether what was tried on these holds for those too.
        file if file.ends_with(".glb") => {
            let name = file.rsplit('/').next().unwrap_or(file);
            (name.trim_end_matches(".glb"), file, 0)
        }
        // A part of a scene, with all of its meshes.
        file if file.ends_with(".gltf") => {
            let name = file.rsplit('/').next().unwrap_or(file);
            return read(name.trim_end_matches(".gltf"), &games.join(file), None);
        }
        _ => return Err(format!("no case {name}, there are {ALL:?}")),
    };
    let mut shape = read(known, &games.join(file), Some(mesh))?;
    if name == "broken" {
        damage(&mut shape);
    }
    Ok(shape)
}

/// One mesh of a file, or all of them as they are, without where each is in its scene.
fn read(name: &str, file: &PathBuf, mesh: Option<usize>) -> Result<Shape, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let beside = file.parent().unwrap_or(Path::new("")).to_owned();
    let open = |uri: &str| std::fs::read(beside.join(uri)).map_err(|e| format!("{uri}: {e}"));
    let document = import_gltf_file(&bytes, open).map_err(|e| format!("{e:?}"))?;
    let mut out = Shape {
        name: name.to_owned(),
        vertices: Vec::new(),
        indices: Vec::new(),
        looks: Vec::new(),
        pose: Vec::new(),
    };
    let meshes =
        (document.meshes.iter().enumerate()).filter(|(i, _)| mesh.is_none_or(|own| own == *i));
    for primitive in meshes.flat_map(|(_, mesh)| &mesh.primitives) {
        let first = out.vertices.len() as u32;
        let part = out.looks.len() as u32;
        let material = primitive.material.map(|m| &document.materials[m]);
        let picture = material.and_then(|m| m.base_color_texture.as_ref());
        let moved = |[u, v]: [f32; 2]| {
            let Some(t) = picture.map(|p| p.transform) else {
                return [u, v];
            };
            let (sin, cos) = t.rotation.sin_cos();
            let (x, y) = (u * t.scale[0], v * t.scale[1]);
            [
                cos * x + sin * y + t.offset[0],
                cos * y - sin * x + t.offset[1],
            ]
        };
        for (i, at) in primitive.positions.iter().enumerate() {
            let weights = primitive.weights.get(i).copied().unwrap_or([0.0; 4]);
            let color = primitive.colors.get(i).copied().unwrap_or([1.0; 4]);
            out.vertices.push(Vertex {
                at: *at,
                normal: primitive
                    .normals
                    .get(i)
                    .copied()
                    .map_or([0.0, 1.0, 0.0], unit),
                uv: primitive.texcoords.get(i).copied().map_or([0.0; 2], moved),
                color: [color[0], color[1], color[2]],
                joints: primitive.joints.get(i).copied().unwrap_or([0; 4]),
                weights,
                part,
            });
        }
        out.indices
            .extend(primitive.indices.iter().map(|i| i + first));
        let texture = match picture.and_then(|t| document.textures.get(t.index).copied().flatten())
        {
            Some(image) => {
                let bytes = document.images[image].data.read();
                match decode(&bytes.map_err(|e| e.to_string())?) {
                    Ok(texture) => Some(texture),
                    // Parts of scenes may have packed pictures, and are looked at without.
                    Err(_) if mesh.is_none() => None,
                    Err(error) => return Err(error),
                }
            }
            None => None,
        };
        out.looks.push(Look {
            color: material.map_or([1.0; 4], |m| m.base_color_factor),
            texture,
            both_sides: material.is_some_and(|m| m.double_sided),
            cutoff: material
                .filter(|m| m.alpha_mode == GlbAlphaMode::Mask)
                .map(|m| m.alpha_cutoff),
        });
    }
    out.pose = mesh.map_or(Vec::new(), |mesh| pose(&document, mesh));
    settle(&mut out);
    Ok(out)
}

/// Bytes of the texels as light, with their share of the surface as it is.
fn decode(file: &[u8]) -> Result<Texture, String> {
    let image = image::load_from_memory(file).map_err(|e| e.to_string())?;
    // As large as it can be seen in these pictures.
    let image = if image.width() > 1024 {
        image.resize_exact(
            1024,
            1024 * image.height() / image.width(),
            image::imageops::Triangle,
        )
    } else {
        image
    };
    let image = image.to_rgba8();
    let texel = |p: &image::Rgba<u8>| {
        let [r, g, b, a] = p.0.map(|v| f32::from(v) / 255.0);
        [r * r, g * g, b * b, a]
    };
    Ok(Texture::new(
        image.width(),
        image.height(),
        image.pixels().map(texel).collect(),
    ))
}

type Rows = [[f64; 4]; 4];

fn times(a: &Rows, b: &Rows) -> Rows {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

/// Every joint turned a little, each about another axis: a bend in every place that can bend.
fn pose(document: &GlbDocument, mesh: usize) -> Vec<[[f32; 4]; 3]> {
    let Some(node) = document.nodes.iter().find(|n| n.mesh == Some(mesh)) else {
        return Vec::new();
    };
    let Some(skin) = node.skin.map(|s| &document.skins[s]) else {
        return Vec::new();
    };
    let mut world: Vec<Option<Rows>> = vec![None; document.nodes.len()];
    fn find(
        document: &GlbDocument,
        world: &mut [Option<Rows>],
        joints: &[usize],
        at: usize,
    ) -> Rows {
        if let Some(known) = world[at] {
            return known;
        }
        let node = &document.nodes[at];
        let mut own = node.local_matrix;
        if let Some(k) = joints.iter().position(|j| *j == at) {
            let (sin, cos) = 0.35_f64.sin_cos();
            let (a, b) = ((k + 1) % 3, (k + 2) % 3);
            let mut turn: Rows =
                std::array::from_fn(|i| std::array::from_fn(|j| f64::from(i == j)));
            (turn[a][a], turn[a][b], turn[b][a], turn[b][b]) = (cos, -sin, sin, cos);
            own = times(&own, &turn);
        }
        let out = match node.parent {
            Some(parent) => times(&find(document, world, joints, parent), &own),
            None => own,
        };
        world[at] = Some(out);
        out
    }
    let joints = skin.joints.iter().zip(&skin.inverse_bind);
    joints
        .map(|(joint, bind)| {
            let all = times(&find(document, &mut world, &skin.joints, *joint), bind);
            std::array::from_fn(|i| all[i].map(|v| v as f32))
        })
        .collect()
}

impl Shape {
    /// Where the vertices are in the other pose.
    pub fn posed(&self, vertices: &[Vertex]) -> Vec<Vertex> {
        let place = |v: &Vertex| {
            let mut out = Vertex {
                at: [0.0; 3],
                normal: [0.0; 3],
                ..*v
            };
            let sum: f32 = v.weights.iter().sum();
            for (joint, weight) in v.joints.iter().zip(v.weights) {
                let rows = &self.pose[usize::from(*joint)];
                for k in 0..3 {
                    let [x, y, z, w] = rows[k];
                    out.at[k] += weight / sum * (dot([x, y, z], v.at) + w);
                    out.normal[k] += weight * dot([x, y, z], v.normal);
                }
            }
            out.normal = unit(out.normal);
            out
        };
        vertices.iter().map(place).collect()
    }
}

/// Moves it to the middle and makes it as large as a ball with a radius of one.
fn settle(shape: &mut Shape) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for i in &shape.indices {
        let at = shape.vertices[*i as usize].at;
        for k in 0..3 {
            lo[k] = lo[k].min(at[k]);
            hi[k] = hi[k].max(at[k]);
        }
    }
    let middle: V3 = std::array::from_fn(|k| (lo[k] + hi[k]) * 0.5);
    let far = |i: &u32| {
        let away = sub(shape.vertices[*i as usize].at, middle);
        dot(away, away)
    };
    let radius = shape.indices.iter().map(far).fold(0.0, f32::max).sqrt();
    for v in &mut shape.vertices {
        v.at = sub(v.at, middle).map(|c| c / radius);
    }
    for rows in &mut shape.pose {
        for (row, own) in rows.iter_mut().zip(middle) {
            // First back to where the joint knows it, then as here.
            row[3] = (row[3] + dot([row[0], row[1], row[2]], middle) - own) / radius;
        }
    }
}

/// Numbers that look like chance and are the same every time.
pub struct Chance(pub u64);

impl Chance {
    pub fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Holes, doubled faces, faces the wrong way round, slivers, faces without any surface, fins, and seams that do not
/// quite meet.
fn damage(shape: &mut Shape) {
    let mut chance = Chance(7);
    let mut out = Vec::with_capacity(shape.indices.len());
    for t in shape.indices.as_chunks::<3>().0.to_vec() {
        let [a, b, c] = t;
        match (chance.next() * 1000.0) as u32 {
            0..20 => {}
            20..50 => out.extend([a, b, c, a, b, c]),
            50..60 => out.extend([a, b, c, a, c, b]),
            60..90 => {
                // Cut in two very near to a corner.
                let [from, to] = [a, b].map(|i| shape.vertices[i as usize]);
                let new = shape.vertices.len() as u32;
                shape.vertices.push(Vertex {
                    at: std::array::from_fn(|k| from.at[k] + (to.at[k] - from.at[k]) * 0.001),
                    ..from
                });
                out.extend([a, new, c, new, b, c]);
            }
            90..100 => out.extend([a, b, c, a, b, b]),
            100..105 => {
                let from = shape.vertices[a as usize];
                let new = shape.vertices.len() as u32;
                shape.vertices.push(Vertex {
                    at: std::array::from_fn(|k| from.at[k] + from.normal[k] * 0.02),
                    ..from
                });
                out.extend([a, b, c, a, b, new]);
            }
            105..125 => {
                let mut near = shape.vertices[a as usize];
                near.at[0] += 1e-6;
                out.extend([shape.vertices.len() as u32, b, c]);
                shape.vertices.push(near);
            }
            _ => out.extend(t),
        }
    }
    shape.indices = out;
}

fn noise(at: V3) -> f32 {
    let base = at.map(f32::floor);
    let part: V3 = std::array::from_fn(|k| {
        let t = at[k] - base[k];
        t * t * (3.0 - 2.0 * t)
    });
    let corner = |i: usize| {
        let bit = |k: usize| (i >> k & 1) as i64;
        let [x, y, z]: [i64; 3] = std::array::from_fn(|k| base[k] as i64 + bit(k));
        let seed =
            x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663) ^ z.wrapping_mul(83_492_791);
        let share: f32 = (0..3)
            .map(|k| if bit(k) == 1 { part[k] } else { 1.0 - part[k] })
            .product();
        share * (Chance(seed as u64).next() * 2.0 - 1.0)
    };
    (0..8).map(corner).sum()
}

fn layers(at: V3, count: i32) -> f32 {
    let layer = |i: i32| noise(at.map(|v| v * 2.0_f32.powi(i) + 17.0 * i as f32)) * 0.5_f32.powi(i);
    (0..count).map(layer).sum()
}

/// A rock face with ledges and overhangs, `side` squares to a side.
fn cliff(side: u32) -> Shape {
    let place = |u: f32, v: f32| -> V3 {
        let (x, y) = (u * 2.0 - 1.0, v * 1.4 - 0.7);
        let ledges = {
            let level = y * 6.0 + 0.8 * layers([x * 1.5, y, 3.0], 3);
            let (whole, part) = (level.floor(), level - level.floor());
            (whole + (part * 5.0 - 4.0).max(0.0)) / 6.0
        };
        let rough = layers([x * 4.0, y * 4.0, 0.0], 8);
        let sharp = (0.5 - layers([x * 9.0, y * 5.0, 9.0], 5).abs()).max(0.0);
        let over = 0.05 * layers([x * 3.0, y * 3.0, 21.0], 6);
        [
            x + 0.03 * layers([x * 6.0, y * 6.0, 31.0], 4),
            y + over,
            -0.5 * ledges + 0.09 * rough + 0.05 * sharp,
        ]
    };
    let step = 1.0 / side as f32;
    let rows = threads::each(side as usize + 1, |j| {
        let v = j as f32 * step;
        let one = |i: u32| {
            let u = i as f32 * step;
            let (h, k) = (0.5 * step, 0.5 * step);
            let along = sub(place(u + h, v), place(u - h, v));
            let up = sub(place(u, v + k), place(u, v - k));
            Vertex {
                at: place(u, v),
                normal: unit(cross(along, up)),
                uv: [u * 4.0, v * 3.0],
                color: [1.0; 3],
                joints: [0; 4],
                weights: [0.0; 4],
                part: 0,
            }
        };
        (0..=side).map(one).collect::<Vec<_>>()
    });
    let mut indices = Vec::with_capacity((side * side * 6) as usize);
    for j in 0..side {
        for i in 0..side {
            let a = j * (side + 1) + i;
            let (b, c, d) = (a + 1, a + side + 1, a + side + 2);
            indices.extend([a, b, d, a, d, c]);
        }
    }
    let texel = |i: u32| {
        let at = [(i % 512) as f32 / 16.0, (i / 512) as f32 / 16.0, 5.0];
        let grey = (0.28 + 0.2 * layers(at, 5)).clamp(0.02, 1.0);
        [grey, grey * 0.9, grey * 0.78, 1.0]
    };
    let mut out = Shape {
        name: "cliff".to_owned(),
        vertices: rows.into_iter().flatten().collect(),
        indices,
        looks: vec![Look {
            color: [1.0; 4],
            texture: Some(Texture::new(512, 512, (0..512 * 512).map(texel).collect())),
            cutoff: None,
            both_sides: false,
        }],
        pose: Vec::new(),
    };
    settle(&mut out);
    out
}
