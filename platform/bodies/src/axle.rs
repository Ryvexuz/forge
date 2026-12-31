//! What a body is round about. Turning about that moves nothing of it to where nothing was before, so
//! balls, wheels and barrels may spin as fast as they like: it is no way that somebody has to sweep,
//! and the point on which they roll stays right below them.

use crate::body::flag;
use crate::hull::Plane;
use crate::math::{Quat, Vec3};
use crate::shape::Shape;

/// See the top of the file. It goes through the centre of mass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Axle {
    #[default]
    None,
    /// Round about every line.
    Ball,
    Round(Way),
    /// The same, and it touches the ground with balls about that line, as capsules do and balls whose weight is
    /// not in the middle. What is between the line and the ground stays upright however the line
    /// swings, while a barrel leans over an edge.
    Balls(Way),
    /// Round about nothing, but it touches the ground with balls, as a capsule does whose weight is not on its
    /// line. What is between the middle of a ball and the ground stays upright however the body turns.
    OnBalls,
    /// A hull with so many sides that it is nearly round. While it turns slowly it still has sides to
    /// lie on.
    Sides(Way),
}

/// A direction in four bytes, right to a ten-thousandth: where the line crosses the surface
/// `|x| + |y| + |z| = 1`, of which the lower half is folded over the upper one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Way([i16; 2]);

const MOST: f32 = i16::MAX as f32;

impl Way {
    fn new(v: Vec3) -> Self {
        let s = 1.0 / (v.x.abs() + v.y.abs() + v.z.abs());
        let [x, y] = fold(v.x * s, v.y * s, v.z);
        Self([x, y].map(|v| (v * MOST).round() as i16))
    }

    fn get(self) -> Vec3 {
        let [x, y] = self.0.map(|v| f32::from(v) / MOST);
        let z = 1.0 - x.abs() - y.abs();
        let [x, y] = fold(x, y, z);
        let v = Vec3::new(x, y, z);
        v * (1.0 / v.length())
    }
}

fn fold(x: f32, y: f32, z: f32) -> [f32; 2] {
    if z >= 0.0 {
        [x, y]
    } else {
        [(1.0 - y.abs()).copysign(x), (1.0 - x.abs()).copysign(y)]
    }
}

#[cfg(test)]
impl Axle {
    /// Round about this direction.
    pub fn about(way: Vec3) -> Self {
        Self::Round(Way::new(way))
    }

    /// The same for what touches with balls.
    pub fn balls_about(way: Vec3) -> Self {
        Self::Balls(Way::new(way))
    }
}

/// How far a shape may be from round, as a part of its radius: twelve sides are.
const ROUGH: f32 = 0.04;
/// The same for how far its axis is from the centre of mass, and for how far two axes lean apart.
const ASIDE: f32 = 0.005;
/// Faces with fewer corners are not the end of something round.
const FEW: usize = 8;

/// What one shape is round about, seen from a point on its axis.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    All,
    Line { way: Vec3, sides: bool },
}

impl Axle {
    /// What all of these shapes are round about, if they have one line in common and it goes through
    /// `centre`.
    pub fn of<'a>(shapes: impl Iterator<Item = &'a Shape> + Clone, centre: Vec3) -> Self {
        match Self::round(shapes.clone(), centre) {
            Self::None if on_balls(shapes) => Self::OnBalls,
            axle => axle,
        }
    }

    fn round<'a>(shapes: impl Iterator<Item = &'a Shape>, centre: Vec3) -> Self {
        let (mut all, mut balls) = (None, true);
        for shape in shapes {
            balls &= matches!(shape, Shape::Sphere(_) | Shape::Capsule(_));
            let Some(one) = about(shape, centre) else {
                return Self::None;
            };
            all = Some(match (all, one) {
                (None | Some(Of::All), one) | (Some(one), Of::All) => one,
                (
                    Some(Of::Line { way, sides }),
                    Of::Line {
                        way: other,
                        sides: too,
                    },
                ) => {
                    if way.cross(other).length() > ASIDE {
                        return Self::None;
                    }
                    Of::Line {
                        way,
                        sides: sides || too,
                    }
                }
            });
        }
        match all {
            None => Self::None,
            Some(Of::All) => Self::Ball,
            Some(Of::Line { way, sides: false }) if balls => Self::Balls(Way::new(way)),
            Some(Of::Line { way, sides: false }) => Self::Round(Way::new(way)),
            Some(Of::Line { way, sides: true }) => Self::Sides(Way::new(way)),
        }
    }

    /// The bits of [`crate::body::Body::flags`] that tell of it.
    pub fn flags(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Balls(_) | Self::OnBalls => flag::HAS_AXLE | flag::LEANS,
            _ => flag::HAS_AXLE,
        }
    }

    /// Its direction in the space of the body, zero for a ball.
    pub fn way(self) -> Option<Vec3> {
        match self {
            Self::None | Self::OnBalls => None,
            Self::Ball => Some(Vec3::ZERO),
            Self::Round(way) | Self::Balls(way) | Self::Sides(way) => Some(way.get()),
        }
    }

    /// The part of a spin that moves the body to where it was not: that which turns its axle.
    pub fn swing(self, turn: Quat, spin: Vec3) -> Vec3 {
        match self.way() {
            None => spin,
            Some(way) if way == Vec3::ZERO => Vec3::ZERO,
            Some(way) => across(spin, turn.rotate_vec(way)),
        }
    }
}

/// `v` without what goes along `way`, which has length one.
pub fn across(v: Vec3, way: Vec3) -> Vec3 {
    v - way * way.dot(v)
}

/// Whether all of them are balls and capsules of one radius.
fn on_balls<'a>(shapes: impl Iterator<Item = &'a Shape>) -> bool {
    let mut one = None;
    let mut radii = shapes.map(|shape| match shape {
        Shape::Sphere(s) => Some(s.radius),
        Shape::Capsule(c) => Some(c.radius),
        _ => None,
    });
    radii.all(|radius| radius.is_some_and(|radius| *one.get_or_insert(radius) == radius))
        && one.is_some()
}

fn about(shape: &Shape, centre: Vec3) -> Option<Of> {
    let round = |way: Vec3| Of::Line { way, sides: false };
    // Whether the line through `point` passes the centre.
    let through = |point: Vec3, way: Vec3, radius: f32| {
        (across(point - centre, way).length() <= ASIDE * radius).then_some(round(way))
    };
    match shape {
        Shape::Sphere(s) => {
            let away = s.centre - centre;
            Some(if away.length() <= ASIDE * s.radius {
                Of::All
            } else {
                round(away.normalize())
            })
        }
        Shape::Capsule(c) => {
            let long = c.b - c.a;
            if long.length() <= ASIDE * c.radius {
                let centre = (c.a + c.b) * 0.5;
                let radius = c.radius;
                return about(
                    &Shape::Sphere(crate::shape::Sphere { centre, radius }),
                    centre,
                );
            }
            through(c.a, long.normalize(), c.radius)
        }
        Shape::Round(r) => through(r.pose.at, r.pose.way(Vec3::Y), r.bottom.max(r.top)),
        // An end needs a corner more somewhere else, so this is none.
        Shape::Hull(h) if h.corners.len() <= FEW => None,
        Shape::Hull(h) => {
            let ends = (h.faces.iter().zip(&h.planes))
                .filter(|(first, _)| h.around(**first).count() >= FEW)
                .map(|(_, plane)| plane.normal);
            let is_round = |way: &Vec3| is_round(&h.corners, &h.planes, centre, *way);
            let way = ends.into_iter().find(is_round)?;
            Some(Of::Line { way, sides: true })
        }
        Shape::Large(h) => {
            let ends =
                (h.planes.iter().enumerate()).filter(|(face, _)| h.outline(*face).len() >= FEW);
            let way = ends.map(|(_, plane)| plane.normal).find(|&way| {
                let corners = outermost(&h.corners, centre, way);
                is_round(&corners, &h.planes, centre, way)
            })?;
            Some(Of::Line { way, sides: true })
        }
        Shape::Mesh { .. } | Shape::Height(_) => None,
    }
}

/// Whether no corner sticks out much, however the hull is turned about this line.
fn is_round(corners: &[Vec3], planes: &[Plane], centre: Vec3, way: Vec3) -> bool {
    let seen = |v: Vec3| (way.dot(v), across(v, way).length());
    let widest = corners
        .iter()
        .fold(0f32, |most, &c| most.max(seen(c - centre).1));
    planes.iter().all(|plane| {
        let (up, wide) = seen(plane.normal);
        let most = plane.offset - plane.normal.dot(centre) + ROUGH * widest;
        corners.iter().all(|&corner| {
            let (high, far) = seen(corner - centre);
            up * high + wide * far <= most
        })
    })
}

/// The corners on the outline of what a turn about this line would make of all: the others do not matter to
/// [`is_round`], and a large hull has too many to try each with every face.
fn outermost(corners: &[Vec3], centre: Vec3, way: Vec3) -> Vec<Vec3> {
    let seen = |p: Vec3| (way.dot(p - centre), across(p - centre, way).length());
    let mut all: Vec<(f32, f32, Vec3)> =
        corners.iter().map(|&p| (seen(p).0, seen(p).1, p)).collect();
    all.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut kept: Vec<(f32, f32, Vec3)> = Vec::new();
    for next in all {
        while let [.., a, b] = kept[..]
            && (b.0 - a.0) * (next.1 - a.1) >= (b.1 - a.1) * (next.0 - a.0)
        {
            kept.pop();
        }
        kept.push(next);
    }
    kept.into_iter().map(|(_, _, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hull::Hull;
    use crate::math::{Pose, quat_from_axis_angle};
    use crate::round::Round;
    use crate::shape::{Capsule, Sphere};
    use crate::tree::tests::Dice;
    use std::sync::Arc;

    #[test]
    fn four_bytes_are_enough_for_a_direction() {
        let mut dice = Dice::new(3);
        let ways = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z];
        for way in ways {
            assert_eq!(Way::new(way).get(), way);
        }
        for _ in 0..1000 {
            let Some(way) = dice.vec(1.0).try_normalize(1e-3) else {
                continue;
            };
            let got = Way::new(way).get();
            assert!(got.distance(way) < 1e-4, "{way:?} {got:?}");
        }
    }

    #[test]
    fn it_is_found_in_what_is_round_and_nothing_else() {
        let lean = quat_from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 0.7);
        let pose = Pose::new(Vec3::new(1.0, 2.0, 3.0), lean);
        let up = lean.rotate_vec(Vec3::Y);
        let hull = |hull: Hull| Shape::Hull(Arc::new(hull));
        let wheel = |sides| {
            let wheel = Hull::cylinder(0.4, 0.1, sides).unwrap();
            hull(wheel.scaled(Vec3::ONE, &pose).unwrap())
        };
        let ball = |up_there: f32| {
            Shape::Sphere(Sphere {
                centre: pose.at + up * up_there,
                radius: 0.3,
            })
        };
        let drum = Shape::Round(Arc::new(Round::cone(0.5, 0.4, pose).unwrap()));
        let pill = |aside: Vec3| {
            Shape::Capsule(Capsule {
                a: pose.at + up + aside,
                b: pose.at - up + aside,
                radius: 0.2,
            })
        };
        let of = |shapes: &[&Shape]| Axle::of(shapes.iter().copied(), pose.at);
        let along = |axle: Axle| {
            let way = axle.way().unwrap();
            assert!(way.dot(up).abs() > 0.99999, "{way:?} {up:?}");
            axle
        };
        assert_eq!(of(&[&ball(0.0)]), Axle::Ball);
        assert!(matches!(along(of(&[&ball(0.5)])), Axle::Balls(_)));
        assert!(matches!(along(of(&[&pill(Vec3::ZERO)])), Axle::Balls(_)));
        assert!(matches!(along(of(&[&drum, &ball(0.0)])), Axle::Round(_)));
        assert!(matches!(
            along(of(&[&pill(Vec3::ZERO), &drum])),
            Axle::Round(_)
        ));
        assert!(matches!(along(of(&[&wheel(12), &drum])), Axle::Sides(_)));
        assert!(matches!(
            along(of(&[&wheel(32), &ball(1.0)])),
            Axle::Sides(_)
        ));
        let cube = hull(Hull::cube(Vec3::splat(0.5)).unwrap());
        assert_eq!(Axle::of([&cube].into_iter(), Vec3::ZERO), Axle::None);
        assert_eq!(of(&[&wheel(8)]), Axle::None);
        assert_eq!(of(&[&pill(Vec3::X * 0.1)]), Axle::OnBalls);
        assert_eq!(of(&[&drum, &cube]), Axle::None);
        assert_eq!(of(&[]), Axle::None);
    }
}
