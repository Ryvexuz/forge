//! Level shapes to Rapier colliders.

use crate::types::{BodySpec, BodyType, Engine, Error, Shape};
use foundation::vec::Vec3;
use rapier3d::parry::shape::{HeightFieldFlags, SharedShape, TriMeshFlags};
use rapier3d::parry::utils::Array2;
use rapier3d::prelude::{Pose, Rotation, Vector};
use std::sync::{Arc, OnceLock};

pub(crate) fn vector(v: Vec3) -> Vector {
    Vector::new(v.x, v.y, v.z)
}

pub(crate) fn vec3(v: Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

/// A shape already built, for any number of bodies to share. Building a convex
/// hull is far dearer than adding a body that has one.
#[derive(Clone)]
pub struct ReadyShape(Arc<Ready>);

struct Ready {
    source: Shape,
    rapier: OnceLock<SharedShape>,
    jolt: OnceLock<Arc<jolt_bridge::Shape>>,
}

// A built shape is never changed, so a panic cannot leave one half-changed.
impl std::panic::UnwindSafe for ReadyShape {}
impl std::panic::RefUnwindSafe for ReadyShape {}

impl ReadyShape {
    /// Builds a box, sphere, capsule, cylinder or convex hull.
    pub fn new(shape: &Shape) -> Result<Self, Error> {
        match shape {
            Shape::Compound(_) | Shape::TriMesh { .. } | Shape::Heightfield { .. } => {
                Err(Error::Invalid("ready shape"))
            }
            Shape::Ready(ready) => Ok(ready.clone()),
            _ => {
                let ready = Self(Arc::new(Ready {
                    source: shape.clone(),
                    rapier: OnceLock::new(),
                    jolt: OnceLock::new(),
                }));
                match Engine::default() {
                    Engine::Rapier => drop(ready.rapier()?),
                    Engine::Jolt => drop(ready.jolt()?),
                }
                Ok(ready)
            }
        }
    }

    pub(crate) fn rapier(&self) -> Result<SharedShape, Error> {
        if let Some(shape) = self.0.rapier.get() {
            return Ok(shape.clone());
        }
        let shape = build(&self.0.source, Vec3::ONE, false)?;
        Ok(self.0.rapier.get_or_init(|| shape).clone())
    }

    pub(crate) fn jolt(&self) -> Result<Arc<jolt_bridge::Shape>, Error> {
        if let Some(shape) = self.0.jolt.get() {
            return Ok(shape.clone());
        }
        let shape = crate::jolt::build(&self.0.source, Vec3::ONE, false)?;
        Ok(self.0.jolt.get_or_init(|| shape).clone())
    }
}

impl std::fmt::Debug for ReadyShape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ReadyShape({:?})", self.0.source)
    }
}

/// The same built shape, not merely the same measurements.
impl PartialEq for ReadyShape {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Shape {
    /// Whether a body can be given this shape at its own size. Points all in a
    /// line, and some slivers, make no convex hull.
    pub fn is_usable(&self) -> bool {
        build(self, Vec3::ONE, true).is_ok()
    }
}

pub(crate) fn rotation(q: foundation::quat::Quat) -> Rotation {
    let [x, y, z, w] = q.to_xyzw();
    let turn = Rotation::from_xyzw(x, y, z, w);
    // One that came out of a world goes back in bit for bit, so that a loaded game runs like
    // the saved one.
    if (turn.length_squared() - 1.0).abs() < 1e-6 {
        return turn;
    }
    turn.normalize()
}

pub(crate) fn quat(q: Rotation) -> foundation::quat::Quat {
    foundation::quat::Quat::from_xyzw([q.x, q.y, q.z, q.w])
}

pub(crate) fn pose(position: Vec3, turn: foundation::quat::Quat) -> Pose {
    Pose::from_parts(vector(position), rotation(turn))
}

pub(crate) fn finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

pub(crate) fn positive(value: f32) -> Result<f32, Error> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(Error::Invalid("shape size"))
    }
}

fn points(source: &[Vec3], scale: Vec3) -> Result<Vec<Vector>, Error> {
    source
        .iter()
        .map(|p| {
            let p = Vec3::new(p.x * scale.x, p.y * scale.y, p.z * scale.z);
            finite(p)
                .then(|| vector(p))
                .ok_or(Error::Invalid("shape vertex"))
        })
        .collect()
}

fn hull(vertices: &[Vec3], scale: Vec3) -> Result<SharedShape, Error> {
    SharedShape::convex_hull(&points(vertices, scale)?).ok_or(Error::Invalid("convex hull"))
}

/// Triangles without volume.
pub(crate) fn surface(
    vertices: &[Vec3],
    indices: &[[u32; 3]],
    scale: Vec3,
) -> Result<SharedShape, Error> {
    let vertices = points(vertices, scale)?;
    let mut corners = indices.iter().flatten();
    if corners.any(|&i| i as usize >= vertices.len()) {
        return Err(Error::Invalid("triangle index"));
    }
    // Fixing internal edges stops bodies catching on the seams between
    // triangles.
    let flags = TriMeshFlags::FIX_INTERNAL_EDGES;
    SharedShape::trimesh_with_flags(vertices, indices.to_vec(), flags)
        .map_err(|_| Error::Invalid("triangle mesh"))
}

/// Builds the shape at `scale`. `hollow` allows a surface without volume.
pub(crate) fn build(shape: &Shape, scale: Vec3, hollow: bool) -> Result<SharedShape, Error> {
    let s = Vec3::new(scale.x.abs(), scale.y.abs(), scale.z.abs());
    Ok(match shape {
        Shape::Box(size) => SharedShape::cuboid(
            positive(size.x * s.x / 2.0)?,
            positive(size.y * s.y / 2.0)?,
            positive(size.z * s.z / 2.0)?,
        ),
        // Round shapes cannot be squashed, so they take the largest scale that
        // applies to their radius.
        Shape::Sphere { radius } => SharedShape::ball(positive(radius * s.x.max(s.y).max(s.z))?),
        Shape::Capsule { radius, height } => {
            let r = positive(radius * s.x.max(s.z))?;
            let half = (positive(height * s.y)? / 2.0 - r).max(0.0);
            SharedShape::capsule_y(half, r)
        }
        Shape::Cylinder { radius, height } => SharedShape::cylinder(
            positive(height * s.y / 2.0)?,
            positive(radius * s.x.max(s.z))?,
        ),
        Shape::ConvexHull(vertices) => hull(vertices, scale)?,
        Shape::TriMesh { vertices, indices } if hollow => surface(vertices, indices, scale)?,
        Shape::Mesh(mesh) if hollow => mesh.at(scale)?,
        Shape::TriMesh { vertices, .. } => hull(vertices, scale)?,
        Shape::Mesh(mesh) => hull(mesh.vertices(), scale)?,
        Shape::Heightfield {
            heights,
            columns,
            size,
        } => {
            let columns = *columns;
            let rows = heights.len().checked_div(columns).unwrap_or(0);
            if !hollow || rows < 2 || columns < 2 || rows * columns != heights.len() {
                return Err(Error::Invalid("heightfield"));
            }
            if heights.iter().any(|h| !h.is_finite()) {
                return Err(Error::Invalid("heightfield"));
            }
            // Rapier stores the grid column by column.
            let data = (0..columns)
                .flat_map(|c| (0..rows).map(move |r| heights[r * columns + c]))
                .collect();
            let scale = Vector::new(
                positive(size.x * s.x)?,
                positive(size.y * s.y)?,
                positive(size.z * s.z)?,
            );
            SharedShape::heightfield_with_flags(
                Array2::new(rows, columns, data),
                scale,
                HeightFieldFlags::FIX_INTERNAL_EDGES,
            )
        }
        Shape::Compound(parts) => {
            if parts.is_empty() {
                return Err(Error::Invalid("compound"));
            }
            let mut built = Vec::with_capacity(parts.len());
            for (position, turn, part) in parts {
                if matches!(
                    part,
                    Shape::Compound(_)
                        | Shape::TriMesh { .. }
                        | Shape::Mesh(_)
                        | Shape::Heightfield { .. }
                ) {
                    return Err(Error::Invalid("compound part"));
                }
                let place = Vec3::new(
                    position.x * scale.x,
                    position.y * scale.y,
                    position.z * scale.z,
                );
                built.push((pose(place, *turn), build(part, scale, false)?));
            }
            SharedShape::compound(built)
        }
        Shape::Ready(ready) => {
            if s != Vec3::ONE {
                return Err(Error::Invalid("scale of a ready shape"));
            }
            ready.rapier()?
        }
    })
}

/// The collider's place in its body: the offset in entity space, scaled.
pub(crate) fn offset(spec: &BodySpec) -> Vec3 {
    let s = spec.transform.scale;
    Vec3::new(
        spec.offset.x * s.x,
        spec.offset.y * s.y,
        spec.offset.z * s.z,
    )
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
