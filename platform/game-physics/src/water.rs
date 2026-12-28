//! Bodies in water: they are lifted by what they push aside, and slowed down by the rest.
//!
//! The caller says where the surface is near a body, as a plane, because water can have waves and
//! can flow. How much of a body is below that plane is exact for boxes and convex shapes, and within
//! a percent for round ones.

use std::sync::Arc;

use foundation::vec::Vec3;
use rapier3d::parry::shape::{Shape, SharedShape, TypedShape};
use rapier3d::prelude::{Pose, Vector};

use crate::shape::{finite, vec3, vector};
use crate::types::{Error, Id};
use crate::world::{Kind, World};

/// Kilograms of a cubic metre of water.
pub const WATER_DENSITY: f32 = 1_000.0;
/// How hard it is to push something through water, for the area of one side of it.
const DRAG: f32 = 0.9;
/// What slows it down even when it is slow, for each part of water that moves along and per second.
const HOLD: f32 = 0.7;
/// The same for turning, and for bobbing up and down at the surface, which makes waves.
const HOLD_TURN: f32 = 1.2;
const HOLD_BOB: f32 = 2.0;
/// What moves or turns faster than this in water, in metres and radians per second, does not fall
/// asleep. It may only be between up and down.
const CALM: f32 = 0.03;
/// Water that has to move along with a body, in parts of the water that it could push aside.
const ALONG: f32 = 0.5;
/// Sides of round shapes, and rings from their middle to an end.
const SIDES: usize = 12;
const RINGS: usize = 4;

/// The surface of water near one body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterSurface {
    /// A place on it.
    pub at: Vec3,
    /// Away from the water, of length one.
    pub normal: Vec3,
    /// How fast the water moves, in metres per second.
    pub flow: Vec3,
    /// Kilograms per cubic metre.
    pub density: f32,
}

/// How a body is in the water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wet {
    /// The part of its volume that is below the surface, from 0 to 1.
    pub share: f32,
    /// The middle of that part. Water lifts it there.
    pub middle: Vec3,
}

/// How water carries a character.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swim {
    /// The part of it that is below the surface, from 0 to 1.
    pub share: f32,
    /// The part at which it neither rises nor sinks. Above 1 it always sinks.
    pub floats: f32,
    pub flow: Vec3,
}

/// Closed surfaces that hold the volume of a collider.
pub(crate) struct Volume {
    /// What it was made from.
    shape: SharedShape,
    parts: Vec<Part>,
    whole: f32,
}

struct Part {
    points: Vec<Vector>,
    triangles: Vec<[u32; 3]>,
    /// The real volume in parts of the one between these triangles.
    more: f32,
}

/// Volume, and volume times its middle.
type Sum = (f32, Vector);

fn plus(a: Sum, b: Sum) -> Sum {
    (a.0 + b.0, a.1 + b.1)
}

/// A capsule along Y, or a ball without any length between its ends.
fn round(radius: f32, half: f32) -> (Vec<Vector>, Vec<[u32; 3]>) {
    let mut points = vec![Vector::new(0.0, half + radius, 0.0)];
    let turn = |part: usize, of: usize, whole: f32| (part as f32 / of as f32 * whole).sin_cos();
    let quarter = std::f32::consts::FRAC_PI_2;
    let rings = (1..=RINGS).map(|ring| (ring, half, 1.0));
    let below = (0..RINGS).map(|ring| (RINGS - ring, -half, -1.0));
    for (ring, middle, side) in rings.chain(below) {
        let (out, up) = turn(ring, RINGS, quarter);
        for k in 0..SIDES {
            let (z, x) = turn(k, SIDES, 4.0 * quarter);
            let y = middle + side * radius * up;
            points.push(Vector::new(x * out * radius, y, z * out * radius));
        }
    }
    let last = points.len() as u32;
    points.push(Vector::new(0.0, -half - radius, 0.0));
    let mut triangles = Vec::new();
    let sides = SIDES as u32;
    let rows = 2 * RINGS as u32;
    for k in 0..sides {
        let next = (k + 1) % sides;
        triangles.push([0, 1 + next, 1 + k]);
        for row in 0..rows - 1 {
            let [a, b] = [1 + row * sides, 1 + (row + 1) * sides];
            triangles.push([a + k, a + next, b + k]);
            triangles.push([a + next, b + next, b + k]);
        }
        let end = 1 + (rows - 1) * sides;
        triangles.push([last, end + k, end + next]);
    }
    (points, triangles)
}

fn parts_of(shape: &dyn Shape, at: &Pose, out: &mut Vec<Part>) {
    let ball = |radius: f32| std::f32::consts::PI * radius * radius;
    let (made, real) = match shape.as_typed_shape() {
        TypedShape::Cuboid(cuboid) => (cuboid.to_trimesh(), None),
        TypedShape::ConvexPolyhedron(hull) => (hull.to_trimesh(), None),
        TypedShape::Ball(b) => {
            let volume = ball(b.radius) * b.radius * 4.0 / 3.0;
            (round(b.radius, 0.0), Some(volume))
        }
        TypedShape::Capsule(c) if c.segment.a.x == c.segment.b.x => {
            let half = c.half_height();
            let volume = ball(c.radius) * (c.radius * 4.0 / 3.0 + 2.0 * half);
            (round(c.radius, half), Some(volume))
        }
        TypedShape::Cylinder(c) => {
            let volume = ball(c.radius) * 2.0 * c.half_height;
            (c.to_trimesh(2 * SIDES as u32), Some(volume))
        }
        TypedShape::Compound(all) => {
            for (place, part) in all.shapes() {
                parts_of(&**part, &(*at * *place), out);
            }
            return;
        }
        // Surfaces have no inside.
        _ => return,
    };
    let (points, triangles) = made;
    let mut part = Part {
        points: points.into_iter().map(|point| *at * point).collect(),
        triangles,
        more: 1.0,
    };
    let (volume, _) = part.sum(&vec![1.0; part.points.len()], part.points[0]);
    if let Some(real) = real.filter(|_| volume > 0.0) {
        part.more = real / volume;
    }
    out.push(part);
}

impl Part {
    /// What is below the surface. `depth` is how far each point is below it, and `on` a place on it.
    /// Seen from there the cut has no volume of its own.
    fn sum(&self, depth: &[f32], on: Vector) -> Sum {
        let mut sum = (0.0, Vector::ZERO);
        let mut add = |a: Vector, b: Vector, c: Vector| {
            let six = (a - on).dot((b - on).cross(c - on));
            sum = plus(sum, (six, (a + b + c + on) * (six * 0.25)));
        };
        for corners in &self.triangles {
            let at = corners.map(|i| self.points[i as usize]);
            let deep = corners.map(|i| depth[i as usize]);
            let below = deep.map(|d| d > 0.0);
            match below.iter().filter(|b| **b).count() {
                0 => {}
                3 => add(at[0], at[1], at[2]),
                count => {
                    // Beginning with the one that is alone on its side.
                    let alone = below.iter().position(|b| *b == (count == 1)).unwrap_or(0);
                    let order = [alone, (alone + 1) % 3, (alone + 2) % 3];
                    let [a, b, c] = order.map(|i| at[i]);
                    let [da, db, dc] = order.map(|i| deep[i]);
                    let ab = a + (b - a) * (da / (da - db));
                    let ac = a + (c - a) * (da / (da - dc));
                    if count == 1 {
                        add(a, ab, ac);
                    } else {
                        add(ab, b, c);
                        add(ab, c, ac);
                    }
                }
            }
        }
        let share = self.more / 6.0;
        // Whichever way round the triangles are.
        let (volume, moment) = sum;
        let sign = if volume < 0.0 { -share } else { share };
        (volume * sign, moment * sign)
    }
}

impl Volume {
    fn new(shape: &SharedShape) -> Self {
        let mut parts = Vec::new();
        parts_of(&**shape, &Pose::IDENTITY, &mut parts);
        let whole = parts
            .iter()
            .map(|part| part.sum(&vec![1.0; part.points.len()], part.points[0]).0)
            .sum();
        Self {
            shape: shape.clone(),
            parts,
            whole,
        }
    }

    /// What is below a plane, which is in the space of the shape as well.
    fn below(&self, at: Vector, normal: Vector) -> Sum {
        let mut depth = Vec::new();
        let mut sum = (0.0, Vector::ZERO);
        for part in &self.parts {
            depth.clear();
            depth.extend(part.points.iter().map(|point| (at - *point).dot(normal)));
            sum = plus(sum, part.sum(&depth, at));
        }
        sum
    }
}

/// What is left of a speed after a step in which it is slowed down so much per second.
fn slowed(rate: f32, dt: f32) -> f32 {
    1.0 / (1.0 + rate * dt)
}

impl World {
    /// Everything that falls by itself, in ascending order, and whether it is at rest.
    pub fn falling(&self) -> impl Iterator<Item = (Id, bool)> + '_ {
        let all = self.entities.iter();
        all.filter(|(_, entity)| entity.kind == Kind::Dynamic)
            .filter_map(|(id, entity)| {
                Some((*id, self.rapier.bodies.get(entity.body)?.is_sleeping()))
            })
    }

    /// Lets something that is at rest move again.
    pub fn wake(&mut self, id: Id) {
        let entity = self.entities.get(&id);
        if let Some(body) = entity.and_then(|e| self.rapier.bodies.get_mut(e.body)) {
            body.wake_up(true);
        }
    }

    /// Smallest and largest corner of a box around an entity.
    pub fn bounds(&self, id: Id) -> Option<[Vec3; 2]> {
        let entity = self.entities.get(&id)?;
        let bounds = self.rapier.colliders.get(entity.collider)?.compute_aabb();
        Some([vec3(bounds.mins), vec3(bounds.maxs)])
    }

    /// How much of a body or character is below a surface. `None` for what is not below it at all,
    /// and for surfaces, which have no volume.
    pub fn wet(&mut self, id: Id, surface: &WaterSurface) -> Option<Wet> {
        let (volume, place) = self.volume(id)?;
        let turned = place.rotation.inverse() * vector(surface.normal);
        let at = place.inverse_transform_point(vector(surface.at));
        let (below, moment) = volume.below(at, turned);
        let share = (below / volume.whole).clamp(0.0, 1.0);
        (share > 0.0).then(|| Wet {
            share,
            middle: vec3(place.transform_point(moment / below)),
        })
    }

    /// The volume of an entity, and where its collider is.
    fn volume(&mut self, id: Id) -> Option<(Arc<Volume>, Pose)> {
        let entity = self.entities.get(&id)?;
        let collider = self.rapier.colliders.get(entity.collider)?;
        let place = match collider.position_wrt_parent() {
            // The collider itself follows only in the next step.
            Some(offset) => *self.rapier.bodies.get(entity.body)?.position() * *offset,
            None => *collider.position(),
        };
        let shape = collider.shared_shape();
        let known = self.volumes.get(&id);
        let known = known.filter(|known| Arc::ptr_eq(&known.shape.0, &shape.0));
        let volume = match known {
            Some(known) => known.clone(),
            None => {
                let made = Arc::new(Volume::new(shape));
                self.volumes.insert(id, made.clone());
                made
            }
        };
        (volume.whole > 0.0).then_some((volume, place))
    }

    /// Lets water carry and slow down a dynamic body in the next step of `dt` seconds. Does not wake
    /// one that sleeps.
    pub fn float(&mut self, id: Id, surface: &WaterSurface, dt: f32) -> Result<Option<Wet>, Error> {
        let ok = finite(surface.at)
            && finite(surface.normal)
            && finite(surface.flow)
            && surface.density.is_finite()
            && surface.density >= 0.0
            && dt > 0.0;
        if !ok {
            return Err(Error::Invalid("water"));
        }
        let Some(wet) = self.wet(id, surface) else {
            return Ok(None);
        };
        let whole = self.volumes.get(&id).map_or(0.0, |volume| volume.whole);
        let gravity = vector(self.config.gravity);
        let entity = self.entities.get(&id).filter(|e| e.kind == Kind::Dynamic);
        let entity = entity.ok_or(Error::Unknown(id))?;
        let body = (self.rapier.bodies.get_mut(entity.body)).ok_or(Error::Unknown(id))?;
        if body.is_sleeping() {
            return Ok(Some(wet));
        }
        let below = whole * wet.share;
        let (mass, pushed) = (body.mass(), surface.density * below);
        // Light things would shoot out of the water if none of it had to come along.
        let moved = surface.density * (below * whole).sqrt();
        let along = moved * ALONG;
        let part = mass / (mass + along);
        let weight = gravity * (mass * body.gravity_scale());
        let force = (weight - gravity * pushed) * part - weight;
        body.add_force_at_point(force, vector(wet.middle), false);
        self.forced.insert(id);

        // Worked out for the end of the step, so that it never throws anything back.
        let flow = vector(surface.flow);
        let speed = body.linvel() - flow;
        let area = below.cbrt().powi(2);
        let held = moved / (mass + along);
        let rate = 0.5 * surface.density * DRAG * area * speed.length() / (mass + along);
        let mut speed = speed * slowed(rate + HOLD * held, dt);
        let up = vector(surface.normal);
        let bob = HOLD_BOB * held * (1.0 - wet.share);
        speed -= up * (speed.dot(up) * (1.0 - slowed(bob, dt)));
        body.set_linvel(flow + speed, false);
        let turn = body.angvel();
        let turn = turn * slowed((HOLD_TURN + 0.5 * turn.length()) * held, dt);
        body.set_angvel(turn, false);
        if (flow + speed).length().max(turn.length()) > CALM {
            body.activation_mut().time_since_can_sleep = 0.0;
        }
        Ok(Some(wet))
    }

    /// Says how a character is in the water, for this step and all that follow. `None` is for one that
    /// is not in it.
    pub fn swim(&mut self, id: Id, swim: Option<Swim>) -> Result<(), Error> {
        let ok = |swim: &Swim| swim.share.is_finite() && swim.floats > 0.0 && finite(swim.flow);
        if swim.as_ref().is_some_and(|swim| !ok(swim)) {
            return Err(Error::Invalid("water"));
        }
        let character = self.characters.get_mut(&id).ok_or(Error::Unknown(id))?;
        character.swim = swim.filter(|swim| swim.share > 0.0);
        Ok(())
    }
}

/// How strongly water stops somebody who rises or sinks in it, per second.
const STROKE: f32 = 3.0;
/// The part of gravity that lifts somebody at most.
const LIFT: f32 = 0.5;
/// The part of somebody below the surface from which on water carries them more than the ground does.
const CARRIES: f32 = 0.5;
/// What wading takes from the speed of somebody who is all under water.
const SLOWER: f32 = 0.45;

impl Swim {
    /// The speed up or down after a step.
    pub(crate) fn rise(&self, speed: f32, gravity: f32, dt: f32) -> f32 {
        let pull = (1.0 - self.share / self.floats).max(-LIFT) * gravity;
        (speed + pull * dt) * slowed(STROKE * self.share, dt)
    }

    /// The speed across for somebody who wants to go this fast.
    pub(crate) fn walk(&self, speed: Vec3) -> Vec3 {
        speed * (1.0 - SLOWER * self.share.min(1.0))
    }

    pub(crate) fn carries(&self) -> bool {
        self.share >= CARRIES
    }

    /// How the water moves somebody. It has little hold on whoever only has wet feet.
    pub(crate) fn drift(&self) -> Vec3 {
        let hold = ((self.share - 0.2) / 0.6).clamp(0.0, 1.0);
        Vec3::new(self.flow.x * hold, 0.0, self.flow.z * hold)
    }
}
