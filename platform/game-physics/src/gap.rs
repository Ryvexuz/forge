//! Convex hulls outside of any world: their faces, and how far they are from each other.

use crate::shape;
use crate::types::Shape;
use foundation::vec::Vec3;
use rapier3d::parry::query;
use rapier3d::parry::shape::SharedShape;
use rapier3d::prelude::Pose;
use std::collections::BTreeMap;

/// The distances between pairs of convex hulls, each given by its points. 0 where they touch or
/// overlap, infinite where the points make no hull.
pub fn hull_gaps(hulls: &[&[Vec3]], pairs: &[(usize, usize)]) -> Vec<f32> {
    let mut built: BTreeMap<usize, Option<SharedShape>> = BTreeMap::new();
    let here = Pose::default();
    let mut gaps = Vec::with_capacity(pairs.len());
    for &(a, b) in pairs {
        for i in [a, b] {
            built.entry(i).or_insert_with(|| {
                let hull = Shape::ConvexHull(hulls.get(i)?.to_vec());
                shape::build(&hull, Vec3::ONE, false).ok()
            });
        }
        let gap = match (&built[&a], &built[&b]) {
            (Some(a), Some(b)) => query::distance(&here, &**a, &here, &**b).ok(),
            _ => None,
        };
        gaps.push(gap.map_or(f32::INFINITY, |gap| gap.distance));
    }
    gaps
}

/// The faces of the convex hull around some points, seen from outside counter-clockwise. `None`
/// where the points make no hull.
pub fn hull_faces(points: &[Vec3]) -> Option<(Vec<Vec3>, Vec<[u32; 3]>)> {
    let points: Vec<_> = points.iter().map(|&p| crate::shape::vector(p)).collect();
    let (corners, faces) = rapier3d::parry::transformation::try_convex_hull(&points).ok()?;
    let corners = corners.into_iter().map(|p| Vec3::new(p.x, p.y, p.z));
    Some((corners.collect(), faces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_between_boxes() {
        let cube = |x: f32| -> Vec<Vec3> {
            let corner = |i: u32, bit: u32| if i >> bit & 1 == 1 { 0.5 } else { -0.5 };
            (0..8)
                .map(|i| Vec3::new(x + corner(i, 0), corner(i, 1), corner(i, 2)))
                .collect()
        };
        let point = vec![Vec3::ZERO];
        let hulls = [cube(0.0), cube(1.25), cube(0.5), point];
        let hulls: Vec<&[Vec3]> = hulls.iter().map(Vec::as_slice).collect();
        let gaps = hull_gaps(&hulls, &[(0, 1), (0, 2), (0, 3), (0, 9)]);
        assert!((gaps[0] - 0.25).abs() < 1e-4, "{gaps:?}");
        assert_eq!(gaps[1..], [0.0, f32::INFINITY, f32::INFINITY]);

        let (corners, faces) = hull_faces(hulls[0]).unwrap();
        assert_eq!((corners.len(), faces.len()), (8, 12));
        for face in faces {
            let [a, b, c] = face.map(|i| corners[i as usize]);
            assert!((b - a).cross(c - a).dot(a) > 0.0);
        }
        assert_eq!(hull_faces(hulls[3]), None);
    }
}
