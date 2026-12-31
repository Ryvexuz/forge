//! Steps a [`crate::step::World`] with our own engine, `platform/bodies`.
//!
//! The engine counts in `f32`. What does not fit into that is refused here and not rounded to
//! something else, and so is what it would do differently from what was asked.

use std::sync::Arc;

use bodies::body::Kind;
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::joint::{Ball, Distance, Hinge, JointKind as Hold};
use bodies::math::{Mat3, Pose, Quat as Turn, Vec3 as Small, quat_between};
use bodies::shape::{Capsule, Mass, Shape as Form, Sphere};
use bodies::surface::Mesh;
use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};

use crate::body::{Body, BodyArena, BodyId, BodyKind, Shape};
use crate::joints::{Joint, JointKind};
use crate::settings::Rigid31Settings;
use crate::{PhysicsError, Quat, Vec3};

/// Half as long and wide as the block that stands for an endless plane, in metres: it reaches past
/// every place that a body may be at.
const ENDLESS: f32 = 4_194_304.0;

/// As many as Rapier had. More is stiffer and slower.
const SUBSTEPS: u32 = 8;

/// What a body is in the engine.
#[derive(Debug, Clone, Copy)]
struct Entry {
    id: BodyId,
    /// `None` if it is not active: then nothing touches it and it stays where it is.
    own: Option<bodies::body::BodyId>,
}

/// Our engine, and which of its bodies stands for which of ours.
#[derive(Debug, Clone)]
pub struct OwnBackend {
    world: World,
    entries: Vec<Option<Entry>>,
    /// The boxes and hulls that were made last. Many bodies of one shape share what it is made of.
    made: Vec<(Shape, Form)>,
}

/// So many different shapes that take turns are made once.
const MADE: usize = 4;

fn number(x: f64, what: &str) -> Result<f32, PhysicsError> {
    let small = x as f32;
    if small.is_finite() {
        return Ok(small);
    }
    let why = if x.is_finite() { " (f32 overflow)" } else { "" };
    Err(PhysicsError::NonFinite {
        context: format!("{what}{why}"),
    })
}

fn vector(v: Vec3, what: &str) -> Result<Small, PhysicsError> {
    Ok(Small::new(
        number(v.x, what)?,
        number(v.y, what)?,
        number(v.z, what)?,
    ))
}

fn above_zero(x: f64, what: &str) -> Result<f32, PhysicsError> {
    let small = number(x, what)?;
    if small > 0.0 {
        return Ok(small);
    }
    Err(PhysicsError::InvalidBody {
        detail: format!("{what} must be above zero in f32"),
    })
}

fn large(v: Small) -> Vec3 {
    Vec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

fn refused(what: &str) -> impl Fn(bodies::world::Error) -> PhysicsError + '_ {
    move |error| PhysicsError::InvalidBody {
        detail: format!("{what}: {error}"),
    }
}

fn hull(vertices: &[Vec3]) -> Result<Form, PhysicsError> {
    let points: Result<Vec<Small>, _> =
        vertices.iter().map(|&v| vector(v, "hull corner")).collect();
    Form::hull(&points?).map_err(|error| refused("hull")(error.into()))
}

/// What the shape is made of.
fn form(shape: &Shape) -> Result<Form, PhysicsError> {
    Ok(match shape {
        Shape::Box { half_extents: h } => {
            let half = Small::new(
                above_zero(h.x, "box half_extents.x")?,
                above_zero(h.y, "box half_extents.y")?,
                above_zero(h.z, "box half_extents.z")?,
            );
            let cube = Hull::cube(half).map_err(|error| refused("box")(error.into()))?;
            Form::Hull(Arc::new(cube))
        }
        Shape::Sphere { radius } => Form::Sphere(Sphere {
            centre: Small::ZERO,
            radius: above_zero(*radius, "sphere radius")?,
        }),
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let up = Small::Y * above_zero(*half_height, "capsule half_height")?;
            Form::Capsule(Capsule {
                a: -up,
                b: up,
                radius: above_zero(*radius, "capsule radius")?,
            })
        }
        Shape::Tetrahedron { vertices } => hull(vertices)?,
        Shape::ConvexHull { vertices } => hull(vertices)?,
        Shape::TriMesh { vertices, indices } => {
            let points: Result<Vec<Small>, _> =
                vertices.iter().map(|&v| vector(v, "mesh corner")).collect();
            let mesh = Mesh::two_sided(&points?, indices, &[])
                .map_err(|error| refused("mesh")(error.into()))?;
            Form::Mesh {
                mesh: Arc::new(mesh),
                scale: Small::ONE,
            }
        }
        // The engine has no endless shape: a block whose upper side is the plane.
        Shape::Plane { .. } => {
            let corners: Vec<Small> = (0..8)
                .map(|i| {
                    let side = |bit: i32| if i & bit == 0 { -ENDLESS } else { ENDLESS };
                    Small::new(side(1), if i & 2 == 0 { -ENDLESS } else { 0.0 }, side(4))
                })
                .collect();
            let block = Hull::of(&corners).map_err(|error| refused("plane")(error.into()))?;
            Form::Hull(Arc::new(block))
        }
    })
}

fn pose(body: &Body) -> Result<Pose, PhysicsError> {
    let at = vector(body.position, "body position")?;
    let q = body.orientation;
    if !(q.w.is_finite() && q.x.is_finite() && q.y.is_finite() && q.z.is_finite()) {
        return Err(PhysicsError::NonFinite {
            context: "body orientation".to_string(),
        });
    }
    let turn = Turn::new(q.w as f32, q.x as f32, q.y as f32, q.z as f32);
    let own = Pose::new(at, turn);
    let Shape::Plane { normal, offset } = &body.shape else {
        return Ok(own);
    };
    let normal = vector(*normal, "plane normal")?;
    let length = normal.length();
    if length.is_nan() || length <= 0.0 {
        return Err(PhysicsError::InvalidBody {
            detail: "plane normal must be nonzero".to_string(),
        });
    }
    let normal = normal * (1.0 / length);
    let away = number(*offset, "plane offset")?;
    Ok(own.then(&Pose::new(normal * away, quat_between(Small::Y, normal))))
}

impl OwnBackend {
    pub fn new(settings: &Rigid31Settings, gravity: Vec3) -> Result<Self, PhysicsError> {
        let config = Config {
            gravity: vector(gravity, "gravity")?,
            substeps: SUBSTEPS,
            most_speed: number(settings.rigid31_vel_abs_max, "rigid31_vel_abs_max")?,
            ..Config::default()
        };
        Ok(Self {
            world: World::new(config).map_err(refused("world"))?,
            entries: Vec::with_capacity(settings.rigid31_max_bodies.min(1024)),
            made: Vec::new(),
        })
    }

    /// Whether what is fast is stopped at what stands in its way.
    pub fn set_sweep(&mut self, sweep: bool) {
        self.world.set_sweep(sweep);
    }

    pub fn insert_body(&mut self, body: &Body) -> Result<(), PhysicsError> {
        let (new, collider) = self.parts(body)?;
        let own = if body.active {
            let own = self.world.add_body(&new).map_err(refused("body"))?;
            if let Err(error) = self.world.add_collider(own, &collider) {
                self.world.remove_body(own).map_err(refused("body"))?;
                return Err(refused("body")(error));
            }
            Some(own)
        } else {
            None
        };
        self.enter(body.id, own);
        Ok(())
    }

    fn enter(&mut self, id: BodyId, own: Option<bodies::body::BodyId>) {
        let slot = id.index as usize;
        if slot >= self.entries.len() {
            self.entries.resize(slot + 1, None);
        }
        self.entries[slot] = Some(Entry { id, own });
    }

    /// Many at once are less work. If one cannot be used, none is added.
    pub fn insert_bodies(&mut self, bodies: &[Body]) -> Result<(), PhysicsError> {
        let parts: Result<Vec<_>, _> = bodies.iter().map(|body| self.parts(body)).collect();
        let parts = parts?;
        let active = bodies.iter().zip(&parts).filter(|(body, _)| body.active);
        let new: Vec<_> = active
            .map(|(_, (new, collider))| (new.clone(), std::slice::from_ref(collider)))
            .collect();
        let mut added = (self.world.add_bodies(&new))
            .map_err(refused("body"))?
            .into_iter();
        for body in bodies {
            let own = if body.active { added.next() } else { None };
            self.enter(body.id, own);
        }
        Ok(())
    }

    fn parts(&mut self, body: &Body) -> Result<(NewBody, NewCollider), PhysicsError> {
        let material = Material {
            friction: number(body.friction, "body friction")?,
            bounce: number(body.restitution, "body restitution")?,
            ..Material::default()
        };
        let mut new = NewBody {
            pose: pose(body)?,
            ..NewBody::default()
        };
        let mut weight = None;
        if let BodyKind::Dynamic {
            mass,
            inertia_local: i,
            ..
        } = body.kind
        {
            let (mass, inertia) = (number(mass, "body mass")?, vector(i, "body inertia")?);
            if mass <= 0.0 || inertia.x <= 0.0 || inertia.y <= 0.0 || inertia.z <= 0.0 {
                return Err(PhysicsError::NonFinite {
                    context: "body mass or inertia is zero in f32".to_string(),
                });
            }
            new.kind = Kind::Dynamic;
            new.velocity = vector(body.linear_velocity, "body velocity")?;
            new.spin = vector(body.angular_velocity, "body spin")?;
            weight = Some(Mass {
                mass,
                centre: Small::ZERO,
                inertia: Mat3::from_diagonal(inertia),
            });
        }
        let collider = NewCollider {
            weight: weight.map_or(Weight::Density(0.0), Weight::Exact),
            material,
            ..NewCollider::new(self.form(&body.shape)?)
        };
        Ok((new, collider))
    }

    fn form(&mut self, shape: &Shape) -> Result<Form, PhysicsError> {
        if !matches!(shape, Shape::Box { .. } | Shape::ConvexHull { .. }) {
            return form(shape);
        }
        if let Some((_, made)) = self.made.iter().find(|(like, _)| like == shape) {
            return Ok(made.clone());
        }
        let made = form(shape)?;
        if self.made.len() == MADE {
            self.made.remove(0);
        }
        self.made.push((shape.clone(), made.clone()));
        Ok(made)
    }

    fn find(&self, id: BodyId) -> Result<Option<bodies::body::BodyId>, PhysicsError> {
        match self.entries.get(id.index as usize) {
            Some(Some(entry)) if entry.id == id => Ok(entry.own),
            _ => Err(PhysicsError::StaleHandle { id: id.raw() }),
        }
    }

    pub fn remove_body(&mut self, id: BodyId) -> Result<(), PhysicsError> {
        if let Some(own) = self.find(id)? {
            self.world.remove_body(own).map_err(refused("body"))?;
        }
        self.entries[id.index as usize] = None;
        Ok(())
    }

    pub fn add_joint(&mut self, joint: &Joint) -> Result<(), PhysicsError> {
        let (body_a, body_b, frames, kind) = match joint.kind {
            JointKind::Distance {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                target_distance,
            } => {
                let long = number(target_distance, "joint target_distance")?;
                if long < 0.0 {
                    return Err(PhysicsError::OutOfBand {
                        field: "joint.target_distance".to_string(),
                        detail: "joint target_distance must be >= 0".to_string(),
                    });
                }
                let frames = [
                    Pose::new(vector(local_anchor_a, "joint anchor a")?, Turn::IDENTITY),
                    Pose::new(vector(local_anchor_b, "joint anchor b")?, Turn::IDENTITY),
                ];
                let kind = if long <= 1e-6 {
                    Hold::Ball(Ball::new())
                } else {
                    Hold::Distance(Distance::rope(long))
                };
                (body_a, body_b, frames, kind)
            }
            JointKind::Hinge {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                local_axis_a,
                local_axis_b,
            } => {
                // The engine's hinges turn about x.
                let frame = |anchor, axis| -> Result<Pose, PhysicsError> {
                    let axis = vector(axis, "hinge axis")?;
                    let length = axis.length();
                    if length.is_nan() || length <= 0.0 {
                        return Err(PhysicsError::InvalidBody {
                            detail: "hinge axis must be nonzero".to_string(),
                        });
                    }
                    let turn = quat_between(Small::X, axis * (1.0 / length));
                    Ok(Pose::new(vector(anchor, "hinge anchor")?, turn))
                };
                let frames = [
                    frame(local_anchor_a, local_axis_a)?,
                    frame(local_anchor_b, local_axis_b)?,
                ];
                (body_a, body_b, frames, Hold::Hinge(Hinge::new()))
            }
        };
        // What is not active holds nothing, and neither do two that cannot be pushed.
        let (Some(a), Some(b)) = (self.find(body_a)?, self.find(body_b)?) else {
            return Ok(());
        };
        let pushed = |id| self.world.body(id).is_some_and(|b| b.kind == Kind::Dynamic);
        if !pushed(a) && !pushed(b) {
            return Ok(());
        }
        let new = NewJoint {
            collide: true,
            ..NewJoint::new(Some(a), b, frames, kind)
        };
        self.world.add_joint(&new).map_err(refused("joint"))?;
        Ok(())
    }

    pub fn set_velocity(
        &mut self,
        id: BodyId,
        velocity: Vec3,
        spin: Vec3,
    ) -> Result<(), PhysicsError> {
        let (velocity, spin) = (vector(velocity, "velocity")?, vector(spin, "spin")?);
        let Some(own) = self.find(id)? else {
            return Ok(());
        };
        self.world
            .set_velocity(own, velocity, spin)
            .map_err(refused("velocity"))
    }

    /// Whether it is swept against what moves, too. What is fast never goes through what stands.
    pub fn set_ccd_enabled(&mut self, id: BodyId, enabled: bool) -> Result<(), PhysicsError> {
        match self.find(id)? {
            Some(own) => self.world.set_bullet(own, enabled).map_err(refused("body")),
            None => Ok(()),
        }
    }

    pub fn set_can_sleep(&mut self, id: BodyId, can_sleep: bool) -> Result<(), PhysicsError> {
        let usual = NewBody::default();
        match self.find(id)? {
            Some(own) => self
                .world
                .set_sleep(own, can_sleep, usual.sleep_speed, usual.sleep_after)
                .map_err(refused("body")),
            None => Ok(()),
        }
    }

    pub fn is_sleeping(&self, id: BodyId) -> Result<bool, PhysicsError> {
        let own = self.find(id)?.and_then(|own| self.world.body(own));
        Ok(own.is_some_and(|b| b.kind == Kind::Dynamic && !b.is_awake()))
    }

    pub fn step(
        &mut self,
        dt: f64,
        arena: &mut BodyArena,
        settings: &Rigid31Settings,
    ) -> Result<(), PhysicsError> {
        let small = number(dt, "step dt")?;
        if small <= 0.0 {
            return Err(PhysicsError::OutOfBand {
                field: "dt".to_string(),
                detail: format!("step dt={dt} must be > 0 in f32"),
            });
        }
        self.world.step(small).map_err(refused("step"))?;
        for entry in self.entries.iter().flatten() {
            let Some(own) = entry.own.and_then(|own| self.world.body(own)) else {
                continue;
            };
            if own.kind != Kind::Dynamic {
                continue;
            }
            let body = arena.get_mut(entry.id)?;
            let turn = own.pose.turn;
            let [w, x, y, z] = [turn.w, turn.x, turn.y, turn.z].map(f64::from);
            body.orientation = Quat::new(w, x, y, z).try_normalized("orientation")?;
            body.position = settings.validate_coord_vec(large(own.pose.at), "position")?;
            body.linear_velocity = settings.validate_vel_vec(large(own.velocity), "velocity")?;
            body.angular_velocity = settings.validate_ang_vel_vec(large(own.spin), "spin")?;
            body.pseudo_linear_velocity = Vec3::ZERO;
            body.pseudo_angular_velocity = Vec3::ZERO;
        }
        Ok(())
    }
}
