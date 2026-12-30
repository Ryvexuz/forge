//! Shapes outside of any world: the faces of convex hulls, and how far shapes are from each other.

use crate::shape::{self, Built};
use crate::types::{Error, Shape};
use bodies::math::Pose;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use std::collections::BTreeMap;

/// How far two shapes are from each other, or `None` for two surfaces.
fn between((a, a_at): (&Built, &Pose), (b, b_at): (&Built, &Pose)) -> Option<f32> {
    let mut least: Option<f32> = None;
    for one in a.0.iter() {
        let place = a_at.then(&one.pose);
        for other in b.0.iter() {
            let seen = place.seen(&b_at.then(&other.pose));
            let most = least.unwrap_or(f32::INFINITY);
            let near = one.solid.apart(&other.solid, &seen, most);
            least = near.map(|near| near.gap.max(0.0)).or(least);
        }
    }
    least
}

/// The distances between pairs of convex hulls, each given by its points. 0 where they touch or
/// overlap, infinite where the points make no hull.
pub fn hull_gaps(hulls: &[&[Vec3]], pairs: &[(usize, usize)]) -> Vec<f32> {
    let mut built: BTreeMap<usize, Option<Built>> = BTreeMap::new();
    let here = Pose::IDENTITY;
    let mut gaps = Vec::with_capacity(pairs.len());
    for &(a, b) in pairs {
        for i in [a, b] {
            built.entry(i).or_insert_with(|| {
                let hull = Shape::ConvexHull(hulls.get(i)?.to_vec());
                shape::build(&hull, Vec3::ONE, false).ok()
            });
        }
        let gap = match (&built[&a], &built[&b]) {
            (Some(a), Some(b)) => between((a, &here), (b, &here)),
            _ => None,
        };
        gaps.push(gap.unwrap_or(f32::INFINITY));
    }
    gaps
}

/// How far two shapes are from each other. 0 where they touch or overlap.
pub fn shape_gap(
    (a, a_at): (&Shape, (Vec3, Quat)),
    (b, b_at): (&Shape, (Vec3, Quat)),
) -> Result<f32, Error> {
    let [a, b] = [a, b].map(|shape| shape::build(shape, Vec3::ONE, false));
    let [a_at, b_at] = [a_at, b_at].map(|(at, turn)| shape::pose(at, turn));
    between((&a?, &a_at), (&b?, &b_at)).ok_or(Error::Invalid("pair of shapes"))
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
    let (place, way) = (shape::pose(at, turn), way * (1.0 / length));
    let mut first: Option<(f32, Vec3)> = None;
    for part in shape.0.iter() {
        let most = first.map_or(most, |hit| hit.0);
        let hit = part.solid.ray_at(&place.then(&part.pose), from, way, most);
        first = hit.map(|hit| (hit.part, hit.normal)).or(first);
    }
    Ok(first)
}

/// The faces of the convex hull around some points, seen from outside counter-clockwise. `None`
/// where the points make no hull.
pub fn hull_faces(points: &[Vec3]) -> Option<(Vec<Vec3>, Vec<[u32; 3]>)> {
    let hull = bodies::hull::Hull::of(points).ok()?;
    let faces = triangles(&hull);
    Some((hull.corners, faces))
}

/// The faces of a hull cut into triangles.
pub(crate) fn triangles(hull: &bodies::hull::Hull) -> Vec<[u32; 3]> {
    let mut triangles = Vec::with_capacity(2 * hull.corners.len());
    for &first in &hull.faces {
        let mut around = hull.around(first).map(|edge| {
            let edge = &hull.edges[usize::from(edge)];
            u32::from(edge.from)
        });
        let (Some(one), Some(mut last)) = (around.next(), around.next()) else {
            continue;
        };
        for next in around {
            triangles.push([one, last, next]);
            last = next;
        }
    }
    triangles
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
