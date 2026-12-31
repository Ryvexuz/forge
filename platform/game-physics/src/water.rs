//! Bodies in water: they are lifted by what they push aside, and slowed down by the rest.
//!
//! The caller says where the surface is near a body, as a plane, because water can have waves and
//! can flow. How much of a body is below that plane is exact for boxes and convex shapes, and within
//! a percent for round ones.

use std::sync::Arc;

use bodies::hull::Hull;
use bodies::math::{Pose, exp, ln, outside, quat_between, sin_cos};
use bodies::shape::Shape;
use foundation::vec::Vec3;

use crate::gap::triangles;
use crate::shape::finite;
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

/// Closed surfaces that hold the volume of an entity.
pub(crate) struct Volume {
    parts: Vec<Part>,
    whole: f32,
}

struct Part {
    points: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    /// The real volume in parts of the one between these triangles.
    more: f32,
}

/// Volume, and volume times its middle.
type Sum = (f32, Vec3);

fn plus(a: Sum, b: Sum) -> Sum {
    (a.0 + b.0, a.1 + b.1)
}

/// A capsule along Y, or a ball without any length between its ends.
fn round(radius: f32, half: f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut points = vec![Vec3::new(0.0, half + radius, 0.0)];
    let turn = |part: usize, of: usize, whole: f32| sin_cos(part as f32 / of as f32 * whole);
    let quarter = std::f32::consts::FRAC_PI_2;
    let rings = (1..=RINGS).map(|ring| (ring, half, 1.0));
    let below = (0..RINGS).map(|ring| (RINGS - ring, -half, -1.0));
    for (ring, middle, side) in rings.chain(below) {
        let (out, up) = turn(ring, RINGS, quarter);
        for k in 0..SIDES {
            let (z, x) = turn(k, SIDES, 4.0 * quarter);
            let y = middle + side * radius * up;
            points.push(Vec3::new(x * out * radius, y, z * out * radius));
        }
    }
    let last = points.len() as u32;
    points.push(Vec3::new(0.0, -half - radius, 0.0));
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

impl Part {
    /// `None` for surfaces, which have no inside.
    fn of(shape: &Shape, at: &Pose) -> Option<Self> {
        let hull = |hull: &Hull| (hull.corners.clone(), triangles(hull));
        let (points, triangles) = match shape {
            Shape::Hull(own) => hull(own),
            Shape::Round(own) => hull(&own.hull),
            Shape::Large(own) => (own.corners.clone(), own.triangles()),
            Shape::Sphere(ball) => {
                let (mut points, triangles) = round(ball.radius, 0.0);
                points.iter_mut().for_each(|point| *point += ball.centre);
                (points, triangles)
            }
            Shape::Capsule(own) => {
                let along = own.b - own.a;
                let (mut points, triangles) = round(own.radius, 0.5 * along.length());
                let turn = quat_between(Vec3::Y, along.try_normalize(0.0).unwrap_or(Vec3::Y));
                let place = Pose::new((own.a + own.b) * 0.5, turn);
                points.iter_mut().for_each(|p| *p = place.point(*p));
                (points, triangles)
            }
            Shape::Mesh { .. } | Shape::Height(_) => return None,
        };
        let mut part = Self {
            points: points.into_iter().map(|point| at.point(point)).collect(),
            triangles,
            more: 1.0,
        };
        // Round ones are cut a little small.
        let (volume, _) = part.sum(&vec![1.0; part.points.len()], part.points[0]);
        part.more = shape.mass(1.0).mass / volume;
        Some(part)
    }

    /// What is below the surface. `depth` is how far each point is below it, and `on` a place on it.
    /// Seen from there the cut has no volume of its own.
    fn sum(&self, depth: &[f32], on: Vec3) -> Sum {
        let mut sum = (0.0, Vec3::ZERO);
        let mut add = |a: Vec3, b: Vec3, c: Vec3| {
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
    fn new(parts: Vec<Part>) -> Self {
        let whole = parts
            .iter()
            .map(|part| part.sum(&vec![1.0; part.points.len()], part.points[0]).0)
            .sum();
        Self { parts, whole }
    }

    /// What is below a plane, which is in the space of the shape as well.
    fn below(&self, at: Vec3, normal: Vec3) -> Sum {
        let mut depth = Vec::new();
        let mut sum = (0.0, Vec3::ZERO);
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
            .filter_map(|(id, entity)| Some((*id, !self.engine.body(entity.body)?.is_awake())))
    }

    /// Lets something that is at rest move again.
    pub fn wake(&mut self, id: Id) {
        if let Ok((body, _)) = self.dynamic(id) {
            // It was found just now.
            let _ = self.engine.wake(body);
        }
    }

    /// Smallest and largest corner of a box around an entity.
    pub fn bounds(&self, id: Id) -> Option<[Vec3; 2]> {
        self.around(id).map(|bounds| [bounds.min, bounds.max])
    }

    /// How much of a body or character is below a surface. `None` for what is not below it at all,
    /// and for surfaces, which have no volume.
    pub fn wet(&mut self, id: Id, surface: &WaterSurface) -> Option<Wet> {
        let (volume, place) = self.volume(id)?;
        let turned = place.way_in(surface.normal);
        let at = place.point_in(surface.at);
        let (below, moment) = volume.below(at, turned);
        let share = (below / volume.whole).clamp(0.0, 1.0);
        (share > 0.0).then(|| Wet {
            share,
            middle: place.point(moment * (1.0 / below)),
        })
    }

    /// The volume of an entity, and where that is.
    fn volume(&mut self, id: Id) -> Option<(Arc<Volume>, Pose)> {
        let entity = self.entities.get(&id)?;
        let place = self.place(entity);
        let volume = match self.volumes.get(&id) {
            Some(known) => known.clone(),
            None => {
                let mut parts = Vec::new();
                for (body, shift) in entity.bodies() {
                    let colliders = self.engine.colliders_of(body);
                    let colliders = colliders.filter_map(|one| self.engine.collider(one));
                    parts.extend(colliders.filter_map(|one| Part::of(&one.shape, &shift)));
                }
                let made = Arc::new(Volume::new(parts));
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
        let gravity = self.config.gravity;
        let (number, body) = self.dynamic(id)?;
        if !body.is_awake() {
            return Ok(Some(wet));
        }
        let below = whole * wet.share;
        let (mass, pushed) = (1.0 / body.inverse_mass, surface.density * below);
        // Light things would shoot out of the water if none of it had to come along.
        let moved = surface.density * (below * whole).sqrt();
        let along = moved * ALONG;
        let part = mass / (mass + along);
        let weight = gravity * (mass * body.gravity_scale);
        let lift = (weight - gravity * pushed) * part - weight;

        // Worked out for the end of the step, so that it never throws anything back.
        let before = body.velocity - surface.flow;
        // The side of a cube with that volume, squared.
        let area = exp(ln(below) * (2.0 / 3.0));
        let held = moved / (mass + along);
        let rate = 0.5 * surface.density * DRAG * area * before.length() / (mass + along);
        let mut speed = before * slowed(rate + HOLD * held, dt);
        let up = surface.normal;
        let bob = HOLD_BOB * held * (1.0 - wet.share);
        speed -= up * (speed.dot(up) * (1.0 - slowed(bob, dt)));
        let spin = body.spin * slowed((HOLD_TURN + 0.5 * body.spin.length()) * held, dt);
        let inertia = outside(body.pose.turn, &body.local_inertia);
        let force = lift + (speed - before) * (mass / dt);
        let torque = (wet.middle - body.centre).cross(lift)
            + inertia.mul_vec3((spin - body.spin) * (1.0 / dt));
        if (surface.flow + speed).length().max(spin.length()) > CALM {
            self.engine.wake(number)?;
        }
        self.engine.press(number, force, torque)?;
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
