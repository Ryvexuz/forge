//! Shapes outside of any world: the faces of convex hulls, and how far shapes are from each other.

use crate::query::facing;
use crate::shape;
use crate::types::{Error, Shape};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use rapier3d::parry::query::{self, Ray};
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

/// How far two shapes are from each other, to about a thousandth of their size. 0 where they touch
/// or overlap.
pub fn shape_gap(
    (a, a_at): (&Shape, (Vec3, Quat)),
    (b, b_at): (&Shape, (Vec3, Quat)),
) -> Result<f32, Error> {
    let [a, b] = [a, b].map(|shape| shape::build(shape, Vec3::ONE, false));
    let [a_at, b_at] = [a_at, b_at].map(|(at, turn)| shape::pose(at, turn));
    let gap = query::distance(&a_at, &*a?, &b_at, &*b?);
    gap.map(|gap| gap.distance)
        .map_err(|_| Error::Invalid("pair of shapes"))
}

/// Where a ray hits a shape: how far away, and which way the surface looks there. `way` has any
/// length, and the distance counts in metres up to `most`. A ray that begins inside hits at 0.
pub fn shape_ray(
    (shape, (at, turn)): (&Shape, (Vec3, Quat)),
    from: Vec3,
    way: Vec3,
    most: f32,
) -> Result<Option<(f32, Vec3)>, Error> {
    let length = way.length();
    let wrong = !shape::finite(from) || !length.is_finite() || length == 0.0 || most.is_nan();
    if wrong {
        return Err(Error::Invalid("ray"));
    }
    let shape = shape::build(shape, Vec3::ONE, false)?;
    let way = way * (1.0 / length);
    let ray = Ray::new(shape::vector(from), shape::vector(way));
    let hit = shape.cast_ray_and_get_normal(&shape::pose(at, turn), &ray, most, true);
    Ok(hit.map(|hit| (hit.time_of_impact, facing(shape::vec3(hit.normal), way))))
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

    #[test]
    fn gaps_between_shapes() {
        let limb = Shape::Capsule {
            radius: 0.25,
            height: 2.0,
        };
        let lying = Quat::from_axis_angle(Vec3::Z, std::f32::consts::FRAC_PI_2);
        let head = Shape::Box(Vec3::ONE * 0.5);
        let gap = |x: f32| {
            let there = (Vec3::new(x, 0.0, 0.0), Quat::IDENTITY);
            shape_gap((&limb, (Vec3::ZERO, lying)), (&head, there)).unwrap()
        };
        assert!((gap(1.75) - 0.5).abs() < 1e-3, "{}", gap(1.75));
        assert_eq!(gap(1.0), 0.0);
        let ray = |from: Vec3, most| {
            shape_ray((&limb, (Vec3::Y, lying)), from, Vec3::Y * -4.0, most).unwrap()
        };
        let (far, looks) = ray(Vec3::new(0.7, 3.0, 0.0), 9.0).unwrap();
        assert!(
            (far - 1.75).abs() < 1e-4 && looks.y > 0.999,
            "{far} {looks:?}"
        );
        assert_eq!(ray(Vec3::new(0.7, 3.0, 0.0), 1.7), None);
        assert_eq!(ray(Vec3::new(1.1, 3.0, 0.0), 9.0), None);
        assert_eq!(ray(Vec3::Y, 9.0).unwrap().0, 0.0);
        let flat = Shape::ConvexHull(vec![Vec3::ZERO]);
        let here = (Vec3::ZERO, Quat::IDENTITY);
        assert!(shape_gap((&flat, here), (&head, here)).is_err());
    }
}
