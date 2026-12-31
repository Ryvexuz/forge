//! Level shapes to those of the engine.

use crate::types::{BodySpec, BodyType, Error, Shape};
use bodies::hull::Hull;
use bodies::math::{Aabb, Mat3, Pose, Quat, boxed, unit};
use bodies::round::Round;
use bodies::shape::{Capsule, Mass, Shape as Solid, ShapeError, Sphere};
use bodies::surface::Height;
use bodies::tuning::MOST_GIVEN;
use foundation::vec::Vec3;
use std::sync::Arc;

/// A shape of the engine, and where it is in what it is a part of.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Part {
    pub pose: Pose,
    pub solid: Solid,
}

/// One part for everything but a compound.
#[derive(Debug, Clone)]
pub(crate) struct Built(pub Arc<[Part]>);

impl Built {
    fn one(solid: Solid) -> Self {
        let pose = Pose::IDENTITY;
        Self([Part { pose, solid }].into())
    }

    /// Kilograms, their middle and how hard they are to turn, for one kilogram in each cubic metre.
    pub fn weigh(&self) -> Mass {
        let each = || {
            self.0.iter().map(|part| {
                let own = part.solid.mass(1.0);
                Mass {
                    mass: own.mass,
                    centre: part.pose.point(own.centre),
                    inertia: bodies::math::outside(part.pose.turn, &own.inertia),
                }
            })
        };
        let mass: f32 = each().map(|part| part.mass).sum();
        let centre = each().fold(Vec3::ZERO, |sum, part| sum + part.centre * part.mass);
        let centre = centre * (1.0 / mass);
        let mut cols = [Vec3::ZERO; 3];
        for part in each() {
            let away = part.centre - centre;
            let far = away.length_sq();
            for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                let moved = (axis * far - away * away.dot(axis)) * part.mass;
                cols[i] += part.inertia.cols[i] + moved;
            }
        }
        Mass {
            mass,
            centre,
            inertia: Mat3 { cols },
        }
    }
}

/// A shape already built, for any number of bodies to share. Building a convex
/// hull is far dearer than adding a body that has one.
#[derive(Clone)]
pub struct ReadyShape(Built);

impl ReadyShape {
    /// Builds a box, sphere, capsule, cylinder or convex hull.
    pub fn new(shape: &Shape) -> Result<Self, Error> {
        match shape {
            Shape::Compound(_) | Shape::TriMesh { .. } | Shape::Heightfield { .. } => {
                Err(Error::Invalid("ready shape"))
            }
            _ => build(shape, Vec3::ONE, false).map(Self),
        }
    }
}

impl std::fmt::Debug for ReadyShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.0.0[0].solid {
            Solid::Sphere(_) => "ball",
            Solid::Capsule(_) => "capsule",
            Solid::Hull(_) | Solid::Large(_) => "hull",
            Solid::Round(_) => "cylinder",
            Solid::Mesh { .. } | Solid::Height(_) => "surface",
        };
        write!(f, "ReadyShape({kind})")
    }
}

/// The same built shape, not merely the same measurements.
impl PartialEq for ReadyShape {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.0, &other.0.0)
    }
}

impl Shape {
    /// Whether a body can be given this shape at its own size. Points all in a
    /// line, and some slivers, make no convex hull.
    pub fn is_usable(&self) -> bool {
        build(self, Vec3::ONE, true).is_ok()
    }
}

/// With a turn of length one. One that came out of a world goes back in bit for bit, so that a
/// loaded game runs like the saved one.
pub(crate) fn pose(position: Vec3, turn: Quat) -> Pose {
    let is_one = (turn.norm_sq() - 1.0).abs() < 1e-6;
    Pose::new(position, if is_one { turn } else { unit(turn) })
}

/// Whether the engine takes it for a place, a size or a speed.
pub(crate) fn finite(v: Vec3) -> bool {
    v.length_sq() <= MOST_GIVEN * MOST_GIVEN
}

/// The same for one number that is not below zero.
pub(crate) fn some(value: f32) -> bool {
    (0.0..=MOST_GIVEN).contains(&value)
}

pub(crate) fn positive(value: f32) -> Result<f32, Error> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(Error::Invalid("shape size"))
    }
}

fn hull(vertices: &[Vec3], scale: Vec3) -> Result<Solid, Error> {
    let points: Vec<Vec3> = vertices.iter().map(|&p| p * scale).collect();
    Hull::of(&points)
        .map(|hull| Solid::Hull(hull.into()))
        .map_err(|error| match error {
            ShapeError::NotFinite => Error::Invalid("shape vertex"),
            _ => Error::Invalid("convex hull"),
        })
}

fn unusable(_: ShapeError) -> Error {
    Error::Invalid("shape size")
}

/// Round about y, with `half` from the middle to where its ends begin.
pub(crate) fn capsule(half: f32, radius: f32) -> Capsule {
    let (a, b) = (Vec3::Y * -half, Vec3::Y * half);
    Capsule { a, b, radius }
}

/// Builds the shape at `scale`. `hollow` allows a surface without volume.
pub(crate) fn build(shape: &Shape, scale: Vec3, hollow: bool) -> Result<Built, Error> {
    let s = scale.abs();
    let solid = match shape {
        Shape::Box(size) => {
            let half = Vec3::new(
                positive(size.x * s.x / 2.0)?,
                positive(size.y * s.y / 2.0)?,
                positive(size.z * s.z / 2.0)?,
            );
            Solid::Hull(Hull::cube(half).map_err(unusable)?.into())
        }
        // Round shapes cannot be squashed, so they take the largest scale that
        // applies to their radius.
        Shape::Sphere { radius } => Solid::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius: positive(radius * s.x.max(s.y).max(s.z))?,
        }),
        Shape::Capsule { radius, height } => {
            let r = positive(radius * s.x.max(s.z))?;
            let half = (positive(height * s.y)? / 2.0 - r).max(0.0);
            Solid::Capsule(capsule(half, r))
        }
        Shape::Cylinder { radius, height } => {
            let half = positive(height * s.y / 2.0)?;
            let radius = positive(radius * s.x.max(s.z))?;
            let round = Round::cylinder(radius, half, Pose::IDENTITY);
            Solid::Round(round.map_err(unusable)?.into())
        }
        Shape::ConvexHull(vertices) => hull(vertices, scale)?,
        Shape::TriMesh { vertices, indices } if hollow => {
            let mesh = crate::mesh::surface(vertices, indices)?;
            let solid = Solid::Mesh { mesh, scale };
            solid.check().map_err(unusable)?;
            solid
        }
        Shape::Mesh(mesh) if hollow => {
            let solid = Solid::Mesh {
                mesh: mesh.surface()?,
                scale,
            };
            solid.check().map_err(unusable)?;
            solid
        }
        Shape::TriMesh { vertices, .. } => hull(vertices, scale)?,
        Shape::Mesh(mesh) => hull(&mesh.triangles().vertices, scale)?,
        Shape::Heightfield {
            heights,
            columns,
            size,
        } => {
            if !hollow || heights.iter().any(|h| !h.is_finite()) {
                return Err(Error::Invalid("heightfield"));
            }
            let size = Vec3::new(
                positive(size.x * s.x)?,
                positive(size.y * s.y)?,
                positive(size.z * s.z)?,
            );
            let ground = Height::new(heights, *columns, size);
            let ground = ground.map_err(|_| Error::Invalid("heightfield"))?;
            Solid::Height(ground.into())
        }
        Shape::Compound(parts) => {
            if parts.is_empty() {
                return Err(Error::Invalid("compound"));
            }
            let mut built = Vec::with_capacity(parts.len());
            for (position, turn, part) in parts {
                let place = *position * scale;
                let hollow = matches!(
                    part,
                    Shape::Compound(_)
                        | Shape::TriMesh { .. }
                        | Shape::Mesh(_)
                        | Shape::Heightfield { .. }
                );
                if hollow || !finite(place) || !turn.is_finite() {
                    return Err(Error::Invalid("compound part"));
                }
                let pose = pose(place, *turn);
                let part = build(part, scale, false)?;
                built.extend(part.0.iter().map(|part| Part {
                    pose,
                    solid: part.solid.clone(),
                }));
            }
            return Ok(Built(built.into()));
        }
        Shape::Ready(ready) => {
            if s != Vec3::ONE {
                return Err(Error::Invalid("scale of a ready shape"));
            }
            return Ok(ready.0.clone());
        }
    };
    Ok(Built::one(solid))
}

/// The same solid somewhere else in its space. Surfaces stay where they are.
pub(crate) fn moved(solid: &Solid, to: &Pose) -> Result<Solid, Error> {
    if *to == Pose::IDENTITY {
        return Ok(solid.clone());
    }
    Ok(match solid {
        Solid::Sphere(ball) => Solid::Sphere(Sphere {
            centre: to.point(ball.centre),
            ..*ball
        }),
        Solid::Capsule(capsule) => Solid::Capsule(Capsule {
            a: to.point(capsule.a),
            b: to.point(capsule.b),
            ..*capsule
        }),
        Solid::Hull(hull) => {
            let hull = hull.scaled(Vec3::ONE, to).map_err(unusable)?;
            Solid::Hull(hull.into())
        }
        Solid::Large(hull) => {
            let hull = hull.scaled(Vec3::ONE, to).map_err(unusable)?;
            Solid::Large(hull.into())
        }
        Solid::Round(round) => {
            let pose = to.then(&round.pose);
            let round = Round::new(round.bottom, round.top, round.half_height, pose);
            Solid::Round(round.map_err(unusable)?.into())
        }
        Solid::Mesh { .. } | Solid::Height(_) => {
            return Err(Error::Invalid("surface inside of a body"));
        }
    })
}

/// The box around a shape that stands somewhere.
pub(crate) fn around(solid: &Solid, pose: &Pose) -> Aabb {
    boxed(solid.bounds(), pose)
}

pub(crate) fn validate(spec: &BodySpec) -> Result<(), Error> {
    let t = &spec.transform;
    if !finite(t.translation) || !finite(t.scale) || !finite(spec.offset) {
        return Err(Error::Invalid("transform"));
    }
    if !finite(spec.velocity) || !finite(spec.angular_velocity) {
        return Err(Error::Invalid("velocity"));
    }
    if !(spec.friction >= 0.0 && spec.bounce >= 0.0 && spec.bounce <= 1.0) {
        return Err(Error::Invalid("friction or bounce"));
    }
    let slow = [spec.linear_damping, spec.angular_damping];
    if !spec.gravity_scale.is_finite() || slow.iter().any(|d| !(d.is_finite() && *d >= 0.0)) {
        return Err(Error::Invalid("gravity or damping"));
    }
    if spec.centre.is_some_and(|centre| !finite(centre)) {
        return Err(Error::Invalid("centre"));
    }
    if let BodyType::Dynamic { mass } = spec.body
        && !(mass.is_finite() && mass > 0.0)
    {
        return Err(Error::Invalid("mass"));
    }
    let still = [spec.sleep_speed, spec.sleep_after];
    if still.iter().any(|v| !(v.is_finite() && *v >= 0.0)) {
        return Err(Error::Invalid("sleep"));
    }
    if let Some(frame) = spec.mass_frame {
        let m = frame.moments;
        let spread = finite(frame.centre) && finite(m) && m.x > 0.0 && m.y > 0.0 && m.z > 0.0;
        if !spread || t.scale != Vec3::ONE {
            return Err(Error::Invalid("mass frame"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two halves of a box weigh and turn like the whole of it, wherever they are.
    #[test]
    fn parts_weigh_what_the_whole_does() {
        let cube = |size| Shape::Box(size);
        let turn = bodies::math::quat_from_axis_angle(Vec3::Z, 0.7);
        let half = |x: f32| {
            let at = Vec3::new(3.0, 1.0, 0.0) + turn.rotate_vec(Vec3::X * x);
            (at, turn, cube(Vec3::new(1.0, 2.0, 0.5)))
        };
        let halves = build(
            &Shape::Compound(vec![half(-0.5), half(0.5)]),
            Vec3::ONE,
            false,
        );
        let halves = halves.unwrap().weigh();
        let whole = build(&cube(Vec3::new(2.0, 2.0, 0.5)), Vec3::ONE, false);
        let whole = whole.unwrap().weigh();
        assert!((halves.mass - whole.mass).abs() < 1e-5);
        assert!(halves.centre.approx_eq(Vec3::new(3.0, 1.0, 0.0), 1e-5));
        let turned = bodies::math::outside(turn, &whole.inertia);
        assert!(halves.inertia.approx_eq(turned, 1e-5));
    }

    /// A hull of many corners that is put somewhere else keeps them all.
    #[test]
    fn a_large_hull_stays_large_where_it_is_put() {
        let corners: Vec<Vec3> = (0..1000)
            .map(|i| {
                let (up, around) = (1.0 - (i as f32 + 0.5) / 500.0, 2.399_963 * i as f32);
                let wide = (1.0 - up * up).sqrt();
                Vec3::new(wide * around.cos(), up, wide * around.sin())
            })
            .collect();
        let solid = Solid::hull(&corners).unwrap();
        let turn = bodies::math::quat_from_axis_angle(Vec3::Z, 0.7);
        let to = Pose::new(Vec3::new(3.0, 1.0, -2.0), turn);
        let (Solid::Large(before), Solid::Large(after)) = (&solid, &moved(&solid, &to).unwrap())
        else {
            panic!("both are large");
        };
        assert_eq!(before.corners.len(), 1000);
        assert_eq!(before.planes.len(), after.planes.len());
        let there: Vec<Vec3> = before.corners.iter().map(|&p| to.point(p)).collect();
        assert_eq!(there, after.corners);
    }
}
