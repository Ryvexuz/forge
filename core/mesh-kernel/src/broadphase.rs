//! Uniform-grid broadphase with inclusive (touching counts) face AABBs,
//! backed by `foundation::aabb::DAabb3` and `foundation::spatial_hash::aabb_bipartite_pairs`.

use crate::halfedge::Mesh;
use crate::vec3::Vec3;
use foundation::aabb::DAabb3;
use foundation::spatial_hash::aabb_bipartite_pairs;
use foundation::vec::DVec3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        DAabb3::new(self.min.to_dvec3(), self.max.to_dvec3())
            .overlaps(DAabb3::new(other.min.to_dvec3(), other.max.to_dvec3()))
    }
}

fn face_bounds(mesh: &Mesh) -> Vec<DAabb3> {
    assert!(u32::try_from(mesh.faces.len()).is_ok(), "FaceCountOverflow");
    mesh.faces
        .iter()
        .map(|&start| {
            let mut current = start;
            let mut min = [f64::INFINITY; 3];
            let mut max = [f64::NEG_INFINITY; 3];
            for _ in 0..3 {
                let edge = mesh.halfedges.get(current).expect("InvalidHalfEdge");
                let point = *mesh.vertices.get(edge.origin).expect("InvalidVertex");
                for (axis, value) in [point.x, point.y, point.z].into_iter().enumerate() {
                    assert!(value.is_finite(), "NonFinitePosition");
                    min[axis] = min[axis].min(value);
                    max[axis] = max[axis].max(value);
                }
                current = edge.next;
            }
            assert_eq!(current, start, "NonTriangularFace");
            DAabb3::new(
                DVec3::new(min[0], min[1], min[2]),
                DVec3::new(max[0], max[1], max[2]),
            )
        })
        .collect()
}

/// Return sorted, unique overlapping face-AABB pairs.
///
/// For N = max(face counts), cell width is the longest combined extent
/// divided by ceil(cuberoot(N));
/// degenerate combined bounds use one cell. Every touched cell is visited,
/// including the upper boundary, so no neighbour stencil is required.
/// Coordinates are divided by their largest absolute value before subtraction:
/// intermediates remain finite even for subnormals and opposite f64 extremes.
///
/// Panics with a named diagnostic for invalid face references or cycles, non-finite
/// referenced positions, or face counts not representable by the u32 API.
/// As with any exhaustive broadphase, dense overlap can require quadratic output.
pub fn candidate_pairs(a: &Mesh, b: &Mesh) -> Vec<(u32, u32)> {
    let a = face_bounds(a);
    let b = face_bounds(b);
    aabb_bipartite_pairs(&a, &b)
}
