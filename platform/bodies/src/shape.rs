//! What a collider is made of, in its own space.
//!
//! In a contact the first shape is never simpler than the second: a surface before a hull or a round
//! thing before a capsule before a sphere. Every function that takes two shapes may rely on it.

use std::sync::Arc;

use crate::hull::{Hull, LEAST_THICKNESS, Large};
use crate::math::{Aabb, Mat3, Pose, Vec3, boxed, usable_vec};
use crate::round::Round;
use crate::surface::{Height, Mesh, Surface};

/// Why something cannot be a shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeError {
    /// A coordinate or a radius is endless, not a number or more than [`crate::tuning::MOST_GIVEN`].
    NotFinite,
    /// Next to no thickness in some direction, or none at all: too few points, all in one plane or
    /// on one line, or a radius that is not above zero.
    TooThin,
    /// More corners, faces or edges than [`crate::tuning::MOST_HULL`].
    TooManyCorners,
    /// Its faces do not close.
    Broken,
    /// An index that names nothing, lists whose lengths do not fit each other, or too many entries.
    WrongLists,
}

impl std::fmt::Display for ShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFinite => "a shape has a coordinate that is too large or not a number",
            Self::TooThin => "a shape has no thickness",
            Self::TooManyCorners => "a hull has too many corners",
            Self::Broken => "a hull has faces that do not close",
            Self::WrongLists => "a surface has lists that do not fit each other",
        })
    }
}

impl std::error::Error for ShapeError {}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Sphere(Sphere),
    Capsule(Capsule),
    /// Boxes are hulls as well, and cylinders that need not roll.
    Hull(Arc<Hull>),
    /// What has too many corners for a hull. [`Shape::hull`] knows which of the two it takes.
    Large(Arc<Large>),
    /// A cylinder or cone that rolls without steps.
    Round(Arc<Round>),
    /// Many bodies can share a mesh, each with its own scale. A negative one mirrors it.
    ///
    /// Surfaces have no volume and no mass, so only bodies that no force moves can have them.
    Mesh {
        mesh: Arc<Mesh>,
        scale: Vec3,
    },
    /// Ground.
    Height(Arc<Height>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub centre: Vec3,
    pub radius: f32,
}

/// All that is within `radius` of the line from `a` to `b`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capsule {
    pub a: Vec3,
    pub b: Vec3,
    pub radius: f32,
}

/// The mass of something solid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mass {
    pub mass: f32,
    pub centre: Vec3,
    /// About `centre`, with the axes of the space that `centre` is given in.
    pub inertia: Mat3,
}

impl Shape {
    /// How far down the list it is; see the top of the file.
    #[inline]
    pub fn rank(&self) -> u8 {
        match self {
            Self::Sphere(_) => 0,
            Self::Capsule(_) => 1,
            Self::Hull(_) | Self::Large(_) | Self::Round(_) => 2,
            Self::Mesh { .. } | Self::Height(_) => 3,
        }
    }

    /// Whether it can rock between others without sliding, so that where it touches runs to and fro. A
    /// ball only rolls off them.
    #[inline]
    pub(crate) fn rocks(&self) -> bool {
        matches!(self, Self::Capsule(_) | Self::Round(_))
    }

    /// The box around it in its own space.
    pub fn bounds(&self) -> Aabb {
        match self {
            Self::Sphere(s) => Aabb {
                min: s.centre - Vec3::splat(s.radius),
                max: s.centre + Vec3::splat(s.radius),
            },
            Self::Capsule(c) => Aabb {
                min: c.a.min(c.b) - Vec3::splat(c.radius),
                max: c.a.max(c.b) + Vec3::splat(c.radius),
            },
            Self::Hull(h) => h.bounds,
            Self::Large(h) => h.bounds,
            Self::Round(r) => r.bounds(),
            Self::Mesh { mesh, scale } => Surface::Mesh(mesh, *scale).bounds(),
            Self::Height(height) => height.bounds(),
        }
    }

    /// The box around it where `pose` puts it: as small as it can be, except for surfaces.
    ///
    /// No side of it moves farther than [`Self::inner_and_outer`] says that points of the shape can. The
    /// world counts on that when it leaves the box in the tree as it is, and its check looks at the same.
    pub fn bounds_in(&self, pose: &Pose) -> Aabb {
        match self {
            Self::Sphere(s) => {
                let centre = pose.point(s.centre);
                Self::Sphere(Sphere { centre, ..*s }).bounds()
            }
            Self::Capsule(c) => {
                let (a, b) = (pose.point(c.a), pose.point(c.b));
                Self::Capsule(Capsule { a, b, ..*c }).bounds()
            }
            Self::Round(r) => r.bounds_in(&pose.then(&r.pose)),
            Self::Hull(h) => h.bounds_in(pose),
            Self::Large(h) => h.bounds_in(pose),
            Self::Mesh { .. } | Self::Height(_) => boxed(self.bounds(), pose),
        }
    }

    /// Whether it can be simulated. Hulls and surfaces have been checked when they were built, except
    /// for the scale.
    pub fn check(&self) -> Result<(), ShapeError> {
        let (finite, radius) = match self {
            Self::Sphere(s) => (s.centre.is_finite(), s.radius),
            Self::Capsule(c) => (c.a.is_finite() && c.b.is_finite(), c.radius),
            Self::Mesh { scale, .. } => {
                let thinnest = scale.x.abs().min(scale.y.abs()).min(scale.z.abs());
                (scale.is_finite(), if thinnest > 0.0 { 1.0 } else { 0.0 })
            }
            Self::Hull(_) | Self::Large(_) | Self::Round(_) | Self::Height(_) => (true, 1.0),
        };
        let area = self.bounds();
        if !finite || !radius.is_finite() || !usable_vec(area.min) || !usable_vec(area.max) {
            Err(ShapeError::NotFinite)
        } else if radius < LEAST_THICKNESS {
            Err(ShapeError::TooThin)
        } else {
            Ok(())
        }
    }

    /// With `density` in kilograms for each cubic metre. A surface has none.
    pub fn mass(&self, density: f32) -> Mass {
        match self {
            Self::Sphere(s) => {
                let mass = density * ball(s.radius);
                Mass {
                    mass,
                    centre: s.centre,
                    inertia: Mat3::from_diagonal(Vec3::splat(0.4 * mass * s.radius * s.radius)),
                }
            }
            Self::Capsule(c) => {
                let (r, along) = (c.radius, c.b - c.a);
                let length = along.length();
                let ends = density * ball(r);
                let middle = density * std::f32::consts::PI * r * r * length;
                let about = (0.4 * ends + 0.5 * middle) * r * r;
                let across = 0.4 * ends * r * r
                    + 0.125 * ends * (3.0 * r + 2.0 * length) * length
                    + middle * (3.0 * r * r + length * length) / 12.0;
                let axis = along.try_normalize(1e-12).unwrap_or(Vec3::Y);
                let more = |v: f32| axis * (v * (about - across));
                let mut inertia = Mat3::from_cols(more(axis.x), more(axis.y), more(axis.z));
                inertia.cols[0].x += across;
                inertia.cols[1].y += across;
                inertia.cols[2].z += across;
                Mass {
                    mass: ends + middle,
                    centre: (c.a + c.b) * 0.5,
                    inertia,
                }
            }
            Self::Hull(h) => solid(density, h.volume, h.centre, &h.inertia),
            Self::Large(h) => solid(density, h.volume, h.centre, &h.inertia),
            Self::Round(r) => r.mass(density),
            Self::Mesh { .. } | Self::Height(_) => Mass {
                mass: 0.0,
                centre: Vec3::ZERO,
                inertia: Mat3::from_diagonal(Vec3::ZERO),
            },
        }
    }

    /// Radius of the largest ball that fits into it, and of the one about `centre` that has all of
    /// it inside. The first tells how far it may move unseen, so it does not depend on `centre`.
    pub fn inner_and_outer(&self, centre: Vec3) -> (f32, f32) {
        match self {
            Self::Sphere(s) => (s.radius, s.centre.distance(centre) + s.radius),
            Self::Capsule(c) => {
                let far = c.a.distance(centre).max(c.b.distance(centre));
                (c.radius, far + c.radius)
            }
            Self::Hull(h) => (h.inner, farthest(&h.corners, centre)),
            Self::Large(h) => (h.inner, farthest(&h.corners, centre)),
            Self::Round(r) => r.inner_and_outer(centre),
            Self::Mesh { .. } | Self::Height(_) => {
                let area = self.bounds();
                let far = (area.min - centre).abs().max((area.max - centre).abs());
                (0.0, far.length())
            }
        }
    }
}

fn solid(density: f32, volume: f32, centre: Vec3, inertia: &Mat3) -> Mass {
    Mass {
        mass: density * volume,
        centre,
        inertia: Mat3 {
            cols: inertia.cols.map(|c| c * density),
        },
    }
}

fn farthest(corners: &[Vec3], from: Vec3) -> f32 {
    let far = |m: f32, p: &Vec3| m.max((*p - from).length_sq());
    corners.iter().fold(0.0, far).sqrt()
}

fn ball(radius: f32) -> f32 {
    4.0 / 3.0 * std::f32::consts::PI * radius * radius * radius
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mass, centre and inertia by counting small cubes.
    fn counted(shape: &Shape, inside: impl Fn(Vec3) -> bool) -> Mass {
        const N: usize = 60;
        let b = shape.bounds();
        let step = (b.max - b.min) * (1.0 / N as f32);
        let mut all = Vec::new();
        for i in 0..N * N * N {
            let cell = Vec3::new(
                (i % N) as f32 + 0.5,
                (i / N % N) as f32 + 0.5,
                (i / N / N) as f32 + 0.5,
            );
            let p = b.min + cell * step;
            if inside(p) {
                all.push(p);
            }
        }
        let each = step.x * step.y * step.z;
        let mean = |f: &dyn Fn(Vec3) -> Vec3| {
            let mut sum = foundation::vec::DVec3::ZERO;
            for &p in &all {
                sum += f(p).into();
            }
            Vec3::from(sum * (1.0 / all.len() as f64))
        };
        let mass = each * all.len() as f32;
        let centre = mean(&|p| p);
        let column = |axis: Vec3| mean(&|p| (p - centre).cross(axis.cross(p - centre))) * mass;
        Mass {
            mass,
            centre,
            inertia: Mat3::from_cols(column(Vec3::X), column(Vec3::Y), column(Vec3::Z)),
        }
    }

    fn same(a: Mass, b: Mass) {
        assert!((a.mass / b.mass - 1.0).abs() < 0.01, "{a:?} {b:?}");
        assert!(a.centre.approx_eq(b.centre, 0.01), "{a:?} {b:?}");
        assert!(a.inertia.approx_eq(b.inertia, 0.02 * a.mass), "{a:?} {b:?}");
    }

    #[test]
    fn mass_is_what_counting_gives() {
        let s = Sphere {
            centre: Vec3::new(1.0, 2.0, -3.0),
            radius: 0.7,
        };
        let shape = Shape::Sphere(s);
        same(
            shape.mass(1.0),
            counted(&shape, |p| p.distance(s.centre) < s.radius),
        );
        let c = Capsule {
            a: Vec3::new(0.2, -0.5, 0.1),
            b: Vec3::new(-0.6, 0.9, 0.8),
            radius: 0.4,
        };
        let shape = Shape::Capsule(c);
        same(
            shape.mass(1.0),
            counted(&shape, |p| {
                let along = c.b - c.a;
                let t = ((p - c.a).dot(along) / along.length_sq()).clamp(0.0, 1.0);
                p.distance(c.a + along * t) < c.radius
            }),
        );
        let h = Arc::new(Hull::cube(Vec3::new(0.3, 0.5, 0.8)).unwrap());
        let shape = Shape::Hull(h);
        same(shape.mass(1.0), counted(&shape, |_| true));
        let heavy = shape.mass(1000.0);
        assert!((heavy.mass / shape.mass(1.0).mass - 1000.0).abs() < 0.1);
    }

    #[test]
    fn a_capsule_without_length_weighs_what_a_ball_does() {
        let (at, radius) = (Vec3::new(3.0, 0.0, 1.0), 0.5);
        let capsule = Shape::Capsule(Capsule {
            a: at,
            b: at,
            radius,
        });
        let ball = Shape::Sphere(Sphere { centre: at, radius });
        same(capsule.mass(2.0), ball.mass(2.0));
    }

    #[test]
    fn everything_lies_between_the_inner_and_the_outer_ball() {
        let cube = Shape::Hull(Arc::new(Hull::cube(Vec3::new(1.0, 2.0, 2.0)).unwrap()));
        assert_eq!(cube.inner_and_outer(Vec3::ZERO), (1.0, 3.0));
        let (_, outer) = cube.inner_and_outer(Vec3::X);
        assert!((outer - 12f32.sqrt()).abs() < 1e-6);
    }

    /// The world looks at a box again only once its body has moved that far.
    #[test]
    fn a_box_grows_no_faster_than_the_shape_moves() {
        let mut dice = crate::collide::tests::Dice::new(7);
        let of = |r: Result<Round, _>| Shape::Round(Arc::new(r.unwrap()));
        let aside = Pose::new(Vec3::new(0.1, -0.2, 0.3), dice.turn());
        let points: Vec<Vec3> = (0..20).map(|_| dice.vec()).collect();
        let shapes = [
            Shape::Sphere(Sphere {
                centre: Vec3::new(0.2, 0.0, -0.1),
                radius: 0.8,
            }),
            Shape::Capsule(Capsule {
                a: Vec3::new(0.2, -0.5, 0.1),
                b: Vec3::new(-0.6, 0.9, 0.8),
                radius: 0.4,
            }),
            Shape::Hull(Arc::new(Hull::cube(Vec3::new(0.4, 0.3, 0.5)).unwrap())),
            of(Round::cylinder(0.5, 0.3, aside)),
            of(Round::cone(0.5, 0.6, aside)),
            Shape::Hull(Arc::new(Hull::cylinder(0.6, 0.2, 12).unwrap())),
            Shape::Hull(Arc::new(Hull::of(&points[..4]).unwrap())),
            Shape::Hull(Arc::new(Hull::of(&points).unwrap())),
            Shape::Mesh {
                mesh: Arc::new(Mesh::new(&points[..3], &[[0, 1, 2]]).unwrap()),
                scale: Vec3::new(1.0, -2.0, 0.5),
            },
        ];
        for shape in &shapes {
            if let Shape::Hull(h) = shape {
                let pose = Pose::new(dice.vec(), dice.turn());
                let is = shape.bounds_in(&pose);
                let corners = h.corners.iter().map(|&p| pose.point(p));
                let (min, max) = corners.fold((Vec3::splat(9.0), Vec3::splat(-9.0)), |m, p| {
                    (m.0.min(p), m.1.max(p))
                });
                assert!(is.min.approx_eq(min, 1e-6) && is.max.approx_eq(max, 1e-6));
            }
            let (_, outer) = shape.inner_and_outer(Vec3::ZERO);
            for _ in 0..2000 {
                let from = Pose::new(dice.vec(), dice.turn());
                let turn = crate::math::turned(from.turn, dice.vec() * 0.2);
                let to = Pose::new(from.at + dice.vec() * 0.05, turn);
                let part = to.turn * from.turn.conjugate();
                let turned = 2.0 * Vec3::new(part.x, part.y, part.z).length() * outer;
                let way = to.at.distance(from.at) + turned;
                let (was, is) = (shape.bounds_in(&from), shape.bounds_in(&to));
                let out = (was.min - is.min).max(is.max - was.max);
                let out = out.x.max(out.y).max(out.z);
                assert!(out <= way + 1e-6, "{out} {way} {shape:?}");
            }
        }
    }

    #[test]
    fn a_radius_must_be_above_zero() {
        let ball = |radius| {
            Shape::Sphere(Sphere {
                centre: Vec3::ZERO,
                radius,
            })
            .check()
        };
        assert_eq!(ball(0.1), Ok(()));
        assert_eq!(ball(0.0), Err(ShapeError::TooThin));
        assert_eq!(ball(f32::NAN), Err(ShapeError::NotFinite));
    }
}
