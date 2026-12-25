//! Cutting a model into pieces ahead of time, level by level, and finding
//! which pieces touch.

use crate::clip::{Cut, Face, Plane, Solid, Tag};
use crate::mass_props::{self, MassProps};
use crate::mesh::{Mesh, MeshError, RepairReport, Surface, size_of};
use crate::pattern::{Cell, Cells, Pattern};
use crate::quickhull;
use crate::triangulate::triangulate;
use foundation::vec::{DVec3, Vec3};
use game_physics::Shape;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// How the whole breaks, then how each of those pieces does, and so on.
    pub levels: Vec<Pattern>,
    /// Kilograms per cubic metre.
    pub density: f32,
    /// The material slot of the faces that cutting exposes.
    pub inner_material: u32,
    /// Texture coordinates per metre on those faces.
    pub uv_scale: f32,
    /// Threads to cut on. The result is the same for any number.
    pub threads: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            levels: vec![Pattern::Voronoi {
                pieces: 16,
                seed: 1,
            }],
            density: 2400.0,
            inner_material: 1,
            uv_scale: 1.0,
            threads: 1,
        }
    }
}

/// One fragment, at any level. Its mesh and hulls are where it sits in the
/// unbroken object.
#[derive(Debug, Clone)]
pub struct Piece {
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// 0 is the whole object.
    pub level: usize,
    pub mesh: Mesh,
    pub mass: MassProps,
    /// Convex parts that together cover the piece, for collisions.
    pub hulls: Vec<Vec<Vec3>>,
}

/// Two smallest pieces that share a face.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bond {
    pub a: usize,
    pub b: usize,
    /// Shared area in square metres.
    pub area: f64,
    /// Middle of the shared area.
    pub centre: DVec3,
    /// Unit vector from `a` to `b` across the face.
    pub normal: DVec3,
    /// The level of the cut that separates them, from 1.
    pub level: usize,
}

#[derive(Debug, Clone)]
pub struct Fractured {
    /// The whole object first, then level by level.
    pub pieces: Vec<Piece>,
    /// Between pieces that have no children.
    pub bonds: Vec<Bond>,
    pub repair: RepairReport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FractureError {
    Mesh(MeshError),
    /// A pattern with no pieces, too many, or sizes that are not positive.
    Pattern,
    Density,
}

impl fmt::Display for FractureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mesh(e) => e.fmt(f),
            Self::Pattern => f.write_str("the breaking pattern cannot be used"),
            Self::Density => f.write_str("density must be a positive number"),
        }
    }
}

impl std::error::Error for FractureError {}

impl From<MeshError> for FractureError {
    fn from(e: MeshError) -> Self {
        Self::Mesh(e)
    }
}

/// Marks faces made by helper cuts that no finished piece should keep.
const HELPER: u32 = u32::MAX;

/// Triangles, each with the face it belongs to.
type Triangles = Vec<([u32; 3], u32)>;

/// One connected fragment: its faces, and triangles for them.
struct Shard {
    solid: Solid,
    triangles: Triangles,
}

impl Shard {
    fn corners(&self) -> Vec<[DVec3; 3]> {
        self.triangles
            .iter()
            .map(|(t, _)| t.map(|v| self.solid.points[v as usize]))
            .collect()
    }
}

fn signed_volume(points: &[DVec3], triangles: &[([u32; 3], u32)]) -> f64 {
    let Some(&(first, _)) = triangles.first() else {
        return 0.0;
    };
    let o = points[first[0] as usize];
    triangles
        .iter()
        .map(|(t, _)| {
            let [a, b, c] = t.map(|v| points[v as usize] - o);
            a.dot(b.cross(c))
        })
        .sum::<f64>()
        / 6.0
}

/// Triangulates a solid and takes it apart where it is not joined, keeping
/// each cavity with what surrounds it.
fn shards(solid: &Solid) -> Vec<Shard> {
    let mut triangles: Triangles = Vec::new();
    for (f, face) in solid.faces.iter().enumerate() {
        for t in triangulate(&solid.points, &face.edges, face.normal) {
            triangles.push((t, f as u32));
        }
    }
    let mut roots: Vec<u32> = (0..solid.points.len() as u32).collect();
    for &([a, b, c], _) in &triangles {
        crate::union(&mut roots, a, b);
        crate::union(&mut roots, b, c);
    }
    let mut groups: BTreeMap<u32, Triangles> = BTreeMap::new();
    for &(t, f) in &triangles {
        let root = crate::root(&mut roots, t[0]);
        groups.entry(root).or_default().push((t, f));
    }
    let mut groups: Vec<(f64, Triangles)> = groups
        .into_values()
        .map(|g| (signed_volume(&solid.points, &g), g))
        .collect();
    // Cavities join the smallest solid around them.
    let cavities: Vec<Triangles> = {
        let mut cavities = Vec::new();
        let mut i = 0;
        while i < groups.len() {
            if groups[i].0 < 0.0 {
                cavities.push(groups.remove(i).1);
            } else {
                i += 1;
            }
        }
        cavities
    };
    if !cavities.is_empty() {
        let around: Vec<Vec<[DVec3; 3]>> = groups
            .iter()
            .map(|(_, g)| {
                g.iter()
                    .map(|(t, _)| t.map(|v| solid.points[v as usize]))
                    .collect()
            })
            .collect();
        for cavity in cavities {
            let inner = solid.points[cavity[0].0[0] as usize];
            let host = (0..groups.len())
                .filter(|&i| crate::inside(&around[i], inner))
                .min_by(|&a, &b| groups[a].0.total_cmp(&groups[b].0));
            if let Some(host) = host {
                groups[host].1.extend(cavity);
            }
        }
    }
    let count = groups.len();
    groups
        .into_iter()
        .map(|(_, group)| {
            if count == 1 {
                return Shard {
                    solid: solid.clone(),
                    triangles: group,
                };
            }
            let mut mine = vec![false; solid.points.len()];
            for (t, _) in &group {
                for &v in t {
                    mine[v as usize] = true;
                }
            }
            let mut moved: Vec<u32> = vec![u32::MAX; solid.points.len()];
            let mut points = Vec::new();
            let mut place = |v: u32| {
                if moved[v as usize] == u32::MAX {
                    moved[v as usize] = points.len() as u32;
                    points.push(solid.points[v as usize]);
                }
                moved[v as usize]
            };
            let mut face_of: Vec<u32> = vec![u32::MAX; solid.faces.len()];
            let mut faces: Vec<Face> = Vec::new();
            for (f, face) in solid.faces.iter().enumerate() {
                let edges: Vec<[u32; 2]> = face
                    .edges
                    .iter()
                    .filter(|e| mine[e[0] as usize])
                    .map(|e| [place(e[0]), place(e[1])])
                    .collect();
                if !edges.is_empty() {
                    face_of[f] = faces.len() as u32;
                    faces.push(Face {
                        tag: face.tag,
                        normal: face.normal,
                        edges,
                    });
                }
            }
            let triangles = group
                .iter()
                .map(|&(t, f)| (t.map(&mut place), face_of[f as usize]))
                .collect();
            Shard {
                solid: Solid { points, faces },
                triangles,
            }
        })
        .collect()
}

/// The whole of a model, each triangle a face.
fn uncut(surface: &Surface) -> Shard {
    let faces = surface
        .triangles
        .iter()
        .enumerate()
        .map(|(t, triangle)| {
            let v = triangle.corners.map(|c| c.vertex);
            let [a, b, c] = v.map(|v| surface.points[v as usize]);
            Face {
                tag: Tag::Surface(t as u32),
                normal: (b - a).cross(c - a).try_normalize(0.0).unwrap_or(DVec3::Y),
                edges: vec![[v[0], v[1]], [v[1], v[2]], [v[2], v[0]]],
            }
        })
        .collect();
    let triangles = surface
        .triangles
        .iter()
        .enumerate()
        .map(|(t, triangle)| (triangle.corners.map(|c| c.vertex), t as u32))
        .collect();
    Shard {
        solid: Solid {
            points: surface.points.clone(),
            faces,
        },
        triangles,
    }
}

/// Cuts `solid` into its parts within each cell. Cells are halved again and
/// again, each half working only on the part of the solid around it, so that
/// a thousand cells do not each start from the whole model.
fn distribute(solid: &Solid, cells: &mut [Cell], tolerance: f64, threads: usize) -> Vec<Solid> {
    if cells.len() <= 3 {
        return cells
            .iter()
            .filter_map(|cell| {
                let planes: Vec<(Plane, Tag)> = cell
                    .planes
                    .iter()
                    .map(|&(plane, id)| (plane, Tag::Cut(id)))
                    .collect();
                solid.within(&planes, tolerance)
            })
            .collect();
    }
    let centre = |c: &Cell| c.low + c.high;
    let (low, high) = cells
        .iter()
        .fold((centre(&cells[0]), centre(&cells[0])), |(low, high), c| {
            (low.min(centre(c)), high.max(centre(c)))
        });
    let spread = (high - low).to_array();
    let axis = (0..3)
        .max_by(|&a, &b| spread[a].total_cmp(&spread[b]))
        .unwrap_or(0);
    cells.sort_by(|a, b| centre(a).to_array()[axis].total_cmp(&centre(b).to_array()[axis]));
    let (first, second) = cells.split_at_mut(cells.len() / 2);
    let half = |cells: &mut [Cell], threads: usize| {
        let (mut low, mut high) = (cells[0].low, cells[0].high);
        for c in cells.iter() {
            low = low.min(c.low);
            high = high.max(c.high);
        }
        // Wide enough that the box's own faces all fall outside the cells.
        let margin = DVec3::splat(tolerance * 1000.0);
        let (low, high) = ((low - margin).to_array(), (high + margin).to_array());
        let mut planes = Vec::with_capacity(6);
        for k in 0..3 {
            let axis = [DVec3::X, DVec3::Y, DVec3::Z][k];
            let tag = Tag::Cut(HELPER);
            planes.push((
                Plane {
                    normal: axis,
                    offset: high[k],
                },
                tag,
            ));
            planes.push((
                Plane {
                    normal: -axis,
                    offset: -low[k],
                },
                tag,
            ));
        }
        solid
            .within(&planes, tolerance)
            .map_or_else(Vec::new, |part| {
                distribute(&part, cells, tolerance, threads)
            })
    };
    if threads > 1 && first.len() > 8 {
        let (mut a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| half(first, threads / 2));
            let b = half(second, threads - threads / 2);
            (a.join().unwrap_or_default(), b)
        });
        a.extend(b);
        a
    } else {
        let mut a = half(first, 1);
        a.extend(half(second, 1));
        a
    }
}

/// A point inside, or just under the surface, for placing seeds.
struct Probe {
    triangles: Vec<[DVec3; 3]>,
    /// Running total of their areas.
    areas: Vec<f64>,
    /// Triangles by the cell of a y-z grid they cover.
    grid: Vec<Vec<u32>>,
    low: DVec3,
    cell: [f64; 2],
}

const GRID: usize = 48;

impl Probe {
    fn new(triangles: Vec<[DVec3; 3]>, low: DVec3, high: DVec3) -> Self {
        let cell = [
            ((high.y - low.y) / GRID as f64).max(f64::MIN_POSITIVE),
            ((high.z - low.z) / GRID as f64).max(f64::MIN_POSITIVE),
        ];
        let mut total = 0.0;
        let areas = triangles
            .iter()
            .map(|[a, b, c]| {
                total += (*b - *a).cross(*c - *a).length();
                total
            })
            .collect();
        let mut grid = vec![Vec::new(); GRID * GRID];
        for (i, [a, b, c]) in triangles.iter().enumerate() {
            let (from, to) = (a.min(*b).min(*c), a.max(*b).max(*c));
            let slot = |v: f64, k: usize| {
                let origin = [low.y, low.z][k];
                (((v - origin) / cell[k]).floor().max(0.0) as usize).min(GRID - 1)
            };
            for y in slot(from.y, 0)..=slot(to.y, 0) {
                for z in slot(from.z, 1)..=slot(to.z, 1) {
                    grid[y * GRID + z].push(i as u32);
                }
            }
        }
        Self {
            triangles,
            areas,
            grid,
            low,
            cell,
        }
    }

    fn inside(&self, p: DVec3) -> bool {
        let slot = |v: f64, k: usize| {
            let origin = [self.low.y, self.low.z][k];
            (((v - origin) / self.cell[k]).floor().max(0.0) as usize).min(GRID - 1)
        };
        let near: Vec<[DVec3; 3]> = self.grid[slot(p.y, 0) * GRID + slot(p.z, 1)]
            .iter()
            .map(|&i| self.triangles[i as usize])
            .collect();
        // Off the exact coordinates that edges of boxy models run along.
        let p = DVec3::new(
            p.x,
            p.y + self.cell[0] * 1.3e-5,
            p.z + self.cell[1] * 0.7e-5,
        );
        let mut crossed = 0;
        for [a, b, c] in near {
            let side = |from: DVec3, to: DVec3| {
                (to.y - from.y) * (p.z - from.z) - (to.z - from.z) * (p.y - from.y)
            };
            let (u, v, w) = (side(b, c), side(c, a), side(a, b));
            let sum = u + v + w;
            if sum != 0.0
                && ((u >= 0.0 && v >= 0.0 && w >= 0.0) || (u <= 0.0 && v <= 0.0 && w <= 0.0))
                && (a.x * u + b.x * v + c.x * w) / sum > p.x
            {
                crossed += 1;
            }
        }
        crossed % 2 == 1
    }

    fn near_surface(&self, pick: f64, u: f64, v: f64, depth: f64) -> DVec3 {
        let total = self.areas.last().copied().unwrap_or(0.0);
        let i = self
            .areas
            .partition_point(|&a| a < pick * total)
            .min(self.triangles.len() - 1);
        let [a, b, c] = self.triangles[i];
        let (u, v) = if u + v > 1.0 {
            (1.0 - u, 1.0 - v)
        } else {
            (u, v)
        };
        let inward = -(b - a).cross(c - a).try_normalize(0.0).unwrap_or(DVec3::Y);
        a + (b - a) * u + (c - a) * v + inward * depth
    }
}

fn cut(
    shard: &Shard,
    pattern: &Pattern,
    next_cut: &mut u32,
    tolerance: f64,
    threads: usize,
) -> Result<Vec<Shard>, FractureError> {
    let (low, high) = shard.solid.bounds();
    let probe = Probe::new(shard.corners(), low, high);
    let depth = (high - low).length() * 1e-3;
    let mut cells = Cells {
        low,
        high,
        inside: &|p| probe.inside(p),
        near_surface: &|a, b, c| probe.near_surface(a, b, c, depth),
        next_cut,
    }
    .of(pattern)
    .ok_or(FractureError::Pattern)?;
    if cells.is_empty() {
        return Err(FractureError::Pattern);
    }
    let parts = distribute(&shard.solid, &mut cells, tolerance, threads);
    Ok(parts.iter().flat_map(shards).collect())
}

fn single(v: DVec3) -> Vec3 {
    Vec3::new(v.x as f32, v.y as f32, v.z as f32)
}

/// The render mesh of a shard: original attributes on what was the surface,
/// flat faces with their own material and projected coordinates where it was
/// cut.
fn render_mesh(shard: &Shard, surface: &Surface, inner_material: u32, uv_scale: f64) -> Mesh {
    let mut mesh = Mesh::default();
    let mut index: HashMap<(u32, [u64; 5]), u32> = HashMap::new();
    for &(triangle, f) in &shard.triangles {
        let face = &shard.solid.faces[f as usize];
        let original = match face.tag {
            Tag::Surface(t) => Some(&surface.triangles[t as usize]),
            Tag::Cut(_) => None,
        };
        let corners = triangle.map(|v| {
            let p = shard.solid.points[v as usize];
            let (normal, uv) = match original {
                Some(t) => {
                    let [a, b, c] = t.corners.map(|c| surface.points[c.vertex as usize]);
                    let weights = barycentric(p, a, b, c);
                    let mut normal = DVec3::ZERO;
                    let mut uv = [0.0; 2];
                    for (corner, w) in t.corners.iter().zip(weights) {
                        normal += corner.normal * w;
                        uv[0] += corner.uv[0] * w;
                        uv[1] += corner.uv[1] * w;
                    }
                    (normal.try_normalize(1e-12).unwrap_or(face.normal), uv)
                }
                None => {
                    let n = face.normal.abs();
                    let (u, v) = if n.x >= n.y && n.x >= n.z {
                        (p.z, p.y)
                    } else if n.y >= n.z {
                        (p.x, p.z)
                    } else {
                        (p.x, p.y)
                    };
                    (face.normal, [u * uv_scale, v * uv_scale])
                }
            };
            let key = [
                normal.x.to_bits(),
                normal.y.to_bits(),
                normal.z.to_bits(),
                uv[0].to_bits(),
                uv[1].to_bits(),
            ];
            *index.entry((v, key)).or_insert_with(|| {
                mesh.positions.push(single(p));
                mesh.normals.push(single(normal));
                mesh.uvs.push([uv[0] as f32, uv[1] as f32]);
                mesh.positions.len() as u32 - 1
            })
        });
        mesh.triangles.push(corners);
        mesh.materials
            .push(original.map_or(inner_material, |t| t.material));
    }
    mesh
}

fn barycentric(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> [f64; 3] {
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d00, d01, d11) = (ab.dot(ab), ab.dot(ac), ac.dot(ac));
    let (d20, d21) = (ap.dot(ab), ap.dot(ac));
    let denominator = d00 * d11 - d01 * d01;
    if denominator <= 1e-12 * d00 * d11 {
        return [1.0, 0.0, 0.0];
    }
    let v = (d11 * d20 - d01 * d21) / denominator;
    let w = (d00 * d21 - d01 * d20) / denominator;
    [1.0 - v - w, v, w]
}

fn mass_of(shard: &Shard, density: f64) -> MassProps {
    let mesh = mass_props::TriMesh {
        vertices: shard.solid.points.iter().map(|p| p.to_array()).collect(),
        indices: shard.triangles.iter().map(|&(t, _)| t).collect(),
    };
    mass_props::compute(&mesh, density).unwrap_or_else(|_| {
        // A sliver too thin for the inertia to come out positive: weigh it
        // right and give it the inertia of its box.
        let volume = signed_volume(&shard.solid.points, &shard.triangles).abs();
        let (low, high) = shard.solid.bounds();
        let middle = (low + high) * 0.5;
        let s = (high - low).to_array();
        let mass = volume * density;
        let moment = |a: usize, b: usize| (mass * (s[a] * s[a] + s[b] * s[b]) / 12.0).max(1e-12);
        let principal = [moment(1, 2), moment(0, 2), moment(0, 1)];
        let diagonal = [
            [principal[0], 0.0, 0.0],
            [0.0, principal[1], 0.0],
            [0.0, 0.0, principal[2]],
        ];
        MassProps {
            volume,
            mass,
            centroid: middle.to_array(),
            inertia_about_centroid: diagonal,
            principal_moments: principal,
            principal_axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    })
}

/// Hulls this much larger than what they cover are split further.
const CONCAVE: f64 = 1.15;
const MAX_HULLS: usize = 24;
/// A hull of more points than this is thinned: collision cost grows with them.
const MAX_HULL_POINTS: usize = 64;

/// The points furthest out towards each point on the surface of a 5 × 5 × 5
/// grid: 98 at most, whose hull is within a few percent of the whole one.
fn outermost(points: &[DVec3]) -> Vec<[f64; 3]> {
    if points.len() <= MAX_HULL_POINTS {
        return points.iter().map(|p| p.to_array()).collect();
    }
    let mut kept = BTreeSet::new();
    for i in 0..125 {
        let step = [i % 5, i / 5 % 5, i / 25].map(|k| f64::from(k) - 2.0);
        if step.iter().all(|s| s.abs() < 2.0) {
            continue;
        }
        let towards = DVec3::from_array(step);
        let furthest = (0..points.len())
            .max_by(|&a, &b| points[a].dot(towards).total_cmp(&points[b].dot(towards)));
        kept.extend(furthest);
    }
    kept.into_iter().map(|i| points[i].to_array()).collect()
}

/// Convex parts covering a shard: its hull, or those of the parts it falls
/// into when cut along the faces that fold inwards.
fn convex_parts(shard: &Shard, tolerance: f64, depth: usize, parts: &mut Vec<Vec<Vec3>>) {
    let points = outermost(&shard.solid.points);
    let volume = signed_volume(&shard.solid.points, &shard.triangles);
    let hull = quickhull::convex_hull(&points);
    let concave = hull
        .as_ref()
        .is_ok_and(|h| h.volume() > CONCAVE * volume.max(0.0));
    if concave && depth < 5 && parts.len() < MAX_HULLS {
        // Faces with some of the shard out in front of them, largest first.
        let mut folds: Vec<(f64, Plane)> = shard
            .solid
            .faces
            .iter()
            .filter_map(|face| {
                let on = shard.solid.points[face.edges[0][0] as usize];
                let offset = face.normal.dot(on);
                let beyond = shard
                    .solid
                    .points
                    .iter()
                    .any(|p| face.normal.dot(*p) > offset + tolerance * 100.0);
                beyond.then(|| {
                    let area = face.edges.iter().fold(DVec3::ZERO, |sum, e| {
                        let [a, b] = e.map(|v| shard.solid.points[v as usize] - on);
                        sum + a.cross(b)
                    });
                    (
                        area.length(),
                        Plane {
                            normal: face.normal,
                            offset,
                        },
                    )
                })
            })
            .collect();
        folds.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, plane) in folds {
            let other = Plane {
                normal: -plane.normal,
                offset: -plane.offset,
            };
            let tag = Tag::Cut(HELPER);
            let (Cut::Part(one), Cut::Part(two)) = (
                shard.solid.clip(plane, tag, tolerance),
                shard.solid.clip(other, tag, tolerance),
            ) else {
                continue;
            };
            for part in shards(&one).iter().chain(&shards(&two)) {
                convex_parts(part, tolerance, depth + 1, parts);
            }
            return;
        }
    }
    let hull: Option<Vec<Vec3>> = hull.ok().map(|hull| {
        hull.vertices
            .iter()
            .map(|v| Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32))
            .collect()
    });
    // Physics refuses a sliver too flat to be a hull.
    parts.push(
        hull.filter(|h| Shape::ConvexHull(h.clone()).is_usable())
            .unwrap_or_else(|| slab(&shard.solid.points, tolerance * 1e6)),
    );
}

/// The corners of a box fitted along the longest directions of some points,
/// no thinner than `thinnest` any way.
fn slab(points: &[DVec3], thinnest: f64) -> Vec<Vec3> {
    let farthest = |measure: &dyn Fn(DVec3) -> f64| {
        points
            .iter()
            .copied()
            .max_by(|&a, &b| measure(a).total_cmp(&measure(b)))
            .unwrap_or(DVec3::ZERO)
    };
    let from = farthest(&|p| (p - points[0]).length());
    let to = farthest(&|p| (p - from).length());
    let along = (to - from).try_normalize(0.0).unwrap_or(DVec3::X);
    let off = |p: DVec3| (p - from) - along * (p - from).dot(along);
    let across = off(farthest(&|p| off(p).length()))
        .try_normalize(0.0)
        .unwrap_or_else(|| along.orthonormal_perp_pair(0.9).0);
    let axes = [along, across, along.cross(across)];
    let extent = axes.map(|axis| {
        let (low, high) =
            points
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), p| {
                    let at = (*p - from).dot(axis);
                    (low.min(at), high.max(at))
                });
        let grow = (thinnest - (high - low)).max(0.0) * 0.5;
        [low - grow, high + grow]
    });
    (0..8)
        .map(|i| {
            single(
                from + axes[0] * extent[0][i & 1]
                    + axes[1] * extent[1][(i >> 1) & 1]
                    + axes[2] * extent[2][i >> 2],
            )
        })
        .collect()
}

/// Where the faces of one cut lie, seen from each side.
type Sides = [Vec<(usize, [DVec3; 3])>; 2];

/// The area two triangles share in a plane, and its middle.
fn overlap(a: &[[f64; 2]; 3], b: &[[f64; 2]; 3]) -> Option<(f64, [f64; 2])> {
    let side = |p: [f64; 2], from: [f64; 2], to: [f64; 2]| {
        (to[0] - from[0]) * (p[1] - from[1]) - (to[1] - from[1]) * (p[0] - from[0])
    };
    let way = side(b[2], b[0], b[1]).signum();
    let mut polygon: Vec<[f64; 2]> = a.to_vec();
    for i in 0..3 {
        let (from, to) = (b[i], b[(i + 1) % 3]);
        let mut kept = Vec::with_capacity(polygon.len() + 1);
        for j in 0..polygon.len() {
            let (p, q) = (polygon[j], polygon[(j + 1) % polygon.len()]);
            let (dp, dq) = (side(p, from, to) * way, side(q, from, to) * way);
            if dp >= 0.0 {
                kept.push(p);
            }
            if (dp >= 0.0) != (dq >= 0.0) {
                let t = dp / (dp - dq);
                kept.push([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
            }
        }
        polygon = kept;
        if polygon.len() < 3 {
            return None;
        }
    }
    let o = polygon[0];
    let (mut twice, mut mx, mut my) = (0.0, 0.0, 0.0);
    for w in polygon[1..].windows(2) {
        let (p, q) = (w[0], w[1]);
        let area = ((p[0] - o[0]) * (q[1] - o[1]) - (p[1] - o[1]) * (q[0] - o[0])).abs();
        twice += area;
        mx += area * (o[0] + p[0] + q[0]) / 3.0;
        my += area * (o[1] + p[1] + q[1]) / 3.0;
    }
    (twice > 0.0).then(|| (twice / 2.0, [mx / twice, my / twice]))
}

/// A triangle of a piece that may be against another: the plane it lies in,
/// its outward normal and its corners.
struct Against {
    piece: usize,
    plane: u32,
    normal: DVec3,
    corners: [DVec3; 3],
}

/// The area shared by every pair of pieces whose faces lie against each other.
fn contacts(faces: &[Against], minimum: f64) -> Vec<Bond> {
    let mut cuts: BTreeMap<u32, (DVec3, Sides)> = BTreeMap::new();
    for face in faces {
        let (reference, sides) = cuts
            .entry(face.plane)
            .or_insert_with(|| (face.normal, Sides::default()));
        let side = usize::from(face.normal.dot(*reference) < 0.0);
        sides[side].push((face.piece, face.corners));
    }
    // Area, area times middle, area times normal from the lower piece.
    let mut pairs: BTreeMap<(usize, usize), (f64, DVec3, DVec3)> = BTreeMap::new();
    for (normal, [front, back]) in cuts.into_values() {
        let (e1, e2) = normal.orthonormal_perp_pair(0.9);
        let flat = |t: &[DVec3; 3]| t.map(|p| [p.dot(e1), p.dot(e2)]);
        let span = |t: &[[f64; 2]; 3], k: usize| {
            (
                t[0][k].min(t[1][k]).min(t[2][k]),
                t[0][k].max(t[1][k]).max(t[2][k]),
            )
        };
        let mut back: Vec<(usize, [[f64; 2]; 3])> =
            back.iter().map(|(p, t)| (*p, flat(t))).collect();
        back.sort_by(|a, b| span(&a.1, 0).0.total_cmp(&span(&b.1, 0).0));
        let widest = back
            .iter()
            .map(|(_, t)| span(t, 0).1 - span(t, 0).0)
            .fold(0.0, f64::max);
        for (a, corners) in &front {
            let mine = flat(corners);
            let (from_x, to_x) = span(&mine, 0);
            let (from_y, to_y) = span(&mine, 1);
            let start = back.partition_point(|(_, t)| span(t, 0).0 < from_x - widest);
            for (b, theirs) in &back[start..] {
                if span(theirs, 0).0 > to_x {
                    break;
                }
                let (low_y, high_y) = span(theirs, 1);
                if a == b || span(theirs, 0).1 < from_x || low_y > to_y || high_y < from_y {
                    continue;
                }
                let Some((area, [u, v])) = overlap(&mine, theirs) else {
                    continue;
                };
                let centre = e1 * u + e2 * v + normal * normal.dot(corners[0]);
                let (key, towards) = if a < b {
                    ((*a, *b), normal)
                } else {
                    ((*b, *a), -normal)
                };
                let entry = pairs.entry(key).or_insert((0.0, DVec3::ZERO, DVec3::ZERO));
                entry.0 += area;
                entry.1 += centre * area;
                entry.2 += towards * area;
            }
        }
    }
    pairs
        .into_iter()
        .filter(|(_, (area, _, _))| *area > minimum)
        .map(|((a, b), (area, centre, towards))| Bond {
            a,
            b,
            area,
            centre: centre * (1.0 / area),
            normal: towards.try_normalize(0.0).unwrap_or(DVec3::Y),
            level: 1,
        })
        .collect()
}

impl Fractured {
    /// Cuts a closed model into pieces. The model is put right first where
    /// that is safe.
    pub fn new(mesh: &Mesh, settings: &Settings) -> Result<Fractured, FractureError> {
        let density = f64::from(settings.density);
        if !(density.is_finite() && density > 0.0) {
            return Err(FractureError::Density);
        }
        let surface = Surface::from_mesh(mesh)?;
        let size = size_of(&surface.points);
        let tolerance = size * 1e-9;
        let whole = uncut(&surface);

        let mut shapes: Vec<(Option<usize>, usize, Shard)> = vec![(None, 0, whole)];
        let mut next_cut = 0;
        let mut from = 0;
        let whole_volume = signed_volume(&shapes[0].2.solid.points, &shapes[0].2.triangles);
        for (level, pattern) in settings.levels.iter().enumerate() {
            let to = shapes.len();
            for parent in from..to {
                // Each piece gets its own seeds, so that they do not all
                // break alike.
                let mut pattern = pattern.clone();
                if level > 0 {
                    reseed(&mut pattern, parent as u64);
                }
                let threads = settings.threads.max(1);
                let children = cut(
                    &shapes[parent].2,
                    &pattern,
                    &mut next_cut,
                    tolerance,
                    threads,
                )?;
                for child in children {
                    let volume = signed_volume(&child.solid.points, &child.triangles);
                    // Specks that rounding leaves along cuts are not pieces.
                    if volume > 1e-9 * whole_volume {
                        shapes.push((Some(parent), level + 1, child));
                    }
                }
            }
            from = to;
        }

        let uv_scale = f64::from(settings.uv_scale);
        let mut pieces: Vec<Piece> = shapes
            .iter()
            .map(|(parent, level, shard)| {
                let mut hulls = Vec::new();
                if *level == 0 {
                    // Separate parts of the model each get their own hulls.
                    for part in shards(&shard.solid) {
                        convex_parts(&part, tolerance, 0, &mut hulls);
                    }
                } else {
                    convex_parts(shard, tolerance, 0, &mut hulls);
                }
                Piece {
                    parent: *parent,
                    children: Vec::new(),
                    level: *level,
                    mesh: render_mesh(shard, &surface, settings.inner_material, uv_scale),
                    mass: mass_of(shard, density),
                    hulls,
                }
            })
            .collect();
        for i in 1..pieces.len() {
            if let Some(parent) = pieces[i].parent {
                pieces[parent].children.push(i);
            }
        }

        let mut faces = Vec::new();
        for (i, (_, _, shard)) in shapes.iter().enumerate() {
            if !pieces[i].children.is_empty() {
                continue;
            }
            for &(t, f) in &shard.triangles {
                let face = &shard.solid.faces[f as usize];
                if let Tag::Cut(plane) = face.tag {
                    faces.push(Against {
                        piece: i,
                        plane,
                        normal: face.normal,
                        corners: t.map(|v| shard.solid.points[v as usize]),
                    });
                }
            }
        }
        let lineage = |mut i: usize| {
            let mut line = vec![i];
            while let Some(parent) = pieces[i].parent {
                line.push(parent);
                i = parent;
            }
            line.reverse();
            line
        };
        let mut bonds = contacts(&faces, size * size * 1e-9);
        for bond in &mut bonds {
            let (one, two) = (lineage(bond.a), lineage(bond.b));
            let shared = one.iter().zip(&two).take_while(|(x, y)| x == y).count();
            bond.level = shared.max(1);
        }
        Ok(Fractured {
            pieces,
            bonds,
            repair: surface.report,
        })
    }

    /// Makes a breakable object of parts modelled separately, such as the
    /// stones of an arch or the top and legs of a table. Parts hold together
    /// where their flat faces touch. Each part is a piece of level 1.
    pub fn assemble(parts: &[Mesh], settings: &Settings) -> Result<Fractured, FractureError> {
        let density = f64::from(settings.density);
        if !(density.is_finite() && density > 0.0) {
            return Err(FractureError::Density);
        }
        if parts.is_empty() {
            return Err(FractureError::Pattern);
        }
        let surfaces = parts
            .iter()
            .map(Surface::from_mesh)
            .collect::<Result<Vec<_>, _>>()?;
        let all: Vec<DVec3> = surfaces.iter().flat_map(|s| s.points.clone()).collect();
        let size = size_of(&all);
        let uv_scale = f64::from(settings.uv_scale);
        let mut repair = RepairReport::default();
        let mut pieces: Vec<Piece> = Vec::with_capacity(parts.len() + 1);
        let mut whole = Mesh::default();
        let mut planes: Vec<(DVec3, f64)> = Vec::new();
        let mut faces = Vec::new();
        for (i, surface) in surfaces.iter().enumerate() {
            repair.holes_filled += surface.report.holes_filled;
            repair.triangles_flipped += surface.report.triangles_flipped;
            repair.triangles_dropped += surface.report.triangles_dropped;
            let shard = uncut(surface);
            let mesh = render_mesh(&shard, surface, settings.inner_material, uv_scale);
            let base = whole.positions.len() as u32;
            whole.positions.extend_from_slice(&mesh.positions);
            whole.normals.extend_from_slice(&mesh.normals);
            whole.uvs.extend_from_slice(&mesh.uvs);
            whole
                .triangles
                .extend(mesh.triangles.iter().map(|t| t.map(|v| v + base)));
            whole.materials.extend_from_slice(&mesh.materials);
            let mut hulls = Vec::new();
            for part in shards(&shard.solid) {
                convex_parts(&part, size * 1e-9, 0, &mut hulls);
            }
            for &(t, f) in &shard.triangles {
                let normal = shard.solid.faces[f as usize].normal;
                let corners = t.map(|v| shard.solid.points[v as usize]);
                // One plane for both sides of it.
                let parts = normal.to_array();
                let lead = parts.iter().find(|v| v.abs() > 1e-6).copied();
                let up = if lead.unwrap_or(1.0) < 0.0 {
                    -normal
                } else {
                    normal
                };
                let offset = up.dot(corners[0]);
                let plane = planes
                    .iter()
                    .position(|&(n, d)| {
                        (n - up).length() < 1e-4 && (d - offset).abs() <= size * 1e-4
                    })
                    .unwrap_or_else(|| {
                        planes.push((up, offset));
                        planes.len() - 1
                    });
                faces.push(Against {
                    piece: i + 1,
                    plane: plane as u32,
                    normal,
                    corners,
                });
            }
            pieces.push(Piece {
                parent: Some(0),
                children: Vec::new(),
                level: 1,
                mesh,
                mass: mass_of(&shard, density),
                hulls,
            });
        }
        let mass = pieces[1..]
            .iter()
            .fold(pieces[0].mass, |sum, p| mass_props::merge(&sum, &p.mass));
        let root = Piece {
            parent: None,
            children: (1..=pieces.len()).collect(),
            level: 0,
            mesh: whole,
            mass,
            hulls: pieces.iter().flat_map(|p| p.hulls.clone()).collect(),
        };
        pieces.insert(0, root);
        Ok(Fractured {
            pieces,
            bonds: contacts(&faces, size * size * 1e-7),
            repair,
        })
    }

    /// The pieces that are not cut further, ascending.
    pub fn leaves(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.pieces.len()).filter(|&i| self.pieces[i].children.is_empty())
    }
}

pub(crate) fn reseed(pattern: &mut Pattern, with: u64) {
    match pattern {
        Pattern::Voronoi { seed, .. }
        | Pattern::Clustered { seed, .. }
        | Pattern::Slices { seed, .. }
        | Pattern::Planks { seed, .. } => {
            *seed ^= with.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        Pattern::Bricks { .. } => {}
    }
}
