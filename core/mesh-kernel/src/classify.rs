//! Face classification by positive-x ray parity. Exact predicates and a
//! symbolic transverse perturbation avoid tolerances and double-counted edges.

use crate::halfedge::{FxHashMap, FxHashSet, Mesh};
use crate::predicates::{orient2d, orient3d};
use std::collections::BTreeSet;

type Point = [f64; 3];
type Triangle = [Point; 3];

struct TargetTri {
    tri: Triangle,
    min: [f64; 3],
    max: [f64; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Inside,
    Outside,
    OnBoundarySame,
    OnBoundaryOpposite,
}

/// Classify each face of `mesh` relative to `solid`, in face order.
///
/// Inputs must have valid triangle topology and finite coordinates (as produced
/// by `Mesh::from_triangles`), and nondegenerate faces. `solid` must be closed.
/// Faces must already be split at intersections: classification samples the
/// rounded centroid, not the entire unsplit triangle. A face is on the boundary
/// when its three vertices are exactly coplanar with a solid face containing
/// the centroid. Boundary orientation is meaningful for coplanar faces, not for transverse contacts.
pub fn classify_faces(mesh: &Mesh, solid: &Mesh) -> Vec<Side> {
    let targets = target_triangles(solid);
    triangles(mesh)
        .into_iter()
        .map(|face| classify_one(face, &targets))
        .collect()
}

fn classify_one(face: Triangle, targets: &[TargetTri]) -> Side {
    let point = std::array::from_fn(|axis| {
        let values = face.map(|p| p[axis]);
        if values[0] == values[1] && values[1] == values[2] {
            return values[0];
        }
        let scale = values.iter().fold(0.0_f64, |s, v| s.max(v.abs()));
        if scale == 0.0 {
            return 0.0;
        }
        // Normalize before summing, including for subnormal inputs.
        let mean = values.iter().map(|v| v / scale).sum::<f64>() / 3.0;
        mean.clamp(-1.0, 1.0) * scale
    });
    classify(point, face, targets)
}

fn root(parents: &mut [usize], mut face: usize) -> usize {
    while parents[face] != face {
        parents[face] = parents[parents[face]];
        face = parents[face];
    }
    face
}

/// Region id of each face: faces joined across shared undirected edges that are not seams,
/// ids numbered 0.. in order of each region's lowest face index.
///
/// Requires valid triangle topology, as produced by `Mesh::from_triangles`.
/// Seam indices must be canonical `[min, max]` mesh vertex indices.
pub fn face_regions(mesh: &Mesh, seams: &BTreeSet<[usize; 2]>) -> Vec<usize> {
    let mut parents: Vec<_> = (0..mesh.faces.len()).collect();
    let mut ranks = vec![0_u8; mesh.faces.len()];
    let seam_set: FxHashSet<[usize; 2]> = seams.iter().copied().collect();
    let mut edges: FxHashMap<[usize; 2], usize> =
        FxHashMap::with_capacity_and_hasher(mesh.faces.len() * 2, Default::default());
    for h in &mesh.halfedges {
        let a = h.origin;
        let b = mesh.halfedges[h.next].origin;
        let edge = [a.min(b), a.max(b)];
        if !seam_set.is_empty() && seam_set.contains(&edge) {
            continue;
        }
        if let Some(other) = edges.insert(edge, h.face) {
            let mut left = root(&mut parents, h.face);
            let mut right = root(&mut parents, other);
            if left == right {
                continue;
            }
            if ranks[left] < ranks[right] {
                std::mem::swap(&mut left, &mut right);
            }
            parents[right] = left;
            if ranks[left] == ranks[right] {
                ranks[left] += 1;
            }
        }
    }
    let mut ids = vec![usize::MAX; parents.len()];
    let mut count = 0;
    (0..parents.len())
        .map(|face| {
            let parent = root(&mut parents, face);
            if ids[parent] == usize::MAX {
                ids[parent] = count;
                count += 1;
            }
            ids[parent]
        })
        .collect()
}

/// The same sides as `classify_faces`, computed once per region (on its lowest-index face).
///
/// Requires the inputs of `classify_faces` and canonical, complete cut seams.
/// A seam is every edge on which a cut segment lies. Every place where the
/// surface meets the other solid's surface is covered by cut segments:
/// transverse crossings, touching along an edge, and the boundary of every
/// coplanar overlap, which `CoplanarOverlap` gives as a polygon. Two faces
/// sharing a non-seam edge therefore lie on the same side, so a region has
/// one side. Extra seam edges can only make regions smaller, never wrong;
/// missing seam edges can merge different sides and violate this precondition.
pub fn classify_regions(mesh: &Mesh, seams: &BTreeSet<[usize; 2]>, solid: &Mesh) -> Vec<Side> {
    let targets = target_triangles(solid);
    let regions = face_regions(mesh, seams);
    let mut sides = Vec::new();
    triangles(mesh)
        .into_iter()
        .zip(regions)
        .map(|(face, region)| {
            if region == sides.len() {
                sides.push(classify_one(face, &targets));
            }
            sides[region]
        })
        .collect()
}

fn target_triangles(mesh: &Mesh) -> Vec<TargetTri> {
    let (vertices, indices) = mesh.to_triangles();
    indices
        .into_iter()
        .map(|t| {
            let tri = t.map(|i| [vertices[i].x, vertices[i].y, vertices[i].z]);
            let min = [
                tri[0][0].min(tri[1][0]).min(tri[2][0]),
                tri[0][1].min(tri[1][1]).min(tri[2][1]),
                tri[0][2].min(tri[1][2]).min(tri[2][2]),
            ];
            let max = [
                tri[0][0].max(tri[1][0]).max(tri[2][0]),
                tri[0][1].max(tri[1][1]).max(tri[2][1]),
                tri[0][2].max(tri[1][2]).max(tri[2][2]),
            ];
            TargetTri { tri, min, max }
        })
        .collect()
}

fn triangles(mesh: &Mesh) -> Vec<Triangle> {
    let (vertices, indices) = mesh.to_triangles();
    indices
        .into_iter()
        .map(|t| t.map(|i| [vertices[i].x, vertices[i].y, vertices[i].z]))
        .collect()
}

fn project(p: Point, axis: usize) -> [f64; 2] {
    [p[(axis + 1) % 3], p[(axis + 2) % 3]]
}

fn orientation(t: Triangle, axis: usize) -> i8 {
    orient2d(
        project(t[0], axis),
        project(t[1], axis),
        project(t[2], axis),
    )
    .expect("finite mesh coordinates")
}

fn edge_sign(a: Point, b: Point, p: Point, axis: usize, perturb: bool) -> i8 {
    let [a, b, p] = [a, b, p].map(|v| project(v, axis));
    let sign = orient2d(a, b, p).expect("finite mesh coordinates");
    if sign != 0 || !perturb {
        return sign;
    }
    // p -> p + (epsilon, epsilon^2): first nonzero coefficient wins.
    if a[1] != b[1] {
        if a[1] > b[1] {
            1
        } else {
            -1
        }
    } else if b[0] > a[0] {
        1
    } else if b[0] < a[0] {
        -1
    } else {
        0
    }
}

fn covers(t: Triangle, p: Point, axis: usize, sign: i8, perturb: bool) -> bool {
    (0..3).all(|i| {
        let edge = edge_sign(t[i], t[(i + 1) % 3], p, axis, perturb);
        edge == sign || (!perturb && edge == 0)
    })
}

fn classify(p: Point, face: Triangle, targets: &[TargetTri]) -> Side {
    let mut odd = false;
    for target in targets {
        let in_y = p[1] >= target.min[1] && p[1] <= target.max[1];
        let in_z = p[2] >= target.min[2] && p[2] <= target.max[2];
        let in_x = p[0] >= target.min[0] && p[0] <= target.max[0];
        // A triangle can only cover `p` in axis 0 (YZ), axis 1 (ZX), or axis 2 (XY)
        // when at least two coordinate intervals contain `p`.
        if !((in_y && in_z) || (in_x && (in_y || in_z))) {
            continue;
        }
        let t = target.tri;
        // Coplanar means all three face vertices lie exactly on the solid face's
        // plane; the rounded sample point is only used for coverage and parity.
        let coplanar = face
            .iter()
            .all(|&v| orient3d(t[0], t[1], t[2], v).expect("finite mesh coordinates") == 0);
        if coplanar {
            for axis in 0..3 {
                let sign = orientation(t, axis);
                if sign != 0 && covers(t, p, axis, sign, false) {
                    return if orientation(face, axis) == sign {
                        Side::OnBoundarySame
                    } else {
                        Side::OnBoundaryOpposite
                    };
                }
            }
        }
        // A +x ray from `p` can only cross `t` if `(p[1], p[2])` lies in `t`'s YZ box
        // and `t` extends to at least `p[0]`.
        if !coplanar && in_y && in_z && target.max[0] >= p[0] {
            let sign = orientation(t, 0);
            if sign != 0 {
                let plane = orient3d(t[0], t[1], t[2], p).expect("finite mesh coordinates");
                if plane == sign && covers(t, p, 0, sign, true) {
                    odd = !odd;
                }
            }
        }
    }
    if odd {
        Side::Inside
    } else {
        Side::Outside
    }
}
