//! The model to be broken, and making sure it encloses a solid.

use foundation::vec::{DVec3, Vec3};
use mesh_kernel::intersect::{Intersection, intersect_triangles};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// A triangle mesh with one value of each attribute per vertex.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<Vec3>,
    /// Empty means flat faces.
    pub normals: Vec<Vec3>,
    /// Empty means all zero.
    pub uvs: Vec<[f32; 2]>,
    /// Counter-clockwise seen from outside.
    pub triangles: Vec<[u32; 3]>,
    /// One material slot per triangle. Empty means slot 0.
    pub materials: Vec<u32>,
}

/// Why a mesh cannot be cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshError {
    /// No triangles, attribute lists of the wrong length, indices out of
    /// range or numbers that are not finite.
    Malformed(&'static str),
    /// More than two faces meet at an edge.
    NonManifold,
    /// The surface has a front and a back that run into each other.
    Unorientable,
    /// A gap in the surface that is not flat, so there is no one way to
    /// close it.
    OpenHole,
    /// Faces pass through each other or lie on top of each other.
    CrossingFaces,
    /// The surface encloses no volume.
    NoVolume,
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(what) => write!(f, "malformed mesh: {what}"),
            Self::NonManifold => f.write_str("more than two faces meet at an edge"),
            Self::Unorientable => f.write_str("the surface cannot be given one outer side"),
            Self::OpenHole => f.write_str(
                "the surface has a hole that is not flat, so it cannot be closed safely",
            ),
            Self::CrossingFaces => f.write_str("faces cross or overlap each other"),
            Self::NoVolume => f.write_str("the surface encloses no volume"),
        }
    }
}

impl std::error::Error for MeshError {}

/// What was put right.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepairReport {
    /// Flat holes closed.
    pub holes_filled: usize,
    /// Triangles turned to face the other way.
    pub triangles_flipped: usize,
    /// Triangles with no area or present twice, left out.
    pub triangles_dropped: usize,
}

/// The attributes at one corner of a triangle.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Corner {
    pub vertex: u32,
    pub normal: DVec3,
    pub uv: [f64; 2],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Triangle {
    pub corners: [Corner; 3],
    pub material: u32,
}

/// A closed, consistently outward surface with shared positions.
#[derive(Debug, Clone)]
pub(crate) struct Surface {
    pub points: Vec<DVec3>,
    pub triangles: Vec<Triangle>,
    pub report: RepairReport,
}

/// Positions closer than this fraction of the mesh's size are one point.
pub(crate) const WELD: f64 = 1e-6;
/// A hole this far from flat, as a fraction of its size, is still flat.
const FLAT: f64 = 1e-3;

pub(crate) fn wide(v: Vec3) -> DVec3 {
    DVec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

pub(crate) fn size_of(points: &[DVec3]) -> f64 {
    let Some(&first) = points.first() else {
        return 0.0;
    };
    let (low, high) = points
        .iter()
        .fold((first, first), |(low, high), &p| (low.min(p), high.max(p)));
    (high - low).length()
}

pub(crate) fn check(mesh: &Mesh) -> Result<(), MeshError> {
    let n = mesh.positions.len();
    if mesh.triangles.is_empty() || n == 0 {
        return Err(MeshError::Malformed("no triangles"));
    }
    if !(mesh.normals.is_empty() || mesh.normals.len() == n)
        || !(mesh.uvs.is_empty() || mesh.uvs.len() == n)
        || !(mesh.materials.is_empty() || mesh.materials.len() == mesh.triangles.len())
    {
        return Err(MeshError::Malformed("attribute count"));
    }
    if mesh.triangles.iter().flatten().any(|&i| i as usize >= n) {
        return Err(MeshError::Malformed("index out of range"));
    }
    if mesh
        .positions
        .iter()
        .chain(&mesh.normals)
        .any(|p| !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()))
        || mesh.uvs.iter().flatten().any(|v| !v.is_finite())
    {
        return Err(MeshError::Malformed("number that is not finite"));
    }
    Ok(())
}

/// Merges positions within `tolerance` of each other. Returns the points and,
/// for each input position, which point it became.
pub(crate) fn weld(positions: &[Vec3], tolerance: f64) -> (Vec<DVec3>, Vec<u32>) {
    let cell =
        |p: DVec3| [p.x, p.y, p.z].map(|v| (v / tolerance.max(f64::MIN_POSITIVE)).floor() as i64);
    let mut grid: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
    let mut points: Vec<DVec3> = Vec::new();
    let remap = positions
        .iter()
        .map(|&p| {
            let p = wide(p);
            let at = cell(p);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let key = [at[0] + dx, at[1] + dy, at[2] + dz];
                        for &i in grid.get(&key).into_iter().flatten() {
                            if (points[i as usize] - p).length() <= tolerance {
                                return i;
                            }
                        }
                    }
                }
            }
            let i = points.len() as u32;
            points.push(p);
            grid.entry(at).or_default().push(i);
            i
        })
        .collect();
    (points, remap)
}

fn flat_normal(points: &[DVec3], vertices: [u32; 3]) -> DVec3 {
    let [a, b, c] = vertices.map(|v| points[v as usize]);
    (b - a).cross(c - a).try_normalize(0.0).unwrap_or(DVec3::Y)
}

impl Surface {
    pub(crate) fn from_mesh(mesh: &Mesh) -> Result<Surface, MeshError> {
        check(mesh)?;
        let all: Vec<DVec3> = mesh.positions.iter().map(|&p| wide(p)).collect();
        let size = size_of(&all);
        if size <= 0.0 {
            return Err(MeshError::NoVolume);
        }
        let (points, remap) = weld(&mesh.positions, size * WELD);
        let mut report = RepairReport::default();

        // Drop what has two corners in one place, and faces given twice. A
        // face and its mirror image together enclose nothing: drop both.
        let mut seen: BTreeMap<[u32; 3], Vec<(usize, bool)>> = BTreeMap::new();
        for (t, triangle) in mesh.triangles.iter().enumerate() {
            let v = triangle.map(|i| remap[i as usize]);
            if v[0] == v[1] || v[1] == v[2] || v[2] == v[0] {
                report.triangles_dropped += 1;
                continue;
            }
            let low = (0..3).min_by_key(|&i| v[i]).unwrap_or(0);
            let turned = [v[low], v[(low + 1) % 3], v[(low + 2) % 3]];
            let forward = turned[1] < turned[2];
            let mut key = turned;
            key.sort_unstable();
            seen.entry(key).or_default().push((t, forward));
        }
        let mut kept: Vec<usize> = Vec::new();
        for uses in seen.values() {
            let forward = uses.iter().filter(|u| u.1).count();
            let backward = uses.len() - forward;
            if forward == backward {
                report.triangles_dropped += uses.len();
                continue;
            }
            let way = forward > backward;
            if let Some(&(t, _)) = uses.iter().find(|u| u.1 == way) {
                kept.push(t);
                report.triangles_dropped += uses.len() - 1;
            }
        }
        kept.sort_unstable();

        let mut triangles: Vec<Triangle> = kept
            .into_iter()
            .map(|t| {
                let index = mesh.triangles[t];
                let vertices = index.map(|i| remap[i as usize]);
                let flat = flat_normal(&points, vertices);
                let corners = std::array::from_fn(|c| {
                    let i = index[c] as usize;
                    Corner {
                        vertex: vertices[c],
                        normal: mesh
                            .normals
                            .get(i)
                            .and_then(|&n| wide(n).try_normalize(0.0))
                            .unwrap_or(flat),
                        uv: mesh
                            .uvs
                            .get(i)
                            .map_or([0.0; 2], |uv| [f64::from(uv[0]), f64::from(uv[1])]),
                    }
                });
                Triangle {
                    corners,
                    material: mesh.materials.get(t).copied().unwrap_or(0),
                }
            })
            .collect();
        if triangles.is_empty() {
            return Err(MeshError::NoVolume);
        }

        orient(&mut triangles, &mut report)?;
        fill_holes(&points, &mut triangles, size, &mut report)?;
        if triangles.len() < 4 {
            return Err(MeshError::NoVolume);
        }
        crossing(&points, &triangles)?;
        outward(&points, &mut triangles, size, &mut report)?;
        Ok(Surface {
            points,
            triangles,
            report,
        })
    }
}

fn vertices(t: &Triangle) -> [u32; 3] {
    t.corners.map(|c| c.vertex)
}

fn flip(t: &mut Triangle) {
    t.corners.swap(1, 2);
    for corner in &mut t.corners {
        corner.normal = -corner.normal;
    }
}

/// Edge to the triangles on it, with whether each runs from the lower vertex.
fn edges(triangles: &[Triangle]) -> BTreeMap<(u32, u32), Vec<(usize, bool)>> {
    let mut edges: BTreeMap<(u32, u32), Vec<(usize, bool)>> = BTreeMap::new();
    for (t, triangle) in triangles.iter().enumerate() {
        let v = vertices(triangle);
        for i in 0..3 {
            let (a, b) = (v[i], v[(i + 1) % 3]);
            edges
                .entry((a.min(b), a.max(b)))
                .or_default()
                .push((t, a < b));
        }
    }
    edges
}

/// Makes neighbouring triangles agree on which side is out.
fn orient(triangles: &mut [Triangle], report: &mut RepairReport) -> Result<(), MeshError> {
    let edges = edges(triangles);
    if edges.values().any(|uses| uses.len() > 2) {
        return Err(MeshError::NonManifold);
    }
    let mut neighbours: Vec<Vec<(usize, bool)>> = vec![Vec::new(); triangles.len()];
    for uses in edges.values() {
        if let [a, b] = uses[..] {
            // They agree when they run along the edge in opposite directions.
            let differ = a.1 == b.1;
            neighbours[a.0].push((b.0, differ));
            neighbours[b.0].push((a.0, differ));
        }
    }
    let mut turn: Vec<Option<bool>> = vec![None; triangles.len()];
    for start in 0..triangles.len() {
        if turn[start].is_some() {
            continue;
        }
        let mut shell = vec![start];
        turn[start] = Some(false);
        let mut next = 0;
        while next < shell.len() {
            let t = shell[next];
            next += 1;
            let mine = turn[t].unwrap_or(false);
            for &(other, differ) in &neighbours[t] {
                let wanted = mine ^ differ;
                match turn[other] {
                    None => {
                        turn[other] = Some(wanted);
                        shell.push(other);
                    }
                    Some(theirs) if theirs != wanted => return Err(MeshError::Unorientable),
                    Some(_) => {}
                }
            }
        }
        // Turn the fewer. Whether the shell as a whole faces out is settled
        // afterwards.
        let turned = shell.iter().filter(|&&t| turn[t] == Some(true)).count();
        let other_way = turned * 2 > shell.len();
        for &t in &shell {
            if turn[t] == Some(!other_way) {
                flip(&mut triangles[t]);
                report.triangles_flipped += 1;
            }
        }
    }
    Ok(())
}

/// Closes flat gaps.
fn fill_holes(
    points: &[DVec3],
    triangles: &mut Vec<Triangle>,
    size: f64,
    report: &mut RepairReport,
) -> Result<(), MeshError> {
    // Each open edge, as the filling must run along it, with its triangle.
    let mut open: BTreeMap<u32, (u32, usize)> = BTreeMap::new();
    for ((low, high), uses) in edges(triangles) {
        if let [(t, forward)] = uses[..] {
            let (from, to) = if forward { (high, low) } else { (low, high) };
            if open.insert(from, (to, t)).is_some() {
                // Two holes pinched together at a point.
                return Err(MeshError::OpenHole);
            }
        }
    }
    while let Some((&start, &(_, neighbour))) = open.iter().next() {
        let mut ring = vec![start];
        let mut at = start;
        loop {
            let (to, _) = open.remove(&at).ok_or(MeshError::OpenHole)?;
            if to == start {
                break;
            }
            ring.push(to);
            at = to;
        }
        let at: Vec<DVec3> = ring.iter().map(|&v| points[v as usize]).collect();
        let middle = at.iter().fold(DVec3::ZERO, |sum, &p| sum + p) * (1.0 / at.len() as f64);
        let area = (0..at.len()).fold(DVec3::ZERO, |sum, i| {
            sum + (at[i] - middle).cross(at[(i + 1) % at.len()] - middle)
        });
        let normal = area.try_normalize(0.0).ok_or(MeshError::OpenHole)?;
        let across = size_of(&at);
        if at
            .iter()
            .any(|&p| (p - middle).dot(normal).abs() > FLAT * across.max(size * WELD))
        {
            return Err(MeshError::OpenHole);
        }
        let loop_edges: Vec<[u32; 2]> = (0..ring.len())
            .map(|i| [ring[i], ring[(i + 1) % ring.len()]])
            .collect();
        let filling = crate::triangulate::triangulate(points, &loop_edges, normal);
        let (side, up) = normal.orthonormal_perp_pair(0.9);
        let material = triangles[neighbour].material;
        for v in filling {
            let corners = v.map(|v| {
                let p = points[v as usize];
                Corner {
                    vertex: v,
                    normal,
                    uv: [p.dot(side), p.dot(up)],
                }
            });
            triangles.push(Triangle { corners, material });
        }
        report.holes_filled += 1;
    }
    Ok(())
}

/// Refuses surfaces that run through themselves.
fn crossing(points: &[DVec3], triangles: &[Triangle]) -> Result<(), MeshError> {
    let corner = |v: u32| {
        let p = points[v as usize];
        mesh_kernel::vec3::Vec3::new(p.x, p.y, p.z)
    };
    let boxes: Vec<(DVec3, DVec3)> = triangles
        .iter()
        .map(|t| {
            let [a, b, c] = vertices(t).map(|v| points[v as usize]);
            (a.min(b).min(c), a.max(b).max(c))
        })
        .collect();
    let mut order: Vec<usize> = (0..triangles.len()).collect();
    order.sort_by(|&a, &b| boxes[a].0.x.total_cmp(&boxes[b].0.x));
    for (i, &a) in order.iter().enumerate() {
        for &b in &order[i + 1..] {
            let (one, two) = (boxes[a], boxes[b]);
            if two.0.x > one.1.x {
                break;
            }
            if two.0.y > one.1.y || one.0.y > two.1.y || two.0.z > one.1.z || one.0.z > two.1.z {
                continue;
            }
            let (va, vb) = (vertices(&triangles[a]), vertices(&triangles[b]));
            let found = intersect_triangles(va.map(corner), vb.map(corner));
            let met = match found {
                // A sliver with no area cannot be tested, and cuts nothing.
                Err(_) | Ok(Intersection::None) => continue,
                Ok(Intersection::Segment(p, q)) => [p, q],
                Ok(Intersection::CoplanarOverlap(_)) => return Err(MeshError::CrossingFaces),
            };
            // Neighbours may meet, but only at the corners they share.
            let shared =
                |p: mesh_kernel::vec3::Vec3| va.iter().any(|&v| vb.contains(&v) && corner(v) == p);
            if !met.into_iter().all(shared) {
                return Err(MeshError::CrossingFaces);
            }
        }
    }
    Ok(())
}

/// Six times the volume enclosed by some of the triangles.
fn volume6(points: &[DVec3], triangles: &[Triangle], shell: &[usize], from: DVec3) -> f64 {
    shell
        .iter()
        .map(|&t| {
            let [a, b, c] = vertices(&triangles[t]).map(|v| points[v as usize] - from);
            a.dot(b.cross(c))
        })
        .sum()
}

/// Outer shells face out and the shells of cavities face in, which is in
/// their case out of the solid.
fn outward(
    points: &[DVec3],
    triangles: &mut [Triangle],
    size: f64,
    report: &mut RepairReport,
) -> Result<(), MeshError> {
    let mut shell_of: Vec<u32> = (0..points.len() as u32).collect();
    for t in triangles.iter() {
        let [a, b, c] = vertices(t);
        crate::union(&mut shell_of, a, b);
        crate::union(&mut shell_of, b, c);
    }
    let mut shells: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (t, triangle) in triangles.iter().enumerate() {
        let root = crate::root(&mut shell_of, triangle.corners[0].vertex);
        shells.entry(root).or_default().push(t);
    }
    let shells: Vec<Vec<usize>> = shells.into_values().collect();
    let mut total = 0.0;
    for (i, shell) in shells.iter().enumerate() {
        let inside = points[triangles[shell[0]].corners[0].vertex as usize];
        let six = volume6(points, triangles, shell, inside);
        if six.abs() <= 1e-9 * size * size * size {
            return Err(MeshError::NoVolume);
        }
        let depth = shells
            .iter()
            .enumerate()
            .filter(|&(j, other)| {
                let faces: Vec<[DVec3; 3]> = other
                    .iter()
                    .map(|&t| vertices(&triangles[t]).map(|v| points[v as usize]))
                    .collect();
                j != i && crate::inside(&faces, inside)
            })
            .count();
        let hollow = depth % 2 == 1;
        if (six < 0.0) != hollow {
            for &t in shell {
                flip(&mut triangles[t]);
                report.triangles_flipped += 1;
            }
        }
        total += if hollow { -six.abs() } else { six.abs() };
    }
    if total <= 1e-9 * size * size * size {
        return Err(MeshError::NoVolume);
    }
    Ok(())
}

impl Mesh {
    /// A box of the given full size about the origin, each face mapped with
    /// one unit of texture per metre.
    pub fn cuboid(size: Vec3) -> Mesh {
        let h = [size.x / 2.0, size.y / 2.0, size.z / 2.0];
        let mut mesh = Mesh::default();
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            for side in [1.0_f32, -1.0] {
                let base = mesh.positions.len() as u32;
                let mut normal = [0.0; 3];
                normal[axis] = side;
                // Counter-clockwise from outside on both sides.
                let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0_f32]];
                for [a, b] in corners {
                    let mut p = [0.0; 3];
                    p[axis] = side * h[axis];
                    p[u] = a * h[u] * side;
                    p[v] = b * h[v];
                    mesh.positions.push(Vec3::new(p[0], p[1], p[2]));
                    mesh.normals
                        .push(Vec3::new(normal[0], normal[1], normal[2]));
                    mesh.uvs.push([p[u], p[v]]);
                }
                mesh.triangles.push([base, base + 1, base + 2]);
                mesh.triangles.push([base, base + 2, base + 3]);
            }
        }
        mesh
    }
}
