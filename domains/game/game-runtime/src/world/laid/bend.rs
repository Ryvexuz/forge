//! Models that are bent like a path, one after the other: fences, rails, walls, pipes.
//!
//! A model goes from its farthest point along Z to its nearest, and that stretch becomes one step
//! along the path. Triangles are cut where the path bends, so that also a plain box follows it.

use std::collections::HashMap;

use foundation::quat::DQuat;
use foundation::vec::DVec3;
use live_link::curve::Spot;
use live_link::level_document::PathRow;
use scene::gltf::{GlbDocument, GlbPrimitive};

use super::{Lane, no_points, one_mesh};

/// Metres that something straight is away from the path at most.
const OFF: f64 = 0.02;
/// Metres between two looks at the ground.
const ON_GROUND: f64 = 1.0;
/// Triangles of one model that is made of bent ones.
const MOST_TRIANGLES: usize = 4_000_000;

/// A box whose corners count up along X, then Y, then along the path. That goes to -Z, so what is
/// first along it is the back.
const BLOCK: [[u32; 3]; 12] = [
    [0, 1, 3],
    [0, 3, 2],
    [4, 6, 7],
    [4, 7, 5],
    [0, 4, 5],
    [0, 5, 1],
    [2, 3, 7],
    [2, 7, 6],
    [0, 2, 6],
    [0, 6, 4],
    [1, 5, 7],
    [1, 7, 3],
];

/// So many copies of a model in a row, from `start` on.
pub struct Bent<'a> {
    pub lane: &'a Lane,
    pub row: &'a PathRow,
    pub start: f64,
    pub step: f64,
    pub count: usize,
}

/// A place of the path with the axes that the model has there.
struct Stop {
    along: f64,
    at: DVec3,
    /// Longer at a corner, where the sides reach further.
    right: DVec3,
    up: DVec3,
    forward: DVec3,
}

/// Everything there is about a point of a model. `at` is across, up and metres along the path.
#[derive(Clone, Copy)]
struct Corner {
    at: DVec3,
    normal: DVec3,
    uv: [[f32; 2]; 2],
    color: [f32; 4],
    tangent: [f32; 4],
}

impl Corner {
    fn between(&self, other: &Self, part: f64) -> Self {
        fn mix<const N: usize>(a: [f32; N], b: [f32; N], part: f64) -> [f32; N] {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part as f32)
        }
        Self {
            at: self.at.lerp(other.at, part),
            normal: self.normal.lerp(other.normal, part),
            uv: std::array::from_fn(|i| mix(self.uv[i], other.uv[i], part)),
            color: mix(self.color, other.color, part),
            tangent: mix(self.tangent, other.tangent, part),
        }
    }
}

/// What a part says about its points besides where they are.
#[derive(Clone, Copy)]
struct Says {
    normals: bool,
    uv: [bool; 2],
    colors: bool,
    tangents: bool,
}

/// The model as it is before it is bent: turned, sized, and from 0 to 1 along Z.
struct Straight {
    corners: Vec<Corner>,
    triangles: Vec<[u32; 3]>,
    material: Option<usize>,
    says: Says,
}

impl Bent<'_> {
    pub fn of(&self, model: &GlbDocument, middle: DVec3) -> Result<GlbDocument, String> {
        let mut out = self.bend(self.straight(model)?, middle)?;
        out.materials.clone_from(&model.materials);
        out.textures.clone_from(&model.textures);
        out.samplers.clone_from(&model.samplers);
        out.images.clone_from(&model.images);
        Ok(out)
    }

    /// The boxes around the models, bent like them.
    pub fn block(&self, model: &GlbDocument, middle: DVec3) -> Result<GlbDocument, String> {
        let parts = self.straight(model)?;
        let corners = parts.iter().flat_map(|part| &part.corners);
        let endless = DVec3::splat(f64::INFINITY);
        let (low, high) = corners.fold((endless, -endless), |(low, high), corner| {
            (low.min(corner.at), high.max(corner.at))
        });
        let corner = |index: usize| Corner {
            at: DVec3::new(
                if index & 1 == 0 { low.x } else { high.x },
                if index & 2 == 0 { low.y } else { high.y },
                if index & 4 == 0 { low.z } else { high.z },
            ),
            normal: DVec3::ZERO,
            uv: [[0.0; 2]; 2],
            color: [1.0; 4],
            tangent: [0.0; 4],
        };
        let block = Straight {
            corners: (0..8).map(corner).collect(),
            triangles: BLOCK.to_vec(),
            material: None,
            says: Says {
                normals: false,
                uv: [false; 2],
                colors: false,
                tangents: false,
            },
        };
        self.bend(vec![block], middle)
    }

    fn bend(&self, parts: Vec<Straight>, middle: DVec3) -> Result<GlbDocument, String> {
        let triangles: usize = parts.iter().map(|part| part.triangles.len()).sum();
        if triangles * self.count > MOST_TRIANGLES {
            return Err(format!(
                "{} of them in a row have {} triangles, at most {MOST_TRIANGLES} can bend together",
                self.count,
                triangles * self.count
            ));
        }
        let stops = self.stops()?;
        let bent = parts.into_iter().map(|part| {
            let mut out = Bending {
                stops: &stops,
                middle,
                corners: Vec::new(),
                triangles: Vec::new(),
                cuts: HashMap::new(),
            };
            for n in 0..self.count {
                let from = self.start + n as f64 * self.step;
                out.add(&part, from, self.step);
            }
            out.finish(part.material, part.says)
        });
        Ok(one_mesh(bent.collect(), Vec::new()))
    }

    fn straight(&self, model: &GlbDocument) -> Result<Vec<Straight>, String> {
        let turn = DQuat::from_axis_angle(DVec3::Y, f64::from(self.row.turn).to_radians());
        let size = f64::from(self.row.size);
        let mut out = Vec::new();
        for (node, shown) in model.nodes.iter().zip(&model.shown) {
            let mesh = node.mesh.and_then(|mesh| model.meshes.get(mesh));
            let Some(mesh) = mesh.filter(|_| *shown) else {
                continue;
            };
            let place = |v: [f32; 3], w: f64| {
                let [x, y, z] = v.map(f64::from);
                if node.skin.is_some() {
                    return turn.rotate_vec(DVec3::new(x, y, z));
                }
                let row = |row: usize| {
                    let m = &node.world_matrix[row];
                    m[0] * x + m[1] * y + m[2] * z + m[3] * w
                };
                turn.rotate_vec(DVec3::new(row(0), row(1), row(2)))
            };
            // Normals stay square to a surface that is stretched, and what is mirrored shows its
            // other side.
            let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|v| place(v, 0.0));
            let [x, y, z] = axes;
            let mirrored = x.cross(y).dot(z) < 0.0;
            let side = if mirrored { -1.0 } else { 1.0 };
            let normal = |v: [f32; 3]| {
                let [a, b, c] = v.map(|v| f64::from(v) * side);
                y.cross(z) * a + z.cross(x) * b + x.cross(y) * c
            };
            for part in &mesh.primitives {
                let corner = |index: usize| {
                    let get = |set: &Vec<[f32; 2]>| set.get(index).copied().unwrap_or_default();
                    let tangent = part.tangents.get(index).copied().unwrap_or_default();
                    let [tx, ty, tz, w] = tangent;
                    let [tx, ty, tz] = (place([tx, ty, tz], 0.0) * size).to_f32_array();
                    Corner {
                        at: place(part.positions[index], 1.0) * size,
                        normal: part.normals.get(index).map_or(DVec3::ZERO, |v| normal(*v)),
                        uv: [get(&part.texcoords), get(&part.texcoords_1)],
                        color: part.colors.get(index).copied().unwrap_or([1.0; 4]),
                        tangent: [tx, ty, tz, w * side as f32],
                    }
                };
                let triangles = part.indices.as_chunks::<3>().0.iter();
                out.push(Straight {
                    corners: (0..part.positions.len()).map(corner).collect(),
                    triangles: triangles
                        .map(|&[a, b, c]| if mirrored { [a, c, b] } else { [a, b, c] })
                        .collect(),
                    material: part.material,
                    says: Says {
                        normals: !part.normals.is_empty(),
                        uv: [&part.texcoords, &part.texcoords_1].map(|set| !set.is_empty()),
                        colors: !part.colors.is_empty(),
                        tangents: !part.tangents.is_empty(),
                    },
                });
            }
        }
        let depths = out.iter().flat_map(|part| &part.corners);
        let depths = depths.map(|corner| corner.at.z);
        let (near, far) = depths.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), z| {
            (low.min(z), high.max(z))
        });
        let deep = far - near;
        if deep.is_nan() || deep <= 1e-6 {
            return Err("it has no length along Z that could bend".to_owned());
        }
        for corner in out.iter_mut().flat_map(|part| &mut part.corners) {
            corner.at.z = (far - corner.at.z) / deep;
            // Stretched as long as a step, its surfaces turn the other way.
            corner.normal.z *= deep / self.step;
            corner.tangent[2] *= (self.step / deep) as f32;
        }
        Ok(out)
    }

    fn stops(&self) -> Result<Vec<Stop>, String> {
        let end = self.start + self.count as f64 * self.step;
        let longest = if self.row.ground { ON_GROUND } else { f64::MAX };
        let spots = self.lane.way.spots(self.start, end, longest, OFF);
        let stop = |spot: Spot| {
            let plain = self.lane.way.spot(spot.along).width;
            let sides = spot.right * (spot.width / plain.max(1e-9));
            let mut at = spot.at + sides * f64::from(self.row.side);
            if self.row.ground {
                at.y = self.lane.relief.height(at.x, at.z)?;
            }
            let up = match self.row.ground || self.row.upright {
                true => DVec3::Y,
                false => spot.up(),
            };
            Ok(Stop {
                along: spot.along,
                at: at + up * f64::from(self.row.up),
                right: sides,
                up,
                forward: spot.forward,
            })
        };
        spots.into_iter().map(stop).collect()
    }
}

/// One part of a model while it is bent.
struct Bending<'a> {
    stops: &'a [Stop],
    middle: DVec3,
    corners: Vec<Corner>,
    triangles: Vec<[u32; 3]>,
    /// Where an edge has been cut already, so that both of its triangles meet there.
    cuts: HashMap<(u32, u32, usize), u32>,
}

impl Bending<'_> {
    fn add(&mut self, part: &Straight, from: f64, step: f64) {
        let first = self.corners.len() as u32;
        self.corners.extend(part.corners.iter().map(|corner| {
            let mut corner = *corner;
            corner.at.z = from + corner.at.z * step;
            corner
        }));
        for corners in &part.triangles {
            self.cut(corners.map(|corner| first + corner));
        }
    }

    /// Adds a triangle in pieces that each lie between two stops.
    fn cut(&mut self, triangle: [u32; 3]) {
        let mut open = vec![triangle];
        while let Some(triangle) = open.pop() {
            let depths = triangle.map(|corner| self.corners[corner as usize].at.z);
            let low = depths.into_iter().fold(f64::INFINITY, f64::min);
            let high = depths.into_iter().fold(f64::NEG_INFINITY, f64::max);
            let next = self.stops.partition_point(|stop| stop.along <= low + 1e-6);
            let plane = self.stops.get(next).map(|stop| stop.along);
            let Some(plane) = plane.filter(|plane| *plane < high - 1e-6) else {
                self.triangles.push(triangle);
                continue;
            };
            // Turned so that the first corner is alone on its side.
            let behind = depths.map(|depth| depth > plane);
            let alone = (0..3).find(|i| {
                let others = [behind[(i + 1) % 3], behind[(i + 2) % 3]];
                others[0] == others[1] && behind[*i] != others[0]
            });
            let Some(alone) = alone else {
                self.triangles.push(triangle);
                continue;
            };
            let [a, b, c] = std::array::from_fn(|i| triangle[(alone + i) % 3]);
            let (ab, ac) = (
                self.on_edge(a, b, next, plane),
                self.on_edge(a, c, next, plane),
            );
            let pieces = [[a, ab, ac], [ab, b, ac], [b, c, ac]];
            open.extend(
                pieces
                    .into_iter()
                    .filter(|[a, b, c]| a != b && b != c && a != c),
            );
        }
    }

    fn on_edge(&mut self, a: u32, b: u32, stop: usize, plane: f64) -> u32 {
        let key = (a.min(b), a.max(b), stop);
        if let Some(known) = self.cuts.get(&key) {
            return *known;
        }
        let [from, to] = [key.0, key.1].map(|corner| self.corners[corner as usize]);
        let part = ((plane - from.at.z) / (to.at.z - from.at.z)).clamp(0.0, 1.0);
        let index = if part <= 1e-9 {
            key.0
        } else if part >= 1.0 - 1e-9 {
            key.1
        } else {
            let mut corner = from.between(&to, part);
            corner.at.z = plane;
            self.corners.push(corner);
            self.corners.len() as u32 - 1
        };
        self.cuts.insert(key, index);
        index
    }

    /// Brings all corners to the path.
    fn finish(self, material: Option<usize>, says: Says) -> GlbPrimitive {
        let mut part = no_points(material);
        for corner in &self.corners {
            let after = self.stops.partition_point(|stop| stop.along < corner.at.z);
            let after = after.clamp(1, self.stops.len() - 1);
            let (a, b) = (&self.stops[after - 1], &self.stops[after]);
            let way = b.along - a.along;
            let share = match way > 0.0 {
                true => ((corner.at.z - a.along) / way).clamp(0.0, 1.0),
                false => 0.0,
            };
            let (right, up) = (a.right.lerp(b.right, share), a.up.lerp(b.up, share));
            let forward = a.forward.lerp(b.forward, share);
            let at = a.at.lerp(b.at, share) + right * corner.at.x + up * corner.at.y;
            part.positions.push((at - self.middle).to_f32_array());
            let level = right.try_normalize(1e-9).unwrap_or(DVec3::X);
            let turned = |v: DVec3| level * v.x + up * v.y - forward * v.z;
            if says.normals {
                let normal = turned(corner.normal).try_normalize(1e-12);
                part.normals.push(normal.unwrap_or(up).to_f32_array());
            }
            if says.tangents {
                let [x, y, z, w] = corner.tangent;
                let tangent = turned(DVec3::from_f32_array([x, y, z])).try_normalize(1e-12);
                let [x, y, z] = tangent.unwrap_or(level).to_f32_array();
                part.tangents
                    .push([x, y, z, if w < 0.0 { -1.0 } else { 1.0 }]);
            }
            for (list, (uv, has)) in [&mut part.texcoords, &mut part.texcoords_1]
                .into_iter()
                .zip(corner.uv.iter().zip(says.uv))
            {
                list.extend(has.then_some(*uv));
            }
            if says.colors {
                part.colors.push(corner.color);
            }
        }
        part.indices = self.triangles.into_iter().flatten().collect();
        part
    }
}
